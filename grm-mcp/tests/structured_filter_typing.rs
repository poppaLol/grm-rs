//! Plain string filter values through the structured find tools,
//! `grm_node_find` and `grm_edge_find`, in local mode and in gRPC mode.
//!
//! A filter value given as a JSON string is the text of the value: the MCP
//! server types it from the field's declared type, by the rule command text
//! follows, before the find runs. A value given already typed is not
//! converted and is checked strictly, as before. Each case here runs against
//! a local `grm-mcp` and against one in gRPC mode on a service of its own.

use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, JsonObject};
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio_stream::wrappers::TcpListenerStream;

use grm_service_api::{GrpcWorkspaceService, ServiceSecurityConfig};

type Client = rmcp::service::RunningService<rmcp::RoleClient, ()>;

const WORKSPACE: &str = "structured-filter-typing";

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

fn tagged(kind: &str, value: &str) -> Value {
    json!({"$grm_type": kind, "value": value})
}

/// A `grm-mcp` child holding three `Event` nodes joined in a ring by three
/// `HAS` edges, built through its own tools. In gRPC mode it runs on a
/// service that belongs to this test alone.
///
/// | label | code  | n | score | ok    | on         | at                   |
/// |-------|-------|---|-------|-------|------------|----------------------|
/// | a     | 42    | 1 | 0.5   | true  | 2026-01-01 | 2026-01-01T00:00:00Z |
/// | b     | 7     | 5 | 1.5   | false | 2026-06-15 | 2026-06-15T12:00:00Z |
/// | c     | x42   | 9 | 2.5   | true  | 2026-12-20 | 2026-12-20T09:00:00Z |
///
/// `HAS` joins a to b (w 1, on 2026-01-01), b to c (w 5, on 2026-06-15) and
/// c to a (w 9, on 2026-12-31).
struct Fixture {
    mode: Mode,
    client: Client,
    service: Option<tokio::task::JoinHandle<()>>,
    _workspace_root: tempfile::TempDir,
}

