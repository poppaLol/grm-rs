use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::{GrmError, Result};

use super::format_migration::{self, CreatePlan, WorkspaceCreateOptions};
use super::workspace_lock::{LockAttempt, WorkspaceLock};
use super::{DurabilityFormat, DurableOperation, SessionState, StorageFormat, durability};

/// Number of appended records after which the interactive session and
/// `Workspace` replace the append log with a checkpoint.
pub(crate) const CHECKPOINT_INTERVAL: usize = 8;

/// Keeps one session saved to a local file: a checkpoint plus an append log.
///
/// Every surface that autocommits shares this type, so they all treat a failed
/// save the same way. The owner applies a change to its `SessionState`, passes the
/// resulting operations to `append`, and calls `recover` before it next uses the
/// state. That keeps a change that was not saved from being read or built on.
///
/// The workspace keeps its storage format: the format of the session it was
/// created from, or of the file it was resumed from. Every checkpoint and log
/// record is written in that format, whatever is loaded into the session.
///
/// An autocommit holds the workspace's advisory lock, `<workspace file>.lock`,
/// for as long as it (or a clone of it) lives. Creating or resuming autocommit on
/// a workspace that another autocommit or a format migration holds fails with
/// [`GrmError::WorkspaceInUse`]. On a file system without file locks it runs
/// unlocked, as before locks existed, and format migrations refuse to run there.
#[derive(Debug, Clone)]
pub struct Autocommit {
    format: DurabilityFormat,
    storage_format: StorageFormat,
    path: PathBuf,
    lock: Option<Arc<WorkspaceLock>>,
    /// Checkpoint after this many appended records, or only on request.
    checkpoint_interval: Option<usize>,
    pending_entries: usize,
    /// Length of the append log up to the last request that was saved in full.
    log_len: u64,
    /// Set when a save fails. The session then holds a change that was not saved,
    /// so it must be reloaded before it is used again.
    save_failed: bool,
    /// Why the last checkpoint failed, until one succeeds. Nothing is lost while
    /// this is set: every change since the last checkpoint is in the append log.
    checkpoint_error: Option<String>,
}

impl Autocommit {
    /// Start autocommit by writing `state` to `path`, replacing what is there.
    ///
    /// The workspace is written in the session's storage format.
    pub fn create(
        state: &SessionState,
        format: DurabilityFormat,
        path: impl AsRef<Path>,
    ) -> Result<Self> {
        Self::create_replacing(state, format, path.as_ref(), None)
    }

    /// [`Autocommit::create`], reusing the lock of `previous` when it is
    /// autocommit on the same workspace, which is being replaced.
    pub(crate) fn create_replacing(
        state: &SessionState,
        format: DurabilityFormat,
        path: &Path,
        previous: Option<&Autocommit>,
    ) -> Result<Self> {
        let lock = lock_workspace(path, previous)?;
        let autocommit = Self::new(format, state.storage_format().clone(), path, lock);
        state.replace_workspace(format, &autocommit.storage_format, &autocommit.path)?;
        Ok(autocommit)
    }

    /// Start autocommit by writing `state` to `path`, replacing what is there, in
    /// the storage format version `options` asks for.
    ///
    /// This is the one entry point every surface uses to create a workspace in a
    /// chosen format. Version 0, or the version the content is already in,
    /// writes the content as it is. Version 1 for version-0 content writes it as
    /// version 0 and then runs the recorded 0-to-1 format migration (backup and
    /// migration log included) before autocommit starts, under the same lock;
    /// `state` is then reloaded from the migrated files. Content cannot be
    /// written in an older version than its own.
    pub fn create_with_options(
        state: &mut SessionState,
        format: DurabilityFormat,
        path: impl AsRef<Path>,
        options: &WorkspaceCreateOptions,
    ) -> Result<Self> {
        Self::create_with_options_replacing(state, format, path.as_ref(), options, None)
    }

