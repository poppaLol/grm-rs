//! `grm_select`, the typed select (ADR 0017 step 1), through the MCP server
//! in local mode and in gRPC mode.
//!
//! The tool takes structured arguments and never query text. In gRPC mode the
//! server sends the service the typed protobuf request, and a bound the
//! service sets on a select's work is reported as an error with no rows.

use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, JsonObject};
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio_stream::wrappers::TcpListenerStream;

use grm_service_api::{GrpcWorkspaceService, ServiceSecurityConfig};

type Client = rmcp::service::RunningService<rmcp::RoleClient, ()>;

const WORKSPACE: &str = "mcp-select";

/// The settings that choose a backend or a service, set here and nowhere else.
const BACKEND_SETTINGS: [&str; 6] = [
    "GRM_BACKEND",
    "GRM_SERVICE_ENDPOINT",
    "GRM_WORKSPACE_REF",
    "GRM_SERVICE_WORKSPACE_MODE",
    "GRM_SERVICE_WORKSPACE_FORMAT",
    "GRM_SCHEMA_TEMPLATE",
];

#[derive(Debug, Clone, Copy)]
enum Mode {
    Local,
    Grpc,
}

const MODES: [Mode; 2] = [Mode::Local, Mode::Grpc];

/// A `grm-mcp` child holding one work session that worked on two projects,
/// built through its own tools:
///
/// | project     | minutes | on         |
/// |-------------|---------|------------|
/// | grm-rs      | 90      | 2026-12-26 |
/// | flight-deck | (none)  | 2026-12-27 |
///
/// In gRPC mode it runs on a service that belongs to this test alone.
struct Fixture {
    mode: Mode,
    client: Client,
    service: Option<tokio::task::JoinHandle<()>>,
    _workspace_root: tempfile::TempDir,
}

impl Fixture {
    async fn start(mode: Mode) -> Self {
        Self::start_with(mode, ServiceSecurityConfig::anonymous_local()).await
    }

    /// `security` configures the service of gRPC mode.
    async fn start_with(mode: Mode, security: ServiceSecurityConfig) -> Self {
        let workspace_root = tempfile::tempdir().unwrap();
        let mut service = None;
        let mut endpoint = None;
        if let Mode::Grpc = mode {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            endpoint = Some(format!("http://{}", listener.local_addr().unwrap()));
            let workspace_service =
                GrpcWorkspaceService::with_local_workspace_root(workspace_root.path(), security);
            service = Some(tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(workspace_service.into_server())
                    .serve_with_incoming(TcpListenerStream::new(listener))
                    .await
                    .unwrap();
            }));
        }

        let command = Command::new(env!("CARGO_BIN_EXE_grm-mcp"));
        let client = ()
            .serve(
                TokioChildProcess::new(command.configure(|cmd| {
                    cmd.kill_on_drop(true);
                    for name in BACKEND_SETTINGS {
                        cmd.env_remove(name);
                    }
                    if let Some(endpoint) = &endpoint {
                        cmd.env("GRM_BACKEND", "grpc")
                            .env("GRM_SERVICE_ENDPOINT", endpoint)
                            .env("GRM_WORKSPACE_REF", WORKSPACE)
                            .env("GRM_SERVICE_WORKSPACE_MODE", "create");
                    }
                }))
                .expect("spawn grm-mcp"),
            )
            .await
            .expect("connect to grm-mcp");
        let fixture = Self {
            mode,
            client,
            service,
            _workspace_root: workspace_root,
        };
        fixture.build().await;
        fixture
    }

    async fn build(&self) {
        let field = |name: &str, kind: &str| json!({"name": name, "type": kind, "required": false});
        self.must(
            "grm_schema_define_node",
            json!({
                "name": "WorkSession",
                "id_field": "sessionId",
                "fields": [field("title", "string"), field("day", "date")],
            }),
        )
        .await;
        self.must(
            "grm_schema_define_node",
            json!({"name": "Project", "id_field": "projectId", "fields": [field("name", "string")]}),
        )
        .await;
        self.must(
            "grm_schema_define_edge",
            json!({
                "name": "WORKED_ON",
                "from_model": "WorkSession",
                "to_model": "Project",
                "id_field": "workedOnId",
                "fields": [field("minutes", "int"), field("on", "date")],
            }),
        )
        .await;
        let created = |value: Value| value["id"].as_i64().expect("created id");
        let session = created(
            self.must(
                "grm_node_create",
                json!({
                    "model": "WorkSession",
                    "props": {
                        "title": "Morning",
                        "day": {"$grm_type": "date", "value": "2026-12-26"},
                    },
                }),
            )
            .await,
        );
        for (name, minutes, on) in [
            ("grm-rs", Some(90), "2026-12-26"),
            ("flight-deck", None, "2026-12-27"),
        ] {
            let project = created(
                self.must(
                    "grm_node_create",
                    json!({"model": "Project", "props": {"name": name}}),
                )
                .await,
            );
            let mut props = json!({"on": {"$grm_type": "date", "value": on}});
            if let Some(minutes) = minutes {
                props["minutes"] = json!(minutes);
            }
            self.must(
                "grm_edge_create",
                json!({"model": "WORKED_ON", "from": session, "to": project, "props": props}),
            )
            .await;
        }
    }

    /// A tool's structured answer, or the error it gave.
    async fn call(&self, tool: &str, arguments: Value) -> Result<Value, String> {
        let arguments: JsonObject = arguments.as_object().cloned().unwrap_or_default();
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

    async fn must(&self, tool: &str, arguments: Value) -> Value {
        self.call(tool, arguments.clone())
            .await
            .unwrap_or_else(|err| panic!("{:?} {tool} {arguments}: {err}", self.mode))
    }

    /// The error `grm_select` gives for `arguments`.
    async fn refused(&self, arguments: Value) -> String {
        self.call("grm_select", arguments.clone())
            .await
            .expect_err(&format!("{:?} {arguments} should be refused", self.mode))
    }

    async fn stop(self) {
        self.client.cancel().await.expect("stop grm-mcp");
        if let Some(service) = self.service {
            service.abort();
        }
    }
}

