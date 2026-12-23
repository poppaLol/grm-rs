//! `grm workspace upgrade-format` and the storage format version options of
//! `grm session` (ADR 0015).

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use grm_rs::{DurabilityFormat, StorageFormat, Workspace};
use grm_service_api as svc;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;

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
fn session_save_refuses_to_move_a_version_1_workspace_back_to_version_0() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("memory.json");
    seed(&path);
    let path_arg = path.to_str().unwrap();
    let upgraded = grm(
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
    assert!(upgraded.status.success(), "{}", text(&upgraded.stderr));
    let before = std::fs::read(&path).unwrap();

    // A fresh session is version 0.
    let output = grm(
        &["session"],
        &[],
        &format!(
            "model.define Note noteId text:string:required\nsession.save --json {path_arg}\nsession.exit\n"
        ),
    );

    let stdout = text(&output.stdout);
    assert!(
        stdout.contains("is a storage format version 1 workspace")
            && stdout.contains("nothing was written"),
        "{stdout}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(storage_format(DurabilityFormat::Json, &path).version(), 1);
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

#[test]
fn session_autocommit_can_create_a_version_1_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("new.bin");

    let output = grm(
        &["session"],
        &[],
        &format!(
            "model.define User userId name:string:required\nsession.autocommit --bin {} --format-version 1 --operator ada\nnode.create User name=Ada\nsession.exit\n",
            path.display()
        ),
    );

    assert!(output.status.success(), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(
        stdout.contains("Storage format version 1 (migration"),
        "{stdout}"
    );
    let records = records(&path);
    assert_eq!(records[1]["status"], "verified");
    assert_eq!(records[1]["counts"]["nodeModels"], 1);
    let workspace = Workspace::load(DurabilityFormat::Binary, &path).unwrap();
    assert_eq!(
        workspace.storage_format(),
        &StorageFormat::V1 {
            migration: Some(records[1]["migrationId"].as_str().unwrap().to_string())
        }
    );
    assert_eq!(workspace.state().runtime_summary().node_count, 1);

    // Version 1 needs an operator; nothing is written without one.
    let refused = temp.path().join("refused.bin");
    let output = grm(
        &["session"],
        &[],
        &format!(
            "session.autocommit --bin {} --format-version 1\nsession.exit\n",
            refused.display()
        ),
    );
    assert!(
        text(&output.stdout).contains("needs an operator"),
        "{}",
        text(&output.stdout)
    );
    assert!(!refused.exists());
}

async fn start_workspace_service(
    root: &Path,
) -> (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = svc::GrpcWorkspaceService::with_local_workspace_root(
        root,
        svc::ServiceSecurityConfig::anonymous_local(),
    )
    .into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });
    (format!("http://{addr}"), shutdown_tx, server)
}

#[tokio::test]
async fn service_session_can_create_a_version_1_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let (endpoint, shutdown_tx, server) = start_workspace_service(temp.path()).await;

    let (created, refused) = tokio::task::spawn_blocking(move || {
        let service_env = |mode: &'static str| {
            [
                ("GRM_BACKEND", "grpc"),
                ("GRM_SERVICE_ENDPOINT", endpoint.as_str()),
                ("GRM_WORKSPACE_REF", "versioned"),
                ("GRM_SERVICE_WORKSPACE_MODE", mode),
                ("GRM_SERVICE_WORKSPACE_FORMAT_VERSION", "1"),
            ]
            .map(|(key, value)| (key, value.to_string()))
        };
        let run = |mode| {
            let env = service_env(mode);
            let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            grm(&["session"], &env, "session.exit\n")
        };
        (run("create"), run("open"))
    })
    .await
    .unwrap();

    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();

    assert!(created.status.success(), "{}", text(&created.stderr));
    assert!(
        text(&created.stdout).contains("Storage format version: 1"),
        "{}",
        text(&created.stdout)
    );
    let path = temp.path().join("versioned.bin");
    assert_eq!(records(&path)[1]["status"], "verified");
    assert!(matches!(
        storage_format(DurabilityFormat::Binary, &path),
        StorageFormat::V1 { migration: Some(_) }
    ));

    // Opening never changes a format, so open mode refuses the option.
    assert!(!refused.status.success());
    assert!(
        text(&refused.stderr).contains("only be chosen when creating"),
        "{}",
        text(&refused.stderr)
    );
}
