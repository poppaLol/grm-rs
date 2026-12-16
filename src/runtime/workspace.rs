use std::path::{Path, PathBuf};

use crate::{GrmError, Result};

use super::{DurabilityFormat, RuntimeDispatchOutcome, RuntimeRequest, SessionState, durability};

const AUTOCOMMIT_CHECKPOINT_INTERVAL: usize = 8;

#[derive(Debug, Clone)]
struct WorkspaceAutocommitTarget {
    format: DurabilityFormat,
    path: PathBuf,
    pending_entries: usize,
    /// Length of the append log up to its last saved record.
    log_len: u64,
    /// Set when an append fails. The in-memory state then holds a change that was
    /// not saved, so it must be reloaded before it is used again.
    save_failed: bool,
    /// Why the last checkpoint failed, until one succeeds. Nothing is lost while
    /// this is set: every change since the last checkpoint is in the append log.
    checkpoint_error: Option<String>,
}

/// Runtime-level graph workspace.
///
/// A workspace is the resumable GRM unit: graph data plus runtime schema,
/// carried together through the current session snapshot mechanics.
pub struct Workspace {
    state: SessionState,
    autocommit: Option<WorkspaceAutocommitTarget>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

impl Workspace {
    pub fn new() -> Self {
        Self {
            state: SessionState::new(),
            autocommit: None,
        }
    }

