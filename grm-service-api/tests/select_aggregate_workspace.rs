//! Aggregation in the typed `select` request through the workspace service
//! and the Rust client (ADR 0017, step 2): the typed values that come back,
//! what is refused and with which status, and the service's bound on the
//! paths an aggregate may read.
//!
//! What an aggregate means is pinned by `tests/select_aggregates.rs` in the
//! core crate. These tests pin that the service answers as the engine does,
//! and what is the service's own: the protobuf contract, statuses and audit.

use std::collections::BTreeMap;
use std::sync::Arc;

use grm_rs::{
    DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType,
    NodeCreateRequest, OrderDirection, PredicateOp, PrimitiveKind, PropertyPredicate,
    RuntimeValueType, SelectAggregate, SelectCell, SelectColumn, SelectColumnKind, SelectOrder,
    SelectRequest, SelectStep, SessionState, parse_typed_value,
};
use grm_service_api::{
    BoundedSecurityAuditSink, GrpcWorkspaceClient, GrpcWorkspaceClientError, GrpcWorkspaceMode,
    GrpcWorkspaceService, SecurityAction, SecurityAuditDecision, SecurityAuditReason,
    SecurityAuditRuntimeOutcome, SecurityAuditStage, ServiceSecurityConfig, proto,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::{Channel, Server};
use tonic::{Code, Request};

type RawClient = proto::grm_service_client::GrmServiceClient<Channel>;
type Shutdown = tokio::sync::oneshot::Sender<()>;
type ServerTask = tokio::task::JoinHandle<Result<(), tonic::transport::Error>>;

/// A service on a loopback port the operating system picks.
async fn start_service(
    root: Option<&std::path::Path>,
    security: ServiceSecurityConfig,
) -> (String, Shutdown, ServerTask) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let service = match root {
        Some(root) => GrpcWorkspaceService::with_local_workspace_root(root, security),
        None => GrpcWorkspaceService::new(security),
    }
    .into_server();
    let (shutdown, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = stopped.await;
            })
            .await
    });
    (endpoint, shutdown, server)
}

