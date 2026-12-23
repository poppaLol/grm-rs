//! Storage format versions 0 and 1 (ADR 0015, section 2).
//!
//! Version 0 must stay byte-for-byte what the runtime wrote before format
//! versions existed. The fixtures in `tests/fixtures/storage-format-v0/` were
//! written by that runtime (see the README there), together with what it writes
//! after opening each one. Writing the same bytes here is also what shows that an
//! older runtime can still open a version-0 workspace this runtime has touched.
//!
//! Version 1 files are built here by hand from the specification, because
//! nothing in the runtime writes version 1 from scratch yet. Tests never compare
//! the runtime version or build in a header: they differ between builds.

#[path = "fixtures/storage-format-v0/generator/scenario.rs"]
mod scenario;

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use grm_rs::{
    Autocommit, CliSession, DurabilityFormat, DurableOperation, SessionState, StorageFormat,
    StoredNode, Workspace,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

const MAGIC: [u8; 8] = *b"GRM-FMT\x89";
const MIGRATION: &str = "migration-0001";

const FORMATS: [(DurabilityFormat, &str); 2] = [
    (DurabilityFormat::Json, "json"),
    (DurabilityFormat::Binary, "bin"),
];

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/storage-format-v0")
        .join(name)
}

fn fixture(name: &str) -> Vec<u8> {
    fs::read(fixture_path(name)).unwrap_or_else(|err| panic!("fixture {name}: {err}"))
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

/// Copy a fixture checkpoint, and its log if it has one, into `dir`.
fn copy_fixture(dir: &TempDir, name: &str) -> PathBuf {
    let target = dir.path().join(name);
    fs::copy(fixture_path(name), &target).unwrap();
    let log = log_of(&fixture_path(name));
    if log.exists() {
        fs::copy(log, log_of(&target)).unwrap();
    }
    target
}

fn error_text<T>(result: grm_rs::Result<T>) -> String {
    match result {
        Ok(_) => panic!("expected an error"),
        Err(err) => err.to_string(),
    }
}

fn node_count(state: &SessionState) -> u64 {
    state.runtime_summary().node_count
}

fn v1() -> StorageFormat {
    StorageFormat::V1 {
        migration: Some(MIGRATION.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Building version-1 files from the specification.

fn json_header(version: u32, migration: &str) -> Value {
    json!({
        "version": version,
        "runtimeVersion": "0.0.0-test",
        "build": "test",
        "migration": migration,
    })
}

/// A version-1 binary checkpoint around a version-0 payload.
fn binary_v1(version: u32, migration: &str, payload: &[u8]) -> Vec<u8> {
    let header = serde_json::to_vec(&json!({
        "runtimeVersion": "0.0.0-test",
        "build": "test",
        "migration": migration,
    }))
    .unwrap();
    let mut bytes = MAGIC.to_vec();
    bytes.extend_from_slice(&version.to_le_bytes());
    bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(payload);
    bytes
}

/// A version-1 JSON checkpoint around a version-0 payload.
fn json_v1(version: u32, migration: &str, payload: &[u8]) -> Vec<u8> {
    let workspace: Value = serde_json::from_slice(payload).unwrap();
    serde_json::to_vec_pretty(&json!({
        "grmFormat": json_header(version, migration),
        "workspace": workspace,
    }))
    .unwrap()
}

fn checkpoint_v1(ext: &str, version: u32, migration: &str, payload: &[u8]) -> Vec<u8> {
    match ext {
        "json" => json_v1(version, migration, payload),
        _ => binary_v1(version, migration, payload),
    }
}

fn wal_header_line(version: u32, migration: &str) -> Vec<u8> {
    let mut line =
        serde_json::to_vec(&json!({ "grmFormat": json_header(version, migration) })).unwrap();
    line.push(b'\n');
    line
}

/// Split a version-1 checkpoint written by the runtime into its header and its
/// version-0 payload, checking the parts that do not vary between builds.
fn split_v1(ext: &str, bytes: &[u8]) -> (Value, Vec<u8>) {
    if ext == "json" {
        let mut file: Value = serde_json::from_slice(bytes).unwrap();
        let object = file.as_object_mut().unwrap();
        assert_eq!(
            object.keys().collect::<Vec<_>>(),
            ["grmFormat", "workspace"],
            "a version-1 JSON checkpoint has exactly a header and a workspace"
        );
        let header = object.remove("grmFormat").unwrap();
        let payload = serde_json::to_vec(&object.remove("workspace").unwrap()).unwrap();
        assert_eq!(header["version"], 1);
        return (header, payload);
    }
    assert_eq!(&bytes[..8], &MAGIC, "binary magic");
    assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 1);
    let header_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let header: Value = serde_json::from_slice(&bytes[16..16 + header_len]).unwrap();
    assert!(
        header.get("version").is_none(),
        "the binary header holds the version outside the JSON"
    );
    (header, bytes[16 + header_len..].to_vec())
}

fn assert_header(header: &Value, migration: &str) {
    assert_eq!(header["migration"], migration);
    assert!(header["runtimeVersion"].is_string());
    assert!(header["build"].is_string());
}

/// The version-0 payload, normalized so JSON can be compared as values.
fn normalized_payload(ext: &str, payload: &[u8]) -> Vec<u8> {
    if ext == "json" {
        let value: Value = serde_json::from_slice(payload).unwrap();
        serde_json::to_vec(&value).unwrap()
    } else {
        payload.to_vec()
    }
}

// ---------------------------------------------------------------------------
// Version 0: byte compatibility with the runtime before format versions.

#[test]
fn opening_each_version_0_fixture_writes_what_main_wrote() {
    for (format, ext) in FORMATS {
        for name in ["empty", "populated", "with-log", "torn-log"] {
            let dir = tempdir().unwrap();
            let path = copy_fixture(&dir, &format!("{name}.{ext}"));
            let expected = fixture(&format!("{name}.after-open.{ext}"));

            let workspace = Workspace::open_autocommit(format, &path).unwrap();
            assert_eq!(workspace.state().storage_format(), &StorageFormat::V0);
            assert_eq!(
                fs::read(&path).unwrap(),
                expected,
                "{name}.{ext} checkpoint"
            );
            assert_eq!(
                fs::read(backup_of(&path)).unwrap(),
                expected,
                "{name}.{ext} backup"
            );
            assert!(!log_of(&path).exists(), "{name}.{ext} log is folded in");
            drop(workspace);

            // Opening what this runtime wrote changes nothing.
            Workspace::open_autocommit(format, &path).unwrap();
            assert_eq!(fs::read(&path).unwrap(), expected, "{name}.{ext} reopened");
        }
    }
}

#[test]
fn every_version_0_save_writes_what_main_wrote() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let expected = fixture(&format!("populated.after-open.{ext}"));
        let workspace = Workspace::open(format, fixture_path(&format!("with-log.{ext}"))).unwrap();

        let saved = dir.path().join(format!("saved.{ext}"));
        workspace.save(format, &saved).unwrap();
        assert_eq!(fs::read(&saved).unwrap(), expected, "Workspace::save {ext}");

        let state_saved = dir.path().join(format!("state-saved.{ext}"));
        match format {
            DurabilityFormat::Json => workspace.state().save_to_json(&state_saved).unwrap(),
            DurabilityFormat::Binary => workspace.state().save_to_binary(&state_saved).unwrap(),
        }
        assert_eq!(fs::read(&state_saved).unwrap(), expected, "save_to_* {ext}");
    }
}

#[test]
fn a_new_workspace_is_byte_identical_to_mains_empty_file() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = dir.path().join(format!("new.{ext}"));
        let mut workspace = Workspace::new();
        workspace.enable_autocommit(format, &path).unwrap();
        assert_eq!(workspace.state().storage_format(), &StorageFormat::V0);
        assert_eq!(fs::read(&path).unwrap(), fixture(&format!("empty.{ext}")));
        assert_eq!(
            fs::read(backup_of(&path)).unwrap(),
            fixture(&format!("empty.{ext}"))
        );
    }
}

