use grm_rs::{DurabilityFormat, GraphBackend, Neo4jBackend, Neo4jConfig, SessionState};
use grm_service_api::{
    ApplicationAuthenticator, AuthenticationError, BoundedSecurityAuditSink, GrpcWorkspaceService,
    Permission, PermissionAssignment, PermissionScope, PermissionTableConfig,
    PermissionTablePolicy, Principal, ResourceSelector, SecurityAction, SecurityAuditStage,
    ServiceSecurityConfig, TransportPeer,
};
use rmcp::ServiceExt;
use rmcp::model::{
    CallToolRequestParams, JsonObject, ListToolsResult, ReadResourceRequestParams, ResourceContents,
};
use rmcp::transport::{ConfigureCommandExt, StreamableHttpClientTransport, TokioChildProcess};
use serde_json::{Value, json};
use std::env;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::{Duration, sleep};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;

async fn client(args: &[&str]) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_grm-mcp"));
    for arg in args {
        command.arg(arg);
    }

    ().serve(
        TokioChildProcess::new(command.configure(|cmd| {
            cmd.kill_on_drop(true);
        }))
        .expect("spawn grm-mcp"),
    )
    .await
    .expect("connect to grm-mcp")
}

async fn http_client() -> (
    rmcp::service::RunningService<rmcp::RoleClient, ()>,
    tokio::process::Child,
) {
    http_client_with_args(&[]).await
}

async fn http_client_with_args(
    args: &[&str],
) -> (
    rmcp::service::RunningService<rmcp::RoleClient, ()>,
    tokio::process::Child,
) {
    // The probed port is released before the child binds it, so a concurrently
    // running test can take it in between and the child exits on bind failure.
    // Retry with a fresh port in that case; a genuine startup failure exits on
    // every attempt and still fails the test.
    const ATTEMPTS: usize = 3;
    for attempt in 1..=ATTEMPTS {
        let probe = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral HTTP MCP port");
        let addr = probe.local_addr().expect("ephemeral HTTP MCP addr");
        drop(probe);

        let mut command = Command::new(env!("CARGO_BIN_EXE_grm-mcp"));
        command
            .arg("--transport")
            .arg("http")
            .arg("--http-bind")
            .arg(addr.to_string())
            .arg("--http-path")
            .arg("/mcp")
            .kill_on_drop(true);
        command.args(args);
        let mut child = command.spawn().expect("spawn grm-mcp HTTP server");

        let uri = format!("http://{addr}/mcp");
        let mut exited = None;
        for _ in 0..20 {
            match ().serve(StreamableHttpClientTransport::from_uri(uri.clone())).await {
                Ok(client) => return (client, child),
                Err(_) => {
                    if let Some(status) = child.try_wait().expect("poll HTTP MCP child") {
                        exited = Some(status);
                        break;
                    }
                    sleep(Duration::from_millis(100)).await;
                }
            }
        }
        match exited {
            Some(status) if attempt < ATTEMPTS => {
                eprintln!(
                    "grm-mcp HTTP server on {addr} exited ({status}); retrying on a new port"
                );
            }
            Some(status) => {
                panic!(
                    "grm-mcp HTTP server exited before accepting clients on all {ATTEMPTS} attempts: {status}"
                );
            }
            None => {
                child
                    .kill()
                    .await
                    .expect("kill unresponsive HTTP MCP child");
                panic!("grm-mcp HTTP server did not accept clients on {uri}");
            }
        }
    }
    unreachable!("every attempt returns, retries, or panics")
}

/// A `NEO4J_*` setting. The Neo4j tests are ignored by default, so one that runs
/// was asked for: a missing setting fails it, where a skip would read as a pass.
fn neo4j_env(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| {
        panic!("set NEO4J_URI, NEO4J_USER and NEO4J_PASSWORD to run the Neo4j MCP tests; {name} is not set")
    })
}

fn neo4j_config() -> Neo4jConfig {
    Neo4jConfig {
        uri: neo4j_env("NEO4J_URI"),
        user: neo4j_env("NEO4J_USER"),
        password: neo4j_env("NEO4J_PASSWORD"),
    }
}

async fn neo4j_client() -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    neo4j_client_with_schema_template(None).await
}

/// A Neo4j-mode server that keeps its schema memory in the local file `template`.
async fn neo4j_client_with_schema_template(
    template: Option<&Path>,
) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    let Neo4jConfig {
        uri,
        user,
        password,
    } = neo4j_config();
    let command = Command::new(env!("CARGO_BIN_EXE_grm-mcp"));

    ().serve(
        TokioChildProcess::new(command.configure(|cmd| {
            cmd.kill_on_drop(true)
                .env("GRM_BACKEND", "neo4j")
                .env("NEO4J_URI", uri)
                .env("NEO4J_USER", user)
                .env("NEO4J_PASSWORD", password);
            match template {
                Some(template) => cmd.env("GRM_SCHEMA_TEMPLATE", template),
                None => cmd.env_remove("GRM_SCHEMA_TEMPLATE"),
            };
        }))
        .expect("spawn grm-mcp in Neo4j mode"),
    )
    .await
    .expect("connect to grm-mcp")
}

async fn grpc_service(root: PathBuf) -> (String, JoinHandle<()>) {
    let (endpoint, handle, _) = counted_grpc_service(root).await;
    (endpoint, handle)
}

async fn counted_grpc_service(
    root: PathBuf,
) -> (
    String,
    JoinHandle<()>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let requests = Arc::new(AtomicUsize::new(0));
    let observed = requests.clone();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local gRPC service");
    let addr = listener.local_addr().expect("local gRPC service address");
    let incoming = TcpListenerStream::new(listener);
    let service = GrpcWorkspaceService::with_local_workspace_root(
        root,
        grm_service_api::ServiceSecurityConfig::anonymous_local(),
    );
    let service = grm_service_api::proto::grm_service_server::GrmServiceServer::with_interceptor(
        service,
        move |request: tonic::Request<()>| {
            observed.fetch_add(1, Ordering::SeqCst);
            Ok(request)
        },
    );
    let handle = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming(incoming)
            .await
            .expect("serve local gRPC workspace service");
    });
    (format!("http://{addr}"), handle, requests)
}

async fn read_summary(client: &rmcp::service::RunningService<rmcp::RoleClient, ()>) -> Value {
    let result = client
        .read_resource(ReadResourceRequestParams::new("grm://graph/summary"))
        .await
        .expect("read graph summary");
    let [ResourceContents::TextResourceContents { text, .. }] = result.contents.as_slice() else {
        panic!("expected a single summary text resource");
    };
    serde_json::from_str(text).expect("summary JSON")
}

async fn grpc_mcp_client(
    endpoint: &str,
    workspace_ref: &str,
    mode: &str,
) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    grpc_mcp_client_with_format(endpoint, workspace_ref, mode, None).await
}

/// Binds `address`, retrying briefly on `AddrInUse`.
///
/// Restart tests rebind the exact port of a service they just stopped. The old
/// server's connection to the `grm-mcp` child can still be mid-close at that
/// moment (the child closes its end on its own schedule), and macOS refuses the
/// bind until the close completes, typically within tens of milliseconds under
/// a loaded parallel test run. Linux allows the bind immediately.
async fn bind_with_retry(address: &str) -> TcpListener {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        match TcpListener::bind(address).await {
            Ok(listener) => return listener,
            Err(error)
                if error.kind() == std::io::ErrorKind::AddrInUse
                    && tokio::time::Instant::now() < deadline =>
            {
                sleep(Duration::from_millis(10)).await;
            }
            Err(error) => panic!("bind restartable service on {address}: {error}"),
        }
    }
}

async fn restartable_grpc_service(
    root: PathBuf,
    address: &str,
) -> (String, tokio::sync::oneshot::Sender<()>, JoinHandle<()>) {
    restartable_grpc_service_with(root, address, ServiceSecurityConfig::anonymous_local()).await
}

async fn restartable_grpc_service_with(
    root: PathBuf,
    address: &str,
    security: ServiceSecurityConfig,
) -> (String, tokio::sync::oneshot::Sender<()>, JoinHandle<()>) {
    let listener = bind_with_retry(address).await;
    let address = listener.local_addr().unwrap();
    let service = GrpcWorkspaceService::with_local_workspace_root(root, security).into_server();
    let (shutdown, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = stopped.await;
            })
            .await
            .expect("serve restartable gRPC service");
    });
    (format!("http://{address}"), shutdown, task)
}

#[tokio::test]
async fn grpc_mcp_recovers_after_service_restart_without_replaying_transport_failures() {
    let temp = tempdir().unwrap();
    let (endpoint, shutdown, task) =
        restartable_grpc_service(temp.path().into(), "127.0.0.1:0").await;
    let client = grpc_mcp_client(&endpoint, "restart-memory", "create").await;
    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "RecoveryRecord", "id_field": "recordId",
            "fields": [{"name": "name", "type": "string", "required": true}]
        }),
    )
    .await;
    call(
        &client,
        "grm_node_create",
        json!({"model": "RecoveryRecord", "props": {"name": "before"}}),
    )
    .await;
    let original = call(&client, "grm_schema_list", json!({})).await;

    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("stop service")
        .unwrap();
    let error = call_error(
        &client,
        "grm_node_create",
        json!({
            "model": "RecoveryRecord", "props": {"name": "must-not-replay"}
        }),
    )
    .await;
    assert!(error.contains("gRPC service error"), "{error}");
    let status = client
        .read_resource(ReadResourceRequestParams::new("grm://backend/status"))
        .await
        .unwrap();
    let ResourceContents::TextResourceContents { text, .. } = &status.contents[0] else {
        panic!("text status");
    };
    assert_eq!(
        serde_json::from_str::<Value>(text).unwrap()["backend"]["connected"],
        false
    );
    assert!(
        client
            .read_resource(ReadResourceRequestParams::new("grm://graph/summary"))
            .await
            .is_err()
    );

    let (_, shutdown, task) = restartable_grpc_service(
        temp.path().into(),
        endpoint.strip_prefix("http://").unwrap(),
    )
    .await;
    // Allocate another workspace first: stale handles must never alias its data.
    let mut other = grm_service_api::GrpcWorkspaceClient::connect(
        &endpoint,
        "other-memory",
        grm_service_api::GrpcWorkspaceMode::Create,
    )
    .await
    .unwrap();
    assert_ne!(
        other.handle().id,
        original["backend"]["workspace_handle"].as_str().unwrap()
    );
    let recovered_summary = read_summary(&client).await;
    assert_eq!(recovered_summary["nodes"]["total"], 1);
    assert_eq!(
        recovered_summary["backend"]["workspace_ref"],
        "restart-memory"
    );
    assert_ne!(
        recovered_summary["backend"]["workspace_handle"],
        original["backend"]["workspace_handle"]
    );
    call(
        &client,
        "grm_node_create",
        json!({"model": "RecoveryRecord", "props": {"name": "after"}}),
    )
    .await;
    let found = call(&client, "grm_node_find", json!({"model": "RecoveryRecord"})).await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 2);
    let names: Vec<_> = found["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["props"]["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"before") && names.contains(&"after"));
    let schema = call(&client, "grm_schema_list", json!({})).await;
    assert_ne!(
        schema["backend"]["workspace_handle"],
        original["backend"]["workspace_handle"]
    );
    assert_eq!(schema["backend"]["connected"], true);
    assert!(other.schema_list().await.unwrap().node_models.is_empty());
    client.cancel().await.unwrap();
    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
}

fn agent_principal() -> Principal {
    Principal {
        issuer: "agent".into(),
        subject: "mcp".into(),
        authentication_method: "test-fixture".into(),
    }
}

struct AgentAuthenticator;

impl ApplicationAuthenticator for AgentAuthenticator {
    fn authenticate(
        &self,
        _transport_peer: &TransportPeer,
        _metadata: &tonic::metadata::MetadataMap,
    ) -> Result<Option<Principal>, AuthenticationError> {
        Ok(Some(agent_principal()))
    }
}

/// A secured service where the agent may only use the workspaces named here.
fn secured_for(workspaces: &[&str]) -> ServiceSecurityConfig {
    let permission = |action, resource| Permission { action, resource };
    let mut assignments = vec![PermissionAssignment {
        principal: agent_principal(),
        scope: PermissionScope::Service,
        permissions: vec![permission(
            SecurityAction::WorkspaceCreate,
            ResourceSelector::Service,
        )],
    }];
    assignments.extend(workspaces.iter().map(|workspace| PermissionAssignment {
        principal: agent_principal(),
        scope: PermissionScope::Workspace((*workspace).into()),
        permissions: vec![
            permission(SecurityAction::WorkspaceOpen, ResourceSelector::Workspace),
            permission(
                SecurityAction::WorkspaceInspect,
                ResourceSelector::Workspace,
            ),
            permission(SecurityAction::SchemaInspect, ResourceSelector::Workspace),
            permission(SecurityAction::SchemaDefine, ResourceSelector::AnyNodeModel),
            permission(SecurityAction::NodeCreate, ResourceSelector::AnyNodeModel),
        ],
    }));
    let policy = PermissionTablePolicy::new(PermissionTableConfig {
        version: "test-policy-v1".into(),
        assignments,
    })
    .unwrap();
    ServiceSecurityConfig::secured()
        .with_authenticator(Arc::new(AgentAuthenticator))
        .with_policy(Arc::new(policy))
}

