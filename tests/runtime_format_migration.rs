//! The storage format migration runner and its 0-to-1 plan (ADR 0015, section 4).
//!
//! Workspaces start from the version-0 fixtures in
//! `tests/fixtures/storage-format-v0/`, written by the runtime that predates
//! format versions. "Same data" is checked by comparing the interchange export
//! of the workspace before and after.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use grm_rs::runtime::test_hooks;
use grm_rs::runtime::{FormatMigrationStop, upgrade_storage_format_until};
use grm_rs::{
    Autocommit, CliSession, DurabilityFormat, DurableOperation, GrmError, MigrationOperator,
    SessionState, StorageFormat, StoredNode, Workspace, WorkspaceCreateOptions,
    upgrade_storage_format,
};
use serde_json::Value;
use tempfile::{TempDir, tempdir};

const FORMATS: [(DurabilityFormat, &str); 2] = [
    (DurabilityFormat::Json, "json"),
    (DurabilityFormat::Binary, "bin"),
];

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/storage-format-v0")
        .join(name)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

fn log_of(path: &Path) -> PathBuf {
    with_suffix(path, ".log")
}

fn backup_of(path: &Path) -> PathBuf {
    with_suffix(path, ".bak")
}

fn migrations_of(path: &Path) -> PathBuf {
    with_suffix(path, ".migrations.jsonl")
}

fn backups_of(path: &Path) -> PathBuf {
    with_suffix(path, ".format-backups")
}

/// A version-0 workspace from fixture `name`, with its log if it has one.
fn workspace_from_fixture(dir: &TempDir, name: &str, ext: &str) -> PathBuf {
    let path = dir.path().join(format!("workspace.{ext}"));
    fs::copy(fixture_path(&format!("{name}.{ext}")), &path).unwrap();
    let log = fixture_path(&format!("{name}.{ext}.log"));
    if log.exists() {
        fs::copy(log, log_of(&path)).unwrap();
    }
    path
}

fn ada() -> MigrationOperator {
    MigrationOperator::claimed("ada")
}

/// What the workspace holds, as its interchange export.
fn data(format: DurabilityFormat, path: &Path) -> Value {
    Workspace::load(format, path)
        .unwrap()
        .state()
        .export_value()
        .unwrap()
}

fn storage_format(format: DurabilityFormat, path: &Path) -> StorageFormat {
    Workspace::load(format, path)
        .unwrap()
        .state()
        .storage_format()
        .clone()
}

fn v1(migration: &str) -> StorageFormat {
    StorageFormat::V1 {
        migration: Some(migration.to_string()),
    }
}

/// The checkpoint, .bak and .log of a workspace, as bytes (None when absent).
fn workspace_bytes(path: &Path) -> [Option<Vec<u8>>; 3] {
    [path.to_path_buf(), backup_of(path), log_of(path)].map(|file| fs::read(file).ok())
}

fn records(path: &Path) -> Vec<Value> {
    fs::read_to_string(migrations_of(path))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn error_text<T>(result: grm_rs::Result<T>) -> String {
    match result {
        Ok(_) => panic!("expected an error"),
        Err(err) => err.to_string(),
    }
}

#[test]
fn upgrade_folds_a_non_empty_log_and_writes_version_1() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = workspace_from_fixture(&dir, "with-log", ext);
        let before = data(format, &path);
        let original = workspace_bytes(&path);
        assert!(original[2].is_some(), "the fixture has a log");

        let report = upgrade_storage_format(format, &path, &ada()).unwrap();

        assert!(report.migration_id.starts_with("storage-format-0-to-1-"));
        assert_eq!(report.counts.nodes, 4);
        assert_eq!(report.counts.edges, 2);
        assert_eq!(report.counts.node_models, 2);
        assert_eq!(report.counts.edge_models, 2);
        assert!(report.interrupted.is_empty());
        assert!(!log_of(&path).exists(), "the log was folded and cleared");
        assert_eq!(storage_format(format, &path), v1(&report.migration_id));
        assert_eq!(data(format, &path), before, "the data is unchanged");

        // The .bak is version 1 too, and identical to the primary.
        assert_eq!(
            fs::read(backup_of(&path)).unwrap(),
            fs::read(&path).unwrap()
        );

        // The backup folder holds the original files, byte for byte.
        let backup = backups_of(&path).join(&report.migration_id);
        assert_eq!(report.backup_dir, backup);
        assert_eq!(
            report.backup_ref,
            format!("workspace.{ext}.format-backups/{}", report.migration_id)
        );
        let copy = backup.join(format!("workspace.{ext}"));
        assert_eq!(fs::read(&copy).ok(), original[0]);
        assert_eq!(fs::read(backup_of(&copy)).ok(), original[1]);
        assert_eq!(fs::read(log_of(&copy)).ok(), original[2]);
        assert_eq!(data(format, &copy), before, "the backup restores the data");
    }
}