#[test]
fn log_appends_are_byte_identical_to_mains() {
    let expected = fixture("all-operations.log");
    for (format, ext) in FORMATS {
        // Through the session.
        let dir = tempdir().unwrap();
        let path = dir.path().join(format!("appended.{ext}"));
        let state = SessionState::new();
        state.checkpoint_durable(format, &path).unwrap();
        for op in scenario::all_operations() {
            state.append_durable_operation(&path, &op).unwrap();
        }
        assert_eq!(
            fs::read(log_of(&path)).unwrap(),
            expected,
            "session appends {ext}"
        );

        // Through autocommit, one request at a time.
        let path = dir.path().join(format!("autocommit.{ext}"));
        let state = SessionState::new();
        let mut autocommit = Autocommit::create(&state, format, &path).unwrap();
        for op in scenario::all_operations() {
            autocommit.append(&state, &[op]).unwrap();
        }
        assert_eq!(
            fs::read(log_of(&path)).unwrap(),
            expected,
            "autocommit appends {ext}"
        );
    }
}

#[test]
fn a_torn_record_after_a_header_free_log_is_cut_off_before_the_next_append() {
    let dir = tempdir().unwrap();
    let path = copy_fixture(&dir, "torn-log.json");
    let state = SessionState::new();
    let op = DurableOperation::DeleteNode { id: 4 };
    state.append_durable_operation(&path, &op).unwrap();

    let mut expected = fixture("with-log.json.log");
    expected.extend_from_slice(b"{\"DeleteNode\":{\"id\":4}}\n");
    assert_eq!(fs::read(log_of(&path)).unwrap(), expected);
}