async fn stop(shutdown: Shutdown, server: ServerTask) {
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

// ---------------------------------------------------------------------------
// The graph: three users, four posts, five `Authored` links.

fn field(name: &str, value_type: FieldValueType) -> FieldSpec {
    FieldSpec {
        name: name.to_string(),
        value_type,
        required: false,
    }
}

fn models() -> (Vec<DefineNodeRequest>, DefineEdgeRequest) {
    (
        vec![
            DefineNodeRequest {
                name: "User".into(),
                id_field: "userId".into(),
                fields: vec![
                    field("name", FieldValueType::String),
                    field("team", FieldValueType::String),
                ],
            },
            DefineNodeRequest {
                name: "Post".into(),
                id_field: "postId".into(),
                fields: vec![
                    field("title", FieldValueType::String),
                    field("words", FieldValueType::Int),
                    field("rating", FieldValueType::Float),
                    field("price", FieldValueType::Decimal),
                    field("on", FieldValueType::Date),
                ],
            },
        ],
        DefineEdgeRequest {
            name: "Authored".into(),
            from_model: "User".into(),
            to_model: "Post".into(),
            id_field: "authoredId".into(),
            fields: vec![
                field("minutes", FieldValueType::Int),
                field("took", FieldValueType::Duration),
            ],
        },
    )
}

fn props<const N: usize>(entries: [(&str, Value); N]) -> BTreeMap<String, Value> {
    entries
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect()
}

fn typed(kind: PrimitiveKind, text: &str) -> Value {
    parse_typed_value(kind, text).unwrap()
}

fn decimal(text: &str) -> Value {
    typed(PrimitiveKind::Decimal, text)
}

fn graph_nodes() -> Vec<NodeCreateRequest> {
    let user = |name: &str, team: Option<&str>| NodeCreateRequest {
        model: "User".into(),
        props: std::iter::once(("name".to_string(), json!(name)))
            .chain(team.map(|team| ("team".to_string(), json!(team))))
            .collect(),
    };
    let post = |entries| NodeCreateRequest {
        model: "Post".into(),
        props: entries,
    };
    vec![
        user("Ada", Some("engine")),
        user("Grace", Some("engine")),
        // Linus is on no team and has written nothing.
        user("Linus", None),
        post(props([
            ("title", json!("Engines")),
            ("words", json!(100)),
            ("rating", json!(4.0)),
            ("price", decimal("12.5")),
            ("on", typed(PrimitiveKind::Date, "2026-03-01")),
        ])),
        post(props([
            ("title", json!("Notes")),
            ("words", json!(40)),
            ("rating", json!(2.5)),
            ("price", decimal("0.25")),
            ("on", typed(PrimitiveKind::Date, "2026-01-15")),
        ])),
        // A post with a title and nothing else.
        post(props([("title", json!("Draft"))])),
        post(props([
            ("title", json!("Tables")),
            ("words", json!(7)),
            ("price", decimal("-0.75")),
        ])),
    ]
}

/// (author, post, minutes, took), as indexes into [`graph_nodes`].
const GRAPH_EDGES: [(usize, usize, Option<i64>, Option<&str>); 5] = [
    (0, 3, Some(30), Some("PT1800S")),
    (0, 4, Some(5), Some("PT300.5S")),
    (0, 5, None, None),
    (1, 3, Some(45), Some("PT2700S")),
    (1, 6, Some(5), None),
];

fn edge_request(
    ids: &[i64],
    (from, to, minutes, took): (usize, usize, Option<i64>, Option<&str>),
) -> EdgeCreateRequest {
    EdgeCreateRequest {
        model: "Authored".into(),
        from: ids[from],
        to: ids[to],
        props: minutes
            .map(|minutes| ("minutes".to_string(), json!(minutes)))
            .into_iter()
            .chain(took.map(|took| ("took".to_string(), typed(PrimitiveKind::Duration, took))))
            .collect(),
    }
}

async fn load_service(client: &mut GrpcWorkspaceClient) {
    let (nodes, edge) = models();
    for node in nodes {
        client.define_node(node).await.unwrap();
    }
    client.define_edge(edge).await.unwrap();
    let mut ids = Vec::new();
    for node in graph_nodes() {
        ids.push(client.create_node(node).await.unwrap().id);
    }
    for edge in GRAPH_EDGES {
        client.create_edge(edge_request(&ids, edge)).await.unwrap();
    }
}

/// The same graph in a local in-memory engine, created in the same order.
async fn local_engine() -> SessionState {
    let mut session = SessionState::new();
    let (nodes, edge) = models();
    for node in nodes {
        session.define_node(node).unwrap();
    }
    session.define_edge(edge).unwrap();
    let mut ids = Vec::new();
    for node in graph_nodes() {
        ids.push(session.node_create(node).await.unwrap().id);
    }
    for edge in GRAPH_EDGES {
        session.edge_create(edge_request(&ids, edge)).await.unwrap();
    }
    session
}

async fn client_with(
    root: &std::path::Path,
    security: ServiceSecurityConfig,
) -> (GrpcWorkspaceClient, Shutdown, ServerTask) {
    let (endpoint, shutdown, server) = start_service(Some(root), security).await;
    let mut client = GrpcWorkspaceClient::connect(&endpoint, "select", GrpcWorkspaceMode::Create)
        .await
        .unwrap();
    load_service(&mut client).await;
    (client, shutdown, server)
}

fn authored() -> SelectRequest {
    SelectRequest {
        model: "User".into(),
        alias: Some("u".into()),
        steps: vec![
            SelectStep::out("Authored", "Post")
                .edge_alias("w")
                .end_alias("p"),
        ],
        ..Default::default()
    }
}

/// Every function and every type an aggregate returns, per author.
fn per_author() -> SelectRequest {
    SelectRequest {
        columns: vec![SelectColumn::field("u", "name").named("author")],
        aggregates: vec![
            SelectAggregate::count_rows().named("links"),
            SelectAggregate::count("w", "minutes"),
            SelectAggregate::count_distinct_records("p").named("posts"),
            SelectAggregate::sum("w", "minutes").named("minutes"),
            SelectAggregate::sum("p", "rating"),
            SelectAggregate::sum("p", "price").named("price"),
            SelectAggregate::sum("w", "took"),
            SelectAggregate::avg("p", "words"),
            SelectAggregate::min("p", "on"),
            SelectAggregate::max("p", "title"),
        ],
        order: vec![SelectOrder::column("minutes", OrderDirection::Desc)],
        ..authored()
    }
}

fn plain(rows: &[Vec<SelectCell>]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|cell| match cell {
                    SelectCell::Value(value) => value.clone(),
                    SelectCell::Null => Value::Null,
                    other => panic!("expected a value or null, got {other:?}"),
                })
                .collect()
        })
        .collect()
}