#[tokio::test]
async fn grpc_mcp_recovers_after_a_secured_service_restarts() {
    let temp = tempdir().unwrap();
    let (endpoint, shutdown, task) = restartable_grpc_service_with(
        temp.path().into(),
        "127.0.0.1:0",
        secured_for(&["secured-memory"]),
    )
    .await;
    let address = endpoint.strip_prefix("http://").unwrap();
    // One client reads first after the restart, the other writes first.
    let reader = grpc_mcp_client(&endpoint, "secured-memory", "create").await;
    let writer = grpc_mcp_client(&endpoint, "secured-memory", "open").await;
    call(
        &reader,
        "grm_schema_define_node",
        json!({
            "name": "RecoveryRecord", "id_field": "recordId",
            "fields": [{"name": "name", "type": "string", "required": true}]
        }),
    )
    .await;
    let record = |name: &str| json!({"model": "RecoveryRecord", "props": {"name": name}});
    call(&writer, "grm_node_create", record("before")).await;

    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("stop service")
        .unwrap();
    let (_, shutdown, task) = restartable_grpc_service_with(
        temp.path().into(),
        address,
        secured_for(&["secured-memory"]),
    )
    .await;
    assert_eq!(read_summary(&reader).await["nodes"]["total"], 1);
    call(&writer, "grm_node_create", record("after")).await;
    call(&reader, "grm_node_create", record("after too")).await;
    assert_eq!(read_summary(&writer).await["nodes"]["total"], 3);

    // After a restart that also removed the agent's rights, it is denied, and it
    // asks only twice: once with the old handle and once to reopen.
    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("stop service")
        .unwrap();
    let audit = BoundedSecurityAuditSink::default_local();
    let (_, shutdown, task) = restartable_grpc_service_with(
        temp.path().into(),
        address,
        secured_for(&[]).with_audit_sink(Arc::new(audit.clone())),
    )
    .await;
    let error = call_error(&writer, "grm_node_create", record("not allowed")).await;
    assert!(error.contains("authorization denied"), "{error}");
    let attempts = audit
        .retained_events()
        .iter()
        .filter(|event| event.stage == SecurityAuditStage::Attempt)
        .count();
    assert_eq!(attempts, 2);

    reader.cancel().await.unwrap();
    writer.cancel().await.unwrap();
    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn grpc_mcp_recovery_never_recreates_a_missing_workspace() {
    let temp = tempdir().unwrap();
    let (endpoint, shutdown, task) =
        restartable_grpc_service(temp.path().into(), "127.0.0.1:0").await;
    let client = grpc_mcp_client(&endpoint, "missing-memory", "create-or-open").await;
    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
    // Move only this disposable fixture's persisted artifacts out of the root.
    let retained = tempdir().unwrap();
    for entry in std::fs::read_dir(temp.path()).unwrap() {
        let entry = entry.unwrap();
        std::fs::rename(entry.path(), retained.path().join(entry.file_name())).unwrap();
    }
    let (_, shutdown, task) = restartable_grpc_service(
        temp.path().into(),
        endpoint.strip_prefix("http://").unwrap(),
    )
    .await;
    let error = call_error(&client, "grm_schema_list", json!({})).await;
    assert!(error.contains("gRPC service error"), "{error}");
    assert!(!temp.path().join("missing-memory.bin").exists());
    client.cancel().await.unwrap();
    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
}

async fn grpc_mcp_client_with_format(
    endpoint: &str,
    workspace_ref: &str,
    mode: &str,
    format: Option<&str>,
) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    let command = Command::new(env!("CARGO_BIN_EXE_grm-mcp"));

    ().serve(
        TokioChildProcess::new(command.configure(|cmd| {
            cmd.kill_on_drop(true)
                .env("GRM_BACKEND", "grpc")
                .env("GRM_SERVICE_ENDPOINT", endpoint)
                .env("GRM_WORKSPACE_REF", workspace_ref)
                .env("GRM_SERVICE_WORKSPACE_MODE", mode);
            if let Some(format) = format {
                cmd.env("GRM_SERVICE_WORKSPACE_FORMAT", format);
            }
        }))
        .expect("spawn grm-mcp in gRPC service mode"),
    )
    .await
    .expect("connect to grm-mcp in gRPC service mode")
}

async fn call(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    name: &str,
    args: Value,
) -> Value {
    let arguments: JsonObject = args.as_object().cloned().unwrap_or_default();
    let result = client
        .call_tool(CallToolRequestParams::new(name.to_string()).with_arguments(arguments))
        .await
        .expect("call tool");
    result
        .structured_content
        .expect("structured content from tool")
}

async fn call_error(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    name: &str,
    args: Value,
) -> String {
    let arguments: JsonObject = args.as_object().cloned().unwrap_or_default();
    client
        .call_tool(CallToolRequestParams::new(name.to_string()).with_arguments(arguments))
        .await
        .expect_err("tool should fail")
        .to_string()
}

fn assert_read_only_tool_annotations(tools: &ListToolsResult) {
    for tool_name in [
        "grm_help",
        "grm_tool_help",
        "grm_schema_list",
        "grm_index_list",
        "grm_node_find",
        "grm_edge_find",
        "grm_select",
        "grm_explain",
        "grm_profile",
    ] {
        let tool = tools
            .tools
            .iter()
            .find(|tool| tool.name.as_ref() == tool_name)
            .unwrap_or_else(|| panic!("missing tool {tool_name}"));
        let annotations = tool
            .annotations
            .as_ref()
            .unwrap_or_else(|| panic!("missing annotations for {tool_name}"));

        assert_eq!(
            annotations.read_only_hint,
            Some(true),
            "{tool_name} should advertise read-only behavior"
        );
        assert_eq!(
            annotations.open_world_hint,
            Some(false),
            "{tool_name} should advertise a closed-world graph scope"
        );
    }

    for tool_name in [
        "grm_help",
        "grm_tool_help",
        "grm_schema_list",
        "grm_explain",
    ] {
        let tool = tools
            .tools
            .iter()
            .find(|tool| tool.name.as_ref() == tool_name)
            .unwrap_or_else(|| panic!("missing tool {tool_name}"));
        assert_eq!(
            tool.annotations
                .as_ref()
                .and_then(|annotations| annotations.idempotent_hint),
            Some(true),
            "{tool_name} should advertise idempotent behavior"
        );
    }

    let query = tools
        .tools
        .iter()
        .find(|tool| tool.name.as_ref() == "grm_query")
        .expect("missing grm_query tool");
    assert_ne!(
        query
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.read_only_hint),
        Some(true),
        "grm_query should not be advertised as read-only until it is constrained to read commands"
    );
}

fn assert_batch_tool_annotations(tools: &ListToolsResult) {
    let write = tools
        .tools
        .iter()
        .find(|tool| tool.name.as_ref() == "grm_batch_write")
        .expect("missing grm_batch_write tool");
    let write_annotations = write
        .annotations
        .as_ref()
        .expect("missing grm_batch_write annotations");
    assert_eq!(
        write_annotations.destructive_hint,
        Some(false),
        "grm_batch_write should advertise non-destructive behavior"
    );
    assert_eq!(
        write_annotations.open_world_hint,
        Some(false),
        "grm_batch_write should advertise a closed-world graph scope"
    );

    let destructive = tools
        .tools
        .iter()
        .find(|tool| tool.name.as_ref() == "grm_batch_destructive")
        .expect("missing grm_batch_destructive tool");
    let destructive_annotations = destructive
        .annotations
        .as_ref()
        .expect("missing grm_batch_destructive annotations");
    assert_eq!(
        destructive_annotations.destructive_hint,
        Some(true),
        "grm_batch_destructive should advertise destructive behavior"
    );
    assert_eq!(
        destructive_annotations.open_world_hint,
        Some(false),
        "grm_batch_destructive should advertise a closed-world graph scope"
    );

    let compatibility = tools
        .tools
        .iter()
        .find(|tool| tool.name.as_ref() == "grm_batch")
        .expect("missing grm_batch tool");
    let compatibility_annotations = compatibility
        .annotations
        .as_ref()
        .expect("missing grm_batch annotations");
    assert_eq!(
        compatibility_annotations.destructive_hint,
        Some(true),
        "grm_batch should advertise destructive behavior because it remains delete-capable"
    );
    assert_eq!(
        compatibility_annotations.open_world_hint,
        Some(false),
        "grm_batch should advertise a closed-world graph scope"
    );
}

fn fixture_path(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("tests")
        .join("fixtures")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

fn unique_smoke_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    // The clock alone does not separate tests that start together: two of them
    // sharing an id delete each other's Neo4j data when the first one cleans up.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    format!(
        "grm-mcp-neo4j-batch-{nanos}-{}-{sequence}",
        std::process::id()
    )
}

async fn cleanup_neo4j_smoke_graph(smoke_id: &str) {
    try_cleanup_neo4j_smoke_graph(smoke_id)
        .await
        .expect("cleanup Neo4j MCP smoke graph");
}

async fn try_cleanup_neo4j_smoke_graph(smoke_id: &str) -> grm_rs::Result<()> {
    Neo4jBackend::connect(neo4j_config())
        .await?
        .execute_query(
            "MATCH (n) WHERE n.smoke_id = $smoke_id DETACH DELETE n",
            json!({ "smoke_id": smoke_id }),
        )
        .await?;
    Ok(())
}

/// Deletes a Neo4j test's data when the test ends, including when it fails, so a
/// failed run leaves nothing behind for the next run on the same database.
struct Neo4jSmokeCleanup(String);

impl Drop for Neo4jSmokeCleanup {
    fn drop(&mut self) {
        let smoke_id = self.0.clone();
        // Drop cannot await, and the test's runtime may be unwinding: use another.
        let cleanup = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|runtime| runtime.block_on(try_cleanup_neo4j_smoke_graph(&smoke_id)))
        });
        if !matches!(cleanup.join(), Ok(Ok(Ok(())))) {
            eprintln!("could not clean up Neo4j smoke data {}", self.0);
        }
    }
}

/// Count the Neo4j nodes carrying `label`, read from Neo4j directly.
async fn count_neo4j_label_nodes(label: &str) -> usize {
    neo4j_rows(&format!("MATCH (n:{label}) RETURN n"), json!({})).await
}

/// Count the Neo4j relationships of type `rel_type`, read from Neo4j directly.
async fn count_neo4j_typed_edges(rel_type: &str) -> usize {
    neo4j_rows(&format!("MATCH ()-[r:{rel_type}]->() RETURN r"), json!({})).await
}

async fn neo4j_rows(cypher: &str, params: Value) -> usize {
    Neo4jBackend::connect(neo4j_config())
        .await
        .expect("connect Neo4j for smoke count")
        .execute_query(cypher, params)
        .await
        .expect("count Neo4j MCP smoke records")
        .rows
        .len()
}

/// Count the Neo4j nodes a smoke test wrote, read from Neo4j directly.
async fn count_neo4j_smoke_nodes(smoke_id: &str) -> usize {
    neo4j_rows(
        "MATCH (n) WHERE n.smoke_id = $smoke_id RETURN n",
        json!({ "smoke_id": smoke_id }),
    )
    .await
}

/// The node and edge model names `grm_schema_list` reports.
fn schema_model_names(schema: &Value) -> Vec<String> {
    ["nodes", "edges"]
        .iter()
        .flat_map(|kind| schema[kind].as_array().expect("model list").iter())
        .map(|model| model["name"].as_str().expect("model name").to_string())
        .collect()
}