// ---------------------------------------------------------------------------
// Version 1.

#[test]
fn version_1_round_trips_and_keeps_its_migration_id() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = dir.path().join(format!("v1.{ext}"));
        let payload = fixture(&format!("populated.{ext}"));
        fs::write(&path, checkpoint_v1(ext, 1, MIGRATION, &payload)).unwrap();

        // Opening loads it as version 1 and checkpoints it as version 1.
        let workspace = Workspace::open_autocommit(format, &path).unwrap();
        assert_eq!(workspace.state().storage_format(), &v1());
        assert_eq!(node_count(workspace.state()), 4);
        let written = fs::read(&path).unwrap();
        assert_eq!(fs::read(backup_of(&path)).unwrap(), written);
        let (header, written_payload) = split_v1(ext, &written);
        assert_header(&header, MIGRATION);
        assert_eq!(
            normalized_payload(ext, &written_payload),
            normalized_payload(ext, &payload),
            "the payload is the unchanged version-0 layout"
        );
        drop(workspace);

        // A new log starts with the header, written with its first record.
        let mut state = SessionState::new();
        let mut autocommit = Autocommit::resume(&mut state, format, &path).unwrap();
        assert_eq!(autocommit.storage_format(), &v1());
        let added = DurableOperation::UpsertNode {
            node: StoredNode {
                id: 6,
                labels: vec!["Tagged".to_string()],
                props: Default::default(),
            },
        };
        autocommit
            .append(&state, std::slice::from_ref(&added))
            .unwrap();
        autocommit
            .append(&state, &[DurableOperation::DeleteNode { id: 4 }])
            .unwrap();
        let log = fs::read(log_of(&path)).unwrap();
        let mut lines = log.split_inclusive(|byte| *byte == b'\n');
        let header_line: Value = serde_json::from_slice(lines.next().unwrap()).unwrap();
        assert_eq!(header_line.as_object().unwrap().len(), 1);
        assert_eq!(header_line["grmFormat"]["version"], 1);
        assert_header(&header_line["grmFormat"], MIGRATION);
        assert_eq!(lines.next().unwrap(), {
            let mut record = serde_json::to_vec(&added).unwrap();
            record.push(b'\n');
            record
        });
        assert_eq!(lines.next().unwrap(), b"{\"DeleteNode\":{\"id\":4}}\n");
        assert!(lines.next().is_none());

        // The log replays, and the workspace stays version 1.
        let reopened = Workspace::load(format, &path).unwrap();
        assert_eq!(reopened.state().storage_format(), &v1());
        assert_eq!(node_count(reopened.state()), 4);
        // The autocommit holds the workspace lock until it is dropped.
        drop(autocommit);
        let reopened = Workspace::open_autocommit(format, &path).unwrap();
        assert!(!log_of(&path).exists());
        assert_eq!(reopened.state().storage_format(), &v1());
        let (header, _) = split_v1(ext, &fs::read(&path).unwrap());
        assert_header(&header, MIGRATION);
    }
}

