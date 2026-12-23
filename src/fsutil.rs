use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn write_file_atomically(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    let path = path.as_ref();
    let temp_path = atomic_temp_path(path);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)?;
    // Remove the temporary file on any failure: a full disk would otherwise
    // collect one per attempt.
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    written
        .and_then(|()| fs::rename(&temp_path, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&temp_path);
        })?;
    sync_parent_dir(path)
}

pub(crate) fn write_file_atomically_with_backup(
    path: impl AsRef<Path>,
    bytes: &[u8],
) -> io::Result<()> {
    let path = path.as_ref();
    write_file_atomically(path, bytes)?;
    let backup = backup_path(path);
    write_file_atomically(&backup, bytes)?;
    Ok(())
}

#[cfg(unix)]
pub(crate) fn sync_parent_dir(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    OpenOptions::new().read(true).open(parent)?.sync_all()
}

// Windows cannot open a directory as a regular file handle, and NTFS
// persists the rename's metadata without an explicit directory sync.
#[cfg(not(unix))]
pub(crate) fn sync_parent_dir(_path: impl AsRef<Path>) -> io::Result<()> {
    Ok(())
}

pub(crate) fn backup_path(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("grm-data");

    parent.join(format!("{file_name}.bak"))
}

pub(crate) fn log_path(path: impl AsRef<Path>) -> PathBuf {
    companion_path(path, "log")
}

/// The advisory lock file of the workspace at `path`. It is never replaced or
/// removed, unlike the checkpoint, so a lock on it outlives every save.
pub(crate) fn lock_path(path: impl AsRef<Path>) -> PathBuf {
    companion_path(path, "lock")
}

/// The storage format migration log of the workspace at `path`.
pub(crate) fn migration_log_path(path: impl AsRef<Path>) -> PathBuf {
    companion_path(path, "migrations.jsonl")
}

/// The folder that holds the format migration backups of the workspace at `path`.
pub(crate) fn format_backups_path(path: impl AsRef<Path>) -> PathBuf {
    companion_path(path, "format-backups")
}

/// `<file name>.<suffix>` beside `path`.
fn companion_path(path: impl AsRef<Path>, suffix: &str) -> PathBuf {
    let path = path.as_ref();
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("grm-data");

    parent.join(format!("{file_name}.{suffix}"))
}

fn atomic_temp_path(path: &Path) -> PathBuf {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("grm-temp");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();

    parent.join(format!(".{file_name}.tmp-{}-{nonce}", std::process::id()))
}
