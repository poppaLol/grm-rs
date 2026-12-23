//! `grm workspace upgrade-format` (ADR 0015).

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use grm_rs::{DurabilityFormat, StorageFormat, Workspace};

fn grm(args: &[&str], envs: &[(&str, &str)], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_grm"))
        .args(args)
        .envs(envs.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    drop(child.stdin.take());
    child.wait_with_output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn records(path: &Path) -> Vec<serde_json::Value> {
    let mut log = path.as_os_str().to_owned();
    log.push(".migrations.jsonl");
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn storage_format(format: DurabilityFormat, path: &Path) -> StorageFormat {
    Workspace::load(format, path)
        .unwrap()
        .storage_format()
        .clone()
}

/// A version-0 JSON workspace with one model and one node.
fn seed(path: &Path) {
    let output = grm(
        &["session"],
        &[],
        &format!(
            "model.define User userId name:string:required\nnode.create User name=Ada\nsession.save --json {}\nsession.exit\n",
            path.display()
        ),
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
}

#[test]
fn upgrade_format_moves_a_workspace_to_version_1_and_refuses_a_second_run() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("memory.json");
    seed(&path);
    let path_arg = path.to_str().unwrap();

    let output = grm(
        &[
            "workspace",
            "upgrade-format",
            "--json",
            path_arg,
            "--operator",
            "ada",
        ],
        &[],
        "",
    );

    assert!(output.status.success(), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(stdout.contains("to storage format version 1"), "{stdout}");
    assert!(
        stdout.contains("Operator: ada (claimed, not verified)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Verified: 1 nodes, 0 edges, 1 node models, 0 edge models."),
        "{stdout}"
    );
    let records = records(&path);
    assert_eq!(records.len(), 2);
    assert_eq!(records[1]["status"], "verified");
    assert_eq!(records[1]["operatorSource"], "claimed");
    let migration = records[1]["migrationId"].as_str().unwrap();
    assert!(
        stdout.contains(&format!("Migration: {migration}")),
        "{stdout}"
    );
    assert_eq!(
        storage_format(DurabilityFormat::Json, &path),
        StorageFormat::V1 {
            migration: Some(migration.to_string())
        }
    );

    let again = grm(
        &[
            "workspace",
            "upgrade-format",
            "--json",
            path_arg,
            "--operator",
            "ada",
        ],
        &[],
        "",
    );
    assert_eq!(again.status.code(), Some(1));
    let stderr = text(&again.stderr);
    assert!(
        stderr.contains("already storage format version 1"),
        "{stderr}"
    );
}

#[test]
fn upgrade_format_requires_an_operator_and_a_target() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("memory.bin");
    let path_arg = path.to_str().unwrap();

    for args in [
        vec!["workspace", "upgrade-format", "--bin", path_arg],
        vec!["workspace", "upgrade-format", "--operator", "ada"],
        vec![
            "workspace",
            "upgrade-format",
            "--bin",
            path_arg,
            "--operator",
        ],
        vec!["workspace", "rename"],
    ] {
        let output = grm(&args, &[], "");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            text(&output.stderr).contains("Usage: grm workspace upgrade-format"),
            "{args:?}"
        );
    }
    assert!(!path.exists());
}

#[test]
fn upgrade_format_refuses_a_workspace_another_process_has_open() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("memory.json");
    seed(&path);
    let before = std::fs::read(&path).unwrap();
    // This test process holds the workspace, as a running service would.
    let open = Workspace::open_autocommit(DurabilityFormat::Json, &path).unwrap();
    let opened = std::fs::read(&path).unwrap();

    let output = grm(
        &[
            "workspace",
            "upgrade-format",
            "--json",
            path.to_str().unwrap(),
            "--operator",
            "ada",
        ],
        &[],
        "",
    );

    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(stderr.contains("workspace in use"), "{stderr}");
    assert_eq!(std::fs::read(&path).unwrap(), opened);
    assert_eq!(opened, before, "opening rewrote version 0 byte for byte");
    let mut log = path.as_os_str().to_owned();
    log.push(".migrations.jsonl");
    assert!(!Path::new(&log).exists());
    drop(open);
}