#[test]
fn version_1_saves_to_a_new_path_stay_version_1() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = dir.path().join(format!("v1.{ext}"));
        let payload = fixture(&format!("populated.{ext}"));
        fs::write(&path, checkpoint_v1(ext, 1, MIGRATION, &payload)).unwrap();
        let workspace = Workspace::open(format, &path).unwrap();

        for (save_format, save_ext) in FORMATS {
            let saved = dir.path().join(format!("saved-from-{ext}.{save_ext}"));
            workspace.save(save_format, &saved).unwrap();
            let (header, _) = split_v1(save_ext, &fs::read(&saved).unwrap());
            assert_header(&header, MIGRATION);
            let reloaded = Workspace::load(save_format, &saved).unwrap();
            assert_eq!(reloaded.state().storage_format(), &v1());
        }

        // A session snapshot keeps the format too.
        let snapshot = workspace.state().snapshot();
        assert_eq!(snapshot.storage_format(), &v1());
    }
}

#[tokio::test]
async fn cli_session_save_follows_the_loaded_format() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("v1.json");
    fs::write(&path, json_v1(1, MIGRATION, &fixture("populated.json"))).unwrap();
    let saved = dir.path().join("saved.bin");

    let mut session = CliSession::new(Cursor::new(Vec::<u8>::new()), Vec::<u8>::new());
    session
        .handle_command(&format!("session.load --json {}", path.display()))
        .await
        .unwrap();
    session
        .handle_command(&format!("session.save --bin {}", saved.display()))
        .await
        .unwrap();
    let (header, _) = split_v1("bin", &fs::read(&saved).unwrap());
    assert_header(&header, MIGRATION);
}

// ---------------------------------------------------------------------------
// Refusals.

fn assert_unsupported(err: &str, path: &Path, version: u32) {
    assert!(
        err.contains(&path.display().to_string()),
        "names the file: {err}"
    );
    assert!(
        err.contains(&format!("version {version}")),
        "names the version: {err}"
    );
    assert!(
        err.contains("0 (no header) and 1"),
        "names the supported versions: {err}"
    );
}

#[test]
fn an_unknown_checkpoint_version_is_refused_even_with_a_valid_backup() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = dir.path().join(format!("v99.{ext}"));
        let primary = match ext {
            // A layout this runtime does not know, under a header it can read.
            "json" => serde_json::to_vec(&json!({
                "grmFormat": { "version": 99 },
                "workspace": { "something": "else" },
            }))
            .unwrap(),
            _ => {
                let mut bytes = MAGIC.to_vec();
                bytes.extend_from_slice(&99u32.to_le_bytes());
                bytes.extend_from_slice(b"anything at all");
                bytes
            }
        };
        fs::write(&path, &primary).unwrap();
        fs::write(backup_of(&path), fixture(&format!("populated.{ext}"))).unwrap();

        assert_unsupported(&error_text(Workspace::load(format, &path)), &path, 99);
        assert_unsupported(
            &error_text(Workspace::open_autocommit(format, &path)),
            &path,
            99,
        );
        let mut state = SessionState::new();
        assert_unsupported(&error_text(state.load_workspace(format, &path)), &path, 99);
        assert_eq!(node_count(&state), 0, "nothing was loaded");
        assert_eq!(fs::read(&path).unwrap(), primary, "the file is untouched");
    }
}