fn status(error: GrpcWorkspaceClientError) -> tonic::Status {
    match error {
        GrpcWorkspaceClientError::Status(status) => *status,
        other => panic!("expected a service status, got {other}"),
    }
}

// ---------------------------------------------------------------------------
// The typed client.

#[tokio::test]
async fn rust_client_aggregates_return_typed_totals_per_group() {
    let root = tempfile::tempdir().unwrap();
    let (mut client, shutdown, server) =
        client_with(root.path(), ServiceSecurityConfig::anonymous_local()).await;

    let result = client.select(per_author()).await.unwrap();

    // The grouping column, then each aggregate as it was written.
    assert_eq!(
        result
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        [
            "author",
            "links",
            "count(w.minutes)",
            "posts",
            "minutes",
            "sum(p.rating)",
            "price",
            "sum(w.took)",
            "avg(p.words)",
            "min(p.on)",
            "max(p.title)",
        ]
    );
    // The type of every column crosses the contract: a count is an int, a
    // sum has its field's type, and an average is a float.
    let value = |value_type| SelectColumnKind::Value { value_type };
    assert_eq!(
        result
            .columns
            .iter()
            .map(|column| column.kind.clone())
            .collect::<Vec<_>>(),
        [
            value(RuntimeValueType::String),
            value(RuntimeValueType::Int),
            value(RuntimeValueType::Int),
            value(RuntimeValueType::Int),
            value(RuntimeValueType::Int),
            value(RuntimeValueType::Float),
            value(RuntimeValueType::Decimal),
            value(RuntimeValueType::Duration),
            value(RuntimeValueType::Float),
            value(RuntimeValueType::Date),
            value(RuntimeValueType::String),
        ]
    );
    assert_eq!(
        plain(&result.rows),
        vec![
            vec![
                json!("Grace"),
                json!(2),
                json!(2),
                json!(2),
                json!(50),
                json!(4.0),
                decimal("11.75"),
                typed(PrimitiveKind::Duration, "PT2700S"),
                json!(53.5),
                typed(PrimitiveKind::Date, "2026-03-01"),
                json!("Tables"),
            ],
            vec![
                json!("Ada"),
                json!(3),
                json!(2),
                json!(3),
                json!(35),
                json!(6.5),
                decimal("12.75"),
                typed(PrimitiveKind::Duration, "PT2100.5S"),
                json!(70.0),
                typed(PrimitiveKind::Date, "2026-01-15"),
                json!("Notes"),
            ],
        ]
    );
    // A float stays a float and an int an int across the contract.
    assert!(result.rows[0][5].as_value().unwrap().is_f64());
    assert!(result.rows[0][4].as_value().unwrap().is_i64());

    // And it is what the engine answers, cell for cell.
    let engine = local_engine().await;
    assert_eq!(result, engine.select(per_author()).await.unwrap());

    stop(shutdown, server).await;
}