impl Fixture {
    async fn start(mode: Mode) -> Self {
        let workspace_root = tempfile::tempdir().unwrap();
        let mut service = None;
        let mut endpoint = None;
        if let Mode::Grpc = mode {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            endpoint = Some(format!("http://{}", listener.local_addr().unwrap()));
            let workspace_service = GrpcWorkspaceService::with_local_workspace_root(
                workspace_root.path(),
                ServiceSecurityConfig::anonymous_local(),
            );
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
                "name": "Event",
                "id_field": "eventId",
                "fields": [
                    field("label", "string"),
                    field("code", "string"),
                    field("n", "int"),
                    field("score", "float"),
                    field("ok", "bool"),
                    field("on", "date"),
                    field("at", "datetime"),
                ],
            }),
        )
        .await;
        self.must(
            "grm_schema_define_edge",
            json!({
                "name": "HAS",
                "from_model": "Event",
                "to_model": "Event",
                "id_field": "hasId",
                "fields": [field("w", "int"), field("on", "date")],
            }),
        )
        .await;

        let mut ids = Vec::new();
        for (label, code, n, score, ok, on, at) in [
            (
                "a",
                "42",
                1,
                0.5,
                true,
                "2026-01-01",
                "2026-01-01T00:00:00Z",
            ),
            (
                "b",
                "7",
                5,
                1.5,
                false,
                "2026-06-15",
                "2026-06-15T12:00:00Z",
            ),
            (
                "c",
                "x42",
                9,
                2.5,
                true,
                "2026-12-20",
                "2026-12-20T09:00:00Z",
            ),
        ] {
            let created = self
                .must(
                    "grm_node_create",
                    json!({
                        "model": "Event",
                        "props": {
                            "label": label,
                            "code": code,
                            "n": n,
                            "score": score,
                            "ok": ok,
                            "on": tagged("date", on),
                            "at": tagged("datetime", at),
                        },
                    }),
                )
                .await;
            ids.push(created["id"].as_i64().expect("created node id"));
        }
        for (index, (w, on)) in [(1, "2026-01-01"), (5, "2026-06-15"), (9, "2026-12-31")]
            .into_iter()
            .enumerate()
        {
            self.must(
                "grm_edge_create",
                json!({
                    "model": "HAS",
                    "from": ids[index],
                    "to": ids[(index + 1) % ids.len()],
                    "props": {"w": w, "on": tagged("date", on)},
                }),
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

    /// The `label` of every node a `grm_node_find` returns, in order.
    async fn labels(&self, arguments: Value) -> Vec<String> {
        let found = self.must("grm_node_find", arguments.clone()).await;
        found["nodes"]
            .as_array()
            .unwrap_or_else(|| panic!("{:?} {arguments}: no nodes in {found}", self.mode))
            .iter()
            .map(|node| node["props"]["label"].as_str().unwrap().to_string())
            .collect()
    }

    /// The `w` of every edge a `grm_edge_find` returns, in order.
    async fn weights(&self, filters: Value) -> Vec<i64> {
        let found = self
            .must(
                "grm_edge_find",
                json!({"model": "HAS", "filters": filters.clone()}),
            )
            .await;
        found["edges"]
            .as_array()
            .unwrap_or_else(|| panic!("{:?} {filters}: no edges in {found}", self.mode))
            .iter()
            .map(|edge| edge["props"]["w"].as_i64().unwrap())
            .collect()
    }

    async fn stop(self) {
        self.client.cancel().await.expect("stop grm-mcp");
        if let Some(service) = self.service {
            service.abort();
        }
    }
}

fn event_find(filters: Value) -> Value {
    json!({"model": "Event", "filters": filters, "order": "n:asc"})
}

/// The labels each operator selects when the middle row's value is the one
/// compared with: `=`, `!`, `<`, `<=`, `>`, `>=`.
const BY_OPERATOR: [(&str, &[&str]); 6] = [
    ("", &["b"]),
    ("!", &["a", "c"]),
    ("<", &["a"]),
    ("<=", &["a", "b"]),
    (">", &["c"]),
    (">=", &["b", "c"]),
];

#[tokio::test]
async fn a_plain_string_is_typed_as_the_field_under_every_operator() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;

        // (field, the middle row's value as text, the same value typed)
        for (field, text, typed) in [
            ("n", "5", json!(5)),
            ("score", "1.5", json!(1.5)),
            ("on", "2026-06-15", tagged("date", "2026-06-15")),
            (
                "at",
                "2026-06-15T12:00:00Z",
                tagged("datetime", "2026-06-15T12:00:00Z"),
            ),
        ] {
            for (suffix, expected) in BY_OPERATOR {
                let key = format!("{field}{suffix}");
                let as_text = fixture.labels(event_find(json!({&key: text}))).await;
                assert_eq!(as_text, expected, "{mode:?} {key}={text:?}");
                let as_typed = fixture.labels(event_find(json!({&key: typed}))).await;
                assert_eq!(as_typed, expected, "{mode:?} {key}={typed}");
            }
        }

        // bool: false sorts before true, and only row b is false.
        for (suffix, expected) in [
            ("", &["b"][..]),
            ("!", &["a", "c"]),
            ("<", &[]),
            ("<=", &["b"]),
            (">", &["a", "c"]),
            (">=", &["a", "b", "c"]),
        ] {
            let key = format!("ok{suffix}");
            let as_text = fixture.labels(event_find(json!({&key: "false"}))).await;
            assert_eq!(as_text, expected, "{mode:?} {key}=\"false\"");
            let as_typed = fixture.labels(event_find(json!({&key: false}))).await;
            assert_eq!(as_typed, expected, "{mode:?} {key}=false");
        }

        fixture.stop().await;
    }
}

#[tokio::test]
async fn a_string_field_keeps_text_that_looks_like_a_number() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;

        assert_eq!(
            fixture.labels(event_find(json!({"code": "42"}))).await,
            ["a"],
            "{mode:?}"
        );
        assert_eq!(
            fixture.labels(event_find(json!({"code": "7"}))).await,
            ["b"],
            "{mode:?}"
        );
        assert_eq!(
            fixture.labels(event_find(json!({"code~": "42"}))).await,
            ["a", "c"],
            "{mode:?}"
        );
        // A number is not text: a string field still refuses it.
        let error = fixture
            .call("grm_node_find", event_find(json!({"code": 42})))
            .await
            .expect_err("a number for a string field is refused");
        assert!(
            error.contains("predicate field 'code' for model 'Event' must be string"),
            "{mode:?}: {error}"
        );

        fixture.stop().await;
    }
}