#[test]
fn an_unknown_json_version_is_refused_whatever_the_rest_of_the_file_holds() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("v99.json");
    // Top-level fields that a version-0 reader would choke on.
    fs::write(
        &path,
        br#"{"grmFormat":{"version":99,"future":true},"graph":[1,2,3],"catalog":null}"#,
    )
    .unwrap();
    fs::write(backup_of(&path), fixture("populated.json")).unwrap();
    assert_unsupported(
        &error_text(Workspace::load(DurabilityFormat::Json, &path)),
        &path,
        99,
    );
}

#[test]
fn an_unknown_backup_version_is_refused_too() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let path = dir.path().join(format!("damaged.{ext}"));
        fs::write(&path, b"damaged").unwrap();
        let backup = backup_of(&path);
        fs::write(
            &backup,
            checkpoint_v1(ext, 99, MIGRATION, &fixture(&format!("populated.{ext}"))),
        )
        .unwrap();
        assert_unsupported(&error_text(Workspace::load(format, &path)), &backup, 99);
    }
}

#[test]
fn an_unknown_log_version_is_refused() {
    for (format, ext) in FORMATS {
        for checkpoint in [
            fixture(&format!("with-log.{ext}")),
            checkpoint_v1(ext, 1, MIGRATION, &fixture(&format!("with-log.{ext}"))),
        ] {
            let dir = tempdir().unwrap();
            let path = dir.path().join(format!("workspace.{ext}"));
            fs::write(&path, &checkpoint).unwrap();
            fs::copy(&path, backup_of(&path)).unwrap();
            let mut log = wal_header_line(99, MIGRATION);
            log.extend_from_slice(&fixture(&format!("with-log.{ext}.log")));
            fs::write(log_of(&path), &log).unwrap();

            assert_unsupported(
                &error_text(Workspace::load(format, &path)),
                &log_of(&path),
                99,
            );
            assert_unsupported(
                &error_text(Workspace::open_autocommit(format, &path)),
                &log_of(&path),
                99,
            );
            assert_eq!(
                fs::read(&path).unwrap(),
                checkpoint,
                "the checkpoint is untouched"
            );
            assert_eq!(
                fs::read(log_of(&path)).unwrap(),
                log,
                "the log is untouched"
            );
        }
    }
}

#[test]
fn a_log_that_does_not_match_its_checkpoint_format_is_refused() {
    for (format, ext) in FORMATS {
        let v0_checkpoint = fixture(&format!("with-log.{ext}"));
        let v1_checkpoint = checkpoint_v1(ext, 1, MIGRATION, &v0_checkpoint);
        let records = fixture(&format!("with-log.{ext}.log"));
        let with_header = |migration: &str| {
            let mut log = wal_header_line(1, migration);
            log.extend_from_slice(&records);
            log
        };
        let cases = [
            (
                "header log beside a version-0 checkpoint",
                &v0_checkpoint,
                with_header(MIGRATION),
            ),
            (
                "headerless log beside a version-1 checkpoint",
                &v1_checkpoint,
                records.clone(),
            ),
            (
                "another migration's log",
                &v1_checkpoint,
                with_header("migration-0002"),
            ),
        ];
        for (case, checkpoint, log) in cases {
            let dir = tempdir().unwrap();
            let path = dir.path().join(format!("workspace.{ext}"));
            fs::write(&path, checkpoint).unwrap();
            fs::write(log_of(&path), &log).unwrap();

            let err = error_text(Workspace::open_autocommit(format, &path));
            assert!(
                err.contains(&log_of(&path).display().to_string()),
                "{case}: {err}"
            );
            assert!(err.contains("has not been replayed"), "{case}: {err}");
            assert_eq!(
                &fs::read(&path).unwrap(),
                checkpoint,
                "{case}: checkpoint untouched"
            );
            assert_eq!(
                fs::read(log_of(&path)).unwrap(),
                log,
                "{case}: log untouched"
            );
        }

        // The matching log replays.
        let dir = tempdir().unwrap();
        let path = dir.path().join(format!("workspace.{ext}"));
        fs::write(&path, &v1_checkpoint).unwrap();
        fs::write(log_of(&path), with_header(MIGRATION)).unwrap();
        let workspace = Workspace::load(format, &path).unwrap();
        assert_eq!(node_count(workspace.state()), 4);
    }
}

