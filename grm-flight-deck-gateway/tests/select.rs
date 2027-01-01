//! The gateway's select endpoint, `POST /api/workspaces/<ws>/select`.
//!
//! A select (ADR 0017 step 1) returns rows of several columns. The endpoint
//! takes the typed select as structured arguments and sends the service the
//! typed request. It takes no command line and no query text. It is
//! read-only, it bounds the rows it returns, and it reports the service's
//! bound on a select's work instead of returning part of a result.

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

const WORKSPACE: &str = "gateway-select";

struct Gateway {
    process: Child,
    service: tokio::task::JoinHandle<()>,
    _workspace_root: tempfile::TempDir,
    client: reqwest::Client,
    url: String,
    /// The ids of the session and of the two projects.
    session: i64,
    grm: i64,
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
    async fn start() -> Self {
        Self::start_with(ServiceSecurityConfig::anonymous_local()).await
    }

    /// A service holding one work session that worked on two projects, and a
    /// gateway in front of it. Both servers and all data belong to this test
    /// alone.
    ///
    /// | project     | minutes | on         |
    /// |-------------|---------|------------|
    /// | grm-rs      | 90      | 2026-12-26 |
    /// | flight-deck | (none)  | 2026-12-27 |
    async fn start_with(security: ServiceSecurityConfig) -> Self {
        let workspace_root = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let service =
            GrpcWorkspaceService::with_local_workspace_root(workspace_root.path(), security);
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
                name: "WorkSession".into(),
                id_field: "sessionId".into(),
                fields: vec![
                    field("title", FieldValueType::String),
                    field("day", FieldValueType::Date),
                ],
            })
            .await
            .unwrap();
        workspace
            .define_node(DefineNodeRequest {
                name: "Project".into(),
                id_field: "projectId".into(),
                fields: vec![field("name", FieldValueType::String)],
            })
            .await
            .unwrap();
        workspace
            .define_edge(DefineEdgeRequest {
                name: "WORKED_ON".into(),
                from_model: "WorkSession".into(),
                to_model: "Project".into(),
                id_field: "workedOnId".into(),
                fields: vec![
                    field("minutes", FieldValueType::Int),
                    field("on", FieldValueType::Date),
                ],
            })
            .await
            .unwrap();
        let session = workspace
            .create_node(NodeCreateRequest {
                model: "WorkSession".into(),
                props: BTreeMap::from([
                    ("title".into(), json!("Morning")),
                    ("day".into(), tagged("date", "2026-12-26")),
                ]),
            })
            .await
            .unwrap()
            .id;
        let mut projects = Vec::new();
        for (name, minutes, on) in [
            ("grm-rs", Some(90), "2026-12-26"),
            ("flight-deck", None, "2026-12-27"),
        ] {
            let project = workspace
                .create_node(NodeCreateRequest {
                    model: "Project".into(),
                    props: BTreeMap::from([("name".into(), json!(name))]),
                })
                .await
                .unwrap()
                .id;
            let mut props = BTreeMap::from([("on".to_string(), tagged("date", on))]);
            if let Some(minutes) = minutes {
                props.insert("minutes".into(), json!(minutes));
            }
            workspace
                .create_edge(EdgeCreateRequest {
                    model: "WORKED_ON".into(),
                    from: session,
                    to: project,
                    props,
                })
                .await
                .unwrap();
            projects.push(project);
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
            session,
            grm: projects[0],
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let ready = gateway
                    .client
                    .get(format!("{}/snapshot", gateway.url))
                    .send()
                    .await;
                if ready.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("gateway did not start");
        gateway
    }

    /// The status and body of one request to the select endpoint.
    async fn post(&self, body: Value) -> (StatusCode, String) {
        let response = self
            .client
            .post(format!("{}/select", self.url))
            .json(&body)
            .send()
            .await
            .unwrap();
        (response.status(), response.text().await.unwrap())
    }

    /// The answer to a select that must succeed.
    async fn select(&self, body: Value) -> Value {
        let (status, text) = self.post(body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}: {text}");
        serde_json::from_str(&text).unwrap()
    }

    /// The status and message of a select that must be refused.
    async fn refused(&self, body: Value) -> (StatusCode, String) {
        let (status, text) = self.post(body.clone()).await;
        assert!(!status.is_success(), "{body} should be refused: {text}");
        (status, text)
    }
}

/// "Project name and minutes on the link", most minutes first, as the typed
/// select.
fn minutes_per_project() -> Value {
    json!({
        "model": "WorkSession",
        "steps": [{
            "dir": "out",
            "link": "WORKED_ON",
            "model": "Project",
            "edge_alias": "w",
            "end_alias": "p",
        }],
        "columns": [
            {"var": "p", "field": "name"},
            {"var": "w", "field": "minutes", "name": "minutes"},
        ],
        "order": [{"column": "minutes", "direction": "desc"}],
    })
}