#[tokio::test]
async fn a_datetime_string_with_an_offset_is_read_as_that_instant() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;

        // 10:00 at +01:00 is 09:00 UTC, the instant row c holds.
        for (key, expected) in [
            ("at", &["c"][..]),
            ("at<", &["a", "b"]),
            ("at>=", &["c"]),
            ("at!", &["a", "b"]),
        ] {
            assert_eq!(
                fixture
                    .labels(event_find(json!({key: "2026-12-20T10:00:00+01:00"})))
                    .await,
                expected,
                "{mode:?} {key}"
            );
        }

        // A tagged value is already typed and is not this rule's to convert:
        // local mode refuses one that is not canonical, as before. (In gRPC
        // mode the value is carried as an instant, so the same tagged value
        // has always been accepted there; that is not asserted here.)
        if let Mode::Local = mode {
            let error = fixture
                .call(
                    "grm_node_find",
                    event_find(json!({"at": tagged("datetime", "2026-12-20T10:00:00+01:00")})),
                )
                .await
                .expect_err("a tagged datetime that is not canonical is refused");
            assert!(
                error.contains(
                    "predicate field 'at' for model 'Event' must be a canonical datetime: \
                     got \"2026-12-20T10:00:00+01:00\", expected \"2026-12-20T09:00:00Z\""
                ),
                "{mode:?}: {error}"
            );
        }
        // Text without an offset names no instant.
        let error = fixture
            .call(
                "grm_node_find",
                event_find(json!({"at": "2026-12-20T10:00:00"})),
            )
            .await
            .expect_err("a datetime without an offset is refused");
        assert!(
            error.contains(
                "predicate field 'at' for model 'Event' must be datetime: \
                 expected RFC3339 datetime with explicit offset, got '2026-12-20T10:00:00'"
            ),
            "{mode:?}: {error}"
        );

        fixture.stop().await;
    }
}

#[tokio::test]
async fn a_string_that_does_not_fit_its_field_is_refused_with_the_field_and_type() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;

        for (filters, message) in [
            (
                json!({"n": "abc"}),
                "predicate field 'n' for model 'Event' must be int: expected int value, got 'abc'",
            ),
            (
                json!({"score>": "fast"}),
                "predicate field 'score' for model 'Event' must be float: \
                 expected finite float value, got 'fast'",
            ),
            (
                json!({"ok": "yes"}),
                "predicate field 'ok' for model 'Event' must be bool: \
                 expected bool value (true/false), got 'yes'",
            ),
            (
                json!({"on<=": "June"}),
                "predicate field 'on' for model 'Event' must be date: \
                 expected canonical date value YYYY-MM-DD, got 'June'",
            ),
            (
                json!({"at": "2026-06-15"}),
                "predicate field 'at' for model 'Event' must be datetime: \
                 expected RFC3339 datetime with explicit offset, got '2026-06-15'",
            ),
        ] {
            let error = fixture
                .call("grm_node_find", event_find(filters.clone()))
                .await
                .expect_err("a value that does not fit is refused");
            assert!(error.contains(message), "{mode:?} {filters}: {error}");
        }

        for (filters, message) in [
            (
                json!({"w": "abc"}),
                "predicate field 'w' for link 'HAS' must be int: expected int value, got 'abc'",
            ),
            (
                json!({"on>": "June"}),
                "predicate field 'on' for link 'HAS' must be date: \
                 expected canonical date value YYYY-MM-DD, got 'June'",
            ),
        ] {
            let error = fixture
                .call(
                    "grm_edge_find",
                    json!({"model": "HAS", "filters": filters.clone()}),
                )
                .await
                .expect_err("a value that does not fit is refused");
            assert!(error.contains(message), "{mode:?} {filters}: {error}");
        }

        // A typed value of the wrong kind is still refused, unconverted.
        let error = fixture
            .call("grm_node_find", event_find(json!({"n": 1.5})))
            .await
            .expect_err("a float for an int field is refused");
        assert!(
            error.contains("predicate field 'n' for model 'Event' must be int"),
            "{mode:?}: {error}"
        );

        fixture.stop().await;
    }
}

