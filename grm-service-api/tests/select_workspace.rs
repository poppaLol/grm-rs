//! The typed `select` request through the workspace service and the Rust
//! client (ADR 0017, step 1): rows and typed cells, errors, what a select
//! must be allowed to read, its audit record, and what a service that does
//! not know the request answers.

use std::collections::BTreeMap;
use std::sync::Arc;

use grm_rs::{
    DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType, GrmError,
    NodeCreateRequest, OrderDirection, PredicateOp, PrimitiveKind, PropertyPredicate,
    RuntimeValueType, SelectCell, SelectColumn, SelectColumnKind, SelectOrder, SelectRequest,
    SelectStep, SessionState, parse_typed_value,
};
use grm_service_api::{
    ApplicationAuthenticator, AuthenticationError, AuthorizationDecision, AuthorizationPolicy,
    AuthorizationReason, BoundedSecurityAuditSink, GrpcWorkspaceClient, GrpcWorkspaceClientError,
    GrpcWorkspaceMode, GrpcWorkspaceService, Permission, PermissionAssignment, PermissionScope,
    PermissionTableConfig, PermissionTablePolicy, PolicyEvaluationError, Principal,
    ResourceSelector, SecurityAction, SecurityAuditDecision, SecurityAuditRuntimeOutcome,
    SecurityAuditStage, SecurityRequestContext, SecurityResourceKind, ServiceSecurityConfig,
    TransportPeer, proto,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::metadata::MetadataMap;
use tonic::transport::{Channel, Server};
use tonic::{Code, Request};

type RawClient = proto::grm_service_client::GrmServiceClient<Channel>;
type Shutdown = tokio::sync::oneshot::Sender<()>;
type ServerTask = tokio::task::JoinHandle<Result<(), tonic::transport::Error>>;

// ---------------------------------------------------------------------------
// A service on a loopback port the operating system picks.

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
// The typed client: rows, typed cells, errors.

fn field(name: &str, value_type: FieldValueType) -> FieldSpec {
    FieldSpec {
        name: name.to_string(),
        value_type,
        required: false,
    }
}

fn user_model() -> DefineNodeRequest {
    DefineNodeRequest {
        name: "User".into(),
        id_field: "userId".into(),
        fields: vec![
            field("name", FieldValueType::String),
            field("joined", FieldValueType::Date),
        ],
    }
}

fn post_model() -> DefineNodeRequest {
    DefineNodeRequest {
        name: "Post".into(),
        id_field: "postId".into(),
        fields: vec![
            field("title", FieldValueType::String),
            field("words", FieldValueType::Int),
            field("rating", FieldValueType::Float),
            field("price", FieldValueType::Decimal),
        ],
    }
}

fn authored_model() -> DefineEdgeRequest {
    DefineEdgeRequest {
        name: "Authored".into(),
        from_model: "User".into(),
        to_model: "Post".into(),
        id_field: "authoredId".into(),
        fields: vec![field("minutes", FieldValueType::Int)],
    }
}

fn props<const N: usize>(entries: [(&str, Value); N]) -> BTreeMap<String, Value> {
    entries
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect()
}

fn date(text: &str) -> Value {
    parse_typed_value(PrimitiveKind::Date, text).unwrap()
}

fn decimal(text: &str) -> Value {
    parse_typed_value(PrimitiveKind::Decimal, text).unwrap()
}

/// The nodes and edges of the small graph both the service and the local
/// engine are given, in the order they are created.
fn graph_nodes() -> Vec<NodeCreateRequest> {
    vec![
        NodeCreateRequest {
            model: "User".into(),
            props: props([("name", json!("Ada")), ("joined", date("2026-01-10"))]),
        },
        NodeCreateRequest {
            model: "User".into(),
            props: props([("name", json!("Grace"))]),
        },
        NodeCreateRequest {
            model: "Post".into(),
            props: props([
                ("title", json!("Engines")),
                ("words", json!(100)),
                ("rating", json!(4.0)),
                ("price", decimal("12.5")),
            ]),
        },
        NodeCreateRequest {
            model: "Post".into(),
            props: props([("title", json!("Notes"))]),
        },
    ]
}

/// (author, post, minutes), as indexes into [`graph_nodes`].
const GRAPH_EDGES: [(usize, usize, Option<i64>); 3] =
    [(0, 2, Some(30)), (0, 3, None), (1, 2, Some(5))];

fn edge_request(
    ids: &[i64],
    (from, to, minutes): (usize, usize, Option<i64>),
) -> EdgeCreateRequest {
    EdgeCreateRequest {
        model: "Authored".into(),
        from: ids[from],
        to: ids[to],
        props: minutes
            .map(|minutes| ("minutes".to_string(), json!(minutes)))
            .into_iter()
            .collect(),
    }
}

async fn load_service(client: &mut GrpcWorkspaceClient) {
    client.define_node(user_model()).await.unwrap();
    client.define_node(post_model()).await.unwrap();
    client.define_edge(authored_model()).await.unwrap();
    let mut ids = Vec::new();
    for node in graph_nodes() {
        ids.push(client.create_node(node).await.unwrap().id);
    }
    for edge in GRAPH_EDGES {
        client.create_edge(edge_request(&ids, edge)).await.unwrap();
    }
}

async fn local_engine() -> SessionState {
    let mut session = SessionState::new();
    session.define_node(user_model()).unwrap();
    session.define_node(post_model()).unwrap();
    session.define_edge(authored_model()).unwrap();
    let mut ids = Vec::new();
    for node in graph_nodes() {
        ids.push(session.node_create(node).await.unwrap().id);
    }
    for edge in GRAPH_EDGES {
        session.edge_create(edge_request(&ids, edge)).await.unwrap();
    }
    session
}

/// "Each author with the post, the link and the minutes on it", most minutes
/// first.
fn authored_select() -> SelectRequest {
    SelectRequest {
        model: "User".into(),
        alias: Some("u".into()),
        steps: vec![
            SelectStep::out("Authored", "Post")
                .edge_alias("w")
                .end_alias("p"),
        ],
        columns: vec![
            SelectColumn::field("u", "name").named("author"),
            SelectColumn::var("p"),
            SelectColumn::var("w"),
            SelectColumn::field("w", "minutes").named("minutes"),
            SelectColumn::field("end", "words"),
            SelectColumn::field("root", "joined"),
            SelectColumn::field("p", "rating"),
            SelectColumn::field("p", "price"),
            SelectColumn::field("w", "from"),
            SelectColumn::field("p", "postId"),
        ],
        order: vec![
            SelectOrder::column("minutes", OrderDirection::Desc),
            SelectOrder::field("p", "title", OrderDirection::Asc),
        ],
        ..Default::default()
    }
}

async fn local_client(root: &std::path::Path) -> (GrpcWorkspaceClient, Shutdown, ServerTask) {
    let (endpoint, shutdown, server) =
        start_service(Some(root), ServiceSecurityConfig::anonymous_local()).await;
    let mut client = GrpcWorkspaceClient::connect(&endpoint, "select", GrpcWorkspaceMode::Create)
        .await
        .unwrap();
    load_service(&mut client).await;
    (client, shutdown, server)
}

#[tokio::test]
async fn rust_client_select_returns_typed_rows() {
    let root = tempfile::tempdir().unwrap();
    let (mut client, shutdown, server) = local_client(root.path()).await;

    let result = client.select(authored_select()).await.unwrap();

    let value = |value_type| SelectColumnKind::Value { value_type };
    let columns = result
        .columns
        .iter()
        .map(|column| (column.name.as_str(), column.kind.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        columns,
        vec![
            ("author", value(RuntimeValueType::String)),
            (
                "p",
                SelectColumnKind::Node {
                    model: "Post".into()
                }
            ),
            (
                "w",
                SelectColumnKind::Edge {
                    model: "Authored".into()
                }
            ),
            ("minutes", value(RuntimeValueType::Int)),
            ("end.words", value(RuntimeValueType::Int)),
            ("root.joined", value(RuntimeValueType::Date)),
            ("p.rating", value(RuntimeValueType::Float)),
            ("p.price", value(RuntimeValueType::Decimal)),
            ("w.from", value(RuntimeValueType::Int)),
            ("p.postId", value(RuntimeValueType::Int)),
        ]
    );

    // Descending minutes puts the link with none first.
    assert_eq!(result.rows.len(), 3);
    let cell = |row: usize, column: usize| &result.rows[row][column];
    let authors = (0..3)
        .map(|row| cell(row, 0).as_value().unwrap().clone())
        .collect::<Vec<_>>();
    assert_eq!(authors, [json!("Ada"), json!("Ada"), json!("Grace")]);
    let minutes = (0..3).map(|row| cell(row, 3).clone()).collect::<Vec<_>>();
    assert_eq!(
        minutes,
        [
            SelectCell::Null,
            SelectCell::Value(json!(30)),
            SelectCell::Value(json!(5))
        ]
    );

    // A whole node and a whole edge come back as a find returns them.
    let notes = cell(0, 1).as_node().unwrap();
    assert_eq!(notes.labels, ["Post"]);
    assert_eq!(notes.props, props([("title", json!("Notes"))]));
    let engines = cell(1, 1).as_node().unwrap();
    assert_eq!(engines.props["price"], decimal("12.5"));
    let link = cell(1, 2).as_edge().unwrap();
    assert_eq!(link.rel_type, "Authored");
    assert_eq!(link.to, engines.id);
    assert_eq!(link.props, props([("minutes", json!(30))]));

    // Typed values keep their type: an int is not a float, a float that is a
    // whole number is still a float, a date and a decimal are tagged.
    assert_eq!(cell(1, 4), &SelectCell::Value(json!(100)));
    assert!(cell(1, 4).as_value().unwrap().is_i64());
    assert!(cell(1, 6).as_value().unwrap().is_f64());
    assert_eq!(cell(1, 6), &SelectCell::Value(json!(4.0)));
    assert_eq!(cell(1, 5), &SelectCell::Value(date("2026-01-10")));
    assert_eq!(cell(1, 7), &SelectCell::Value(decimal("12.5")));
    // A field the record does not hold is null, never a default.
    assert!(cell(0, 4).is_null() && cell(0, 6).is_null() && cell(0, 7).is_null());
    assert!(cell(2, 5).is_null());
    // Ids are int values.
    assert_eq!(cell(1, 8), &SelectCell::Value(json!(link.from)));
    assert_eq!(cell(1, 9), &SelectCell::Value(json!(engines.id)));

    // The service returns what the engine returns in process, cell for cell
    // and property for property.
    let local = local_engine()
        .await
        .select(authored_select())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        serde_json::to_value(&local).unwrap()
    );

    client.close().await.unwrap();
    stop(shutdown, server).await;
}

#[tokio::test]
async fn rust_client_select_applies_typed_filters_distinct_and_paging() {
    let root = tempfile::tempdir().unwrap();
    let (mut client, shutdown, server) = local_client(root.path()).await;
    let names = |result: &grm_rs::SelectResponse| {
        result
            .rows
            .iter()
            .map(|row| row[0].as_value().unwrap().as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let authors = SelectRequest {
        model: "User".into(),
        steps: vec![SelectStep::out("Authored", "Post")],
        columns: vec![SelectColumn::field("root", "name")],
        order: vec![SelectOrder::column("root.name", OrderDirection::Asc)],
        ..Default::default()
    };

    // One row per matched path: Ada wrote two posts.
    let all = client.select(authors.clone()).await.unwrap();
    assert_eq!(names(&all), ["Ada", "Ada", "Grace"]);

    let distinct = client
        .select(SelectRequest {
            distinct: true,
            ..authors.clone()
        })
        .await
        .unwrap();
    assert_eq!(names(&distinct), ["Ada", "Grace"]);

    let page = client
        .select(SelectRequest {
            limit: Some(1),
            offset: Some(1),
            ..authors.clone()
        })
        .await
        .unwrap();
    assert_eq!(names(&page), ["Ada"]);

    // Filters at every position, with typed values.
    let filtered = client
        .select(SelectRequest {
            predicates: vec![PropertyPredicate {
                field: "joined".into(),
                op: PredicateOp::Ge,
                value: date("2026-01-01"),
            }],
            steps: vec![SelectStep {
                edge_predicates: vec![PropertyPredicate {
                    field: "minutes".into(),
                    op: PredicateOp::Gt,
                    value: json!(10),
                }],
                end_predicates: vec![PropertyPredicate {
                    field: "price".into(),
                    op: PredicateOp::Eq,
                    value: decimal("12.5"),
                }],
                ..SelectStep::out("Authored", "Post")
            }],
            columns: vec![
                SelectColumn::field("root", "name"),
                SelectColumn::field("end", "title"),
            ],
            ..authors.clone()
        })
        .await
        .unwrap();
    assert_eq!(
        filtered.rows,
        vec![vec![
            SelectCell::Value(json!("Ada")),
            SelectCell::Value(json!("Engines"))
        ]]
    );

    // A select with no steps returns rows from the root alone.
    let flat = client
        .select(SelectRequest {
            model: "Post".into(),
            columns: vec![SelectColumn::field("root", "title")],
            order: vec![SelectOrder::field("root", "title", OrderDirection::Desc)],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(names(&flat), ["Notes", "Engines"]);

    client.close().await.unwrap();
    stop(shutdown, server).await;
}

fn status(error: GrpcWorkspaceClientError) -> tonic::Status {
    match error {
        GrpcWorkspaceClientError::Status(status) => *status,
        other => panic!("expected a service status, got {other}"),
    }
}

#[tokio::test]
async fn select_errors_name_what_is_wrong_and_read_nothing() {
    let root = tempfile::tempdir().unwrap();
    let (mut client, shutdown, server) = local_client(root.path()).await;
    let base = SelectRequest {
        model: "User".into(),
        steps: vec![SelectStep::out("Authored", "Post")],
        columns: vec![SelectColumn::field("root", "name")],
        ..Default::default()
    };
    let mut refused = async |request: SelectRequest| {
        let status = status(client.select(request).await.unwrap_err());
        assert_eq!(status.code(), Code::InvalidArgument, "{status}");
        status.message().to_string()
    };

    // A column over a field the model does not declare.
    let undeclared = refused(SelectRequest {
        columns: vec![SelectColumn::field("end", "nope")],
        ..base.clone()
    })
    .await;
    assert!(
        undeclared.contains("unknown field 'nope' for model 'Post'"),
        "{undeclared}"
    );
    // An order term over an undeclared field of a link.
    let undeclared_order = refused(SelectRequest {
        order: vec![SelectOrder::field("edge", "nope", OrderDirection::Asc)],
        ..base.clone()
    })
    .await;
    assert!(
        undeclared_order.contains("unknown field 'nope' for link 'Authored'"),
        "{undeclared_order}"
    );
    // A filter on an undeclared field.
    refused(SelectRequest {
        predicates: vec![PropertyPredicate {
            field: "nope".into(),
            op: PredicateOp::Eq,
            value: json!("x"),
        }],
        ..base.clone()
    })
    .await;
    // A name the select does not define, with the names it could have used.
    let unknown_name = refused(SelectRequest {
        columns: vec![SelectColumn::field("post", "title")],
        ..base.clone()
    })
    .await;
    assert!(
        unknown_name.contains("unknown name 'post'") && unknown_name.contains("root, edge1, end1"),
        "{unknown_name}"
    );
    // No columns at all.
    let no_columns = refused(SelectRequest {
        columns: vec![],
        ..base.clone()
    })
    .await;
    assert!(no_columns.contains("at least one column"), "{no_columns}");
    // The service does not guess a filter value's type: text for an int
    // field is refused, as it is in a find.
    let mistyped = refused(SelectRequest {
        steps: vec![SelectStep {
            end_predicates: vec![PropertyPredicate {
                field: "words".into(),
                op: PredicateOp::Eq,
                value: json!("100"),
            }],
            ..SelectStep::out("Authored", "Post")
        }],
        ..base.clone()
    })
    .await;
    assert!(mistyped.contains("words"), "{mistyped}");
    let mistyped_find = status(
        client
            .find_nodes(grm_rs::NodeFindRequest {
                model: "Post".into(),
                predicates: vec![PropertyPredicate {
                    field: "words".into(),
                    op: PredicateOp::Eq,
                    value: json!("100"),
                }],
                ..Default::default()
            })
            .await
            .unwrap_err(),
    );
    assert_eq!(mistyped_find.code(), Code::InvalidArgument);

    // The workspace still answers.
    assert_eq!(client.select(base).await.unwrap().rows.len(), 3);
    client.close().await.unwrap();
    stop(shutdown, server).await;
}

// ---------------------------------------------------------------------------
// The protobuf contract, as a client in another language would use it.

fn string_field(name: &str) -> proto::FieldSpec {
    proto::FieldSpec {
        name: name.into(),
        value_type: proto::FieldValueType::String as i32,
        required: false,
    }
}

fn define_node(name: &str, field: &str) -> proto::runtime_request::Request {
    proto::runtime_request::Request::DefineNode(proto::DefineNodeRequest {
        name: name.into(),
        id_field: format!("{}Id", name.to_lowercase()),
        fields: vec![string_field(field)],
    })
}

fn define_edge(name: &str, from: &str, to: &str) -> proto::runtime_request::Request {
    proto::runtime_request::Request::DefineEdge(proto::DefineEdgeRequest {
        name: name.into(),
        from_model: from.into(),
        to_model: to.into(),
        id_field: format!("{}Id", name.to_lowercase()),
        fields: vec![string_field("note")],
    })
}

fn string_props(name: &str, value: &str) -> proto::PropertyMap {
    proto::PropertyMap {
        properties: vec![proto::Property {
            name: name.into(),
            value: Some(proto::PropertyValue {
                kind: Some(proto::property_value::Kind::StringValue(value.into())),
            }),
        }],
    }
}

fn step(edge_model: &str, end_model: &str) -> proto::SelectStep {
    proto::SelectStep {
        direction: proto::TraversalDirection::Out as i32,
        edge_model: Some(edge_model.into()),
        end_model: end_model.into(),
        ..Default::default()
    }
}

fn column(var: &str, field: Option<&str>) -> proto::SelectColumn {
    proto::SelectColumn {
        var: var.into(),
        field: field.map(str::to_string),
        name: None,
    }
}

fn order_by_field(var: &str, field: &str) -> proto::SelectOrder {
    proto::SelectOrder {
        by: Some(proto::select_order::By::Field(proto::SelectFieldRef {
            var: var.into(),
            field: field.into(),
        })),
        direction: proto::OrderDirection::Asc as i32,
    }
}

fn select(
    model: &str,
    steps: Vec<proto::SelectStep>,
    columns: Vec<proto::SelectColumn>,
) -> proto::SelectRequest {
    proto::SelectRequest {
        model: model.into(),
        steps,
        columns,
        ..Default::default()
    }
}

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

async fn create_workspace(client: &mut RawClient) -> proto::WorkspaceHandle {
    client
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
        .unwrap()
}

fn created_id(response: proto::WorkspaceRuntimeResponse) -> i64 {
    match response.response.unwrap().response.unwrap() {
        proto::runtime_response::Response::CreateNode(response) => response.node.unwrap().id,
        other => panic!("expected a created node, got {other:?}"),
    }
}

#[tokio::test]
async fn proto_select_returns_named_columns_and_explicit_null_cells() {
    let (endpoint, shutdown, server) =
        start_service(None, ServiceSecurityConfig::anonymous_local()).await;
    let mut client = RawClient::connect(endpoint).await.unwrap();
    let handle = create_workspace(&mut client).await;
    for request in [
        define_node("User", "name"),
        define_node("Post", "title"),
        define_edge("Authored", "User", "Post"),
    ] {
        execute(&mut client, &handle, request).await.unwrap();
    }
    let create = |model: &str, field: &str, value: &str| {
        proto::runtime_request::Request::CreateNode(proto::NodeCreateRequest {
            model: model.into(),
            props: Some(string_props(field, value)),
        })
    };
    let ada = created_id(
        execute(&mut client, &handle, create("User", "name", "Ada"))
            .await
            .unwrap(),
    );
    let post = created_id(
        execute(&mut client, &handle, create("Post", "title", "Engines"))
            .await
            .unwrap(),
    );
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::CreateEdge(proto::EdgeCreateRequest {
            model: "Authored".into(),
            from: ada,
            to: post,
            props: None,
        }),
    )
    .await
    .unwrap();

    let mut request = select(
        "User",
        vec![step("Authored", "Post")],
        vec![
            column("root", Some("name")),
            column("edge", Some("note")),
            column("end", None),
            column("edge", None),
        ],
    );
    request.columns[0].name = Some("author".into());
    let response = run_select(&mut client, &handle, request).await.unwrap();

    use proto::select_cell::Kind as Cell;
    use proto::select_column_info::Kind as Column;
    let columns = response
        .columns
        .iter()
        .map(|column| (column.name.as_str(), column.kind.clone().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        columns,
        vec![
            (
                "author",
                Column::ValueType(proto::FieldValueType::String as i32)
            ),
            (
                "edge.note",
                Column::ValueType(proto::FieldValueType::String as i32)
            ),
            ("end", Column::NodeModel("Post".into())),
            ("edge", Column::EdgeModel("Authored".into())),
        ]
    );
    assert_eq!(response.rows.len(), 1);
    let cells = response.rows[0]
        .cells
        .iter()
        .map(|cell| cell.kind.clone().expect("every cell says what it is"))
        .collect::<Vec<_>>();
    assert_eq!(
        cells[0],
        Cell::Value(proto::PropertyValue {
            kind: Some(proto::property_value::Kind::StringValue("Ada".into())),
        })
    );
    // Null is said, not left unset.
    assert_eq!(cells[1], Cell::Null(proto::SelectNull {}));
    assert!(matches!(&cells[2], Cell::Node(node) if node.id == post));
    assert!(matches!(&cells[3], Cell::Edge(edge) if edge.from == ada && edge.to == post));

    // An order term must say what it orders by.
    let mut unordered = select("User", vec![], vec![column("root", Some("name"))]);
    unordered.order = vec![proto::SelectOrder {
        by: None,
        direction: proto::OrderDirection::Asc as i32,
    }];
    let missing = run_select(&mut client, &handle, unordered)
        .await
        .unwrap_err();
    assert_eq!(missing.code(), Code::InvalidArgument);
    assert!(missing.message().contains("SelectOrder.by"), "{missing}");

    stop(shutdown, server).await;
}

// ---------------------------------------------------------------------------
// What a select must be allowed to read.

struct PrincipalAuthenticator(Principal);

impl ApplicationAuthenticator for PrincipalAuthenticator {
    fn authenticate(
        &self,
        _transport_peer: &TransportPeer,
        _metadata: &MetadataMap,
    ) -> Result<Option<Principal>, AuthenticationError> {
        Ok(Some(self.0.clone()))
    }
}

struct AllowPolicy;

impl AuthorizationPolicy for AllowPolicy {
    fn evaluate(
        &self,
        _context: &SecurityRequestContext,
    ) -> Result<AuthorizationDecision, PolicyEvaluationError> {
        Ok(AuthorizationDecision::Allow {
            reason: AuthorizationReason::ExplicitPolicyAllow,
        })
    }
}

fn principal() -> Principal {
    Principal {
        issuer: "test-select".into(),
        subject: "reader".into(),
        authentication_method: "select-test-fixture".into(),
    }
}

fn permission(action: SecurityAction, resource: ResourceSelector) -> Permission {
    Permission { action, resource }
}

/// A secured service whose one principal may set the schema up and holds
/// `reads` besides.
fn secured_with_reads(reads: Vec<Permission>) -> ServiceSecurityConfig {
    let mut permissions = vec![
        permission(SecurityAction::SchemaDefine, ResourceSelector::AnyNodeModel),
        permission(SecurityAction::SchemaDefine, ResourceSelector::AnyEdgeModel),
        permission(SecurityAction::NodeCreate, ResourceSelector::AnyNodeModel),
        permission(SecurityAction::EdgeCreate, ResourceSelector::AnyEdgeModel),
    ];
    permissions.extend(reads);
    let policy = PermissionTablePolicy::new(PermissionTableConfig {
        version: "select-policy-v1".into(),
        assignments: vec![
            PermissionAssignment {
                principal: principal(),
                scope: PermissionScope::Service,
                permissions: vec![permission(
                    SecurityAction::WorkspaceCreate,
                    ResourceSelector::Service,
                )],
            },
            PermissionAssignment {
                principal: principal(),
                scope: PermissionScope::DeploymentLocalAllWorkspaces,
                permissions,
            },
        ],
    })
    .unwrap();
    ServiceSecurityConfig::secured()
        .with_authenticator(Arc::new(PrincipalAuthenticator(principal())))
        .with_policy(Arc::new(policy))
}

/// Read on model A (`User`) and on the links out of it, and no read on model
/// B: the node model `Post` and the link `Liked`.
fn reads_of_a_only() -> Vec<Permission> {
    vec![
        permission(
            SecurityAction::NodeRead,
            ResourceSelector::NodeModel("User".into()),
        ),
        permission(
            SecurityAction::EdgeRead,
            ResourceSelector::EdgeModel("Follows".into()),
        ),
        permission(
            SecurityAction::EdgeRead,
            ResourceSelector::EdgeModel("Authored".into()),
        ),
        permission(SecurityAction::Traverse, ResourceSelector::OperationFamily),
    ]
}

/// `User -Follows-> User`, `User -Liked-> User` and `User -Authored-> Post`,
/// with one record of each.
async fn define_permission_graph(client: &mut RawClient, handle: &proto::WorkspaceHandle) {
    for request in [
        define_node("User", "name"),
        define_node("Post", "title"),
        define_edge("Follows", "User", "User"),
        define_edge("Liked", "User", "User"),
        define_edge("Authored", "User", "Post"),
    ] {
        execute(client, handle, request).await.unwrap();
    }
    let node = |model: &str, field: &str, value: &str| {
        proto::runtime_request::Request::CreateNode(proto::NodeCreateRequest {
            model: model.into(),
            props: Some(string_props(field, value)),
        })
    };
    let ada = created_id(
        execute(client, handle, node("User", "name", "Ada"))
            .await
            .unwrap(),
    );
    let grace = created_id(
        execute(client, handle, node("User", "name", "Grace"))
            .await
            .unwrap(),
    );
    let post = created_id(
        execute(client, handle, node("Post", "title", "Secret"))
            .await
            .unwrap(),
    );
    for (model, to) in [("Follows", grace), ("Liked", grace), ("Authored", post)] {
        execute(
            client,
            handle,
            proto::runtime_request::Request::CreateEdge(proto::EdgeCreateRequest {
                model: model.into(),
                from: ada,
                to,
                props: None,
            }),
        )
        .await
        .unwrap();
    }
}

/// The find over the same root and steps as a select.
fn find_like(select: &proto::SelectRequest) -> proto::NodeFindRequest {
    proto::NodeFindRequest {
        model: select.model.clone(),
        traversals: select
            .steps
            .iter()
            .map(|step| proto::TraversalStep {
                direction: step.direction,
                edge_model: step.edge_model.clone(),
                end_model: step.end_model.clone(),
            })
            .collect(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_select_is_refused_every_model_its_principal_may_not_read() {
    let (endpoint, shutdown, server) =
        start_service(None, secured_with_reads(reads_of_a_only())).await;
    let mut client = RawClient::connect(endpoint).await.unwrap();
    let handle = create_workspace(&mut client).await;
    define_permission_graph(&mut client, &handle).await;

    // What the principal may read, it may select: model A and its links.
    let allowed = select(
        "User",
        vec![step("Follows", "User")],
        vec![
            column("root", Some("name")),
            column("end", None),
            column("edge", None),
        ],
    );
    let rows = run_select(&mut client, &handle, allowed.clone())
        .await
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 1);
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::FindNodes(find_like(&allowed)),
    )
    .await
    .unwrap();

    let with_order = |mut request: proto::SelectRequest, order| {
        request.order = vec![order];
        request
    };
    let with_alias = |mut request: proto::SelectRequest, alias: &str| {
        request.steps[0].end_alias = Some(alias.into());
        request
    };
    let refused: Vec<(&str, proto::SelectRequest)> = vec![
        (
            "the root is model B",
            select("Post", vec![], vec![column("root", Some("title"))]),
        ),
        (
            "a step follows a link the principal may not read",
            select(
                "User",
                vec![step("Liked", "User")],
                vec![column("root", Some("name"))],
            ),
        ),
        (
            "a step ends at model B, which no column returns",
            select(
                "User",
                vec![step("Authored", "Post")],
                vec![column("root", Some("name"))],
            ),
        ),
        (
            "a column returns a field of model B",
            select(
                "User",
                vec![step("Authored", "Post")],
                vec![column("end", Some("title"))],
            ),
        ),
        (
            "a column returns whole nodes of model B, by an alias",
            with_alias(
                select(
                    "User",
                    vec![step("Authored", "Post")],
                    vec![column("p", None)],
                ),
                "p",
            ),
        ),
        (
            "a column returns the id of model B",
            select(
                "User",
                vec![step("Authored", "Post")],
                vec![column("end1", Some("id"))],
            ),
        ),
        (
            "an order term reads a field of model B that is not a column",
            with_order(
                select(
                    "User",
                    vec![step("Authored", "Post")],
                    vec![column("root", Some("name"))],
                ),
                order_by_field("end", "title"),
            ),
        ),
        (
            "an order term reads a field of a link the principal may not read",
            with_order(
                select(
                    "User",
                    vec![step("Liked", "User")],
                    vec![column("root", Some("name"))],
                ),
                order_by_field("edge", "note"),
            ),
        ),
        (
            "model B is reached at the second step",
            select(
                "User",
                vec![step("Follows", "User"), step("Authored", "Post")],
                vec![column("end1", Some("name"))],
            ),
        ),
        (
            // The answer must not say whether a model exists.
            "a model that does not exist",
            select("Ghost", vec![], vec![column("root", None)]),
        ),
    ];
    for (what, request) in refused {
        let denied = run_select(&mut client, &handle, request.clone())
            .await
            .expect_err(what);
        assert_eq!(denied.code(), Code::PermissionDenied, "{what}: {denied}");
        assert!(
            !denied.message().contains("Secret"),
            "{what}: the refusal holds data"
        );
        // A select is never allowed where the find over the same root and
        // steps is refused, and the other way round.
        let find = execute(
            &mut client,
            &handle,
            proto::runtime_request::Request::FindNodes(find_like(&request)),
        )
        .await
        .expect_err(what);
        assert_eq!(find.code(), Code::PermissionDenied, "{what} (as a find)");
    }

    stop(shutdown, server).await;
}

#[tokio::test]
async fn a_select_with_steps_needs_the_traverse_permission_a_find_needs() {
    let mut reads = reads_of_a_only();
    reads.retain(|grant| grant.action != SecurityAction::Traverse);
    let (endpoint, shutdown, server) = start_service(None, secured_with_reads(reads)).await;
    let mut client = RawClient::connect(endpoint).await.unwrap();
    let handle = create_workspace(&mut client).await;
    define_permission_graph(&mut client, &handle).await;

    // No steps: read on the root model is enough.
    let flat = select("User", vec![], vec![column("root", Some("name"))]);
    assert_eq!(
        run_select(&mut client, &handle, flat)
            .await
            .unwrap()
            .rows
            .len(),
        2
    );

    let stepped = select(
        "User",
        vec![step("Follows", "User")],
        vec![column("root", Some("name"))],
    );
    let find = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::FindNodes(find_like(&stepped)),
    )
    .await
    .unwrap_err();
    assert_eq!(find.code(), Code::PermissionDenied);
    let denied = run_select(&mut client, &handle, stepped).await.unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);

    stop(shutdown, server).await;
}

#[tokio::test]
async fn secured_select_requires_every_step_to_name_its_link() {
    let security = ServiceSecurityConfig::secured()
        .with_authenticator(Arc::new(PrincipalAuthenticator(principal())))
        .with_policy(Arc::new(AllowPolicy));
    let (endpoint, shutdown, server) = start_service(None, security).await;
    let mut client = RawClient::connect(endpoint).await.unwrap();
    let handle = create_workspace(&mut client).await;

    let mut implicit = select(
        "User",
        vec![step("Follows", "User"), step("Authored", "Post")],
        vec![column("root", None)],
    );
    implicit.steps[1].edge_model = None;
    let refused = run_select(&mut client, &handle, implicit)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Code::InvalidArgument);
    assert_eq!(refused.message(), "secured traversal requires edge_model");

    stop(shutdown, server).await;
}

#[tokio::test]
async fn select_is_audited_as_the_read_it_is() {
    let audit = BoundedSecurityAuditSink::default_local();
    let security = secured_with_reads(reads_of_a_only()).with_audit_sink(Arc::new(audit.clone()));
    let (endpoint, shutdown, server) = start_service(None, security).await;
    let mut client = RawClient::connect(endpoint).await.unwrap();
    let handle = create_workspace(&mut client).await;
    define_permission_graph(&mut client, &handle).await;

    let last_request = |audit: &BoundedSecurityAuditSink| {
        let events = audit.retained_events();
        let request_id = events.iter().map(|event| event.request_id).max().unwrap();
        events
            .into_iter()
            .filter(|event| event.request_id == request_id)
            .collect::<Vec<_>>()
    };
    let operations = |event: &grm_service_api::SecurityAuditEvent| {
        event
            .operations
            .iter()
            .map(|operation| {
                (
                    operation.action,
                    operation.resource_kind,
                    operation.model.clone(),
                )
            })
            .collect::<Vec<_>>()
    };

    run_select(
        &mut client,
        &handle,
        select(
            "User",
            vec![step("Follows", "User")],
            vec![column("end", Some("name"))],
        ),
    )
    .await
    .unwrap();
    let allowed = last_request(&audit);
    assert_eq!(
        allowed.iter().map(|event| event.stage).collect::<Vec<_>>(),
        vec![
            SecurityAuditStage::Attempt,
            SecurityAuditStage::Authentication,
            SecurityAuditStage::Authorization,
            SecurityAuditStage::Admission,
            SecurityAuditStage::Runtime,
            SecurityAuditStage::Durability,
            SecurityAuditStage::Delivery,
        ]
    );
    let authorization = allowed
        .iter()
        .find(|event| event.stage == SecurityAuditStage::Authorization)
        .unwrap();
    assert_eq!(authorization.decision, SecurityAuditDecision::Allow);
    assert_eq!(
        authorization
            .authenticated_principal
            .as_ref()
            .unwrap()
            .subject,
        "reader"
    );
    assert_eq!(
        operations(authorization),
        vec![
            (
                SecurityAction::NodeRead,
                SecurityResourceKind::NodeModel,
                Some("User".to_string())
            ),
            (
                SecurityAction::Traverse,
                SecurityResourceKind::OperationFamily,
                None
            ),
            (
                SecurityAction::EdgeRead,
                SecurityResourceKind::EdgeModel,
                Some("Follows".to_string())
            ),
            (
                SecurityAction::NodeRead,
                SecurityResourceKind::NodeModel,
                Some("User".to_string())
            ),
        ]
    );
    let runtime = allowed
        .iter()
        .find(|event| event.stage == SecurityAuditStage::Runtime)
        .unwrap();
    assert_eq!(
        runtime.runtime_outcome,
        SecurityAuditRuntimeOutcome::Succeeded
    );

    // A refused select is recorded as a denial, with what it asked to read,
    // and never reaches the runtime.
    run_select(
        &mut client,
        &handle,
        select(
            "User",
            vec![step("Authored", "Post")],
            vec![column("end", Some("title"))],
        ),
    )
    .await
    .unwrap_err();
    let denied = last_request(&audit);
    let authorization = denied
        .iter()
        .find(|event| event.stage == SecurityAuditStage::Authorization)
        .unwrap();
    assert_eq!(authorization.decision, SecurityAuditDecision::Deny);
    assert!(operations(authorization).contains(&(
        SecurityAction::NodeRead,
        SecurityResourceKind::NodeModel,
        Some("Post".to_string())
    )));
    assert!(
        denied
            .iter()
            .all(|event| event.stage != SecurityAuditStage::Runtime)
    );
    // No audit record holds a value from the graph.
    let text = format!("{:?}", audit.retained_events());
    assert!(!text.contains("Secret") && !text.contains("Ada"));

    stop(shutdown, server).await;
}

// ---------------------------------------------------------------------------
// The bound on the paths a select may match.

/// A service whose selects may match at most `max_select_paths` paths, loaded
/// with the small graph: two users, two posts and three `Authored` links.
async fn bounded_client(
    root: &std::path::Path,
    max_select_paths: usize,
    audit: &BoundedSecurityAuditSink,
) -> (GrpcWorkspaceClient, Shutdown, ServerTask) {
    let security = ServiceSecurityConfig::anonymous_local()
        .with_max_select_paths(max_select_paths)
        .with_audit_sink(Arc::new(audit.clone()));
    assert_eq!(security.max_select_paths(), max_select_paths);
    let (endpoint, shutdown, server) = start_service(Some(root), security).await;
    let mut client = GrpcWorkspaceClient::connect(&endpoint, "select", GrpcWorkspaceMode::Create)
        .await
        .unwrap();
    load_service(&mut client).await;
    (client, shutdown, server)
}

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

#[tokio::test]
async fn every_profile_starts_with_the_default_select_path_bound() {
    for security in [
        ServiceSecurityConfig::anonymous_local(),
        ServiceSecurityConfig::docker_local_insecure(),
        ServiceSecurityConfig::secured(),
    ] {
        assert_eq!(
            security.max_select_paths(),
            grm_rs::DEFAULT_MAX_SELECT_PATHS
        );
    }
}

#[tokio::test]
async fn a_select_at_the_services_bound_answers_as_the_engine_does() {
    let root = tempfile::tempdir().unwrap();
    let audit = BoundedSecurityAuditSink::default_local();
    // The select matches exactly three paths.
    let (mut client, shutdown, server) = bounded_client(root.path(), 3, &audit).await;

    let mut engine = local_engine().await;
    engine.set_max_select_paths(usize::MAX);
    let expected = engine.select(authored_select()).await.unwrap();
    assert_eq!(expected.rows.len(), 3);
    assert_eq!(client.select(authored_select()).await.unwrap(), expected);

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
async fn a_select_over_the_services_bound_is_refused_as_resource_exhausted_and_audited() {
    let root = tempfile::tempdir().unwrap();
    let audit = BoundedSecurityAuditSink::default_local();
    // One fewer than the three paths the select matches.
    let (mut client, shutdown, server) = bounded_client(root.path(), 2, &audit).await;

    let refused = status(client.select(authored_select()).await.unwrap_err());
    assert_eq!(refused.code(), Code::ResourceExhausted, "{refused}");
    assert_eq!(
        refused.message(),
        "limit exceeded: this select matches too many paths: more than 2 paths reach 'Post' at \
         step 1, and max_select_paths is 2. No rows are returned, because part of a result is \
         not the result. To narrow the select, give the root an id or a filter, or filter a \
         step's edge or end; offset and limit do not reduce it, because every path is matched \
         before the rows are sorted or made distinct. Otherwise raise max_select_paths."
    );

    // The refusal is on the audit record as the read it was, stopped in the
    // runtime by a limit, and nothing follows it.
    let events = last_request_events(&audit);
    assert_eq!(
        events.iter().map(|event| event.stage).collect::<Vec<_>>(),
        vec![
            SecurityAuditStage::Attempt,
            SecurityAuditStage::Authentication,
            SecurityAuditStage::Authorization,
            SecurityAuditStage::Admission,
            SecurityAuditStage::Runtime,
        ]
    );
    let runtime = events.last().unwrap();
    assert_eq!(runtime.decision, SecurityAuditDecision::Error);
    assert_eq!(
        runtime.reason,
        grm_service_api::SecurityAuditReason::LimitExceeded
    );
    assert_eq!(runtime.runtime_outcome, SecurityAuditRuntimeOutcome::Failed);
    assert!(
        runtime
            .operations
            .iter()
            .any(|operation| operation.action == SecurityAction::NodeRead
                && operation.model.as_deref() == Some("Post"))
    );
    // No audit record holds a value from the graph.
    let text = format!("{:?}", audit.retained_events());
    assert!(!text.contains("Ada") && !text.contains("Engines"));

    // The bound is the service's on every request: the same select narrowed
    // to two paths is answered, and so is one that stops at its limit.
    let ada = SelectRequest {
        predicates: vec![PropertyPredicate {
            field: "name".into(),
            op: PredicateOp::Eq,
            value: json!("Ada"),
        }],
        ..authored_select()
    };
    assert_eq!(client.select(ada).await.unwrap().rows.len(), 2);
    let first_two = SelectRequest {
        order: vec![],
        limit: Some(2),
        ..authored_select()
    };
    assert_eq!(client.select(first_two).await.unwrap().rows.len(), 2);
    // Another failure, of another kind, is still the runtime failure it was.
    let unknown = status(
        client
            .select(SelectRequest {
                columns: vec![SelectColumn::field("end", "nope")],
                ..authored_select()
            })
            .await
            .unwrap_err(),
    );
    assert_eq!(unknown.code(), Code::InvalidArgument);
    let events = last_request_events(&audit);
    assert_eq!(
        events.last().unwrap().reason,
        grm_service_api::SecurityAuditReason::RuntimeFailed
    );

    // A find is not bounded: both posts come back over three paths.
    let posts = client
        .find_nodes(grm_rs::NodeFindRequest {
            model: "User".into(),
            traversals: vec![grm_rs::TraversalStepRequest {
                direction: grm_rs::TraversalDirection::Out,
                edge_model: Some("Authored".into()),
                end_model: "Post".into(),
            }],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(posts.nodes.len(), 2);

    stop(shutdown, server).await;
}

// ---------------------------------------------------------------------------
// A service that does not know the request.

/// A `RuntimeRequest` whose only arm has a field number this service's
/// contract does not have. It is to this service what `select` (arm 22) is to
/// a service built before select existed.
#[derive(Clone, PartialEq, prost::Message)]
struct LaterRuntimeRequest {
    #[prost(message, optional, tag = "2047")]
    later: Option<proto::SummaryRequest>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct LaterWorkspaceRuntimeRequest {
    #[prost(message, optional, tag = "1")]
    handle: Option<proto::WorkspaceHandle>,
    #[prost(message, optional, tag = "2")]
    request: Option<LaterRuntimeRequest>,
}

#[tokio::test]
async fn a_service_that_does_not_know_a_request_arm_refuses_it_as_malformed() {
    let audit = BoundedSecurityAuditSink::default_local();
    let security =
        ServiceSecurityConfig::anonymous_local().with_audit_sink(Arc::new(audit.clone()));
    let (endpoint, shutdown, server) = start_service(None, security).await;
    let mut client = RawClient::connect(endpoint.clone()).await.unwrap();
    let handle = create_workspace(&mut client).await;

    let channel = Channel::from_shared(endpoint)
        .unwrap()
        .connect()
        .await
        .unwrap();
    let mut grpc = tonic::client::Grpc::new(channel);
    grpc.ready().await.unwrap();
    let codec: tonic::codec::ProstCodec<
        LaterWorkspaceRuntimeRequest,
        proto::WorkspaceRuntimeResponse,
    > = tonic::codec::ProstCodec::default();
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        grpc.unary(
            Request::new(LaterWorkspaceRuntimeRequest {
                handle: Some(handle.clone()),
                request: Some(LaterRuntimeRequest {
                    later: Some(proto::SummaryRequest {}),
                }),
            }),
            tonic::codegen::http::uri::PathAndQuery::from_static(
                "/grm.service.v1.GrmService/ExecuteWorkspace",
            ),
            codec,
        ),
    )
    .await
    .expect("the service answers, it does not hang");

    // An answer, an error, and one that says the request was not understood:
    // never rows. The Rust client's `select` reads exactly this status as
    // "the service does not support select".
    let refused = answer.unwrap_err();
    assert_eq!(refused.code(), Code::InvalidArgument);
    assert_eq!(
        refused.message(),
        "constraint violation: missing required protobuf field 'RuntimeRequest.request'"
    );
    assert!(audit.retained_events().iter().any(|event| {
        event.stage == SecurityAuditStage::Admission
            && event.decision == SecurityAuditDecision::Error
    }));

    // The workspace is untouched and still answers.
    let summary = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::Summary(proto::SummaryRequest {}),
    )
    .await
    .unwrap();
    assert!(summary.durable_operations.is_empty());

    stop(shutdown, server).await;
}

#[test]
fn rust_client_refuses_a_select_response_it_cannot_hold() {
    // A newer service may one day return a kind of cell this client does not
    // know. It decodes with no kind set, and must not be read as null.
    let response = |cell: proto::SelectCell| proto::SelectResponse {
        columns: vec![proto::SelectColumnInfo {
            name: "c".into(),
            kind: Some(proto::select_column_info::Kind::ValueType(
                proto::FieldValueType::Int as i32,
            )),
        }],
        rows: vec![proto::SelectRow { cells: vec![cell] }],
    };
    let null = grm_service_api::select_response_from_proto(response(proto::SelectCell {
        kind: Some(proto::select_cell::Kind::Null(proto::SelectNull {})),
    }))
    .unwrap();
    assert_eq!(null.rows, vec![vec![SelectCell::Null]]);

    let unknown =
        grm_service_api::select_response_from_proto(response(proto::SelectCell { kind: None }))
            .unwrap_err();
    assert!(
        matches!(&unknown, GrpcWorkspaceClientError::Runtime(GrmError::Constraint(message))
            if message.contains("a kind this client does not know")),
        "{unknown}"
    );

    // A row that is not as wide as the columns is refused too.
    let mut ragged = response(proto::SelectCell {
        kind: Some(proto::select_cell::Kind::Null(proto::SelectNull {})),
    });
    ragged.rows[0].cells.clear();
    assert!(grm_service_api::select_response_from_proto(ragged).is_err());
}
