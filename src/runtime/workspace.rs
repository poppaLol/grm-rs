use std::path::Path;

use crate::Result;

use super::autocommit::{Autocommit, CHECKPOINT_INTERVAL};
use super::format_migration::WorkspaceCreateOptions;
use super::{DurabilityFormat, RuntimeDispatchOutcome, RuntimeRequest, SessionState};

/// Runtime-level graph workspace.
///
/// A workspace is the resumable GRM unit: graph data plus runtime schema,
/// carried together through the current session snapshot mechanics.
pub struct Workspace {
    state: SessionState,
    autocommit: Option<Autocommit>,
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
        self.autocommit = Some(
            Autocommit::create_replacing(
                &self.state,
                format,
                path.as_ref(),
                self.autocommit.as_ref(),
            )?
            .with_checkpoint_interval(CHECKPOINT_INTERVAL),
        );
        Ok(())
    }

    /// Create a new, empty local workspace at `path` with autocommit on, in the
    /// storage format version `options` asks for (version 0 by default).
    ///
    /// Version 1 creates the workspace at version 0 and immediately runs the
    /// recorded 0-to-1 format migration on it, backup and migration log
    /// included, before this returns. Whatever is at `path` is replaced.
    pub fn create_local(
        path: impl AsRef<Path>,
        format: DurabilityFormat,
        options: WorkspaceCreateOptions,
    ) -> Result<Self> {
        let mut state = SessionState::new();
        let autocommit = Autocommit::create_with_options(&mut state, format, path, &options)?
            .with_checkpoint_interval(CHECKPOINT_INTERVAL);
        Ok(Self {
            state,
            autocommit: Some(autocommit),
        })
    }

    /// The storage format this workspace saves in.
    pub fn storage_format(&self) -> &super::StorageFormat {
        match &self.autocommit {
            Some(autocommit) => autocommit.storage_format(),
            None => self.state.storage_format(),
        }
    }

    pub fn open_autocommit(format: DurabilityFormat, path: impl AsRef<Path>) -> Result<Self> {
        let mut state = SessionState::new();
        let mut autocommit = Autocommit::resume(&mut state, format, path)?
            .with_checkpoint_interval(CHECKPOINT_INTERVAL);
        autocommit.checkpoint(&state)?;
        Ok(Self {
            state,
            autocommit: Some(autocommit),
        })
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
        if let Some(autocommit) = &mut self.autocommit {
            autocommit.append(&self.state, &outcome.durable_ops)?;
        }
        Ok(outcome)
    }

    /// Whether the last autocommit save failed and the workspace has not been
    /// reloaded since. Until then, `state()` may include an unsaved change.
    pub fn has_failed_save(&self) -> bool {
        self.autocommit
            .as_ref()
            .is_some_and(Autocommit::has_failed_save)
    }

    /// Why the last autocommit checkpoint failed, if none has succeeded since.
    /// Every change is still saved in the append log, which keeps growing until a
    /// checkpoint succeeds.
    pub fn checkpoint_error(&self) -> Option<&str> {
        self.autocommit
            .as_ref()
            .and_then(Autocommit::checkpoint_error)
    }

    /// Why autocommit runs without the workspace lock, when the file system
    /// cannot lock files. `None` when it holds the lock or autocommit is off.
    pub fn running_unlocked(&self) -> Option<&str> {
        self.autocommit
            .as_ref()
            .and_then(Autocommit::running_unlocked)
    }

    /// The one-line warning to show when autocommit runs without the workspace
    /// lock; see [`Autocommit::unlocked_warning`].
    pub fn unlocked_warning(&self) -> Option<String> {
        self.autocommit
            .as_ref()
            .and_then(Autocommit::unlocked_warning)
    }

    /// Reload the workspace from its durable files if the last save failed, and
    /// return whether it did.
    ///
    /// The failed request is first cut off the append log. No checkpoint is written,
    /// so this works on a full disk. On error the workspace stays in the failed
    /// state and the call can be repeated.
    pub fn recover_failed_save(&mut self) -> Result<bool> {
        match &mut self.autocommit {
            Some(autocommit) => autocommit.recover(&mut self.state),
            None => Ok(false),
        }
    }

    fn ensure_no_failed_save(&self) -> Result<()> {
        self.autocommit
            .as_ref()
            .map_or(Ok(()), Autocommit::ensure_no_failed_save)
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
}