#[test]
fn an_empty_workspace_still_gets_a_backup() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = dir.path().join(format!("empty.{ext}"));
        Workspace::new().enable_autocommit(format, &path).unwrap();
        let original = fs::read(&path).unwrap();

        let report = upgrade_storage_format(format, &path, &ada()).unwrap();

        assert_eq!(report.counts, Default::default());
        let copy = report.backup_dir.join(format!("empty.{ext}"));
        assert_eq!(fs::read(&copy).unwrap(), original);
        assert_eq!(fs::read(backup_of(&copy)).unwrap(), original);
        assert_eq!(storage_format(format, &path), v1(&report.migration_id));
    }
}

#[test]
fn a_failed_backup_leaves_the_workspace_unchanged() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = workspace_from_fixture(&dir, "with-log", ext);
        // A file where the backup folder belongs makes the backup fail.
        fs::write(backups_of(&path), b"in the way").unwrap();
        let original = workspace_bytes(&path);

        let err = error_text(upgrade_storage_format(format, &path, &ada()));

        assert!(err.contains("backup failed"), "{err}");
        assert!(err.contains("unchanged"), "{err}");
        assert_eq!(workspace_bytes(&path), original);
        assert!(!migrations_of(&path).exists(), "nothing was recorded");
        assert_eq!(storage_format(format, &path), StorageFormat::V0);
    }
}

#[test]
fn an_already_version_1_workspace_is_refused_at_preflight() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = workspace_from_fixture(&dir, "populated", ext);
        let first = upgrade_storage_format(format, &path, &ada()).unwrap();
        let upgraded = workspace_bytes(&path);
        let record_lines = records(&path).len();

        let err = error_text(upgrade_storage_format(format, &path, &ada()));

        assert!(err.contains("preflight refused"), "{err}");
        assert!(
            err.contains(&format!(
                "already storage format version 1 (migration {})",
                first.migration_id
            )),
            "{err}"
        );
        assert_eq!(workspace_bytes(&path), upgraded);
        assert_eq!(records(&path).len(), record_lines, "nothing was recorded");
        assert_eq!(
            fs::read_dir(backups_of(&path)).unwrap().count(),
            1,
            "no second backup"
        );
    }
}

#[test]
fn a_workspace_that_only_loads_from_its_backup_is_refused() {
    let (format, ext) = FORMATS[0];
    let dir = tempdir().unwrap();
    let path = workspace_from_fixture(&dir, "populated", ext);
    fs::copy(&path, backup_of(&path)).unwrap();
    fs::write(&path, b"{ damaged").unwrap();

    let err = error_text(upgrade_storage_format(format, &path, &ada()));

    assert!(err.contains("only loads from the .bak copy"), "{err}");
    assert!(!backups_of(&path).exists());
}

#[test]
fn the_migration_log_records_the_run() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = workspace_from_fixture(&dir, "with-log", ext);

        let report = upgrade_storage_format(format, &path, &ada()).unwrap();

        assert_eq!(report.migration_log, migrations_of(&path));
        let records = records(&path);
        assert_eq!(records.len(), 2);
        let (started, finished) = (&records[0], &records[1]);
        assert_eq!(started["status"], "started");
        assert_eq!(finished["status"], "verified");
        for record in [started, finished] {
            assert_eq!(record["migrationId"], report.migration_id.as_str());
            assert_eq!(record["name"], "storage-format-0-to-1");
            assert_eq!(record["kind"], "format");
            assert_eq!(record["fromVersion"], "0");
            assert_eq!(record["toVersion"], "1");
            assert_eq!(record["operator"], "ada");
            assert_eq!(record["operatorSource"], "claimed");
            assert!(record.get("operatorIssuer").is_none());
            assert_eq!(record["runtimeVersion"], env!("CARGO_PKG_VERSION"));
            assert!(record["build"].is_string());
            assert_eq!(record["backupRef"], report.backup_ref.as_str());
            assert_eq!(
                record["counts"],
                serde_json::json!({"nodes": 4, "edges": 2, "nodeModels": 2, "edgeModels": 2})
            );
            assert!(record["startedAt"].as_str().unwrap().ends_with('Z'));
            assert!(record.get("error").is_none());
        }
        assert!(started.get("finishedAt").is_none());
        assert!(finished["finishedAt"].as_str().unwrap().ends_with('Z'));
        assert_eq!(started["startedAt"], finished["startedAt"]);
    }
}