#[tokio::test]
async fn end_and_edge_filters_of_a_traversal_are_typed_from_the_end_model_and_the_link() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;

        let traverse = |end_filters: Value, edge_filters: Value| {
            json!({
                "model": "Event",
                "via": ["out:HAS:Event"],
                "end_filters": end_filters,
                "edge_filters": edge_filters,
                "return": "end",
                "order": "n:asc",
            })
        };

        // Each row's one outgoing edge leads to the next row round the ring.
        for (end_filters, edge_filters, expected) in [
            (json!({"on>=": "2026-06-15"}), json!({}), &["b", "c"][..]),
            (json!({"n!": "5"}), json!({}), &["a", "c"]),
            (json!({"ok": "true"}), json!({"w>": "1"}), &["a", "c"]),
            (json!({}), json!({"on<": "2026-06-15"}), &["b"]),
            (
                json!({"at": "2026-12-20T10:00:00+01:00"}),
                json!({"w<=": "5", "on": "2026-06-15"}),
                &["c"],
            ),
        ] {
            assert_eq!(
                fixture
                    .labels(traverse(end_filters.clone(), edge_filters.clone()))
                    .await,
                expected,
                "{mode:?} end {end_filters} edge {edge_filters}"
            );
        }

        // A root filter given as text alongside the traversal.
        let mut rooted = traverse(json!({"score<": "2"}), json!({"w": "1"}));
        rooted["filters"] = json!({"on": "2026-01-01"});
        assert_eq!(fixture.labels(rooted).await, ["b"], "{mode:?}");

        for (end_filters, edge_filters, message) in [
            (
                json!({"on": "June"}),
                json!({}),
                "predicate field 'on' for model 'Event' must be date: \
                 expected canonical date value YYYY-MM-DD, got 'June'",
            ),
            (
                json!({}),
                json!({"w>=": "heavy"}),
                "predicate field 'w' for link 'HAS' must be int: expected int value, got 'heavy'",
            ),
        ] {
            let error = fixture
                .call(
                    "grm_node_find",
                    traverse(end_filters.clone(), edge_filters.clone()),
                )
                .await
                .expect_err("a value that does not fit is refused");
            assert!(
                error.contains(message),
                "{mode:?} end {end_filters} edge {edge_filters}: {error}"
            );
        }

        fixture.stop().await;
    }
}

#[tokio::test]
async fn edge_find_types_plain_strings_from_the_link() {
    for mode in MODES {
        let fixture = Fixture::start(mode).await;

        for (filters, expected) in [
            (json!({"w": "5"}), &[5][..]),
            (json!({"w!": "5", "order": "w:asc"}), &[1, 9]),
            (json!({"w<": "5"}), &[1]),
            (json!({"w<=": "5", "order": "w:asc"}), &[1, 5]),
            (json!({"w>": "5"}), &[9]),
            (json!({"w>=": "5", "order": "w:asc"}), &[5, 9]),
            (json!({"on": "2026-06-15"}), &[5]),
            (json!({"on!": "2026-06-15", "order": "w:asc"}), &[1, 9]),
            (json!({"on<": "2026-06-15"}), &[1]),
            (json!({"on<=": "2026-06-15", "order": "w:asc"}), &[1, 5]),
            (json!({"on>": "2026-06-15"}), &[9]),
            (json!({"on>=": "2026-06-15", "order": "w:asc"}), &[5, 9]),
            // Typed values, as before.
            (json!({"w>=": 5, "order": "w:asc"}), &[5, 9]),
            (
                json!({"on>=": tagged("date", "2026-06-15"), "order": "w:asc"}),
                &[5, 9],
            ),
        ] {
            assert_eq!(
                fixture.weights(filters.clone()).await,
                expected,
                "{mode:?} {filters}"
            );
        }

        fixture.stop().await;
    }
}