/// "Project name and minutes on the link", most minutes first.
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
async fn select_returns_named_columns_and_rows_in_both_modes() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;
        let result = fixture.must("grm_select", minutes_per_project()).await;
        assert_eq!(
            result,
            json!({
                "columns": [
                    {"name": "p.name", "kind": "value", "type": "string"},
                    {"name": "minutes", "kind": "value", "type": "int"},
                ],
                // Descending order puts the missing value first.
                "rows": [["flight-deck", null], ["grm-rs", 90]],
            }),
            "{mode:?}"
        );
        fixture.stop().await;
    }
}

#[tokio::test]
async fn a_column_may_be_a_whole_node_or_edge_or_an_id() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;
        let result = fixture
            .must(
                "grm_select",
                json!({
                    "model": "WorkSession",
                    "alias": "s",
                    "steps": [{"dir": "out", "model": "Project", "edge_filters": {"minutes": 90}}],
                    "columns": [
                        {"var": "s"},
                        {"var": "edge"},
                        {"var": "end", "field": "id"},
                        {"var": "s", "field": "day"},
                    ],
                }),
            )
            .await;
        assert_eq!(
            result["columns"],
            json!([
                {"name": "s", "kind": "node", "model": "WorkSession"},
                {"name": "edge", "kind": "edge", "model": "WORKED_ON"},
                {"name": "end.id", "kind": "value", "type": "int"},
                {"name": "s.day", "kind": "value", "type": "date"},
            ]),
            "{mode:?}"
        );
        let rows = result["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{mode:?}: {result}");
        let row = &rows[0];
        assert_eq!(row[0]["kind"], "node", "{mode:?}");
        assert_eq!(row[0]["model"], "WorkSession", "{mode:?}");
        assert_eq!(row[0]["props"]["title"], "Morning", "{mode:?}");
        assert_eq!(row[1]["kind"], "edge", "{mode:?}");
        assert_eq!(row[1]["props"]["minutes"], 90, "{mode:?}");
        assert_eq!(row[1]["from"], row[0]["id"], "{mode:?}");
        assert_eq!(row[1]["to"], row[2], "{mode:?}");
        assert_eq!(
            row[3],
            json!({"$grm_type": "date", "value": "2026-12-26"}),
            "{mode:?}"
        );
        fixture.stop().await;
    }
}

