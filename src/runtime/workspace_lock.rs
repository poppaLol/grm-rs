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
        let attempt = match super::test_hooks::simulated_lock_error(workspace) {
            // As the standard library reports them.
            Some(err) if err.kind() == io::ErrorKind::WouldBlock => Err(TryLockError::WouldBlock),
            Some(err) => Err(TryLockError::Error(err)),
            None => file.try_lock(),
        };
        match attempt {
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
            Err(TryLockError::Error(err)) if means_no_file_locks(&err) => {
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

/// Whether a failed lock attempt means that the file system cannot lock files
/// at all, rather than that the lock could not be taken this time.
///
/// Only errors that say so are counted; any other error is a real failure, and
/// autocommit refuses the workspace rather than run unlocked on a guess.
///
/// - `ErrorKind::Unsupported`: the standard library's own fallback on platforms
///   without `flock`, `ENOSYS` (a file system with no lock operation, such as
///   some FUSE file systems), `EOPNOTSUPP`, and Windows'
///   `ERROR_CALL_NOT_IMPLEMENTED`.
/// - `ENOLCK`: NFS without a lock daemon, which cannot grant any lock.
/// - `ENOTSUP`: the file system does not lock this kind of file. On Linux it is
///   `EOPNOTSUPP` and already counted; on Apple platforms it is a separate code.
/// - Windows `ERROR_NOT_SUPPORTED`: a redirector that does not support locking.
///
/// `EINVAL` is not counted. Linux `flock` returns it for an invalid operation,
/// which the standard library's fixed `LOCK_EX | LOCK_NB` never is, and Apple
/// and BSD `flock` return it when the descriptor is not a plain file, which the
/// lock file always is unless something else was put at its path. Neither says
/// the file system cannot lock, so it stays an error. A `WouldBlock` failure
/// never reaches this function: it means the workspace is in use.
fn means_no_file_locks(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    let Some(code) = err.raw_os_error() else {
        return false;
    };
    #[cfg(unix)]
    {
        code == libc::ENOLCK || code == libc::ENOTSUP
    }
    #[cfg(windows)]
    {
        // `ERROR_NOT_SUPPORTED` from `winerror.h`.
        const ERROR_NOT_SUPPORTED: i32 = 50;
        code == ERROR_NOT_SUPPORTED
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = code;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_errors_mean_no_file_locks() {
        assert!(means_no_file_locks(&io::Error::from(
            io::ErrorKind::Unsupported
        )));
        assert!(!means_no_file_locks(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
        assert!(!means_no_file_locks(&io::Error::other("no code")));
    }

    #[cfg(unix)]
    #[test]
    fn unix_lock_errors_are_classified() {
        let raw = io::Error::from_raw_os_error;
        // The file system cannot lock files.
        assert!(means_no_file_locks(&raw(libc::ENOLCK)));
        assert!(means_no_file_locks(&raw(libc::ENOSYS)));
        assert!(means_no_file_locks(&raw(libc::ENOTSUP)));
        assert!(means_no_file_locks(&raw(libc::EOPNOTSUPP)));
        // Real failures.
        assert!(!means_no_file_locks(&raw(libc::EINVAL)));
        assert!(!means_no_file_locks(&raw(libc::EBADF)));
        assert!(!means_no_file_locks(&raw(libc::EIO)));
        assert!(!means_no_file_locks(&raw(libc::EACCES)));
        assert!(!means_no_file_locks(&raw(libc::EWOULDBLOCK)));
    }

    #[cfg(windows)]
    #[test]
    fn windows_lock_errors_are_classified() {
        let raw = io::Error::from_raw_os_error;
        assert!(means_no_file_locks(&raw(50))); // ERROR_NOT_SUPPORTED
        assert!(means_no_file_locks(&raw(120))); // ERROR_CALL_NOT_IMPLEMENTED
        assert!(!means_no_file_locks(&raw(33))); // ERROR_LOCK_VIOLATION
        assert!(!means_no_file_locks(&raw(1))); // ERROR_INVALID_FUNCTION
    }
}
