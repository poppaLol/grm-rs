use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::batch::{SessionBatchOp, SessionBatchParams, SessionBatchResponse};
use super::parser::QueryTerm;
use super::select::{SelectRequest, SelectResponse};
use super::value_typing::split_filter_key;
use crate::{
    CompareOp, DurableOperation, GrmError, Result, RuntimeField, RuntimeNodeModel, RuntimeRelModel,
    RuntimeValueType, StoredNode, StoredRel,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "request", rename_all = "snake_case")]
pub enum RuntimeRequest {
    Schema(SchemaRequest),
    Node(NodeRequest),
    Edge(EdgeRequest),
    Query(QueryRequest),
    Explain(ExplainRequest),
    Profile(ProfileRequest),
    Batch(BatchRequest),
    Admin(AdminRequest),
    /// A typed select: a traversal that returns rows of columns. A read, like
    /// a find; see [`crate::runtime::select`].
    Select(SelectRequest),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "response", rename_all = "snake_case")]
pub enum RuntimeResponse {
    Schema(SchemaResponse),
    Node(NodeResponse),
    Edge(EdgeResponse),
    Explain(Value),
    Profile(Value),
    Batch(RuntimeBatchResponse),
    Summary(RuntimeSummaryResponse),
    Select(SelectResponse),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeDispatchOutcome {
    pub response: RuntimeResponse,
    #[serde(default)]
    pub durable_ops: Vec<DurableOperation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeBatchResponse {
    pub value: Value,
    pub should_persist: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeModelCount {
    pub model: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeSummaryResponse {
    pub node_count: u64,
    pub edge_count: u64,
    pub node_model_count: u64,
    pub edge_model_count: u64,
    pub backend: String,
    pub node_counts: Vec<RuntimeModelCount>,
    pub edge_counts: Vec<RuntimeModelCount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "snake_case")]
pub enum SchemaRequest {
    DefineNode(DefineNodeRequest),
    DefineEdge(DefineEdgeRequest),
    List,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", content = "result", rename_all = "snake_case")]
pub enum SchemaResponse {
    DefineNode(RuntimeNodeModel),
    DefineEdge(RuntimeRelModel),
    List(RuntimeSchemaListResponse),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeSchemaListResponse {
    pub node_models: Vec<RuntimeNodeModel>,
    pub edge_models: Vec<RuntimeRelModel>,
    pub backend_id_type: crate::BackendIdType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "snake_case")]
pub enum NodeRequest {
    Create(NodeCreateRequest),
    Update(NodeUpdateRequest),
    Delete(NodeDeleteRequest),
    Find(NodeFindRequest),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", content = "result", rename_all = "snake_case")]
pub enum NodeResponse {
    Create(StoredNode),
    Update(StoredNode),
    Delete(RuntimeDelete),
    Find(RuntimeNodeFindResultResponse),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "snake_case")]
pub enum EdgeRequest {
    Create(EdgeCreateRequest),
    Update(EdgeUpdateRequest),
    Delete(EdgeDeleteRequest),
    Find(EdgeFindRequest),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", content = "result", rename_all = "snake_case")]
pub enum EdgeResponse {
    Create(StoredRel),
    Update(StoredRel),
    Delete(RuntimeDelete),
    Find(RuntimeEdgeFindResponse),
}

#[derive(Debug, Clone)]
pub struct RuntimeOperationOutcome<T> {
    pub value: T,
    pub durable_op: DurableOperation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDelete {
    pub model: String,
    pub id: i64,
}

pub type RuntimeNodeOutcome = RuntimeOperationOutcome<StoredNode>;
pub type RuntimeEdgeOutcome = RuntimeOperationOutcome<StoredRel>;
pub type RuntimeNodeDeleteOutcome = RuntimeOperationOutcome<RuntimeDelete>;
pub type RuntimeEdgeDeleteOutcome = RuntimeOperationOutcome<RuntimeDelete>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeNodeFindResponse {
    pub model: String,
    pub nodes: Vec<StoredNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeNodeFindResultResponse {
    pub model: String,
    pub nodes: Vec<StoredNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<StoredRel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeEdgeFindResponse {
    pub model: String,
    pub edges: Vec<StoredRel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "request", rename_all = "snake_case")]
pub enum QueryRequest {
    NodeFind(NodeFindRequest),
    EdgeFind(EdgeFindRequest),
    Traversal(TraversalRequest),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DefineNodeRequest {
    pub name: String,
    pub id_field: String,
    #[serde(default)]
    pub fields: Vec<FieldSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DefineEdgeRequest {
    pub name: String,
    pub from_model: String,
    pub to_model: String,
    pub id_field: String,
    #[serde(default)]
    pub fields: Vec<FieldSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldSpec {
    pub name: String,
    #[serde(rename = "type")]
    pub value_type: FieldValueType,
    pub required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldValueType {
    String,
    Int,
    Float,
    Bool,
    Bytes,
    Decimal,
    Date,
    DateTime,
    Duration,
    Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeCreateRequest {
    pub model: String,
    #[serde(default)]
    pub props: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeUpdateRequest {
    pub model: String,
    pub id: i64,
    #[serde(default)]
    pub props: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeDeleteRequest {
    pub model: String,
    pub id: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NodeFindRequest {
    pub model: String,
    #[serde(default)]
    pub predicates: Vec<PropertyPredicate>,
    #[serde(default)]
    pub end_predicates: Vec<PropertyPredicate>,
    #[serde(default)]
    pub edge_predicates: Vec<PropertyPredicate>,
    #[serde(default)]
    pub traversals: Vec<TraversalStepRequest>,
    #[serde(default)]
    pub order: Vec<OrderSpec>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub return_mode: Option<TraversalReturn>,
}

impl NodeFindRequest {
    /// Build a structured request from the legacy/simple filter-map shape used by adapters.
    ///
    /// This preserves MCP/Python compatibility for keys like `age>`, `title~`, and
    /// `order="age:asc"`. Future service boundaries should construct `NodeFindRequest`
    /// directly with `predicates`, `order`, `limit`, `offset`, and `id`.
    pub fn from_adapter_filter_values(
        model: impl Into<String>,
        filters: BTreeMap<String, Value>,
    ) -> Result<Self> {
        let mut request = Self {
            model: model.into(),
            ..Default::default()
        };

        for (raw_key, value) in filters {
            push_node_find_adapter_value(&mut request, raw_key, value)?;
        }

        Ok(request)
    }

    /// Build a structured request from CLI/session-style key/value terms.
    ///
    /// Unlike a map-shaped adapter filter, this preserves repeated `via=` terms for
    /// multi-hop traversals while still producing the canonical structured request.
    pub fn from_adapter_query_terms(
        model: impl Into<String>,
        terms: impl IntoIterator<Item = QueryTerm>,
    ) -> Result<Self> {
        let mut request = Self {
            model: model.into(),
            ..Default::default()
        };

        for term in terms {
            push_node_find_adapter_value(&mut request, term.key, Value::String(term.value))?;
        }

        Ok(request)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeCreateRequest {
    pub model: String,
    pub from: i64,
    pub to: i64,
    #[serde(default)]
    pub props: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeUpdateRequest {
    pub model: String,
    pub id: i64,
    #[serde(default)]
    pub props: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeDeleteRequest {
    pub model: String,
    pub id: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EdgeFindRequest {
    pub model: String,
    #[serde(default)]
    pub predicates: Vec<PropertyPredicate>,
    #[serde(default)]
    pub order: Vec<OrderSpec>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub from: Option<i64>,
    #[serde(default)]
    pub to: Option<i64>,
}

impl EdgeFindRequest {
    /// Build a structured request from the legacy/simple filter-map shape used by adapters.
    ///
    /// This preserves MCP/Python compatibility for keys like `year>`, `from`, `to`,
    /// and `order="year:desc"`. Future service boundaries should construct
    /// `EdgeFindRequest` directly with `predicates`, `order`, `limit`, `offset`,
    /// `id`, `from`, and `to`.
    pub fn from_adapter_filter_values(
        model: impl Into<String>,
        filters: BTreeMap<String, Value>,
    ) -> Result<Self> {
        let mut request = Self {
            model: model.into(),
            ..Default::default()
        };

        for (raw_key, value) in filters {
            let raw_value = value_to_raw(&value)?;
            match raw_key.as_str() {
                "format" => {}
                "limit" => request.limit = Some(parse_usize_value(&raw_value, "limit")?),
                "offset" => request.offset = Some(parse_usize_value(&raw_value, "offset")?),
                "order" => request.order = parse_order_value(&raw_value)?,
                "id" => request.id = Some(parse_i64_value(&raw_value, "id")?),
                "from" => request.from = Some(parse_i64_value(&raw_value, "from")?),
                "to" => request.to = Some(parse_i64_value(&raw_value, "to")?),
                _ => {
                    let (field, op) = split_filter_key(&raw_key);
                    if field == "id" || field == "from" || field == "to" {
                        return Err(GrmError::Constraint(format!(
                            "special filter '{field}' only supports '='"
                        )));
                    }
                    request.predicates.push(PropertyPredicate {
                        field: field.to_string(),
                        op,
                        value,
                    });
                }
            }
        }

        Ok(request)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraversalRequest {
    pub root: NodeFindRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraversalStepRequest {
    pub direction: TraversalDirection,
    pub edge_model: Option<String>,
    pub end_model: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraversalDirection {
    Out,
    In,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraversalReturn {
    End,
    Root,
    Edge,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PropertyPredicate {
    pub field: String,
    #[serde(default)]
    pub op: PredicateOp,
    pub value: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PredicateOp {
    #[default]
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    Contains,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderSpec {
    pub field: String,
    pub direction: OrderDirection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderDirection {
    Asc,
    Desc,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExplainRequest {
    pub query: QueryRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileRequest {
    pub query: QueryRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchRequest {
    #[serde(default = "default_batch_atomic")]
    pub atomic: bool,
    #[serde(default)]
    pub allow_deletes: bool,
    #[serde(default = "default_batch_response")]
    pub response: SessionBatchResponse,
    pub ops: Vec<SessionBatchOp>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "snake_case")]
pub enum AdminRequest {
    Save(SaveRequest),
    Load(LoadRequest),
    Export(ExportRequest),
    Import(ImportRequest),
    SchemaList,
    IndexList,
    Summary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveRequest {
    pub format: DurabilityFormat,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadRequest {
    pub format: DurabilityFormat,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportRequest {
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportRequest {
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DurabilityFormat {
    Json,
    Binary,
}

impl From<PredicateOp> for CompareOp {
    fn from(op: PredicateOp) -> Self {
        match op {
            PredicateOp::Eq => Self::Eq,
            PredicateOp::Ne => Self::Ne,
            PredicateOp::Gt => Self::Gt,
            PredicateOp::Ge => Self::Ge,
            PredicateOp::Lt => Self::Lt,
            PredicateOp::Le => Self::Le,
            PredicateOp::Contains => Self::Contains,
        }
    }
}

impl From<FieldValueType> for RuntimeValueType {
    fn from(value_type: FieldValueType) -> Self {
        match value_type {
            FieldValueType::String => Self::String,
            FieldValueType::Int => Self::Int,
            FieldValueType::Float => Self::Float,
            FieldValueType::Bool => Self::Bool,
            FieldValueType::Bytes => Self::Bytes,
            FieldValueType::Decimal => Self::Decimal,
            FieldValueType::Date => Self::Date,
            FieldValueType::DateTime => Self::DateTime,
            FieldValueType::Duration => Self::Duration,
            FieldValueType::Uuid => Self::Uuid,
        }
    }
}

impl TryFrom<FieldSpec> for RuntimeField {
    type Error = GrmError;

    fn try_from(field: FieldSpec) -> Result<Self> {
        Ok(Self {
            name: field.name,
            value_type: field.value_type.into(),
            required: field.required,
        })
    }
}

impl From<BatchRequest> for SessionBatchParams {
    fn from(request: BatchRequest) -> Self {
        Self {
            atomic: request.atomic,
            allow_deletes: request.allow_deletes,
            response: request.response,
            ops: request.ops,
        }
    }
}

fn default_batch_atomic() -> bool {
    true
}

fn default_batch_response() -> SessionBatchResponse {
    SessionBatchResponse::Summary
}

fn parse_order_value(raw: &str) -> Result<Vec<OrderSpec>> {
    let mut order = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for segment in raw.split(',') {
        let Some((field, direction)) = segment.split_once(':') else {
            return Err(GrmError::Constraint(
                "order must use order=<field>:asc|desc[,<field>:asc|desc ...]".into(),
            ));
        };
        if !seen.insert(field.to_string()) {
            return Err(GrmError::Constraint(format!(
                "duplicate order field '{field}'"
            )));
        }
        let direction = match direction {
            "asc" => OrderDirection::Asc,
            "desc" => OrderDirection::Desc,
            _ => {
                return Err(GrmError::Constraint(
                    "order direction must be asc or desc".into(),
                ));
            }
        };
        order.push(OrderSpec {
            field: field.to_string(),
            direction,
        });
    }
    Ok(order)
}

fn push_node_find_adapter_value(
    request: &mut NodeFindRequest,
    raw_key: String,
    value: Value,
) -> Result<()> {
    let raw_value = value_to_raw(&value)?;
    match raw_key.as_str() {
        "format" => {}
        "limit" => request.limit = Some(parse_usize_value(&raw_value, "limit")?),
        "offset" => request.offset = Some(parse_usize_value(&raw_value, "offset")?),
        "order" => request.order = parse_order_value(&raw_value)?,
        "id" => request.id = Some(parse_i64_value(&raw_value, "id")?),
        "via" => request.traversals.push(parse_traversal_value(&raw_value)?),
        "return" => request.return_mode = Some(parse_traversal_return_value(&raw_value)?),
        _ if raw_key.starts_with("end.") => {
            let inner = raw_key.trim_start_matches("end.");
            let (field, op) = split_filter_key(inner);
            request.end_predicates.push(PropertyPredicate {
                field: field.to_string(),
                op,
                value,
            });
        }
        _ if raw_key.starts_with("edge.") || raw_key.starts_with("rel.") => {
            let inner = raw_key
                .strip_prefix("edge.")
                .or_else(|| raw_key.strip_prefix("rel."))
                .unwrap_or(raw_key.as_str());
            let (field, op) = split_filter_key(inner);
            request.edge_predicates.push(PropertyPredicate {
                field: field.to_string(),
                op,
                value,
            });
        }
        _ => {
            let (field, op) = split_filter_key(&raw_key);
            if field == "id" {
                return Err(GrmError::Constraint(
                    "backend id filter 'id' only supports '='".into(),
                ));
            }
            request.predicates.push(PropertyPredicate {
                field: field.to_string(),
                op,
                value,
            });
        }
    }

    Ok(())
}

fn parse_traversal_value(raw: &str) -> Result<TraversalStepRequest> {
    let parts = raw.split(':').collect::<Vec<_>>();
    if parts.len() != 3 {
        return Err(GrmError::Constraint(
            "via must use via=<out|in|both>:<LinkName|*>:<EndModel>".into(),
        ));
    }
    traversal_step_from_parts(parts[0], parts[1], parts[2])
}

/// One traversal step from the three parts of a `via` value: the direction,
/// the link (`*` for the one link that joins the two models) and the end
/// model.
pub(super) fn traversal_step_from_parts(
    direction: &str,
    link: &str,
    end_model: &str,
) -> Result<TraversalStepRequest> {
    let direction = match direction {
        "out" | "outgoing" => TraversalDirection::Out,
        "in" | "incoming" => TraversalDirection::In,
        "both" => TraversalDirection::Both,
        _ => {
            return Err(GrmError::Constraint(
                "via direction must be one of: out, in, both".into(),
            ));
        }
    };
    let edge_model = match link {
        "*" => None,
        "" => {
            return Err(GrmError::Constraint(
                "via link model cannot be empty".into(),
            ));
        }
        link => Some(link.to_string()),
    };
    if end_model.is_empty() {
        return Err(GrmError::Constraint("via end model cannot be empty".into()));
    }

    Ok(TraversalStepRequest {
        direction,
        edge_model,
        end_model: end_model.to_string(),
    })
}

fn parse_traversal_return_value(raw: &str) -> Result<TraversalReturn> {
    match raw {
        "end" => Ok(TraversalReturn::End),
        "root" => Ok(TraversalReturn::Root),
        "edge" | "rel" => Ok(TraversalReturn::Edge),
        _ => Err(GrmError::Constraint(
            "return must be one of: root, end, edge".into(),
        )),
    }
}

pub(super) fn parse_usize_value(raw: &str, field: &str) -> Result<usize> {
    raw.trim()
        .parse::<usize>()
        .map_err(|_| GrmError::Constraint(format!("{field} must be a non-negative integer")))
}

pub(super) fn parse_i64_value(raw: &str, field: &str) -> Result<i64> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| GrmError::Constraint(format!("{field} must be an int id")))
}

fn value_to_raw(value: &Value) -> Result<String> {
    match value {
        Value::String(value) => Ok(value.clone()),
        Value::Number(value) => Ok(value.to_string()),
        Value::Bool(value) => Ok(value.to_string()),
        Value::Object(_) if crate::typed_value_payload(value).is_some() => {
            Ok(crate::typed_value_payload(value)
                .unwrap_or_default()
                .to_string())
        }
        Value::Null => Err(GrmError::Constraint(
            "null property values are not supported by runtime operations".into(),
        )),
        Value::Array(_) | Value::Object(_) => Err(GrmError::Constraint(
            "structured property values are not supported by runtime operations".into(),
        )),
    }
}