#[test]
fn a_truncated_binary_header_is_rejected() {
    let payload = fixture("populated.bin");
    let full = binary_v1(1, MIGRATION, &payload);
    let header_end = 16 + u32::from_le_bytes(full[12..16].try_into().unwrap()) as usize;
    let mut oversized = full.clone();
    oversized[12..16].copy_from_slice(&(64 * 1024 + 1u32).to_le_bytes());
    let mut bad_json = full.clone();
    bad_json[16] = b'[';

    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("magic only", full[..8].to_vec()),
        ("part of the version", full[..10].to_vec()),
        ("no header length", full[..12].to_vec()),
        ("part of the header length", full[..14].to_vec()),
        ("part of the header", full[..header_end - 3].to_vec()),
        ("no payload", full[..header_end].to_vec()),
        ("part of the payload", full[..full.len() - 5].to_vec()),
        ("header longer than allowed", oversized),
        ("header that is not JSON", bad_json),
    ];
    for (case, bytes) in cases {
        let dir = tempdir().unwrap();
        let path = dir.path().join("truncated.bin");
        fs::write(&path, &bytes).unwrap();
        // Rejected as a damaged file, as a damaged version-0 file with no backup is.
        let err = error_text(Workspace::open_autocommit(DurabilityFormat::Binary, &path));
        assert!(
            err.starts_with("cannot load from file: failed to"),
            "{case}: {err}"
        );
        assert!(!err.contains("storage format version"), "{case}: {err}");
        assert_eq!(fs::read(&path).unwrap(), bytes, "{case}: untouched");
    }
}

#[test]
fn a_damaged_version_1_checkpoint_falls_back_to_its_backup_like_any_other() {
    let payload = fixture("populated.bin");
    let full = binary_v1(1, MIGRATION, &payload);
    let dir = tempdir().unwrap();
    let path = dir.path().join("damaged.bin");
    fs::write(&path, &full[..20]).unwrap();
    fs::write(backup_of(&path), &full).unwrap();

    let workspace = Workspace::load(DurabilityFormat::Binary, &path).unwrap();
    assert_eq!(workspace.state().storage_format(), &v1());
    assert_eq!(node_count(workspace.state()), 4);
}

#[test]
fn a_newer_format_file_is_not_loaded_into_an_older_format_workspace() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let workspace_path = dir.path().join(format!("workspace.{ext}"));
        let v1_file = dir.path().join(format!("v1.{ext}"));
        fs::write(
            &v1_file,
            checkpoint_v1(ext, 1, MIGRATION, &fixture(&format!("populated.{ext}"))),
        )
        .unwrap();

        let mut state = SessionState::new();
        let mut autocommit = Autocommit::create(&state, format, &workspace_path).unwrap();
        let before = fs::read(&workspace_path).unwrap();

        state.load_workspace(format, &v1_file).unwrap();
        let err = error_text(autocommit.save_all(&mut state));
        assert!(err.contains("storage format version 1"), "{err}");
        assert!(err.contains(&workspace_path.display().to_string()), "{err}");
        assert_eq!(
            fs::read(&workspace_path).unwrap(),
            before,
            "the workspace is unchanged"
        );

        // The loaded content is dropped before the session is used again.
        assert!(autocommit.has_failed_save());
        assert!(autocommit.recover(&mut state).unwrap());
        assert_eq!(state.storage_format(), &StorageFormat::V0);
        assert_eq!(node_count(&state), 0);
    }
}