#[test]
fn a_run_that_never_finished_is_reported_by_the_next_run() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = workspace_from_fixture(&dir, "with-log", ext);
        let stopped = upgrade_storage_format_until(
            format,
            &path,
            &ada(),
            FormatMigrationStop::AfterVersion0Checkpoint,
        )
        .unwrap();
        assert_eq!(records(&path).len(), 1, "only the started line");

        let report = upgrade_storage_format(format, &path, &ada()).unwrap();

        assert_eq!(report.interrupted, vec![stopped.migration_id.clone()]);
        assert_ne!(report.migration_id, stopped.migration_id);
        let statuses: Vec<_> = records(&path)
            .iter()
            .map(|record| record["status"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(statuses, ["started", "started", "verified"]);
    }

    // A refusal names the unfinished run as well.
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = workspace_from_fixture(&dir, "with-log", ext);
        let stopped = upgrade_storage_format_until(
            format,
            &path,
            &ada(),
            FormatMigrationStop::AfterVersion1Write,
        )
        .unwrap();

        let err = error_text(upgrade_storage_format(format, &path, &ada()));

        assert!(err.contains("already storage format version 1"), "{err}");
        assert!(
            err.contains(&format!(
                "started and never finished: {}",
                stopped.migration_id
            )),
            "{err}"
        );
    }
}

/// Open `path` the way a service would, and check that it holds `expected`.
fn assert_opens_with(format: DurabilityFormat, path: &Path, expected: &Value) -> StorageFormat {
    assert_eq!(&data(format, path), expected);
    let workspace = Workspace::open_autocommit(format, path).unwrap();
    assert_eq!(&workspace.state().export_value().unwrap(), expected);
    workspace.state().storage_format().clone()
}

#[test]
fn every_crash_point_of_apply_leaves_a_workspace_with_the_same_data() {
    for (format, ext) in FORMATS {
        // Stopped after the version-0 checkpoint: version 0, log folded.
        let dir = tempdir().unwrap();
        let path = workspace_from_fixture(&dir, "with-log", ext);
        let before = data(format, &path);
        let stopped = upgrade_storage_format_until(
            format,
            &path,
            &ada(),
            FormatMigrationStop::AfterVersion0Checkpoint,
        )
        .unwrap();
        assert!(!log_of(&path).exists());
        let folded_bak = fs::read(backup_of(&path)).unwrap();

        // Stopped inside that checkpoint, after the new primary but before the
        // log was cleared: the old log replays over the folded checkpoint.
        let mid = tempdir().unwrap();
        let mid_path = mid.path().join(format!("workspace.{ext}"));
        fs::copy(&path, &mid_path).unwrap();
        fs::copy(
            log_of(&stopped.backup_dir.join(format!("workspace.{ext}"))),
            log_of(&mid_path),
        )
        .unwrap();
        assert_eq!(
            assert_opens_with(format, &mid_path, &before),
            StorageFormat::V0
        );

        assert_eq!(assert_opens_with(format, &path, &before), StorageFormat::V0);

        // Stopped after the version-1 write: version 1, no log.
        let dir = tempdir().unwrap();
        let path = workspace_from_fixture(&dir, "with-log", ext);
        let stopped = upgrade_storage_format_until(
            format,
            &path,
            &ada(),
            FormatMigrationStop::AfterVersion1Write,
        )
        .unwrap();
        assert!(!log_of(&path).exists());
        assert_eq!(
            assert_opens_with(format, &path, &before),
            v1(&stopped.migration_id)
        );

        // Stopped between the version-1 primary and its .bak: the .bak is still
        // the folded version-0 checkpoint.
        let dir = tempdir().unwrap();
        let path = workspace_from_fixture(&dir, "with-log", ext);
        let stopped = upgrade_storage_format_until(
            format,
            &path,
            &ada(),
            FormatMigrationStop::AfterVersion1Write,
        )
        .unwrap();
        fs::write(backup_of(&path), &folded_bak).unwrap();
        assert_eq!(
            assert_opens_with(format, &path, &before),
            v1(&stopped.migration_id)
        );
        // Even if the version-1 primary is then damaged, the .bak has the data.
        let dir = tempdir().unwrap();
        let damaged = dir.path().join(format!("workspace.{ext}"));
        fs::write(&damaged, b"\x00 damaged").unwrap();
        fs::write(backup_of(&damaged), &folded_bak).unwrap();
        assert_eq!(data(format, &damaged), before);
    }
}

