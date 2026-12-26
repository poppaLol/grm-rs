//! Filters on fields that are not strings, through the gateway's query
//! endpoint. The service accepts typed values only, so the gateway types the
//! text of a filter from the schema before it sends the request. The
//! conformance corpus covers `node.find`; this covers `edge.find`, a value
//! that does not fit its field, and `limit=0`.

use std::collections::BTreeMap;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use grm_rs::{
    DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType,
    NodeCreateRequest,
};
use grm_service_api::{
    GrpcWorkspaceClient, GrpcWorkspaceMode, GrpcWorkspaceService, ServiceSecurityConfig,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;

const WORKSPACE: &str = "filter-typing";

struct Gateway {
    process: Child,
    service: tokio::task::JoinHandle<()>,
    _workspace_root: tempfile::TempDir,
    client: reqwest::Client,
    url: String,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        self.service.abort();
    }
}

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

impl Gateway {
    /// A service holding three `Thing` nodes joined in a ring by three
    /// `JOINS` edges, and a gateway in front of it. Both servers and all data
    /// belong to this test alone.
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

        let http_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        drop(http_listener);
        let process = Command::new(env!("CARGO_BIN_EXE_grm-flight-deck-gateway"))
            .env_clear()
            .env("GRM_SERVICE_ENDPOINT", endpoint)
            .env("GRM_FLIGHT_DECK_GATEWAY_BIND", http_addr.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let gateway = Self {
            process,
            service,
            _workspace_root: workspace_root,
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
            url: format!("http://{http_addr}/api/workspaces/{WORKSPACE}"),
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if gateway
                    .client
                    .get(format!("{}/snapshot", gateway.url))
                    .send()
                    .await
                    .is_ok()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("gateway did not start");
        gateway
    }

    /// The status and body the gateway gives one command.
    async fn ask(&self, command: &str) -> (StatusCode, String) {
        let response = self
            .client
            .post(format!("{}/query", self.url))
            .json(&json!({"command": command}))
            .send()
            .await
            .unwrap();
        (response.status(), response.text().await.unwrap())
    }

    /// The gateway's answer to a command it must accept.
    async fn query(&self, command: &str) -> Value {
        let (status, body) = self.ask(command).await;
        assert_eq!(status, StatusCode::OK, "{command}: {body}");
        serde_json::from_str(&body).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn edge_find_filters_on_int_date_and_bytes_fields_are_typed() {
    let gateway = Gateway::start().await;

    for filter in ["w>=5", "on>=2026-06-15", "raw>=Ag=="] {
        let command = format!("edge.find JOINS {filter}");
        let found = gateway.query(&command).await;
        assert_eq!(
            found["result"]["edges"].as_array().map(Vec::len),
            Some(2),
            "{command}: {found}"
        );

        gateway.query(&format!("session.explain {command}")).await;

        let profiled = gateway.query(&format!("session.profile {command}")).await;
        assert_eq!(
            profiled["evidence"]["rowCount"],
            json!(2),
            "session.profile {command}: {profiled}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_filter_value_that_does_not_fit_its_field_is_a_bad_request() {
    let gateway = Gateway::start().await;

    for (command, message) in [
        (
            "node.find Thing n=abc",
            "constraint violation: predicate field 'n' for model 'Thing' must be int: expected int value, got 'abc'",
        ),
        (
            "edge.find JOINS w=abc",
            "constraint violation: predicate field 'w' for link 'JOINS' must be int: expected int value, got 'abc'",
        ),
        (
            "edge.find JOINS on=June",
            "constraint violation: predicate field 'on' for link 'JOINS' must be date: \
             expected canonical date value YYYY-MM-DD, got 'June'",
        ),
        (
            "edge.find JOINS raw=!!",
            "constraint violation: predicate field 'raw' for link 'JOINS' must be bytes: \
             expected canonical base64 bytes value, got '!!'",
        ),
    ] {
        for prefix in ["", "session.explain ", "session.profile "] {
            let command = format!("{prefix}{command}");
            let (status, body) = gateway.ask(&command).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{command}: {body}");
            assert_eq!(body, message, "{command}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn limit_zero_returns_no_rows() {
    let gateway = Gateway::start().await;

    let nodes = gateway.query("node.find Thing limit=0").await;
    assert_eq!(nodes["result"]["nodes"], json!([]), "{nodes}");
    let profiled = gateway
        .query("session.profile node.find Thing limit=0")
        .await;
    assert_eq!(profiled["evidence"]["rowCount"], json!(0), "{profiled}");

    let edges = gateway.query("edge.find JOINS limit=0").await;
    assert_eq!(edges["result"]["edges"], json!([]), "{edges}");
    assert_eq!(edges["result"]["nodes"], json!([]), "{edges}");
    let profiled = gateway
        .query("session.profile edge.find JOINS limit=0")
        .await;
    assert_eq!(profiled["evidence"]["rowCount"], json!(0), "{profiled}");

    // With no limit in the command the default applies.
    let all = gateway.query("node.find Thing").await;
    assert_eq!(all["result"]["nodes"].as_array().map(Vec::len), Some(3));
}