#[tokio::test]
async fn schema_list_on_empty_stdio_session() {
    let client = client(&[]).await;
    let schema = call(&client, "grm_schema_list", json!({})).await;

    assert_eq!(schema["nodes"], json!([]));
    assert_eq!(schema["edges"], json!([]));

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn streamable_http_initializes_lists_tools_and_calls_schema_list() {
    let (client, mut server) = http_client().await;

    let tools = client
        .peer()
        .list_tools(Default::default())
        .await
        .expect("list tools over Streamable HTTP");
    assert!(
        tools
            .tools
            .iter()
            .any(|tool| tool.name.as_ref() == "grm_schema_list")
    );

    let schema = call(&client, "grm_schema_list", json!({})).await;
    assert_eq!(schema["nodes"], json!([]));
    assert_eq!(schema["edges"], json!([]));

    client.cancel().await.unwrap();
    server.kill().await.expect("stop HTTP MCP server");
}

#[tokio::test]
async fn streamable_http_preserves_mcp_safety_annotations() {
    let (client, mut server) = http_client().await;
    let tools = client
        .peer()
        .list_tools(Default::default())
        .await
        .expect("list tools over Streamable HTTP");

    assert_read_only_tool_annotations(&tools);
    assert_batch_tool_annotations(&tools);

    client.cancel().await.unwrap();
    server.kill().await.expect("stop HTTP MCP server");
}

#[tokio::test]
async fn streamable_http_read_only_mode_hides_and_rejects_mutation_tools() {
    let (client, mut server) = http_client_with_args(&["--read-only"]).await;
    let tools = client
        .peer()
        .list_tools(Default::default())
        .await
        .expect("list read-only tools over Streamable HTTP");
    let tool_names = tools
        .tools
        .iter()
        .map(|tool| tool.name.as_ref())
        .collect::<Vec<_>>();

    assert!(tool_names.contains(&"grm_schema_list"));
    assert!(tool_names.contains(&"grm_node_find"));
    assert!(!tool_names.contains(&"grm_node_create"));
    assert!(!tool_names.contains(&"grm_batch_write"));
    assert!(!tool_names.contains(&"grm_query"));
    assert!(!tool_names.contains(&"grm_export"));

    let schema = call(&client, "grm_schema_list", json!({})).await;
    assert_eq!(schema["backend"]["mcp_access_mode"], json!("read-only"));
    let error = call_error(
        &client,
        "grm_node_create",
        json!({ "model": "Missing", "props": {} }),
    )
    .await;
    assert!(error.contains("tool not found"));

    client.cancel().await.unwrap();
    server.kill().await.expect("stop HTTP MCP server");
}

#[tokio::test]
async fn grpc_summary_resource_is_aggregate_only_and_uses_one_request() {
    use std::sync::atomic::Ordering;
    let temp = tempdir().unwrap();
    let (endpoint, service, requests) = counted_grpc_service(temp.path().into()).await;
    let client = grpc_mcp_client(&endpoint, "summary-memory", "create").await;
    let before = requests.load(Ordering::SeqCst);
    let empty = read_summary(&client).await;
    assert_eq!(requests.load(Ordering::SeqCst) - before, 1);
    assert_eq!(empty["nodes"], json!({"total": 0, "by_model": {}}));
    assert_eq!(empty["edges"], json!({"total": 0, "by_model": {}}));
    for index in 0..20 {
        call(
            &client,
            "grm_schema_define_node",
            json!({
                "name": format!("Record{index}"), "id_field": "recordId",
                "fields": [{"name": "name", "type": "string", "required": true}]
            }),
        )
        .await;
    }
    call(&client, "grm_batch_write", json!({"ops": [
        {"op": "schema_define_edge", "args": {"name": "Related", "from_model": "Record0", "to_model": "Record0", "id_field": "relatedId", "fields": []}},
        {"op": "node_create", "args": {"ref": "first", "model": "Record0", "props": {"name": "private-property-sentinel"}}},
        {"op": "node_create", "args": {"ref": "second", "model": "Record0", "props": {"name": "another-private-value"}}},
        {"op": "edge_create", "args": {"model": "Related", "from": "first", "to": "second", "props": {}}}
    ]})).await;
    let before = requests.load(Ordering::SeqCst);
    let summary = read_summary(&client).await;
    assert_eq!(requests.load(Ordering::SeqCst) - before, 1);
    assert_eq!(summary["nodes"]["total"], 2);
    assert_eq!(summary["nodes"]["by_model"].as_object().unwrap().len(), 20);
    assert_eq!(summary["nodes"]["by_model"]["Record0"], 2);
    assert_eq!(summary["nodes"]["by_model"]["Record19"], 0);
    assert_eq!(
        summary["edges"],
        json!({"total": 1, "by_model": {"Related": 1}})
    );
    assert_eq!(summary["backend"]["mode"], "grpc");
    assert_eq!(summary["backend"]["workspace_scope"], "ExecuteWorkspace");
    assert!(!summary.to_string().contains("private-property-sentinel"));
    assert_eq!(summary.as_object().unwrap().len(), 3);
    client.cancel().await.unwrap();
    let other = grpc_mcp_client(&endpoint, "other-summary-memory", "create").await;
    assert_eq!(read_summary(&other).await["nodes"]["total"], 0);
    other.cancel().await.unwrap();
    let reopened = grpc_mcp_client(&endpoint, "summary-memory", "open").await;
    let persisted = read_summary(&reopened).await;
    assert_eq!(persisted["nodes"], summary["nodes"]);
    assert_eq!(persisted["edges"], summary["edges"]);
    reopened.cancel().await.unwrap();
    service.abort();
}

#[tokio::test]
async fn grpc_service_mode_exercises_workspace_crud_and_reopen() {
    let temp = tempdir().unwrap();
    let (endpoint, service) = grpc_service(temp.path().to_path_buf()).await;
    let workspace_ref = unique_smoke_id();
    let client = grpc_mcp_client(&endpoint, &workspace_ref, "create").await;

    let schema = call(&client, "grm_schema_list", json!({})).await;
    assert_eq!(schema["backend"]["mode"], json!("grpc"));
    assert_eq!(schema["backend"]["workspace_format"], json!("binary"));
    assert_eq!(
        schema["backend"]["workspace_scope"],
        json!("ExecuteWorkspace")
    );
    assert_eq!(schema["nodes"], json!([]));

    let result = call(
        &client,
        "grm_batch_write",
        json!({
            "atomic": true,
            "response": "detailed",
            "ops": [
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "GrpcMcpUser",
                        "id_field": "userId",
                        "fields": [
                            { "name": "name", "type": "string", "required": true },
                            { "name": "smoke_id", "type": "string", "required": true }
                        ]
                    }
                },
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "GrpcMcpPost",
                        "id_field": "postId",
                        "fields": [
                            { "name": "title", "type": "string", "required": true },
                            { "name": "smoke_id", "type": "string", "required": true }
                        ]
                    }
                },
                {
                    "op": "schema_define_edge",
                    "args": {
                        "name": "GRPC_MCP_AUTHORED",
                        "from_model": "GrpcMcpUser",
                        "to_model": "GrpcMcpPost",
                        "id_field": "authoredId",
                        "fields": [
                            { "name": "smoke_id", "type": "string", "required": true }
                        ]
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "ref": "user",
                        "model": "GrpcMcpUser",
                        "props": { "name": "Alice", "smoke_id": workspace_ref }
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "ref": "post",
                        "model": "GrpcMcpPost",
                        "props": { "title": "MCP over gRPC", "smoke_id": workspace_ref }
                    }
                },
                {
                    "op": "edge_create",
                    "args": {
                        "model": "GRPC_MCP_AUTHORED",
                        "from": "user",
                        "to": "post",
                        "props": { "smoke_id": workspace_ref }
                    }
                }
            ]
        }),
    )
    .await;
    assert_eq!(result["applied"], json!(true));
    assert_eq!(result["counts"]["node_create"]["GrpcMcpUser"], json!(1));
    assert_eq!(
        result["counts"]["edge_create"]["GRPC_MCP_AUTHORED"],
        json!(1)
    );
    assert!(temp.path().join(format!("{workspace_ref}.bin")).exists());
    assert!(!temp.path().join(format!("{workspace_ref}.json")).exists());
    let user_id = result["ids"][0]["id"].as_i64().unwrap();
    let post_id = result["ids"][1]["id"].as_i64().unwrap();
    let edge_id = result["ids"][2]["id"].as_i64().unwrap();

    let updated_user = call(
        &client,
        "grm_node_update",
        json!({
            "model": "GrpcMcpUser",
            "id": user_id,
            "props": { "name": "Alice Updated" }
        }),
    )
    .await;
    assert_eq!(updated_user["props"]["name"], json!("Alice Updated"));

    let found_nodes = call(
        &client,
        "grm_node_find",
        json!({
            "model": "GrpcMcpUser",
            "filters": { "id": user_id, "name": "Alice Updated" }
        }),
    )
    .await;
    assert_eq!(found_nodes["nodes"].as_array().unwrap().len(), 1);

    let traversed = call(
        &client,
        "grm_node_find",
        json!({
            "model": "GrpcMcpUser",
            "filters": { "name": "Alice Updated" },
            "via": ["out:GRPC_MCP_AUTHORED:GrpcMcpPost"],
            "end_filters": { "title": "MCP over gRPC" },
            "edge_filters": { "smoke_id": workspace_ref },
            "return": "end",
            "order": "title:asc",
            "limit": 1,
            "offset": 0
        }),
    )
    .await;
    assert_eq!(traversed["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(traversed["nodes"][0]["id"], json!(post_id));

    let explain = call(
        &client,
        "grm_explain",
        json!({
            "command": "session.explain node.find GrpcMcpUser name=\"Alice Updated\" via=out:GRPC_MCP_AUTHORED:GrpcMcpPost end.title=\"MCP over gRPC\""
        }),
    )
    .await;
    assert_eq!(explain["command"], json!("node.find"));
    assert_eq!(explain["target"], json!("GrpcMcpUser"));
    assert!(
        explain["plan"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step.as_str().is_some_and(|step| step.contains("ExpandOut")))
    );

    let profile = call(
        &client,
        "grm_profile",
        json!({
            "command": "session.profile node.find GrpcMcpUser name=\"Alice Updated\" via=out:GRPC_MCP_AUTHORED:GrpcMcpPost end.title=\"MCP over gRPC\""
        }),
    )
    .await;
    assert_eq!(profile["command"], json!("node.find"));
    assert_eq!(profile["target"], json!("GrpcMcpUser"));
    assert_eq!(profile["result_rows"], json!(1));
    assert!(profile["elapsed"]["micros"].as_u64().is_some());

    let edge_return = call(
        &client,
        "grm_node_find",
        json!({
            "model": "GrpcMcpUser",
            "filters": { "name": "Alice Updated" },
            "via": ["out:GRPC_MCP_AUTHORED:GrpcMcpPost"],
            "return": "edge"
        }),
    )
    .await;
    assert_eq!(edge_return["nodes"].as_array().unwrap().len(), 0);
    assert_eq!(edge_return["edges"].as_array().unwrap().len(), 1);
    assert_eq!(
        edge_return["edges"][0]["rel_type"],
        json!("GRPC_MCP_AUTHORED")
    );
    assert_eq!(edge_return["edges"][0]["from"], json!(user_id));
    assert_eq!(edge_return["edges"][0]["to"], json!(post_id));

    let found_edges = call(
        &client,
        "grm_edge_find",
        json!({
            "model": "GRPC_MCP_AUTHORED",
            "filters": { "id": edge_id, "from": user_id, "to": post_id }
        }),
    )
    .await;
    assert_eq!(found_edges["edges"].as_array().unwrap().len(), 1);

    let edge_profile = call(
        &client,
        "grm_profile",
        json!({
            "command": format!("session.profile edge.find GRPC_MCP_AUTHORED from={user_id}")
        }),
    )
    .await;
    assert_eq!(edge_profile["command"], json!("edge.find"));
    assert_eq!(edge_profile["target"], json!("GRPC_MCP_AUTHORED"));
    assert_eq!(edge_profile["result_rows"], json!(1));
    assert!(
        edge_profile["plan"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step
                .as_str()
                .is_some_and(|step| step.contains("RelationshipEndpointSeek")))
    );

    let unsupported_query = call_error(
        &client,
        "grm_query",
        json!({ "command": "node.find GrpcMcpUser name=\"Alice Updated\"" }),
    )
    .await;
    assert!(unsupported_query.contains("gRPC MCP mode"));

    let summary = read_summary(&client).await;
    assert_eq!(summary["nodes"]["total"], 2);
    assert_eq!(summary["edges"]["total"], 1);
    assert_eq!(summary["nodes"]["by_model"]["GrpcMcpUser"], 1);

    client.cancel().await.unwrap();

    let reopened = grpc_mcp_client(&endpoint, &workspace_ref, "open").await;
    let reopened_schema = call(&reopened, "grm_schema_list", json!({})).await;
    assert_eq!(reopened_schema["backend"]["mode"], json!("grpc"));
    assert_eq!(
        reopened_schema["backend"]["workspace_format"],
        json!("binary")
    );
    assert!(
        reopened_schema["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|model| model["name"] == json!("GrpcMcpUser"))
    );
    let reopened_nodes = call(
        &reopened,
        "grm_node_find",
        json!({
            "model": "GrpcMcpUser",
            "filters": { "id": user_id, "name": "Alice Updated" }
        }),
    )
    .await;
    assert_eq!(reopened_nodes["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(read_summary(&reopened).await["nodes"], summary["nodes"]);

    reopened.cancel().await.unwrap();
    service.abort();
}

#[tokio::test]
async fn grpc_service_mode_accepts_explicit_json_workspace_format() {
    let temp = tempdir().unwrap();
    let (endpoint, service) = grpc_service(temp.path().to_path_buf()).await;
    let workspace_ref = unique_smoke_id();
    let client =
        grpc_mcp_client_with_format(&endpoint, &workspace_ref, "create", Some("json")).await;

    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "GrpcMcpJsonUser",
            "id_field": "userId",
            "fields": [
                { "name": "name", "type": "string", "required": true }
            ]
        }),
    )
    .await;
    let schema = call(&client, "grm_schema_list", json!({})).await;
    assert_eq!(schema["backend"]["workspace_format"], json!("json"));
    assert!(temp.path().join(format!("{workspace_ref}.json")).exists());
    assert!(!temp.path().join(format!("{workspace_ref}.bin")).exists());

    client.cancel().await.unwrap();
    service.abort();
}

#[tokio::test]
async fn grpc_service_mode_create_or_open_reuses_existing_workspace() {
    let temp = tempdir().unwrap();
    let (endpoint, service) = grpc_service(temp.path().to_path_buf()).await;
    let workspace_ref = unique_smoke_id();
    let creator = grpc_mcp_client(&endpoint, &workspace_ref, "create").await;

    call(
        &creator,
        "grm_schema_define_node",
        json!({
            "name": "GrpcMcpReusableUser",
            "id_field": "userId",
            "fields": [
                { "name": "name", "type": "string", "required": true }
            ]
        }),
    )
    .await;
    creator.cancel().await.unwrap();

    let reused = grpc_mcp_client(&endpoint, &workspace_ref, "create-or-open").await;
    let schema = call(&reused, "grm_schema_list", json!({})).await;
    assert!(
        schema["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|model| model["name"] == json!("GrpcMcpReusableUser"))
    );

    reused.cancel().await.unwrap();
    service.abort();
}

#[tokio::test]
#[ignore = "requires a running Neo4j Bolt endpoint and NEO4J_* env vars"]
async fn neo4j_batch_defines_schema_creates_graph_and_finds_records() {
    let client = neo4j_client().await;
    let smoke_id = unique_smoke_id();
    let _cleanup = Neo4jSmokeCleanup(smoke_id.clone());

    let schema = call(&client, "grm_schema_list", json!({})).await;
    assert_eq!(schema["backend"]["mode"], json!("neo4j"));
    assert_eq!(schema["backend"]["runtime_schema_empty"], json!(true));
    assert!(
        schema
            .to_string()
            .contains("Define or reconstruct session-local runtime schema")
    );

    let missing_schema = call_error(
        &client,
        "grm_node_find",
        json!({ "model": "GrmMcpSmokeUser", "filters": { "smoke_id": smoke_id } }),
    )
    .await;
    assert!(missing_schema.contains("session-local runtime schema"));
    assert!(missing_schema.contains("define schema first"));
    assert!(missing_schema.contains("grm_schema_list"));

    let result = call(
        &client,
        "grm_batch_write",
        json!({
            "atomic": true,
            "response": "detailed",
            "ops": [
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "GrmMcpSmokeUser",
                        "id_field": "userId",
                        "fields": [
                            { "name": "name", "type": "string", "required": true },
                            { "name": "smoke_id", "type": "string", "required": true }
                        ]
                    }
                },
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "GrmMcpSmokePost",
                        "id_field": "postId",
                        "fields": [
                            { "name": "title", "type": "string", "required": true },
                            { "name": "smoke_id", "type": "string", "required": true }
                        ]
                    }
                },
                {
                    "op": "schema_define_edge",
                    "args": {
                        "name": "GRM_MCP_SMOKE_AUTHORED",
                        "from_model": "GrmMcpSmokeUser",
                        "to_model": "GrmMcpSmokePost",
                        "id_field": "authoredId",
                        "fields": [
                            { "name": "smoke_id", "type": "string", "required": true }
                        ]
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "ref": "user",
                        "model": "GrmMcpSmokeUser",
                        "props": { "name": "Alice", "smoke_id": smoke_id }
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "ref": "post",
                        "model": "GrmMcpSmokePost",
                        "props": { "title": "Neo4j MCP batch smoke", "smoke_id": smoke_id }
                    }
                },
                {
                    "op": "edge_create",
                    "args": {
                        "model": "GRM_MCP_SMOKE_AUTHORED",
                        "from": "user",
                        "to": "post",
                        "props": { "smoke_id": smoke_id }
                    }
                }
            ]
        }),
    )
    .await;

    assert_eq!(result["applied"], json!(true));
    assert_eq!(result["backend"]["mode"], json!("neo4j"));
    assert!(
        result["backend"]["atomicity"]
            .as_str()
            .unwrap()
            .contains("one transaction")
    );
    assert_eq!(result["counts"]["node_create"]["GrmMcpSmokeUser"], json!(1));
    assert_eq!(
        result["counts"]["edge_create"]["GRM_MCP_SMOKE_AUTHORED"],
        json!(1)
    );
    assert_eq!(result["ids"].as_array().unwrap().len(), 3);
    let user_id = result["ids"][0]["id"].as_i64().unwrap();
    let post_id = result["ids"][1]["id"].as_i64().unwrap();
    let edge_id = result["ids"][2]["id"].as_i64().unwrap();

    let updated_user = call(
        &client,
        "grm_node_update",
        json!({
            "model": "GrmMcpSmokeUser",
            "id": user_id,
            "props": { "name": "Alice Updated" }
        }),
    )
    .await;
    assert_eq!(updated_user["props"]["name"], json!("Alice Updated"));

    let found_nodes = call(
        &client,
        "grm_node_find",
        json!({ "model": "GrmMcpSmokeUser", "filters": { "id": user_id, "name": "Alice Updated" } }),
    )
    .await;
    assert_eq!(found_nodes["nodes"].as_array().unwrap().len(), 1);

    let zoe = call(
        &client,
        "grm_node_create",
        json!({
            "model": "GrmMcpSmokeUser",
            "props": { "name": "Zoe", "smoke_id": smoke_id }
        }),
    )
    .await;
    let zoe_id = zoe["id"].as_i64().unwrap();
    // Neo4j hands a freed internal id to the next record created, so the later
    // node can hold the lower id: ordering by the id field is not creation order.
    let paged_nodes = call(
        &client,
        "grm_node_find",
        json!({
            "model": "GrmMcpSmokeUser",
            "filters": { "smoke_id": smoke_id, "order": "userId:asc", "limit": 1 }
        }),
    )
    .await;
    assert_eq!(paged_nodes["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(paged_nodes["nodes"][0]["id"], json!(user_id.min(zoe_id)));
    let paged_nodes = call(
        &client,
        "grm_node_find",
        json!({
            "model": "GrmMcpSmokeUser",
            "filters": { "smoke_id": smoke_id, "order": "name:asc", "limit": 1 }
        }),
    )
    .await;
    assert_eq!(paged_nodes["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(paged_nodes["nodes"][0]["id"], json!(user_id));
    assert_eq!(
        paged_nodes["nodes"][0]["props"]["name"],
        json!("Alice Updated")
    );

    let updated_edge = call(
        &client,
        "grm_edge_update",
        json!({
            "model": "GRM_MCP_SMOKE_AUTHORED",
            "id": edge_id,
            "props": { "smoke_id": smoke_id }
        }),
    )
    .await;
    assert_eq!(updated_edge["id"], json!(edge_id));

    let found_edges = call(
        &client,
        "grm_edge_find",
        json!({ "model": "GRM_MCP_SMOKE_AUTHORED", "filters": { "id": edge_id, "from": user_id, "to": post_id } }),
    )
    .await;
    assert_eq!(found_edges["edges"].as_array().unwrap().len(), 1);

    let summary_resource = client
        .read_resource(ReadResourceRequestParams::new("grm://graph/summary"))
        .await
        .expect("read Neo4j graph summary resource");
    let [ResourceContents::TextResourceContents { text, .. }] =
        summary_resource.contents.as_slice()
    else {
        panic!("expected one text graph summary resource");
    };
    let summary: Value = serde_json::from_str(text).expect("parse Neo4j summary resource JSON");
    assert_eq!(summary["backend"]["mode"], json!("neo4j"));
    assert_eq!(
        summary["backend"]["scope"],
        json!("session-local runtime schema models")
    );
    // The summary counts every record of a model, whichever run wrote it, so
    // what it should say is what Neo4j holds, not what this run created.
    let users = count_neo4j_label_nodes("GrmMcpSmokeUser").await;
    let posts = count_neo4j_label_nodes("GrmMcpSmokePost").await;
    let authored = count_neo4j_typed_edges("GRM_MCP_SMOKE_AUTHORED").await;
    assert!(users >= 2 && posts >= 1 && authored >= 1);
    assert_eq!(
        summary["nodes"]["by_model"]["GrmMcpSmokeUser"],
        json!(users)
    );
    assert_eq!(
        summary["nodes"]["by_model"]["GrmMcpSmokePost"],
        json!(posts)
    );
    assert_eq!(
        summary["edges"]["by_model"]["GRM_MCP_SMOKE_AUTHORED"],
        json!(authored)
    );

    let paged_edges = call(
        &client,
        "grm_edge_find",
        json!({
            "model": "GRM_MCP_SMOKE_AUTHORED",
            "filters": { "smoke_id": smoke_id, "order": "from:asc,to:asc", "limit": 1 }
        }),
    )
    .await;
    assert_eq!(paged_edges["edges"].as_array().unwrap().len(), 1);

    let delete_rejected = call(
        &client,
        "grm_batch_destructive",
        json!({
            "atomic": true,
            "ops": [
                {
                    "op": "edge_delete",
                    "args": { "model": "GRM_MCP_SMOKE_AUTHORED", "id": edge_id }
                }
            ]
        }),
    )
    .await;
    assert_eq!(delete_rejected["applied"], json!(false));
    assert!(
        delete_rejected["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("requires allow_deletes=true")
    );

    let mutation_result = call(
        &client,
        "grm_batch_destructive",
        json!({
            "atomic": true,
            "allow_deletes": true,
            "response": "detailed",
            "ops": [
                {
                    "op": "node_update",
                    "args": {
                        "model": "GrmMcpSmokePost",
                        "id": post_id,
                        "props": { "title": "Neo4j MCP batch smoke updated" }
                    }
                },
                {
                    "op": "edge_update",
                    "args": {
                        "model": "GRM_MCP_SMOKE_AUTHORED",
                        "id": edge_id,
                        "props": { "smoke_id": smoke_id }
                    }
                },
                {
                    "op": "edge_delete",
                    "args": { "model": "GRM_MCP_SMOKE_AUTHORED", "id": edge_id }
                },
                {
                    "op": "node_delete",
                    "args": { "model": "GrmMcpSmokePost", "id": post_id }
                }
            ]
        }),
    )
    .await;
    assert_eq!(mutation_result["applied"], json!(true));
    assert_eq!(
        mutation_result["counts"]["node_update"]["GrmMcpSmokePost"],
        json!(1)
    );
    assert_eq!(
        mutation_result["counts"]["edge_update"]["GRM_MCP_SMOKE_AUTHORED"],
        json!(1)
    );
    assert_eq!(
        mutation_result["counts"]["edge_delete"]["GRM_MCP_SMOKE_AUTHORED"],
        json!(1)
    );
    assert_eq!(
        mutation_result["counts"]["node_delete"]["GrmMcpSmokePost"],
        json!(1)
    );

    let deleted_edge = call(
        &client,
        "grm_edge_find",
        json!({ "model": "GRM_MCP_SMOKE_AUTHORED", "filters": { "id": edge_id } }),
    )
    .await;
    assert_eq!(deleted_edge["edges"].as_array().unwrap().len(), 0);

    let deleted_post = call(
        &client,
        "grm_node_find",
        json!({ "model": "GrmMcpSmokePost", "filters": { "id": post_id } }),
    )
    .await;
    assert_eq!(deleted_post["nodes"].as_array().unwrap().len(), 0);

    let delete_target_post = call(
        &client,
        "grm_node_create",
        json!({
            "model": "GrmMcpSmokePost",
            "props": { "title": "Neo4j MCP single delete target", "smoke_id": smoke_id }
        }),
    )
    .await;
    let delete_target_post_id = delete_target_post["id"].as_i64().unwrap();
    let delete_target_edge = call(
        &client,
        "grm_edge_create",
        json!({
            "model": "GRM_MCP_SMOKE_AUTHORED",
            "from": user_id,
            "to": delete_target_post_id,
            "props": { "smoke_id": smoke_id }
        }),
    )
    .await;
    let delete_target_edge_id = delete_target_edge["id"].as_i64().unwrap();

    let edge_delete = call(
        &client,
        "grm_edge_delete",
        json!({ "model": "GRM_MCP_SMOKE_AUTHORED", "id": delete_target_edge_id }),
    )
    .await;
    assert_eq!(edge_delete["deleted"], json!(true));

    let deleted_single_edge = call(
        &client,
        "grm_edge_find",
        json!({ "model": "GRM_MCP_SMOKE_AUTHORED", "filters": { "id": delete_target_edge_id } }),
    )
    .await;
    assert_eq!(deleted_single_edge["edges"].as_array().unwrap().len(), 0);

    call(
        &client,
        "grm_node_delete",
        json!({ "model": "GrmMcpSmokePost", "id": delete_target_post_id }),
    )
    .await;

    let user_delete = call(
        &client,
        "grm_node_delete",
        json!({ "model": "GrmMcpSmokeUser", "id": user_id }),
    )
    .await;
    assert_eq!(user_delete["deleted"], json!(true));

    let deleted_user = call(
        &client,
        "grm_node_find",
        json!({ "model": "GrmMcpSmokeUser", "filters": { "id": user_id } }),
    )
    .await;
    assert_eq!(deleted_user["nodes"].as_array().unwrap().len(), 0);

    client.cancel().await.unwrap();
    cleanup_neo4j_smoke_graph(&smoke_id).await;
}

#[tokio::test]
#[ignore = "requires a running Neo4j Bolt endpoint and NEO4J_* env vars"]
async fn neo4j_mcp_round_trips_extended_primitives() {
    let client = neo4j_client().await;
    let smoke_id = unique_smoke_id();
    let _cleanup = Neo4jSmokeCleanup(smoke_id.clone());
    let event_id = json!({ "$grm_type": "uuid", "value": "123e4567-e89b-12d3-a456-426614174000" });

    let result = call(
        &client,
        "grm_batch_write",
        json!({
            "atomic": true,
            "response": "detailed",
            "ops": [
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "GrmMcpPrimitiveEvent",
                        "id_field": "eventId",
                        "fields": [
                            { "name": "smoke_id", "type": "string", "required": true },
                            { "name": "event_id", "type": "uuid", "required": true },
                            { "name": "amount", "type": "decimal", "required": true },
                            { "name": "captured_on", "type": "date", "required": true },
                            { "name": "observed_at", "type": "datetime", "required": true },
                            { "name": "duration", "type": "duration", "required": true },
                            { "name": "payload", "type": "bytes", "required": true }
                        ]
                    }
                },
                {
                    "op": "schema_define_edge",
                    "args": {
                        "name": "GRM_MCP_PRIMITIVE_LINK",
                        "from_model": "GrmMcpPrimitiveEvent",
                        "to_model": "GrmMcpPrimitiveEvent",
                        "id_field": "linkId",
                        "fields": [
                            { "name": "smoke_id", "type": "string", "required": true },
                            { "name": "amount", "type": "decimal", "required": true },
                            { "name": "duration", "type": "duration", "required": true }
                        ]
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "ref": "first",
                        "model": "GrmMcpPrimitiveEvent",
                        "props": {
                            "smoke_id": smoke_id,
                            "event_id": event_id,
                            "amount": { "$grm_type": "decimal", "value": "12.5" },
                            "captured_on": { "$grm_type": "date", "value": "2026-09-21" },
                            "observed_at": { "$grm_type": "datetime", "value": "2026-09-21T09:30:00Z" },
                            "duration": { "$grm_type": "duration", "value": "PT1.5S" },
                            "payload": { "$grm_type": "bytes", "value": "AQID" }
                        }
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "ref": "second",
                        "model": "GrmMcpPrimitiveEvent",
                        "props": {
                            "smoke_id": smoke_id,
                            "event_id": event_id,
                            "amount": { "$grm_type": "decimal", "value": "2" },
                            "captured_on": { "$grm_type": "date", "value": "2026-09-21" },
                            "observed_at": { "$grm_type": "datetime", "value": "2026-09-21T09:29:00Z" },
                            "duration": { "$grm_type": "duration", "value": "PT0.5S" },
                            "payload": { "$grm_type": "bytes", "value": "AQID" }
                        }
                    }
                },
                {
                    "op": "edge_create",
                    "args": {
                        "model": "GRM_MCP_PRIMITIVE_LINK",
                        "from": "first",
                        "to": "second",
                        "props": {
                            "smoke_id": smoke_id,
                            "amount": { "$grm_type": "decimal", "value": "8.25" },
                            "duration": { "$grm_type": "duration", "value": "PT2S" }
                        }
                    }
                }
            ]
        }),
    )
    .await;
    assert_eq!(result["applied"], json!(true));
    let first_id = result["ids"][0]["id"].as_i64().unwrap();
    let edge_id = result["ids"][2]["id"].as_i64().unwrap();

    let found = call(
        &client,
        "grm_node_find",
        json!({
            "model": "GrmMcpPrimitiveEvent",
            "filters": {
                "smoke_id": smoke_id,
                "amount>": { "$grm_type": "decimal", "value": "10" },
                "order": "observed_at:asc"
            }
        }),
    )
    .await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(found["nodes"][0]["id"], json!(first_id));
    assert_eq!(found["nodes"][0]["props"]["event_id"], event_id);
    assert_eq!(
        found["nodes"][0]["props"]["amount"],
        json!({ "$grm_type": "decimal", "value": "12.5" })
    );

    let updated = call(
        &client,
        "grm_node_update",
        json!({
            "model": "GrmMcpPrimitiveEvent",
            "id": first_id,
            "props": { "duration": { "$grm_type": "duration", "value": "PT3S" } }
        }),
    )
    .await;
    assert_eq!(
        updated["props"]["duration"],
        json!({ "$grm_type": "duration", "value": "PT3S" })
    );

    let edges = call(
        &client,
        "grm_edge_find",
        json!({
            "model": "GRM_MCP_PRIMITIVE_LINK",
            "filters": {
                "id": edge_id,
                "duration>": { "$grm_type": "duration", "value": "PT1S" }
            }
        }),
    )
    .await;
    assert_eq!(edges["edges"].as_array().unwrap().len(), 1);
    assert_eq!(
        edges["edges"][0]["props"]["duration"],
        json!({ "$grm_type": "duration", "value": "PT2S" })
    );

    client.cancel().await.unwrap();
    cleanup_neo4j_smoke_graph(&smoke_id).await;
}

#[tokio::test]
#[ignore = "requires a running Neo4j Bolt endpoint and NEO4J_* env vars"]
async fn neo4j_failed_schema_save_does_not_keep_the_model_defined() {
    let temp = tempdir().unwrap();
    let template = temp.path().join("schema.json");
    let log = temp.path().join("schema.json.log");
    let kept = temp.path().join("kept");
    let client = neo4j_client_with_schema_template(Some(&template)).await;
    let smoke_id = unique_smoke_id();
    let _cleanup = Neo4jSmokeCleanup(smoke_id.clone());
    let define_node = |name: &str| {
        json!({
            "name": name,
            "id_field": "recordId",
            "fields": [{ "name": "smoke_id", "type": "string", "required": true }]
        })
    };
    let define_edge = |name: &str| {
        json!({
            "name": name,
            "from_model": "GrmMcpSavedA",
            "to_model": "GrmMcpSavedB",
            "id_field": "linkId",
            "fields": []
        })
    };
    call(
        &client,
        "grm_schema_define_node",
        define_node("GrmMcpSavedA"),
    )
    .await;
    call(
        &client,
        "grm_schema_define_node",
        define_node("GrmMcpSavedB"),
    )
    .await;

    // A directory where the append log belongs makes the schema save fail.
    std::fs::rename(&log, &kept).unwrap();
    std::fs::create_dir(&log).unwrap();
    let error = call_error(
        &client,
        "grm_schema_define_node",
        define_node("GrmMcpGhost"),
    )
    .await;
    assert!(
        error.contains("failed to append durable operation"),
        "{error}"
    );
    let error = call_error(
        &client,
        "grm_schema_define_edge",
        define_edge("GRM_MCP_GHOST"),
    )
    .await;
    assert!(
        error.contains("failed to append durable operation"),
        "{error}"
    );

    // Neither model is defined, so nothing can be written to Neo4j with them.
    let schema = call(&client, "grm_schema_list", json!({})).await;
    assert_eq!(
        schema_model_names(&schema),
        ["GrmMcpSavedA", "GrmMcpSavedB"]
    );
    let error = call_error(
        &client,
        "grm_node_create",
        json!({ "model": "GrmMcpGhost", "props": { "smoke_id": smoke_id } }),
    )
    .await;
    assert!(error.contains("GrmMcpGhost"), "{error}");
    assert_eq!(count_neo4j_smoke_nodes(&smoke_id).await, 0);

    // Once the file can be written again the same definitions are accepted, and a
    // restarted server recovers exactly what this one lists.
    std::fs::remove_dir(&log).unwrap();
    std::fs::rename(&kept, &log).unwrap();
    call(
        &client,
        "grm_schema_define_node",
        define_node("GrmMcpGhost"),
    )
    .await;
    let schema = call(
        &client,
        "grm_schema_define_edge",
        define_edge("GRM_MCP_GHOST"),
    )
    .await;
    let defined = schema_model_names(&schema);
    assert_eq!(
        defined,
        [
            "GrmMcpGhost",
            "GrmMcpSavedA",
            "GrmMcpSavedB",
            "GRM_MCP_GHOST"
        ]
    );
    client.cancel().await.unwrap();

    let restarted = neo4j_client_with_schema_template(Some(&template)).await;
    let schema = call(&restarted, "grm_schema_list", json!({})).await;
    assert_eq!(schema_model_names(&schema), defined);
    restarted.cancel().await.unwrap();
    cleanup_neo4j_smoke_graph(&smoke_id).await;
}

#[tokio::test]
#[ignore = "requires a running Neo4j Bolt endpoint and NEO4J_* env vars"]
async fn neo4j_batch_with_a_failed_schema_save_writes_nothing_to_neo4j() {
    let temp = tempdir().unwrap();
    let template = temp.path().join("schema.json");
    let log = temp.path().join("schema.json.log");
    let client = neo4j_client_with_schema_template(Some(&template)).await;
    let smoke_id = unique_smoke_id();
    let _cleanup = Neo4jSmokeCleanup(smoke_id.clone());
    let batch = json!({
        "atomic": true,
        "ops": [
            {
                "op": "schema_define_node",
                "args": {
                    "name": "GrmMcpBatchSaveA",
                    "id_field": "recordId",
                    "fields": [{ "name": "smoke_id", "type": "string", "required": true }]
                }
            },
            {
                "op": "schema_define_node",
                "args": {
                    "name": "GrmMcpBatchSaveB",
                    "id_field": "recordId",
                    "fields": [{ "name": "smoke_id", "type": "string", "required": true }]
                }
            },
            {
                "op": "node_create",
                "args": { "model": "GrmMcpBatchSaveA", "props": { "smoke_id": smoke_id } }
            },
            {
                "op": "node_create",
                "args": { "model": "GrmMcpBatchSaveB", "props": { "smoke_id": smoke_id } }
            }
        ]
    });

    // A directory where the append log belongs makes the schema save fail.
    std::fs::create_dir(&log).unwrap();
    for tool in ["grm_batch_write", "grm_batch", "grm_batch_destructive"] {
        let error = call_error(&client, tool, batch.clone()).await;
        assert!(
            error.contains("failed to append durable operation"),
            "{tool}: {error}"
        );
        // The error is true: nothing was written, and no model was defined.
        assert_eq!(count_neo4j_smoke_nodes(&smoke_id).await, 0, "{tool}");
        let schema = call(&client, "grm_schema_list", json!({})).await;
        assert!(schema_model_names(&schema).is_empty(), "{tool}: {schema}");
    }

    // So the caller can retry the same batch, and it is written once.
    std::fs::remove_dir(&log).unwrap();
    let result = call(&client, "grm_batch_write", batch).await;
    assert_eq!(result["applied"], json!(true), "{result}");
    assert_eq!(count_neo4j_smoke_nodes(&smoke_id).await, 2);
    client.cancel().await.unwrap();

    // Both definitions were saved, and a restarted server recovers them.
    let restarted = neo4j_client_with_schema_template(Some(&template)).await;
    let schema = call(&restarted, "grm_schema_list", json!({})).await;
    assert_eq!(
        schema_model_names(&schema),
        ["GrmMcpBatchSaveA", "GrmMcpBatchSaveB"]
    );
    restarted.cancel().await.unwrap();
    cleanup_neo4j_smoke_graph(&smoke_id).await;
}

#[tokio::test]
async fn initialize_reports_grm_mcp_package_version() {
    let client = client(&[]).await;
    let info = client.peer_info().expect("server initialize info");

    assert_eq!(info.server_info.name, "grm-mcp");
    assert_eq!(info.server_info.version, env!("CARGO_PKG_VERSION"));

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn schema_define_tools_expose_structured_field_objects() {
    let client = client(&[]).await;
    let tools = client.list_tools(None).await.expect("list tools");

    for tool_name in ["grm_schema_define_node", "grm_schema_define_edge"] {
        let tool = tools
            .tools
            .iter()
            .find(|tool| tool.name == tool_name)
            .unwrap_or_else(|| panic!("missing tool {tool_name}"));
        let fields_schema = tool
            .input_schema
            .get("properties")
            .and_then(|properties| properties.get("fields"))
            .expect("fields schema should be exposed");
        let items = fields_schema
            .get("items")
            .expect("fields should describe array items");

        assert_eq!(fields_schema["type"], json!("array"));
        assert_eq!(items["type"], json!("object"));
        assert_eq!(items["properties"]["name"]["type"], json!("string"));
        assert_eq!(items["properties"]["type"]["type"], json!("string"));
        assert_eq!(items["properties"]["required"]["type"], json!("boolean"));
    }

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn read_only_tools_expose_mcp_safety_annotations() {
    let client = client(&[]).await;
    let tools = client.list_tools(None).await.expect("list tools");

    assert_read_only_tool_annotations(&tools);
    assert_batch_tool_annotations(&tools);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn schema_checkpoint_is_exposed_and_rejects_in_memory_mode() {
    let client = client(&[]).await;
    let tools = client.list_tools(None).await.expect("list tools");
    assert!(
        tools
            .tools
            .iter()
            .any(|tool| tool.name == "grm_schema_checkpoint")
    );

    let error = call_error(&client, "grm_schema_checkpoint", json!({})).await;
    assert!(error.contains("only supported in Neo4j MCP mode"));

    let help = call(
        &client,
        "grm_tool_help",
        json!({ "tool": "grm_schema_checkpoint" }),
    )
    .await;
    assert!(help.to_string().contains(
        "does not create, update, delete, compact, or otherwise modify Neo4j graph data"
    ));

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn find_tools_accept_adapter_filters_through_public_mcp_surface() {
    let client = client(&[]).await;

    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "User",
            "id_field": "userId",
            "fields": [
                { "name": "name", "type": "string", "required": true },
                { "name": "age", "type": "int", "required": true }
            ]
        }),
    )
    .await;
    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "Post",
            "id_field": "postId",
            "fields": [
                { "name": "title", "type": "string", "required": true }
            ]
        }),
    )
    .await;
    call(
        &client,
        "grm_schema_define_edge",
        json!({
            "name": "Authored",
            "from_model": "User",
            "to_model": "Post",
            "id_field": "authoredId",
            "fields": [
                { "name": "year", "type": "int", "required": true }
            ]
        }),
    )
    .await;

    call(
        &client,
        "grm_node_create",
        json!({ "model": "User", "props": { "name": "Alice", "age": 42 } }),
    )
    .await;
    let bob = call(
        &client,
        "grm_node_create",
        json!({ "model": "User", "props": { "name": "Bob", "age": 37 } }),
    )
    .await;
    let post = call(
        &client,
        "grm_node_create",
        json!({ "model": "Post", "props": { "title": "Hello" } }),
    )
    .await;
    call(
        &client,
        "grm_edge_create",
        json!({
            "model": "Authored",
            "from": bob["id"],
            "to": post["id"],
            "props": { "year": 2026 }
        }),
    )
    .await;

    let found_nodes = call(
        &client,
        "grm_node_find",
        json!({
            "model": "User",
            "filters": { "age>": 35, "order": "age:asc", "limit": 1 }
        }),
    )
    .await;
    assert_eq!(found_nodes["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(found_nodes["nodes"][0]["props"]["name"], json!("Bob"));

    let found_edges = call(
        &client,
        "grm_edge_find",
        json!({
            "model": "Authored",
            "filters": { "from": bob["id"], "year": 2026 }
        }),
    )
    .await;
    assert_eq!(found_edges["edges"].as_array().unwrap().len(), 1);
    assert_eq!(found_edges["edges"][0]["to"], post["id"]);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn soml_primitive_values_round_trip_through_public_mcp_surface() {
    let client = client(&[]).await;
    let event_id = json!({
        "$grm_type": "uuid",
        "value": "123e4567-e89b-12d3-a456-426614174000"
    });

    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "Evidence",
            "id_field": "evidenceId",
            "fields": [
                { "name": "event_id", "type": "uuid", "required": true },
                { "name": "amount", "type": "decimal", "required": true }
            ]
        }),
    )
    .await;
    let created = call(
        &client,
        "grm_node_create",
        json!({
            "model": "Evidence",
            "props": {
                "event_id": event_id,
                "amount": { "$grm_type": "decimal", "value": "12.5" }
            }
        }),
    )
    .await;
    assert_eq!(created["props"]["event_id"], event_id);

    let found = call(&client, "grm_node_find", json!({ "model": "Evidence" })).await;
    assert_eq!(
        found["nodes"][0]["props"]["event_id"], event_id,
        "unexpected MCP find response: {found}"
    );

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn batch_tools_expose_structured_operation_objects() {
    let client = client(&[]).await;
    let tools = client.list_tools(None).await.expect("list tools");
    for tool_name in ["grm_batch_write", "grm_batch_destructive", "grm_batch"] {
        let tool = tools
            .tools
            .iter()
            .find(|tool| tool.name == tool_name)
            .unwrap_or_else(|| panic!("missing {tool_name} tool"));
        let ops_schema = tool
            .input_schema
            .get("properties")
            .and_then(|properties| properties.get("ops"))
            .expect("ops schema should be exposed");
        let allow_deletes_schema = tool
            .input_schema
            .get("properties")
            .and_then(|properties| properties.get("allow_deletes"))
            .expect("allow_deletes schema should be exposed");
        let items = ops_schema
            .get("items")
            .expect("ops should describe array items");
        let variants = items
            .get("oneOf")
            .and_then(|value| value.as_array())
            .expect("batch ops should expose structured operation variants");

        assert_eq!(ops_schema["type"], json!("array"));
        assert_eq!(allow_deletes_schema["type"], json!("boolean"));
        assert_eq!(allow_deletes_schema["default"], json!(false));
        assert!(variants.iter().any(|variant| {
            variant["type"] == json!("object")
                && variant["properties"]["op"]["enum"] == json!(["node_create"])
                && variant["properties"]["args"]["properties"]["ref"]["type"] == json!("string")
        }));
        assert!(variants.iter().any(|variant| {
            variant["type"] == json!("object")
                && variant["properties"]["op"]["enum"] == json!(["edge_create"])
                && variant["properties"]["args"]["properties"]["from"]["anyOf"]
                    .as_array()
                    .expect("edge_create from endpoint should expose id/ref choices")
                    .iter()
                    .any(|choice| choice["type"] == json!("string"))
        }));
    }

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn grpc_batch_with_idempotency_key_is_applied_once() {
    let temp = tempdir().unwrap();
    let (endpoint, service) = grpc_service(temp.path().to_path_buf()).await;
    let mcp = grpc_mcp_client(&endpoint, "keyed_batch", "create").await;
    call(
        &mcp,
        "grm_schema_define_node",
        json!({
            "name": "Risk",
            "id_field": "riskId",
            "fields": [{ "name": "title", "type": "string", "required": true }]
        }),
    )
    .await;
    let batch = |title: &str, key: &str| {
        json!({
            "response": "detailed",
            "idempotency_key": key,
            "ops": [{ "op": "node_create", "args": { "model": "Risk", "props": { "title": title } } }]
        })
    };

    let first = call(&mcp, "grm_batch_write", batch("Replay", "key-1")).await;
    assert!(first.get("replayed").is_none());
    let second = call(&mcp, "grm_batch_write", batch("Replay", "key-1")).await;
    assert_eq!(second["replayed"], true);
    assert_eq!(second["ids"], first["ids"]);
    let found = call(&mcp, "grm_node_find", json!({ "model": "Risk" })).await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 1);

    let error = call_error(&mcp, "grm_batch_write", batch("Other", "key-1")).await;
    assert!(
        error.contains("already used for a different request"),
        "{error}"
    );
    let error = call_error(&mcp, "grm_batch_write", batch("Other", "")).await;
    assert!(error.contains("must not be empty"), "{error}");
    mcp.cancel().await.unwrap();
    service.abort();

    // Other modes do not track keys, so they must not appear to honour one.
    let local = client(&[]).await;
    let error = call_error(&local, "grm_batch_write", batch("Local", "key-1")).await;
    assert!(error.contains("only supported in gRPC mode"), "{error}");
    local.cancel().await.unwrap();
}

#[tokio::test]
async fn autocommit_batch_uses_shared_wal_recovery_path() {
    let temp = tempdir().unwrap();
    let path = temp.path().join("mcp-session.json");
    let path_arg = path.to_string_lossy().into_owned();
    let writer = client(&["--autocommit-json", &path_arg]).await;

    call(
        &writer,
        "grm_batch",
        json!({
            "ops": [
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "User",
                        "id_field": "userId",
                        "fields": [
                            { "name": "name", "type": "string", "required": true }
                        ]
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "model": "User",
                        "props": { "name": "Alice" }
                    }
                }
            ]
        }),
    )
    .await;

    writer.cancel().await.unwrap();

    let log = std::fs::read_to_string(path.with_extension("json.log")).unwrap();
    assert!(log.contains("RegisterNodeModel"));
    assert!(log.contains("UpsertNode"));

    let mut recovered = SessionState::new();
    recovered
        .recover_durable(DurabilityFormat::Json, &path)
        .unwrap();
    let nodes = recovered
        .find_nodes(
            "User",
            &std::collections::BTreeMap::from([("name".to_string(), "Alice".to_string())]),
        )
        .unwrap();
    assert_eq!(nodes.len(), 1);

    let reopened = client(&["--autocommit-json", &path_arg]).await;
    let found = call(
        &reopened,
        "grm_node_find",
        json!({ "model": "User", "filters": { "name": "Alice" } }),
    )
    .await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 1);
    reopened.cancel().await.unwrap();
}