#[test]
fn an_upgraded_workspace_opens_and_takes_writes_in_a_version_1_log() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = workspace_from_fixture(&dir, "with-log", ext);
        let report = upgrade_storage_format(format, &path, &ada()).unwrap();

        drop(Workspace::open_autocommit(format, &path).unwrap());
        let mut state = SessionState::new();
        let mut autocommit = Autocommit::resume(&mut state, format, &path).unwrap();
        assert_eq!(autocommit.storage_format(), &v1(&report.migration_id));
        autocommit
            .append(
                &state,
                &[DurableOperation::UpsertNode {
                    node: StoredNode {
                        id: 9,
                        labels: vec!["Tagged".to_string()],
                        props: Default::default(),
                    },
                }],
            )
            .unwrap();
        drop(autocommit);

        let log = fs::read_to_string(log_of(&path)).unwrap();
        let header: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
        assert_eq!(header["grmFormat"]["version"], 1);
        assert_eq!(
            header["grmFormat"]["migration"],
            report.migration_id.as_str()
        );
        assert_eq!(log.lines().count(), 2, "the header and one record");

        let reopened = Workspace::load(format, &path).unwrap();
        assert_eq!(reopened.state().storage_format(), &v1(&report.migration_id));
        assert_eq!(
            reopened.state().runtime_summary().node_count,
            report.counts.nodes + 1
        );
    }
}

#[test]
fn the_lock_refuses_an_upgrade_while_an_autocommit_session_holds_the_workspace() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = workspace_from_fixture(&dir, "with-log", ext);
        let session = Workspace::open_autocommit(format, &path).unwrap();
        let opened = workspace_bytes(&path);

        let result = upgrade_storage_format(format, &path, &ada());

        assert!(
            matches!(result, Err(GrmError::WorkspaceInUse(_))),
            "{result:?}"
        );
        assert_eq!(workspace_bytes(&path), opened);
        assert!(!backups_of(&path).exists());
        assert!(!migrations_of(&path).exists());

        // A second autocommit session is refused the same way.
        assert!(matches!(
            Workspace::open_autocommit(format, &path),
            Err(GrmError::WorkspaceInUse(_))
        ));
        let mut state = SessionState::new();
        assert!(matches!(
            Autocommit::resume(&mut state, format, &path),
            Err(GrmError::WorkspaceInUse(_))
        ));

        // A read-only load does not take the lock.
        assert_eq!(
            Workspace::load(format, &path)
                .unwrap()
                .state()
                .storage_format(),
            &StorageFormat::V0
        );

        drop(session);
        upgrade_storage_format(format, &path, &ada()).unwrap();
    }
}

#[test]
fn enabling_autocommit_again_on_the_same_workspace_keeps_its_lock() {
    let (format, ext) = FORMATS[1];
    let dir = tempdir().unwrap();
    let path = dir.path().join(format!("workspace.{ext}"));
    let mut workspace = Workspace::new();
    workspace.enable_autocommit(format, &path).unwrap();
    workspace.enable_autocommit(format, &path).unwrap();
    let other = dir.path().join(format!("other.{ext}"));
    workspace.enable_autocommit(format, &other).unwrap();
    // The first workspace's lock was released with its autocommit.
    drop(Workspace::open_autocommit(format, &path).unwrap());
    assert!(matches!(
        Workspace::open_autocommit(format, &other),
        Err(GrmError::WorkspaceInUse(_))
    ));
}