#[tokio::test]
async fn rust_client_aggregates_with_no_groups_nothing_matched_and_pages() {
    let root = tempfile::tempdir().unwrap();
    let (mut client, shutdown, server) =
        client_with(root.path(), ServiceSecurityConfig::anonymous_local()).await;
    let engine = local_engine().await;

    let totals = vec![
        SelectAggregate::count_rows(),
        SelectAggregate::sum("w", "minutes"),
        SelectAggregate::sum("p", "rating"),
        SelectAggregate::sum("p", "price"),
        SelectAggregate::sum("w", "took"),
        SelectAggregate::min("w", "minutes"),
        SelectAggregate::avg("w", "minutes"),
    ];

    // No grouping columns: one row.
    let all = SelectRequest {
        aggregates: totals.clone(),
        ..authored()
    };
    let result = client.select(all.clone()).await.unwrap();
    assert_eq!(
        plain(&result.rows),
        vec![vec![
            json!(5),
            json!(85),
            json!(10.5),
            decimal("24.5"),
            typed(PrimitiveKind::Duration, "PT4800.5S"),
            json!(5),
            json!(21.25),
        ]]
    );
    assert_eq!(result, engine.select(all).await.unwrap());

    // Nothing matched: still one row. A count and a sum of nothing are the
    // zero of their type, and a null is the contract's own null cell.
    let nobody = SelectRequest {
        predicates: vec![PropertyPredicate {
            field: "name".into(),
            op: PredicateOp::Eq,
            value: json!("Nobody"),
        }],
        aggregates: totals.clone(),
        ..authored()
    };
    let result = client.select(nobody.clone()).await.unwrap();
    assert_eq!(
        plain(&result.rows),
        vec![vec![
            json!(0),
            json!(0),
            json!(0.0),
            decimal("0"),
            typed(PrimitiveKind::Duration, "PT0S"),
            Value::Null,
            Value::Null,
        ]]
    );
    assert!(result.rows[0][2].as_value().unwrap().is_f64());
    assert_eq!(result, engine.select(nobody.clone()).await.unwrap());

    // Nothing matched and a grouping column: no rows, and the columns are
    // still described.
    let grouped = client
        .select(SelectRequest {
            columns: vec![SelectColumn::field("u", "name")],
            ..nobody
        })
        .await
        .unwrap();
    assert!(grouped.rows.is_empty());
    assert_eq!(grouped.columns.len(), 1 + totals.len());

    // Grouped by a field some paths lack, and paged: the limit counts
    // groups, and each group still holds its whole total.
    let by_team = SelectRequest {
        model: "User".into(),
        columns: vec![SelectColumn::field("root", "team").named("team")],
        aggregates: vec![SelectAggregate::count_rows().named("users")],
        order: vec![SelectOrder::column("team", OrderDirection::Asc)],
        ..Default::default()
    };
    let result = client.select(by_team.clone()).await.unwrap();
    assert_eq!(
        plain(&result.rows),
        vec![
            vec![json!("engine"), json!(2)],
            // Linus has no team: a group of its own, last ascending.
            vec![Value::Null, json!(1)],
        ]
    );
    let page = client
        .select(SelectRequest {
            limit: Some(1),
            offset: Some(1),
            ..by_team
        })
        .await
        .unwrap();
    assert_eq!(plain(&page.rows), vec![vec![Value::Null, json!(1)]]);

    stop(shutdown, server).await;
}

#[tokio::test]
async fn refused_aggregates_are_invalid_argument_and_name_what_is_wrong() {
    let root = tempfile::tempdir().unwrap();
    let audit = BoundedSecurityAuditSink::default_local();
    let security =
        ServiceSecurityConfig::anonymous_local().with_audit_sink(Arc::new(audit.clone()));
    let (mut client, shutdown, server) = client_with(root.path(), security).await;
    let mut refused = async |aggregates: Vec<SelectAggregate>, order: Vec<SelectOrder>| {
        let status = status(
            client
                .select(SelectRequest {
                    columns: vec![SelectColumn::field("u", "name")],
                    aggregates,
                    order,
                    ..authored()
                })
                .await
                .unwrap_err(),
        );
        assert_eq!(status.code(), Code::InvalidArgument, "{status}");
        status.message().to_string()
    };

    // A numeric function over a field that is not a number.
    assert_eq!(
        refused(vec![SelectAggregate::sum("p", "title")], vec![]).await,
        "constraint violation: sum(p.title) cannot be computed: the field is string, and sum \
         takes int, float, decimal or duration"
    );
    assert_eq!(
        refused(vec![SelectAggregate::avg("p", "price")], vec![]).await,
        "constraint violation: avg(p.price) cannot be computed: the field is decimal, and avg \
         takes int or float"
    );
    assert_eq!(
        refused(vec![SelectAggregate::sum("p", "on")], vec![]).await,
        "constraint violation: sum(p.on) cannot be computed: the field is date, and sum takes \
         int, float, decimal or duration"
    );
    // A field the model does not declare, and a position the select does
    // not define.
    assert_eq!(
        refused(vec![SelectAggregate::sum("p", "nope")], vec![]).await,
        "constraint violation: unknown field 'nope' for model 'Post'"
    );
    assert!(
        refused(vec![SelectAggregate::sum("x", "words")], vec![])
            .await
            .contains("unknown name 'x' in sum(x.words)")
    );
    // Two columns with one name.
    assert!(
        refused(vec![SelectAggregate::count_rows().named("u.name")], vec![])
            .await
            .contains("duplicate column name 'u.name'")
    );
    // An order the rows do not fix.
    assert!(
        refused(
            vec![SelectAggregate::count_rows()],
            vec![SelectOrder::field("p", "title", OrderDirection::Asc)]
        )
        .await
        .contains("an aggregated select can only be ordered by what its rows hold")
    );

    // Each was a read that failed in the runtime, and is audited as one.
    let events = audit.retained_events();
    let last = events.last().unwrap();
    assert_eq!(last.stage, SecurityAuditStage::Runtime);
    assert_eq!(last.reason, SecurityAuditReason::RuntimeFailed);
    assert_eq!(last.runtime_outcome, SecurityAuditRuntimeOutcome::Failed);

    stop(shutdown, server).await;
}

