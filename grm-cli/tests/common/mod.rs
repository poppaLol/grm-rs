//! Shared harness for tests that drive the real `grm` binary, either against an
//! in-process workspace service bound to an ephemeral loopback port or as a local
//! in-memory session.

#![allow(dead_code)]

use std::io::Write;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use grm_service_api as svc;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;

pub const SERVICE_PROMPT: &str = "grm(service)> ";
pub const LOCAL_PROMPT: &str = "grm(session)> ";

/// An in-process workspace service on an ephemeral loopback port, storing its
/// workspaces in a temporary directory.
pub struct ServiceHarness {
    pub endpoint: String,
    requests: Arc<AtomicUsize>,
    _temp: tempfile::TempDir,
    shutdown: tokio::sync::oneshot::Sender<()>,
    server: tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
}

/// What one `grm session` printed: one stdout section per command, and stderr.
pub struct SessionRun {
    pub sections: Vec<String>,
    pub stderr: String,
}

impl ServiceHarness {
    pub async fn start() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let service = svc::GrpcWorkspaceService::with_local_workspace_root(
            temp.path(),
            svc::ServiceSecurityConfig::anonymous_local(),
        )
        .into_server();
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&requests);
        let service = tonic::service::interceptor::InterceptedService::new(
            service,
            move |request: tonic::Request<()>| {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(request)
            },
        );
        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    let _ = shutdown_rx.await;
                })
                .await
        });
        Self {
            endpoint,
            requests,
            _temp: temp,
            shutdown,
            server,
        }
    }

    /// How many gRPC requests the service has received so far.
    pub fn request_count(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    /// A service-mode `grm session` command on `workspace`, opened with `mode`
    /// (`create` or `open`), not yet started.
    pub fn session_command(&self, workspace: &str, mode: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_grm"));
        command
            .arg("session")
            .env("GRM_BACKEND", "grpc")
            .env("GRM_SERVICE_ENDPOINT", &self.endpoint)
            .env("GRM_WORKSPACE_REF", workspace)
            .env("GRM_SERVICE_WORKSPACE_MODE", mode);
        command
    }

    /// Runs each command in one service-mode `grm session` on `workspace`, opened
    /// with `mode` (`create` or `open`).
    pub async fn run_session(&self, workspace: &str, mode: &str, commands: &[&str]) -> SessionRun {
        let output = self
            .run_raw_session(workspace, mode, session_input(commands))
            .await;
        session_run(output, SERVICE_PROMPT, commands.len())
    }

    /// Runs one service-mode `grm session` with `input` as its whole stdin.
    pub async fn run_raw_session(&self, workspace: &str, mode: &str, input: String) -> Output {
        let command = self.session_command(workspace, mode);
        tokio::task::spawn_blocking(move || run_with_input(command, &input))
            .await
            .unwrap()
    }

    pub async fn stop(self) {
        self.shutdown.send(()).unwrap();
        self.server.await.unwrap().unwrap();
    }
}

/// Runs each command in one local in-memory `grm session`.
pub fn run_local_session(commands: &[&str]) -> SessionRun {
    let output = run_raw_local_session(&session_input(commands));
    session_run(output, LOCAL_PROMPT, commands.len())
}

/// Runs one local in-memory `grm session` with `input` as its whole stdin.
pub fn run_raw_local_session(input: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_grm"));
    command
        .arg("session")
        .env_remove("GRM_BACKEND")
        .env_remove("GRM_SERVICE_ENDPOINT")
        .env_remove("GRM_WORKSPACE_REF");
    run_with_input(command, input)
}

pub fn session_input(commands: &[&str]) -> String {
    format!("{}\nsession.exit\n", commands.join("\n"))
}

pub fn run_with_input(mut command: Command, input: &str) -> Output {
    let mut child = command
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

fn session_run(output: Output, prompt: &str, command_count: usize) -> SessionRun {
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "grm session failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    // One section follows each prompt; the last prompt is the one that read
    // `session.exit`, so it prints nothing.
    let mut sections = stdout
        .split(prompt)
        .skip(1)
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert_eq!(
        sections.len(),
        command_count + 1,
        "unexpected prompt count in: {stdout}"
    );
    sections.pop();
    SessionRun { sections, stderr }
}
