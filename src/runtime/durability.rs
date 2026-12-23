use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::storage_layout::{
    self, DecodeError, StorageFormat, WalFirstLine, unsupported_version_error,
};
use crate::fsutil::{log_path, sync_parent_dir};
use crate::{GrmError, RuntimeNodeModel, RuntimeRelModel, StoredNode, StoredRel};

/// One change recorded in the append log.
///
/// The log stores the frozen version-0 copy of this type
/// (`storage_layout::v0::Operation`), not this type's own serde form.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DurableOperation {
    RegisterNodeModel { model: RuntimeNodeModel },
    RegisterRelModel { model: RuntimeRelModel },
    UpsertNode { node: StoredNode },
    DeleteNode { id: i64 },
    UpsertRel { rel: StoredRel },
    DeleteRel { id: i64 },
    Batch { ops: Vec<DurableOperation> },
}

/// Append one record to the log and sync it.
///
/// A record is only added after the end of the last complete one, and is cut off
/// again if the append fails. Either way a partial record is never left for a later
/// append to run into, which would make the whole log unreadable.
///
/// The record is written in `format`. A log in a format with a header gets the
/// header line together with its first record, in the same write.
pub(crate) fn append_operation(
    path: &Path,
    entry: &DurableOperation,
    format: &StorageFormat,
) -> io::Result<()> {
    let log_path = log_path(path);
    let invalid = |message: &'static str| io::Error::new(io::ErrorKind::InvalidData, message);
    let mut line = storage_layout::encode_wal_record(entry)
        .map_err(|_| invalid("failed to serialize durable operation"))?;
    line.push(b'\n');

    let log_existed = log_path.exists();
    // Not append mode: Windows does not allow an append-only handle to truncate.
    let mut file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(log_path)?;
    let start = complete_len(&mut file)?;
    file.set_len(start)?;
    file.seek(SeekFrom::Start(start))?;
    if start == 0
        && let Some(mut header) = storage_layout::wal_header_line(format)
            .map_err(|_| invalid("failed to serialize storage format header"))?
    {
        header.append(&mut line);
        line = header;
    }

    file.write_all(&line)
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            if log_existed {
                Ok(())
            } else {
                sync_parent_dir(path)
            }
        })
        .inspect_err(|_| {
            let _ = file.set_len(start).and_then(|()| file.sync_all());
        })
}

/// Length of the append log up to its last complete record, or 0 when there is none.
pub(crate) fn complete_log_len(path: &Path) -> io::Result<u64> {
    match fs::File::open(log_path(path)) {
        Ok(mut file) => complete_len(&mut file),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(err) => Err(err),
    }
}

fn complete_len(file: &mut fs::File) -> io::Result<u64> {
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(0);
    }
    let mut last = [0];
    file.seek(SeekFrom::Start(len - 1))?;
    file.read_exact(&mut last)?;
    if last == *b"\n" {
        return Ok(len);
    }
    // Only after an interrupted append, so reading the whole log is fine.
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(0))?;
    file.read_to_end(&mut bytes)?;
    let complete = bytes.iter().rposition(|byte| *byte == b'\n');
    Ok(complete.map_or(0, |end| end as u64 + 1))
}

/// Drop everything after `len`, which must be the end of a saved record.
///
/// Fails if the log is shorter than `len`: saved records are then missing, and
/// carrying on would hide that.
pub(crate) fn truncate_log(path: &Path, len: u64) -> io::Result<()> {
    let file = match fs::OpenOptions::new().write(true).open(log_path(path)) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound && len == 0 => return Ok(()),
        Err(err) => return Err(err),
    };
    if file.metadata()?.len() < len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "append log is shorter than its last saved record",
        ));
    }
    file.set_len(len)?;
    file.sync_all()
}

pub(crate) fn clear_log(path: &Path) -> io::Result<()> {
    let log_path = log_path(path);
    match fs::remove_file(log_path) {
        Ok(()) => sync_parent_dir(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Read every complete record of the append log beside a checkpoint in `format`.
///
/// The log must be in the same format as its checkpoint: a version-0 log has no
/// header, and a log in any other format starts with that format's header. A log
/// that does not match is refused rather than replayed, because it was not
/// written for this checkpoint. An empty log matches any format.
pub(crate) fn read_operations(
    path: &Path,
    format: &StorageFormat,
) -> crate::Result<Vec<DurableOperation>> {
    let log_path = log_path(path);
    let bytes = match fs::read(&log_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => {
            return Err(crate::error::GrmError::LoadAborted(
                "failed to read durable append log file",
            ));
        }
    };

    let mismatch = |problem: String| {
        GrmError::StorageFormat(format!(
            "append log '{}' {problem}; it was not written for this checkpoint and has not been \
             replayed",
            log_path.display()
        ))
    };

    let mut entries = Vec::new();
    let mut first_line = true;
    let mut start = 0;
    while start < bytes.len() {
        let Some(relative_end) = bytes[start..].iter().position(|byte| *byte == b'\n') else {
            // A final record without a newline may be a torn write. Ignore it:
            // earlier newline-terminated records remain committed replay input.
            break;
        };
        let end = start + relative_end;
        let line = &bytes[start..end];
        start = end + 1;
        if line.iter().all(|byte| byte.is_ascii_whitespace()) {
            continue;
        }
        if std::mem::take(&mut first_line) {
            match storage_layout::read_wal_first_line(line) {
                Ok(WalFirstLine::Header(found)) if found == *format => continue,
                Ok(WalFirstLine::Header(found)) => {
                    return Err(mismatch(if found.version() == format.version() {
                        format!(
                            "is from another migration to storage format version {}",
                            found.version()
                        )
                    } else {
                        format!(
                            "is in storage format version {}, but its checkpoint is in version {}",
                            found.version(),
                            format.version()
                        )
                    }));
                }
                Ok(WalFirstLine::Record) if *format != StorageFormat::V0 => {
                    return Err(mismatch(format!(
                        "has no storage format header, but its checkpoint is in storage format \
                         version {}",
                        format.version()
                    )));
                }
                Ok(WalFirstLine::Record) => {}
                Err(DecodeError::UnsupportedVersion(version)) => {
                    return Err(unsupported_version_error(&log_path, version));
                }
                Err(DecodeError::Corrupt) => {
                    return Err(GrmError::LoadAborted("malformed durable append log header"));
                }
            }
        }
        let entry = storage_layout::decode_wal_record(line).map_err(|_| {
            crate::error::GrmError::LoadAborted("malformed durable append log record")
        })?;
        entries.push(entry);
    }

    Ok(entries)
}
