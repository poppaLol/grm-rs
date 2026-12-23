//! The advisory lock of a local workspace.
//!
//! Every autocommit session holds an exclusive lock on the workspace for as long
//! as it lives, and the storage format migration runner takes the same lock, so
//! a migration never runs under a session that would write the old format back.
//!
//! The lock is taken on a dedicated file beside the checkpoint,
//! `<workspace file>.lock`, and not on the checkpoint itself: every save
//! replaces the checkpoint by an atomic rename, and a lock on a file that has been
//! renamed over guards nothing. The lock file is never replaced or removed, and
//! it holds no data; a leftover lock file means nothing on its own.
//!
//! The lock is advisory: it keeps out other GRM runtimes, not other programs.
//! It uses the operating system's whole-file lock (`flock` on Unix,
//! `LockFileEx` on Windows), which the operating system releases when the
//! process ends, so a crashed session never leaves a workspace locked. Two
//! sessions in the same process conflict as well.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use crate::fsutil::lock_path;
use crate::{GrmError, Result};

/// An exclusive lock on a local workspace, released when dropped.
#[derive(Debug)]
pub(crate) struct WorkspaceLock {
    _file: File,
    /// The lock file, canonicalized when possible, to tell whether two
    /// workspace paths share a lock.
    path: PathBuf,
}

/// How a lock attempt ended when it did not fail.
pub(crate) enum LockAttempt {
    Locked(WorkspaceLock),
    /// The file system does not support file locks.
    Unsupported(io::Error),
}

impl WorkspaceLock {
    /// Take the lock of the workspace at `workspace` without waiting.
    ///
    /// Fails with [`GrmError::WorkspaceInUse`] when another session or migration
    /// holds it.
    pub(crate) fn try_acquire(workspace: &Path) -> Result<LockAttempt> {
        let path = lock_path(workspace);
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|err| {
                GrmError::Backend(format!(
                    "failed to open workspace lock file '{}': {err}",
                    path.display()
                ))
            })?;
        match file.try_lock() {
            Ok(()) => Ok(LockAttempt::Locked(Self {
                _file: file,
                path: std::fs::canonicalize(&path).unwrap_or(path),
            })),
            Err(TryLockError::WouldBlock) => Err(GrmError::WorkspaceInUse(format!(
                "'{}' is open in another autocommit session or format migration, which holds \
                 its lock file '{}'; close it first",
                workspace.display(),
                path.display()
            ))),
            Err(TryLockError::Error(err)) if err.kind() == io::ErrorKind::Unsupported => {
                Ok(LockAttempt::Unsupported(err))
            }
            Err(TryLockError::Error(err)) => Err(GrmError::Backend(format!(
                "failed to lock workspace lock file '{}': {err}",
                path.display()
            ))),
        }
    }

    /// Take the lock, and fail when the file system cannot lock files: for work
    /// that is only safe while nothing else writes the workspace.
    pub(crate) fn acquire_required(workspace: &Path) -> Result<Self> {
        match Self::try_acquire(workspace)? {
            LockAttempt::Locked(lock) => Ok(lock),
            LockAttempt::Unsupported(err) => Err(GrmError::Backend(format!(
                "cannot lock '{}' because its file system does not support file locks ({err}); \
                 refusing to run without the workspace lock",
                lock_path(workspace).display()
            ))),
        }
    }

    /// Whether this lock is the lock of the workspace at `workspace`.
    pub(crate) fn covers(&self, workspace: &Path) -> bool {
        let path = lock_path(workspace);
        std::fs::canonicalize(&path).unwrap_or(path) == self.path
    }
}