#[test]
fn creating_at_version_1_runs_the_recorded_migration() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = dir.path().join(format!("new.{ext}"));

        let workspace = Workspace::create_local(
            &path,
            format,
            WorkspaceCreateOptions::version_1(MigrationOperator::claimed("ada")),
        )
        .unwrap();

        let StorageFormat::V1 {
            migration: Some(migration),
        } = workspace.storage_format().clone()
        else {
            panic!("expected version 1");
        };
        assert_eq!(workspace.state().storage_format(), &v1(&migration));
        let records = records(&path);
        assert_eq!(records.len(), 2);
        assert_eq!(records[1]["status"], "verified");
        assert_eq!(records[1]["migrationId"], migration.as_str());
        assert_eq!(records[1]["counts"]["nodes"], 0);
        let backup = backups_of(&path)
            .join(&migration)
            .join(format!("new.{ext}"));
        assert_eq!(storage_format(format, &backup), StorageFormat::V0);
        drop(workspace);
        assert_eq!(storage_format(format, &path), v1(&migration));
    }
}

#[test]
fn creating_at_version_0_writes_no_record_and_no_backup() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = dir.path().join(format!("new.{ext}"));

        let workspace =
            Workspace::create_local(&path, format, WorkspaceCreateOptions::default()).unwrap();

        assert_eq!(workspace.storage_format(), &StorageFormat::V0);
        assert!(!migrations_of(&path).exists());
        assert!(!backups_of(&path).exists());
        // Byte-identical to a workspace created without options.
        let plain = dir.path().join(format!("plain.{ext}"));
        Workspace::new().enable_autocommit(format, &plain).unwrap();
        assert_eq!(fs::read(&path).unwrap(), fs::read(&plain).unwrap());
    }
}

#[test]
fn unsupported_creation_options_are_refused() {
    let (format, ext) = FORMATS[0];
    let dir = tempdir().unwrap();
    let path = dir.path().join(format!("new.{ext}"));

    let err = error_text(Workspace::create_local(
        &path,
        format,
        WorkspaceCreateOptions {
            format_version: 2,
            operator: Some(ada()),
        },
    ));
    assert!(
        err.contains("storage format version 2 cannot be created"),
        "{err}"
    );

    let err = error_text(Workspace::create_local(
        &path,
        format,
        WorkspaceCreateOptions {
            format_version: 1,
            operator: None,
        },
    ));
    assert!(err.contains("needs an operator"), "{err}");

    let err = error_text(Workspace::create_local(
        &path,
        format,
        WorkspaceCreateOptions::version_1(MigrationOperator::claimed(" ")),
    ));
    assert!(err.contains("operator must be a non-empty name"), "{err}");
    assert!(!path.exists(), "nothing was written");
}

#[test]
fn an_unusable_operator_name_is_refused_before_anything_runs() {
    let (format, ext) = FORMATS[0];
    let dir = tempdir().unwrap();
    let path = workspace_from_fixture(&dir, "populated", ext);
    let original = workspace_bytes(&path);

    for name in ["", " ", "line\nbreak", &"x".repeat(257)] {
        let err = error_text(upgrade_storage_format(
            format,
            &path,
            &MigrationOperator::claimed(name),
        ));
        assert!(err.contains("operator must be a non-empty name"), "{err}");
    }
    assert_eq!(workspace_bytes(&path), original);
    assert!(!backups_of(&path).exists());
}

#[test]
fn an_operator_source_is_recorded_as_given() {
    let (format, ext) = FORMATS[1];
    let dir = tempdir().unwrap();
    let path = workspace_from_fixture(&dir, "populated", ext);

    upgrade_storage_format(
        format,
        &path,
        &MigrationOperator::mtls_certificate("grm-local-ca", "agent-7"),
    )
    .unwrap();

    let record = &records(&path)[1];
    assert_eq!(record["operator"], "agent-7");
    assert_eq!(record["operatorSource"], "mtls-certificate");
    assert_eq!(record["operatorIssuer"], "grm-local-ca");
}

#[test]
fn options_must_match_an_existing_workspace() {
    let options = WorkspaceCreateOptions::version_1(ada());
    options.ensure_matches(&v1("m")).unwrap();
    let err = error_text(options.ensure_matches(&StorageFormat::V0));
    assert!(err.contains("upgrade-format"), "{err}");
    WorkspaceCreateOptions::default()
        .ensure_matches(&StorageFormat::V0)
        .unwrap();
}