#[tokio::test]
async fn an_int_sum_that_overflows_is_refused_over_the_service() {
    let root = tempfile::tempdir().unwrap();
    let (mut client, shutdown, server) =
        client_with(root.path(), ServiceSecurityConfig::anonymous_local()).await;
    for words in [i64::MAX, 1] {
        client
            .create_node(NodeCreateRequest {
                model: "Post".into(),
                props: props([("title", json!("Huge")), ("words", json!(words))]),
            })
            .await
            .unwrap();
    }
    let huge = SelectRequest {
        model: "Post".into(),
        predicates: vec![PropertyPredicate {
            field: "title".into(),
            op: PredicateOp::Eq,
            value: json!("Huge"),
        }],
        ..Default::default()
    };

    let refused = status(
        client
            .select(SelectRequest {
                aggregates: vec![SelectAggregate::sum("root", "words")],
                ..huge.clone()
            })
            .await
            .unwrap_err(),
    );
    assert_eq!(refused.code(), Code::InvalidArgument);
    assert_eq!(
        refused.message(),
        "constraint violation: sum(root.words) overflows: the total is outside the int range \
         (-9223372036854775808 to 9223372036854775807). No total is returned."
    );

    // The largest int itself crosses the contract whole, and an average of
    // the two is a float.
    let result = client
        .select(SelectRequest {
            aggregates: vec![
                SelectAggregate::max("root", "words"),
                SelectAggregate::avg("root", "words"),
            ],
            ..huge
        })
        .await
        .unwrap();
    assert_eq!(
        plain(&result.rows),
        vec![vec![json!(i64::MAX), json!(4_611_686_018_427_387_904.0)]]
    );

    stop(shutdown, server).await;
}

// ---------------------------------------------------------------------------
// The service's bound on the paths a select may match.

fn last_request_events(
    audit: &BoundedSecurityAuditSink,
) -> Vec<grm_service_api::SecurityAuditEvent> {
    let events = audit.retained_events();
    let request_id = events.iter().map(|event| event.request_id).max().unwrap();
    events
        .into_iter()
        .filter(|event| event.request_id == request_id)
        .collect()
}