/// A filter value given as a plain string is the text of the value, typed
/// from the field's declared type at every position, as the find tools do.
#[tokio::test]
async fn plain_string_filters_are_typed_from_the_schema_at_every_position() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;
        let select = |filters: Value, edge_filters: Value, end_filters: Value| {
            json!({
                "model": "WorkSession",
                "filters": filters,
                "steps": [{
                    "dir": "out",
                    "link": "WORKED_ON",
                    "model": "Project",
                    "edge_filters": edge_filters,
                    "end_filters": end_filters,
                }],
                "columns": [{"var": "end", "field": "name"}],
                "order": [{"var": "end", "field": "name"}],
            })
        };
        let names = async |arguments: Value| {
            let result = fixture.must("grm_select", arguments).await;
            result["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row[0].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };

        assert_eq!(
            names(select(json!({"day": "2026-12-26"}), json!({}), json!({}))).await,
            ["flight-deck", "grm-rs"],
            "{mode:?}"
        );
        assert_eq!(
            names(select(json!({"day>": "2026-12-26"}), json!({}), json!({}))).await,
            Vec::<String>::new(),
            "{mode:?}"
        );
        assert_eq!(
            names(select(json!({}), json!({"on>=": "2026-12-27"}), json!({}))).await,
            ["flight-deck"],
            "{mode:?}"
        );
        assert_eq!(
            names(select(
                json!({}),
                json!({"minutes": "90"}),
                json!({"name~": "grm"})
            ))
            .await,
            ["grm-rs"],
            "{mode:?}"
        );
        // A value given already typed is not converted.
        assert_eq!(
            names(select(
                json!({"day": {"$grm_type": "date", "value": "2026-12-26"}}),
                json!({"minutes>=": 90}),
                json!({})
            ))
            .await,
            ["grm-rs"],
            "{mode:?}"
        );

        let error = fixture
            .refused(select(json!({"day": "tomorrow"}), json!({}), json!({})))
            .await;
        assert!(
            error.contains("predicate field 'day' for model 'WorkSession' must be date"),
            "{mode:?}: {error}"
        );
        let error = fixture
            .refused(select(json!({}), json!({"minutes": true}), json!({})))
            .await;
        assert!(
            error.contains("predicate field 'minutes' for link 'WORKED_ON'"),
            "{mode:?}: {error}"
        );
        fixture.stop().await;
    }
}

#[tokio::test]
async fn distinct_limit_and_offset_shape_the_rows() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;
        let titles = |extra: Value| {
            let mut arguments = json!({
                "model": "WorkSession",
                "steps": [{"dir": "out", "link": "WORKED_ON", "model": "Project"}],
                "columns": [{"var": "root", "field": "title"}],
            });
            for (key, value) in extra.as_object().unwrap() {
                arguments[key] = value.clone();
            }
            arguments
        };
        // One row per matched path: the session reaches two projects.
        let every = fixture.must("grm_select", titles(json!({}))).await;
        assert_eq!(every["rows"], json!([["Morning"], ["Morning"]]), "{mode:?}");
        let distinct = fixture
            .must("grm_select", titles(json!({"distinct": true})))
            .await;
        assert_eq!(distinct["rows"], json!([["Morning"]]), "{mode:?}");
        let paged = fixture
            .must("grm_select", titles(json!({"limit": 1, "offset": 1})))
            .await;
        assert_eq!(paged["rows"], json!([["Morning"]]), "{mode:?}");
        let past = fixture
            .must("grm_select", titles(json!({"offset": 2})))
            .await;
        assert_eq!(past["rows"], json!([]), "{mode:?}");
        fixture.stop().await;
    }
}