// ---------------------------------------------------------------------------
// File systems without file locks, simulated.

#[cfg(unix)]
#[test]
fn autocommit_runs_unlocked_and_says_so_where_the_file_system_cannot_lock() {
    let (format, ext) = FORMATS[0];
    for (name, code) in [
        ("ENOLCK", libc::ENOLCK),
        ("ENOSYS", libc::ENOSYS),
        ("ENOTSUP", libc::ENOTSUP),
    ] {
        let dir = tempdir().unwrap();
        let path = workspace_from_fixture(&dir, "populated", ext);
        test_hooks::simulate_workspace_lock_error(&path, code);

        let workspace =
            Workspace::open_autocommit(format, &path).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert!(workspace.running_unlocked().is_some(), "{name}");
        let warning = workspace.unlocked_warning().unwrap();
        assert!(
            warning.starts_with("warning: autocommit on '")
                && warning.contains("runs without the workspace lock")
                && !warning.contains('\n'),
            "{warning}"
        );
        // A second session is not kept out: there is no lock to hold.
        let mut state = SessionState::new();
        let second = Autocommit::resume(&mut state, format, &path).unwrap();
        assert!(second.running_unlocked().is_some());
        drop((workspace, second));

        // The migration, and creation at version 1, refuse to run without it.
        let opened = workspace_bytes(&path);
        let err = error_text(upgrade_storage_format(format, &path, &ada()));
        assert!(err.contains("does not support file locks"), "{name}: {err}");
        assert_eq!(workspace_bytes(&path), opened);
        let new = dir.path().join(format!("new.{ext}"));
        test_hooks::simulate_workspace_lock_error(&new, code);
        let created =
            Workspace::create_local(&new, format, WorkspaceCreateOptions::version_1(ada()));
        assert!(
            matches!(created, Err(GrmError::FormatMigration(_))),
            "{name}: {:?}",
            created.err()
        );
        assert!(!new.exists());
        // Creation at version 0 runs unlocked and says so.
        let created =
            Workspace::create_local(&new, format, WorkspaceCreateOptions::default()).unwrap();
        assert!(created.running_unlocked().is_some());

        test_hooks::clear_workspace_faults(&path);
        test_hooks::clear_workspace_faults(&new);
        let locked = Workspace::open_autocommit(format, &path).unwrap();
        assert_eq!(locked.running_unlocked(), None);
        assert_eq!(locked.unlocked_warning(), None);
    }
}

#[cfg(unix)]
#[test]
fn other_lock_errors_refuse_autocommit() {
    let (format, ext) = FORMATS[1];
    let dir = tempdir().unwrap();
    let path = workspace_from_fixture(&dir, "populated", ext);
    for code in [libc::EINVAL, libc::EIO, libc::EBADF] {
        test_hooks::simulate_workspace_lock_error(&path, code);
        let result = Workspace::open_autocommit(format, &path);
        assert!(matches!(result, Err(GrmError::Backend(_))), "{code}");
    }
    test_hooks::simulate_workspace_lock_error(&path, libc::EWOULDBLOCK);
    assert!(matches!(
        Workspace::open_autocommit(format, &path),
        Err(GrmError::WorkspaceInUse(_))
    ));
    test_hooks::clear_workspace_faults(&path);
}

#[cfg(unix)]
#[tokio::test]
async fn the_cli_session_warns_when_autocommit_runs_unlocked() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("unlocked.json");
    test_hooks::simulate_workspace_lock_error(&path, libc::ENOLCK);

    let mut session = CliSession::new(Cursor::new(Vec::<u8>::new()), Vec::<u8>::new());
    session
        .handle_command(&format!("session.autocommit --json {}", path.display()))
        .await
        .unwrap();
    session
        .handle_command("session.autocommit status")
        .await
        .unwrap();
    test_hooks::clear_workspace_faults(&path);

    let (_, _, output) = session.into_parts();
    let output = String::from_utf8(output).unwrap();
    assert!(
        output.contains("warning: autocommit on '")
            && output.contains("without the workspace lock"),
        "{output}"
    );
    assert!(
        output.contains("Running without the workspace lock"),
        "{output}"
    );
}