/// The rule: the service's `max_select_paths` bounds the paths an aggregate
/// reads, as it bounds the paths a plain select matches. An aggregate
/// returns one row, or a few, whatever it reads, so the rows returned and
/// the request's `limit` are never a way under the bound.
#[tokio::test]
async fn an_aggregate_over_the_services_path_bound_is_resource_exhausted_whatever_its_limit() {
    let root = tempfile::tempdir().unwrap();
    let audit = BoundedSecurityAuditSink::default_local();
    // One fewer than the five paths from a user to a post.
    let security = ServiceSecurityConfig::anonymous_local()
        .with_max_select_paths(4)
        .with_audit_sink(Arc::new(audit.clone()));
    let (mut client, shutdown, server) = client_with(root.path(), security).await;

    let count = SelectRequest {
        aggregates: vec![SelectAggregate::count_rows()],
        ..authored()
    };
    for (columns, limit) in [
        (vec![], None),
        // One row asked for, of the one row there would be.
        (vec![], Some(1)),
        (vec![], Some(0)),
        (vec![SelectColumn::field("u", "name")], Some(1)),
    ] {
        let refused = status(
            client
                .select(SelectRequest {
                    columns,
                    limit,
                    ..count.clone()
                })
                .await
                .unwrap_err(),
        );
        assert_eq!(refused.code(), Code::ResourceExhausted, "{refused}");
        assert_eq!(
            refused.message(),
            "limit exceeded: this select matches too many paths: more than 4 paths reach 'Post' \
             at step 1, and max_select_paths is 4. No rows are returned, because part of a \
             result is not the result. To narrow the select, give the root an id or a filter, \
             or filter a step's edge or end; offset and limit do not reduce it, because an \
             aggregate reads every matched path to produce its rows. Otherwise raise \
             max_select_paths."
        );
    }

    // It is audited as the read it was, stopped in the runtime by a limit.
    let events = last_request_events(&audit);
    let runtime = events.last().unwrap();
    assert_eq!(runtime.stage, SecurityAuditStage::Runtime);
    assert_eq!(runtime.decision, SecurityAuditDecision::Error);
    assert_eq!(runtime.reason, SecurityAuditReason::LimitExceeded);
    assert_eq!(runtime.runtime_outcome, SecurityAuditRuntimeOutcome::Failed);
    assert!(
        runtime
            .operations
            .iter()
            .any(|operation| operation.action == SecurityAction::NodeRead
                && operation.model.as_deref() == Some("Post"))
    );

    // The plain select with the same limit stops at the row it returns, so
    // it is answered. The aggregate is the one that is not.
    let first = client
        .select(SelectRequest {
            columns: vec![SelectColumn::field("p", "title")],
            limit: Some(1),
            ..authored()
        })
        .await
        .unwrap();
    assert_eq!(first.rows.len(), 1);

    // Narrowed to Ada's three paths it is under the bound and answered.
    let ada = client
        .select(SelectRequest {
            predicates: vec![PropertyPredicate {
                field: "name".into(),
                op: PredicateOp::Eq,
                value: json!("Ada"),
            }],
            ..count
        })
        .await
        .unwrap();
    assert_eq!(plain(&ada.rows), vec![vec![json!(3)]]);
    let events = last_request_events(&audit);
    let runtime = events
        .iter()
        .find(|event| event.stage == SecurityAuditStage::Runtime)
        .unwrap();
    assert_eq!(
        runtime.runtime_outcome,
        SecurityAuditRuntimeOutcome::Succeeded
    );

    stop(shutdown, server).await;
}

#[tokio::test]
async fn an_aggregate_at_the_services_path_bound_reads_every_path() {
    let root = tempfile::tempdir().unwrap();
    let security = ServiceSecurityConfig::anonymous_local().with_max_select_paths(5);
    let (mut client, shutdown, server) = client_with(root.path(), security).await;
    let result = client
        .select(SelectRequest {
            aggregates: vec![
                SelectAggregate::count_rows(),
                SelectAggregate::sum("w", "minutes"),
            ],
            ..authored()
        })
        .await
        .unwrap();
    assert_eq!(plain(&result.rows), vec![vec![json!(5), json!(85)]]);
    stop(shutdown, server).await;
}

// ---------------------------------------------------------------------------
// The protobuf contract itself.

async fn execute(
    client: &mut RawClient,
    handle: &proto::WorkspaceHandle,
    request: proto::runtime_request::Request,
) -> Result<proto::WorkspaceRuntimeResponse, tonic::Status> {
    client
        .execute_workspace(Request::new(proto::WorkspaceRuntimeRequest {
            handle: Some(handle.clone()),
            request: Some(proto::RuntimeRequest {
                request: Some(request),
            }),
            idempotency_key: String::new(),
        }))
        .await
        .map(|response| response.into_inner())
}

async fn run_select(
    client: &mut RawClient,
    handle: &proto::WorkspaceHandle,
    request: proto::SelectRequest,
) -> Result<proto::SelectResponse, tonic::Status> {
    let response = execute(
        client,
        handle,
        proto::runtime_request::Request::Select(request),
    )
    .await?;
    assert!(response.durable_operations.is_empty(), "a select writes");
    match response.response.unwrap().response.unwrap() {
        proto::runtime_response::Response::Select(response) => Ok(response),
        other => panic!("expected a select response, got {other:?}"),
    }
}

