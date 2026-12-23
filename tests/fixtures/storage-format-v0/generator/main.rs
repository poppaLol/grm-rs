//! Writes the storage format version 0 fixtures. See the README beside this
//! directory for the commit it must run against and the exact command.

mod scenario;

use std::fs;
use std::path::{Path, PathBuf};

use grm_rs::{DurabilityFormat, SessionState, Workspace};

fn main() {
    let out = PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("usage: storage_v0_fixtures <output directory>"),
    );
    fs::create_dir_all(&out).unwrap();
    let work = tempfile::tempdir().unwrap();

    for (format, ext) in [
        (DurabilityFormat::Json, "json"),
        (DurabilityFormat::Binary, "bin"),
    ] {
        let dir = work.path().join(ext);
        fs::create_dir_all(&dir).unwrap();

        // A new workspace, as autocommit creates it.
        let empty = dir.join(format!("empty.{ext}"));
        Workspace::new().enable_autocommit(format, &empty).unwrap();
        keep(&empty, &out);
        open_and_keep(format, &empty, &out);

        // A populated checkpoint with no log.
        let populated = dir.join(format!("populated.{ext}"));
        SessionState::new()
            .checkpoint_durable(format, &populated)
            .unwrap();
        append(&populated, &scenario::all_operations());
        Workspace::open_autocommit(format, &populated).unwrap();
        keep(&populated, &out);
        open_and_keep(format, &populated, &out);

        // A schema-only checkpoint with the data in its log.
        let with_log = dir.join(format!("with-log.{ext}"));
        SessionState::new()
            .checkpoint_durable(format, &with_log)
            .unwrap();
        append(&with_log, &scenario::schema_operations());
        Workspace::open_autocommit(format, &with_log).unwrap();
        append(&with_log, &scenario::data_operations());
        keep(&with_log, &out);
        keep(&log_of(&with_log), &out);

        // The same, with half a record after the last complete one.
        let torn = dir.join(format!("torn-log.{ext}"));
        fs::copy(&with_log, &torn).unwrap();
        let mut log = fs::read(log_of(&with_log)).unwrap();
        log.extend_from_slice(scenario::torn_record_fragment());
        fs::write(log_of(&torn), log).unwrap();
        keep(&torn, &out);
        keep(&log_of(&torn), &out);

        open_and_keep(format, &with_log, &out);
        open_and_keep(format, &torn, &out);

        // The log bytes for the whole known sequence, appended from empty.
        let sequence = dir.join(format!("all-operations.{ext}"));
        SessionState::new()
            .checkpoint_durable(format, &sequence)
            .unwrap();
        append(&sequence, &scenario::all_operations());
        let target = out.join("all-operations.log");
        let bytes = fs::read(log_of(&sequence)).unwrap();
        if target.exists() {
            assert_eq!(fs::read(&target).unwrap(), bytes, "log differs by format");
        }
        fs::write(target, bytes).unwrap();
    }
}

fn append(path: &Path, ops: &[grm_rs::DurableOperation]) {
    let state = SessionState::new();
    for op in ops {
        state.append_durable_operation(path, op).unwrap();
    }
}

fn log_of(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap().to_os_string();
    name.push(".log");
    path.with_file_name(name)
}

fn keep(path: &Path, out: &Path) {
    fs::copy(path, out.join(path.file_name().unwrap())).unwrap();
}

/// Open a copy of `path` the way a service opens a workspace, and keep the
/// checkpoint that writes as `<stem>.after-open.<ext>`.
fn open_and_keep(format: DurabilityFormat, path: &Path, out: &Path) {
    let opened = path.with_file_name(format!(
        "{}.after-open.{}",
        path.file_stem().unwrap().to_str().unwrap(),
        path.extension().unwrap().to_str().unwrap()
    ));
    fs::copy(path, &opened).unwrap();
    if log_of(path).exists() {
        fs::copy(log_of(path), log_of(&opened)).unwrap();
    }
    Workspace::open_autocommit(format, &opened).unwrap();
    assert!(!log_of(&opened).exists(), "opening folds the log");
    let mut backup = opened.file_name().unwrap().to_os_string();
    backup.push(".bak");
    assert_eq!(
        fs::read(&opened).unwrap(),
        fs::read(opened.with_file_name(backup)).unwrap(),
        "the backup matches the checkpoint"
    );
    keep(&opened, out);
}