#[tokio::test]
async fn cli_session_load_refuses_a_newer_format_file_into_an_older_format_workspace() {
    let dir = tempdir().unwrap();
    let workspace_path = dir.path().join("workspace.json");
    let v1_file = dir.path().join("v1.json");
    fs::write(&v1_file, json_v1(1, MIGRATION, &fixture("populated.json"))).unwrap();

    let mut session = CliSession::new(Cursor::new(Vec::<u8>::new()), Vec::<u8>::new());
    session
        .handle_command(&format!(
            "session.autocommit --json {}",
            workspace_path.display()
        ))
        .await
        .unwrap();
    let before = fs::read(&workspace_path).unwrap();
    let err = error_text(
        session
            .handle_command(&format!("session.load --json {}", v1_file.display()))
            .await,
    );
    assert!(err.contains("storage format version 1"), "{err}");
    assert_eq!(fs::read(&workspace_path).unwrap(), before);

    // The next command reloads the workspace as it was.
    session
        .handle_command("session.autocommit status")
        .await
        .unwrap();
    let (state, _, _) = session.into_parts();
    assert_eq!(state.storage_format(), &StorageFormat::V0);
    assert_eq!(node_count(&state), 0);
}

#[test]
fn an_older_format_file_loads_into_a_newer_format_workspace_in_its_format() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let workspace_path = dir.path().join(format!("workspace.{ext}"));
        fs::write(
            &workspace_path,
            checkpoint_v1(ext, 1, MIGRATION, &fixture(&format!("empty.{ext}"))),
        )
        .unwrap();

        let mut state = SessionState::new();
        let mut autocommit = Autocommit::resume(&mut state, format, &workspace_path).unwrap();
        state
            .load_workspace(format, fixture_path(&format!("populated.{ext}")))
            .unwrap();
        assert_eq!(state.storage_format(), &StorageFormat::V0);
        autocommit.save_all(&mut state).unwrap();

        assert_eq!(
            state.storage_format(),
            &v1(),
            "the session takes the workspace's format"
        );
        let written = fs::read(&workspace_path).unwrap();
        let (header, payload) = split_v1(ext, &written);
        assert_header(&header, MIGRATION);
        assert_eq!(
            normalized_payload(ext, &payload),
            normalized_payload(ext, &fixture(&format!("populated.{ext}")))
        );

        // Later records go to a version-1 log.
        autocommit
            .append(&state, &[DurableOperation::DeleteNode { id: 4 }])
            .unwrap();
        // The autocommit holds the workspace lock until it is dropped.
        drop(autocommit);
        let reopened = Workspace::open_autocommit(format, &workspace_path).unwrap();
        assert_eq!(reopened.state().storage_format(), &v1());
        assert_eq!(node_count(reopened.state()), 3);
    }
}

// ---------------------------------------------------------------------------
// Plain saves never move a workspace back to an older format.

/// The checkpoint, .bak and .log at `path`, as bytes (None when absent).
fn files_at(path: &Path) -> [Option<Vec<u8>>; 3] {
    [path.to_path_buf(), backup_of(path), log_of(path)].map(|file| fs::read(file).ok())
}

#[test]
fn a_plain_save_is_refused_over_a_newer_format_workspace() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let target = dir.path().join(format!("v1.{ext}"));
        fs::write(
            &target,
            checkpoint_v1(ext, 1, MIGRATION, &fixture(&format!("populated.{ext}"))),
        )
        .unwrap();
        let before = files_at(&target);

        // A version-0 session, through each plain-save entry point, in either
        // file kind: a JSON save over a binary workspace is refused too.
        let session = SessionState::new();
        for (save_format, _) in FORMATS {
            let err = error_text(session.save_workspace(save_format, &target));
            assert!(
                err.contains("storage format version 1 workspace")
                    && err.contains("nothing was written"),
                "{err}"
            );
        }
        assert!(matches!(
            session.save_to_json(&target),
            Err(grm_rs::GrmError::StorageFormat(_))
        ));
        assert!(session.save_to_binary(&target).is_err());
        assert!(Workspace::new().save(format, &target).is_err());
        assert!(session.checkpoint_durable(format, &target).is_err());

        assert_eq!(files_at(&target), before);
        assert_eq!(
            Workspace::load(format, &target)
                .unwrap()
                .state()
                .storage_format(),
            &v1()
        );
    }
}