fn aggregate(
    function: proto::SelectAggregateFunction,
    var: Option<&str>,
    field: Option<&str>,
) -> proto::SelectAggregate {
    proto::SelectAggregate {
        function: function as i32,
        var: var.map(str::to_string),
        field: field.map(str::to_string),
        name: None,
    }
}

fn float_of(cell: &proto::SelectCell) -> f64 {
    match &cell.kind {
        Some(proto::select_cell::Kind::Value(proto::PropertyValue {
            kind: Some(proto::property_value::Kind::FloatValue(float)),
        })) => *float,
        other => panic!("expected a float cell, got {other:?}"),
    }
}

fn int_of(cell: &proto::SelectCell) -> i64 {
    match &cell.kind {
        Some(proto::select_cell::Kind::Value(proto::PropertyValue {
            kind: Some(proto::property_value::Kind::IntValue(int)),
        })) => *int,
        other => panic!("expected an int cell, got {other:?}"),
    }
}

#[tokio::test]
async fn proto_aggregates_are_typed_messages_and_floats_keep_their_rules() {
    use proto::SelectAggregateFunction as Function;

    let (endpoint, shutdown, server) =
        start_service(None, ServiceSecurityConfig::anonymous_local()).await;
    let mut client = RawClient::connect(endpoint).await.unwrap();
    let handle = client
        .create_workspace(proto::WorkspaceCreateRequest {
            mode: proto::WorkspaceCreateMode::InMemory as i32,
            workspace: None,
            format: proto::DurabilityFormat::Json as i32,
            format_version: 0,
        })
        .await
        .unwrap()
        .into_inner()
        .handle
        .unwrap();
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(proto::DefineNodeRequest {
            name: "Reading".into(),
            id_field: "readingId".into(),
            fields: vec![proto::FieldSpec {
                name: "f".into(),
                value_type: proto::FieldValueType::Float as i32,
                required: false,
            }],
        }),
    )
    .await
    .unwrap();
    let create = |float: f64| {
        proto::runtime_request::Request::CreateNode(proto::NodeCreateRequest {
            model: "Reading".into(),
            props: Some(proto::PropertyMap {
                properties: vec![proto::Property {
                    name: "f".into(),
                    value: Some(proto::PropertyValue {
                        kind: Some(proto::property_value::Kind::FloatValue(float)),
                    }),
                }],
            }),
        })
    };

    // A float that is not finite cannot be written, so an aggregate never
    // meets one.
    for not_finite in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let refused = execute(&mut client, &handle, create(not_finite))
            .await
            .unwrap_err();
        assert_eq!(refused.code(), Code::InvalidArgument, "{not_finite}");
    }
    // Both zeros, and values whose total depends on the order they are
    // added in unless the order is fixed.
    for float in [0.0, -0.0, 1e16, 1.0, -1e16, 1.0] {
        execute(&mut client, &handle, create(float)).await.unwrap();
    }

    let request = |aggregates: Vec<proto::SelectAggregate>| proto::SelectRequest {
        model: "Reading".into(),
        aggregates,
        ..Default::default()
    };
    let response = run_select(
        &mut client,
        &handle,
        request(vec![
            aggregate(Function::Count, None, None),
            aggregate(Function::CountDistinct, Some("root"), Some("f")),
            aggregate(Function::Sum, Some("root"), Some("f")),
            aggregate(Function::Min, Some("root"), Some("f")),
            aggregate(Function::Max, Some("root"), Some("f")),
            aggregate(Function::Avg, Some("root"), Some("f")),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(
        response
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        [
            "count(*)",
            "count(distinct root.f)",
            "sum(root.f)",
            "min(root.f)",
            "max(root.f)",
            "avg(root.f)",
        ]
    );
    let int = proto::select_column_info::Kind::ValueType(proto::FieldValueType::Int as i32);
    let float = proto::select_column_info::Kind::ValueType(proto::FieldValueType::Float as i32);
    assert_eq!(
        response
            .columns
            .iter()
            .map(|column| column.kind.clone().unwrap())
            .collect::<Vec<_>>(),
        [
            int.clone(),
            int,
            float.clone(),
            float.clone(),
            float.clone(),
            float
        ]
    );
    assert_eq!(response.rows.len(), 1);
    let cells = &response.rows[0].cells;
    assert_eq!(int_of(&cells[0]), 6);
    // The two zeros are one value, and so are the two ones.
    assert_eq!(int_of(&cells[1]), 4);
    // Added in ascending order from zero: -1e16, -0.0, 0.0, 1.0, 1.0, 1e16.
    let expected = [-1e16, -0.0, 0.0, 1.0, 1.0, 1e16]
        .iter()
        .fold(0.0, |total, value| total + value);
    assert_eq!(float_of(&cells[2]).to_bits(), f64::to_bits(expected));
    assert_eq!(float_of(&cells[3]), -1e16);
    assert_eq!(float_of(&cells[4]), 1e16);
    assert_eq!(float_of(&cells[5]).to_bits(), f64::to_bits(expected / 6.0));

    // The sign of a zero crosses the contract: the least of the two zeros
    // is the negative one and the greatest the positive one.
    let zeros = proto::SelectRequest {
        predicates: vec![proto::PropertyPredicate {
            field: "f".into(),
            op: proto::PredicateOp::Eq as i32,
            value: Some(proto::PropertyValue {
                kind: Some(proto::property_value::Kind::FloatValue(0.0)),
            }),
        }],
        ..request(vec![
            aggregate(Function::Count, None, None),
            aggregate(Function::Min, Some("root"), Some("f")),
            aggregate(Function::Max, Some("root"), Some("f")),
            aggregate(Function::Sum, Some("root"), Some("f")),
        ])
    };
    let response = run_select(&mut client, &handle, zeros).await.unwrap();
    let cells = &response.rows[0].cells;
    assert_eq!(int_of(&cells[0]), 2);
    assert!(float_of(&cells[1]).is_sign_negative());
    assert!(float_of(&cells[2]).is_sign_positive());
    assert!(float_of(&cells[3]).is_sign_positive());

    // Nothing matched: the missing values are the contract's null cell.
    let nothing = proto::SelectRequest {
        predicates: vec![proto::PropertyPredicate {
            field: "f".into(),
            op: proto::PredicateOp::Eq as i32,
            value: Some(proto::PropertyValue {
                kind: Some(proto::property_value::Kind::FloatValue(123.0)),
            }),
        }],
        ..request(vec![
            aggregate(Function::Count, None, None),
            aggregate(Function::Min, Some("root"), Some("f")),
            aggregate(Function::Avg, Some("root"), Some("f")),
        ])
    };
    let response = run_select(&mut client, &handle, nothing).await.unwrap();
    let cells = &response.rows[0].cells;
    assert_eq!(int_of(&cells[0]), 0);
    for cell in &cells[1..] {
        assert_eq!(
            cell.kind,
            Some(proto::select_cell::Kind::Null(proto::SelectNull {}))
        );
    }

    // An aggregate whose function is unset is not a count, and a function
    // this service does not know is not read as one it does.
    let unset = run_select(
        &mut client,
        &handle,
        request(vec![proto::SelectAggregate::default()]),
    )
    .await
    .unwrap_err();
    assert_eq!(unset.code(), Code::InvalidArgument);
    assert_eq!(
        unset.message(),
        "constraint violation: missing required protobuf field 'SelectAggregate.function'"
    );
    let unknown = run_select(
        &mut client,
        &handle,
        request(vec![proto::SelectAggregate {
            function: 99,
            var: Some("root".into()),
            field: Some("f".into()),
            name: None,
        }]),
    )
    .await
    .unwrap_err();
    assert_eq!(unknown.code(), Code::InvalidArgument);
    assert_eq!(
        unknown.message(),
        "constraint violation: unknown SelectAggregateFunction enum value 99"
    );

    // A float total past the float range.
    for float in [1e308, 1e308] {
        execute(&mut client, &handle, create(float)).await.unwrap();
    }
    let overflow = run_select(
        &mut client,
        &handle,
        request(vec![aggregate(Function::Sum, Some("root"), Some("f"))]),
    )
    .await
    .unwrap_err();
    assert_eq!(overflow.code(), Code::InvalidArgument);
    assert_eq!(
        overflow.message(),
        "constraint violation: sum(root.f) overflows: the total is outside the float range. No \
         total is returned."
    );

    stop(shutdown, server).await;
}