// ---------------------------------------------------------------------------
// A CLI create at version 1 that fails part way.

async fn run(session: &mut CliSession<Cursor<Vec<u8>>, Vec<u8>>, command: &str) {
    session
        .handle_command(command)
        .await
        .unwrap_or_else(|err| panic!("{command}: {err}"));
}

#[tokio::test]
async fn a_failed_version_1_create_turns_off_the_autocommit_it_replaced() {
    for (format, ext) in FORMATS {
        for (stop, on_disk) in [
            (FormatMigrationStop::AfterVersion0Checkpoint, 0),
            (FormatMigrationStop::AfterVersion1Write, 1),
        ] {
            let dir = tempdir().unwrap();
            let path = dir.path().join(format!("workspace.{ext}"));
            let path_arg = path.display();
            let mut session = CliSession::new(Cursor::new(Vec::<u8>::new()), Vec::<u8>::new());
            run(
                &mut session,
                "model.define User userId name:string:required",
            )
            .await;
            run(&mut session, "node.create User name=Ada").await;
            run(
                &mut session,
                &format!("session.autocommit --{ext} {path_arg}"),
            )
            .await;
            run(&mut session, "node.create User name=Bea").await;
            assert!(log_of(&path).exists(), "the change is in the version-0 log");

            test_hooks::fail_workspace_create_after(&path, stop);
            let err = session
                .handle_command(&format!(
                    "session.autocommit --{ext} {path_arg} --format-version 1 --operator ada"
                ))
                .await
                .unwrap_err()
                .to_string();
            test_hooks::clear_workspace_faults(&path);
            assert!(err.contains("has been turned off"), "{err}");
            assert!(
                err.contains(&format!("load, in storage format version {on_disk}")),
                "{err}"
            );

            // Autocommit is off, so a further change stays in memory and the
            // files still load, with the two saved nodes.
            run(&mut session, "node.create User name=Cy").await;
            assert!(!log_of(&path).exists(), "{stop:?}: nothing was appended");
            let reloaded = Workspace::load(format, &path).unwrap();
            assert_eq!(reloaded.state().storage_format().version(), on_disk);
            assert_eq!(reloaded.state().runtime_summary().node_count, 2);

            // The session reloads the files and can autocommit to them again.
            run(&mut session, &format!("session.load --{ext} {path_arg}")).await;
            run(
                &mut session,
                &format!("session.autocommit --{ext} {path_arg}"),
            )
            .await;
            run(&mut session, "node.create User name=Dee").await;
            let reopened = Workspace::open_autocommit(format, &path);
            assert!(matches!(reopened, Err(GrmError::WorkspaceInUse(_))));
            run(&mut session, "session.autocommit off").await;
            let reopened = Workspace::open_autocommit(format, &path).unwrap();
            assert_eq!(reopened.state().storage_format().version(), on_disk);
            assert_eq!(reopened.state().runtime_summary().node_count, 3);

            let (_, _, output) = session.into_parts();
            let output = String::from_utf8(output).unwrap();
            assert!(output.contains("Autocommit disabled."), "{output}");
        }
    }
}

#[tokio::test]
async fn a_create_refused_before_writing_keeps_the_previous_autocommit() {
    let (format, ext) = FORMATS[0];
    let dir = tempdir().unwrap();
    let path = dir.path().join(format!("workspace.{ext}"));
    let path_arg = path.display();
    let mut session = CliSession::new(Cursor::new(Vec::<u8>::new()), Vec::<u8>::new());
    run(
        &mut session,
        "model.define User userId name:string:required",
    )
    .await;
    run(
        &mut session,
        &format!("session.autocommit --{ext} {path_arg}"),
    )
    .await;

    for options in ["--format-version 1", "--format-version 2 --operator ada"] {
        let err = session
            .handle_command(&format!("session.autocommit --{ext} {path_arg} {options}"))
            .await
            .unwrap_err()
            .to_string();
        assert!(!err.contains("turned off"), "{err}");
    }

    run(&mut session, "node.create User name=Ada").await;
    let reloaded = Workspace::load(format, &path).unwrap();
    assert_eq!(reloaded.state().runtime_summary().node_count, 1);
    assert_eq!(reloaded.state().storage_format(), &StorageFormat::V0);
}