#[test]
fn a_plain_save_is_refused_over_an_unknown_newer_format() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let target = dir.path().join(format!("v7.{ext}"));
        fs::write(
            &target,
            checkpoint_v1(ext, 7, MIGRATION, &fixture(&format!("populated.{ext}"))),
        )
        .unwrap();
        let before = files_at(&target);

        let loaded_v1 = Workspace::open(format, copy_v1(&dir, ext)).unwrap();
        let err = error_text(loaded_v1.save(format, &target));
        assert!(err.contains("storage format version 7 workspace"), "{err}");
        assert_eq!(files_at(&target), before);
    }
}

/// A version-1 copy of the populated fixture in `dir`.
fn copy_v1(dir: &TempDir, ext: &str) -> PathBuf {
    let path = dir.path().join(format!("source-v1.{ext}"));
    fs::write(
        &path,
        checkpoint_v1(ext, 1, MIGRATION, &fixture(&format!("populated.{ext}"))),
    )
    .unwrap();
    path
}

#[test]
fn a_plain_save_still_writes_over_the_same_or_an_older_format_a_new_path_and_unknown_files() {
    for (format, ext) in FORMATS {
        let dir = tempdir().unwrap();
        let expected_v0 = fixture(&format!("populated.after-open.{ext}"));
        let v0_session =
            Workspace::open(format, fixture_path(&format!("populated.{ext}"))).unwrap();
        let v1_session = Workspace::open(format, copy_v1(&dir, ext)).unwrap();
        let empty_v0 = |name: &str| {
            let path = dir.path().join(format!("{name}.{ext}"));
            fs::copy(fixture_path(&format!("empty.{ext}")), &path).unwrap();
            path
        };

        // The same format: version 0 over version 0, version 1 over version 1.
        let v0_target = empty_v0("v0-target");
        v0_session.save(format, &v0_target).unwrap();
        assert_eq!(fs::read(&v0_target).unwrap(), expected_v0);
        let v1_target = dir.path().join(format!("v1-target.{ext}"));
        let empty_payload = fixture(&format!("empty.{ext}"));
        fs::write(&v1_target, checkpoint_v1(ext, 1, "older", &empty_payload)).unwrap();
        v1_session.save(format, &v1_target).unwrap();
        let reloaded = Workspace::load(format, &v1_target).unwrap();
        assert_eq!(reloaded.state().storage_format(), &v1());
        assert_eq!(node_count(reloaded.state()), node_count(v1_session.state()));

        // An older format: version 1 over version 0 writes version 1.
        let older = empty_v0("older");
        v1_session.save(format, &older).unwrap();
        let reloaded = Workspace::load(format, &older).unwrap();
        assert_eq!(reloaded.state().storage_format(), &v1());

        // A new path, and a file with no header this runtime recognizes.
        let new_path = dir.path().join(format!("new.{ext}"));
        v0_session.save(format, &new_path).unwrap();
        assert_eq!(fs::read(&new_path).unwrap(), expected_v0);
        let unknown = dir.path().join(format!("unknown.{ext}"));
        fs::write(&unknown, b"not a checkpoint").unwrap();
        v0_session.save(format, &unknown).unwrap();
        assert_eq!(fs::read(&unknown).unwrap(), expected_v0);
    }
}

#[tokio::test]
async fn cli_session_save_over_a_newer_format_workspace_is_refused() {
    let dir = tempdir().unwrap();
    let target = copy_v1(&dir, "json");
    let before = files_at(&target);

    let mut session = CliSession::new(Cursor::new(Vec::<u8>::new()), Vec::<u8>::new());
    session
        .handle_command("model.define User userId name:string:required")
        .await
        .unwrap();
    let err = session
        .handle_command(&format!("session.save --json {}", target.display()))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("nothing was written"), "{err}");
    assert_eq!(files_at(&target), before);
}