#[tokio::test]
async fn autocommit_single_operation_tools_append_wal_records() {
    let temp = tempdir().unwrap();
    let path = temp.path().join("mcp-single-session.json");
    let path_arg = path.to_string_lossy().into_owned();
    let writer = client(&["--autocommit-json", &path_arg]).await;

    call(
        &writer,
        "grm_schema_define_node",
        json!({
            "name": "User",
            "id_field": "userId",
            "fields": [
                { "name": "name", "type": "string", "required": true }
            ]
        }),
    )
    .await;
    call(
        &writer,
        "grm_node_create",
        json!({
            "model": "User",
            "props": { "name": "Alice" }
        }),
    )
    .await;

    writer.cancel().await.unwrap();

    let log = std::fs::read_to_string(path.with_extension("json.log")).unwrap();
    assert!(log.contains("RegisterNodeModel"));
    assert!(log.contains("UpsertNode"));

    let reopened = client(&["--autocommit-json", &path_arg]).await;
    let found = call(
        &reopened,
        "grm_node_find",
        json!({ "model": "User", "filters": { "name": "Alice" } }),
    )
    .await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 1);
    reopened.cancel().await.unwrap();
}

#[tokio::test]
async fn failed_autocommit_save_is_dropped_and_file_reopens() {
    for flag in ["--autocommit-json", "--autocommit-bin"] {
        let temp = tempdir().unwrap();
        let path = temp.path().join("session");
        let log = temp.path().join("session.log");
        let kept = temp.path().join("kept");
        let path_arg = path.to_string_lossy().into_owned();
        let create = |name: &str| json!({ "model": "User", "props": { "name": name } });
        let writer = client(&[flag, &path_arg]).await;
        call(
            &writer,
            "grm_schema_define_node",
            json!({
                "name": "User",
                "id_field": "userId",
                "fields": [{ "name": "name", "type": "string", "required": true }]
            }),
        )
        .await;
        call(&writer, "grm_node_create", create("Alice")).await;

        // A directory where the append log belongs makes the save fail.
        std::fs::rename(&log, &kept).unwrap();
        std::fs::create_dir(&log).unwrap();
        let error = call_error(&writer, "grm_node_create", create("Ghost")).await;
        assert!(error.contains("autocommit failed"), "{error}");

        // Every way of reading is refused, not served from memory, until the saved
        // state can be reloaded.
        let find = json!({ "model": "User" });
        let query = json!({ "command": "node.find User" });
        for (tool, args) in [
            ("grm_node_find", find.clone()),
            ("grm_schema_list", json!({})),
            ("grm_query", query.clone()),
            ("grm_explain", query.clone()),
            ("grm_profile", query),
            ("grm_export", json!({})),
            ("grm_batch_write", json!({ "ops": [] })),
        ] {
            let error = call_error(&writer, tool, args).await;
            assert!(error.contains("could not be reloaded"), "{tool}: {error}");
        }

        // A full disk also leaves part of the failed record behind.
        std::fs::remove_dir(&log).unwrap();
        let mut saved = std::fs::read(&kept).unwrap();
        saved.extend_from_slice(br#"{"UpsertNode":"#);
        std::fs::write(&log, saved).unwrap();
        call(&writer, "grm_node_create", create("Bob")).await;
        let names = |found: Value| -> Vec<String> {
            found["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|node| node["props"]["name"].as_str().unwrap().to_string())
                .collect()
        };
        let found = call(&writer, "grm_node_find", find.clone()).await;
        assert_eq!(names(found), ["Alice", "Bob"]);
        writer.cancel().await.unwrap();

        let reopened = client(&[flag, &path_arg]).await;
        let found = call(&reopened, "grm_node_find", find).await;
        assert_eq!(names(found), ["Alice", "Bob"]);
        reopened.cancel().await.unwrap();
    }
}

#[tokio::test]
async fn autocommit_continues_after_a_write_was_interrupted_by_a_crash() {
    let temp = tempdir().unwrap();
    let path = temp.path().join("session.json");
    let log = temp.path().join("session.json.log");
    let path_arg = path.to_string_lossy().into_owned();
    let define = |name: &str| json!({ "name": name, "id_field": "recordId", "fields": [] });

    let writer = client(&["--autocommit-json", &path_arg]).await;
    call(&writer, "grm_schema_define_node", define("Before")).await;
    writer.cancel().await.unwrap();
    let mut interrupted = std::fs::read(&log).unwrap();
    interrupted.extend_from_slice(br#"{"RegisterNodeModel":"#);
    std::fs::write(&log, interrupted).unwrap();

    let restarted = client(&["--autocommit-json", &path_arg]).await;
    call(&restarted, "grm_schema_define_node", define("After")).await;
    restarted.cancel().await.unwrap();

    let reopened = client(&["--autocommit-json", &path_arg]).await;
    let schema = call(&reopened, "grm_schema_list", json!({}))
        .await
        .to_string();
    assert!(
        schema.contains("Before") && schema.contains("After"),
        "{schema}"
    );
    reopened.cancel().await.unwrap();
}

#[tokio::test]
async fn help_tools_teach_recovery_workflow() {
    let client = client(&[]).await;

    let help = call(&client, "grm_help", json!({})).await;
    assert!(
        help["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|resource| resource == "grm://docs/agent-guide")
    );

    let node_create_help = call(
        &client,
        "grm_tool_help",
        json!({ "tool": "grm_node_create" }),
    )
    .await;
    assert!(node_create_help.to_string().contains("grm_schema_list"));
    assert!(
        node_create_help
            .to_string()
            .contains("missing required field")
    );

    let batch_help = call(&client, "grm_tool_help", json!({ "tool": "grm_batch" })).await;
    assert_eq!(batch_help["defaults"]["atomic"], json!(true));
    assert_eq!(batch_help["defaults"]["allow_deletes"], json!(false));
    assert_eq!(batch_help["defaults"]["response"], json!("summary"));
    assert!(
        batch_help["supported_ops"]
            .as_array()
            .unwrap()
            .iter()
            .any(|op| op == "edge_create")
    );
    assert!(
        batch_help["endpoint_rules"]
            .to_string()
            .contains("must be unique")
    );
    assert!(
        batch_help["result_shape"]["summary"]
            .as_array()
            .unwrap()
            .iter()
            .any(|field| field == "counts")
    );

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn batch_creates_connected_graph_with_refs_and_counts() {
    let client = client(&[]).await;

    let result = call(
        &client,
        "grm_batch",
        json!({
            "atomic": true,
            "response": "detailed",
            "ops": [
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "User",
                        "id_field": "userId",
                        "fields": [
                            { "name": "name", "type": "string", "required": true }
                        ]
                    }
                },
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "Post",
                        "id_field": "postId",
                        "fields": [
                            { "name": "title", "type": "string", "required": true }
                        ]
                    }
                },
                {
                    "op": "schema_define_edge",
                    "args": {
                        "name": "Authored",
                        "from_model": "User",
                        "to_model": "Post",
                        "id_field": "authoredId",
                        "fields": [
                            { "name": "year", "type": "int", "required": true }
                        ]
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "ref": "user:alice",
                        "model": "User",
                        "props": { "name": "Alice" }
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "ref": "post:hello",
                        "model": "Post",
                        "props": { "title": "Hello" }
                    }
                },
                {
                    "op": "edge_create",
                    "args": {
                        "model": "Authored",
                        "from": "user:alice",
                        "to": "post:hello",
                        "props": { "year": 2026 }
                    }
                }
            ]
        }),
    )
    .await;

    assert_eq!(result["applied"], true);
    assert_eq!(result["counts"]["node_create"]["User"], 1);
    assert_eq!(result["counts"]["node_create"]["Post"], 1);
    assert_eq!(result["counts"]["edge_create"]["Authored"], 1);
    assert_eq!(result["errors"], json!([]));
    assert_eq!(result["ids"].as_array().unwrap().len(), 3);

    let found = call(
        &client,
        "grm_edge_find",
        json!({
            "model": "Authored",
            "filters": { "year": 2026 }
        }),
    )
    .await;
    assert_eq!(found["edges"].as_array().unwrap().len(), 1);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn explain_and_profile_return_structured_query_introspection() {
    let import_path = fixture_path("interchange_v1_basic.json");
    let client = client(&["--import-json", &import_path]).await;

    let explain = call(
        &client,
        "grm_explain",
        json!({
            "command": "node.find User name=Alice via=out:Authored:Post"
        }),
    )
    .await;
    assert_eq!(explain["command"], "node.find");
    assert_eq!(explain["target"], "User");
    assert!(
        explain["plan"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step.as_str().unwrap().contains("ExpandOut"))
    );
    assert!(
        explain["plan"]["text"]
            .as_str()
            .unwrap()
            .contains("Return Node")
    );

    let profile = call(
        &client,
        "grm_profile",
        json!({
            "command": "edge.find Authored from=1"
        }),
    )
    .await;
    assert_eq!(profile["command"], "edge.find");
    assert_eq!(profile["target"], "Authored");
    assert_eq!(profile["result_rows"], 1);
    assert!(profile["elapsed"]["micros"].as_u64().is_some());
    assert!(profile["elapsed"]["display"].as_str().is_some());
    let metrics = profile["per_step_metrics"].as_array().unwrap();
    assert!(metrics.len() >= 2);
    assert!(metrics.iter().any(|metric| {
        metric["kind"] == json!("RelationshipEndpointSeek")
            && metric["access_path"] == json!("outgoing_adjacency")
            && metric["input_rows"] == json!(0)
            && metric["output_rows"] == json!(1)
            && metric["elapsed_micros"].as_u64().is_some()
    }));
    assert!(metrics.iter().any(|metric| {
        metric["kind"] == json!("Return")
            && metric["input_rows"] == json!(1)
            && metric["output_rows"] == json!(1)
            && metric["elapsed_micros"].as_u64().is_some()
    }));

    let error = call_error(
        &client,
        "grm_explain",
        json!({
            "command": "node.find User format=jsonl"
        }),
    )
    .await;
    assert!(error.contains("format= is not supported with session.explain or session.profile"));

    let wrong_prefix = call_error(
        &client,
        "grm_profile",
        json!({
            "command": "session.explain node.find User name=Alice"
        }),
    )
    .await;
    assert!(wrong_prefix.contains("expected session.profile command"));

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn failed_atomic_batch_leaves_session_unchanged() {
    let client = client(&[]).await;

    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "Note",
            "id_field": "noteId",
            "fields": [
                { "name": "title", "type": "string", "required": true }
            ]
        }),
    )
    .await;

    let result = call(
        &client,
        "grm_batch",
        json!({
            "atomic": true,
            "ops": [
                {
                    "op": "node_create",
                    "args": {
                        "model": "Note",
                        "props": { "title": "Kept only if batch succeeds" }
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "model": "Note",
                        "props": {}
                    }
                }
            ]
        }),
    )
    .await;

    assert_eq!(result["applied"], false);
    assert_eq!(result["errors"][0]["index"], 1);

    let found = call(
        &client,
        "grm_node_find",
        json!({
            "model": "Note",
            "filters": { "title": "Kept only if batch succeeds" }
        }),
    )
    .await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 0);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn duplicate_batch_refs_are_rejected_and_atomic_batch_rolls_back() {
    let client = client(&[]).await;

    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "Note",
            "id_field": "noteId",
            "fields": [
                { "name": "title", "type": "string", "required": true }
            ]
        }),
    )
    .await;

    let result = call(
        &client,
        "grm_batch",
        json!({
            "atomic": true,
            "ops": [
                {
                    "op": "node_create",
                    "args": {
                        "ref": "note:duplicate",
                        "model": "Note",
                        "props": { "title": "First duplicate ref" }
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "ref": "note:duplicate",
                        "model": "Note",
                        "props": { "title": "Second duplicate ref" }
                    }
                }
            ]
        }),
    )
    .await;

    assert_eq!(result["applied"], false);
    assert_eq!(result["errors"][0]["index"], 1);
    assert!(
        result["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("duplicate batch ref")
    );

    let found = call(
        &client,
        "grm_node_find",
        json!({
            "model": "Note",
            "filters": { "title": "First duplicate ref" }
        }),
    )
    .await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 0);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn batch_deletes_require_explicit_allow_deletes() {
    let client = client(&[]).await;

    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "Note",
            "id_field": "noteId",
            "fields": [
                { "name": "title", "type": "string", "required": true }
            ]
        }),
    )
    .await;
    let created = call(
        &client,
        "grm_node_create",
        json!({
            "model": "Note",
            "props": { "title": "Delete only when allowed" }
        }),
    )
    .await;
    let id = created["id"].as_i64().unwrap();

    let rejected = call(
        &client,
        "grm_batch",
        json!({
            "atomic": true,
            "ops": [
                {
                    "op": "node_delete",
                    "args": { "model": "Note", "id": id }
                }
            ]
        }),
    )
    .await;
    assert_eq!(rejected["applied"], false);
    assert!(
        rejected["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("requires allow_deletes=true")
    );

    let still_found = call(
        &client,
        "grm_node_find",
        json!({
            "model": "Note",
            "filters": { "id": id }
        }),
    )
    .await;
    assert_eq!(still_found["nodes"].as_array().unwrap().len(), 1);

    let allowed = call(
        &client,
        "grm_batch",
        json!({
            "atomic": true,
            "allow_deletes": true,
            "ops": [
                {
                    "op": "node_delete",
                    "args": { "model": "Note", "id": id }
                }
            ]
        }),
    )
    .await;
    assert_eq!(allowed["applied"], true);
    assert_eq!(allowed["counts"]["node_delete"]["Note"], 1);

    let gone = call(
        &client,
        "grm_node_find",
        json!({
            "model": "Note",
            "filters": { "id": id }
        }),
    )
    .await;
    assert_eq!(gone["nodes"].as_array().unwrap().len(), 0);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn batch_write_accepts_create_update_batch() {
    let client = client(&[]).await;

    let result = call(
        &client,
        "grm_batch_write",
        json!({
            "atomic": true,
            "response": "detailed",
            "ops": [
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "WriteNote",
                        "id_field": "noteId",
                        "fields": [
                            { "name": "title", "type": "string", "required": true }
                        ]
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "model": "WriteNote",
                        "props": { "title": "Created through write batch" }
                    }
                }
            ]
        }),
    )
    .await;
    assert_eq!(result["applied"], json!(true));
    let id = result["ids"][0]["id"].as_i64().unwrap();

    let updated = call(
        &client,
        "grm_batch_write",
        json!({
            "ops": [
                {
                    "op": "node_update",
                    "args": {
                        "model": "WriteNote",
                        "id": id,
                        "props": { "title": "Updated through write batch" }
                    }
                }
            ]
        }),
    )
    .await;
    assert_eq!(updated["counts"]["node_update"]["WriteNote"], json!(1));

    let found = call(
        &client,
        "grm_node_find",
        json!({
            "model": "WriteNote",
            "filters": { "id": id, "title": "Updated through write batch" }
        }),
    )
    .await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 1);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn batch_write_rejects_deletes_before_side_effects_even_when_non_atomic() {
    let client = client(&[]).await;

    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "SafeNote",
            "id_field": "noteId",
            "fields": [
                { "name": "title", "type": "string", "required": true }
            ]
        }),
    )
    .await;
    let target = call(
        &client,
        "grm_node_create",
        json!({
            "model": "SafeNote",
            "props": { "title": "Delete target should survive" }
        }),
    )
    .await;
    let target_id = target["id"].as_i64().unwrap();

    let rejected = call_error(
        &client,
        "grm_batch_write",
        json!({
            "atomic": false,
            "ops": [
                {
                    "op": "node_create",
                    "args": {
                        "model": "SafeNote",
                        "props": { "title": "Should not be created" }
                    }
                },
                {
                    "op": "node_delete",
                    "args": { "model": "SafeNote", "id": target_id }
                }
            ]
        }),
    )
    .await;
    assert!(rejected.contains("grm_batch_write rejects node_delete"));
    assert!(rejected.contains("before execution"));

    let created = call(
        &client,
        "grm_node_find",
        json!({
            "model": "SafeNote",
            "filters": { "title": "Should not be created" }
        }),
    )
    .await;
    assert_eq!(created["nodes"].as_array().unwrap().len(), 0);

    let still_found = call(
        &client,
        "grm_node_find",
        json!({
            "model": "SafeNote",
            "filters": { "id": target_id }
        }),
    )
    .await;
    assert_eq!(still_found["nodes"].as_array().unwrap().len(), 1);

    let allow_deletes_rejected = call_error(
        &client,
        "grm_batch_write",
        json!({
            "allow_deletes": true,
            "ops": [
                {
                    "op": "node_update",
                    "args": {
                        "model": "SafeNote",
                        "id": target_id,
                        "props": { "title": "Confused caller" }
                    }
                }
            ]
        }),
    )
    .await;
    assert!(allow_deletes_rejected.contains("rejects allow_deletes=true"));

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn batch_destructive_requires_confirmation_and_deletes_when_allowed() {
    let client = client(&[]).await;

    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "DestructiveNote",
            "id_field": "noteId",
            "fields": [
                { "name": "title", "type": "string", "required": true }
            ]
        }),
    )
    .await;
    let created = call(
        &client,
        "grm_node_create",
        json!({
            "model": "DestructiveNote",
            "props": { "title": "Delete only when confirmed" }
        }),
    )
    .await;
    let id = created["id"].as_i64().unwrap();

    let rejected = call(
        &client,
        "grm_batch_destructive",
        json!({
            "atomic": true,
            "ops": [
                {
                    "op": "node_delete",
                    "args": { "model": "DestructiveNote", "id": id }
                }
            ]
        }),
    )
    .await;
    assert_eq!(rejected["applied"], json!(false));
    assert!(
        rejected["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("requires allow_deletes=true")
    );

    let still_found = call(
        &client,
        "grm_node_find",
        json!({
            "model": "DestructiveNote",
            "filters": { "id": id }
        }),
    )
    .await;
    assert_eq!(still_found["nodes"].as_array().unwrap().len(), 1);

    let deleted = call(
        &client,
        "grm_batch_destructive",
        json!({
            "atomic": true,
            "allow_deletes": true,
            "ops": [
                {
                    "op": "node_delete",
                    "args": { "model": "DestructiveNote", "id": id }
                }
            ]
        }),
    )
    .await;
    assert_eq!(deleted["applied"], json!(true));
    assert_eq!(
        deleted["counts"]["node_delete"]["DestructiveNote"],
        json!(1)
    );

    let gone = call(
        &client,
        "grm_node_find",
        json!({
            "model": "DestructiveNote",
            "filters": { "id": id }
        }),
    )
    .await;
    assert_eq!(gone["nodes"].as_array().unwrap().len(), 0);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn non_atomic_batch_reports_partial_success() {
    let client = client(&[]).await;

    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "Note",
            "id_field": "noteId",
            "fields": [
                { "name": "title", "type": "string", "required": true }
            ]
        }),
    )
    .await;

    let result = call(
        &client,
        "grm_batch",
        json!({
            "atomic": false,
            "ops": [
                {
                    "op": "node_create",
                    "args": {
                        "model": "Note",
                        "props": { "title": "Partial success" }
                    }
                },
                {
                    "op": "node_create",
                    "args": {
                        "model": "Note",
                        "props": {}
                    }
                }
            ]
        }),
    )
    .await;

    assert_eq!(result["applied"], false);
    assert_eq!(result["atomic"], false);
    assert_eq!(result["counts"]["node_create"]["Note"], 1);
    assert_eq!(result["errors"][0]["index"], 1);

    let found = call(
        &client,
        "grm_node_find",
        json!({
            "model": "Note",
            "filters": { "title": "Partial success" }
        }),
    )
    .await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 1);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn export_json_flag_writes_readable_graph_after_mutation() {
    let temp = tempdir().unwrap();
    let export_path = temp.path().join("graph.export.json");
    let export_path_arg = export_path.to_string_lossy().to_string();
    let client = client(&["--export-json", &export_path_arg]).await;

    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "Note",
            "id_field": "noteId",
            "fields": [
                { "name": "title", "type": "string", "required": true }
            ]
        }),
    )
    .await;
    call(
        &client,
        "grm_node_create",
        json!({
            "model": "Note",
            "props": { "title": "export smoke" }
        }),
    )
    .await;

    let exported: Value =
        serde_json::from_str(&std::fs::read_to_string(&export_path).unwrap()).unwrap();
    assert_eq!(exported["format"], "grm.interchange");
    assert_eq!(
        exported["data"]["nodes"][0]["props"]["title"],
        "export smoke"
    );

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn failed_grm_query_preserves_stdio_session_state() {
    let import_path = fixture_path("interchange_v1_basic.json");
    let client = client(&["--import-json", &import_path]).await;

    let error = call_error(
        &client,
        "grm_query",
        json!({
            "command": "node.find MissingModel name=\"Alice\""
        }),
    )
    .await;
    assert!(!error.is_empty());

    let found = call(
        &client,
        "grm_node_find",
        json!({
            "model": "User",
            "filters": { "name": "Alice" }
        }),
    )
    .await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 1);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn failed_structured_mutation_preserves_stdio_session_state() {
    let client = client(&[]).await;

    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "Note",
            "id_field": "noteId",
            "fields": [
                { "name": "title", "type": "string", "required": true }
            ]
        }),
    )
    .await;

    let error = call_error(
        &client,
        "grm_node_create",
        json!({
            "model": "Note",
            "props": {}
        }),
    )
    .await;
    assert!(!error.is_empty());

    let created = call(
        &client,
        "grm_node_create",
        json!({
            "model": "Note",
            "props": { "title": "After failed create" }
        }),
    )
    .await;
    assert_eq!(created["props"]["title"], "After failed create");

    let found = call(
        &client,
        "grm_node_find",
        json!({
            "model": "Note",
            "filters": { "title": "After failed create" }
        }),
    )
    .await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 1);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn failed_import_into_non_empty_session_preserves_existing_graph() {
    let import_path = fixture_path("interchange_v1_basic.json");
    let client = client(&[]).await;

    call(
        &client,
        "grm_schema_define_node",
        json!({
            "name": "Note",
            "id_field": "noteId",
            "fields": [
                { "name": "title", "type": "string", "required": true }
            ]
        }),
    )
    .await;
    call(
        &client,
        "grm_node_create",
        json!({
            "model": "Note",
            "props": { "title": "Keep me" }
        }),
    )
    .await;

    let error = call_error(
        &client,
        "grm_import",
        json!({
            "path": import_path
        }),
    )
    .await;
    assert!(!error.is_empty());

    let found = call(
        &client,
        "grm_node_find",
        json!({
            "model": "Note",
            "filters": { "title": "Keep me" }
        }),
    )
    .await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 1);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn import_find_traverse_and_export_basic_interchange() {
    let import_path = fixture_path("interchange_v1_basic.json");
    let client = client(&["--import-json", &import_path]).await;

    let found = call(
        &client,
        "grm_node_find",
        json!({
            "model": "User",
            "filters": { "name": "Alice" }
        }),
    )
    .await;
    assert_eq!(found["nodes"].as_array().unwrap().len(), 1);

    let traversal = call(
        &client,
        "grm_query",
        json!({
            "command": "node.find User name=\"Alice\" via=out:Authored:Post"
        }),
    )
    .await;
    assert!(traversal["output"].as_str().unwrap().contains("Post"));

    let created = call(
        &client,
        "grm_node_create",
        json!({
            "model": "Post",
            "props": {
                "title": "MCP Note"
            }
        }),
    )
    .await;
    assert_eq!(created["props"]["title"], "MCP Note");

    let exported = call(&client, "grm_export", json!({ "path": null })).await;
    assert_eq!(exported["format"], "grm.interchange");
    assert_eq!(exported["data"]["nodes"].as_array().unwrap().len(), 3);

    client.cancel().await.unwrap();
}