    pub(crate) fn create_with_options_replacing(
        state: &mut SessionState,
        format: DurabilityFormat,
        path: &Path,
        options: &WorkspaceCreateOptions,
        previous: Option<&Autocommit>,
    ) -> Result<Self> {
        let operator = match options.plan(state.storage_format())? {
            CreatePlan::Write => return Self::create_replacing(state, format, path, previous),
            CreatePlan::Upgrade(operator) => operator,
        };
        let lock = lock_workspace(path, previous)?.ok_or_else(|| {
            GrmError::FormatMigration(format!(
                "cannot create '{}' in storage format version 1: its file system does not                  support the file lock a format migration needs",
                path.display()
            ))
        })?;
        state.replace_workspace(format, &StorageFormat::V0, path)?;
        format_migration::run_locked(format, path, operator, &lock, None)?;
        let mut migrated = SessionState::new();
        migrated.recover_durable(format, path)?;
        *state = migrated;
        Ok(Self::new(
            format,
            state.storage_format().clone(),
            path,
            Some(lock),
        ))
    }

    /// Load `state` from `path` and continue autocommit there. Writes nothing.
    pub fn resume(
        state: &mut SessionState,
        format: DurabilityFormat,
        path: impl AsRef<Path>,
    ) -> Result<Self> {
        let path = path.as_ref();
        let lock = lock_workspace(path, None)?;
        state.recover_durable(format, path)?;
        let mut autocommit = Self::new(format, state.storage_format().clone(), path, lock);
        autocommit.log_len = autocommit.complete_log_len()?;
        Ok(autocommit)
    }

    fn new(
        format: DurabilityFormat,
        storage_format: StorageFormat,
        path: &Path,
        lock: Option<Arc<WorkspaceLock>>,
    ) -> Self {
        Self {
            format,
            storage_format,
            path: path.to_path_buf(),
            lock,
            checkpoint_interval: None,
            pending_entries: 0,
            log_len: 0,
            save_failed: false,
            checkpoint_error: None,
        }
    }

    /// Checkpoint after every `records` appended records. Without this, the append
    /// log grows until `checkpoint` or `save_all` is called.
    pub fn with_checkpoint_interval(mut self, records: usize) -> Self {
        self.checkpoint_interval = Some(records);
        self
    }

    pub fn format(&self) -> DurabilityFormat {
        self.format
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The workspace's storage format, which every save writes.
    pub fn storage_format(&self) -> &StorageFormat {
        &self.storage_format
    }

    /// Whether the last save failed and the session has not been reloaded since.
    pub fn has_failed_save(&self) -> bool {
        self.save_failed
    }

    /// Why the last checkpoint failed, if none has succeeded since. Every change is
    /// still saved in the append log.
    pub fn checkpoint_error(&self) -> Option<&str> {
        self.checkpoint_error.as_deref()
    }

    /// Save the operations of one request that has been applied to `state`.
    ///
    /// On error `state` must be passed to `recover` before it is used again, which
    /// drops all of them, including any already written. A checkpoint that fails afterwards is not an error,
    /// because the operations are already saved; see `checkpoint_error`.
    pub fn append(&mut self, state: &SessionState, ops: &[DurableOperation]) -> Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        self.ensure_no_failed_save()?;

        match self.append_to_log(state, ops) {
            Ok(log_len) => self.log_len = log_len,
            Err(err) => return Err(self.save_failure(err)),
        }
        self.pending_entries += ops.len();

        if self
            .checkpoint_interval
            .is_some_and(|interval| self.pending_entries >= interval)
        {
            self.checkpoint_error = self.write_checkpoint(state).err().map(|e| e.to_string());
        }
        Ok(())
    }

    /// Save all of `state`, for a change that has no durable operations, such as
    /// loading another file. On error, `state` must be passed to `recover` before it
    /// is used again.
    ///
    /// The workspace keeps its storage format, and `state` takes it on. Content
    /// loaded from a file in an older format is written in the workspace's format,
    /// which stores everything the older one can. Content loaded from a file in a
    /// newer format is refused, because the workspace's format may not be able to
    /// store it, and writing it there would silently move it back to that format.
    pub fn save_all(&mut self, state: &mut SessionState) -> Result<()> {
        let loaded = state.storage_format().version();
        let workspace = self.storage_format.version();
        if loaded > workspace {
            self.save_failed = true;
            return Err(GrmError::StorageFormat(format!(
                "content in storage format version {loaded} cannot be loaded into '{}', \
                 a format version {workspace} workspace; the workspace is unchanged and \
                 will be reloaded before the next operation",
                self.path.display()
            )));
        }
        state.set_storage_format(self.storage_format.clone());
        let written = state.replace_workspace(self.format, &self.storage_format, &self.path);
        self.checkpoint_written(&written);
        written.map_err(|err| self.save_failure(err))?;
        self.save_failed = false;
        Ok(())
    }