#[tokio::test]
async fn a_typed_select_returns_named_columns_and_rows() {
    let gateway = Gateway::start().await;
    let typed = gateway
        .select(json!({"select": minutes_per_project()}))
        .await;
    assert_eq!(
        typed,
        json!({
            "workspace": WORKSPACE,
            "queryShape": "select",
            "columns": [
                {"name": "p.name", "kind": "value", "type": "string"},
                {"name": "minutes", "kind": "value", "type": "int"},
            ],
            // Descending order puts the missing value first.
            "rows": [["flight-deck", null], ["grm-rs", 90]],
            "rowLimit": 5000,
            "offset": 0,
            "truncated": false,
            "partialReason": null,
        })
    );
}

#[tokio::test]
async fn a_whole_record_is_the_record_the_other_endpoints_return() {
    let gateway = Gateway::start().await;
    let result = gateway
        .select(json!({"select": {
            "model": "WorkSession",
            "alias": "s",
            "steps": [{"dir": "out", "model": "Project", "edge_filters": {"minutes": 90}}],
            "columns": [
                {"var": "s"},
                {"var": "edge"},
                {"var": "end", "field": "id"},
                {"var": "s", "field": "day"},
            ],
        }}))
        .await;
    assert_eq!(
        result["columns"],
        json!([
            {"name": "s", "kind": "node", "model": "WorkSession"},
            {"name": "edge", "kind": "edge", "model": "WORKED_ON"},
            {"name": "end.id", "kind": "value", "type": "int"},
            {"name": "s.day", "kind": "value", "type": "date"},
        ])
    );
    let row = &result["rows"][0];
    // A record's ids are text, as everywhere in the gateway's answers.
    assert_eq!(row[0]["kind"], "node");
    assert_eq!(row[0]["id"], gateway.session.to_string());
    assert_eq!(row[0]["model"], "WorkSession");
    assert_eq!(row[0]["props"]["title"], "Morning");
    assert_eq!(row[1]["kind"], "edge");
    assert_eq!(row[1]["model"], "WORKED_ON");
    assert_eq!(row[1]["from"], gateway.session.to_string());
    assert_eq!(row[1]["to"], gateway.grm.to_string());
    assert_eq!(row[1]["props"]["minutes"], 90);
    // A value cell is the value: an id column holds the number.
    assert_eq!(row[2], gateway.grm);
    assert_eq!(row[3], tagged("date", "2026-12-26"));
}

