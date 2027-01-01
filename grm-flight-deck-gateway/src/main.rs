use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    future::Future,
    net::SocketAddr,
    sync::Arc,
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderValue, Method, StatusCode, header::CONTENT_TYPE},
    routing::{get, post},
};
use grm_rs::{
    EdgeFindRequest, ExplainRequest, NodeFindRequest, ProfileRequest, QueryRequest, QueryTerm,
    RuntimeField, RuntimeSchemaListResponse, RuntimeValueType, SchemaModels, SelectArguments,
    SelectCell, SelectColumnInfo, SelectRequest, StoredNode, StoredRel, TraversalDirection,
    TraversalReturn, TraversalStepRequest,
    runtime::{SessionCommand, parse_command_line, unknown_model_error},
};
use grm_service_api::{
    DurabilityFormat, GrpcClientTlsOptions, GrpcWorkspaceClient, GrpcWorkspaceClientError,
    GrpcWorkspaceMode, grpc_security_audit_status, grpc_security_status, proto,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tower_http::cors::{AllowOrigin, CorsLayer};

const DEFAULT_MODEL_LIMIT: usize = 5_000;
// Browser-facing JSON responses are for inspection, not bulk export. Keep the
// cap high enough for real workspace browsing while avoiding accidental 100k
// row graph renders through the local UI gateway.
const MAX_MODEL_LIMIT: usize = 25_000;
// The rows a select returns to the browser: the same defaults and cap as the
// records of one model. The paths a select may match are bounded by the
// service, not here.
const DEFAULT_SELECT_ROW_LIMIT: usize = DEFAULT_MODEL_LIMIT;
const MAX_SELECT_ROW_LIMIT: usize = MAX_MODEL_LIMIT;
const MAX_QUERY_OFFSET: usize = 100_000;
// A focus fetch walks outwards from one record. Both bounds are fixed here, not
// by the caller: the walk makes service calls per record it expands, so depth
// and the record cap are what keep one request small.
const DEFAULT_FOCUS_DEPTH: usize = 2;
const MAX_FOCUS_DEPTH: usize = 3;
const DEFAULT_FOCUS_RECORD_CAP: usize = 500;
const MAX_FOCUS_RECORD_CAP: usize = 2_000;
// Most links read for one relationship model across one level of a focus.
const MAX_FOCUS_LEVEL_LINKS: usize = 8_000;
const DEFAULT_FLIGHT_DECK_ALLOWED_ORIGINS: &str =
    "http://127.0.0.1:8081,http://localhost:8081,http://127.0.0.1:3001,http://localhost:3001";

#[derive(Clone)]
struct AppState {
    grpc_endpoint: Arc<str>,
}

#[derive(Deserialize)]
struct SnapshotQuery {
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct FocusQuery {
    model: String,
    /// Text as it arrived; parsed here so a bad id gets a plain message.
    id: String,
    depth: Option<usize>,
    cap: Option<usize>,
    incoming: Option<bool>,
}

/// One focus fetch, with its bounds already applied.
#[derive(Debug, Clone)]
struct FocusRequest {
    model: String,
    id: i64,
    depth: usize,
    record_cap: usize,
    incoming: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckFocusResponse {
    workspace: String,
    root: FlightDeckFocusRoot,
    /// Links walked out from the root, after clamping to `max_depth`.
    depth: usize,
    max_depth: usize,
    /// Most records one response holds, after clamping.
    record_cap: usize,
    /// Whether links arriving at each walked record were read as well as links
    /// leaving it. A record such a link comes from is shown, never walked from.
    incoming: bool,
    /// True when the record cap stopped the walk: the result is then incomplete.
    truncated: bool,
    /// Distance from the root at which the cap stopped the walk.
    truncated_at_depth: Option<usize>,
    /// Records within the depth whose links were not all read before the cap.
    unexpanded_records: usize,
    omitted_edges: usize,
    partial_reason: Option<String>,
    /// Service requests this fetch made, the workspace open and close excluded.
    service_calls: usize,
    /// Record id -> links from the root.
    depths: BTreeMap<String, usize>,
    result: FlightDeckSnapshot,
}

#[derive(Debug, Clone, Serialize)]
struct FlightDeckFocusRoot {
    id: String,
    model: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckVisualProjection {
    workspace: String,
    provenance: FlightDeckVisualProjectionProvenance,
    node_models: Vec<FlightDeckNodeProjection>,
    edge_models: Vec<FlightDeckEdgeProjection>,
    schema_layout: FlightDeckLayoutProjection,
    data_layout: FlightDeckLayoutProjection,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct FlightDeckVisualProjectionProvenance {
    source: String,
    generated_from: String,
    advisory: bool,
    model_limit: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct FlightDeckNodeProjection {
    model: String,
    label: String,
    glyph: String,
    color_token: String,
    group: String,
    id_field: String,
    detail_fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct FlightDeckEdgeProjection {
    model: String,
    label: String,
    style_token: String,
    direction_emphasis: String,
    group: String,
    from_model: String,
    to_model: String,
    detail_fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct FlightDeckLayoutProjection {
    layout_token: String,
    group_by: String,
    rank_by: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckSnapshot {
    workspace: String,
    summary: FlightDeckWorkspaceSummary,
    node_models: Vec<String>,
    edge_models: Vec<String>,
    schema_node_models: Vec<FlightDeckSchemaNodeModel>,
    schema_edge_models: Vec<FlightDeckSchemaEdgeModel>,
    schema_edges: Vec<FlightDeckSchemaEdge>,
    nodes: Vec<FlightDeckNode>,
    edges: Vec<FlightDeckEdge>,
    model_limit: usize,
    omitted_edges: usize,
    partial_reason: Option<String>,
}

/// What a workspace holds, without any of its records: the schema and the
/// aggregate counts. It is what the Summary page is built from.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckWorkspaceOverview {
    workspace: String,
    backend: String,
    full_workspace: FlightDeckWorkspaceTotals,
    node_models: Vec<String>,
    edge_models: Vec<String>,
    schema_node_models: Vec<FlightDeckSchemaNodeModel>,
    schema_edge_models: Vec<FlightDeckSchemaEdgeModel>,
    schema_edges: Vec<FlightDeckSchemaEdge>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckWorkspaceSummary {
    workspace: String,
    backend: String,
    full_workspace: FlightDeckWorkspaceTotals,
    loaded_snapshot: FlightDeckSnapshotTotals,
    completeness: FlightDeckSnapshotCompleteness,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckWorkspaceTotals {
    node_count: u64,
    edge_count: u64,
    node_model_count: u64,
    edge_model_count: u64,
    node_counts: BTreeMap<String, u64>,
    edge_counts: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckSnapshotTotals {
    node_count: usize,
    edge_count: usize,
    node_counts: BTreeMap<String, usize>,
    edge_counts: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckSnapshotCompleteness {
    model_limit: usize,
    truncated_node_models: Vec<String>,
    truncated_edge_models: Vec<String>,
    omitted_edges: usize,
    complete: bool,
    reason: Option<String>,
}

struct FlightDeckSummaryInput {
    scope: FlightDeckSummaryScope,
    loaded_node_counts: BTreeMap<String, usize>,
    loaded_edge_counts: BTreeMap<String, usize>,
    loaded_node_count: usize,
    loaded_edge_count: usize,
    model_limit: usize,
    omitted_edges: usize,
}

enum FlightDeckSummaryScope {
    WorkspaceSnapshot {
        fetched_edge_counts: BTreeMap<String, usize>,
    },
    QueryResult {
        truncated_node_models: Vec<String>,
        truncated_edge_models: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize)]
struct FlightDeckNode {
    id: String,
    model: String,
    label: String,
    props: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
struct FlightDeckEdge {
    id: String,
    model: String,
    from: String,
    to: String,
    props: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckSchemaEdge {
    model: String,
    from_model: String,
    to_model: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckSchemaField {
    name: String,
    value_type: String,
    required: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckSchemaNodeModel {
    name: String,
    id_field: String,
    fields: Vec<FlightDeckSchemaField>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckSchemaEdgeModel {
    name: String,
    from_model: String,
    to_model: String,
    id_field: String,
    fields: Vec<FlightDeckSchemaField>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckQueryRequest {
    command: String,
    limit: Option<usize>,
}

/// A select the gateway will run: the typed request, with its row limit
/// already bounded.
#[derive(Debug, Clone)]
struct BoundedSelect {
    request: SelectRequest,
    row_limit: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckSelectResponse {
    workspace: String,
    query_shape: &'static str,
    /// Each column's `name`, its `kind` (`node`, `edge` or `value`) and the
    /// `model` or `type` it holds.
    columns: Vec<Value>,
    /// One list of cells per row, in column order. A value is the value as
    /// it stands inside a record, a whole node or edge is the record as the
    /// other endpoints return it with a `kind`, and a field the record does
    /// not hold is `null`.
    rows: Vec<Vec<Value>>,
    row_limit: usize,
    offset: usize,
    /// Whether the select has more rows than `row_limit`.
    truncated: bool,
    partial_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckQueryResponse {
    workspace: String,
    command: String,
    kind: FlightDeckQueryKind,
    query_shape: String,
    result: FlightDeckSnapshot,
    evidence: FlightDeckQueryEvidence,
    partial_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum FlightDeckQueryKind {
    Query,
    Explain,
    Profile,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlightDeckQueryEvidence {
    provenance: String,
    label: String,
    plan_kind: Option<String>,
    steps: Vec<String>,
    indexes: Vec<String>,
    row_count: Option<u64>,
    elapsed_micros: Option<u64>,
    unsupported_reason: Option<String>,
}

#[derive(Debug, Clone)]
enum FlightDeckQueryPlan {
    NodeFind(NodeFindRequest),
    EdgeFind(EdgeFindRequest),
}

#[derive(Debug, Clone)]
struct ParsedFlightDeckQuery {
    command: String,
    kind: FlightDeckQueryKind,
    plan: FlightDeckQueryPlan,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct FlightDeckSecurityStatus {
    security_profile: String,
    identity_status: String,
    principal: Option<FlightDeckPrincipal>,
    authentication_method: Option<String>,
    policy_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct FlightDeckPrincipal {
    issuer: String,
    subject: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct FlightDeckSecurityAuditStatus {
    security_profile: String,
    audit_mode: String,
    sink_health: String,
    mandatory_audit_available: bool,
    retained_event_count: u64,
    recent_event_count: u64,
    retention_max_events: u64,
    retention_max_bytes: u64,
    retention_max_age_seconds: u64,
    future_dated_record_count: u64,
    last_recovery_status_code: Option<String>,
    recent_events: Vec<FlightDeckSecurityAuditEvent>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct FlightDeckSecurityAuditEvent {
    timestamp: Option<String>,
    request_id: u64,
    service_sequence: u64,
    stage: String,
    decision: String,
    reason_code: Option<String>,
    principal: Option<FlightDeckPrincipal>,
    authentication_method: Option<String>,
    policy_version: Option<String>,
    operation_family: Option<String>,
    workspace: Option<String>,
    runtime_outcome: String,
    durability_outcome: String,
    delivery_outcome: String,
}

async fn snapshot(
    State(state): State<AppState>,
    Path(workspace): Path<String>,
    Query(query): Query<SnapshotQuery>,
) -> Result<Json<FlightDeckSnapshot>, (StatusCode, String)> {
    let limit = query
        .limit
        .unwrap_or(DEFAULT_MODEL_LIMIT)
        .clamp(1, MAX_MODEL_LIMIT);
    load_snapshot(state.grpc_endpoint.to_string(), workspace, limit)
        .await
        .map(Json)
        .map_err(|error| redacted_gateway_error("snapshot", &error))
}

/// The schema and the aggregate counts of a workspace. No record is read: the
/// service is asked for its schema list and its typed summary, nothing else.
async fn workspace_overview(
    State(state): State<AppState>,
    Path(workspace): Path<String>,
) -> Result<Json<FlightDeckWorkspaceOverview>, (StatusCode, String)> {
    load_workspace_overview(state.grpc_endpoint.to_string(), workspace)
        .await
        .map(Json)
        .map_err(|error| redacted_gateway_error("workspace summary", &error))
}

async fn visual_projection(
    State(state): State<AppState>,
    Path(workspace): Path<String>,
    Query(query): Query<SnapshotQuery>,
) -> Result<Json<FlightDeckVisualProjection>, (StatusCode, String)> {
    let limit = query
        .limit
        .unwrap_or(DEFAULT_MODEL_LIMIT)
        .clamp(1, MAX_MODEL_LIMIT);
    load_visual_projection(state.grpc_endpoint.to_string(), workspace, limit)
        .await
        .map(Json)
        .map_err(|error| redacted_gateway_error("visual projection", &error))
}

async fn security_status(
    State(state): State<AppState>,
) -> Result<Json<FlightDeckSecurityStatus>, (StatusCode, String)> {
    load_security_status(state.grpc_endpoint.to_string())
        .await
        .map(Json)
        .map_err(|error| redacted_gateway_error("security status", &error))
}

async fn security_audit_status(
    State(state): State<AppState>,
) -> Result<Json<FlightDeckSecurityAuditStatus>, (StatusCode, String)> {
    load_security_audit_status(state.grpc_endpoint.to_string())
        .await
        .map(Json)
        .map_err(|error| redacted_gateway_error("security audit status", &error))
}

async fn query_command(
    State(state): State<AppState>,
    Path(workspace): Path<String>,
    Json(request): Json<FlightDeckQueryRequest>,
) -> Result<Json<FlightDeckQueryResponse>, (StatusCode, String)> {
    let limit = request
        .limit
        .unwrap_or(DEFAULT_MODEL_LIMIT)
        .clamp(1, MAX_MODEL_LIMIT);
    let parsed = parse_read_only_query_command(&request.command, limit)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;

    load_query_command(state.grpc_endpoint.to_string(), workspace, parsed)
        .await
        .map(Json)
        .map_err(|error| match error {
            // The command is at fault, not the service, and the message holds
            // only what the command and the schema say.
            QueryLoadError::FilterValue(message) => (StatusCode::BAD_REQUEST, message),
            error => redacted_gateway_error("query", &error),
        })
}

async fn select_rows(
    State(state): State<AppState>,
    Path(workspace): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<FlightDeckSelectResponse>, (StatusCode, String)> {
    let select = bounded_select(body).map_err(|message| (StatusCode::BAD_REQUEST, message))?;

    load_select(state.grpc_endpoint.to_string(), workspace, select)
        .await
        .map(Json)
        .map_err(|error| match error {
            // The select is at fault, not the service, and the message holds
            // only what the select and the schema say.
            SelectLoadError::Refused(message) => (StatusCode::BAD_REQUEST, message),
            // A bound on the select's work was reached. The message names the
            // bound and how to narrow the select, and there are no rows.
            SelectLoadError::OverBound(message) => (StatusCode::UNPROCESSABLE_ENTITY, message),
            error => redacted_gateway_error("select", &error),
        })
}

async fn focus(
    State(state): State<AppState>,
    Path(workspace): Path<String>,
    Query(query): Query<FocusQuery>,
) -> Result<Json<FlightDeckFocusResponse>, (StatusCode, String)> {
    let request =
        bounded_focus_request(query).map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    load_focus(state.grpc_endpoint.to_string(), workspace, request)
        .await
        .map(Json)
        .map_err(|error| match error {
            // The request is at fault, not the service, and these messages hold
            // only what the request and the schema say.
            FocusLoadError::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            FocusLoadError::NotFound(message) => (StatusCode::NOT_FOUND, message),
            error => redacted_gateway_error("focus", &error),
        })
}

/// Applies the focus bounds: depth within 1..=MAX_FOCUS_DEPTH and the record
/// cap within 1..=MAX_FOCUS_RECORD_CAP, as the snapshot limit is clamped.
fn bounded_focus_request(query: FocusQuery) -> Result<FocusRequest, String> {
    let model = query.model.trim();
    if model.is_empty() {
        return Err("focus needs a node model".into());
    }
    let id = query
        .id
        .trim()
        .parse::<i64>()
        .map_err(|_| "focus id must be a whole number".to_string())?;
    Ok(FocusRequest {
        model: model.into(),
        id,
        depth: query
            .depth
            .unwrap_or(DEFAULT_FOCUS_DEPTH)
            .clamp(1, MAX_FOCUS_DEPTH),
        record_cap: query
            .cap
            .unwrap_or(DEFAULT_FOCUS_RECORD_CAP)
            .clamp(1, MAX_FOCUS_RECORD_CAP),
        incoming: query.incoming.unwrap_or(false),
    })
}

fn redacted_gateway_error(
    operation: &'static str,
    _error: &dyn std::error::Error,
) -> (StatusCode, String) {
    eprintln!("{}", redacted_gateway_log_message(operation));
    (
        StatusCode::BAD_GATEWAY,
        format!("failed to load {operation} from GRM service"),
    )
}

fn redacted_gateway_log_message(operation: &'static str) -> String {
    format!("flight-deck gateway {operation} error: upstream request failed")
}

async fn load_snapshot(
    endpoint: impl Into<String>,
    workspace: impl Into<String>,
    model_limit: usize,
) -> Result<FlightDeckSnapshot, SnapshotLoadError> {
    let endpoint = endpoint.into();
    let workspace = workspace.into();
    let tls = GrpcClientTlsOptions::from_env().map_err(GrpcWorkspaceClientError::TlsConfig)?;
    let mut client = GrpcWorkspaceClient::connect_with_format_and_tls(
        endpoint,
        workspace.clone(),
        GrpcWorkspaceMode::Open,
        DurabilityFormat::Binary,
        tls,
    )
    .await?;

    let snapshot_result = collect_snapshot(&mut client, workspace, model_limit).await;
    close_after_snapshot(snapshot_result, async { client.close().await.map(|_| ()) }).await
}

async fn load_workspace_overview(
    endpoint: impl Into<String>,
    workspace: impl Into<String>,
) -> Result<FlightDeckWorkspaceOverview, SnapshotLoadError> {
    let endpoint = endpoint.into();
    let workspace = workspace.into();
    let tls = GrpcClientTlsOptions::from_env().map_err(GrpcWorkspaceClientError::TlsConfig)?;
    let mut client = GrpcWorkspaceClient::connect_with_format_and_tls(
        endpoint,
        workspace.clone(),
        GrpcWorkspaceMode::Open,
        DurabilityFormat::Binary,
        tls,
    )
    .await?;

    let overview_result = async {
        let schema = client.schema_list().await?;
        let summary = client.summary().await?;
        Ok(workspace_overview_from(workspace, &schema, summary))
    }
    .await;
    close_after_snapshot(overview_result, async { client.close().await.map(|_| ()) }).await
}

/// Puts the schema list and the typed summary together. Pure, so the shape of
/// the answer is tested without a service.
fn workspace_overview_from(
    workspace: String,
    schema: &RuntimeSchemaListResponse,
    summary: grm_rs::RuntimeSummaryResponse,
) -> FlightDeckWorkspaceOverview {
    let count_map = |counts: &[grm_rs::RuntimeModelCount]| {
        counts
            .iter()
            .map(|count| (count.model.clone(), count.count))
            .collect::<BTreeMap<_, _>>()
    };
    FlightDeckWorkspaceOverview {
        workspace,
        backend: summary.backend.clone(),
        full_workspace: FlightDeckWorkspaceTotals {
            node_count: summary.node_count,
            edge_count: summary.edge_count,
            node_model_count: summary.node_model_count,
            edge_model_count: summary.edge_model_count,
            node_counts: count_map(&summary.node_counts),
            edge_counts: count_map(&summary.edge_counts),
        },
        node_models: schema
            .node_models
            .iter()
            .map(|model| model.name.clone())
            .collect(),
        edge_models: schema
            .edge_models
            .iter()
            .map(|model| model.name.clone())
            .collect(),
        schema_node_models: schema
            .node_models
            .iter()
            .map(|model| FlightDeckSchemaNodeModel {
                name: model.name.clone(),
                id_field: model.id_field_name.clone(),
                fields: schema_fields(&model.fields),
            })
            .collect(),
        schema_edge_models: schema
            .edge_models
            .iter()
            .map(|model| FlightDeckSchemaEdgeModel {
                name: model.name.clone(),
                from_model: model.from_model.clone(),
                to_model: model.to_model.clone(),
                id_field: model.id_field_name.clone(),
                fields: schema_fields(&model.fields),
            })
            .collect(),
        schema_edges: schema
            .edge_models
            .iter()
            .map(|model| FlightDeckSchemaEdge {
                model: model.name.clone(),
                from_model: model.from_model.clone(),
                to_model: model.to_model.clone(),
            })
            .collect(),
    }
}

async fn load_visual_projection(
    endpoint: impl Into<String>,
    workspace: impl Into<String>,
    model_limit: usize,
) -> Result<FlightDeckVisualProjection, SnapshotLoadError> {
    let endpoint = endpoint.into();
    let workspace = workspace.into();
    let tls = GrpcClientTlsOptions::from_env().map_err(GrpcWorkspaceClientError::TlsConfig)?;
    let mut client = GrpcWorkspaceClient::connect_with_format_and_tls(
        endpoint,
        workspace.clone(),
        GrpcWorkspaceMode::Open,
        DurabilityFormat::Binary,
        tls,
    )
    .await?;

    let projection_result = async {
        let schema = client.schema_list().await?;
        let schema_node_models = schema
            .node_models
            .iter()
            .map(|model| FlightDeckSchemaNodeModel {
                name: model.name.clone(),
                id_field: model.id_field_name.clone(),
                fields: schema_fields(&model.fields),
            })
            .collect::<Vec<_>>();
        let schema_edge_models = schema
            .edge_models
            .iter()
            .map(|model| FlightDeckSchemaEdgeModel {
                name: model.name.clone(),
                from_model: model.from_model.clone(),
                to_model: model.to_model.clone(),
                id_field: model.id_field_name.clone(),
                fields: schema_fields(&model.fields),
            })
            .collect::<Vec<_>>();
        Ok(default_visual_projection(
            workspace,
            schema_node_models,
            schema_edge_models,
            model_limit,
            "runtime_schema_metadata",
        ))
    }
    .await;
    close_after_snapshot(projection_result, async {
        client.close().await.map(|_| ())
    })
    .await
}

async fn load_security_status(
    endpoint: impl Into<String>,
) -> Result<FlightDeckSecurityStatus, GrpcWorkspaceClientError> {
    let tls = GrpcClientTlsOptions::from_env().map_err(GrpcWorkspaceClientError::TlsConfig)?;
    let status = grpc_security_status(endpoint, tls).await?;
    Ok(flight_deck_security_status(status))
}

async fn load_security_audit_status(
    endpoint: impl Into<String>,
) -> Result<FlightDeckSecurityAuditStatus, GrpcWorkspaceClientError> {
    let tls = GrpcClientTlsOptions::from_env().map_err(GrpcWorkspaceClientError::TlsConfig)?;
    let status = grpc_security_audit_status(endpoint, tls).await?;
    Ok(flight_deck_security_audit_status(status))
}

async fn load_query_command(
    endpoint: impl Into<String>,
    workspace: impl Into<String>,
    parsed: ParsedFlightDeckQuery,
) -> Result<FlightDeckQueryResponse, QueryLoadError> {
    let endpoint = endpoint.into();
    let workspace = workspace.into();
    let tls = GrpcClientTlsOptions::from_env().map_err(GrpcWorkspaceClientError::TlsConfig)?;
    let mut client = GrpcWorkspaceClient::connect_with_format_and_tls(
        endpoint,
        workspace.clone(),
        GrpcWorkspaceMode::Open,
        DurabilityFormat::Binary,
        tls,
    )
    .await?;

    let result = collect_query_result(&mut client, workspace, parsed).await;
    match result {
        Ok(response) => {
            client.close().await.map_err(QueryLoadError::Close)?;
            Ok(response)
        }
        Err(QueryFailure::FilterValue(message)) => {
            // Nothing was asked of the service; the refusal is the answer.
            let _ = client.close().await;
            Err(QueryLoadError::FilterValue(message))
        }
        Err(QueryFailure::Service(primary)) => {
            let close_error = client.close().await.err().map(|error| error.to_string());
            Err(QueryLoadError::Query {
                primary,
                close_error,
            })
        }
    }
}

async fn load_select(
    endpoint: impl Into<String>,
    workspace: impl Into<String>,
    select: BoundedSelect,
) -> Result<FlightDeckSelectResponse, SelectLoadError> {
    let endpoint = endpoint.into();
    let workspace = workspace.into();
    let tls = GrpcClientTlsOptions::from_env().map_err(GrpcWorkspaceClientError::TlsConfig)?;
    let mut client = GrpcWorkspaceClient::connect_with_format_and_tls(
        endpoint,
        workspace.clone(),
        GrpcWorkspaceMode::Open,
        DurabilityFormat::Binary,
        tls,
    )
    .await?;

    match collect_select(&mut client, workspace, select).await {
        Ok(response) => {
            client.close().await.map_err(SelectLoadError::Close)?;
            Ok(response)
        }
        Err(SelectLoadError::Select { primary, .. }) => {
            let close_error = client.close().await.err().map(|error| error.to_string());
            Err(SelectLoadError::Select {
                primary,
                close_error,
            })
        }
        Err(refusal) => {
            // The select itself was refused; that is the answer.
            let _ = client.close().await;
            Err(refusal)
        }
    }
}

/// Runs one select. A filter value given as a plain string is typed from the
/// schema first: the service accepts typed values only, and it is sent the
/// typed request and nothing else.
async fn collect_select(
    client: &mut GrpcWorkspaceClient,
    workspace: String,
    select: BoundedSelect,
) -> Result<FlightDeckSelectResponse, SelectLoadError> {
    let BoundedSelect {
        mut request,
        row_limit,
    } = select;
    let schema = client.schema_list().await?;
    if schema.node_model(&request.model).is_none() {
        return Err(SelectLoadError::Refused(
            unknown_model_error(&request.model).to_string(),
        ));
    }
    request
        .type_text_filters(&schema)
        .map_err(|error| SelectLoadError::Refused(error.to_string()))?;

    // Ask for one row more than will be shown, to say whether there are more.
    let offset = request.offset.unwrap_or(0);
    request.limit = Some(row_limit + 1);
    let mut found = client.select(request).await.map_err(select_failure)?;
    let truncated = found.rows.len() > row_limit;
    found.rows.truncate(row_limit);

    let columns = found
        .columns
        .iter()
        .map(SelectColumnInfo::to_plain_json)
        .collect();
    let rows = found
        .rows
        .into_iter()
        .map(|row| row.into_iter().map(flight_deck_cell).collect())
        .collect();
    let partial_reason = truncated.then(|| {
        format!(
            "the select has more rows than the row limit of {row_limit}; the first {row_limit} \
             from offset {offset} are returned"
        )
    });
    Ok(FlightDeckSelectResponse {
        workspace,
        query_shape: "select",
        columns,
        rows,
        row_limit,
        offset,
        truncated,
        partial_reason,
    })
}

/// What the service said to a select, as the gateway reports it. A select
/// the engine refuses (`INVALID_ARGUMENT`) and a select over a bound on its
/// work (`RESOURCE_EXHAUSTED`) are the caller's to fix, and the engine's
/// message says how; it holds only names and values from the select and the
/// schema. Anything else is an upstream failure and is not passed on.
fn select_failure(error: GrpcWorkspaceClientError) -> SelectLoadError {
    if let GrpcWorkspaceClientError::Status(status) = &error {
        match status.code() {
            tonic::Code::InvalidArgument => {
                return SelectLoadError::Refused(status.message().to_string());
            }
            tonic::Code::ResourceExhausted => {
                return SelectLoadError::OverBound(status.message().to_string());
            }
            _ => {}
        }
    }
    error.into()
}

/// One cell of a select for the browser. A whole node or edge is the record
/// as the snapshot and query endpoints return it, with a `kind` beside it.
fn flight_deck_cell(cell: SelectCell) -> Value {
    fn with_kind(record: impl Serialize, kind: &str) -> Value {
        let mut value = serde_json::to_value(record).unwrap_or(Value::Null);
        if let Value::Object(fields) = &mut value {
            fields.insert("kind".into(), Value::String(kind.into()));
        }
        value
    }
    match cell {
        SelectCell::Node(node) => with_kind(flight_deck_node(node), "node"),
        SelectCell::Edge(edge) => with_kind(flight_deck_edge(edge), "edge"),
        SelectCell::Value(value) => value,
        SelectCell::Null => Value::Null,
    }
}

/// What the select endpoint says to a body it does not take.
const SELECT_BODY_USAGE: &str = "the select endpoint takes the typed select as structured \
     arguments: {\"select\": {...}}, with an optional \"limit\". It takes no command line and \
     no query text";

/// The typed select a request body writes, with its rows bounded: at most
/// `MAX_SELECT_ROW_LIMIT`, and `DEFAULT_SELECT_ROW_LIMIT` when neither the
/// select nor the body gives a limit.
///
/// The body is `{"select": <grm_rs::SelectArguments>}` with an optional
/// `limit`, and nothing else. The endpoint is for programs, which build the
/// request as data, so it takes no command line and no query text: a body
/// with any other key (`command`, `query`, ...) is refused by name.
fn bounded_select(body: Value) -> Result<BoundedSelect, String> {
    let Value::Object(mut body) = body else {
        return Err(SELECT_BODY_USAGE.into());
    };
    if let Some(key) = body
        .keys()
        .find(|key| !matches!(key.as_str(), "select" | "limit"))
    {
        return Err(format!("unexpected \"{key}\": {SELECT_BODY_USAGE}"));
    }
    let Some(arguments) = body.remove("select") else {
        return Err(SELECT_BODY_USAGE.into());
    };
    let body_limit = match body.remove("limit") {
        None | Some(Value::Null) => None,
        Some(limit) => Some(
            limit
                .as_u64()
                .and_then(|limit| usize::try_from(limit).ok())
                .ok_or("\"limit\" must be a non-negative integer")?,
        ),
    };
    let mut request = SelectArguments::from_json(arguments)
        .and_then(SelectArguments::into_request)
        .map_err(|error| error.to_string())?;
    let row_limit = request
        .limit
        .or(body_limit)
        .unwrap_or(DEFAULT_SELECT_ROW_LIMIT)
        .min(MAX_SELECT_ROW_LIMIT);
    request.limit = Some(row_limit);
    request.offset = request.offset.map(|offset| offset.min(MAX_QUERY_OFFSET));
    Ok(BoundedSelect { request, row_limit })
}

async fn load_focus(
    endpoint: impl Into<String>,
    workspace: impl Into<String>,
    request: FocusRequest,
) -> Result<FlightDeckFocusResponse, FocusLoadError> {
    let endpoint = endpoint.into();
    let workspace = workspace.into();
    let tls = GrpcClientTlsOptions::from_env().map_err(GrpcWorkspaceClientError::TlsConfig)?;
    let mut client = GrpcWorkspaceClient::connect_with_format_and_tls(
        endpoint,
        workspace.clone(),
        GrpcWorkspaceMode::Open,
        DurabilityFormat::Binary,
        tls,
    )
    .await?;

    match collect_focus(&mut client, workspace, request).await {
        Ok(response) => {
            client.close().await.map_err(FocusLoadError::Close)?;
            Ok(response)
        }
        Err(FocusFailure::BadRequest(message)) => {
            let _ = client.close().await;
            Err(FocusLoadError::BadRequest(message))
        }
        Err(FocusFailure::NotFound(message)) => {
            let _ = client.close().await;
            Err(FocusLoadError::NotFound(message))
        }
        Err(FocusFailure::Service(primary)) => {
            let close_error = client.close().await.err().map(|error| error.to_string());
            Err(FocusLoadError::Focus {
                primary,
                close_error,
            })
        }
    }
}

/// Why a focus fetch gave no result.
#[derive(Debug)]
enum FocusFailure {
    Service(GrpcWorkspaceClientError),
    /// The schema has no such node model.
    BadRequest(String),
    /// The model has no record with that id.
    NotFound(String),
}

impl From<GrpcWorkspaceClientError> for FocusFailure {
    fn from(error: GrpcWorkspaceClientError) -> Self {
        Self::Service(error)
    }
}

/// A path of outgoing relationship models from the root, and the node model
/// of the records at its end.
struct FocusPath {
    steps: Vec<TraversalStepRequest>,
    end_model: String,
}

/// One relationship model to walk from records of one node model.
struct FocusHop {
    edge_model: String,
    direction: TraversalDirection,
    /// The model at the far end of the link.
    other_model: String,
}

/// The relationship models that leave `model`, then, when asked, those that
/// arrive at it, each in name order so a fetch walks the same way every time.
fn focus_hops(schema: &RuntimeSchemaListResponse, model: &str, incoming: bool) -> Vec<FocusHop> {
    let mut hops = schema
        .edge_models
        .iter()
        .filter(|edge| edge.from_model == model)
        .map(|edge| FocusHop {
            edge_model: edge.name.clone(),
            direction: TraversalDirection::Out,
            other_model: edge.to_model.clone(),
        })
        .collect::<Vec<_>>();
    hops.sort_by(|left, right| left.edge_model.cmp(&right.edge_model));
    if incoming {
        let mut arriving = schema
            .edge_models
            .iter()
            .filter(|edge| edge.to_model == model)
            .map(|edge| FocusHop {
                edge_model: edge.name.clone(),
                direction: TraversalDirection::In,
                other_model: edge.from_model.clone(),
            })
            .collect::<Vec<_>>();
        arriving.sort_by(|left, right| left.edge_model.cmp(&right.edge_model));
        hops.extend(arriving);
    }
    hops
}

/// Walks outwards from the root record, level by level, by typed requests the
/// service already answers. Nothing is taken from a snapshot, so the result
/// does not depend on the snapshot limit.
///
/// A level is fetched whole, not record by record. The service has no "one of
/// these ids" filter, but a traversal `node.find` from the root along a path
/// of relationship models reaches every record at the end of that path at
/// once: asked for its last links (`return=edge`) and then for the records at
/// their far ends (`return=end`), it answers for the whole level in two
/// requests. So the number of requests follows the relationship models
/// touched, not the number of records.
///
/// Records reached over a link that arrives at a walked record are shown but
/// never walked from: walking up to a parent and back down would bring in all
/// of its other children, which have nothing to do with the focus.
///
/// The walk stops at `depth` links or at `record_cap` records, whichever
/// comes first, and says when the cap was what stopped it.
async fn collect_focus(
    client: &mut GrpcWorkspaceClient,
    workspace: String,
    request: FocusRequest,
) -> Result<FlightDeckFocusResponse, FocusFailure> {
    let schema = client.schema_list().await?;
    let summary = client.summary().await?;
    let mut service_calls = 2;
    if !schema
        .node_models
        .iter()
        .any(|model| model.name == request.model)
    {
        return Err(FocusFailure::BadRequest(format!(
            "unknown node model '{}'",
            request.model
        )));
    }
    let root = client
        .find_nodes(NodeFindRequest {
            model: request.model.clone(),
            id: Some(request.id),
            limit: Some(1),
            ..Default::default()
        })
        .await?
        .nodes
        .into_iter()
        .next()
        .ok_or_else(|| {
            FocusFailure::NotFound(format!(
                "no {} record with id {}",
                request.model, request.id
            ))
        })?;
    service_calls += 1;

    let cap = request.record_cap;
    let mut nodes = BTreeMap::from([(root.id, root)]);
    let mut depths = BTreeMap::from([(request.id, 0usize)]);
    let mut edges: BTreeMap<i64, StoredRel> = BTreeMap::new();
    // Records to walk from: the root, and whatever an outgoing link reaches.
    let mut walked = BTreeSet::from([request.id]);
    // Paths of outgoing relationship models from the root that reach this level.
    let mut paths = vec![FocusPath {
        steps: Vec::new(),
        end_model: request.model.clone(),
    }];
    let mut level_records = 1;
    let mut truncated_at_depth = None;
    let mut unexpanded_records = 0;

    'walk: for level in 0..request.depth {
        let fetches = paths
            .iter()
            .flat_map(|path| {
                focus_hops(&schema, &path.end_model, request.incoming)
                    .into_iter()
                    .map(move |hop| (path, hop))
            })
            .collect::<Vec<_>>();
        let mut next_paths = Vec::new();
        let mut next_records = 0;
        for (index, (path, hop)) in fetches.iter().enumerate() {
            let mut steps = path.steps.clone();
            steps.push(TraversalStepRequest {
                direction: hop.direction,
                edge_model: Some(hop.edge_model.clone()),
                end_model: hop.other_model.clone(),
            });
            let outgoing = !matches!(hop.direction, TraversalDirection::In);
            // The links of this relationship for every record of the level at
            // once; one more than the bound, so a cut-off link list shows.
            let found = client
                .find_node_results(NodeFindRequest {
                    model: request.model.clone(),
                    id: Some(request.id),
                    traversals: steps.clone(),
                    return_mode: Some(TraversalReturn::Edge),
                    limit: Some(MAX_FOCUS_LEVEL_LINKS + 1),
                    ..Default::default()
                })
                .await?;
            service_calls += 1;
            let links_cut_off = found.edges.len() > MAX_FOCUS_LEVEL_LINKS;
            let mut unseen = Vec::new();
            let mut unseen_ids = BTreeSet::new();
            let mut reaches_new_records = false;
            for edge in found.edges.into_iter().take(MAX_FOCUS_LEVEL_LINKS) {
                let (near, far) = if outgoing {
                    (edge.from, edge.to)
                } else {
                    (edge.to, edge.from)
                };
                // A path can pass through records the cap left out.
                if !nodes.contains_key(&near) {
                    continue;
                }
                if !nodes.contains_key(&far) {
                    if unseen_ids.insert(far) {
                        unseen.push(far);
                    }
                } else if outgoing && walked.insert(far) {
                    // Seen before only at the end of an arriving link.
                    reaches_new_records = true;
                    next_records += 1;
                }
                edges.insert(edge.id, edge);
            }
            if !unseen.is_empty() {
                // The records at the far ends, by the same traversal.
                let reached = client
                    .find_nodes(NodeFindRequest {
                        model: request.model.clone(),
                        id: Some(request.id),
                        traversals: steps.clone(),
                        return_mode: Some(TraversalReturn::End),
                        limit: Some(MAX_FOCUS_LEVEL_LINKS + 1),
                        ..Default::default()
                    })
                    .await?;
                service_calls += 1;
                let mut reached = reached
                    .nodes
                    .into_iter()
                    .map(|node| (node.id, node))
                    .collect::<BTreeMap<_, _>>();
                for other in unseen {
                    if nodes.len() >= cap {
                        truncated_at_depth = Some(level + 1);
                        break;
                    }
                    let node = match reached.remove(&other) {
                        Some(node) => Some(node),
                        // The traversal answer was itself bounded; ask for the record.
                        None => {
                            service_calls += 1;
                            client
                                .find_nodes(NodeFindRequest {
                                    model: hop.other_model.clone(),
                                    id: Some(other),
                                    limit: Some(1),
                                    ..Default::default()
                                })
                                .await?
                                .nodes
                                .into_iter()
                                .next()
                        }
                    };
                    if let Some(node) = node {
                        depths.insert(node.id, level + 1);
                        if outgoing {
                            walked.insert(node.id);
                            reaches_new_records = true;
                            next_records += 1;
                        }
                        nodes.insert(node.id, node);
                    }
                }
            }
            if outgoing && reaches_new_records {
                next_paths.push(FocusPath {
                    steps,
                    end_model: hop.other_model.clone(),
                });
            }
            if links_cut_off && truncated_at_depth.is_none() {
                truncated_at_depth = Some(level + 1);
            }
            if truncated_at_depth.is_some() {
                // The records of this level when some of its relationships
                // were never fetched, and, when deeper levels were still to
                // come, those queued for the next.
                if index + 1 < fetches.len() {
                    unexpanded_records += level_records;
                }
                if level + 1 < request.depth {
                    unexpanded_records += next_records;
                }
                break 'walk;
            }
        }
        paths = next_paths;
        level_records = next_records;
        if paths.is_empty() {
            break;
        }
    }

    let (edges, omitted_edges) =
        include_edges_with_known_endpoints(&nodes, edges.into_values().collect());
    let truncated = truncated_at_depth.is_some();
    let partial_reason = truncated.then(|| {
        let mut reason = format!(
            "the focus stopped at its cap of {cap} records, {} from the focused record; records and links beyond the cap are not shown",
            match truncated_at_depth {
                Some(1) => "1 link".to_string(),
                Some(depth) => format!("{depth} links"),
                None => "0 links".to_string(),
            }
        );
        if omitted_edges > 0 {
            reason.push_str(&format!(
                "; {omitted_edges} links were left out because the record at one end was not loaded"
            ));
        }
        reason
    });

    let schema_node_models = schema
        .node_models
        .iter()
        .map(|model| FlightDeckSchemaNodeModel {
            name: model.name.clone(),
            id_field: model.id_field_name.clone(),
            fields: schema_fields(&model.fields),
        })
        .collect::<Vec<_>>();
    let schema_edge_models = schema
        .edge_models
        .iter()
        .map(|model| FlightDeckSchemaEdgeModel {
            name: model.name.clone(),
            from_model: model.from_model.clone(),
            to_model: model.to_model.clone(),
            id_field: model.id_field_name.clone(),
            fields: schema_fields(&model.fields),
        })
        .collect::<Vec<_>>();
    let schema_edges = schema_edge_models
        .iter()
        .map(|model| FlightDeckSchemaEdge {
            model: model.name.clone(),
            from_model: model.from_model.clone(),
            to_model: model.to_model.clone(),
        })
        .collect::<Vec<_>>();
    let nodes = nodes
        .into_values()
        .map(flight_deck_node)
        .collect::<Vec<_>>();
    let edges = edges
        .into_values()
        .map(flight_deck_edge)
        .collect::<Vec<_>>();
    let mut workspace_summary = flight_deck_workspace_summary(
        workspace.clone(),
        summary,
        FlightDeckSummaryInput {
            scope: FlightDeckSummaryScope::QueryResult {
                truncated_node_models: Vec::new(),
                truncated_edge_models: Vec::new(),
            },
            loaded_node_counts: loaded_node_counts_from_flight_deck_nodes(&nodes),
            loaded_edge_counts: loaded_edge_counts_from_flight_deck_edges(&edges),
            loaded_node_count: nodes.len(),
            loaded_edge_count: edges.len(),
            model_limit: cap,
            omitted_edges,
        },
    );
    if truncated {
        // Complete here means complete for the focus, not for the workspace.
        workspace_summary.completeness.complete = false;
        workspace_summary.completeness.reason = partial_reason.clone();
    }

    Ok(FlightDeckFocusResponse {
        workspace: workspace.clone(),
        root: FlightDeckFocusRoot {
            id: request.id.to_string(),
            model: request.model,
        },
        depth: request.depth,
        max_depth: MAX_FOCUS_DEPTH,
        record_cap: cap,
        incoming: request.incoming,
        truncated,
        truncated_at_depth,
        unexpanded_records,
        omitted_edges,
        partial_reason: partial_reason.clone(),
        service_calls,
        depths: depths
            .into_iter()
            .map(|(id, depth)| (id.to_string(), depth))
            .collect(),
        result: FlightDeckSnapshot {
            workspace,
            summary: workspace_summary,
            node_models: schema_node_models
                .iter()
                .map(|model| model.name.clone())
                .collect(),
            edge_models: schema_edge_models
                .iter()
                .map(|model| model.name.clone())
                .collect(),
            schema_node_models,
            schema_edge_models,
            schema_edges,
            nodes,
            edges,
            model_limit: cap,
            omitted_edges,
            partial_reason,
        },
    })
}

/// Why a query gave no result: the service failed, or a filter value in the
/// command does not fit the declared type of its field.
#[derive(Debug)]
enum QueryFailure {
    Service(GrpcWorkspaceClientError),
    FilterValue(String),
}

impl From<GrpcWorkspaceClientError> for QueryFailure {
    fn from(error: GrpcWorkspaceClientError) -> Self {
        Self::Service(error)
    }
}

/// Types the filter values of a query-bar command, which are still the text
/// the user gave, from the declared field types: the service accepts typed
/// values only. Models and fields the schema does not know are left for the
/// service to judge.
fn type_query_filters(
    plan: &mut FlightDeckQueryPlan,
    schema: &RuntimeSchemaListResponse,
) -> Result<(), QueryFailure> {
    match plan {
        FlightDeckQueryPlan::NodeFind(request) => request.type_text_filters(schema),
        FlightDeckQueryPlan::EdgeFind(request) => request.type_text_filters(schema),
    }
    .map_err(|error| QueryFailure::FilterValue(error.to_string()))
}

async fn collect_query_result(
    client: &mut GrpcWorkspaceClient,
    workspace: String,
    mut parsed: ParsedFlightDeckQuery,
) -> Result<FlightDeckQueryResponse, QueryFailure> {
    let schema = client.schema_list().await?;
    type_query_filters(&mut parsed.plan, &schema)?;
    let summary = client.summary().await?;
    let schema_node_models = schema
        .node_models
        .iter()
        .map(|model| FlightDeckSchemaNodeModel {
            name: model.name.clone(),
            id_field: model.id_field_name.clone(),
            fields: schema_fields(&model.fields),
        })
        .collect::<Vec<_>>();
    let schema_edge_models = schema
        .edge_models
        .iter()
        .map(|model| FlightDeckSchemaEdgeModel {
            name: model.name.clone(),
            from_model: model.from_model.clone(),
            to_model: model.to_model.clone(),
            id_field: model.id_field_name.clone(),
            fields: schema_fields(&model.fields),
        })
        .collect::<Vec<_>>();
    let node_models = schema_node_models
        .iter()
        .map(|model| model.name.clone())
        .collect::<Vec<_>>();
    let edge_models = schema_edge_models
        .iter()
        .map(|model| model.name.clone())
        .collect::<Vec<_>>();
    let schema_edges = schema_edge_models
        .iter()
        .map(|model| FlightDeckSchemaEdge {
            model: model.name.clone(),
            from_model: model.from_model.clone(),
            to_model: model.to_model.clone(),
        })
        .collect::<Vec<_>>();

    let (nodes, edges, omitted_edges, scope) = match &parsed.plan {
        FlightDeckQueryPlan::NodeFind(request) => {
            // Probe one extra matching row, preserving the query's filters,
            // traversal, ordering and offset. Workspace totals cannot establish
            // whether a scoped query was truncated.
            let limit = query_limit(&parsed.plan).unwrap_or(DEFAULT_MODEL_LIMIT);
            let mut probe = request.clone();
            probe.limit = Some(limit + 1);
            let mut found = client.find_node_results(probe).await?;
            let truncated_node_models = found
                .nodes
                .get(limit)
                .cloned()
                .map(flight_deck_node)
                .map(|node| vec![node.model])
                .unwrap_or_default();
            found.nodes.truncate(limit);
            let nodes = found
                .nodes
                .into_iter()
                .map(flight_deck_node)
                .collect::<Vec<_>>();
            let known_node_ids = nodes
                .iter()
                .map(|node| node.id.clone())
                .collect::<BTreeSet<_>>();
            let mut omitted_edges = 0;
            let edges = found
                .edges
                .into_iter()
                .filter_map(|edge| {
                    if known_node_ids.contains(&edge.from.to_string())
                        && known_node_ids.contains(&edge.to.to_string())
                    {
                        Some(flight_deck_edge(edge))
                    } else {
                        omitted_edges += 1;
                        None
                    }
                })
                .collect::<Vec<_>>();
            (
                nodes,
                edges,
                omitted_edges,
                FlightDeckSummaryScope::QueryResult {
                    truncated_node_models,
                    truncated_edge_models: Vec::new(),
                },
            )
        }
        FlightDeckQueryPlan::EdgeFind(request) => {
            let limit = query_limit(&parsed.plan).unwrap_or(DEFAULT_MODEL_LIMIT);
            let mut probe = request.clone();
            probe.limit = Some(limit + 1);
            let mut found = client.find_edges(probe).await?;
            let truncated_edge_models = if found.edges.len() > limit {
                vec![request.model.clone()]
            } else {
                Vec::new()
            };
            found.edges.truncate(limit);
            let (nodes, edges, omitted_edges) =
                edge_result_with_known_endpoints(client, &schema_edge_models, request, found.edges)
                    .await?;
            (
                nodes,
                edges,
                omitted_edges,
                FlightDeckSummaryScope::QueryResult {
                    truncated_node_models: Vec::new(),
                    truncated_edge_models,
                },
            )
        }
    };

    let evidence = match parsed.kind {
        FlightDeckQueryKind::Query => FlightDeckQueryEvidence {
            provenance: "service".into(),
            label: "service-backed typed query result".into(),
            plan_kind: None,
            steps: Vec::new(),
            indexes: Vec::new(),
            row_count: None,
            elapsed_micros: None,
            unsupported_reason: None,
        },
        FlightDeckQueryKind::Explain => service_explain_evidence(client, &parsed.plan).await?,
        FlightDeckQueryKind::Profile => service_profile_evidence(client, &parsed.plan).await?,
    };

    let loaded_node_counts = loaded_node_counts_from_flight_deck_nodes(&nodes);
    let loaded_edge_counts = loaded_edge_counts_from_flight_deck_edges(&edges);
    let workspace_summary = flight_deck_workspace_summary(
        workspace.clone(),
        summary,
        FlightDeckSummaryInput {
            scope,
            loaded_node_counts,
            loaded_edge_counts,
            loaded_node_count: nodes.len(),
            loaded_edge_count: edges.len(),
            model_limit: query_limit(&parsed.plan).unwrap_or(DEFAULT_MODEL_LIMIT),
            omitted_edges,
        },
    );
    let partial_reason = workspace_summary.completeness.reason.clone();
    let result = FlightDeckSnapshot {
        workspace: workspace.clone(),
        summary: workspace_summary,
        node_models,
        edge_models,
        schema_node_models,
        schema_edge_models,
        schema_edges,
        nodes,
        edges,
        model_limit: query_limit(&parsed.plan).unwrap_or(DEFAULT_MODEL_LIMIT),
        omitted_edges,
        partial_reason: partial_reason.clone(),
    };

    Ok(FlightDeckQueryResponse {
        workspace,
        command: parsed.command,
        kind: parsed.kind,
        query_shape: query_shape(&parsed.plan).into(),
        result,
        evidence,
        partial_reason,
    })
}

fn loaded_node_counts_from_flight_deck_nodes(nodes: &[FlightDeckNode]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for node in nodes {
        *counts.entry(node.model.clone()).or_default() += 1;
    }
    counts
}

fn loaded_edge_counts_from_flight_deck_edges(edges: &[FlightDeckEdge]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for edge in edges {
        *counts.entry(edge.model.clone()).or_default() += 1;
    }
    counts
}

fn flight_deck_security_status(status: proto::SecurityStatusResponse) -> FlightDeckSecurityStatus {
    let authentication_method = non_empty(status.authentication_method);
    FlightDeckSecurityStatus {
        security_profile: security_profile_label(status.security_profile),
        identity_status: security_identity_status_label(status.identity_status),
        principal: status.principal.map(|principal| FlightDeckPrincipal {
            issuer: principal.issuer,
            subject: principal.subject,
        }),
        authentication_method,
        policy_version: non_empty(status.policy_version),
    }
}

fn flight_deck_security_audit_status(
    status: proto::SecurityAuditStatusResponse,
) -> FlightDeckSecurityAuditStatus {
    FlightDeckSecurityAuditStatus {
        security_profile: security_profile_label(status.security_profile),
        audit_mode: security_audit_mode_label(status.audit_mode),
        sink_health: security_audit_sink_health_label(status.sink_health),
        mandatory_audit_available: status.mandatory_audit_available,
        retained_event_count: status.retained_event_count,
        recent_event_count: status.recent_event_count,
        retention_max_events: status.retention_max_events,
        retention_max_bytes: status.retention_max_bytes,
        retention_max_age_seconds: status.retention_max_age_seconds,
        future_dated_record_count: status.future_dated_record_count,
        last_recovery_status_code: non_empty(status.last_recovery_status_code),
        recent_events: status
            .recent_events
            .into_iter()
            .map(flight_deck_security_audit_event)
            .collect(),
    }
}

fn flight_deck_security_audit_event(
    event: proto::SecurityAuditEventSummary,
) -> FlightDeckSecurityAuditEvent {
    FlightDeckSecurityAuditEvent {
        timestamp: non_empty(event.timestamp),
        request_id: event.request_id,
        service_sequence: event.service_sequence,
        stage: security_audit_stage_label(event.stage),
        decision: security_audit_decision_label(event.decision),
        reason_code: non_empty(event.reason_code),
        principal: event
            .principal
            .as_ref()
            .map(|principal| FlightDeckPrincipal {
                issuer: principal.issuer.clone(),
                subject: principal.subject.clone(),
            }),
        authentication_method: event
            .principal
            .and_then(|principal| non_empty(principal.authentication_method)),
        policy_version: non_empty(event.policy_version),
        operation_family: non_empty(event.operation_family),
        workspace: non_empty(event.workspace),
        runtime_outcome: security_audit_runtime_outcome_label(event.runtime_outcome),
        durability_outcome: security_audit_durability_outcome_label(event.durability_outcome),
        delivery_outcome: security_audit_delivery_outcome_label(event.delivery_outcome),
    }
}

fn security_profile_label(value: i32) -> String {
    match proto::SecurityProfile::try_from(value).ok() {
        Some(proto::SecurityProfile::AnonymousLocal) => "anonymous_local",
        Some(proto::SecurityProfile::DockerLocalInsecure) => "docker_local_insecure",
        Some(proto::SecurityProfile::Secured) => "secured",
        _ => "unknown",
    }
    .into()
}

fn security_identity_status_label(value: i32) -> String {
    match proto::SecurityIdentityStatus::try_from(value).ok() {
        Some(proto::SecurityIdentityStatus::AnonymousLocal) => "anonymous_local",
        Some(proto::SecurityIdentityStatus::DockerLocalInsecure) => "docker_local_insecure",
        Some(proto::SecurityIdentityStatus::AuthenticatedPrincipal) => "authenticated_principal",
        _ => "unknown",
    }
    .into()
}

fn security_audit_mode_label(value: i32) -> String {
    match proto::SecurityAuditMode::try_from(value).ok() {
        Some(proto::SecurityAuditMode::BestEffort) => "best_effort",
        Some(proto::SecurityAuditMode::Mandatory) => "mandatory",
        Some(proto::SecurityAuditMode::Unavailable) => "unavailable",
        Some(proto::SecurityAuditMode::NotApplicable) => "not_applicable",
        _ => "unknown",
    }
    .into()
}

fn security_audit_sink_health_label(value: i32) -> String {
    match proto::SecurityAuditSinkHealth::try_from(value).ok() {
        Some(proto::SecurityAuditSinkHealth::Healthy) => "healthy",
        Some(proto::SecurityAuditSinkHealth::Degraded) => "degraded",
        Some(proto::SecurityAuditSinkHealth::Unavailable) => "unavailable",
        Some(proto::SecurityAuditSinkHealth::Unknown) => "unknown",
        _ => "unknown",
    }
    .into()
}

fn security_audit_stage_label(value: i32) -> String {
    match proto::SecurityAuditStage::try_from(value).ok() {
        Some(proto::SecurityAuditStage::Attempt) => "attempt",
        Some(proto::SecurityAuditStage::Authentication) => "authentication",
        Some(proto::SecurityAuditStage::Authorization) => "authorization",
        Some(proto::SecurityAuditStage::Admission) => "admission",
        Some(proto::SecurityAuditStage::Runtime) => "runtime",
        Some(proto::SecurityAuditStage::Durability) => "durability",
        Some(proto::SecurityAuditStage::Delivery) => "delivery",
        Some(proto::SecurityAuditStage::PolicyReload) => "policy_reload",
        _ => "unknown",
    }
    .into()
}

fn security_audit_decision_label(value: i32) -> String {
    match proto::SecurityAuditDecision::try_from(value).ok() {
        Some(proto::SecurityAuditDecision::NotApplicable) => "not_applicable",
        Some(proto::SecurityAuditDecision::Allow) => "allow",
        Some(proto::SecurityAuditDecision::Deny) => "deny",
        Some(proto::SecurityAuditDecision::Error) => "error",
        _ => "unknown",
    }
    .into()
}

fn security_audit_runtime_outcome_label(value: i32) -> String {
    match proto::SecurityAuditRuntimeOutcome::try_from(value).ok() {
        Some(proto::SecurityAuditRuntimeOutcome::NotReached) => "not_reached",
        Some(proto::SecurityAuditRuntimeOutcome::Succeeded) => "succeeded",
        Some(proto::SecurityAuditRuntimeOutcome::Failed) => "failed",
        _ => "unknown",
    }
    .into()
}

fn security_audit_durability_outcome_label(value: i32) -> String {
    match proto::SecurityAuditDurabilityOutcome::try_from(value).ok() {
        Some(proto::SecurityAuditDurabilityOutcome::NotApplicable) => "not_applicable",
        Some(proto::SecurityAuditDurabilityOutcome::Committed) => "committed",
        Some(proto::SecurityAuditDurabilityOutcome::NotCommitted) => "not_committed",
        Some(proto::SecurityAuditDurabilityOutcome::Unknown) => "unknown",
        _ => "unknown",
    }
    .into()
}

fn security_audit_delivery_outcome_label(value: i32) -> String {
    match proto::SecurityAuditDeliveryOutcome::try_from(value).ok() {
        Some(proto::SecurityAuditDeliveryOutcome::NotReached) => "not_reached",
        Some(proto::SecurityAuditDeliveryOutcome::HandedOff) => "handed_off",
        Some(proto::SecurityAuditDeliveryOutcome::Unknown) => "unknown",
        _ => "unknown",
    }
    .into()
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

fn parse_read_only_query_command(
    command: &str,
    default_limit: usize,
) -> Result<ParsedFlightDeckQuery, String> {
    reject_unsafe_command_text(command)?;
    let command = command.trim();
    if command.is_empty() {
        return Err("enter a read-only GRM command".into());
    }

    match parse_command_line(command).map_err(|error| error.to_string())? {
        SessionCommand::NodeFind { model_name, terms } => {
            let request = bounded_node_find_request(model_name, terms, default_limit)?;
            reject_edge_return(&request)?;
            Ok(ParsedFlightDeckQuery {
                command: command.into(),
                kind: FlightDeckQueryKind::Query,
                plan: FlightDeckQueryPlan::NodeFind(request),
            })
        }
        SessionCommand::EdgeFind { model_name, terms } => {
            let request = bounded_edge_find_request(model_name, terms, default_limit)?;
            Ok(ParsedFlightDeckQuery {
                command: command.into(),
                kind: FlightDeckQueryKind::Query,
                plan: FlightDeckQueryPlan::EdgeFind(request),
            })
        }
        SessionCommand::SessionExplainNodeFind {
            model_name, terms, ..
        } => {
            let request = bounded_node_find_request(model_name, terms, default_limit)?;
            reject_edge_return(&request)?;
            Ok(ParsedFlightDeckQuery {
                command: command.into(),
                kind: FlightDeckQueryKind::Explain,
                plan: FlightDeckQueryPlan::NodeFind(request),
            })
        }
        SessionCommand::SessionExplainEdgeFind {
            model_name, terms, ..
        } => {
            let request = bounded_edge_find_request(model_name, terms, default_limit)?;
            Ok(ParsedFlightDeckQuery {
                command: command.into(),
                kind: FlightDeckQueryKind::Explain,
                plan: FlightDeckQueryPlan::EdgeFind(request),
            })
        }
        SessionCommand::SessionProfileNodeFind {
            model_name, terms, ..
        } => {
            let request = bounded_node_find_request(model_name, terms, default_limit)?;
            reject_edge_return(&request)?;
            Ok(ParsedFlightDeckQuery {
                command: command.into(),
                kind: FlightDeckQueryKind::Profile,
                plan: FlightDeckQueryPlan::NodeFind(request),
            })
        }
        SessionCommand::SessionProfileEdgeFind {
            model_name, terms, ..
        } => {
            let request = bounded_edge_find_request(model_name, terms, default_limit)?;
            Ok(ParsedFlightDeckQuery {
                command: command.into(),
                kind: FlightDeckQueryKind::Profile,
                plan: FlightDeckQueryPlan::EdgeFind(request),
            })
        }
        _ => Err("unsupported read-only command; use node.find, edge.find, session.explain, or session.profile".into()),
    }
}

fn reject_unsafe_command_text(command: &str) -> Result<(), String> {
    let trimmed = command.trim();
    let first = trimmed
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        first.as_str(),
        "schema.define"
            | "model.define"
            | "link.define"
            | "node.create"
            | "node.update"
            | "node.edit"
            | "node.delete"
            | "edge.create"
            | "edge.update"
            | "edge.edit"
            | "edge.delete"
            | "batch"
            | "session.import"
            | "session.load"
            | "session.save"
    ) {
        return Err(
            "write, durability, and admin commands are not supported in the flight-deck query bar"
                .into(),
        );
    }

    if ["MATCH", "CREATE", "MERGE", "SET", "DELETE"]
        .into_iter()
        .any(|keyword| {
            trimmed
                .to_ascii_uppercase()
                .split_whitespace()
                .any(|token| token == keyword)
        })
    {
        return Err(
            "Cypher-like commands are deferred; use the read-only GRM syntax subset".into(),
        );
    }

    Ok(())
}

fn bounded_node_find_request(
    model_name: String,
    terms: Vec<QueryTerm>,
    default_limit: usize,
) -> Result<NodeFindRequest, String> {
    let mut request = NodeFindRequest::from_adapter_query_terms(model_name, terms)
        .map_err(|error| error.to_string())?;
    request.limit = Some(request.limit.unwrap_or(default_limit).min(MAX_MODEL_LIMIT));
    if let Some(offset) = request.offset {
        request.offset = Some(offset.min(MAX_QUERY_OFFSET));
    }
    Ok(request)
}

fn bounded_edge_find_request(
    model_name: String,
    terms: Vec<QueryTerm>,
    default_limit: usize,
) -> Result<EdgeFindRequest, String> {
    let filters = terms
        .into_iter()
        .map(|term| (term.key, serde_json::Value::String(term.value)))
        .collect::<BTreeMap<_, _>>();
    let mut request = EdgeFindRequest::from_adapter_filter_values(model_name, filters)
        .map_err(|error| error.to_string())?;
    request.limit = Some(request.limit.unwrap_or(default_limit).min(MAX_MODEL_LIMIT));
    if let Some(offset) = request.offset {
        request.offset = Some(offset.min(MAX_QUERY_OFFSET));
    }
    Ok(request)
}

fn reject_edge_return(request: &NodeFindRequest) -> Result<(), String> {
    if request.return_mode == Some(grm_rs::TraversalReturn::Edge) {
        return Err("node.find return=edge is intentionally deferred in this gateway slice".into());
    }
    Ok(())
}

async fn collect_snapshot(
    client: &mut GrpcWorkspaceClient,
    workspace: String,
    model_limit: usize,
) -> Result<FlightDeckSnapshot, GrpcWorkspaceClientError> {
    let schema = client.schema_list().await?;
    let summary = client.summary().await?;
    let node_models = schema
        .node_models
        .iter()
        .map(|model| model.name.clone())
        .collect::<Vec<_>>();
    let edge_models = schema
        .edge_models
        .iter()
        .map(|model| model.name.clone())
        .collect::<Vec<_>>();
    let schema_edges = schema
        .edge_models
        .iter()
        .map(|model| FlightDeckSchemaEdge {
            model: model.name.clone(),
            from_model: model.from_model.clone(),
            to_model: model.to_model.clone(),
        })
        .collect::<Vec<_>>();
    let schema_node_models = schema
        .node_models
        .iter()
        .map(|model| FlightDeckSchemaNodeModel {
            name: model.name.clone(),
            id_field: model.id_field_name.clone(),
            fields: schema_fields(&model.fields),
        })
        .collect::<Vec<_>>();
    let schema_edge_models = schema
        .edge_models
        .iter()
        .map(|model| FlightDeckSchemaEdgeModel {
            name: model.name.clone(),
            from_model: model.from_model.clone(),
            to_model: model.to_model.clone(),
            id_field: model.id_field_name.clone(),
            fields: schema_fields(&model.fields),
        })
        .collect::<Vec<_>>();

    let mut nodes = BTreeMap::new();
    let mut loaded_node_counts = BTreeMap::new();
    for model in &node_models {
        let found = client
            .find_nodes(NodeFindRequest {
                model: model.clone(),
                limit: Some(model_limit),
                ..Default::default()
            })
            .await?;
        loaded_node_counts.insert(model.clone(), found.nodes.len());
        for node in found.nodes {
            nodes.insert(node.id, node);
        }
    }

    let mut edges = BTreeMap::new();
    let mut omitted_edges = 0;
    let mut loaded_edge_counts = BTreeMap::new();
    let mut fetched_edge_counts = BTreeMap::new();
    for model in &edge_models {
        let found = client
            .find_edges(EdgeFindRequest {
                model: model.clone(),
                limit: Some(model_limit),
                ..Default::default()
            })
            .await?;
        fetched_edge_counts.insert(model.clone(), found.edges.len());
        let (included, omitted) = include_edges_with_known_endpoints(&nodes, found.edges);
        loaded_edge_counts.insert(model.clone(), included.len());
        edges.extend(included);
        omitted_edges += omitted;
    }

    let workspace_summary = flight_deck_workspace_summary(
        workspace.clone(),
        summary,
        FlightDeckSummaryInput {
            scope: FlightDeckSummaryScope::WorkspaceSnapshot {
                fetched_edge_counts,
            },
            loaded_node_counts,
            loaded_edge_counts,
            loaded_node_count: nodes.len(),
            loaded_edge_count: edges.len(),
            model_limit,
            omitted_edges,
        },
    );
    let partial_reason = workspace_summary.completeness.reason.clone();

    Ok(FlightDeckSnapshot {
        workspace,
        summary: workspace_summary,
        node_models,
        edge_models,
        schema_node_models,
        schema_edge_models,
        schema_edges,
        nodes: nodes.into_values().map(flight_deck_node).collect(),
        edges: edges.into_values().map(flight_deck_edge).collect(),
        model_limit,
        omitted_edges,
        partial_reason,
    })
}

fn flight_deck_workspace_summary(
    workspace: String,
    summary: grm_rs::RuntimeSummaryResponse,
    loaded: FlightDeckSummaryInput,
) -> FlightDeckWorkspaceSummary {
    let full_node_counts = summary
        .node_counts
        .iter()
        .map(|count| (count.model.clone(), count.count))
        .collect::<BTreeMap<_, _>>();
    let full_edge_counts = summary
        .edge_counts
        .iter()
        .map(|count| (count.model.clone(), count.count))
        .collect::<BTreeMap<_, _>>();
    let (truncated_node_models, truncated_edge_models, limit_description) = match loaded.scope {
        FlightDeckSummaryScope::WorkspaceSnapshot {
            fetched_edge_counts,
        } => {
            let truncated_node_models = full_node_counts
                .iter()
                .filter_map(|(model, count)| {
                    let loaded_count = loaded
                        .loaded_node_counts
                        .get(model)
                        .copied()
                        .unwrap_or_default() as u64;
                    (*count > loaded_count).then(|| model.clone())
                })
                .collect::<Vec<_>>();
            let truncated_edge_models = full_edge_counts
                .iter()
                .filter_map(|(model, count)| {
                    // Endpoint omissions are reported separately. Only the
                    // fetch bound establishes per-model relationship truncation.
                    let fetched_count =
                        fetched_edge_counts.get(model).copied().unwrap_or_default() as u64;
                    (*count > fetched_count).then(|| model.clone())
                })
                .collect::<Vec<_>>();
            (
                truncated_node_models,
                truncated_edge_models,
                "per-model snapshot limit",
            )
        }
        FlightDeckSummaryScope::QueryResult {
            truncated_node_models,
            truncated_edge_models,
        } => (
            truncated_node_models,
            truncated_edge_models,
            "query result limit",
        ),
    };
    let complete = truncated_node_models.is_empty()
        && truncated_edge_models.is_empty()
        && loaded.omitted_edges == 0;
    let reason = if complete {
        None
    } else {
        let mut parts = Vec::new();
        if !truncated_node_models.is_empty() {
            parts.push(format!(
                "{} node models exceeded the {}",
                truncated_node_models.len(),
                limit_description
            ));
        }
        if !truncated_edge_models.is_empty() {
            parts.push(format!(
                "{} relationship models exceeded the {}",
                truncated_edge_models.len(),
                limit_description
            ));
        }
        if loaded.omitted_edges > 0 {
            parts.push(format!(
                "{} relationships were omitted because one or both endpoints were outside the loaded node snapshot",
                loaded.omitted_edges
            ));
        }
        Some(parts.join("; "))
    };

    FlightDeckWorkspaceSummary {
        workspace,
        backend: summary.backend.clone(),
        full_workspace: FlightDeckWorkspaceTotals {
            node_count: summary.node_count,
            edge_count: summary.edge_count,
            node_model_count: summary.node_model_count,
            edge_model_count: summary.edge_model_count,
            node_counts: full_node_counts,
            edge_counts: full_edge_counts,
        },
        loaded_snapshot: FlightDeckSnapshotTotals {
            node_count: loaded.loaded_node_count,
            edge_count: loaded.loaded_edge_count,
            node_counts: loaded.loaded_node_counts,
            edge_counts: loaded.loaded_edge_counts,
        },
        completeness: FlightDeckSnapshotCompleteness {
            model_limit: loaded.model_limit,
            truncated_node_models,
            truncated_edge_models,
            omitted_edges: loaded.omitted_edges,
            complete,
            reason,
        },
    }
}

async fn edge_result_with_known_endpoints(
    client: &mut GrpcWorkspaceClient,
    schema_edge_models: &[FlightDeckSchemaEdgeModel],
    request: &EdgeFindRequest,
    edges: Vec<StoredRel>,
) -> Result<(Vec<FlightDeckNode>, Vec<FlightDeckEdge>, usize), GrpcWorkspaceClientError> {
    let Some(schema_edge) = schema_edge_models
        .iter()
        .find(|model| model.name == request.model)
    else {
        return Ok((Vec::new(), Vec::new(), edges.len()));
    };

    let mut nodes = BTreeMap::new();
    let mut omitted_edges = 0;
    for edge in &edges {
        let from = client
            .find_nodes(NodeFindRequest {
                model: schema_edge.from_model.clone(),
                id: Some(edge.from),
                limit: Some(1),
                ..Default::default()
            })
            .await?;
        let to = client
            .find_nodes(NodeFindRequest {
                model: schema_edge.to_model.clone(),
                id: Some(edge.to),
                limit: Some(1),
                ..Default::default()
            })
            .await?;
        if let Some(node) = from.nodes.into_iter().next() {
            nodes.insert(node.id, node);
        }
        if let Some(node) = to.nodes.into_iter().next() {
            nodes.insert(node.id, node);
        }
        if !nodes.contains_key(&edge.from) || !nodes.contains_key(&edge.to) {
            omitted_edges += 1;
        }
    }

    let known_node_ids = nodes.keys().copied().collect::<BTreeSet<_>>();
    let graph_edges = edges
        .into_iter()
        .filter(|edge| known_node_ids.contains(&edge.from) && known_node_ids.contains(&edge.to))
        .map(flight_deck_edge)
        .collect::<Vec<_>>();

    Ok((
        nodes.into_values().map(flight_deck_node).collect(),
        graph_edges,
        omitted_edges,
    ))
}

async fn service_explain_evidence(
    client: &mut GrpcWorkspaceClient,
    plan: &FlightDeckQueryPlan,
) -> Result<FlightDeckQueryEvidence, GrpcWorkspaceClientError> {
    let response = client
        .explain(ExplainRequest {
            query: runtime_query_request(plan),
        })
        .await?;
    Ok(FlightDeckQueryEvidence {
        provenance: "service".into(),
        label: "service/runtime explain evidence".into(),
        plan_kind: Some(response.plan_kind),
        steps: response.steps,
        indexes: response.indexes,
        row_count: None,
        elapsed_micros: None,
        unsupported_reason: None,
    })
}

async fn service_profile_evidence(
    client: &mut GrpcWorkspaceClient,
    plan: &FlightDeckQueryPlan,
) -> Result<FlightDeckQueryEvidence, GrpcWorkspaceClientError> {
    let response = client
        .profile(ProfileRequest {
            query: runtime_query_request(plan),
        })
        .await?;
    let plan = response.plan.unwrap_or_default();
    Ok(FlightDeckQueryEvidence {
        provenance: "service".into(),
        label: "service/runtime profile evidence".into(),
        plan_kind: Some(plan.plan_kind),
        steps: plan.steps,
        indexes: plan.indexes,
        row_count: Some(response.row_count),
        elapsed_micros: Some(response.elapsed_micros),
        unsupported_reason: None,
    })
}

fn runtime_query_request(plan: &FlightDeckQueryPlan) -> QueryRequest {
    match plan {
        FlightDeckQueryPlan::NodeFind(request) => QueryRequest::NodeFind(request.clone()),
        FlightDeckQueryPlan::EdgeFind(request) => QueryRequest::EdgeFind(request.clone()),
    }
}

fn query_shape(plan: &FlightDeckQueryPlan) -> &'static str {
    match plan {
        FlightDeckQueryPlan::NodeFind(_) => "node.find",
        FlightDeckQueryPlan::EdgeFind(_) => "edge.find",
    }
}

fn query_limit(plan: &FlightDeckQueryPlan) -> Option<usize> {
    match plan {
        FlightDeckQueryPlan::NodeFind(request) => request.limit,
        FlightDeckQueryPlan::EdgeFind(request) => request.limit,
    }
}

fn schema_fields(fields: &[RuntimeField]) -> Vec<FlightDeckSchemaField> {
    fields
        .iter()
        .map(|field| FlightDeckSchemaField {
            name: field.name.clone(),
            value_type: value_type_label(&field.value_type).into(),
            required: field.required,
        })
        .collect()
}

fn default_visual_projection(
    workspace: String,
    mut node_models: Vec<FlightDeckSchemaNodeModel>,
    mut edge_models: Vec<FlightDeckSchemaEdgeModel>,
    model_limit: usize,
    generated_from: impl Into<String>,
) -> FlightDeckVisualProjection {
    node_models.sort_by(|left, right| left.name.cmp(&right.name));
    edge_models.sort_by(|left, right| {
        (
            left.from_model.as_str(),
            left.name.as_str(),
            left.to_model.as_str(),
        )
            .cmp(&(
                right.from_model.as_str(),
                right.name.as_str(),
                right.to_model.as_str(),
            ))
    });

    FlightDeckVisualProjection {
        workspace,
        provenance: FlightDeckVisualProjectionProvenance {
            source: "generated_default".into(),
            generated_from: generated_from.into(),
            advisory: true,
            model_limit,
        },
        node_models: node_models
            .into_iter()
            .map(|model| FlightDeckNodeProjection {
                label: readable_model_label(&model.name),
                glyph: glyph_for_model(&model.name).into(),
                color_token: color_token_for_model(&model.name).into(),
                group: format!("node:{}", model.name),
                detail_fields: detail_fields(&model.id_field, &model.fields),
                id_field: model.id_field,
                model: model.name,
            })
            .collect(),
        edge_models: edge_models
            .into_iter()
            .map(|model| FlightDeckEdgeProjection {
                label: readable_edge_label(&model.name),
                style_token: edge_style_token(&model.name).into(),
                direction_emphasis: if model.from_model == model.to_model {
                    "self_loop"
                } else {
                    "directed"
                }
                .into(),
                group: format!("edge:{}->{}", model.from_model, model.to_model),
                detail_fields: detail_fields(&model.id_field, &model.fields),
                from_model: model.from_model,
                to_model: model.to_model,
                model: model.name,
            })
            .collect(),
        schema_layout: FlightDeckLayoutProjection {
            layout_token: "schema-by-endpoints".into(),
            group_by: "node-model,edge-model,relationship-endpoints".into(),
            rank_by: "model-label".into(),
        },
        data_layout: FlightDeckLayoutProjection {
            layout_token: "data-by-model".into(),
            group_by: "model".into(),
            rank_by: "model-label".into(),
        },
    }
}

fn detail_fields(id_field: &str, fields: &[FlightDeckSchemaField]) -> Vec<String> {
    let mut ordered = Vec::new();
    push_unique(&mut ordered, id_field);
    for field in fields.iter().filter(|field| field.required) {
        push_unique(&mut ordered, &field.name);
    }
    for field in fields.iter().filter(|field| !field.required) {
        if ordered.len() >= 6 {
            break;
        }
        push_unique(&mut ordered, &field.name);
    }
    ordered
}

fn push_unique(values: &mut Vec<String>, value: &str) {
    if !value.is_empty() && !values.iter().any(|existing| existing == value) {
        values.push(value.into());
    }
}

fn readable_model_label(model: &str) -> String {
    split_identifier_words(model).join(" ")
}

fn readable_edge_label(model: &str) -> String {
    split_identifier_words(model).join(" ")
}

fn split_identifier_words(value: &str) -> Vec<String> {
    let normalized = value.replace(['_', '-'], " ");
    let mut words = Vec::new();
    for segment in normalized.split_whitespace() {
        let mut current = String::new();
        let chars = segment.chars().collect::<Vec<_>>();
        for (index, ch) in chars.iter().enumerate() {
            let previous = index.checked_sub(1).and_then(|item| chars.get(item));
            let next = chars.get(index + 1);
            let boundary = index > 0
                && ch.is_uppercase()
                && (previous.is_some_and(|item| item.is_lowercase())
                    || next.is_some_and(|item| item.is_lowercase()));
            if boundary && !current.is_empty() {
                words.push(current.to_ascii_lowercase());
                current.clear();
            }
            current.push(*ch);
        }
        if !current.is_empty() {
            words.push(current.to_ascii_lowercase());
        }
    }
    if words.is_empty() {
        vec![value.to_ascii_lowercase()]
    } else {
        words
    }
}

fn glyph_for_model(model: &str) -> &'static str {
    let lower = model.to_ascii_lowercase();
    if lower.contains("security") || lower.contains("policy") || lower.contains("control") {
        "shield"
    } else if lower.contains("doc") {
        "document"
    } else if lower.contains("decision") {
        "decision"
    } else if lower.contains("question") {
        "question"
    } else if lower.contains("risk") || lower.contains("threat") {
        "alert"
    } else if lower.contains("work") || lower.contains("roadmap") {
        "plan"
    } else {
        "node"
    }
}

fn color_token_for_model(model: &str) -> &'static str {
    const TOKENS: [&str; 8] = [
        "flight-deck-blue",
        "flight-deck-teal",
        "flight-deck-indigo",
        "flight-deck-green",
        "flight-deck-violet",
        "flight-deck-amber",
        "flight-deck-rose",
        "flight-deck-sky",
    ];
    TOKENS[stable_hash(model) % TOKENS.len()]
}

fn edge_style_token(model: &str) -> &'static str {
    if model.to_ascii_lowercase().contains("depends") {
        "dependency"
    } else {
        "directed"
    }
}

fn stable_hash(value: &str) -> usize {
    value.bytes().fold(0usize, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(byte as usize)
    })
}

fn value_type_label(value_type: &RuntimeValueType) -> &'static str {
    match value_type {
        RuntimeValueType::String => "string",
        RuntimeValueType::Int => "int",
        RuntimeValueType::Float => "float",
        RuntimeValueType::Bool => "bool",
        RuntimeValueType::Bytes => "bytes",
        RuntimeValueType::Decimal => "decimal",
        RuntimeValueType::Date => "date",
        RuntimeValueType::DateTime => "datetime",
        RuntimeValueType::Duration => "duration",
        RuntimeValueType::Uuid => "uuid",
    }
}

async fn close_after_snapshot<T>(
    snapshot_result: Result<T, GrpcWorkspaceClientError>,
    close: impl Future<Output = Result<(), GrpcWorkspaceClientError>>,
) -> Result<T, SnapshotLoadError> {
    match snapshot_result {
        Ok(snapshot) => {
            close.await.map_err(SnapshotLoadError::Close)?;
            Ok(snapshot)
        }
        Err(primary) => {
            let close_error = close.await.err().map(|error| error.to_string());
            Err(SnapshotLoadError::Snapshot {
                primary,
                close_error,
            })
        }
    }
}

fn include_edges_with_known_endpoints(
    nodes: &BTreeMap<i64, StoredNode>,
    edges: Vec<StoredRel>,
) -> (BTreeMap<i64, StoredRel>, usize) {
    let included_node_ids = nodes.keys().copied().collect::<BTreeSet<_>>();
    let mut included = BTreeMap::new();
    let mut omitted = 0;
    for edge in edges {
        if included_node_ids.contains(&edge.from) && included_node_ids.contains(&edge.to) {
            included.insert(edge.id, edge);
        } else {
            omitted += 1;
        }
    }
    (included, omitted)
}

fn flight_deck_node(node: StoredNode) -> FlightDeckNode {
    FlightDeckNode {
        id: node.id.to_string(),
        model: node
            .labels
            .first()
            .cloned()
            .unwrap_or_else(|| "Node".into()),
        label: node_label(&node),
        props: node.props,
    }
}

fn flight_deck_edge(edge: StoredRel) -> FlightDeckEdge {
    FlightDeckEdge {
        id: edge.id.to_string(),
        model: edge.rel_type,
        from: edge.from.to_string(),
        to: edge.to.to_string(),
        props: edge.props,
    }
}

#[derive(Debug)]
enum SnapshotLoadError {
    Snapshot {
        primary: GrpcWorkspaceClientError,
        close_error: Option<String>,
    },
    Close(GrpcWorkspaceClientError),
}

#[derive(Debug)]
enum QueryLoadError {
    Query {
        primary: GrpcWorkspaceClientError,
        close_error: Option<String>,
    },
    Close(GrpcWorkspaceClientError),
    /// A filter value in the command does not fit its field.
    FilterValue(String),
}

#[derive(Debug)]
enum SelectLoadError {
    Select {
        primary: GrpcWorkspaceClientError,
        close_error: Option<String>,
    },
    Close(GrpcWorkspaceClientError),
    /// The select is wrong: a value that does not fit its field, a name the
    /// select does not define, a model the workspace does not have.
    Refused(String),
    /// The select reached a bound on its work. No rows are returned.
    OverBound(String),
}

impl fmt::Display for SelectLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Select {
                primary,
                close_error,
            } => {
                write!(f, "{primary}")?;
                if let Some(close_error) = close_error {
                    write!(
                        f,
                        "; additionally failed to close workspace handle after select error: {close_error}"
                    )?;
                }
                Ok(())
            }
            Self::Close(error) => write!(f, "failed to close workspace handle: {error}"),
            Self::Refused(message) | Self::OverBound(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for SelectLoadError {}

impl From<GrpcWorkspaceClientError> for SelectLoadError {
    fn from(error: GrpcWorkspaceClientError) -> Self {
        Self::Select {
            primary: error,
            close_error: None,
        }
    }
}

#[derive(Debug)]
enum FocusLoadError {
    Focus {
        primary: GrpcWorkspaceClientError,
        close_error: Option<String>,
    },
    Close(GrpcWorkspaceClientError),
    BadRequest(String),
    NotFound(String),
}

impl fmt::Display for FocusLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Focus {
                primary,
                close_error,
            } => {
                write!(f, "{primary}")?;
                if let Some(close_error) = close_error {
                    write!(
                        f,
                        "; additionally failed to close workspace handle after focus error: {close_error}"
                    )?;
                }
                Ok(())
            }
            Self::Close(error) => write!(f, "failed to close workspace handle: {error}"),
            Self::BadRequest(message) | Self::NotFound(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for FocusLoadError {}

impl From<GrpcWorkspaceClientError> for FocusLoadError {
    fn from(error: GrpcWorkspaceClientError) -> Self {
        Self::Focus {
            primary: error,
            close_error: None,
        }
    }
}

impl fmt::Display for QueryLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Query {
                primary,
                close_error,
            } => {
                write!(f, "{primary}")?;
                if let Some(close_error) = close_error {
                    write!(
                        f,
                        "; additionally failed to close workspace handle after query error: {close_error}"
                    )?;
                }
                Ok(())
            }
            Self::Close(error) => write!(f, "failed to close workspace handle: {error}"),
            Self::FilterValue(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for QueryLoadError {}

impl From<GrpcWorkspaceClientError> for QueryLoadError {
    fn from(error: GrpcWorkspaceClientError) -> Self {
        Self::Query {
            primary: error,
            close_error: None,
        }
    }
}

impl fmt::Display for SnapshotLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Snapshot {
                primary,
                close_error,
            } => {
                write!(f, "{primary}")?;
                if let Some(close_error) = close_error {
                    write!(
                        f,
                        "; additionally failed to close workspace handle after snapshot error: {close_error}"
                    )?;
                }
                Ok(())
            }
            Self::Close(error) => write!(f, "failed to close workspace handle: {error}"),
        }
    }
}

impl std::error::Error for SnapshotLoadError {}

impl From<GrpcWorkspaceClientError> for SnapshotLoadError {
    fn from(error: GrpcWorkspaceClientError) -> Self {
        Self::Snapshot {
            primary: error,
            close_error: None,
        }
    }
}

fn node_label(node: &StoredNode) -> String {
    let model = node.labels.first().map(String::as_str).unwrap_or("Node");
    let identifying_value = ["name", "title", "path", "question", "text"]
        .into_iter()
        .find_map(|field| node.props.get(field))
        .and_then(|value| value.as_str());

    match identifying_value {
        Some(value) => format!("{model}: {value}"),
        None => format!("{model} #{}", node.id),
    }
}

fn configured_flight_deck_allowed_origins() -> Result<Vec<HeaderValue>, String> {
    let raw = std::env::var("GRM_FLIGHT_DECK_ALLOWED_ORIGINS")
        .unwrap_or_else(|_| DEFAULT_FLIGHT_DECK_ALLOWED_ORIGINS.into());
    parse_flight_deck_allowed_origins(&raw)
}

fn parse_flight_deck_allowed_origins(raw: &str) -> Result<Vec<HeaderValue>, String> {
    let origins = raw
        .split(',')
        .map(str::trim)
        .filter(|origin| !origin.is_empty())
        .map(|origin| {
            HeaderValue::from_str(origin)
                .map_err(|_| format!("invalid allowed flight-deck origin '{origin}'"))
        })
        .collect::<Result<Vec<_>, _>>()?;

    if origins.is_empty() {
        return Err("at least one flight-deck UI origin must be allowed".into());
    }

    Ok(origins)
}

fn flight_deck_cors_layer(allowed_origins: Vec<HeaderValue>) -> CorsLayer {
    let allowed_origins = Arc::new(allowed_origins);
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _request_parts| {
            origin_is_allowed(origin, allowed_origins.as_ref())
        }))
        .allow_methods([Method::GET, Method::POST])
        .allow_headers([CONTENT_TYPE])
}

fn origin_is_allowed(origin: &HeaderValue, allowed_origins: &[HeaderValue]) -> bool {
    allowed_origins.iter().any(|allowed| allowed == origin)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let grpc_endpoint =
        std::env::var("GRM_SERVICE_ENDPOINT").unwrap_or_else(|_| "http://127.0.0.1:50051".into());
    let bind = std::env::var("GRM_FLIGHT_DECK_GATEWAY_BIND")
        .or_else(|_| std::env::var("GRM_FLIGHT_DECK_HTTP_BIND"))
        .unwrap_or_else(|_| "127.0.0.1:3001".into())
        .parse::<SocketAddr>()?;
    let cors = flight_deck_cors_layer(
        configured_flight_deck_allowed_origins()
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?,
    );
    let app = Router::new()
        .route("/api/security/status", get(security_status))
        .route("/api/security/audit/status", get(security_audit_status))
        .route("/api/workspaces/:workspace/snapshot", get(snapshot))
        .route(
            "/api/workspaces/:workspace/summary",
            get(workspace_overview),
        )
        .route(
            "/api/workspaces/:workspace/visual-projection",
            get(visual_projection),
        )
        .route("/api/workspaces/:workspace/query", post(query_command))
        .route("/api/workspaces/:workspace/select", post(select_rows))
        .route("/api/workspaces/:workspace/focus", get(focus))
        .with_state(AppState {
            grpc_endpoint: grpc_endpoint.into(),
        })
        .layer(cors);

    let listener = tokio::net::TcpListener::bind(bind).await?;
    println!("GRM flight-deck HTTP adapter listening on http://{bind}");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use grm_rs::{StoredNode, StoredRel};
    use grm_service_api::{GrpcTlsConfigError, GrpcWorkspaceClientError};
    use serde_json::json;

    use super::{
        FlightDeckSchemaEdgeModel, FlightDeckSchemaField, FlightDeckSchemaNodeModel,
        close_after_snapshot, default_visual_projection, flight_deck_edge, flight_deck_node,
        flight_deck_security_audit_status, flight_deck_security_status,
        include_edges_with_known_endpoints, node_label, origin_is_allowed,
        parse_flight_deck_allowed_origins, redacted_gateway_error, redacted_gateway_log_message,
    };

    #[test]
    fn node_label_prefers_a_semantic_lookup_field() {
        let node = StoredNode {
            id: 7,
            labels: vec!["Decision".into()],
            props: BTreeMap::from([("title".into(), json!("Use typed operations"))]),
        };

        assert_eq!(node_label(&node), "Decision: Use typed operations");
    }

    #[test]
    fn node_label_falls_back_to_model_and_id() {
        let node = StoredNode {
            id: 9,
            labels: vec!["Decision".into()],
            props: BTreeMap::new(),
        };

        assert_eq!(node_label(&node), "Decision #9");
    }

    #[test]
    fn flight_deck_ids_are_serialized_as_strings() {
        let node = flight_deck_node(StoredNode {
            id: i64::MAX,
            labels: vec!["LargeId".into()],
            props: BTreeMap::new(),
        });
        let edge = flight_deck_edge(StoredRel {
            id: i64::MAX - 1,
            rel_type: "LINKS".into(),
            from: i64::MAX - 2,
            to: i64::MAX - 3,
            props: BTreeMap::new(),
        });

        assert_eq!(node.id, i64::MAX.to_string());
        assert_eq!(edge.id, (i64::MAX - 1).to_string());
        assert_eq!(edge.from, (i64::MAX - 2).to_string());
        assert_eq!(edge.to, (i64::MAX - 3).to_string());
    }

    #[test]
    fn omitted_edges_count_edges_outside_the_bounded_node_set() {
        let nodes = BTreeMap::from([
            (
                1,
                StoredNode {
                    id: 1,
                    labels: vec!["User".into()],
                    props: BTreeMap::new(),
                },
            ),
            (
                2,
                StoredNode {
                    id: 2,
                    labels: vec!["Post".into()],
                    props: BTreeMap::new(),
                },
            ),
        ]);
        let edges = vec![
            StoredRel {
                id: 10,
                rel_type: "Authored".into(),
                from: 1,
                to: 2,
                props: BTreeMap::new(),
            },
            StoredRel {
                id: 11,
                rel_type: "Authored".into(),
                from: 1,
                to: 99,
                props: BTreeMap::new(),
            },
        ];

        let (included, omitted) = include_edges_with_known_endpoints(&nodes, edges);

        assert_eq!(included.keys().copied().collect::<Vec<_>>(), vec![10]);
        assert_eq!(omitted, 1);
    }

    #[tokio::test]
    async fn close_is_attempted_after_snapshot_error_without_hiding_primary_error() {
        let primary = GrpcWorkspaceClientError::MissingField("schema");
        let close = async { Err(GrpcWorkspaceClientError::UnexpectedResponse("close")) };

        let error = close_after_snapshot(Err::<super::FlightDeckSnapshot, _>(primary), close)
            .await
            .expect_err("snapshot error should be returned");
        let message = error.to_string();

        assert!(message.contains("schema"));
        assert!(message.contains("additionally failed to close workspace handle"));
        assert!(message.contains("close"));
    }

    #[tokio::test]
    async fn close_error_after_success_is_reported() {
        let snapshot = super::FlightDeckSnapshot {
            workspace: "demo".into(),
            summary: super::FlightDeckWorkspaceSummary {
                workspace: "demo".into(),
                backend: "test".into(),
                full_workspace: super::FlightDeckWorkspaceTotals {
                    node_count: 0,
                    edge_count: 0,
                    node_model_count: 0,
                    edge_model_count: 0,
                    node_counts: BTreeMap::new(),
                    edge_counts: BTreeMap::new(),
                },
                loaded_snapshot: super::FlightDeckSnapshotTotals {
                    node_count: 0,
                    edge_count: 0,
                    node_counts: BTreeMap::new(),
                    edge_counts: BTreeMap::new(),
                },
                completeness: super::FlightDeckSnapshotCompleteness {
                    model_limit: 1,
                    truncated_node_models: Vec::new(),
                    truncated_edge_models: Vec::new(),
                    omitted_edges: 0,
                    complete: true,
                    reason: None,
                },
            },
            node_models: Vec::new(),
            edge_models: Vec::new(),
            schema_node_models: Vec::new(),
            schema_edge_models: Vec::new(),
            schema_edges: Vec::new(),
            nodes: Vec::new(),
            edges: Vec::new(),
            model_limit: 1,
            omitted_edges: 0,
            partial_reason: None,
        };
        let close = async { Err(GrpcWorkspaceClientError::UnexpectedResponse("close")) };

        let error = close_after_snapshot(Ok(snapshot), close)
            .await
            .expect_err("close error should be returned");

        assert!(
            error
                .to_string()
                .contains("failed to close workspace handle")
        );
    }

    #[test]
    fn default_visual_projection_is_deterministic_advisory_json() {
        let projection = default_visual_projection(
            "flight-deck-demo".into(),
            vec![FlightDeckSchemaNodeModel {
                name: "WorkSlice".into(),
                id_field: "workSliceId".into(),
                fields: vec![
                    FlightDeckSchemaField {
                        name: "title".into(),
                        value_type: "string".into(),
                        required: true,
                    },
                    FlightDeckSchemaField {
                        name: "status".into(),
                        value_type: "string".into(),
                        required: false,
                    },
                ],
            }],
            vec![FlightDeckSchemaEdgeModel {
                name: "HAS_WORK_SLICE".into(),
                from_model: "RoadmapItem".into(),
                to_model: "WorkSlice".into(),
                id_field: "hasWorkSliceId".into(),
                fields: vec![FlightDeckSchemaField {
                    name: "reason".into(),
                    value_type: "string".into(),
                    required: false,
                }],
            }],
            25,
            "runtime_schema_metadata",
        );

        assert!(projection.provenance.advisory);
        assert_eq!(
            projection.provenance.generated_from,
            "runtime_schema_metadata"
        );
        assert_eq!(projection.node_models[0].label, "work slice");
        assert_eq!(projection.node_models[0].glyph, "plan");
        assert_eq!(
            projection.node_models[0].detail_fields,
            vec!["workSliceId", "title", "status"]
        );
        assert_eq!(projection.edge_models[0].label, "has work slice");
        assert_eq!(projection.edge_models[0].direction_emphasis, "directed");

        let serialized = serde_json::to_value(&projection).expect("projection serializes");
        assert_eq!(
            serialized["nodeModels"][0]["colorToken"],
            projection.node_models[0].color_token
        );
        assert_eq!(
            serialized["schemaLayout"]["groupBy"],
            "node-model,edge-model,relationship-endpoints"
        );
    }

    #[test]
    fn security_status_serializes_safe_profile_metadata() {
        let status = flight_deck_security_status(super::proto::SecurityStatusResponse {
            security_profile: super::proto::SecurityProfile::Secured as i32,
            identity_status: super::proto::SecurityIdentityStatus::AuthenticatedPrincipal as i32,
            principal: Some(super::proto::SecurityPrincipal {
                issuer: "local-admin".into(),
                subject: "admin-1".into(),
            }),
            authentication_method: "mtls-certificate".into(),
            policy_version: "secured-local-policy-v1".into(),
        });

        assert_eq!(status.security_profile, "secured");
        assert_eq!(status.identity_status, "authenticated_principal");
        assert_eq!(
            status.principal,
            Some(super::FlightDeckPrincipal {
                issuer: "local-admin".into(),
                subject: "admin-1".into(),
            })
        );
        assert_eq!(
            status.authentication_method.as_deref(),
            Some("mtls-certificate")
        );
        assert_eq!(
            status.policy_version.as_deref(),
            Some("secured-local-policy-v1")
        );
    }

    #[test]
    fn security_audit_status_serializes_bounded_recent_evidence() {
        let status = flight_deck_security_audit_status(super::proto::SecurityAuditStatusResponse {
            security_profile: super::proto::SecurityProfile::Secured as i32,
            audit_mode: super::proto::SecurityAuditMode::Mandatory as i32,
            sink_health: super::proto::SecurityAuditSinkHealth::Healthy as i32,
            mandatory_audit_available: true,
            retained_event_count: 7,
            recent_event_count: 1,
            retention_max_events: 256,
            retention_max_bytes: 262_144,
            retention_max_age_seconds: 86_400,
            future_dated_record_count: 0,
            last_recovery_status_code: "ok".into(),
            recent_events: vec![super::proto::SecurityAuditEventSummary {
                timestamp: "123.000Z".into(),
                request_id: 3,
                service_sequence: 9,
                stage: super::proto::SecurityAuditStage::Authorization as i32,
                decision: super::proto::SecurityAuditDecision::Allow as i32,
                reason_code: "explicit_policy_allow".into(),
                principal: Some(super::proto::SecurityAuditPrincipal {
                    issuer: "local-admin".into(),
                    subject: "admin-1".into(),
                    authentication_method: "mtls-certificate".into(),
                }),
                policy_version: "secured-local-policy-v1".into(),
                operation_family: "audit.inspect".into(),
                workspace: "service".into(),
                runtime_outcome: super::proto::SecurityAuditRuntimeOutcome::NotReached as i32,
                durability_outcome: super::proto::SecurityAuditDurabilityOutcome::NotApplicable
                    as i32,
                delivery_outcome: super::proto::SecurityAuditDeliveryOutcome::NotReached as i32,
            }],
        });

        assert_eq!(status.security_profile, "secured");
        assert_eq!(status.audit_mode, "mandatory");
        assert_eq!(status.sink_health, "healthy");
        assert!(status.mandatory_audit_available);
        assert_eq!(status.recent_events[0].stage, "authorization");
        assert_eq!(
            status.recent_events[0].operation_family.as_deref(),
            Some("audit.inspect")
        );
        assert_eq!(
            status.recent_events[0].authentication_method.as_deref(),
            Some("mtls-certificate")
        );
    }

    #[test]
    fn public_gateway_errors_do_not_include_local_tls_paths() {
        let path = PathBuf::from("/home/operator/.grm/secured-local/admin-1.key");
        let error = GrpcWorkspaceClientError::TlsConfig(GrpcTlsConfigError::ReadFile {
            path: path.clone(),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "missing test file"),
        });

        let (status, body) = redacted_gateway_error("security status", &error);
        let log = redacted_gateway_log_message("security status");

        assert_eq!(status, super::StatusCode::BAD_GATEWAY);
        assert_eq!(body, "failed to load security status from GRM service");
        assert!(!body.contains(path.to_string_lossy().as_ref()));
        assert!(!body.contains("admin-1.key"));
        assert!(!body.contains("GRM_SERVICE_TLS_CLIENT_KEY"));
        assert!(!log.contains(path.to_string_lossy().as_ref()));
        assert!(!log.contains("admin-1.key"));
        assert!(!log.contains("GRM_SERVICE_TLS_CLIENT_KEY"));
    }

    #[test]
    fn default_cors_origins_allow_local_flight_deck_ui_only() {
        let origins = parse_flight_deck_allowed_origins(super::DEFAULT_FLIGHT_DECK_ALLOWED_ORIGINS)
            .expect("default origins should parse");
        let vite_origin = super::HeaderValue::from_static("http://127.0.0.1:8081");
        let gateway_origin = super::HeaderValue::from_static("http://127.0.0.1:3001");
        let hostile_origin = super::HeaderValue::from_static("https://attacker.example");

        assert!(origin_is_allowed(&vite_origin, &origins));
        assert!(origin_is_allowed(&gateway_origin, &origins));
        assert!(!origin_is_allowed(&hostile_origin, &origins));
    }

    #[test]
    fn configured_cors_origins_do_not_grant_unlisted_origins() {
        let origins =
            parse_flight_deck_allowed_origins("http://127.0.0.1:8081,http://localhost:8081")
                .expect("configured origins should parse");
        let allowed_origin = super::HeaderValue::from_static("http://localhost:8081");
        let disallowed_origin = super::HeaderValue::from_static("http://evil.localhost:8081");

        assert!(origin_is_allowed(&allowed_origin, &origins));
        assert!(!origin_is_allowed(&disallowed_origin, &origins));
    }

    #[test]
    fn cors_origin_configuration_rejects_empty_or_invalid_values() {
        let empty_error = parse_flight_deck_allowed_origins(" , ")
            .expect_err("empty origin configuration should be rejected");
        let invalid_error = parse_flight_deck_allowed_origins("http://127.0.0.1:8081\nbad")
            .expect_err("invalid origin should be rejected");

        assert!(empty_error.contains("at least one"));
        assert!(invalid_error.contains("invalid allowed flight-deck origin"));
    }

    #[test]
    fn parses_node_find_command_into_a_bounded_typed_request() {
        let parsed =
            super::parse_read_only_query_command("node.find WorkSlice status=active limit=25", 50)
                .expect("node.find should parse");

        assert_eq!(parsed.kind, super::FlightDeckQueryKind::Query);
        match parsed.plan {
            super::FlightDeckQueryPlan::NodeFind(request) => {
                assert_eq!(request.model, "WorkSlice");
                assert_eq!(request.limit, Some(25));
                assert_eq!(request.predicates.len(), 1);
            }
            super::FlightDeckQueryPlan::EdgeFind(_) => panic!("expected node.find"),
        }
    }

    #[test]
    fn parses_session_profile_edge_find_into_a_typed_request() {
        let parsed = super::parse_read_only_query_command(
            "session.profile edge.find HAS_WORK_SLICE from=13 limit=5",
            50,
        )
        .expect("profile edge.find should parse");

        assert_eq!(parsed.kind, super::FlightDeckQueryKind::Profile);
        match parsed.plan {
            super::FlightDeckQueryPlan::EdgeFind(request) => {
                assert_eq!(request.model, "HAS_WORK_SLICE");
                assert_eq!(request.from, Some(13));
                assert_eq!(request.limit, Some(5));
            }
            super::FlightDeckQueryPlan::NodeFind(_) => panic!("expected edge.find"),
        }
    }

    #[test]
    fn rejects_write_and_cypher_like_commands_before_service_execution() {
        let write_error = super::parse_read_only_query_command("node.delete WorkSlice 573", 50)
            .expect_err("write command should be rejected");
        let cypher_error = super::parse_read_only_query_command("MATCH (n) RETURN n LIMIT 5", 50)
            .expect_err("Cypher-like command should be rejected");

        assert!(write_error.contains("write"));
        assert!(cypher_error.contains("Cypher"));
    }

    #[test]
    fn rejects_deferred_node_find_edge_return() {
        let error = super::parse_read_only_query_command(
            "node.find WorkSlice via=out:HAS_WORK_SLICE:AcceptanceCriteria return=edge",
            50,
        )
        .expect_err("return=edge should be deferred");

        assert!(error.contains("return=edge"));
    }

    #[test]
    fn a_select_is_read_into_a_typed_request_with_bounded_rows() {
        let typed = super::bounded_select(serde_json::json!({
            "select": {
                "model": "WorkSlice",
                "filters": {"status": "active"},
                "columns": [{"var": "root", "field": "title"}],
            },
            "limit": 25,
        }))
        .expect("structured arguments should be read");
        assert_eq!(typed.request.model, "WorkSlice");
        assert_eq!(typed.request.predicates.len(), 1);
        assert_eq!(typed.row_limit, 25);

        // The select's own limit is kept, and its offset is capped.
        let own = super::bounded_select(serde_json::json!({
            "select": {
                "model": "WorkSlice",
                "columns": [{"var": "root"}],
                "limit": 7,
                "offset": 900_000,
            },
            "limit": 25,
        }))
        .expect("a select");
        assert_eq!(own.row_limit, 7);
        assert_eq!(own.request.offset, Some(super::MAX_QUERY_OFFSET));

        for limit in [serde_json::Value::Null, serde_json::json!(99_999_999)] {
            let select = super::bounded_select(serde_json::json!({
                "select": {"model": "WorkSlice", "columns": [{"var": "root"}], "limit": limit},
            }))
            .expect("a select");
            assert!(select.row_limit <= super::MAX_SELECT_ROW_LIMIT);
            assert_eq!(select.request.limit, Some(select.row_limit));
        }
    }

    #[test]
    fn the_select_endpoint_takes_structured_arguments_and_no_text() {
        let select = serde_json::json!({"model": "A", "columns": [{"var": "root"}]});
        for (body, expected) in [
            (serde_json::json!({}), "takes the typed select"),
            (
                serde_json::json!("select A return=root"),
                "takes the typed select",
            ),
            (
                serde_json::json!({"command": "select A return=root"}),
                "unexpected \"command\"",
            ),
            (
                serde_json::json!({"select": select, "command": "select A return=root"}),
                "unexpected \"command\"",
            ),
            (
                serde_json::json!({"select": select, "query": "MATCH (n) RETURN n"}),
                "unexpected \"query\"",
            ),
            (
                serde_json::json!({"select": "select A return=root"}),
                "invalid select arguments",
            ),
            (
                serde_json::json!({"select": {"model": "A", "cypher": "MATCH (n) RETURN n"}}),
                "invalid select arguments",
            ),
            (
                serde_json::json!({"select": select, "limit": "many"}),
                "\"limit\" must be a non-negative integer",
            ),
        ] {
            let error =
                super::bounded_select(body.clone()).expect_err("the body should be refused");
            assert!(error.contains(expected), "{body}: {error}");
        }
        let no_text = super::bounded_select(serde_json::json!({"command": "select A"}))
            .expect_err("a command line is refused");
        assert!(no_text.contains("no command line"), "{no_text}");
    }
}