fn migration_records(path: &std::path::Path) -> Vec<Value> {
    let mut log = path.as_os_str().to_owned();
    log.push(".migrations.jsonl");
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn autocommit_can_create_a_storage_format_version_1_workspace() {
    let temp = tempdir().unwrap();
    let path = temp.path().join("versioned.bin");
    let path_arg = path.to_string_lossy().into_owned();
    let args = [
        "--autocommit-bin",
        path_arg.as_str(),
        "--format-version",
        "1",
        "--operator",
        "ada",
    ];

    let writer = client(&args).await;
    call(
        &writer,
        "grm_schema_define_node",
        json!({ "name": "User", "id_field": "userId", "fields": [] }),
    )
    .await;
    writer.cancel().await.unwrap();

    let records = migration_records(&path);
    assert_eq!(records.len(), 2);
    assert_eq!(records[1]["status"], "verified");
    assert_eq!(records[1]["operator"], "ada");
    assert_eq!(records[1]["operatorSource"], "claimed");
    let expected = grm_rs::StorageFormat::V1 {
        migration: Some(records[1]["migrationId"].as_str().unwrap().to_string()),
    };
    let loaded = grm_rs::Workspace::load(DurabilityFormat::Binary, &path).unwrap();
    assert_eq!(loaded.storage_format(), &expected);
    assert_eq!(loaded.state().model_list().len(), 1);

    // Reopening with the same option resumes the workspace, with no new run.
    let reopened = client(&args).await;
    let schema = call(&reopened, "grm_schema_list", json!({}))
        .await
        .to_string();
    assert!(schema.contains("User"), "{schema}");
    reopened.cancel().await.unwrap();
    assert_eq!(migration_records(&path).len(), 2);

    // Asking for another version than the workspace has is refused at startup.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_grm-mcp"))
        .args([
            "--autocommit-bin",
            path_arg.as_str(),
            "--format-version",
            "0",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("already exists in storage format version 1"),
        "{stderr}"
    );

    // An operator without a version is a usage error.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_grm-mcp"))
        .args(["--operator", "ada"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[tokio::test]
async fn grpc_mcp_create_mode_can_create_a_storage_format_version_1_workspace() {
    let temp = tempdir().unwrap();
    let (endpoint, shutdown, task) =
        restartable_grpc_service(temp.path().into(), "127.0.0.1:0").await;

    let command = Command::new(env!("CARGO_BIN_EXE_grm-mcp"));
    let client = ()
        .serve(
            TokioChildProcess::new(command.configure(|cmd| {
                cmd.kill_on_drop(true)
                    .env("GRM_BACKEND", "grpc")
                    .env("GRM_SERVICE_ENDPOINT", &endpoint)
                    .env("GRM_WORKSPACE_REF", "versioned-memory")
                    .env("GRM_SERVICE_WORKSPACE_MODE", "create")
                    .env("GRM_SERVICE_WORKSPACE_FORMAT_VERSION", "1");
            }))
            .expect("spawn grm-mcp in gRPC service mode"),
        )
        .await
        .expect("connect to grm-mcp in gRPC service mode");
    call(&client, "grm_schema_list", json!({})).await;
    client.cancel().await.unwrap();

    let records = migration_records(&temp.path().join("versioned-memory.bin"));
    assert_eq!(records[1]["status"], "verified");
    assert_eq!(records[1]["operatorSource"], "unauthenticated");

    // Only create mode may choose a version.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_grm-mcp"))
        .env("GRM_BACKEND", "grpc")
        .env("GRM_SERVICE_ENDPOINT", &endpoint)
        .env("GRM_WORKSPACE_REF", "versioned-memory")
        .env("GRM_SERVICE_WORKSPACE_MODE", "create-or-open")
        .env("GRM_SERVICE_WORKSPACE_FORMAT_VERSION", "1")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("GRM_SERVICE_WORKSPACE_MODE=create"),
        "{stderr}"
    );

    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
}

/// Seeds two work sessions and two projects through `grm_batch_write` and
/// checks traversal filters where the returned node's first path is not the
/// matching one (issue #190). Session `a` links to grm-rs (45 minutes) and
/// then sygnal (15); session `b` links to grm-rs (60).
async fn assert_traversal_filters_pick_matching_paths(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
) {
    let node = |reference: &str, model: &str, key: &str, value: &str| {
        json!({
            "op": "node_create",
            "args": { "ref": reference, "model": model, "props": { key: value } }
        })
    };
    let edge = |from: &str, to: &str, minutes: i64| {
        json!({
            "op": "edge_create",
            "args": {
                "model": "FILTER_WORKED_ON",
                "from": from,
                "to": to,
                "props": { "minutes": minutes }
            }
        })
    };
    let seeded = call(
        client,
        "grm_batch_write",
        json!({
            "atomic": true,
            "response": "detailed",
            "ops": [
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "FilterSession",
                        "id_field": "sessionId",
                        "fields": [{ "name": "label", "type": "string", "required": true }]
                    }
                },
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "FilterProject",
                        "id_field": "projectId",
                        "fields": [{ "name": "name", "type": "string", "required": true }]
                    }
                },
                {
                    "op": "schema_define_edge",
                    "args": {
                        "name": "FILTER_WORKED_ON",
                        "from_model": "FilterSession",
                        "to_model": "FilterProject",
                        "id_field": "workedOnId",
                        "fields": [{ "name": "minutes", "type": "int", "required": true }]
                    }
                },
                node("a", "FilterSession", "label", "a"),
                node("b", "FilterSession", "label", "b"),
                node("grm_rs", "FilterProject", "name", "grm-rs"),
                node("sygnal", "FilterProject", "name", "sygnal"),
                edge("a", "grm_rs", 45),
                edge("a", "sygnal", 15),
                edge("b", "grm_rs", 60)
            ]
        }),
    )
    .await;
    assert_eq!(seeded["applied"], json!(true));
    let a = seeded["ids"][0]["id"].clone();
    let b = seeded["ids"][1]["id"].clone();
    let grm_rs = seeded["ids"][2]["id"].clone();
    let sygnal = seeded["ids"][3]["id"].clone();

    let find = |extra: Value| {
        let mut args = json!({
            "model": "FilterSession",
            "via": ["out:FILTER_WORKED_ON:FilterProject"]
        });
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        async move { call(client, "grm_node_find", args).await }
    };
    let node_ids = |found: &Value| {
        found["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| node["id"].clone())
            .collect::<Vec<_>>()
    };

    // `a` reaches sygnal on its second link.
    let roots = find(json!({ "end_filters": { "name": "sygnal" }, "return": "root" })).await;
    assert_eq!(node_ids(&roots), vec![a.clone()]);

    // grm-rs is first reached by the 45 minute link, then by the 60 one.
    let ends = find(json!({ "edge_filters": { "minutes>=": 60 }, "return": "end" })).await;
    assert_eq!(node_ids(&ends), vec![grm_rs]);

    let roots = find(json!({ "edge_filters": { "minutes<=": 15 }, "return": "root" })).await;
    assert_eq!(node_ids(&roots), vec![a.clone()]);

    let edges = find(json!({ "end_filters": { "name": "sygnal" }, "return": "edge" })).await;
    assert_eq!(edges["edges"].as_array().unwrap().len(), 1);
    assert_eq!(edges["edges"][0]["from"], a);
    assert_eq!(edges["edges"][0]["to"], sygnal);

    // Paging counts the roots that passed the filter.
    let paged = find(json!({
        "edge_filters": { "minutes>=": 45 },
        "return": "root",
        "order": "label:desc"
    }))
    .await;
    assert_eq!(node_ids(&paged), vec![b, a.clone()]);
    let paged = find(json!({
        "edge_filters": { "minutes>=": 45 },
        "return": "root",
        "order": "label:desc",
        "offset": 1,
        "limit": 1
    }))
    .await;
    assert_eq!(node_ids(&paged), vec![a]);
}

#[tokio::test]
async fn local_mode_traversal_filters_pick_matching_paths() {
    let client = client(&[]).await;
    assert_traversal_filters_pick_matching_paths(&client).await;
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn grpc_service_mode_traversal_filters_pick_matching_paths() {
    let temp = tempdir().unwrap();
    let (endpoint, service) = grpc_service(temp.path().to_path_buf()).await;
    let workspace_ref = unique_smoke_id();
    let client = grpc_mcp_client(&endpoint, &workspace_ref, "create").await;
    assert_traversal_filters_pick_matching_paths(&client).await;
    client.cancel().await.unwrap();
    service.abort();
}

/// Seeds three events and two targets through `grm_batch_write` and checks
/// that a filter on the starting model selects the same nodes with or without
/// `via`, for every value kind (issue #199). The events are low, mid and high
/// in every field. Event 1 links to both targets, event 2 to the first and
/// event 3 to the second.
async fn assert_traversal_root_filters_match_the_flat_find(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
) {
    let tagged = |kind: &str, value: &str| json!({ "$grm_type": kind, "value": value });
    let field = |name: &str, kind: &str| json!({ "name": name, "type": kind, "required": true });
    let event = |reference: &str, props: Value| {
        json!({
            "op": "node_create",
            "args": { "ref": reference, "model": "RootFilterEvent", "props": props }
        })
    };
    let target = |reference: &str| {
        json!({
            "op": "node_create",
            "args": { "ref": reference, "model": "RootFilterTarget", "props": { "name": reference } }
        })
    };
    let edge = |from: &str, to: &str| {
        json!({
            "op": "edge_create",
            "args": { "model": "ROOT_FILTER_HAS", "from": from, "to": to, "props": {} }
        })
    };
    let seeded = call(
        client,
        "grm_batch_write",
        json!({
            "atomic": true,
            "response": "detailed",
            "ops": [
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "RootFilterEvent",
                        "id_field": "evId",
                        "fields": [
                            field("label", "string"),
                            field("n", "int"),
                            field("f", "float"),
                            field("ok", "bool"),
                            field("raw", "bytes"),
                            field("amt", "decimal"),
                            field("day", "date"),
                            field("at", "datetime"),
                            field("dur", "duration"),
                            field("uid", "uuid")
                        ]
                    }
                },
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "RootFilterTarget",
                        "id_field": "tId",
                        "fields": [field("name", "string")]
                    }
                },
                {
                    "op": "schema_define_edge",
                    "args": {
                        "name": "ROOT_FILTER_HAS",
                        "from_model": "RootFilterEvent",
                        "to_model": "RootFilterTarget",
                        "id_field": "hasId",
                        "fields": []
                    }
                },
                event("e1", json!({
                    "label": "apple", "n": 1, "f": 1.5, "ok": false,
                    "raw": tagged("bytes", "AQ=="),
                    "amt": tagged("decimal", "1.5"),
                    "day": tagged("date", "2026-01-10"),
                    "at": tagged("datetime", "2026-01-10T08:00:00Z"),
                    "dur": tagged("duration", "PT30S"),
                    "uid": tagged("uuid", "11111111-1111-4111-8111-111111111111")
                })),
                event("e2", json!({
                    "label": "banana", "n": 5, "f": 2.5, "ok": true,
                    "raw": tagged("bytes", "Ag=="),
                    "amt": tagged("decimal", "2.25"),
                    "day": tagged("date", "2026-06-15"),
                    "at": tagged("datetime", "2026-06-15T10:00:00Z"),
                    "dur": tagged("duration", "PT60S"),
                    "uid": tagged("uuid", "22222222-2222-4222-8222-222222222222")
                })),
                event("e3", json!({
                    "label": "cherry", "n": 9, "f": 10.5, "ok": true,
                    "raw": tagged("bytes", "Aw=="),
                    "amt": tagged("decimal", "10"),
                    "day": tagged("date", "2026-12-25"),
                    "at": tagged("datetime", "2026-12-25T23:59:59Z"),
                    "dur": tagged("duration", "PT600S"),
                    "uid": tagged("uuid", "33333333-3333-4333-8333-333333333333")
                })),
                target("t1"),
                target("t2"),
                edge("e1", "t1"),
                edge("e1", "t2"),
                edge("e2", "t1"),
                edge("e3", "t2")
            ]
        }),
    )
    .await;
    assert_eq!(seeded["applied"], json!(true));
    let e1 = seeded["ids"][0]["id"].clone();
    let e2 = seeded["ids"][1]["id"].clone();
    let e3 = seeded["ids"][2]["id"].clone();
    let t1 = seeded["ids"][3]["id"].clone();
    let t2 = seeded["ids"][4]["id"].clone();

    let find = |filters: Value, extra: Value| {
        let mut args = json!({ "model": "RootFilterEvent", "filters": filters });
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        async move { call(client, "grm_node_find", args).await }
    };
    let node_ids = |found: &Value| {
        found["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| node["id"].clone())
            .collect::<Vec<_>>()
    };
    let via = json!({ "via": ["out:ROOT_FILTER_HAS:RootFilterTarget"], "return": "root" });

    // The mid event's value of every ordered field.
    let pivots = [
        ("label", json!("banana")),
        ("n", json!(5)),
        ("f", json!(2.5)),
        ("raw", tagged("bytes", "Ag==")),
        ("amt", tagged("decimal", "2.25")),
        ("day", tagged("date", "2026-06-15")),
        ("at", tagged("datetime", "2026-06-15T10:00:00Z")),
        ("dur", tagged("duration", "PT60S")),
        (
            "uid",
            tagged("uuid", "22222222-2222-4222-8222-222222222222"),
        ),
    ];
    let cases = [
        ("", vec![e2.clone()]),
        ("!", vec![e1.clone(), e3.clone()]),
        (">", vec![e3.clone()]),
        (">=", vec![e2.clone(), e3.clone()]),
        ("<", vec![e1.clone()]),
        ("<=", vec![e1.clone(), e2.clone()]),
    ];
    for (field, pivot) in &pivots {
        for (op, expected) in &cases {
            let filters = json!({ format!("{field}{op}"): pivot });
            let flat = find(filters.clone(), json!({})).await;
            assert_eq!(&node_ids(&flat), expected, "flat {field}{op}");
            let traversed = find(filters, via.clone()).await;
            assert_eq!(&node_ids(&traversed), expected, "traversed {field}{op}");
        }
    }
    // Bool: event 1 is false, the others true.
    for (op, expected) in [
        (">=", vec![e2.clone(), e3.clone()]),
        ("<", vec![e1.clone()]),
    ] {
        let filters = json!({ format!("ok{op}"): true });
        let flat = find(filters.clone(), json!({})).await;
        assert_eq!(node_ids(&flat), expected, "flat ok{op}");
        let traversed = find(filters, via.clone()).await;
        assert_eq!(node_ids(&traversed), expected, "traversed ok{op}");
    }

    // Only event 3 is after June. It reaches t2, which is first reached from
    // event 1.
    let late = json!({ "day>": tagged("date", "2026-06-15") });
    let ends = find(
        late.clone(),
        json!({ "via": ["out:ROOT_FILTER_HAS:RootFilterTarget"], "return": "end" }),
    )
    .await;
    assert_eq!(node_ids(&ends), vec![t2.clone()]);
    let edges = find(
        late,
        json!({ "via": ["out:ROOT_FILTER_HAS:RootFilterTarget"], "return": "edge" }),
    )
    .await;
    assert_eq!(edges["edges"].as_array().unwrap().len(), 1);
    assert_eq!(edges["edges"][0]["from"], e3);
    assert_eq!(edges["edges"][0]["to"], t2);

    // Event 2 is the only one from June on that reaches t1.
    let both = find(
        json!({ "day>=": tagged("date", "2026-06-15") }),
        json!({
            "via": ["out:ROOT_FILTER_HAS:RootFilterTarget"],
            "end_filters": { "name": "t1" },
            "return": "root"
        }),
    )
    .await;
    assert_eq!(node_ids(&both), vec![e2]);
    let ends = find(
        json!({ "day>=": tagged("date", "2026-06-15") }),
        json!({
            "via": ["out:ROOT_FILTER_HAS:RootFilterTarget"],
            "end_filters": { "name": "t1" },
            "return": "end"
        }),
    )
    .await;
    assert_eq!(node_ids(&ends), vec![t1]);
}

#[tokio::test]
async fn local_mode_traversal_root_filters_match_the_flat_find() {
    let client = client(&[]).await;
    assert_traversal_root_filters_match_the_flat_find(&client).await;
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn grpc_service_mode_traversal_root_filters_match_the_flat_find() {
    let temp = tempdir().unwrap();
    let (endpoint, service) = grpc_service(temp.path().to_path_buf()).await;
    let workspace_ref = unique_smoke_id();
    let client = grpc_mcp_client(&endpoint, &workspace_ref, "create").await;
    assert_traversal_root_filters_match_the_flat_find(&client).await;
    client.cancel().await.unwrap();
    service.abort();
}
