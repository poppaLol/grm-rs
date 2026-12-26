//! Filters on fields that are not strings, through `grm_explain` and
//! `grm_profile` in gRPC mode. Both take command text, and the service
//! accepts typed values only, so the MCP server types the text of a filter
//! from the schema before it sends the request. The conformance corpus covers
//! `node.find`; this covers `edge.find` and a value that does not fit its
//! field.

use std::collections::BTreeMap;

use grm_rs::{
    DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType,
    NodeCreateRequest,
};
use grm_service_api::{
    GrpcWorkspaceClient, GrpcWorkspaceMode, GrpcWorkspaceService, ServiceSecurityConfig,
};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, JsonObject};
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio_stream::wrappers::TcpListenerStream;

type Client = rmcp::service::RunningService<rmcp::RoleClient, ()>;

const WORKSPACE: &str = "filter-typing";

/// The settings that choose a backend or a service, set here and nowhere else.
const BACKEND_SETTINGS: [&str; 6] = [
    "GRM_BACKEND",
    "GRM_SERVICE_ENDPOINT",
    "GRM_WORKSPACE_REF",
    "GRM_SERVICE_WORKSPACE_MODE",
    "GRM_SERVICE_WORKSPACE_FORMAT",
    "GRM_SCHEMA_TEMPLATE",
];

fn field(name: &str, value_type: FieldValueType) -> FieldSpec {
    FieldSpec {
        name: name.into(),
        value_type,
        required: false,
    }
}

fn tagged(kind: &str, value: &str) -> Value {
    json!({"$grm_type": kind, "value": value})
}

/// A service holding three `Thing` nodes joined in a ring by three `JOINS`
/// edges, and a `grm-mcp` child in gRPC mode on it. Both belong to this test
/// alone.
struct Fixture {
    client: Client,
    service: tokio::task::JoinHandle<()>,
    _workspace_root: tempfile::TempDir,
}

impl Fixture {
    async fn start() -> Self {
        let workspace_root = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let service = GrpcWorkspaceService::with_local_workspace_root(
            workspace_root.path(),
            ServiceSecurityConfig::anonymous_local(),
        );
        let service = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(service.into_server())
                .serve_with_incoming(TcpListenerStream::new(listener))
                .await
                .unwrap();
        });
        let mut workspace =
            GrpcWorkspaceClient::connect(&endpoint, WORKSPACE, GrpcWorkspaceMode::Create)
                .await
                .unwrap();
        workspace
            .define_node(DefineNodeRequest {
                name: "Thing".into(),
                id_field: "thingId".into(),
                fields: vec![field("n", FieldValueType::Int)],
            })
            .await
            .unwrap();
        workspace
            .define_edge(DefineEdgeRequest {
                name: "JOINS".into(),
                from_model: "Thing".into(),
                to_model: "Thing".into(),
                id_field: "joinsId".into(),
                fields: vec![
                    field("w", FieldValueType::Int),
                    field("on", FieldValueType::Date),
                    field("raw", FieldValueType::Bytes),
                ],
            })
            .await
            .unwrap();
        let mut things = Vec::new();
        for n in [1, 5, 9] {
            let thing = workspace
                .create_node(NodeCreateRequest {
                    model: "Thing".into(),
                    props: BTreeMap::from([("n".into(), json!(n))]),
                })
                .await
                .unwrap();
            things.push(thing.id);
        }
        for (index, (w, on, raw)) in [
            (1, "2026-01-01", "AQ=="),
            (5, "2026-06-15", "Ag=="),
            (9, "2026-12-31", "Aw=="),
        ]
        .into_iter()
        .enumerate()
        {
            workspace
                .create_edge(EdgeCreateRequest {
                    model: "JOINS".into(),
                    from: things[index],
                    to: things[(index + 1) % things.len()],
                    props: BTreeMap::from([
                        ("w".into(), json!(w)),
                        ("on".into(), tagged("date", on)),
                        ("raw".into(), tagged("bytes", raw)),
                    ]),
                })
                .await
                .unwrap();
        }
        workspace.close().await.unwrap();

        let command = Command::new(env!("CARGO_BIN_EXE_grm-mcp"));
        let client = ()
            .serve(
                TokioChildProcess::new(command.configure(|cmd| {
                    cmd.kill_on_drop(true);
                    for name in BACKEND_SETTINGS {
                        cmd.env_remove(name);
                    }
                    cmd.env("GRM_BACKEND", "grpc")
                        .env("GRM_SERVICE_ENDPOINT", &endpoint)
                        .env("GRM_WORKSPACE_REF", WORKSPACE)
                        .env("GRM_SERVICE_WORKSPACE_MODE", "open");
                }))
                .expect("spawn grm-mcp"),
            )
            .await
            .expect("connect to grm-mcp");
        Self {
            client,
            service,
            _workspace_root: workspace_root,
        }
    }

    /// A tool's structured answer to a command, or the error it gave.
    async fn call(&self, tool: &str, command: &str) -> Result<Value, String> {
        let arguments: JsonObject = json!({"command": command})
            .as_object()
            .cloned()
            .unwrap_or_default();
        let result = self
            .client
            .call_tool(CallToolRequestParams::new(tool.to_string()).with_arguments(arguments))
            .await
            .map_err(|err| err.to_string())?;
        if result.is_error == Some(true) {
            return Err(format!("{:?}", result.content));
        }
        result
            .structured_content
            .ok_or_else(|| "the tool gave no structured content".to_string())
    }

    async fn stop(self) {
        self.client.cancel().await.expect("stop grm-mcp");
        self.service.abort();
    }
}

#[tokio::test]
async fn edge_find_filters_on_int_date_and_bytes_fields_are_typed() {
    let fixture = Fixture::start().await;

    for filter in ["w>=5", "on>=2026-06-15", "raw>=Ag=="] {
        let command = format!("edge.find JOINS {filter}");

        let explained = fixture.call("grm_explain", &command).await;
        assert!(explained.is_ok(), "grm_explain {command}: {explained:?}");

        let profiled = fixture
            .call("grm_profile", &command)
            .await
            .unwrap_or_else(|err| panic!("grm_profile {command}: {err}"));
        assert_eq!(profiled["result_rows"], json!(2), "{command}: {profiled}");
    }

    fixture.stop().await;
}

#[tokio::test]
async fn a_filter_value_that_does_not_fit_its_field_is_reported_as_typed() {
    let fixture = Fixture::start().await;

    for (command, message) in [
        (
            "node.find Thing n=abc",
            "predicate field 'n' for model 'Thing' must be int: expected int value, got 'abc'",
        ),
        (
            "edge.find JOINS w=abc",
            "predicate field 'w' for link 'JOINS' must be int: expected int value, got 'abc'",
        ),
        (
            "edge.find JOINS on=June",
            "predicate field 'on' for link 'JOINS' must be date: \
             expected canonical date value YYYY-MM-DD, got 'June'",
        ),
        (
            "edge.find JOINS raw=!!",
            "predicate field 'raw' for link 'JOINS' must be bytes: \
             expected canonical base64 bytes value, got '!!'",
        ),
    ] {
        for tool in ["grm_explain", "grm_profile"] {
            let error = fixture
                .call(tool, command)
                .await
                .expect_err("a value that does not fit is refused");
            assert!(error.contains(message), "{tool} {command}: {error}");
        }
    }

    fixture.stop().await;
}