/// A filter value given as a plain string is typed from the schema, at every
/// position. A value that does not fit its field is a bad request, with the
/// field and the type it must be.
#[tokio::test]
async fn plain_string_filters_are_typed_from_the_schema() {
    let gateway = Gateway::start().await;
    let select = |filters: Value, edge_filters: Value| {
        json!({"select": {
            "model": "WorkSession",
            "filters": filters,
            "steps": [{
                "dir": "out",
                "link": "WORKED_ON",
                "model": "Project",
                "edge_filters": edge_filters,
            }],
            "columns": [{"var": "end", "field": "name"}],
        }})
    };
    let names = |result: Value| {
        result["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row[0].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let later = gateway
        .select(select(
            json!({"day": "2026-12-26"}),
            json!({"on>=": "2026-12-27"}),
        ))
        .await;
    assert_eq!(names(later), ["flight-deck"]);
    let ninety = gateway
        .select(select(
            json!({"day": "2026-12-26"}),
            json!({"minutes": "90"}),
        ))
        .await;
    assert_eq!(names(ninety), ["grm-rs"]);

    let (status, message) = gateway
        .refused(select(json!({"day": "tomorrow"}), json!({})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        message.contains("predicate field 'day' for model 'WorkSession' must be date"),
        "{message}"
    );
}

/// The rows returned are bounded, and a select with more rows says so.
#[tokio::test]
async fn rows_are_bounded_and_truncation_is_reported() {
    let gateway = Gateway::start().await;
    let mut select = minutes_per_project();

    let first = gateway
        .select(json!({"select": select.clone(), "limit": 1}))
        .await;
    assert_eq!(first["rows"], json!([["flight-deck", null]]));
    assert_eq!(first["rowLimit"], 1);
    assert_eq!(first["truncated"], true);
    assert!(
        first["partialReason"]
            .as_str()
            .unwrap()
            .contains("more rows than the row limit of 1"),
        "{first}"
    );

    // The select's own limit and offset are kept.
    select["limit"] = json!(1);
    select["offset"] = json!(1);
    let second = gateway
        .select(json!({"select": select.clone(), "limit": 50}))
        .await;
    assert_eq!(second["rows"], json!([["grm-rs", 90]]));
    assert_eq!(second["rowLimit"], 1);
    assert_eq!(second["offset"], 1);
    assert_eq!(second["truncated"], false);

    // No limit can ask for more rows than the gateway's cap.
    select["limit"] = json!(10_000_000);
    select["offset"] = json!(0);
    let capped = gateway.select(json!({"select": select})).await;
    assert_eq!(capped["rowLimit"], 25_000);
    assert_eq!(capped["rows"].as_array().unwrap().len(), 2);
    assert_eq!(capped["truncated"], false);
}

/// The service bounds the paths a select may match. Over the bound the
/// gateway answers with the engine's message and no rows.
#[tokio::test]
async fn the_service_bound_on_matched_paths_is_reported_not_worked_around() {
    let gateway =
        Gateway::start_with(ServiceSecurityConfig::anonymous_local().with_max_select_paths(1))
            .await;
    for body in [
        json!({"select": minutes_per_project()}),
        // The gateway's row limit does not lift the bound on an ordered select.
        json!({"select": minutes_per_project(), "limit": 1}),
    ] {
        let (status, message) = gateway.refused(body.clone()).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{body}: {message}"
        );
        assert!(
            message.contains("this select matches too many paths"),
            "{body}: {message}"
        );
        assert!(
            message.contains("max_select_paths is 1"),
            "{body}: {message}"
        );
        assert!(!message.contains("rows\":"), "{body}: {message}");
    }

    // A filter that leaves one path is under the bound.
    let mut narrowed = minutes_per_project();
    narrowed["steps"][0]["edge_filters"] = json!({"minutes": 90});
    let result = gateway.select(json!({"select": narrowed})).await;
    assert_eq!(result["rows"], json!([["grm-rs", 90]]));
}

#[tokio::test]
async fn a_wrong_select_is_a_bad_request_with_the_reason() {
    let gateway = Gateway::start().await;
    let with = |change: Value| {
        let mut select = minutes_per_project();
        for (key, value) in change.as_object().unwrap() {
            select[key] = value.clone();
        }
        json!({"select": select})
    };
    for (body, expected) in [
        (
            with(json!({"columns": [{"var": "nobody", "field": "name"}]})),
            "unknown name 'nobody'",
        ),
        (
            with(json!({"columns": [{"var": "p", "field": "nope"}]})),
            "unknown field 'nope' for model 'Project'",
        ),
        (
            with(json!({"columns": []})),
            "a select needs at least one column",
        ),
        (with(json!({"model": "Nope"})), "unknown model 'Nope'"),
        (
            with(json!({"order": [{"column": "nope"}]})),
            "unknown order column 'nope'",
        ),
        (
            with(json!({"columns": [{"var": "p", "sum": "minutes"}]})),
            "invalid select arguments",
        ),
        (
            with(json!({"filters": {"nope": 1}})),
            "unknown field 'nope' for model 'WorkSession'",
        ),
        (
            with(json!({"distinct": true, "order": [{"var": "root", "field": "title"}]})),
            "a distinct select can only be ordered by",
        ),
        (json!({}), "takes the typed select as structured arguments"),
    ] {
        let (status, message) = gateway.refused(body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {message}");
        assert!(message.contains(expected), "{body}: {message}");
    }
}

/// The endpoint takes the typed select and nothing else: no command line, no
/// query language, and no text inside the typed select. Each is a bad
/// request that says what the endpoint does take.
#[tokio::test]
async fn the_endpoint_takes_no_command_line_and_no_query_text() {
    let gateway = Gateway::start().await;
    for (body, expected) in [
        (
            json!({"command": "select WorkSession return=root"}),
            "unexpected \"command\"",
        ),
        (
            json!({"select": minutes_per_project(), "command": "select WorkSession return=root"}),
            "unexpected \"command\"",
        ),
        (
            json!({"command": "node.create Project name=sneaky"}),
            "unexpected \"command\"",
        ),
        (
            json!({"query": "MATCH (s:WorkSession) RETURN s"}),
            "unexpected \"query\"",
        ),
        (
            json!({"select": minutes_per_project(), "text": "select"}),
            "unexpected \"text\"",
        ),
        (
            json!({"select": {"model": "WorkSession", "columns": [{"var": "root"}],
                   "query": "MATCH (s) RETURN s"}}),
            "invalid select arguments",
        ),
        (
            json!({"select": {"model": "WorkSession", "columns": [{"var": "root"}],
                   "command": "select WorkSession return=root"}}),
            "invalid select arguments",
        ),
        (
            json!({"select": "select WorkSession return=root"}),
            "invalid select arguments",
        ),
        (
            json!("select WorkSession return=root"),
            "takes the typed select",
        ),
    ] {
        let (status, message) = gateway.refused(body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {message}");
        assert!(message.contains(expected), "{body}: {message}");
    }
    let (_, message) = gateway
        .refused(json!({"command": "select WorkSession return=root"}))
        .await;
    assert!(
        message.contains("It takes no command line and no query text"),
        "{message}"
    );

    // Nothing was written by any of it.
    let projects = gateway
        .select(json!({"select": {
            "model": "Project",
            "columns": [{"var": "root", "field": "name"}],
            "order": [{"column": "root.name"}],
        }}))
        .await;
    assert_eq!(projects["rows"], json!([["flight-deck"], ["grm-rs"]]));
}