    /// Replace the append log with a checkpoint of `state`, whose changes are all
    /// saved already. On error they still are, and the append log is kept.
    pub fn checkpoint(&mut self, state: &SessionState) -> Result<()> {
        self.ensure_no_failed_save()?;
        self.write_checkpoint(state).map_err(|err| {
            GrmError::Backend(format!(
                "checkpoint failed for '{}': {err}. Saved changes are still in the append log.",
                self.path.display()
            ))
        })
    }

    /// Reload `state` from the saved files if the last save failed, and return
    /// whether it did.
    ///
    /// The failed request is first cut off the append log. No checkpoint is written,
    /// so this works on a full disk. On error `state` is unchanged, must still not be
    /// used, and the call can be repeated.
    pub fn recover(&mut self, state: &mut SessionState) -> Result<bool> {
        if !self.save_failed {
            return Ok(false);
        }
        let reload_error = |err: &dyn std::fmt::Display| {
            GrmError::Backend(format!(
                "'{}' could not be reloaded after a failed save: {err}",
                self.path.display()
            ))
        };
        durability::truncate_log(&self.path, self.log_len).map_err(|err| reload_error(&err))?;
        let mut saved = SessionState::new();
        saved
            .recover_durable(self.format, &self.path)
            .map_err(|err| reload_error(&err))?;
        if saved.storage_format() != &self.storage_format {
            return Err(reload_error(&format!(
                "it is now in storage format version {}, but this workspace writes version {}",
                saved.storage_format().version(),
                self.storage_format.version()
            )));
        }
        *state = saved;
        self.save_failed = false;
        Ok(true)
    }

    pub(crate) fn ensure_no_failed_save(&self) -> Result<()> {
        if self.save_failed {
            return Err(GrmError::Backend(format!(
                "'{}' must be reloaded after a failed save before it can be saved again",
                self.path.display()
            )));
        }
        Ok(())
    }

    fn append_to_log(&mut self, state: &SessionState, ops: &[DurableOperation]) -> Result<u64> {
        // Saving the session to this same path elsewhere clears the log.
        self.log_len = self.complete_log_len()?;
        for op in ops {
            state.append_durable_operation_in(&self.storage_format, &self.path, op)?;
        }
        self.complete_log_len()
    }

    fn complete_log_len(&self) -> Result<u64> {
        durability::complete_log_len(&self.path)
            .map_err(|err| GrmError::Backend(format!("failed to inspect append log: {err}")))
    }

    fn write_checkpoint(&mut self, state: &SessionState) -> Result<()> {
        let written = state.save_workspace_in(self.format, &self.storage_format, &self.path);
        self.checkpoint_written(&written);
        written
    }

    fn checkpoint_written(&mut self, written: &Result<()>) {
        if written.is_ok() {
            self.pending_entries = 0;
            self.log_len = 0;
            self.checkpoint_error = None;
        } else if let Ok(log_len) = self.complete_log_len() {
            // The checkpoint may have removed the log before it failed.
            self.log_len = log_len;
        }
    }

    fn save_failure(&mut self, err: GrmError) -> GrmError {
        self.save_failed = true;
        GrmError::Backend(format!(
            "autocommit failed for '{}': {err}. The last saved state will be reloaded before the next operation.",
            self.path.display()
        ))
    }
}

/// The lock for autocommit on `path`: `previous`'s, when it is autocommit on the
/// same workspace, or a new one. `None` when the file system has no file locks.
fn lock_workspace(
    path: &Path,
    previous: Option<&Autocommit>,
) -> Result<Option<Arc<WorkspaceLock>>> {
    if let Some(lock) = previous
        .and_then(|previous| previous.lock.as_ref())
        .filter(|lock| lock.covers(path))
    {
        return Ok(Some(Arc::clone(lock)));
    }
    match WorkspaceLock::try_acquire(path)? {
        LockAttempt::Locked(lock) => Ok(Some(Arc::new(lock))),
        LockAttempt::Unsupported(err) => {
            log::warn!(
                "autocommit on '{}' runs without the workspace lock: {err}",
                path.display()
            );
            Ok(None)
        }
    }
}