    pub fn from_state(state: SessionState) -> Self {
        Self {
            state,
            autocommit: None,
        }
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut SessionState {
        &mut self.state
    }

    pub fn into_state(self) -> SessionState {
        self.state
    }

    /// Enable local autocommit for mutations executed through `Workspace::execute_runtime`.
    ///
    /// Enabling autocommit immediately checkpoints the current workspace state to
    /// establish a replay base. Later successful runtime mutations append their
    /// returned durable operations in order. Direct `state_mut()` mutations are a
    /// lower-level escape hatch and are not autocommitted by this workspace.
    pub fn enable_autocommit(
        &mut self,
        format: DurabilityFormat,
        path: impl AsRef<Path>,
    ) -> Result<()> {
        self.ensure_no_failed_save()?;
        let path = path.as_ref().to_path_buf();
        self.state.checkpoint_durable(format, &path)?;
        self.autocommit = Some(WorkspaceAutocommitTarget {
            format,
            path,
            pending_entries: 0,
            log_len: 0,
            save_failed: false,
            checkpoint_error: None,
        });
        Ok(())
    }

    pub fn open_autocommit(format: DurabilityFormat, path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut workspace = Self::open(format, path)?;
        workspace.enable_autocommit(format, path)?;
        Ok(workspace)
    }

    /// Execute a structured runtime request through the workspace.
    ///
    /// This is the preferred workspace mutation path. When autocommit is enabled,
    /// successful mutations append the durable operations returned by
    /// `SessionState::execute_runtime`. Requests that return no durable
    /// operations do not touch the append log.
    ///
    /// If the append fails, the request returns an error and its change may or may
    /// not be on disk. The next request first reloads the workspace from its durable
    /// files, and is refused if that reload fails, so no request ever reads or
    /// builds on a change that was not saved.
    ///
    /// A checkpoint that fails after the append does not fail the request, because
    /// the change is already saved. It is retried on the next mutation; see
    /// `checkpoint_error`.
    pub async fn execute_runtime(
        &mut self,
        request: RuntimeRequest,
    ) -> Result<RuntimeDispatchOutcome> {
        self.recover_failed_save()?;
        let outcome = self.state.execute_runtime(request).await?;
        self.persist_autocommit_ops(&outcome.durable_ops)?;
        Ok(outcome)
    }

    /// Whether the last autocommit save failed and the workspace has not been
    /// reloaded since. Until then, `state()` may include an unsaved change.
    pub fn has_failed_save(&self) -> bool {
        self.autocommit
            .as_ref()
            .is_some_and(|target| target.save_failed)
    }

    /// Why the last autocommit checkpoint failed, if none has succeeded since.
    /// Every change is still saved in the append log, which keeps growing until a
    /// checkpoint succeeds.
    pub fn checkpoint_error(&self) -> Option<&str> {
        self.autocommit
            .as_ref()
            .and_then(|target| target.checkpoint_error.as_deref())
    }

    /// Reload the workspace from its durable files if the last save failed, and
    /// return whether it did.
    ///
    /// The failed record is first cut off the append log. No checkpoint is written,
    /// so this works on a full disk. On error the workspace stays in the failed
    /// state and the call can be repeated.
    pub fn recover_failed_save(&mut self) -> Result<bool> {
        let Some(target) = self.autocommit.as_mut().filter(|target| target.save_failed) else {
            return Ok(false);
        };
        let reload_error = |path: &Path, err: &dyn std::fmt::Display| {
            GrmError::Backend(format!(
                "workspace '{}' could not be reloaded after a failed save: {}",
                path.display(),
                err
            ))
        };
        durability::truncate_log(&target.path, target.log_len)
            .map_err(|err| reload_error(&target.path, &err))?;
        self.state = Self::open(target.format, &target.path)
            .map_err(|err| reload_error(&target.path, &err))?
            .state;
        target.save_failed = false;
        Ok(true)
    }

    fn ensure_no_failed_save(&self) -> Result<()> {
        if self.has_failed_save() {
            return Err(GrmError::Backend(
                "workspace must be reloaded after a failed save before it can be saved again"
                    .into(),
            ));
        }
        Ok(())
    }

    pub fn save(&self, format: DurabilityFormat, path: impl AsRef<Path>) -> Result<()> {
        self.ensure_no_failed_save()?;
        self.state.save_workspace(format, path)
    }

    pub fn checkpoint(&self, format: DurabilityFormat, path: impl AsRef<Path>) -> Result<()> {
        self.ensure_no_failed_save()?;
        self.state.checkpoint_durable(format, path)
    }

    pub fn load(format: DurabilityFormat, path: impl AsRef<Path>) -> Result<Self> {
        let mut state = SessionState::new();
        state.load_workspace(format, path)?;
        Ok(Self {
            state,
            autocommit: None,
        })
    }

    pub fn open(format: DurabilityFormat, path: impl AsRef<Path>) -> Result<Self> {
        Self::load(format, path)
    }

    fn persist_autocommit_ops(&mut self, ops: &[super::DurableOperation]) -> Result<()> {
        if ops.is_empty() {
            return Ok(());
        }

        let Some(target) = &mut self.autocommit else {
            return Ok(());
        };

        for op in ops {
            let appended = self
                .state
                .append_durable_operation(&target.path, op)
                .and_then(|()| {
                    durability::log_len(&target.path).map_err(|err| {
                        GrmError::Backend(format!("failed to inspect append log: {err}"))
                    })
                });
            match appended {
                Ok(log_len) => target.log_len = log_len,
                Err(err) => {
                    target.save_failed = true;
                    return Err(GrmError::Backend(format!(
                        "workspace autocommit failed for '{}': {}",
                        target.path.display(),
                        err
                    )));
                }
            }
            target.pending_entries += 1;
        }

        if target.pending_entries >= AUTOCOMMIT_CHECKPOINT_INTERVAL {
            self.checkpoint_autocommit();
        }

        Ok(())
    }

    /// Replace the append log with a fresh checkpoint. On failure the log is kept
    /// and `pending_entries` stays due, so the next mutation tries again.
    fn checkpoint_autocommit(&mut self) {
        let Some(target) = &mut self.autocommit else {
            return;
        };

        match self.state.checkpoint_durable(target.format, &target.path) {
            Ok(()) => {
                target.pending_entries = 0;
                target.log_len = 0;
                target.checkpoint_error = None;
            }
            Err(err) => {
                target.checkpoint_error = Some(err.to_string());
                // The checkpoint may have removed the log before it failed.
                if let Ok(log_len) = durability::log_len(&target.path) {
                    target.log_len = log_len;
                }
            }
        }
    }
}