#[tokio::test]
async fn mistakes_are_refused_with_the_reason() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;
        let with = |change: Value| {
            let mut arguments = minutes_per_project();
            for (key, value) in change.as_object().unwrap() {
                arguments[key] = value.clone();
            }
            arguments
        };
        for (arguments, expected) in [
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
            (
                with(json!({"order": [{"column": "nope"}]})),
                "unknown order column 'nope'",
            ),
            (
                with(json!({"order": [{"column": "minutes", "var": "w", "field": "minutes"}]})),
                "an order term is either a column",
            ),
            (with(json!({"model": "Nope"})), "not found"),
            (
                json!({
                    "model": "WorkSession",
                    "steps": [{"dir": "in", "link": "WORKED_ON", "model": "Project"}],
                    "columns": [{"var": "root"}],
                }),
                "WORKED_ON",
            ),
            (
                json!({
                    "model": "WorkSession",
                    "steps": [{"dir": "sideways", "model": "Project"}],
                    "columns": [{"var": "root"}],
                }),
                "via direction must be one of: out, in, both",
            ),
        ] {
            let error = fixture.refused(arguments.clone()).await;
            assert!(error.contains(expected), "{mode:?} {arguments}: {error}");
        }
        fixture.stop().await;
    }
}

/// The tool takes typed arguments only. Anything else, query text included,
/// is refused before a request is built.
#[tokio::test]
async fn query_text_is_not_an_argument() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;
        for arguments in [
            json!({"model": "WorkSession", "columns": [{"var": "root"}], "query": "MATCH (s) RETURN s"}),
            json!({"model": "WorkSession", "columns": [{"var": "root"}], "command": "select WorkSession return=root"}),
            json!({"command": "select WorkSession return=root"}),
        ] {
            fixture.refused(arguments).await;
        }
        fixture.stop().await;
    }
}

/// The service bounds the paths a select may match, and the MCP server
/// reports that and returns no rows.
#[tokio::test]
async fn grpc_mode_reports_the_service_bound_on_matched_paths() {
    let fixture = Fixture::start_with(
        Mode::Grpc,
        ServiceSecurityConfig::anonymous_local().with_max_select_paths(1),
    )
    .await;
    let error = fixture.refused(minutes_per_project()).await;
    assert!(
        error.contains("this select matches too many paths"),
        "{error}"
    );
    assert!(error.contains("max_select_paths is 1"), "{error}");

    // A filter that leaves one path is under the bound.
    let mut narrowed = minutes_per_project();
    narrowed["steps"][0]["edge_filters"] = json!({"minutes": 90});
    let result = fixture.must("grm_select", narrowed).await;
    assert_eq!(result["rows"], json!([["grm-rs", 90]]));

    // With a limit and no order the match stops at the rows it returns.
    let mut first = minutes_per_project();
    first.as_object_mut().unwrap().remove("order");
    first["limit"] = json!(1);
    let result = fixture.must("grm_select", first).await;
    assert_eq!(result["rows"].as_array().unwrap().len(), 1);
    fixture.stop().await;
}

#[tokio::test]
async fn the_tool_is_listed_as_read_only_and_has_help() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;
        let tools = fixture.client.list_all_tools().await.unwrap();
        let tool = tools
            .iter()
            .find(|tool| tool.name.as_ref() == "grm_select")
            .unwrap_or_else(|| panic!("{mode:?}: grm_select is not listed"));
        let annotations = tool.annotations.as_ref().expect("annotations");
        assert_eq!(annotations.read_only_hint, Some(true), "{mode:?}");
        let schema = serde_json::to_value(&tool.input_schema).unwrap();
        let properties = schema["properties"].as_object().unwrap();
        for argument in [
            "model", "steps", "columns", "order", "distinct", "limit", "offset",
        ] {
            assert!(properties.contains_key(argument), "{mode:?}: {argument}");
        }
        assert!(
            !properties.contains_key("command") && !properties.contains_key("query"),
            "{mode:?}: the tool takes no text"
        );

        let help = fixture
            .must("grm_tool_help", json!({"tool": "grm_select"}))
            .await;
        assert_eq!(help["tool"], "grm_select", "{mode:?}: {help}");
        assert!(help["example"]["columns"].is_array(), "{mode:?}");
        assert!(
            help["bounds"].as_str().unwrap().contains("paths"),
            "{mode:?}"
        );
        fixture.stop().await;
    }
}
