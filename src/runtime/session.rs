use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::autocommit::{Autocommit, CHECKPOINT_INTERVAL};
use super::batch::apply_session_batch;
use super::format_migration::{MigrationOperator, StorageCounts, WorkspaceCreateOptions};
use super::storage_layout::{self, DecodeError, StorageFormat, unsupported_version_error};
use super::{DurabilityFormat, DurableOperation};
use crate::backend::{
    AccessPath, ExecutionPlan, GraphStore, PlanStep, PlanStepKind, PlannerStepMetadata,
    ProfileStepMetrics, system_index_catalog,
};
use crate::dsl::{
    CompareOp, Direction, GraphQuery, HopMatch, MatchClause, NodeMatch, Return, ReturnKind, VarGen,
    VarId,
};
use crate::fsutil::{backup_path, write_file_atomically, write_file_atomically_with_backup};
use crate::runtime::durability;
use crate::runtime::{
    AdminRequest, BatchRequest, DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest,
    EdgeDeleteRequest, EdgeFindRequest, EdgeRequest, EdgeResponse, EdgeUpdateRequest,
    ExplainRequest, FieldSpec, FieldValueType, NodeCreateRequest, NodeDeleteRequest,
    NodeFindRequest, NodeRequest, NodeResponse, NodeUpdateRequest, OrderDirection, PredicateOp,
    ProfileRequest, PropertyPredicate, QueryRequest, RuntimeBatchResponse, RuntimeDelete,
    RuntimeDispatchOutcome, RuntimeEdgeDeleteOutcome, RuntimeEdgeFindResponse, RuntimeEdgeOutcome,
    RuntimeModelCount, RuntimeNodeDeleteOutcome, RuntimeNodeFindResponse, RuntimeNodeOutcome,
    RuntimeOperationOutcome, RuntimeRequest, RuntimeResponse, RuntimeSchemaListResponse,
    RuntimeSummaryResponse, SchemaRequest, SchemaResponse, TraversalDirection, TraversalReturn,
    compare_typed_value_order, compare_typed_values, validate_value_for_kind,
};
use crate::runtime::{KeyValueArg, QueryTerm, SessionCommand, parse_command_line};
use crate::runtime::{parse_required_flag, validate_field_name, validate_model_name};
use crate::{
    BackendIdentity, GraphClient, GraphTx, InMemoryBackend, Result, RuntimeField, RuntimeNodeModel,
    RuntimeRelModel, RuntimeValueType, SessionModelCatalog, StoredNode, StoredRel,
};

const MAX_BINARY_SESSION_FILE_BYTES: u64 = storage_layout::MAX_BINARY_CHECKPOINT_BYTES;

pub struct SessionState {
    client: GraphClient<InMemoryBackend>,
    catalog: SessionModelCatalog,
    /// The format this session was loaded in, which every save writes again.
    storage_format: StorageFormat,
}

/// A workspace read from disk, not yet installed in a session.
struct LoadedWorkspace {
    store: GraphStore,
    catalog: SessionModelCatalog,
    format: StorageFormat,
}

/// Which checkpoint file a workspace was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadSource {
    Primary,
    Backup,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InterchangeDocument {
    format: String,
    version: u32,
    kind: String,
    identity: InterchangeIdentity,
    schema: InterchangeSchema,
    data: InterchangeData,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InterchangeIdentity {
    node: String,
    edge: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InterchangeSchema {
    nodes: Vec<InterchangeNodeModel>,
    edges: Vec<InterchangeEdgeModel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InterchangeNodeModel {
    name: String,
    id_field: String,
    id_type: String,
    fields: Vec<InterchangeField>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InterchangeEdgeModel {
    name: String,
    from: String,
    to: String,
    id_field: String,
    id_type: String,
    fields: Vec<InterchangeField>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InterchangeField {
    name: String,
    #[serde(rename = "type")]
    value_type: String,
    required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InterchangeData {
    nodes: Vec<InterchangeNode>,
    edges: Vec<InterchangeEdge>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InterchangeNode {
    id: i64,
    model: String,
    props: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InterchangeEdge {
    id: i64,
    model: String,
    from: i64,
    to: i64,
    props: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionFileFormat {
    Json,
    Binary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCompactSummary {
    pub format_flag: &'static str,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
struct SessionPredicate {
    field: String,
    op: CompareOp,
    value: SessionPredicateValue,
}

#[derive(Debug, Clone)]
enum SessionPredicateValue {
    Lexical(String),
    Typed(Value),
}

#[derive(Debug, Clone)]
struct SessionOrder {
    field: String,
    direction: SortDirection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum OutputFormat {
    #[default]
    Default,
    Jsonl,
    Table,
    Graph,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortDirection {
    Asc,
    Desc,
}

impl SortDirection {
    fn keyword(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

#[derive(Debug, Clone, Default)]
struct NodeFindQuery {
    predicates: Vec<SessionPredicate>,
    end_predicates: Vec<SessionPredicate>,
    edge_predicates: Vec<SessionPredicate>,
    traversals: Vec<SessionTraversalStep>,
    order: Vec<SessionOrder>,
    limit: Option<usize>,
    offset: Option<usize>,
    id_filter: Option<i64>,
    return_mode: SessionTraversalReturn,
    format: OutputFormat,
}

#[derive(Debug, Clone, Default)]
struct EdgeFindQuery {
    predicates: Vec<SessionPredicate>,
    order: Vec<SessionOrder>,
    limit: Option<usize>,
    offset: Option<usize>,
    id_filter: Option<i64>,
    from_filter: Option<i64>,
    to_filter: Option<i64>,
    format: OutputFormat,
}

#[derive(Debug, Clone)]
struct SessionTraversalStep {
    direction: Direction,
    rel_model_name: Option<String>,
    end_model_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SessionTraversalReturn {
    #[default]
    End,
    Root,
    Edge,
}

#[derive(Debug, Clone)]
enum SessionQueryResult {
    Nodes {
        model: RuntimeNodeModel,
        rows: Vec<StoredNode>,
    },
    Edges {
        model: RuntimeRelModel,
        rows: Vec<StoredRel>,
    },
    Graph(Box<SessionGraphResult>),
}

impl SessionQueryResult {
    fn row_count(&self) -> usize {
        match self {
            Self::Nodes { rows, .. } => rows.len(),
            Self::Edges { rows, .. } => rows.len(),
            Self::Graph(graph) => graph.rows.len(),
        }
    }
}

#[derive(Debug, Clone)]
struct SessionProfileResult {
    result: SessionQueryResult,
    elapsed: Duration,
    metrics: Vec<ProfileStepMetrics>,
    phase_timings: Option<ProfilePhaseTimings>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct ProfilePhaseTimings {
    #[serde(skip_serializing_if = "Option::is_none")]
    explain: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    anchor_metric: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    execute_node_query: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metric_push: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_value: Option<u128>,
}

struct RenderProfile<'a> {
    command: &'a str,
    target: &'a str,
    plan: &'a ExecutionPlan,
    row_count: usize,
    elapsed: Duration,
    metrics: &'a [ProfileStepMetrics],
    verbose: bool,
}

#[derive(Debug, Clone)]
pub enum SessionFindResult {
    Nodes(Vec<StoredNode>),
    Edges(Vec<StoredRel>),
}

#[derive(Debug, Clone)]
struct SessionGraphResult {
    plan: RuntimeTraversalPlan,
    rows: Vec<crate::dsl::QueryRow>,
    return_mode: SessionTraversalReturn,
}

#[derive(Debug, Clone)]
struct GraphRenderPath {
    root: StoredNode,
    steps: Vec<GraphRenderStep>,
}

#[derive(Debug, Clone)]
struct GraphRenderStep {
    rel: StoredRel,
    node: StoredNode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionOutputMode {
    Interactive,
    Script,
}

#[derive(Debug, Clone, Default)]
struct ScriptSummary {
    created_node_types: Vec<String>,
    created_link_types: Vec<String>,
    inserted_nodes: BTreeMap<String, usize>,
    inserted_edges: BTreeMap<String, usize>,
}

struct ScriptTransaction {
    state_snapshot: SessionState,
    bindings_snapshot: BTreeMap<String, i64>,
    script_summary_snapshot: ScriptSummary,
    /// Operations to save when the transaction commits.
    durable_ops: Vec<DurableOperation>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionState {
    pub fn new() -> Self {
        Self {
            client: GraphClient::new(InMemoryBackend::new()),
            catalog: SessionModelCatalog::new(),
            storage_format: StorageFormat::V0,
        }
    }

    /// The storage format this session's saves write: the format it was loaded
    /// in, or version 0 for a new session.
    pub fn storage_format(&self) -> &StorageFormat {
        &self.storage_format
    }

    pub fn client(&self) -> &GraphClient<InMemoryBackend> {
        &self.client
    }

    pub fn snapshot(&self) -> Self {
        let mut snapshot = Self::new();
        snapshot
            .client
            .backend()
            .replace_store(self.client.backend().snapshot_store());
        snapshot.catalog = self.catalog.clone();
        snapshot.storage_format = self.storage_format.clone();
        snapshot
    }

    pub fn restore(&mut self, snapshot: Self) {
        self.client
            .backend()
            .replace_store(snapshot.client.backend().snapshot_store());
        self.catalog = snapshot.catalog;
        self.storage_format = snapshot.storage_format;
    }

    /// Execute the structured runtime request slice intended for future service callers.
    ///
    /// Mutation responses include the same durable operations produced by the
    /// underlying `apply_*` helpers. Read responses return an empty durable-op list.
    pub async fn execute_runtime(
        &mut self,
        request: RuntimeRequest,
    ) -> Result<RuntimeDispatchOutcome> {
        match request {
            RuntimeRequest::Schema(request) => self.execute_schema_request(request),
            RuntimeRequest::Node(request) => self.execute_node_request(request).await,
            RuntimeRequest::Edge(request) => self.execute_edge_request(request).await,
            RuntimeRequest::Query(request) => self.execute_query_request(request).await,
            RuntimeRequest::Explain(request) => Ok(RuntimeDispatchOutcome {
                response: RuntimeResponse::Explain(self.explain(request)?),
                durable_ops: Vec::new(),
            }),
            RuntimeRequest::Profile(request) => Ok(RuntimeDispatchOutcome {
                response: RuntimeResponse::Profile(self.profile(request).await?),
                durable_ops: Vec::new(),
            }),
            RuntimeRequest::Batch(request) => self.execute_batch_request(request).await,
            RuntimeRequest::Admin(AdminRequest::Summary) => Ok(RuntimeDispatchOutcome {
                response: RuntimeResponse::Summary(self.runtime_summary()),
                durable_ops: Vec::new(),
            }),
            RuntimeRequest::Admin(_) => Err(crate::GrmError::NotSupported(
                "runtime dispatcher only supports session summary admin requests",
            )),
        }
    }

    fn execute_schema_request(&mut self, request: SchemaRequest) -> Result<RuntimeDispatchOutcome> {
        let (response, durable_op) = match request {
            SchemaRequest::DefineNode(request) => {
                let outcome = self.apply_define_node(request)?;
                (
                    SchemaResponse::DefineNode(outcome.value),
                    outcome.durable_op,
                )
            }
            SchemaRequest::DefineEdge(request) => {
                let outcome = self.apply_define_edge(request)?;
                (
                    SchemaResponse::DefineEdge(outcome.value),
                    outcome.durable_op,
                )
            }
            SchemaRequest::List => {
                return Ok(RuntimeDispatchOutcome {
                    response: RuntimeResponse::Schema(SchemaResponse::List(
                        RuntimeSchemaListResponse {
                            node_models: self
                                .catalog
                                .list_node_models()
                                .into_iter()
                                .cloned()
                                .collect(),
                            edge_models: self
                                .catalog
                                .list_rel_models()
                                .into_iter()
                                .cloned()
                                .collect(),
                            backend_id_type: self.node_id_type(),
                        },
                    )),
                    durable_ops: Vec::new(),
                });
            }
        };
        Ok(RuntimeDispatchOutcome {
            response: RuntimeResponse::Schema(response),
            durable_ops: vec![durable_op],
        })
    }

    async fn execute_node_request(&self, request: NodeRequest) -> Result<RuntimeDispatchOutcome> {
        match request {
            NodeRequest::Create(request) => {
                let outcome = self.apply_node_create(request).await?;
                Ok(RuntimeDispatchOutcome {
                    response: RuntimeResponse::Node(NodeResponse::Create(outcome.value)),
                    durable_ops: vec![outcome.durable_op],
                })
            }
            NodeRequest::Update(request) => {
                let outcome = self.apply_node_update(request).await?;
                Ok(RuntimeDispatchOutcome {
                    response: RuntimeResponse::Node(NodeResponse::Update(outcome.value)),
                    durable_ops: vec![outcome.durable_op],
                })
            }
            NodeRequest::Delete(request) => {
                let outcome = self.apply_node_delete(request).await?;
                Ok(RuntimeDispatchOutcome {
                    response: RuntimeResponse::Node(NodeResponse::Delete(outcome.value)),
                    durable_ops: vec![outcome.durable_op],
                })
            }
            NodeRequest::Find(request) => Ok(RuntimeDispatchOutcome {
                response: RuntimeResponse::Node(NodeResponse::Find(
                    self.node_find_result_response(request).await?,
                )),
                durable_ops: Vec::new(),
            }),
        }
    }

    async fn execute_edge_request(&self, request: EdgeRequest) -> Result<RuntimeDispatchOutcome> {
        match request {
            EdgeRequest::Create(request) => {
                let outcome = self.apply_edge_create(request).await?;
                Ok(RuntimeDispatchOutcome {
                    response: RuntimeResponse::Edge(EdgeResponse::Create(outcome.value)),
                    durable_ops: vec![outcome.durable_op],
                })
            }
            EdgeRequest::Update(request) => {
                let outcome = self.apply_edge_update(request).await?;
                Ok(RuntimeDispatchOutcome {
                    response: RuntimeResponse::Edge(EdgeResponse::Update(outcome.value)),
                    durable_ops: vec![outcome.durable_op],
                })
            }
            EdgeRequest::Delete(request) => {
                let outcome = self.apply_edge_delete(request).await?;
                Ok(RuntimeDispatchOutcome {
                    response: RuntimeResponse::Edge(EdgeResponse::Delete(outcome.value)),
                    durable_ops: vec![outcome.durable_op],
                })
            }
            EdgeRequest::Find(request) => Ok(RuntimeDispatchOutcome {
                response: RuntimeResponse::Edge(EdgeResponse::Find(
                    self.edge_find_response(request)?,
                )),
                durable_ops: Vec::new(),
            }),
        }
    }

    async fn execute_query_request(&self, request: QueryRequest) -> Result<RuntimeDispatchOutcome> {
        match request {
            QueryRequest::NodeFind(request) => Ok(RuntimeDispatchOutcome {
                response: RuntimeResponse::Node(NodeResponse::Find(
                    self.node_find_result_response(request).await?,
                )),
                durable_ops: Vec::new(),
            }),
            QueryRequest::EdgeFind(request) => Ok(RuntimeDispatchOutcome {
                response: RuntimeResponse::Edge(EdgeResponse::Find(
                    self.edge_find_response(request)?,
                )),
                durable_ops: Vec::new(),
            }),
            QueryRequest::Traversal(_) => Err(crate::GrmError::NotSupported(
                "runtime dispatcher does not support traversal query requests yet",
            )),
        }
    }

    async fn execute_batch_request(
        &mut self,
        request: BatchRequest,
    ) -> Result<RuntimeDispatchOutcome> {
        let outcome = apply_session_batch(self, request.into()).await?;
        Ok(RuntimeDispatchOutcome {
            response: RuntimeResponse::Batch(RuntimeBatchResponse {
                value: outcome.value,
                should_persist: outcome.should_persist,
            }),
            durable_ops: outcome.durable_ops,
        })
    }

    pub fn catalog(&self) -> &SessionModelCatalog {
        &self.catalog
    }

    fn interchange_document(&self) -> InterchangeDocument {
        let store = self.client.backend().snapshot_store();
        let node_models = self.catalog.list_node_models();
        let edge_models = self.catalog.list_rel_models();

        let schema = InterchangeSchema {
            nodes: node_models
                .iter()
                .map(|model| InterchangeNodeModel {
                    name: model.name.clone(),
                    id_field: model.id_field_name.clone(),
                    id_type: model.id_type.keyword().to_string(),
                    fields: interchange_fields(&model.fields),
                })
                .collect(),
            edges: edge_models
                .iter()
                .map(|model| InterchangeEdgeModel {
                    name: model.name.clone(),
                    from: model.from_model.clone(),
                    to: model.to_model.clone(),
                    id_field: model.id_field_name.clone(),
                    id_type: model.id_type.keyword().to_string(),
                    fields: interchange_fields(&model.fields),
                })
                .collect(),
        };

        let data = InterchangeData {
            nodes: store
                .nodes
                .values()
                .map(|node| InterchangeNode {
                    id: node.id,
                    model: self.interchange_node_model_name(node),
                    props: node.props.clone(),
                })
                .collect(),
            edges: store
                .rels
                .values()
                .map(|rel| InterchangeEdge {
                    id: rel.id,
                    model: self.interchange_edge_model_name(rel),
                    from: rel.from,
                    to: rel.to,
                    props: rel.props.clone(),
                })
                .collect(),
        };

        InterchangeDocument {
            format: "grm.interchange".to_string(),
            version: 1,
            kind: "graph".to_string(),
            identity: InterchangeIdentity {
                node: self.node_id_type().keyword().to_string(),
                edge: self.rel_id_type().keyword().to_string(),
            },
            schema,
            data,
        }
    }

    fn interchange_node_model_name(&self, node: &StoredNode) -> String {
        self.catalog
            .list_node_models()
            .into_iter()
            .find(|model| node.labels.iter().any(|label| label == &model.label))
            .map(|model| model.name.clone())
            .or_else(|| node.labels.first().cloned())
            .unwrap_or_else(|| "Unknown".to_string())
    }

    fn interchange_edge_model_name(&self, rel: &StoredRel) -> String {
        self.catalog
            .list_rel_models()
            .into_iter()
            .find(|model| model.rel_type == rel.rel_type)
            .map(|model| model.name.clone())
            .unwrap_or_else(|| rel.rel_type.clone())
    }

    fn install_workspace(&mut self, loaded: LoadedWorkspace) {
        let LoadedWorkspace {
            store,
            catalog,
            format,
        } = loaded;
        self.client.backend().replace_store(store);
        self.catalog = catalog;
        self.storage_format = format;
    }

    /// How many nodes, edges and models this session holds.
    pub(crate) fn storage_counts(&self) -> StorageCounts {
        let store = self.client.backend().store.lock().unwrap();
        StorageCounts {
            nodes: store.nodes.len() as u64,
            edges: store.rels.len() as u64,
            node_models: self.catalog.list_node_models().len() as u64,
            edge_models: self.catalog.list_rel_models().len() as u64,
        }
    }

    fn is_empty_for_import(&self) -> bool {
        let store = self.client.backend().snapshot_store();
        self.catalog.is_empty() && store.nodes.is_empty() && store.rels.is_empty()
    }

    pub fn checkpoint_durable(
        &self,
        format: DurabilityFormat,
        path: impl AsRef<Path>,
    ) -> Result<()> {
        self.save_workspace(format, path)
    }

    /// Save this session to `path` in the session's storage format, replacing the
    /// backup and clearing the append log.
    ///
    /// A save never moves a workspace back to an older storage format: when
    /// `path` holds a checkpoint whose header declares a newer format version
    /// than the session's, the save is refused with
    /// [`GrmError::StorageFormat`](crate::GrmError::StorageFormat) and nothing is
    /// written. Only the header is read. A new path, a file in the same or an
    /// older format, and a file with no header this runtime recognizes are saved
    /// over as before. The check takes no workspace lock.
    pub fn save_workspace(&self, format: DurabilityFormat, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        refuse_newer_format_target(&self.storage_format, path)?;
        self.save_workspace_in(format, &self.storage_format, path)
    }

    /// Save this session to `path` in `storage`, which the caller owns, such as an
    /// autocommit workspace's format.
    pub(crate) fn save_workspace_in(
        &self,
        format: DurabilityFormat,
        storage: &StorageFormat,
        path: &Path,
    ) -> Result<()> {
        use crate::error::GrmError::SaveAborted;
        let bytes = self.encode_checkpoint(format, storage)?;
        write_file_atomically_with_backup(path, &bytes).map_err(|_| match format {
            DurabilityFormat::Json => SaveAborted("failed to write JSON session file"),
            DurabilityFormat::Binary => SaveAborted("failed to write binary session file"),
        })?;
        durability::clear_log(path).map_err(|_| SaveAborted("failed to clear session log file"))?;
        Ok(())
    }

    pub fn recover_durable(
        &mut self,
        format: DurabilityFormat,
        path: impl AsRef<Path>,
    ) -> Result<()> {
        self.load_workspace(format, path)
    }

    /// Load the workspace at `path`, replaying its append log. The session then
    /// saves in the format the workspace was stored in.
    pub fn load_workspace(
        &mut self,
        format: DurabilityFormat,
        path: impl AsRef<Path>,
    ) -> Result<()> {
        self.load_workspace_with_source(format, path).map(|_| ())
    }

    pub(crate) fn load_workspace_with_source(
        &mut self,
        format: DurabilityFormat,
        path: impl AsRef<Path>,
    ) -> Result<LoadSource> {
        let (loaded, source) = read_workspace(format, path.as_ref())?;
        self.install_workspace(loaded);
        Ok(source)
    }

    pub fn append_durable_operation(
        &self,
        path: impl AsRef<Path>,
        entry: &DurableOperation,
    ) -> Result<()> {
        append_durable_operation_in(&self.storage_format, path.as_ref(), entry)
    }

    /// Append `entry` to the log at `path` in `storage`, which the caller owns,
    /// such as an autocommit workspace's format.
    pub(crate) fn append_durable_operation_in(
        &self,
        storage: &StorageFormat,
        path: &Path,
        entry: &DurableOperation,
    ) -> Result<()> {
        append_durable_operation_in(storage, path, entry)
    }

    /// Save this session over whatever `path` holds, in `storage`, where the
    /// append log belongs to the content being replaced.
    ///
    /// The log is cleared as soon as the new file is in place. `save_workspace` writes
    /// the backup before that, and if it fails the old log would be replayed over the
    /// new content. For the same reason an old backup is not kept.
    pub(crate) fn replace_workspace(
        &self,
        format: DurabilityFormat,
        storage: &StorageFormat,
        path: &Path,
    ) -> Result<()> {
        use crate::error::GrmError::SaveAborted;
        let bytes = self.encode_checkpoint(format, storage)?;
        write_file_atomically(path, &bytes)
            .map_err(|_| SaveAborted("failed to write session file"))?;
        durability::clear_log(path).map_err(|_| SaveAborted("failed to clear session log file"))?;
        let backup = backup_path(path);
        write_file_atomically(&backup, &bytes).map_err(|_| {
            let _ = fs::remove_file(&backup);
            SaveAborted("failed to write session backup file")
        })
    }

    /// Adopt `format` as this session's storage format, for content loaded into a
    /// workspace that keeps its own format.
    pub(crate) fn set_storage_format(&mut self, format: StorageFormat) {
        self.storage_format = format;
    }

    /// Serialize a checkpoint of this session, reading the graph in place.
    pub(crate) fn encode_checkpoint(
        &self,
        format: DurabilityFormat,
        storage: &StorageFormat,
    ) -> Result<Vec<u8>> {
        let store = self.client.backend().store.lock().unwrap();
        match format {
            DurabilityFormat::Json => {
                storage_layout::encode_json_checkpoint(storage, &store, &self.catalog)
                    .map(String::into_bytes)
            }
            DurabilityFormat::Binary => {
                storage_layout::encode_binary_checkpoint(storage, &store, &self.catalog)
            }
        }
    }

    pub fn save_to_json(&self, path: impl AsRef<Path>) -> Result<()> {
        self.save_workspace(DurabilityFormat::Json, path)
    }

    pub fn export_to_json(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let json = serde_json::to_string_pretty(&self.interchange_document()).map_err(|_| {
            crate::error::GrmError::SaveAborted("failed to serialize graph export as JSON")
        })?;
        write_file_atomically(path, json.as_bytes())
            .map_err(|_| crate::error::GrmError::SaveAborted("failed to write JSON export file"))?;
        Ok(())
    }

    pub fn export_value(&self) -> Result<Value> {
        serde_json::to_value(self.interchange_document()).map_err(|_| {
            crate::error::GrmError::SaveAborted("failed to serialize graph export as JSON")
        })
    }

    pub fn schema_value(&self) -> Value {
        json!({
            "identity": {
                "node": self.node_id_type().keyword(),
                "edge": self.rel_id_type().keyword(),
            },
            "nodes": self.catalog.list_node_models(),
            "edges": self.catalog.list_rel_models(),
        })
    }

    pub fn index_catalog_value(&self) -> Value {
        json!({
            "indexes": system_index_catalog(),
            "notes": {
                "user_defined_indexes": "future_work",
                "durability": "system index contents are backend-maintained derived acceleration structures, not durable source-of-truth data",
            },
        })
    }

    pub fn summary_value(&self) -> Value {
        let store = self.client.backend().snapshot_store();
        let mut nodes_by_model = BTreeMap::<String, usize>::new();
        let mut edges_by_model = BTreeMap::<String, usize>::new();

        for node in store.nodes.values() {
            let model = self.interchange_node_model_name(node);
            *nodes_by_model.entry(model).or_default() += 1;
        }

        for rel in store.rels.values() {
            let model = self.interchange_edge_model_name(rel);
            *edges_by_model.entry(model).or_default() += 1;
        }

        json!({
            "nodes": {
                "total": store.nodes.len(),
                "by_model": nodes_by_model,
            },
            "edges": {
                "total": store.rels.len(),
                "by_model": edges_by_model,
            },
        })
    }

    pub fn runtime_summary(&self) -> RuntimeSummaryResponse {
        let (node_count, edge_count, nodes_by_label, edges_by_type) =
            self.client.backend().summary_counts_by_storage_type();
        let node_counts = self
            .catalog
            .list_node_models()
            .into_iter()
            .map(|model| RuntimeModelCount {
                model: model.name.clone(),
                count: nodes_by_label.get(&model.label).copied().unwrap_or(0) as u64,
            })
            .collect::<Vec<_>>();
        let edge_counts = self
            .catalog
            .list_rel_models()
            .into_iter()
            .map(|model| RuntimeModelCount {
                model: model.name.clone(),
                count: edges_by_type.get(&model.rel_type).copied().unwrap_or(0) as u64,
            })
            .collect::<Vec<_>>();

        RuntimeSummaryResponse {
            node_count: node_count as u64,
            edge_count: edge_count as u64,
            node_model_count: node_counts.len() as u64,
            edge_model_count: edge_counts.len() as u64,
            backend: "in-memory".to_string(),
            node_counts,
            edge_counts,
        }
    }

    pub fn import_from_json(&mut self, path: impl AsRef<Path>) -> Result<()> {
        if !self.is_empty_for_import() {
            return Err(crate::GrmError::Constraint(
                "session.import requires an empty session".into(),
            ));
        }

        let path = path.as_ref();
        let json = fs::read_to_string(path)
            .map_err(|_| crate::error::GrmError::LoadAborted("failed to read JSON import file"))?;
        let document: InterchangeDocument = serde_json::from_str(&json).map_err(|_| {
            crate::error::GrmError::LoadAborted("failed to deserialize JSON import file")
        })?;
        let (catalog, store) = build_imported_interchange(document)?;

        self.client.backend().replace_store(store);
        self.catalog = catalog;
        Ok(())
    }

    pub fn save_to_binary(&self, path: impl AsRef<Path>) -> Result<()> {
        self.save_workspace(DurabilityFormat::Binary, path)
    }

    pub fn load_from_json(&mut self, path: impl AsRef<Path>) -> Result<()> {
        self.load_workspace(DurabilityFormat::Json, path)
    }

    pub fn load_from_binary(&mut self, path: impl AsRef<Path>) -> Result<()> {
        self.load_workspace(DurabilityFormat::Binary, path)
    }

    pub fn register_model(&mut self, model: RuntimeNodeModel) -> Result<()> {
        self.catalog.register_node_model(model)
    }

    pub fn model_list(&self) -> Vec<&RuntimeNodeModel> {
        self.catalog.list_node_models()
    }

    pub fn model(&self, name: &str) -> Option<&RuntimeNodeModel> {
        self.catalog.get_node_model(name)
    }

    pub fn register_rel_model(&mut self, model: RuntimeRelModel) -> Result<()> {
        if self.catalog.get_node_model(&model.from_model).is_none() {
            return Err(crate::GrmError::Constraint(format!(
                "from model '{}' is not defined in this session",
                model.from_model
            )));
        }
        if self.catalog.get_node_model(&model.to_model).is_none() {
            return Err(crate::GrmError::Constraint(format!(
                "to model '{}' is not defined in this session",
                model.to_model
            )));
        }
        self.catalog.register_rel_model(model)
    }

    pub fn rel_model_list(&self) -> Vec<&RuntimeRelModel> {
        self.catalog.list_rel_models()
    }

    pub fn rel_model(&self, name: &str) -> Option<&RuntimeRelModel> {
        self.catalog.get_rel_model(name)
    }

    pub fn node_id_type(&self) -> crate::BackendIdType {
        self.client.backend().node_id_type()
    }

    pub fn rel_id_type(&self) -> crate::BackendIdType {
        self.client.backend().rel_id_type()
    }

    pub fn define_node(&mut self, request: DefineNodeRequest) -> Result<()> {
        self.apply_define_node(request).map(|_| ())
    }

    pub fn apply_define_node(
        &mut self,
        request: DefineNodeRequest,
    ) -> Result<RuntimeOperationOutcome<RuntimeNodeModel>> {
        let fields = request
            .fields
            .into_iter()
            .map(RuntimeField::try_from)
            .collect::<Result<Vec<_>>>()?;
        let model =
            RuntimeNodeModel::new(request.name, request.id_field, self.node_id_type(), fields)?;
        self.register_model(model.clone())?;
        Ok(RuntimeOperationOutcome {
            value: model.clone(),
            durable_op: DurableOperation::RegisterNodeModel { model },
        })
    }

    pub fn define_edge(&mut self, request: DefineEdgeRequest) -> Result<()> {
        self.apply_define_edge(request).map(|_| ())
    }

    pub fn apply_define_edge(
        &mut self,
        request: DefineEdgeRequest,
    ) -> Result<RuntimeOperationOutcome<RuntimeRelModel>> {
        let fields = request
            .fields
            .into_iter()
            .map(RuntimeField::try_from)
            .collect::<Result<Vec<_>>>()?;
        let model = RuntimeRelModel::new(
            request.name,
            request.from_model,
            request.to_model,
            request.id_field,
            self.rel_id_type(),
            fields,
        )?;
        self.register_rel_model(model.clone())?;
        Ok(RuntimeOperationOutcome {
            value: model.clone(),
            durable_op: DurableOperation::RegisterRelModel { model },
        })
    }

    pub async fn node_create(&self, request: NodeCreateRequest) -> Result<StoredNode> {
        self.apply_node_create(request)
            .await
            .map(|outcome| outcome.value)
    }

    pub async fn apply_node_create(
        &self,
        request: NodeCreateRequest,
    ) -> Result<RuntimeNodeOutcome> {
        let node = self
            .create_instance_from_props(&request.model, request.props)
            .await?;
        Ok(RuntimeOperationOutcome {
            value: node.clone(),
            durable_op: DurableOperation::UpsertNode { node },
        })
    }

    pub async fn node_update(&self, request: NodeUpdateRequest) -> Result<StoredNode> {
        self.apply_node_update(request)
            .await
            .map(|outcome| outcome.value)
    }

    pub async fn apply_node_update(
        &self,
        request: NodeUpdateRequest,
    ) -> Result<RuntimeNodeOutcome> {
        let node = self
            .update_node_instance_from_props(&request.model, request.id, request.props)
            .await?;
        Ok(RuntimeOperationOutcome {
            value: node.clone(),
            durable_op: DurableOperation::UpsertNode { node },
        })
    }

    pub async fn node_delete(&self, request: NodeDeleteRequest) -> Result<()> {
        self.apply_node_delete(request).await.map(|_| ())
    }

    pub async fn apply_node_delete(
        &self,
        request: NodeDeleteRequest,
    ) -> Result<RuntimeNodeDeleteOutcome> {
        self.delete_node_instance(&request.model, &request.id.to_string())
            .await?;
        Ok(RuntimeOperationOutcome {
            value: RuntimeDelete {
                model: request.model,
                id: request.id,
            },
            durable_op: DurableOperation::DeleteNode { id: request.id },
        })
    }

    pub async fn edge_create(&self, request: EdgeCreateRequest) -> Result<StoredRel> {
        self.apply_edge_create(request)
            .await
            .map(|outcome| outcome.value)
    }

    pub async fn apply_edge_create(
        &self,
        request: EdgeCreateRequest,
    ) -> Result<RuntimeEdgeOutcome> {
        let edge = self
            .create_relationship_instance_from_props(
                &request.model,
                request.from,
                request.to,
                request.props,
            )
            .await?;
        Ok(RuntimeOperationOutcome {
            value: edge.clone(),
            durable_op: DurableOperation::UpsertRel { rel: edge },
        })
    }

    pub async fn edge_update(&self, request: EdgeUpdateRequest) -> Result<StoredRel> {
        self.apply_edge_update(request)
            .await
            .map(|outcome| outcome.value)
    }

    pub async fn apply_edge_update(
        &self,
        request: EdgeUpdateRequest,
    ) -> Result<RuntimeEdgeOutcome> {
        let edge = self
            .update_relationship_instance_from_props(&request.model, request.id, request.props)
            .await?;
        Ok(RuntimeOperationOutcome {
            value: edge.clone(),
            durable_op: DurableOperation::UpsertRel { rel: edge },
        })
    }

    pub async fn edge_delete(&self, request: EdgeDeleteRequest) -> Result<()> {
        self.apply_edge_delete(request).await.map(|_| ())
    }

    pub async fn apply_edge_delete(
        &self,
        request: EdgeDeleteRequest,
    ) -> Result<RuntimeEdgeDeleteOutcome> {
        self.delete_relationship_instance(&request.model, &request.id.to_string())
            .await?;
        Ok(RuntimeOperationOutcome {
            value: RuntimeDelete {
                model: request.model,
                id: request.id,
            },
            durable_op: DurableOperation::DeleteRel { id: request.id },
        })
    }

    pub async fn create_instance(
        &self,
        model_name: &str,
        raw_values: &BTreeMap<String, String>,
    ) -> Result<StoredNode> {
        let model = self
            .catalog
            .get(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let props = model.validate_instance_input(raw_values)?;
        let mut tx = self.client.transaction().await?;
        let created = tx
            .tx_mut()?
            .create_node(vec![model.label.clone()], props)
            .await?;
        tx.commit().await?;
        Ok(created)
    }

    pub async fn create_instance_from_props(
        &self,
        model_name: &str,
        values: BTreeMap<String, Value>,
    ) -> Result<StoredNode> {
        let model = self
            .catalog
            .get(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let props = model.validate_instance_props(&values)?;
        let mut tx = self.client.transaction().await?;
        let created = tx
            .tx_mut()?
            .create_node(vec![model.label.clone()], props)
            .await?;
        tx.commit().await?;
        Ok(created)
    }

    pub async fn create_relationship_instance(
        &self,
        model_name: &str,
        from_id: &str,
        to_id: &str,
        raw_values: &BTreeMap<String, String>,
    ) -> Result<StoredRel> {
        let model = self
            .catalog
            .get_rel_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let props = model.validate_instance_input(raw_values)?;
        let from_raw = self.parse_backend_id(from_id, self.node_id_type(), "from node")?;
        let to_raw = self.parse_backend_id(to_id, self.node_id_type(), "to node")?;

        let mut tx = self.client.transaction().await?;

        let from_node = tx
            .tx_mut()?
            .find_node_by_id(from_raw)
            .await?
            .ok_or_else(|| {
                crate::GrmError::Constraint(format!("from node '{from_raw}' was not found"))
            })?;
        if !from_node
            .labels
            .iter()
            .any(|label| label == &model.from_model)
        {
            return Err(crate::GrmError::Constraint(format!(
                "from node '{}' does not match model '{}'",
                from_raw, model.from_model
            )));
        }

        let to_node = tx.tx_mut()?.find_node_by_id(to_raw).await?.ok_or_else(|| {
            crate::GrmError::Constraint(format!("to node '{to_raw}' was not found"))
        })?;
        if !to_node.labels.iter().any(|label| label == &model.to_model) {
            return Err(crate::GrmError::Constraint(format!(
                "to node '{}' does not match model '{}'",
                to_raw, model.to_model
            )));
        }

        let created = tx
            .tx_mut()?
            .create_relationship(from_raw, to_raw, &model.rel_type, props)
            .await?;
        tx.commit().await?;
        Ok(created)
    }

    pub async fn create_relationship_instance_from_props(
        &self,
        model_name: &str,
        from_raw: i64,
        to_raw: i64,
        values: BTreeMap<String, Value>,
    ) -> Result<StoredRel> {
        let model = self
            .catalog
            .get_rel_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let props = model.validate_instance_props(&values)?;

        let mut tx = self.client.transaction().await?;

        let from_node = tx
            .tx_mut()?
            .find_node_by_id(from_raw)
            .await?
            .ok_or_else(|| {
                crate::GrmError::Constraint(format!("from node '{from_raw}' was not found"))
            })?;
        if !from_node
            .labels
            .iter()
            .any(|label| label == &model.from_model)
        {
            return Err(crate::GrmError::Constraint(format!(
                "from node '{}' does not match model '{}'",
                from_raw, model.from_model
            )));
        }

        let to_node = tx.tx_mut()?.find_node_by_id(to_raw).await?.ok_or_else(|| {
            crate::GrmError::Constraint(format!("to node '{to_raw}' was not found"))
        })?;
        if !to_node.labels.iter().any(|label| label == &model.to_model) {
            return Err(crate::GrmError::Constraint(format!(
                "to node '{}' does not match model '{}'",
                to_raw, model.to_model
            )));
        }

        let created = tx
            .tx_mut()?
            .create_relationship(from_raw, to_raw, &model.rel_type, props)
            .await?;
        tx.commit().await?;
        Ok(created)
    }

    pub async fn update_node_instance(
        &self,
        model_name: &str,
        id: &str,
        raw_values: &BTreeMap<String, String>,
    ) -> Result<StoredNode> {
        let model = self
            .catalog
            .get_node_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let raw_id = self.parse_backend_id(id, self.node_id_type(), "node id")?;
        let props = self.parse_model_filters(raw_values, model)?;

        let mut tx = self.client.transaction().await?;
        let existing =
            tx.tx_mut()?.find_node_by_id(raw_id).await?.ok_or_else(|| {
                crate::GrmError::Constraint(format!("node '{raw_id}' was not found"))
            })?;
        if !existing.labels.iter().any(|label| label == &model.label) {
            return Err(crate::GrmError::Constraint(format!(
                "node '{}' does not match model '{}'",
                raw_id, model.name
            )));
        }

        let updated = tx
            .tx_mut()?
            .update_node(raw_id, props)
            .await?
            .ok_or_else(|| crate::GrmError::Constraint(format!("node '{raw_id}' was not found")))?;
        tx.commit().await?;
        Ok(updated)
    }

    pub async fn update_node_instance_from_props(
        &self,
        model_name: &str,
        raw_id: i64,
        values: BTreeMap<String, Value>,
    ) -> Result<StoredNode> {
        let model = self
            .catalog
            .get_node_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let props = validate_update_props("model", &model.name, &model.fields, &values)?;

        let mut tx = self.client.transaction().await?;
        let existing =
            tx.tx_mut()?.find_node_by_id(raw_id).await?.ok_or_else(|| {
                crate::GrmError::Constraint(format!("node '{raw_id}' was not found"))
            })?;
        if !existing.labels.iter().any(|label| label == &model.label) {
            return Err(crate::GrmError::Constraint(format!(
                "node '{}' does not match model '{}'",
                raw_id, model.name
            )));
        }

        let updated = tx
            .tx_mut()?
            .update_node(raw_id, props)
            .await?
            .ok_or_else(|| crate::GrmError::Constraint(format!("node '{raw_id}' was not found")))?;
        tx.commit().await?;
        Ok(updated)
    }

    pub async fn delete_node_instance(&self, model_name: &str, id: &str) -> Result<()> {
        let model = self
            .catalog
            .get_node_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let raw_id = self.parse_backend_id(id, self.node_id_type(), "node id")?;

        let mut tx = self.client.transaction().await?;
        let existing =
            tx.tx_mut()?.find_node_by_id(raw_id).await?.ok_or_else(|| {
                crate::GrmError::Constraint(format!("node '{raw_id}' was not found"))
            })?;
        if !existing.labels.iter().any(|label| label == &model.label) {
            return Err(crate::GrmError::Constraint(format!(
                "node '{}' does not match model '{}'",
                raw_id, model.name
            )));
        }

        tx.tx_mut()?.delete_node(raw_id).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn update_relationship_instance(
        &self,
        model_name: &str,
        id: &str,
        raw_values: &BTreeMap<String, String>,
    ) -> Result<StoredRel> {
        let model = self
            .catalog
            .get_rel_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let raw_id = self.parse_backend_id(id, self.rel_id_type(), "edge id")?;
        let props = self.parse_rel_filters(raw_values, model)?;

        let existing = self
            .find_relationships(
                model_name,
                &BTreeMap::from([(String::from("id"), raw_id.to_string())]),
            )?
            .into_iter()
            .next()
            .ok_or_else(|| crate::GrmError::Constraint(format!("edge '{raw_id}' was not found")))?;

        let mut tx = self.client.transaction().await?;
        let updated = tx
            .tx_mut()?
            .update_relationship(existing.id, props)
            .await?
            .ok_or_else(|| crate::GrmError::Constraint(format!("edge '{raw_id}' was not found")))?;
        tx.commit().await?;
        Ok(updated)
    }

    pub async fn update_relationship_instance_from_props(
        &self,
        model_name: &str,
        raw_id: i64,
        values: BTreeMap<String, Value>,
    ) -> Result<StoredRel> {
        let model = self
            .catalog
            .get_rel_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let props =
            validate_update_props("relationship model", &model.name, &model.fields, &values)?;

        let existing = self
            .find_relationships(
                model_name,
                &BTreeMap::from([(String::from("id"), raw_id.to_string())]),
            )?
            .into_iter()
            .next()
            .ok_or_else(|| crate::GrmError::Constraint(format!("edge '{raw_id}' was not found")))?;

        let mut tx = self.client.transaction().await?;
        let updated = tx
            .tx_mut()?
            .update_relationship(existing.id, props)
            .await?
            .ok_or_else(|| crate::GrmError::Constraint(format!("edge '{raw_id}' was not found")))?;
        tx.commit().await?;
        Ok(updated)
    }

    pub async fn delete_relationship_instance(&self, model_name: &str, id: &str) -> Result<()> {
        let raw_id = self.parse_backend_id(id, self.rel_id_type(), "edge id")?;
        let existing = self
            .find_relationships(
                model_name,
                &BTreeMap::from([(String::from("id"), raw_id.to_string())]),
            )?
            .into_iter()
            .next()
            .ok_or_else(|| crate::GrmError::Constraint(format!("edge '{raw_id}' was not found")))?;

        let mut tx = self.client.transaction().await?;
        tx.tx_mut()?.delete_relationship(existing.id).await?;
        tx.commit().await?;
        Ok(())
    }

    pub fn find_nodes(
        &self,
        model_name: &str,
        filters: &BTreeMap<String, String>,
    ) -> Result<Vec<StoredNode>> {
        let query = self.parse_node_find_query(model_name, filters)?;
        self.find_nodes_with_query(model_name, &query)
    }

    pub async fn node_find(&self, request: NodeFindRequest) -> Result<SessionFindResult> {
        let query = self.node_find_query_from_request(&request)?;
        match self.execute_node_query(&request.model, &query).await? {
            SessionQueryResult::Nodes { rows, .. } => Ok(SessionFindResult::Nodes(rows)),
            SessionQueryResult::Edges { rows, .. } => Ok(SessionFindResult::Edges(rows)),
            SessionQueryResult::Graph(_) => Err(crate::GrmError::NotSupported(
                "graph format is not supported by structured find results",
            )),
        }
    }

    pub async fn node_find_response(
        &self,
        request: NodeFindRequest,
    ) -> Result<RuntimeNodeFindResponse> {
        let model = request.model.clone();
        match self.node_find(request).await? {
            SessionFindResult::Nodes(nodes) => Ok(RuntimeNodeFindResponse { model, nodes }),
            SessionFindResult::Edges(_) => Err(crate::GrmError::NotSupported(
                "edge return mode is not supported by node find responses",
            )),
        }
    }

    pub async fn node_find_result_response(
        &self,
        request: NodeFindRequest,
    ) -> Result<crate::RuntimeNodeFindResultResponse> {
        let model = request.model.clone();
        match self.node_find(request).await? {
            SessionFindResult::Nodes(nodes) => Ok(crate::RuntimeNodeFindResultResponse {
                model,
                nodes,
                edges: Vec::new(),
            }),
            SessionFindResult::Edges(edges) => Ok(crate::RuntimeNodeFindResultResponse {
                model,
                nodes: Vec::new(),
                edges,
            }),
        }
    }

    pub async fn find_nodes_with_terms(
        &self,
        model_name: &str,
        terms: &[QueryTerm],
    ) -> Result<SessionFindResult> {
        let query = self.parse_node_find_terms(model_name, terms)?;
        match self.execute_node_query(model_name, &query).await? {
            SessionQueryResult::Nodes { rows, .. } => Ok(SessionFindResult::Nodes(rows)),
            SessionQueryResult::Edges { rows, .. } => Ok(SessionFindResult::Edges(rows)),
            SessionQueryResult::Graph(_) => Err(crate::GrmError::NotSupported(
                "graph format is not supported by structured find results",
            )),
        }
    }

    pub fn explain_node_find_terms(&self, model_name: &str, terms: &[QueryTerm]) -> Result<Value> {
        reject_introspection_format_terms(terms)?;
        let query = self.parse_node_find_terms(model_name, terms)?;
        let plan = self.explain_node_find_query(model_name, &query)?;
        Ok(explain_value("node.find", model_name, &plan))
    }

    pub async fn profile_node_find_terms(
        &self,
        model_name: &str,
        terms: &[QueryTerm],
    ) -> Result<Value> {
        reject_introspection_format_terms(terms)?;
        let query = self.parse_node_find_terms(model_name, terms)?;
        let explain_started = Instant::now();
        let plan = self.explain_node_find_query(model_name, &query)?;
        let explain_elapsed = explain_started.elapsed();
        let mut profile = self.profile_node_query(model_name, &query, &plan).await?;
        if let Some(phase_timings) = profile.phase_timings.as_mut() {
            phase_timings.explain = Some(explain_elapsed.as_micros());
        }
        Ok(profile_value_with_phase_timing(
            "node.find",
            model_name,
            &plan,
            profile.result.row_count(),
            profile.elapsed,
            Some(&profile.metrics),
            profile.phase_timings.take(),
        ))
    }

    pub fn edge_find(&self, request: EdgeFindRequest) -> Result<Vec<StoredRel>> {
        let query = self.edge_find_query_from_request(&request)?;
        self.find_relationships_with_query(&request.model, &query)
    }

    pub fn edge_find_response(&self, request: EdgeFindRequest) -> Result<RuntimeEdgeFindResponse> {
        let model = request.model.clone();
        let edges = self.edge_find(request)?;
        Ok(RuntimeEdgeFindResponse { model, edges })
    }

    pub fn explain(&self, request: ExplainRequest) -> Result<Value> {
        match request.query {
            QueryRequest::NodeFind(node_request) => {
                let query = self.node_find_query_from_request(&node_request)?;
                let plan = self.explain_node_find_query(&node_request.model, &query)?;
                Ok(explain_value("node.find", &node_request.model, &plan))
            }
            QueryRequest::EdgeFind(edge_request) => {
                let query = self.edge_find_query_from_request(&edge_request)?;
                let plan = self.explain_edge_find_query(&edge_request.model, &query)?;
                Ok(explain_value("edge.find", &edge_request.model, &plan))
            }
            QueryRequest::Traversal(traversal_request) => {
                let node_request = traversal_request.root;
                let query = self.node_find_query_from_request(&node_request)?;
                let plan = self.explain_node_find_query(&node_request.model, &query)?;
                Ok(explain_value("node.find", &node_request.model, &plan))
            }
        }
    }

    pub fn admin(&self, request: AdminRequest) -> Result<Value> {
        match request {
            AdminRequest::SchemaList => Ok(self.schema_value()),
            AdminRequest::IndexList => Ok(self.index_catalog_value()),
            AdminRequest::Summary => Ok(self.summary_value()),
            AdminRequest::Export(request) => {
                if let Some(path) = request.path {
                    self.export_to_json(path)?;
                }
                self.export_value()
            }
            AdminRequest::Save(_) | AdminRequest::Load(_) | AdminRequest::Import(_) => {
                Err(crate::GrmError::NotSupported(
                    "state-mutating admin requests are only available through CLI/session methods",
                ))
            }
        }
    }

    pub async fn profile(&self, request: ProfileRequest) -> Result<Value> {
        match request.query {
            QueryRequest::NodeFind(node_request) => {
                let query = self.node_find_query_from_request(&node_request)?;
                let explain_started = Instant::now();
                let plan = self.explain_node_find_query(&node_request.model, &query)?;
                let explain_elapsed = explain_started.elapsed();
                let mut profile = self
                    .profile_node_query(&node_request.model, &query, &plan)
                    .await?;
                if let Some(phase_timings) = profile.phase_timings.as_mut() {
                    phase_timings.explain = Some(explain_elapsed.as_micros());
                }
                Ok(profile_value_with_phase_timing(
                    "node.find",
                    &node_request.model,
                    &plan,
                    profile.result.row_count(),
                    profile.elapsed,
                    Some(&profile.metrics),
                    profile.phase_timings.take(),
                ))
            }
            QueryRequest::EdgeFind(edge_request) => {
                let query = self.edge_find_query_from_request(&edge_request)?;
                let plan = self.explain_edge_find_query(&edge_request.model, &query)?;
                let (rels, elapsed, metrics) =
                    self.profile_edge_query(&edge_request.model, &query, &plan)?;
                Ok(profile_value_with_phase_timing(
                    "edge.find",
                    &edge_request.model,
                    &plan,
                    rels.len(),
                    elapsed,
                    Some(&metrics),
                    None,
                ))
            }
            QueryRequest::Traversal(traversal_request) => {
                let node_request = traversal_request.root;
                let query = self.node_find_query_from_request(&node_request)?;
                let explain_started = Instant::now();
                let plan = self.explain_node_find_query(&node_request.model, &query)?;
                let explain_elapsed = explain_started.elapsed();
                let mut profile = self
                    .profile_node_query(&node_request.model, &query, &plan)
                    .await?;
                if let Some(phase_timings) = profile.phase_timings.as_mut() {
                    phase_timings.explain = Some(explain_elapsed.as_micros());
                }
                Ok(profile_value_with_phase_timing(
                    "node.find",
                    &node_request.model,
                    &plan,
                    profile.result.row_count(),
                    profile.elapsed,
                    Some(&profile.metrics),
                    profile.phase_timings.take(),
                ))
            }
        }
    }

    fn find_nodes_with_query(
        &self,
        model_name: &str,
        query: &NodeFindQuery,
    ) -> Result<Vec<StoredNode>> {
        let model = self
            .catalog
            .get_node_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let prop_filters = self.parse_model_predicates(&query.predicates, model)?;

        let indexed_property = prop_filters
            .iter()
            .find(|(_, op, value)| *op == CompareOp::Eq && !value.is_object())
            .map(|(key, _, value)| (key.as_str(), value));
        let mut nodes = self.client.backend().snapshot_nodes_filtered(
            &model.label,
            query.id_filter,
            indexed_property,
        );

        nodes.retain(|node| matches_predicates(&node.props, &prop_filters));
        if !query.order.is_empty() {
            self.sort_nodes(&mut nodes, model, &query.order)?;
        }
        nodes = apply_offset_limit(nodes, query.offset, query.limit);
        Ok(nodes)
    }

    async fn execute_node_query(
        &self,
        model_name: &str,
        query: &NodeFindQuery,
    ) -> Result<SessionQueryResult> {
        if query.traversals.is_empty() {
            let rows = self.find_nodes_with_query(model_name, query)?;
            let model = self
                .catalog
                .get_node_model(model_name)
                .ok_or(crate::GrmError::NotFound)?
                .clone();
            return Ok(SessionQueryResult::Nodes { model, rows });
        }

        self.execute_node_traversal_query(model_name, query).await
    }

    async fn profile_node_query(
        &self,
        model_name: &str,
        query: &NodeFindQuery,
        plan: &ExecutionPlan,
    ) -> Result<SessionProfileResult> {
        let total_started = Instant::now();
        let (result, metrics, phase_timings) = if query.traversals.is_empty() {
            let (result, metrics) = self.profile_flat_node_query(model_name, query, plan)?;
            (result, metrics, None)
        } else {
            let (result, metrics, phase_timings) = self
                .profile_traversal_query(model_name, query, plan)
                .await?;
            (result, metrics, Some(phase_timings))
        };
        Ok(SessionProfileResult {
            result,
            elapsed: total_started.elapsed(),
            metrics,
            phase_timings,
        })
    }

    fn profile_flat_node_query(
        &self,
        model_name: &str,
        query: &NodeFindQuery,
        plan: &ExecutionPlan,
    ) -> Result<(SessionQueryResult, Vec<ProfileStepMetrics>)> {
        let model = self
            .catalog
            .get_node_model(model_name)
            .ok_or(crate::GrmError::NotFound)?
            .clone();
        let prop_filters = self.parse_model_predicates(&query.predicates, &model)?;
        let indexed_property = prop_filters
            .iter()
            .find(|(_, op, value)| *op == CompareOp::Eq && !value.is_object())
            .map(|(key, _, value)| (key.as_str(), value));

        let mut metrics = Vec::new();
        let anchor_started = Instant::now();
        let mut nodes = self.client.backend().snapshot_nodes_filtered(
            &model.label,
            query.id_filter,
            indexed_property,
        );
        let anchor_elapsed = anchor_started.elapsed();
        push_step_metric(
            &mut metrics,
            plan,
            0,
            Some(0),
            Some(nodes.len()),
            Some(anchor_elapsed),
        );

        if let Some(filter_index) =
            plan_step_index(plan, |kind| matches!(kind, PlanStepKind::NodeFilter { .. }))
        {
            let input_rows = nodes.len();
            let filter_started = Instant::now();
            nodes.retain(|node| matches_predicates(&node.props, &prop_filters));
            push_step_metric(
                &mut metrics,
                plan,
                filter_index,
                Some(input_rows),
                Some(nodes.len()),
                Some(filter_started.elapsed()),
            );
        } else {
            nodes.retain(|node| matches_predicates(&node.props, &prop_filters));
        }

        let return_index = plan.steps.len().saturating_sub(1);
        let input_rows = nodes.len();
        let return_started = Instant::now();
        if !query.order.is_empty() {
            self.sort_nodes(&mut nodes, &model, &query.order)?;
        }
        nodes = apply_offset_limit(nodes, query.offset, query.limit);
        push_step_metric(
            &mut metrics,
            plan,
            return_index,
            Some(input_rows),
            Some(nodes.len()),
            Some(return_started.elapsed()),
        );

        Ok((SessionQueryResult::Nodes { model, rows: nodes }, metrics))
    }

    async fn profile_traversal_query(
        &self,
        model_name: &str,
        query: &NodeFindQuery,
        plan: &ExecutionPlan,
    ) -> Result<(
        SessionQueryResult,
        Vec<ProfileStepMetrics>,
        ProfilePhaseTimings,
    )> {
        let root_model = self
            .catalog
            .get_node_model(model_name)
            .ok_or(crate::GrmError::NotFound)?
            .clone();
        let prop_filters = self.parse_model_predicates(&query.predicates, &root_model)?;
        let indexed_property = prop_filters
            .iter()
            .find(|(_, op, value)| *op == CompareOp::Eq && !value.is_object())
            .map(|(key, _, value)| (key.as_str(), value));

        let mut metrics = Vec::new();
        let anchor_started = Instant::now();
        let root_candidates = self.client.backend().snapshot_nodes_filtered(
            &root_model.label,
            query.id_filter,
            indexed_property,
        );
        let anchor_metric_elapsed = anchor_started.elapsed();
        let mut metric_push_elapsed = Duration::ZERO;

        let metric_push_started = Instant::now();
        push_step_metric(
            &mut metrics,
            plan,
            0,
            Some(0),
            Some(root_candidates.len()),
            Some(anchor_metric_elapsed),
        );
        metric_push_elapsed += metric_push_started.elapsed();

        let execute_started = Instant::now();
        let result = self.execute_node_query(model_name, query).await?;
        let execute_elapsed = execute_started.elapsed();
        let result_rows = result.row_count();
        for (index, step) in plan.steps.iter().enumerate() {
            if matches!(
                step.kind,
                PlanStepKind::ExpandOut { .. }
                    | PlanStepKind::ExpandIn { .. }
                    | PlanStepKind::ExpandBoth { .. }
            ) {
                let metric_push_started = Instant::now();
                push_step_metric(&mut metrics, plan, index, None, None, None);
                metric_push_elapsed += metric_push_started.elapsed();
            }
        }
        for (index, step) in plan.steps.iter().enumerate() {
            if matches!(
                step.kind,
                PlanStepKind::NodeFilter { .. } | PlanStepKind::RelationshipFilter { .. }
            ) {
                let metric_push_started = Instant::now();
                push_step_metric(&mut metrics, plan, index, None, None, None);
                metric_push_elapsed += metric_push_started.elapsed();
            }
        }
        let return_index = plan.steps.len().saturating_sub(1);
        let metric_push_started = Instant::now();
        push_step_metric(
            &mut metrics,
            plan,
            return_index,
            None,
            Some(result_rows),
            None,
        );
        metric_push_elapsed += metric_push_started.elapsed();

        Ok((
            result,
            metrics,
            ProfilePhaseTimings {
                anchor_metric: Some(anchor_metric_elapsed.as_micros()),
                execute_node_query: Some(execute_elapsed.as_micros()),
                metric_push: Some(metric_push_elapsed.as_micros()),
                ..Default::default()
            },
        ))
    }

    async fn execute_node_traversal_query(
        &self,
        model_name: &str,
        query: &NodeFindQuery,
    ) -> Result<SessionQueryResult> {
        let root_model = self
            .catalog
            .get_node_model(model_name)
            .ok_or(crate::GrmError::NotFound)?
            .clone();
        let root_filters = self.parse_model_predicates(&query.predicates, &root_model)?;

        let plan = self.build_runtime_graph_query(&root_model, query)?;
        let end_filters = self.parse_model_predicates(&query.end_predicates, &plan.end_model)?;
        let edge_filters =
            self.parse_rel_predicates(&query.edge_predicates, &plan.return_rel_model)?;

        // End and edge filters decide which paths match, so they have to see
        // every path: the engine's one row per returned entity is only the
        // first path to that entity, which need not be a matching one. Graph
        // output draws every matched path, so it needs one row per path too.
        // Without those filters every path to an entity passes, and the
        // engine's cheaper one row per returned entity is the same answer.
        //
        // A root filter the engine anchor cannot evaluate is applied below, to
        // the rows. When the root is the returned entity there is one row per
        // root and that is enough. For `return=end` and `return=edge` the one
        // row kept for an end or edge may start at a root that fails the
        // filter, so those need every path too.
        let filters_root_rows = query.return_mode != SessionTraversalReturn::Root
            && root_filters
                .iter()
                .any(|(_, op, value)| !anchor_evaluates_root_filter(*op, value));
        let filters_paths =
            !end_filters.is_empty() || !edge_filters.is_empty() || filters_root_rows;
        let mut tx = self.client.transaction().await?;
        let result = if query.format == OutputFormat::Graph || filters_paths {
            tx.tx_mut()?.execute_graph_paths(&plan.graph_query).await?
        } else {
            tx.tx_mut()?.execute_graph(&plan.graph_query).await?
        };
        tx.commit().await?;

        // The typed comparison of a flat find decides which roots match. The
        // GraphQuery anchor has already applied the root filters it evaluates
        // the same way (see `anchor_evaluates_root_filter`); the others are
        // applied only here.
        let filtered_rows = result
            .rows
            .into_iter()
            .filter(|row| {
                row.values
                    .get(&plan.root_var)
                    .and_then(|value| value.as_node())
                    .map(|node| matches_predicates(&node.props, &root_filters))
                    .unwrap_or(false)
            })
            .filter(|row| {
                if end_filters.is_empty() {
                    return true;
                }

                row.values
                    .get(&plan.end_var)
                    .and_then(|value| value.as_node())
                    .map(|node| matches_predicates(&node.props, &end_filters))
                    .unwrap_or(false)
            })
            .filter(|row| {
                if edge_filters.is_empty() {
                    return true;
                }

                row.values
                    .get(&plan.return_rel_var)
                    .and_then(|value| match value {
                        crate::dsl::KernelValue::Rel(rel) => Some(rel),
                        _ => None,
                    })
                    .map(|rel| matches_predicates(&rel.props, &edge_filters))
                    .unwrap_or(false)
            })
            .collect::<Vec<_>>();

        if query.format == OutputFormat::Graph {
            let mut rows = filtered_rows;
            match plan.graph_query.return_kind() {
                ReturnKind::Node => {
                    let model = if query.return_mode == SessionTraversalReturn::Root {
                        &root_model
                    } else {
                        &plan.end_model
                    };
                    if !query.order.is_empty() {
                        sort_query_rows_by_node_return(
                            &mut rows,
                            &plan.graph_query,
                            model,
                            &query.order,
                        )?;
                    }
                }
                ReturnKind::Rel => {
                    if !query.order.is_empty() {
                        sort_query_rows_by_rel_return(
                            &mut rows,
                            &plan.graph_query,
                            &plan.return_rel_model,
                            &query.order,
                        )?;
                    }
                }
            }
            rows = page_graph_rows_by_returned_entity(
                rows,
                &plan.graph_query,
                query.offset,
                query.limit,
            );

            return Ok(SessionQueryResult::Graph(Box::new(SessionGraphResult {
                plan,
                rows,
                return_mode: query.return_mode,
            })));
        }

        // Node and edge results list each returned entity once, in the order
        // its first matching path was found.
        let filtered_rows = if filters_paths {
            first_row_per_returned_entity(filtered_rows, &plan.graph_query)
        } else {
            filtered_rows
        };

        match plan.graph_query.return_kind() {
            ReturnKind::Node => {
                let mut rows = filtered_rows
                    .into_iter()
                    .filter_map(|row| {
                        row.get_returned(&plan.graph_query)
                            .and_then(|value| value.as_node())
                            .map(stored_node_from_kernel)
                    })
                    .collect::<Vec<_>>();

                let model = if query.return_mode == SessionTraversalReturn::Root {
                    root_model
                } else {
                    plan.end_model.clone()
                };

                if !query.order.is_empty() {
                    self.sort_nodes(&mut rows, &model, &query.order)?;
                }
                rows = apply_offset_limit(rows, query.offset, query.limit);

                Ok(SessionQueryResult::Nodes { model, rows })
            }
            ReturnKind::Rel => {
                let mut rows = filtered_rows
                    .into_iter()
                    .filter_map(|row| {
                        row.get_returned(&plan.graph_query)
                            .and_then(|value| match value {
                                crate::dsl::KernelValue::Rel(rel) => {
                                    Some(stored_rel_from_kernel(rel))
                                }
                                _ => None,
                            })
                    })
                    .collect::<Vec<_>>();

                if !query.order.is_empty() {
                    self.sort_relationships(&mut rows, &plan.return_rel_model, &query.order)?;
                }
                rows = apply_offset_limit(rows, query.offset, query.limit);

                Ok(SessionQueryResult::Edges {
                    model: plan.return_rel_model,
                    rows,
                })
            }
        }
    }

    pub fn find_relationships(
        &self,
        model_name: &str,
        filters: &BTreeMap<String, String>,
    ) -> Result<Vec<StoredRel>> {
        let query = self.parse_edge_find_query(model_name, filters)?;
        self.find_relationships_with_query(model_name, &query)
    }

    pub fn explain_edge_find_terms(&self, model_name: &str, terms: &[QueryTerm]) -> Result<Value> {
        reject_introspection_format_terms(terms)?;
        let filters = collect_query_terms(terms);
        let query = self.parse_edge_find_query(model_name, &filters)?;
        let plan = self.explain_edge_find_query(model_name, &query)?;
        Ok(explain_value("edge.find", model_name, &plan))
    }

    pub fn profile_edge_find_terms(&self, model_name: &str, terms: &[QueryTerm]) -> Result<Value> {
        reject_introspection_format_terms(terms)?;
        let filters = collect_query_terms(terms);
        let query = self.parse_edge_find_query(model_name, &filters)?;
        let plan = self.explain_edge_find_query(model_name, &query)?;
        let (rels, elapsed, metrics) = self.profile_edge_query(model_name, &query, &plan)?;
        Ok(profile_value(
            "edge.find",
            model_name,
            &plan,
            rels.len(),
            elapsed,
            Some(&metrics),
        ))
    }

    fn find_relationships_with_query(
        &self,
        model_name: &str,
        query: &EdgeFindQuery,
    ) -> Result<Vec<StoredRel>> {
        let model = self
            .catalog
            .get_rel_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let prop_filters = self.parse_rel_predicates(&query.predicates, model)?;

        let mut rels = self.client.backend().snapshot_relationships_filtered(
            &model.rel_type,
            query.id_filter,
            query.from_filter,
            query.to_filter,
        );

        rels.retain(|rel| matches_predicates(&rel.props, &prop_filters));
        if !query.order.is_empty() {
            self.sort_relationships(&mut rels, model, &query.order)?;
        }
        rels = apply_offset_limit(rels, query.offset, query.limit);
        Ok(rels)
    }

    fn profile_edge_query(
        &self,
        model_name: &str,
        query: &EdgeFindQuery,
        plan: &ExecutionPlan,
    ) -> Result<(Vec<StoredRel>, Duration, Vec<ProfileStepMetrics>)> {
        let total_started = Instant::now();
        let model = self
            .catalog
            .get_rel_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let prop_filters = self.parse_rel_predicates(&query.predicates, model)?;
        let mut metrics = Vec::new();

        let anchor_started = Instant::now();
        let mut rels = self.client.backend().snapshot_relationships_filtered(
            &model.rel_type,
            query.id_filter,
            query.from_filter,
            query.to_filter,
        );
        push_step_metric(
            &mut metrics,
            plan,
            0,
            Some(0),
            Some(rels.len()),
            Some(anchor_started.elapsed()),
        );

        if let Some(filter_index) = plan_step_index(plan, |kind| {
            matches!(kind, PlanStepKind::RelationshipFilter { .. })
        }) {
            let input_rows = rels.len();
            let filter_started = Instant::now();
            rels.retain(|rel| matches_predicates(&rel.props, &prop_filters));
            push_step_metric(
                &mut metrics,
                plan,
                filter_index,
                Some(input_rows),
                Some(rels.len()),
                Some(filter_started.elapsed()),
            );
        } else {
            rels.retain(|rel| matches_predicates(&rel.props, &prop_filters));
        }

        let return_index = plan.steps.len().saturating_sub(1);
        let input_rows = rels.len();
        let return_started = Instant::now();
        if !query.order.is_empty() {
            self.sort_relationships(&mut rels, model, &query.order)?;
        }
        rels = apply_offset_limit(rels, query.offset, query.limit);
        push_step_metric(
            &mut metrics,
            plan,
            return_index,
            Some(input_rows),
            Some(rels.len()),
            Some(return_started.elapsed()),
        );

        Ok((rels, total_started.elapsed(), metrics))
    }

    fn explain_node_find_query(
        &self,
        model_name: &str,
        query: &NodeFindQuery,
    ) -> Result<ExecutionPlan> {
        let model = self
            .catalog
            .get_node_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;

        if query.traversals.is_empty() {
            let prop_filters = self.parse_model_predicates(&query.predicates, model)?;
            validate_node_order_fields(model, &query.order)?;

            let var = VarId(0);
            let labels = vec![model.label.clone()];
            let mut steps = Vec::new();
            let selected_equality_key = prop_filters
                .iter()
                .find(|(_, op, _)| *op == CompareOp::Eq)
                .map(|(key, _, _)| key.clone());
            if let Some(id) = query.id_filter {
                steps.push(
                    PlanStep::new(PlanStepKind::NodeById {
                        var,
                        labels: labels.clone(),
                        id,
                    })
                    .with_planner(
                        PlannerStepMetadata::new(
                            Some(format!("id={id}")),
                            node_candidate_access_paths(query, &prop_filters),
                            Some(AccessPath::NodeIdLookup),
                            predicate_keys(&prop_filters),
                        )
                        .with_paging(
                            order_terms(&query.order),
                            query.limit,
                            query.offset,
                        ),
                    ),
                );
            } else if let Some(key) = selected_equality_key.as_deref() {
                steps.push(
                    PlanStep::new(PlanStepKind::NodePropertySeek {
                        var,
                        labels: labels.clone(),
                        key: key.to_string(),
                    })
                    .with_planner(
                        PlannerStepMetadata::new(
                            Some(format!("{}.{}", model.label, key)),
                            node_candidate_access_paths(query, &prop_filters),
                            Some(AccessPath::NodePropertyIndex),
                            residual_predicate_keys(&prop_filters, Some(key)),
                        )
                        .with_paging(
                            order_terms(&query.order),
                            query.limit,
                            query.offset,
                        ),
                    ),
                );
            } else {
                steps.push(
                    PlanStep::new(PlanStepKind::NodeLabelScan {
                        var,
                        labels: labels.clone(),
                    })
                    .with_planner(
                        PlannerStepMetadata::new(
                            Some(model.label.clone()),
                            node_candidate_access_paths(query, &prop_filters),
                            Some(AccessPath::NodeLabelIndex),
                            predicate_keys(&prop_filters),
                        )
                        .with_paging(
                            order_terms(&query.order),
                            query.limit,
                            query.offset,
                        ),
                    ),
                );
            }

            let residual_filter_keys = if query.id_filter.is_some() {
                predicate_keys(&prop_filters)
            } else if let Some(key) = selected_equality_key.as_deref() {
                residual_predicate_keys(&prop_filters, Some(key))
            } else {
                predicate_keys(&prop_filters)
            };
            if !residual_filter_keys.is_empty() {
                steps.push(PlanStep::new(PlanStepKind::NodeFilter {
                    var,
                    labels: labels.clone(),
                    id: None,
                    keys: residual_filter_keys,
                }));
            }

            steps.push(PlanStep::new(PlanStepKind::Return {
                var,
                kind: ReturnKind::Node,
            }));
            return Ok(ExecutionPlan::new(steps));
        }

        let runtime_plan = self.build_runtime_graph_query(model, query)?;
        let end_filters =
            self.parse_model_predicates(&query.end_predicates, &runtime_plan.end_model)?;
        let edge_filters =
            self.parse_rel_predicates(&query.edge_predicates, &runtime_plan.return_rel_model)?;

        match runtime_plan.graph_query.return_kind() {
            ReturnKind::Node => {
                let return_model = if query.return_mode == SessionTraversalReturn::Root {
                    model
                } else {
                    &runtime_plan.end_model
                };
                validate_node_order_fields(return_model, &query.order)?;
            }
            ReturnKind::Rel => {
                validate_rel_order_fields(&runtime_plan.return_rel_model, &query.order)?;
            }
        }

        let mut plan = ExecutionPlan::for_graph_query(&runtime_plan.graph_query);
        let root_filters = self.parse_model_predicates(&query.predicates, model)?;
        if let Some(first_step) = plan.steps.first_mut() {
            let selected = first_step.kind.access_path();
            first_step.planner = Some(
                PlannerStepMetadata::new(
                    selected.map(|path| match path {
                        AccessPath::NodeIdLookup => query
                            .id_filter
                            .map(|id| format!("id={id}"))
                            .unwrap_or_else(|| model.label.clone()),
                        AccessPath::NodePropertyIndex => root_filters
                            .iter()
                            .find(|(_, op, _)| *op == CompareOp::Eq)
                            .map(|(key, _, _)| format!("{}.{}", model.label, key))
                            .unwrap_or_else(|| model.label.clone()),
                        _ => model.label.clone(),
                    }),
                    node_candidate_access_paths(query, &root_filters),
                    selected,
                    match selected {
                        Some(AccessPath::NodeIdLookup) => predicate_keys(&root_filters),
                        Some(AccessPath::NodePropertyIndex) => root_filters
                            .iter()
                            .find(|(_, op, _)| *op == CompareOp::Eq)
                            .map(|(key, _, _)| residual_predicate_keys(&root_filters, Some(key)))
                            .unwrap_or_else(|| predicate_keys(&root_filters)),
                        _ => predicate_keys(&root_filters),
                    },
                )
                .with_paging(order_terms(&query.order), query.limit, query.offset),
            );
        }
        for step in &mut plan.steps {
            if matches!(
                step.kind,
                PlanStepKind::ExpandOut { .. }
                    | PlanStepKind::ExpandIn { .. }
                    | PlanStepKind::ExpandBoth { .. }
            ) {
                let selected = step.kind.access_path();
                step.planner = Some(PlannerStepMetadata::new(
                    Some(step.to_string()),
                    step.kind
                        .candidate_index_names()
                        .into_iter()
                        .filter_map(access_path_for_index_name)
                        .collect(),
                    selected,
                    Vec::new(),
                ));
            }
        }
        let return_step = plan.steps.pop();
        let selected_root_path = plan.steps.first().and_then(|step| step.kind.access_path());
        let root_residual_filters = match selected_root_path {
            Some(AccessPath::NodeIdLookup) => predicate_keys(&root_filters),
            Some(AccessPath::NodePropertyIndex) => root_filters
                .iter()
                .find(|(_, op, _)| *op == CompareOp::Eq)
                .map(|(key, _, _)| residual_predicate_keys(&root_filters, Some(key)))
                .unwrap_or_else(|| predicate_keys(&root_filters)),
            _ => predicate_keys(&root_filters),
        };
        if !root_residual_filters.is_empty() {
            plan.steps.push(PlanStep::new(PlanStepKind::NodeFilter {
                var: runtime_plan.root_var,
                labels: vec![model.label.clone()],
                id: query.id_filter,
                keys: root_residual_filters,
            }));
        }
        if !end_filters.is_empty() {
            plan.steps.push(PlanStep::new(PlanStepKind::NodeFilter {
                var: runtime_plan.end_var,
                labels: vec![runtime_plan.end_model.label.clone()],
                id: None,
                keys: end_filters
                    .iter()
                    .map(|(key, _, _)| key.clone())
                    .collect::<Vec<_>>(),
            }));
        }
        if !edge_filters.is_empty() {
            plan.steps
                .push(PlanStep::new(PlanStepKind::RelationshipFilter {
                    var: runtime_plan.return_rel_var,
                    rel_type: runtime_plan.return_rel_model.rel_type.clone(),
                    keys: edge_filters
                        .iter()
                        .map(|(key, _, _)| key.clone())
                        .collect::<Vec<_>>(),
                }));
        }
        if let Some(return_step) = return_step {
            plan.steps.push(return_step);
        }
        Ok(plan)
    }

    fn explain_edge_find_query(
        &self,
        model_name: &str,
        query: &EdgeFindQuery,
    ) -> Result<ExecutionPlan> {
        let model = self
            .catalog
            .get_rel_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        let prop_filters = self.parse_rel_predicates(&query.predicates, model)?;
        validate_rel_order_fields(model, &query.order)?;

        let var = VarId(0);
        let mut steps = Vec::new();
        if let Some(id) = query.id_filter {
            steps.push(
                PlanStep::new(PlanStepKind::RelationshipById {
                    var,
                    rel_type: model.rel_type.clone(),
                    id,
                })
                .with_planner(
                    PlannerStepMetadata::new(
                        Some(format!("id={id}")),
                        edge_candidate_access_paths(query),
                        Some(AccessPath::RelationshipIdLookup),
                        predicate_keys(&prop_filters),
                    )
                    .with_paging(
                        order_terms(&query.order),
                        query.limit,
                        query.offset,
                    ),
                ),
            );
        } else if query.from_filter.is_some() || query.to_filter.is_some() {
            let selected = match (query.from_filter, query.to_filter) {
                (Some(_), Some(_)) => AccessPath::RelationshipEndpointAdjacency,
                (Some(_), None) => AccessPath::OutgoingAdjacency,
                (None, Some(_)) => AccessPath::IncomingAdjacency,
                (None, None) => AccessPath::RelationshipTypeIndex,
            };
            steps.push(
                PlanStep::new(PlanStepKind::RelationshipEndpointSeek {
                    var,
                    rel_type: model.rel_type.clone(),
                    from: query.from_filter,
                    to: query.to_filter,
                })
                .with_planner(
                    PlannerStepMetadata::new(
                        Some(edge_endpoint_anchor(query)),
                        edge_candidate_access_paths(query),
                        Some(selected),
                        predicate_keys(&prop_filters),
                    )
                    .with_paging(
                        order_terms(&query.order),
                        query.limit,
                        query.offset,
                    ),
                ),
            );
        } else {
            steps.push(
                PlanStep::new(PlanStepKind::RelationshipTypeScan {
                    var,
                    rel_type: model.rel_type.clone(),
                })
                .with_planner(
                    PlannerStepMetadata::new(
                        Some(model.rel_type.clone()),
                        edge_candidate_access_paths(query),
                        Some(AccessPath::RelationshipTypeIndex),
                        predicate_keys(&prop_filters),
                    )
                    .with_paging(
                        order_terms(&query.order),
                        query.limit,
                        query.offset,
                    ),
                ),
            );
        }

        let filter_keys = prop_filters
            .iter()
            .map(|(key, _, _)| key.clone())
            .collect::<Vec<_>>();
        if !filter_keys.is_empty() {
            steps.push(PlanStep::new(PlanStepKind::RelationshipFilter {
                var,
                rel_type: model.rel_type.clone(),
                keys: filter_keys,
            }));
        }
        steps.push(PlanStep::new(PlanStepKind::Return {
            var,
            kind: ReturnKind::Rel,
        }));
        Ok(ExecutionPlan::new(steps))
    }

    fn parse_model_predicates(
        &self,
        predicates: &[SessionPredicate],
        model: &RuntimeNodeModel,
    ) -> Result<Vec<(String, CompareOp, Value)>> {
        let mut parsed = Vec::new();
        for predicate in predicates {
            let Some(field) = model.field(&predicate.field) else {
                return Err(crate::GrmError::Constraint(format!(
                    "unknown field '{}' for model '{}'",
                    predicate.field, model.name
                )));
            };

            let value = predicate_value(
                &predicate.value,
                field.value_type,
                &predicate.field,
                "model",
                &model.name,
            )?;
            parsed.push((predicate.field.clone(), predicate.op, value));
        }
        Ok(parsed)
    }

    fn parse_model_filters(
        &self,
        filters: &BTreeMap<String, String>,
        model: &RuntimeNodeModel,
    ) -> Result<BTreeMap<String, Value>> {
        let mut parsed = BTreeMap::new();
        for (key, raw) in filters {
            if key == "id" || key == &model.id_field_name {
                continue;
            }

            let Some(field) = model.field(key) else {
                return Err(crate::GrmError::Constraint(format!(
                    "unknown field '{}' for model '{}'",
                    key, model.name
                )));
            };

            parsed.insert(key.clone(), field.value_type.parse_value(raw)?);
        }
        Ok(parsed)
    }

    fn parse_rel_predicates(
        &self,
        predicates: &[SessionPredicate],
        model: &RuntimeRelModel,
    ) -> Result<Vec<(String, CompareOp, Value)>> {
        let mut parsed = Vec::new();
        for predicate in predicates {
            let Some(field) = model.field(&predicate.field) else {
                return Err(crate::GrmError::Constraint(format!(
                    "unknown field '{}' for link '{}'",
                    predicate.field, model.name
                )));
            };

            let value = predicate_value(
                &predicate.value,
                field.value_type,
                &predicate.field,
                "link",
                &model.name,
            )?;
            parsed.push((predicate.field.clone(), predicate.op, value));
        }
        Ok(parsed)
    }

    fn parse_rel_filters(
        &self,
        filters: &BTreeMap<String, String>,
        model: &RuntimeRelModel,
    ) -> Result<BTreeMap<String, Value>> {
        let mut parsed = BTreeMap::new();
        for (key, raw) in filters {
            if key == "id" || key == &model.id_field_name || key == "from" || key == "to" {
                continue;
            }

            let Some(field) = model.field(key) else {
                return Err(crate::GrmError::Constraint(format!(
                    "unknown field '{}' for link '{}'",
                    key, model.name
                )));
            };

            parsed.insert(key.clone(), field.value_type.parse_value(raw)?);
        }
        Ok(parsed)
    }

    fn parse_node_find_query(
        &self,
        model_name: &str,
        filters: &BTreeMap<String, String>,
    ) -> Result<NodeFindQuery> {
        let model = self
            .catalog
            .get_node_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        parse_node_find_query(filters, model, self.node_id_type())
    }

    fn parse_node_find_terms(
        &self,
        model_name: &str,
        terms: &[QueryTerm],
    ) -> Result<NodeFindQuery> {
        let model = self
            .catalog
            .get_node_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        parse_node_find_terms(terms, model, self.node_id_type())
    }

    fn node_find_query_from_request(&self, request: &NodeFindRequest) -> Result<NodeFindQuery> {
        let model = self
            .catalog
            .get_node_model(&request.model)
            .ok_or(crate::GrmError::NotFound)?;

        let mut query = NodeFindQuery {
            limit: request.limit,
            offset: request.offset,
            id_filter: request.id,
            return_mode: request
                .return_mode
                .map(session_traversal_return)
                .unwrap_or_default(),
            order: request
                .order
                .iter()
                .map(|order| SessionOrder {
                    field: order.field.clone(),
                    direction: session_sort_direction(order.direction),
                })
                .collect(),
            traversals: request
                .traversals
                .iter()
                .map(|step| SessionTraversalStep {
                    direction: session_traversal_direction(step.direction),
                    rel_model_name: step.edge_model.clone(),
                    end_model_name: step.end_model.clone(),
                })
                .collect(),
            ..Default::default()
        };

        for predicate in &request.predicates {
            if predicate.field == "id" || predicate.field == model.id_field_name {
                if predicate.op != PredicateOp::Eq {
                    return Err(crate::GrmError::Constraint(format!(
                        "backend id filter '{}' only supports '='",
                        predicate.field
                    )));
                }
                query.id_filter = Some(typed_id_value_to_i64(
                    &predicate.value,
                    self.node_id_type(),
                    &predicate.field,
                )?);
                continue;
            }
            query.predicates.push(session_predicate(predicate));
        }
        query.end_predicates = request
            .end_predicates
            .iter()
            .map(session_predicate)
            .collect();
        query.edge_predicates = request
            .edge_predicates
            .iter()
            .map(session_predicate)
            .collect();

        if query.traversals.is_empty() {
            if !query.end_predicates.is_empty() || !query.edge_predicates.is_empty() {
                return Err(crate::GrmError::Constraint(
                    "traversal filters require at least one traversal step".into(),
                ));
            }
            if query.return_mode != SessionTraversalReturn::End {
                return Err(crate::GrmError::Constraint(
                    "return=root|end|edge is only supported with traversal steps".into(),
                ));
            }
        }

        Ok(query)
    }

    fn parse_edge_find_query(
        &self,
        model_name: &str,
        filters: &BTreeMap<String, String>,
    ) -> Result<EdgeFindQuery> {
        let model = self
            .catalog
            .get_rel_model(model_name)
            .ok_or(crate::GrmError::NotFound)?;
        parse_edge_find_query(filters, model, self.rel_id_type(), self.node_id_type())
    }

    fn edge_find_query_from_request(&self, request: &EdgeFindRequest) -> Result<EdgeFindQuery> {
        let model = self
            .catalog
            .get_rel_model(&request.model)
            .ok_or(crate::GrmError::NotFound)?;

        let mut query = EdgeFindQuery {
            limit: request.limit,
            offset: request.offset,
            id_filter: request.id,
            from_filter: request.from,
            to_filter: request.to,
            order: request
                .order
                .iter()
                .map(|order| SessionOrder {
                    field: order.field.clone(),
                    direction: session_sort_direction(order.direction),
                })
                .collect(),
            ..Default::default()
        };

        for predicate in &request.predicates {
            match predicate.field.as_str() {
                field if field == "id" || field == model.id_field_name => {
                    require_eq_special_filter(predicate)?;
                    query.id_filter = Some(typed_id_value_to_i64(
                        &predicate.value,
                        self.rel_id_type(),
                        field,
                    )?);
                }
                _ => query.predicates.push(session_predicate(predicate)),
            }
        }

        Ok(query)
    }

    pub fn parse_backend_id(
        &self,
        raw: &str,
        id_type: crate::BackendIdType,
        subject: &str,
    ) -> Result<i64> {
        match id_type {
            crate::BackendIdType::Int64 => raw
                .trim()
                .parse::<i64>()
                .map_err(|_| crate::GrmError::Constraint(format!("{subject} must be an int id"))),
            crate::BackendIdType::Uuid => Err(crate::GrmError::NotSupported(
                "uuid runtime session ids are not supported by this backend yet",
            )),
        }
    }

    fn sort_nodes(
        &self,
        nodes: &mut [StoredNode],
        model: &RuntimeNodeModel,
        orders: &[SessionOrder],
    ) -> Result<()> {
        validate_node_order_fields(model, orders)?;
        nodes.sort_by(|left, right| compare_node_order_values(left, right, model, orders));
        Ok(())
    }

    fn sort_relationships(
        &self,
        rels: &mut [StoredRel],
        model: &RuntimeRelModel,
        orders: &[SessionOrder],
    ) -> Result<()> {
        validate_rel_order_fields(model, orders)?;
        rels.sort_by(|left, right| compare_rel_order_values(left, right, model, orders));
        Ok(())
    }

    fn build_runtime_graph_query(
        &self,
        root_model: &RuntimeNodeModel,
        query: &NodeFindQuery,
    ) -> Result<RuntimeTraversalPlan> {
        let mut vg = VarGen::default();
        let root_var = vg.fresh();
        let root_labels = leak_labels(&root_model.label);
        // Only the filters the engine evaluates as a flat find would go into
        // the anchor. The caller applies every root filter to the rows.
        let root_filters = self
            .parse_model_predicates(&query.predicates, root_model)?
            .into_iter()
            .filter(|(_, op, value)| anchor_evaluates_root_filter(*op, value))
            .map(|(key, op, value)| crate::dsl::PropertyFilter {
                key: leak_string(key),
                op,
                value,
            })
            .collect::<Vec<_>>();

        let mut matches = vec![MatchClause::Node(NodeMatch {
            var: root_var,
            labels: root_labels,
            id_filter: query.id_filter,
            property_filters: root_filters,
        })];

        let mut current_var = root_var;
        let mut current_model = root_model.clone();
        let mut last_rel_var = None;
        let mut last_rel_model = None;

        for step in &query.traversals {
            let start_model = current_model.clone();
            let end_model = self
                .catalog
                .get_node_model(&step.end_model_name)
                .ok_or(crate::GrmError::Constraint(format!(
                    "unknown traversal end model '{}'",
                    step.end_model_name
                )))?
                .clone();

            let rel_model = match &step.rel_model_name {
                Some(name) => Some(
                    self.catalog
                        .get_rel_model(name)
                        .ok_or(crate::GrmError::Constraint(format!(
                            "unknown traversal link '{name}'"
                        )))?
                        .clone(),
                ),
                None => resolve_any_traversal_model(
                    &self.catalog,
                    &start_model,
                    &end_model,
                    step.direction,
                )?,
            };

            if let Some(rel_model) = &rel_model {
                validate_traversal_step_models(
                    &start_model,
                    &end_model,
                    rel_model,
                    step.direction,
                )?;
            }

            let rel_var = vg.fresh();
            let end_var = vg.fresh();
            let rel_type = rel_model
                .as_ref()
                .map(|model| leak_string(model.rel_type.clone()));
            let end_labels = leak_labels(&end_model.label);

            matches.push(MatchClause::Hop(HopMatch {
                start: current_var,
                rel_type,
                rel_var,
                dir: step.direction,
                end: end_var,
                end_labels,
            }));
            matches.push(MatchClause::Node(NodeMatch {
                var: end_var,
                labels: end_labels,
                id_filter: None,
                property_filters: vec![],
            }));

            current_var = end_var;
            current_model = end_model;
            last_rel_var = Some(rel_var);
            last_rel_model = rel_model;
        }

        let return_value = match query.return_mode {
            SessionTraversalReturn::Root => Return::Node(root_var),
            SessionTraversalReturn::End => Return::Node(current_var),
            SessionTraversalReturn::Edge => Return::Rel(last_rel_var.ok_or_else(|| {
                crate::GrmError::Constraint(
                    "return=edge requires at least one traversal hop".into(),
                )
            })?),
        };

        let graph_query = GraphQuery {
            matches,
            where_: vec![],
            ret: return_value,
            limit: None,
            offset: None,
        };
        graph_query.validate()?;

        let return_rel_model = last_rel_model.ok_or_else(|| {
            crate::GrmError::Constraint(
                "traversal query requires at least one traversal hop".into(),
            )
        })?;

        Ok(RuntimeTraversalPlan {
            graph_query,
            root_var,
            end_var: current_var,
            return_rel_var: last_rel_var.unwrap(),
            end_model: current_model,
            return_rel_model,
        })
    }
}

fn interchange_fields(fields: &[RuntimeField]) -> Vec<InterchangeField> {
    fields
        .iter()
        .map(|field| InterchangeField {
            name: field.name.clone(),
            value_type: field.value_type.keyword().to_string(),
            required: field.required,
        })
        .collect()
}

fn build_imported_interchange(
    document: InterchangeDocument,
) -> Result<(SessionModelCatalog, GraphStore)> {
    validate_interchange_header(&document)?;

    let mut catalog = SessionModelCatalog::new();
    for model in document.schema.nodes {
        let id_type = parse_interchange_id_type(&model.id_type)?;
        let fields = interchange_runtime_fields(model.fields)?;
        catalog.register_node_model(RuntimeNodeModel::new(
            model.name,
            model.id_field,
            id_type,
            fields,
        )?)?;
    }

    for model in document.schema.edges {
        let id_type = parse_interchange_id_type(&model.id_type)?;
        let fields = interchange_runtime_fields(model.fields)?;
        let rel_model = RuntimeRelModel::new(
            model.name,
            model.from,
            model.to,
            model.id_field,
            id_type,
            fields,
        )?;
        if catalog.get_node_model(&rel_model.from_model).is_none() {
            return Err(crate::GrmError::Constraint(format!(
                "from model '{}' is not defined in import schema",
                rel_model.from_model
            )));
        }
        if catalog.get_node_model(&rel_model.to_model).is_none() {
            return Err(crate::GrmError::Constraint(format!(
                "to model '{}' is not defined in import schema",
                rel_model.to_model
            )));
        }
        catalog.register_rel_model(rel_model)?;
    }

    let mut store = GraphStore::default();
    let mut max_node_id = 0;
    for node in document.data.nodes {
        if node.id <= 0 {
            return Err(crate::GrmError::Constraint(format!(
                "imported node id '{}' must be positive",
                node.id
            )));
        }
        let model = catalog.get_node_model(&node.model).ok_or_else(|| {
            crate::GrmError::Constraint(format!(
                "node model '{}' is not defined in import schema",
                node.model
            ))
        })?;
        validate_interchange_props("node", &model.name, &model.fields, &node.props)?;
        let inserted = store.insert_node(
            node.id,
            StoredNode {
                id: node.id,
                labels: vec![model.label.clone()],
                props: node.props,
            },
        );
        if inserted.is_some() {
            return Err(crate::GrmError::Constraint(format!(
                "import contains duplicate node id '{}'",
                node.id
            )));
        }
        max_node_id = max_node_id.max(node.id);
    }

    let mut max_rel_id = 0;
    for edge in document.data.edges {
        if edge.id <= 0 {
            return Err(crate::GrmError::Constraint(format!(
                "imported edge id '{}' must be positive",
                edge.id
            )));
        }
        let model = catalog.get_rel_model(&edge.model).ok_or_else(|| {
            crate::GrmError::Constraint(format!(
                "edge model '{}' is not defined in import schema",
                edge.model
            ))
        })?;
        validate_interchange_props("edge", &model.name, &model.fields, &edge.props)?;
        let from = store.nodes.get(&edge.from).ok_or_else(|| {
            crate::GrmError::Constraint(format!(
                "edge '{}' references missing from node '{}'",
                edge.id, edge.from
            ))
        })?;
        let to = store.nodes.get(&edge.to).ok_or_else(|| {
            crate::GrmError::Constraint(format!(
                "edge '{}' references missing to node '{}'",
                edge.id, edge.to
            ))
        })?;
        if !from.labels.iter().any(|label| label == &model.from_model) {
            return Err(crate::GrmError::Constraint(format!(
                "edge '{}' from node '{}' does not match model '{}'",
                edge.id, edge.from, model.from_model
            )));
        }
        if !to.labels.iter().any(|label| label == &model.to_model) {
            return Err(crate::GrmError::Constraint(format!(
                "edge '{}' to node '{}' does not match model '{}'",
                edge.id, edge.to, model.to_model
            )));
        }

        let inserted = store.insert_relationship(
            edge.id,
            StoredRel {
                id: edge.id,
                rel_type: model.rel_type.clone(),
                from: edge.from,
                to: edge.to,
                props: edge.props,
            },
        );
        if inserted.is_some() {
            return Err(crate::GrmError::Constraint(format!(
                "import contains duplicate edge id '{}'",
                edge.id
            )));
        }
        max_rel_id = max_rel_id.max(edge.id);
    }

    store.next_node_id = max_node_id + 1;
    store.next_rel_id = max_rel_id + 1;

    Ok((catalog, store))
}

fn validate_interchange_header(document: &InterchangeDocument) -> Result<()> {
    if document.format != "grm.interchange" {
        return Err(crate::GrmError::Constraint(
            "import file is not a grm.interchange document".into(),
        ));
    }
    if document.version != 1 {
        return Err(crate::GrmError::Constraint(format!(
            "unsupported import version '{}'",
            document.version
        )));
    }
    if document.kind != "graph" {
        return Err(crate::GrmError::Constraint(format!(
            "unsupported import kind '{}'",
            document.kind
        )));
    }
    parse_interchange_id_type(&document.identity.node)?;
    parse_interchange_id_type(&document.identity.edge)?;
    Ok(())
}

fn parse_interchange_id_type(input: &str) -> Result<crate::BackendIdType> {
    match input {
        "int" => Ok(crate::BackendIdType::Int64),
        other => Err(crate::GrmError::Constraint(format!(
            "unsupported import id type '{other}'"
        ))),
    }
}

fn interchange_runtime_fields(fields: Vec<InterchangeField>) -> Result<Vec<RuntimeField>> {
    fields
        .into_iter()
        .map(|field| {
            let value_type =
                RuntimeValueType::parse_keyword(&field.value_type).ok_or_else(|| {
                    crate::GrmError::Constraint(format!(
                        "unsupported import field type '{}'",
                        field.value_type
                    ))
                })?;
            Ok(RuntimeField {
                name: field.name,
                value_type,
                required: field.required,
            })
        })
        .collect()
}

fn validate_interchange_props(
    kind: &str,
    model_name: &str,
    fields: &[RuntimeField],
    props: &BTreeMap<String, Value>,
) -> Result<()> {
    for key in props.keys() {
        if !fields.iter().any(|field| field.name == *key) {
            return Err(crate::GrmError::Constraint(format!(
                "unknown field '{key}' for imported {kind} model '{model_name}'"
            )));
        }
    }

    for field in fields {
        match props.get(&field.name) {
            Some(value) => validate_interchange_value_type(kind, model_name, field, value)?,
            None if field.required => {
                return Err(crate::GrmError::Constraint(format!(
                    "missing required field '{}' for imported {} model '{}'",
                    field.name, kind, model_name
                )));
            }
            None => {}
        }
    }

    Ok(())
}

fn validate_interchange_value_type(
    kind: &str,
    model_name: &str,
    field: &RuntimeField,
    value: &Value,
) -> Result<()> {
    let matches = validate_value_for_kind(field.value_type.into(), value);
    if matches {
        return Ok(());
    }

    Err(crate::GrmError::Constraint(format!(
        "field '{}' for imported {} model '{}' must be {}",
        field.name,
        kind,
        model_name,
        field.value_type.keyword()
    )))
}

#[derive(Debug, Clone)]
struct RuntimeTraversalPlan {
    graph_query: GraphQuery,
    root_var: crate::dsl::VarId,
    end_var: crate::dsl::VarId,
    return_rel_var: crate::dsl::VarId,
    end_model: RuntimeNodeModel,
    return_rel_model: RuntimeRelModel,
}

pub struct CliSession<R: BufRead, W: Write> {
    state: SessionState,
    reader: R,
    writer: W,
    prompt_name: &'static str,
    autocommit: Option<Autocommit>,
    colors: SessionColors,
    output_mode: SessionOutputMode,
    script_summary: ScriptSummary,
    bindings: BTreeMap<String, i64>,
    script_tx: Option<ScriptTransaction>,
}

impl<R: BufRead, W: Write> CliSession<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self::with_colors(SessionState::new(), reader, writer, SessionColors::plain())
    }

    pub fn new_with_color(reader: R, writer: W, enabled: bool) -> Self {
        Self::with_colors(
            SessionState::new(),
            reader,
            writer,
            SessionColors::for_terminal(enabled),
        )
    }

    pub fn with_state(state: SessionState, reader: R, writer: W) -> Self {
        Self::with_colors(state, reader, writer, SessionColors::plain())
    }

    pub fn with_state_and_color(state: SessionState, reader: R, writer: W, enabled: bool) -> Self {
        Self::with_colors(state, reader, writer, SessionColors::for_terminal(enabled))
    }

    fn with_colors(state: SessionState, reader: R, writer: W, colors: SessionColors) -> Self {
        Self {
            state,
            reader,
            writer,
            prompt_name: "session",
            autocommit: None,
            colors,
            output_mode: SessionOutputMode::Interactive,
            script_summary: ScriptSummary::default(),
            bindings: BTreeMap::new(),
            script_tx: None,
        }
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    pub fn into_parts(self) -> (SessionState, R, W) {
        (self.state, self.reader, self.writer)
    }

    pub fn enable_autocommit_json(&mut self, path: impl Into<PathBuf>) -> Result<()> {
        self.enable_autocommit(SessionFileFormat::Json, path.into())
    }

    pub fn enable_autocommit_binary(&mut self, path: impl Into<PathBuf>) -> Result<()> {
        self.enable_autocommit(SessionFileFormat::Binary, path.into())
    }

    pub fn disable_autocommit(&mut self) {
        self.autocommit = None;
    }

    pub fn write_startup_autocommit_off(&mut self) -> Result<()> {
        writeln!(
            self.writer,
            "Autocommit: off. Changes are in memory until session.save or session.autocommit is enabled."
        )?;
        Ok(())
    }

    pub fn write_startup_autocommit_on(&mut self, path: impl AsRef<Path>) -> Result<()> {
        writeln!(
            self.writer,
            "Autocommit: on -> {}. Successful edits will be persisted automatically.",
            path.as_ref().display()
        )?;
        Ok(())
    }

    pub fn compact_autocommit(&mut self) -> Result<SessionCompactSummary> {
        self.recover_failed_save()?;
        let Some(autocommit) = &mut self.autocommit else {
            return Err(crate::GrmError::Constraint(
                "session.compact requires autocommit to be enabled".into(),
            ));
        };

        autocommit.checkpoint(&self.state)?;
        let summary = SessionCompactSummary {
            format_flag: format_flag(autocommit.format()),
            path: autocommit.path().to_path_buf(),
        };
        self.clear_transaction_ops();
        Ok(summary)
    }

    pub async fn run(&mut self) -> Result<()> {
        self.run_interactive_loop(
            "Welcome to GRM-RS CLI.\nFresh in-memory graph session started. Type 'session.help' for commands.",
        )
        .await
    }

    pub async fn continue_interactive(&mut self) -> Result<()> {
        self.run_interactive_loop(
            "Welcome to GRM-RS CLI.\nScript loaded. Entering interactive session. Type 'session.help' for commands.",
        )
        .await
    }

    pub async fn continue_loaded_interactive(&mut self) -> Result<()> {
        self.run_interactive_loop(
            "Welcome to GRM-RS CLI.\nLoaded graph session ready. Type 'session.help' for commands.",
        )
        .await
    }

    pub fn load_session_json(&mut self, path: impl AsRef<Path>) -> Result<()> {
        self.load_session_file(SessionFileFormat::Json, path.as_ref())
    }

    pub fn load_session_binary(&mut self, path: impl AsRef<Path>) -> Result<()> {
        self.load_session_file(SessionFileFormat::Binary, path.as_ref())
    }

    pub async fn run_script(&mut self) -> Result<()> {
        self.prompt_name = "script";
        self.output_mode = SessionOutputMode::Script;
        self.script_summary = ScriptSummary::default();
        self.bindings.clear();
        self.script_tx = None;

        writeln!(self.writer, "Welcome to GRM-RS CLI.")?;
        writeln!(self.writer, "Running setup script...")?;

        loop {
            let Some(line) = self.read_command_line()? else {
                break;
            };

            let line = strip_script_comment(&line);
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }

            let should_exit = match self.handle_command(trimmed).await {
                Ok(should_exit) => should_exit,
                Err(err) => {
                    self.rollback_script_tx_after_error();
                    return Err(err);
                }
            };
            if should_exit {
                break;
            }
        }

        if self.script_tx.is_some() {
            self.rollback_script_tx_after_error();
            return Err(crate::GrmError::Constraint(
                "script ended with an open transaction".into(),
            ));
        }

        self.write_script_summary()?;

        self.prompt_name = "session";
        self.output_mode = SessionOutputMode::Interactive;

        Ok(())
    }

    async fn run_interactive_loop(&mut self, banner: &str) -> Result<()> {
        writeln!(self.writer, "{banner}")?;

        loop {
            self.write_prompt()?;
            let Some(line) = self.read_command_line()? else {
                writeln!(self.writer)?;
                break;
            };

            match self.handle_command(&line).await {
                Ok(should_exit) => {
                    if should_exit {
                        break;
                    }
                }
                Err(err) => {
                    writeln!(self.writer, "{err}")?;
                }
            }
        }

        Ok(())
    }

    pub async fn handle_command(&mut self, line: &str) -> Result<bool> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }

        let command = parse_command_line(trimmed)?;
        // Help and exit do not use the graph, so they work even if a reload fails.
        if !matches!(command, SessionCommand::Help | SessionCommand::Exit) {
            self.recover_failed_save()?;
        }

        match command {
            SessionCommand::Help => self.write_help()?,
            SessionCommand::Exit => return Ok(true),
            SessionCommand::SessionDescribe { verbose } => self.write_session_summary(verbose)?,
            SessionCommand::SessionIndexes { verbose } => self.write_index_catalog(verbose)?,
            SessionCommand::TxBegin => self.handle_tx_begin()?,
            SessionCommand::TxCommit => self.handle_tx_commit()?,
            SessionCommand::ModelDefine { args } => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                if args.is_empty() {
                    self.run_model_define_wizard().await?;
                } else {
                    self.handle_model_define_args(args.as_slice())?;
                }
            }
            SessionCommand::ModelList => self.write_model_list()?,
            SessionCommand::ModelShow { name } => self.write_model_show(&name)?,
            SessionCommand::LinkDefine { args } => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                if args.is_empty() {
                    self.run_link_define_wizard().await?;
                } else {
                    self.handle_link_define_args(args.as_slice())?;
                }
            }
            SessionCommand::LinkList => self.write_rel_model_list()?,
            SessionCommand::LinkShow { name } => self.write_rel_model_show(&name)?,
            SessionCommand::NodeCreate {
                binding,
                model_name,
                assignments,
            } => {
                if let Some(binding) = &binding {
                    self.ensure_binding_available(binding)?;
                }
                let created = self
                    .handle_node_create_parsed(&model_name, &assignments)
                    .await?;
                if let Some(binding) = binding {
                    self.bindings.insert(binding, created.id);
                }
            }
            SessionCommand::NodeFind { model_name, terms } => {
                self.handle_node_find_parsed(&model_name, &terms).await?
            }
            SessionCommand::SessionExplainNodeFind {
                model_name,
                terms,
                verbose,
            } => self.handle_session_explain_node_find(&model_name, &terms, verbose)?,
            SessionCommand::SessionProfileNodeFind {
                model_name,
                terms,
                verbose,
            } => {
                self.handle_session_profile_node_find(&model_name, &terms, verbose)
                    .await?
            }
            SessionCommand::NodeUpdate {
                model_name,
                id,
                assignments,
            } => {
                self.handle_node_update_parsed(&model_name, &id, &assignments)
                    .await?
            }
            SessionCommand::NodeDelete { model_name, id } => {
                self.handle_node_delete_parsed(&model_name, &id).await?
            }
            SessionCommand::EdgeCreate {
                model_name,
                assignments,
            } => {
                self.handle_edge_create_parsed(&model_name, &assignments)
                    .await?
            }
            SessionCommand::EdgeFind { model_name, terms } => {
                self.handle_edge_find_parsed(&model_name, &terms)?
            }
            SessionCommand::SessionExplainEdgeFind {
                model_name,
                terms,
                verbose,
            } => self.handle_session_explain_edge_find(&model_name, &terms, verbose)?,
            SessionCommand::SessionProfileEdgeFind {
                model_name,
                terms,
                verbose,
            } => self.handle_session_profile_edge_find(&model_name, &terms, verbose)?,
            SessionCommand::EdgeUpdate {
                model_name,
                id,
                assignments,
            } => {
                self.handle_edge_update_parsed(&model_name, &id, &assignments)
                    .await?
            }
            SessionCommand::EdgeDelete { model_name, id } => {
                self.handle_edge_delete_parsed(&model_name, &id).await?
            }
            SessionCommand::SessionSave { args } => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                self.handle_session_save(args.as_slice())?
            }
            SessionCommand::SessionLoad { args } => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                self.handle_session_load(args.as_slice())?
            }
            SessionCommand::SessionImport { args } => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                self.handle_session_import(args.as_slice())?
            }
            SessionCommand::SessionExport { args } => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                self.handle_session_export(args.as_slice())?
            }
            SessionCommand::SessionCompact => self.handle_session_compact()?,
            SessionCommand::SessionAutocommit { args } => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                self.handle_session_autocommit(args.as_slice())?
            }
            SessionCommand::Unknown { .. } => writeln!(self.writer, "Unknown command: {trimmed}")?,
        }

        Ok(false)
    }

    fn write_prompt(&mut self) -> Result<()> {
        write!(self.writer, "grm({})> ", self.prompt_name)?;
        self.writer.flush()?;
        Ok(())
    }

    fn write_help(&mut self) -> Result<()> {
        writeln!(self.writer, "Available commands:")?;
        writeln!(
            self.writer,
            "  model.define [<Name> <id_field> [field:type:required|optional ...]]"
        )?;
        writeln!(self.writer, "  model.list")?;
        writeln!(self.writer, "  model.show <name>")?;
        writeln!(self.writer, "  session.describe [--verbose]")?;
        writeln!(self.writer, "  session.indexes [--verbose]")?;
        writeln!(self.writer, "  tx.begin")?;
        writeln!(self.writer, "  tx.commit")?;
        writeln!(
            self.writer,
            "  link.define [<Name> <from_model> <to_model> <id_field> [field:type:required|optional ...]]"
        )?;
        writeln!(self.writer, "  link.list")?;
        writeln!(self.writer, "  link.show <name>")?;
        writeln!(self.writer, "  node.create <ModelName> [field=value ...]")?;
        writeln!(
            self.writer,
            "  let <name> = node.create <ModelName> [field=value ...]"
        )?;
        writeln!(
            self.writer,
            "  node.find <ModelName> [field=value|field!=value|field>value|field>=value|field<value|field<=value|field~value ...] [via=<out|in|both>:<LinkName|*>:<EndModel> ...] [end.<field>=value ...] [edge.<field>=value ...] [return=root|end|edge] [order=<field>:asc|desc[,<field>:asc|desc ...]] [limit=<n>] [offset=<n>] [format=default|jsonl|table|graph]"
        )?;
        writeln!(
            self.writer,
            "  node.update <ModelName> <id> [field=value ...]"
        )?;
        writeln!(self.writer, "  node.delete <ModelName> <id>")?;
        writeln!(
            self.writer,
            "  edge.create <LinkName> from=<id|binding> to=<id|binding> [field=value ...]"
        )?;
        writeln!(
            self.writer,
            "  edge.find <LinkName> [from=<id>] [to=<id>] [field=value|field!=value|field>value|field>=value|field<value|field<=value|field~value ...] [order=<field>:asc|desc[,<field>:asc|desc ...]] [limit=<n>] [offset=<n>] [format=default|jsonl|table]"
        )?;
        writeln!(
            self.writer,
            "  session.explain [--verbose] node.find <ModelName> [node.find terms except format=...]"
        )?;
        writeln!(
            self.writer,
            "  session.explain [--verbose] edge.find <LinkName> [edge.find terms except format=...]"
        )?;
        writeln!(
            self.writer,
            "  session.profile [--verbose] node.find <ModelName> [node.find terms except format=...]"
        )?;
        writeln!(
            self.writer,
            "  session.profile [--verbose] edge.find <LinkName> [edge.find terms except format=...]"
        )?;
        writeln!(
            self.writer,
            "  edge.update <LinkName> <id> [field=value ...]"
        )?;
        writeln!(self.writer, "  edge.delete <LinkName> <id>")?;
        writeln!(self.writer, "Examples:")?;
        writeln!(
            self.writer,
            "  node.update User 1 name=\"Alice Johnson\" age=43"
        )?;
        writeln!(self.writer, "  node.find User name=\"Alice Jones\"")?;
        writeln!(
            self.writer,
            "  node.find User name=\"Alice Jones\" via=out:Authored:Post"
        )?;
        writeln!(
            self.writer,
            "  node.find User name=\"Alice Jones\" via=out:Accessed:Post edge.accessedOn=2026-04-20 return=edge"
        )?;
        writeln!(
            self.writer,
            "  node.find User age>=21 order=age:desc,name:asc limit=10"
        )?;
        writeln!(self.writer, "  node.find User age>=21 format=jsonl")?;
        writeln!(self.writer, "  node.find User age>=21 format=table")?;
        writeln!(self.writer, "  let alice = node.create User name=Alice")?;
        writeln!(
            self.writer,
            "  edge.create Authored from=alice to=1 year=2026"
        )?;
        writeln!(self.writer, "  tx.begin")?;
        writeln!(self.writer, "  tx.commit")?;
        writeln!(
            self.writer,
            "  edge.update Authored 1 authoredOn=2026-04-12"
        )?;
        writeln!(
            self.writer,
            "  edge.find Authored from=1 authoredOn>=2026-04-10 order=authoredOn:desc,to:asc"
        )?;
        writeln!(
            self.writer,
            "  session.explain node.find User name=\"Alice Jones\" via=out:Authored:Post"
        )?;
        writeln!(self.writer, "  session.profile edge.find Authored from=1")?;
        writeln!(self.writer, "  session.save --json <path>")?;
        writeln!(self.writer, "  session.save --bin <path>")?;
        writeln!(self.writer, "  session.load --json <path>")?;
        writeln!(self.writer, "  session.load --bin <path>")?;
        writeln!(self.writer, "  session.import --json <path>")?;
        writeln!(self.writer, "  session.export --json <path>")?;
        writeln!(self.writer, "  session.compact")?;
        writeln!(self.writer, "  session.autocommit --json <path>")?;
        writeln!(self.writer, "  session.autocommit --bin <path>")?;
        writeln!(
            self.writer,
            "  session.autocommit --json|--bin <path> --format-version 0|1 [--operator <name>]"
        )?;
        writeln!(self.writer, "  session.autocommit status")?;
        writeln!(self.writer, "  session.autocommit off")?;
        writeln!(self.writer, "  session.describe")?;
        writeln!(self.writer, "  session.help")?;
        writeln!(self.writer, "  session.exit")?;
        Ok(())
    }

    fn write_model_list(&mut self) -> Result<()> {
        if self.output_mode == SessionOutputMode::Script {
            return Ok(());
        }
        let models = self.state.model_list();
        if models.is_empty() {
            writeln!(self.writer, "No models defined in this session.")?;
            return Ok(());
        }

        writeln!(self.writer, "Session models:")?;
        for model in models {
            writeln!(
                self.writer,
                "  {} [{} fields, label={}]",
                model.name,
                model.fields.len(),
                model.label
            )?;
        }
        Ok(())
    }

    fn write_rel_model_list(&mut self) -> Result<()> {
        if self.output_mode == SessionOutputMode::Script {
            return Ok(());
        }
        let models = self.state.rel_model_list();
        if models.is_empty() {
            writeln!(self.writer, "No links defined in this session.")?;
            return Ok(());
        }

        writeln!(self.writer, "Session links:")?;
        for model in models {
            writeln!(
                self.writer,
                "  {} [{} fields, {} -> {}, type={}]",
                model.name,
                model.fields.len(),
                model.from_model,
                model.to_model,
                model.rel_type
            )?;
        }
        Ok(())
    }

    fn write_model_show(&mut self, name: &str) -> Result<()> {
        if self.output_mode == SessionOutputMode::Script {
            return Ok(());
        }
        let Some(model) = self.state.model(name) else {
            writeln!(self.writer, "Model '{name}' not found.")?;
            return Ok(());
        };

        writeln!(self.writer, "Model: {}", model.name)?;
        writeln!(self.writer, "Label: {}", model.label)?;
        writeln!(
            self.writer,
            "Id: {} ({})",
            model.id_field_name,
            model.id_type.keyword()
        )?;
        if model.fields.is_empty() {
            writeln!(self.writer, "Fields: none")?;
            return Ok(());
        }

        writeln!(self.writer, "Fields:")?;
        for field in &model.fields {
            let req = if field.required {
                "required"
            } else {
                "optional"
            };
            writeln!(
                self.writer,
                "  {}: {} ({})",
                field.name,
                field.value_type.keyword(),
                req
            )?;
        }

        Ok(())
    }

    fn write_rel_model_show(&mut self, name: &str) -> Result<()> {
        if self.output_mode == SessionOutputMode::Script {
            return Ok(());
        }
        let Some(model) = self.state.rel_model(name) else {
            writeln!(self.writer, "Link '{name}' not found.")?;
            return Ok(());
        };

        writeln!(self.writer, "Link: {}", model.name)?;
        writeln!(self.writer, "Type: {}", model.rel_type)?;
        writeln!(self.writer, "From: {}", model.from_model)?;
        writeln!(self.writer, "To: {}", model.to_model)?;
        writeln!(
            self.writer,
            "Id: {} ({})",
            model.id_field_name,
            model.id_type.keyword()
        )?;
        if model.fields.is_empty() {
            writeln!(self.writer, "Fields: none")?;
            return Ok(());
        }

        writeln!(self.writer, "Fields:")?;
        for field in &model.fields {
            let req = if field.required {
                "required"
            } else {
                "optional"
            };
            writeln!(
                self.writer,
                "  {}: {} ({})",
                field.name,
                field.value_type.keyword(),
                req
            )?;
        }

        Ok(())
    }

    fn handle_model_define_args(&mut self, parts: &[&str]) -> Result<()> {
        if parts.len() < 2 {
            return Err(crate::GrmError::Constraint(
                "usage: model.define <Name> <id_field> [field:type:required|optional ...]".into(),
            ));
        }

        let name = parts[0];
        let id_field_name = parts[1];
        let mut fields = Vec::new();

        for field_spec in &parts[2..] {
            let segments: Vec<&str> = field_spec.split(':').collect();
            if segments.len() != 3 {
                return Err(crate::GrmError::Constraint(format!(
                    "invalid field spec '{field_spec}'; expected name:type:required|optional"
                )));
            }

            let value_type = RuntimeValueType::parse_keyword(segments[1]).ok_or_else(|| {
                crate::GrmError::Constraint(format!(
                    "invalid field type '{}' in '{}'",
                    segments[1], field_spec
                ))
            })?;

            let required = match segments[2] {
                "required" => true,
                "optional" => false,
                _ => {
                    return Err(crate::GrmError::Constraint(format!(
                        "invalid field requirement '{}' in '{}'",
                        segments[2], field_spec
                    )));
                }
            };

            fields.push(RuntimeField {
                name: segments[0].to_string(),
                value_type,
                required,
            });
        }

        let outcome = self.state.apply_define_node(DefineNodeRequest {
            name: name.to_string(),
            id_field: id_field_name.to_string(),
            fields: field_specs_from_runtime(fields),
        })?;
        let model = outcome.value;
        self.script_summary
            .created_node_types
            .push(model.name.clone());
        self.persist_autocommit_entry(outcome.durable_op)?;
        if self.output_mode != SessionOutputMode::Script {
            writeln!(self.writer, "Model '{}' created from script.", model.name)?;
        }
        Ok(())
    }

    fn handle_link_define_args(&mut self, parts: &[&str]) -> Result<()> {
        if parts.len() < 4 {
            return Err(crate::GrmError::Constraint(
                "usage: link.define <Name> <from_model> <to_model> <id_field> [field:type:required|optional ...]".into(),
            ));
        }

        let name = parts[0];
        let from_model = parts[1];
        let to_model = parts[2];
        let id_field_name = parts[3];
        let mut fields = Vec::new();

        for field_spec in &parts[4..] {
            fields.push(self.parse_field_spec(field_spec)?);
        }

        let outcome = self.state.apply_define_edge(DefineEdgeRequest {
            name: name.to_string(),
            from_model: from_model.to_string(),
            to_model: to_model.to_string(),
            id_field: id_field_name.to_string(),
            fields: field_specs_from_runtime(fields),
        })?;
        let model = outcome.value;
        self.script_summary
            .created_link_types
            .push(model.name.clone());
        self.persist_autocommit_entry(outcome.durable_op)?;
        if self.output_mode != SessionOutputMode::Script {
            writeln!(self.writer, "Link '{}' created from script.", model.name)?;
        }
        Ok(())
    }

    async fn run_model_define_wizard(&mut self) -> Result<()> {
        writeln!(self.writer, "Creating a runtime node model.")?;
        let name = self.prompt_model_name()?;
        let id_field_name = self.prompt_id_field_name()?;
        let fields = self.prompt_fields(&id_field_name)?;
        let model = RuntimeNodeModel::new(name, id_field_name, self.state.node_id_type(), fields)?;

        self.write_model_summary(&model)?;

        if !self.prompt_yes_no("Confirm model creation? [y/n]: ")? {
            writeln!(self.writer, "Model creation canceled.")?;
            return Ok(());
        }

        let outcome = self.state.apply_define_node(DefineNodeRequest {
            name: model.name.clone(),
            id_field: model.id_field_name.clone(),
            fields: field_specs_from_runtime(model.fields.clone()),
        })?;
        self.persist_autocommit_entry(outcome.durable_op)?;
        writeln!(self.writer, "Model '{}' created.", model.name)?;

        if self.prompt_yes_no("Create the first instance now? [y/n]: ")? {
            self.run_create_instance_wizard(&model.name).await?;
        }

        Ok(())
    }

    async fn run_link_define_wizard(&mut self) -> Result<()> {
        writeln!(self.writer, "Creating a link.")?;
        let name = self.prompt_model_name()?;
        let from_model = self.prompt_existing_node_model("From node model: ")?;
        let to_model = self.prompt_existing_node_model("To node model: ")?;
        let id_field_name = self.prompt_rel_id_field_name()?;
        let fields = self.prompt_fields(&id_field_name)?;
        let model = RuntimeRelModel::new(
            name,
            from_model,
            to_model,
            id_field_name,
            self.state.rel_id_type(),
            fields,
        )?;

        self.write_rel_model_summary(&model)?;

        if !self.prompt_yes_no("Confirm link creation? [y/n]: ")? {
            writeln!(self.writer, "Link creation canceled.")?;
            return Ok(());
        }

        let outcome = self.state.apply_define_edge(DefineEdgeRequest {
            name: model.name.clone(),
            from_model: model.from_model.clone(),
            to_model: model.to_model.clone(),
            id_field: model.id_field_name.clone(),
            fields: field_specs_from_runtime(model.fields.clone()),
        })?;
        self.persist_autocommit_entry(outcome.durable_op)?;
        writeln!(self.writer, "Link '{}' created.", model.name)?;

        if self.prompt_yes_no("Create the first link now? [y/n]: ")? {
            self.run_create_relationship_wizard(&model.name).await?;
        }

        Ok(())
    }

    async fn handle_node_create_parsed(
        &mut self,
        model_name: &str,
        assignments: &[KeyValueArg],
    ) -> Result<StoredNode> {
        let raw_values = collect_assignments(assignments);
        let created = self.state.create_instance(model_name, &raw_values).await?;
        let durable_op = DurableOperation::UpsertNode {
            node: created.clone(),
        };
        let (model_name, model_id_field_name) = {
            let model = self
                .state
                .model(model_name)
                .ok_or(crate::GrmError::NotFound)?;
            (model.name.clone(), model.id_field_name.clone())
        };
        *self
            .script_summary
            .inserted_nodes
            .entry(model_name.clone())
            .or_insert(0) += 1;
        self.persist_autocommit_entry(durable_op)?;
        if self.output_mode != SessionOutputMode::Script {
            writeln!(
                self.writer,
                "Created node {} with backend id {}. {}={}.",
                model_name, created.id, model_id_field_name, created.id
            )?;
        }
        Ok(created)
    }

    fn ensure_binding_available(&self, binding: &str) -> Result<()> {
        if self.bindings.contains_key(binding) {
            return Err(crate::GrmError::Constraint(format!(
                "binding '{binding}' is already defined"
            )));
        }
        Ok(())
    }

    fn resolve_binding_or_id(&self, raw: &str, field: &str) -> Result<String> {
        if let Some(id) = self.bindings.get(raw) {
            return Ok(id.to_string());
        }

        if raw.parse::<i64>().is_ok() {
            return Ok(raw.to_string());
        }

        if is_binding_name_like(raw) {
            return Err(crate::GrmError::Constraint(format!(
                "unknown binding '{raw}' for edge.create {field}"
            )));
        }

        Ok(raw.to_string())
    }

    async fn handle_node_update_parsed(
        &mut self,
        model_name: &str,
        id: &str,
        assignments: &[KeyValueArg],
    ) -> Result<()> {
        let raw_id = self
            .state
            .parse_backend_id(id, self.state.node_id_type(), "node id")?;
        let raw_values = collect_assignments(assignments);
        let updated = self
            .state
            .update_node_instance(model_name, &raw_id.to_string(), &raw_values)
            .await?;
        let durable_op = DurableOperation::UpsertNode {
            node: updated.clone(),
        };
        let (model_name, model_id_field_name) = {
            let model = self
                .state
                .model(model_name)
                .ok_or(crate::GrmError::NotFound)?;
            (model.name.clone(), model.id_field_name.clone())
        };
        self.persist_autocommit_entry(durable_op)?;
        writeln!(
            self.writer,
            "Updated node {} {}={} {}",
            model_name,
            model_id_field_name,
            updated.id,
            format_props(&updated.props, &self.colors)
        )?;
        Ok(())
    }

    async fn handle_node_delete_parsed(&mut self, model_name: &str, id: &str) -> Result<()> {
        let raw_id = self
            .state
            .parse_backend_id(id, self.state.node_id_type(), "node id")?;
        let outcome = self
            .state
            .apply_node_delete(NodeDeleteRequest {
                model: model_name.to_string(),
                id: raw_id,
            })
            .await?;
        self.persist_autocommit_entry(outcome.durable_op)?;
        writeln!(self.writer, "Deleted node {model_name} {id}.")?;
        Ok(())
    }

    async fn handle_node_find_parsed(
        &mut self,
        model_name: &str,
        terms: &[QueryTerm],
    ) -> Result<()> {
        let query = self.state.parse_node_find_terms(model_name, terms)?;
        let result = self.state.execute_node_query(model_name, &query).await?;
        self.render_query_result(result, query.format)
    }

    fn handle_session_explain_node_find(
        &mut self,
        model_name: &str,
        terms: &[QueryTerm],
        verbose: bool,
    ) -> Result<()> {
        reject_introspection_format_terms(terms)?;
        let query = self.state.parse_node_find_terms(model_name, terms)?;
        let plan = self.state.explain_node_find_query(model_name, &query)?;
        self.render_explain("node.find", model_name, &plan, verbose)
    }

    async fn handle_session_profile_node_find(
        &mut self,
        model_name: &str,
        terms: &[QueryTerm],
        verbose: bool,
    ) -> Result<()> {
        reject_introspection_format_terms(terms)?;
        let query = self.state.parse_node_find_terms(model_name, terms)?;
        let plan = self.state.explain_node_find_query(model_name, &query)?;
        let profile = self
            .state
            .profile_node_query(model_name, &query, &plan)
            .await?;
        self.render_profile(RenderProfile {
            command: "node.find",
            target: model_name,
            plan: &plan,
            row_count: profile.result.row_count(),
            elapsed: profile.elapsed,
            metrics: &profile.metrics,
            verbose,
        })
    }

    async fn handle_edge_create_parsed(
        &mut self,
        model_name: &str,
        assignments: &[KeyValueArg],
    ) -> Result<()> {
        let mut values = collect_assignments(assignments);
        let from_id = values
            .remove("from")
            .ok_or_else(|| crate::GrmError::Constraint("edge.create requires from=<id>".into()))?;
        let to_id = values
            .remove("to")
            .ok_or_else(|| crate::GrmError::Constraint("edge.create requires to=<id>".into()))?;
        let from_id = self.resolve_binding_or_id(&from_id, "from")?;
        let to_id = self.resolve_binding_or_id(&to_id, "to")?;
        let from_id =
            self.state
                .parse_backend_id(&from_id, self.state.node_id_type(), "from node")?;
        let to_id = self
            .state
            .parse_backend_id(&to_id, self.state.node_id_type(), "to node")?;
        let created = self
            .state
            .create_relationship_instance(
                model_name,
                &from_id.to_string(),
                &to_id.to_string(),
                &values,
            )
            .await?;
        let durable_op = DurableOperation::UpsertRel {
            rel: created.clone(),
        };
        let (rel_type, model_name, model_id_field_name) = {
            let model = self
                .state
                .rel_model(model_name)
                .ok_or(crate::GrmError::NotFound)?;
            (
                model.rel_type.clone(),
                model.name.clone(),
                model.id_field_name.clone(),
            )
        };
        *self
            .script_summary
            .inserted_edges
            .entry(model_name.clone())
            .or_insert(0) += 1;
        self.persist_autocommit_entry(durable_op)?;
        if self.output_mode != SessionOutputMode::Script {
            writeln!(
                self.writer,
                "Created edge {} of type '{}'. {}={}.",
                created.id, rel_type, model_id_field_name, created.id
            )?;
        }
        Ok(())
    }

    async fn handle_edge_update_parsed(
        &mut self,
        model_name: &str,
        id: &str,
        assignments: &[KeyValueArg],
    ) -> Result<()> {
        let raw_id = self
            .state
            .parse_backend_id(id, self.state.rel_id_type(), "edge id")?;
        let raw_values = collect_assignments(assignments);
        let updated = self
            .state
            .update_relationship_instance(model_name, &raw_id.to_string(), &raw_values)
            .await?;
        let durable_op = DurableOperation::UpsertRel {
            rel: updated.clone(),
        };
        let (model_name, model_id_field_name) = {
            let model = self
                .state
                .rel_model(model_name)
                .ok_or(crate::GrmError::NotFound)?;
            (model.name.clone(), model.id_field_name.clone())
        };
        self.persist_autocommit_entry(durable_op)?;
        writeln!(
            self.writer,
            "Updated edge {} {}={} from={} to={} {}",
            model_name,
            model_id_field_name,
            updated.id,
            updated.from,
            updated.to,
            format_props(&updated.props, &self.colors)
        )?;
        Ok(())
    }

    async fn handle_edge_delete_parsed(&mut self, model_name: &str, id: &str) -> Result<()> {
        let raw_id = self
            .state
            .parse_backend_id(id, self.state.rel_id_type(), "edge id")?;
        let outcome = self
            .state
            .apply_edge_delete(EdgeDeleteRequest {
                model: model_name.to_string(),
                id: raw_id,
            })
            .await?;
        self.persist_autocommit_entry(outcome.durable_op)?;
        writeln!(self.writer, "Deleted edge {model_name} {id}.")?;
        Ok(())
    }

    fn handle_edge_find_parsed(&mut self, model_name: &str, terms: &[QueryTerm]) -> Result<()> {
        let filters = collect_query_terms(terms);
        let query = self.state.parse_edge_find_query(model_name, &filters)?;
        let rels = self
            .state
            .find_relationships_with_query(model_name, &query)?;
        let model = self
            .state
            .rel_model(model_name)
            .ok_or(crate::GrmError::NotFound)?
            .clone();
        self.render_query_result(
            SessionQueryResult::Edges { model, rows: rels },
            query.format,
        )
    }

    fn handle_session_explain_edge_find(
        &mut self,
        model_name: &str,
        terms: &[QueryTerm],
        verbose: bool,
    ) -> Result<()> {
        reject_introspection_format_terms(terms)?;
        let filters = collect_query_terms(terms);
        let query = self.state.parse_edge_find_query(model_name, &filters)?;
        let plan = self.state.explain_edge_find_query(model_name, &query)?;
        self.render_explain("edge.find", model_name, &plan, verbose)
    }

    fn handle_session_profile_edge_find(
        &mut self,
        model_name: &str,
        terms: &[QueryTerm],
        verbose: bool,
    ) -> Result<()> {
        reject_introspection_format_terms(terms)?;
        let filters = collect_query_terms(terms);
        let query = self.state.parse_edge_find_query(model_name, &filters)?;
        let plan = self.state.explain_edge_find_query(model_name, &query)?;
        let (rels, elapsed, metrics) = self.state.profile_edge_query(model_name, &query, &plan)?;
        self.render_profile(RenderProfile {
            command: "edge.find",
            target: model_name,
            plan: &plan,
            row_count: rels.len(),
            elapsed,
            metrics: &metrics,
            verbose,
        })
    }

    fn handle_session_save(&mut self, args: &[&str]) -> Result<()> {
        if args.len() != 2 {
            return Err(crate::GrmError::Constraint(
                "usage: session.save --json <path> | session.save --bin <path>".into(),
            ));
        }

        match args[0] {
            "--json" => {
                self.state.save_workspace(DurabilityFormat::Json, args[1])?;
                writeln!(self.writer, "Saved session to JSON file '{}'.", args[1])?;
            }
            "--bin" => {
                self.state
                    .save_workspace(DurabilityFormat::Binary, args[1])?;
                writeln!(self.writer, "Saved session to binary file '{}'.", args[1])?;
            }
            _ => {
                return Err(crate::GrmError::Constraint(
                    "usage: session.save --json <path> | session.save --bin <path>".into(),
                ));
            }
        }
        Ok(())
    }

    fn handle_session_load(&mut self, args: &[&str]) -> Result<()> {
        if args.len() != 2 {
            return Err(crate::GrmError::Constraint(
                "usage: session.load --json <path> | session.load --bin <path>".into(),
            ));
        }

        match args[0] {
            "--json" => self.load_session_file(SessionFileFormat::Json, Path::new(args[1]))?,
            "--bin" => self.load_session_file(SessionFileFormat::Binary, Path::new(args[1]))?,
            _ => {
                return Err(crate::GrmError::Constraint(
                    "usage: session.load --json <path> | session.load --bin <path>".into(),
                ));
            }
        }
        Ok(())
    }

    fn handle_session_export(&mut self, args: &[&str]) -> Result<()> {
        if args.len() != 2 {
            return Err(crate::GrmError::Constraint(
                "usage: session.export --json <path>".into(),
            ));
        }

        match args[0] {
            "--json" => {
                self.state.export_to_json(args[1])?;
                writeln!(self.writer, "Exported graph to JSON file '{}'.", args[1])?;
            }
            _ => {
                return Err(crate::GrmError::Constraint(
                    "usage: session.export --json <path>".into(),
                ));
            }
        }
        Ok(())
    }

    fn handle_session_import(&mut self, args: &[&str]) -> Result<()> {
        if args.len() != 2 {
            return Err(crate::GrmError::Constraint(
                "usage: session.import --json <path>".into(),
            ));
        }

        match args[0] {
            "--json" => {
                self.state.import_from_json(args[1])?;
                self.save_all_autocommit()?;
                writeln!(self.writer, "Imported graph from JSON file '{}'.", args[1])?;
            }
            _ => {
                return Err(crate::GrmError::Constraint(
                    "usage: session.import --json <path>".into(),
                ));
            }
        }
        Ok(())
    }

    fn handle_session_compact(&mut self) -> Result<()> {
        let summary = self.compact_autocommit()?;
        writeln!(
            self.writer,
            "Compacted session into {} file '{}'.",
            summary.format_flag,
            summary.path.display()
        )?;
        Ok(())
    }

    fn handle_session_autocommit(&mut self, args: &[&str]) -> Result<()> {
        match args {
            ["status"] => {
                if let Some(target) = &self.autocommit {
                    writeln!(
                        self.writer,
                        "Autocommit is enabled: {} {}",
                        format_flag(target.format()),
                        target.path().display()
                    )?;
                    if let Some(error) = target.checkpoint_error() {
                        writeln!(self.writer, "Last checkpoint failed: {error}")?;
                    }
                    if let Some(reason) = target.running_unlocked() {
                        writeln!(
                            self.writer,
                            "Running without the workspace lock: the file system does not \
                             support file locks ({reason})."
                        )?;
                    }
                } else {
                    writeln!(self.writer, "Autocommit is disabled.")?;
                }
            }
            ["off"] => {
                self.disable_autocommit();
                writeln!(self.writer, "Autocommit disabled.")?;
            }
            [flag, path, options @ ..] => {
                let format = SessionFileFormat::from_flag(flag)
                    .ok_or_else(|| crate::GrmError::Constraint(AUTOCOMMIT_USAGE.into()))?;
                let create_options = parse_autocommit_create_options(options)?;
                let path = PathBuf::from(path);
                match &create_options {
                    None => self.enable_autocommit(format, path.clone())?,
                    Some(options) => {
                        self.enable_autocommit_with_options(format, path.clone(), options)?
                    }
                }
                writeln!(
                    self.writer,
                    "Autocommit enabled: {} {}",
                    format.flag(),
                    path.display()
                )?;
                if let StorageFormat::V1 { migration } = self.state.storage_format()
                    && create_options.is_some()
                {
                    writeln!(
                        self.writer,
                        "Storage format version 1{}.",
                        migration
                            .as_ref()
                            .map(|id| format!(" (migration {id}, recorded beside the workspace)"))
                            .unwrap_or_default()
                    )?;
                }
            }
            _ => return Err(crate::GrmError::Constraint(AUTOCOMMIT_USAGE.into())),
        }

        Ok(())
    }

    fn render_query_result(
        &mut self,
        result: SessionQueryResult,
        format: OutputFormat,
    ) -> Result<()> {
        if self.output_mode == SessionOutputMode::Script {
            return Ok(());
        }
        match format {
            OutputFormat::Default => self.render_default_query_result(result),
            OutputFormat::Jsonl => self.render_jsonl_query_result(result),
            OutputFormat::Table => self.render_table_query_result(result),
            OutputFormat::Graph => match result {
                SessionQueryResult::Graph(graph) => self.render_graph_query_result(*graph),
                _ => Err(crate::GrmError::NotSupported(
                    "graph format is only supported for graph-shaped query results",
                )),
            },
        }
    }

    fn render_explain(
        &mut self,
        command: &str,
        target: &str,
        plan: &ExecutionPlan,
        verbose: bool,
    ) -> Result<()> {
        writeln!(self.writer, "Current logical plan for {command} {target}")?;
        self.render_plan_steps(plan, verbose)
    }

    fn render_profile(&mut self, profile: RenderProfile<'_>) -> Result<()> {
        writeln!(
            self.writer,
            "Profile for {} {}",
            profile.command, profile.target
        )?;
        if profile.verbose {
            self.render_profile_plan_steps(profile.plan, profile.metrics)?;
        } else {
            self.render_plan_steps(profile.plan, false)?;
        }
        writeln!(self.writer, "Result rows: {}", profile.row_count)?;
        writeln!(
            self.writer,
            "Elapsed: {}",
            format_profile_duration(profile.elapsed)
        )?;
        Ok(())
    }

    fn render_plan_steps(&mut self, plan: &ExecutionPlan, verbose: bool) -> Result<()> {
        writeln!(self.writer, "Plan steps:")?;
        for (index, step) in plan.steps.iter().enumerate() {
            writeln!(self.writer, "  {}. {}", index + 1, step)?;
            if verbose {
                writeln!(
                    self.writer,
                    "     {}",
                    format_plan_step_access_metadata(step)
                )?;
            }
        }
        Ok(())
    }

    fn render_profile_plan_steps(
        &mut self,
        plan: &ExecutionPlan,
        metrics: &[ProfileStepMetrics],
    ) -> Result<()> {
        writeln!(self.writer, "Plan steps:")?;
        for (index, step) in plan.steps.iter().enumerate() {
            writeln!(self.writer, "  {}. {}", index + 1, step)?;
            writeln!(
                self.writer,
                "     {}",
                format_plan_step_access_metadata(step)
            )?;
            if let Some(metric) = metrics.iter().find(|metric| metric.step_index == index) {
                writeln!(
                    self.writer,
                    "     rows_in={} rows_out={} elapsed={}",
                    format_optional_usize(metric.input_rows),
                    format_optional_usize(metric.output_rows),
                    metric
                        .elapsed_micros
                        .map(|micros| format!("{micros}us"))
                        .unwrap_or_else(|| "unknown".to_string())
                )?;
            }
        }
        Ok(())
    }

    fn render_default_query_result(&mut self, result: SessionQueryResult) -> Result<()> {
        match result {
            SessionQueryResult::Nodes { model, rows } => {
                if rows.is_empty() {
                    writeln!(self.writer, "No nodes matched model '{}'.", model.name)?;
                    return Ok(());
                }

                writeln!(
                    self.writer,
                    "{} nodes matched model '{}'.",
                    rows.len(),
                    model.name
                )?;
                for node in rows {
                    writeln!(
                        self.writer,
                        "Node {} {}={} {}",
                        self.colors.type_name(&model.name),
                        self.colors.property_name(&model.id_field_name),
                        node.id,
                        format_props(&node.props, &self.colors)
                    )?;
                }
            }
            SessionQueryResult::Edges { model, rows } => {
                if rows.is_empty() {
                    writeln!(self.writer, "No edges matched link '{}'.", model.name)?;
                    return Ok(());
                }

                writeln!(
                    self.writer,
                    "{} edges matched link '{}'.",
                    rows.len(),
                    model.name
                )?;
                for rel in rows {
                    writeln!(
                        self.writer,
                        "Edge {} {}={} from={} to={} {}",
                        self.colors.type_name(&model.name),
                        self.colors.property_name(&model.id_field_name),
                        rel.id,
                        rel.from,
                        rel.to,
                        format_props(&rel.props, &self.colors)
                    )?;
                }
            }
            SessionQueryResult::Graph(_) => {
                return Err(crate::GrmError::NotSupported(
                    "graph results must use format=graph",
                ));
            }
        }

        Ok(())
    }

    fn render_jsonl_query_result(&mut self, result: SessionQueryResult) -> Result<()> {
        match result {
            SessionQueryResult::Nodes { model, rows } => {
                for node in rows {
                    writeln!(
                        self.writer,
                        "{}",
                        json!({
                            "kind": "node",
                            "model": model.name,
                            "id": node.id,
                            "labels": node.labels,
                            "props": node.props,
                        })
                    )?;
                }
            }
            SessionQueryResult::Edges { model, rows } => {
                for rel in rows {
                    writeln!(
                        self.writer,
                        "{}",
                        json!({
                            "kind": "edge",
                            "model": model.name,
                            "id": rel.id,
                            "from": rel.from,
                            "to": rel.to,
                            "type": rel.rel_type,
                            "props": rel.props,
                        })
                    )?;
                }
            }
            SessionQueryResult::Graph(_) => {
                return Err(crate::GrmError::NotSupported(
                    "graph results do not support jsonl output",
                ));
            }
        }

        Ok(())
    }

    fn render_table_query_result(&mut self, result: SessionQueryResult) -> Result<()> {
        match result {
            SessionQueryResult::Nodes { model, rows } => {
                let mut headers = vec![model.id_field_name.clone()];
                headers.extend(model.fields.iter().map(|field| field.name.clone()));
                let header_kinds = std::iter::once(TableHeaderKind::Property)
                    .chain(model.fields.iter().map(|_| TableHeaderKind::Property))
                    .collect::<Vec<_>>();

                let mut matrix = Vec::new();
                for node in rows {
                    let mut row = vec![node.id.to_string()];
                    for field in &model.fields {
                        row.push(format_table_value(
                            node.props.get(&field.name),
                            &self.colors,
                        ));
                    }
                    matrix.push(row);
                }

                write_table(
                    &mut self.writer,
                    &headers,
                    &header_kinds,
                    &matrix,
                    &self.colors,
                )?;
            }
            SessionQueryResult::Edges { model, rows } => {
                let mut headers = vec![
                    model.id_field_name.clone(),
                    "from".into(),
                    "to".into(),
                    "type".into(),
                ];
                headers.extend(model.fields.iter().map(|field| field.name.clone()));
                let header_kinds = vec![
                    TableHeaderKind::Property,
                    TableHeaderKind::Plain,
                    TableHeaderKind::Plain,
                    TableHeaderKind::Type,
                ]
                .into_iter()
                .chain(model.fields.iter().map(|_| TableHeaderKind::Property))
                .collect::<Vec<_>>();

                let mut matrix = Vec::new();
                for rel in rows {
                    let mut row = vec![
                        rel.id.to_string(),
                        rel.from.to_string(),
                        rel.to.to_string(),
                        self.colors.type_name(&rel.rel_type),
                    ];
                    for field in &model.fields {
                        row.push(format_table_value(rel.props.get(&field.name), &self.colors));
                    }
                    matrix.push(row);
                }

                write_table(
                    &mut self.writer,
                    &headers,
                    &header_kinds,
                    &matrix,
                    &self.colors,
                )?;
            }
            SessionQueryResult::Graph(_) => {
                return Err(crate::GrmError::NotSupported(
                    "graph results must use format=graph",
                ));
            }
        }

        Ok(())
    }

    fn render_graph_query_result(&mut self, graph: SessionGraphResult) -> Result<()> {
        let paths = build_graph_render_paths(&graph)?;
        let (node_count, rel_count) = count_graph_entries(&paths);
        writeln!(self.writer, "graph: {node_count} nodes, {rel_count} links")?;

        if paths.is_empty() {
            return Ok(());
        }

        let mut grouped = BTreeMap::<i64, Vec<GraphRenderPath>>::new();
        let mut roots = BTreeMap::<i64, StoredNode>::new();
        for path in paths {
            roots
                .entry(path.root.id)
                .or_insert_with(|| path.root.clone());
            grouped.entry(path.root.id).or_default().push(path);
        }

        let mut first_group = true;
        for (root_id, mut root_paths) in grouped {
            if !first_group {
                writeln!(self.writer)?;
            }
            first_group = false;

            root_paths.sort_by(compare_graph_paths);
            let root = roots
                .get(&root_id)
                .expect("root path grouping must preserve root node");
            writeln!(self.writer, "* {}", self.format_graph_node(root, false))?;

            if root_paths.iter().all(|path| path.steps.is_empty()) {
                continue;
            }

            let mut seen_nodes = BTreeSet::new();
            seen_nodes.insert(root.id);
            let branching = root_paths.len() > 1;
            if branching {
                writeln!(self.writer, "|\\")?;
            }
            self.render_graph_paths(&root_paths, branching, &mut seen_nodes)?;
        }

        match graph.return_mode {
            SessionTraversalReturn::Root
            | SessionTraversalReturn::End
            | SessionTraversalReturn::Edge => Ok(()),
        }
    }

    /// Draw the sorted paths of one root as a tree.
    ///
    /// Paths that share leading steps share those lines, so each step is drawn
    /// once under its parent. A node that was already drawn is marked `[seen]`
    /// and its properties are not repeated. Its onward steps are skipped only
    /// when the same node was already drawn at the same depth, because only
    /// then are they the ones already on screen.
    fn render_graph_paths(
        &mut self,
        paths: &[GraphRenderPath],
        branching: bool,
        seen_nodes: &mut BTreeSet<i64>,
    ) -> Result<()> {
        let mut expanded = BTreeSet::<(usize, i64)>::new();
        // The steps of the last path that was drawn, cut short where its
        // onward steps were skipped.
        let mut drawn: &[GraphRenderStep] = &[];
        let mut drawn_was_cut = false;

        for path in paths {
            let shared = shared_graph_step_count(drawn, &path.steps);
            if shared == path.steps.len() || (drawn_was_cut && shared == drawn.len()) {
                continue;
            }

            let mut end = path.steps.len();
            drawn_was_cut = false;
            for (depth, step) in path.steps.iter().enumerate().skip(shared) {
                let already_seen = !seen_nodes.insert(step.node.id);
                let line = self.format_graph_step(step, already_seen);
                if branching {
                    writeln!(self.writer, "| {}* {line}", "  ".repeat(depth))?;
                } else {
                    writeln!(self.writer, "|")?;
                    writeln!(self.writer, "* {line}")?;
                }
                if !expanded.insert((depth, step.node.id)) && depth + 1 < path.steps.len() {
                    end = depth + 1;
                    drawn_was_cut = true;
                    break;
                }
            }
            drawn = &path.steps[..end];
        }
        Ok(())
    }

    fn format_graph_step(&self, step: &GraphRenderStep, already_seen: bool) -> String {
        let rel = self.format_graph_rel(&step.rel);
        let node = self.format_graph_node(&step.node, already_seen);
        format!("{rel} -> {node}")
    }

    fn format_graph_node(&self, node: &StoredNode, already_seen: bool) -> String {
        let label = node
            .labels
            .first()
            .cloned()
            .unwrap_or_else(|| "Node".to_string());
        let head = format!("({}#{})", self.colors.type_name(&label), node.id);
        if already_seen {
            return format!("{head} [seen]");
        }

        let summary = format_graph_props(&node.props, 2, &self.colors);
        if summary.is_empty() {
            head
        } else {
            format!("{head} {summary}")
        }
    }

    fn format_graph_rel(&self, rel: &StoredRel) -> String {
        let head = format!("[{}#{}]", self.colors.type_name(&rel.rel_type), rel.id);
        let summary = format_graph_props(&rel.props, 2, &self.colors);
        if summary.is_empty() {
            head
        } else {
            format!("{head} {summary}")
        }
    }

    fn prompt_model_name(&mut self) -> Result<String> {
        loop {
            let name = self.prompt("Model name (PascalCase): ")?;
            match validate_model_name(&name) {
                Ok(()) => return Ok(name),
                Err(err) => writeln!(self.writer, "{err}")?,
            }
        }
    }

    fn write_script_summary(&mut self) -> Result<()> {
        writeln!(self.writer)?;
        writeln!(self.writer, "Script Summary")?;

        writeln!(self.writer, "Types created:")?;
        if self.script_summary.created_node_types.is_empty()
            && self.script_summary.created_link_types.is_empty()
        {
            writeln!(self.writer, "  none")?;
        } else {
            if !self.script_summary.created_node_types.is_empty() {
                let nodes = self
                    .script_summary
                    .created_node_types
                    .iter()
                    .map(|name| self.colors.type_name(name))
                    .collect::<Vec<_>>()
                    .join(", ");
                writeln!(self.writer, "  nodes: {nodes}")?;
            }
            if !self.script_summary.created_link_types.is_empty() {
                let links = self
                    .script_summary
                    .created_link_types
                    .iter()
                    .map(|name| self.colors.type_name(name))
                    .collect::<Vec<_>>()
                    .join(", ");
                writeln!(self.writer, "  links: {links}")?;
            }
        }

        writeln!(self.writer, "Inserted rows:")?;
        let headers = vec!["kind".into(), "type".into(), "inserted".into()];
        let header_kinds = vec![
            TableHeaderKind::Plain,
            TableHeaderKind::Type,
            TableHeaderKind::Property,
        ];
        let mut rows = Vec::new();
        for (name, count) in &self.script_summary.inserted_nodes {
            rows.push(vec![
                "node".into(),
                self.colors.type_name(name),
                count.to_string(),
            ]);
        }
        for (name, count) in &self.script_summary.inserted_edges {
            rows.push(vec![
                "edge".into(),
                self.colors.type_name(name),
                count.to_string(),
            ]);
        }

        if rows.is_empty() {
            writeln!(self.writer, "  none")?;
        } else {
            write_table(
                &mut self.writer,
                &headers,
                &header_kinds,
                &rows,
                &self.colors,
            )?;
        }

        Ok(())
    }

    fn write_session_summary(&mut self, verbose: bool) -> Result<()> {
        writeln!(self.writer, "Session Summary")?;

        let node_models = self.state.model_list();
        let rel_models = self.state.rel_model_list();
        writeln!(self.writer, "Types defined:")?;
        if node_models.is_empty() && rel_models.is_empty() {
            writeln!(self.writer, "  none")?;
        } else {
            if !node_models.is_empty() {
                let nodes = node_models
                    .iter()
                    .map(|model| self.colors.type_name(&model.name))
                    .collect::<Vec<_>>()
                    .join(", ");
                writeln!(self.writer, "  nodes: {nodes}")?;
            }
            if !rel_models.is_empty() {
                let links = rel_models
                    .iter()
                    .map(|model| self.colors.type_name(&model.name))
                    .collect::<Vec<_>>()
                    .join(", ");
                writeln!(self.writer, "  links: {links}")?;
            }
        }

        let snapshot = self.state.client().backend().snapshot_store();
        writeln!(
            self.writer,
            "Stored rows: {} nodes, {} edges",
            snapshot.nodes.len(),
            snapshot.rels.len()
        )?;

        let headers = vec!["kind".into(), "type".into(), "count".into()];
        let header_kinds = vec![
            TableHeaderKind::Plain,
            TableHeaderKind::Type,
            TableHeaderKind::Property,
        ];
        let mut rows = Vec::new();

        let mut node_counts = BTreeMap::<String, usize>::new();
        for node in snapshot.nodes.values() {
            let label = node
                .labels
                .first()
                .cloned()
                .unwrap_or_else(|| "Node".to_string());
            *node_counts.entry(label).or_insert(0) += 1;
        }
        for (name, count) in node_counts {
            rows.push(vec![
                "node".into(),
                self.colors.type_name(&name),
                count.to_string(),
            ]);
        }

        let mut rel_counts = BTreeMap::<String, usize>::new();
        for rel in snapshot.rels.values() {
            *rel_counts.entry(rel.rel_type.clone()).or_insert(0) += 1;
        }
        for (name, count) in rel_counts {
            rows.push(vec![
                "edge".into(),
                self.colors.type_name(&name),
                count.to_string(),
            ]);
        }

        writeln!(self.writer, "By type:")?;
        if rows.is_empty() {
            writeln!(self.writer, "  none")?;
        } else {
            write_table(
                &mut self.writer,
                &headers,
                &header_kinds,
                &rows,
                &self.colors,
            )?;
        }

        if let Some(target) = &self.autocommit {
            writeln!(
                self.writer,
                "Autocommit: {} {}",
                format_flag(target.format()),
                target.path().display()
            )?;
        } else {
            writeln!(self.writer, "Autocommit: off")?;
        }

        if verbose {
            let indexes = system_index_catalog();
            let system_indexes = indexes
                .iter()
                .filter(|index| index.kind == crate::backend::IndexKind::System)
                .count();
            let derived_indexes = indexes.iter().filter(|index| index.derived).count();
            let durable_indexes = indexes.iter().filter(|index| index.durable).count();

            writeln!(self.writer, "Verbose details:")?;
            writeln!(self.writer, "  backend: in_memory")?;
            writeln!(
                self.writer,
                "  node id type: {}",
                self.state.node_id_type().keyword()
            )?;
            writeln!(
                self.writer,
                "  edge id type: {}",
                self.state.rel_id_type().keyword()
            )?;
            writeln!(self.writer, "  system indexes: {system_indexes}")?;
            writeln!(self.writer, "  derived indexes: {derived_indexes}")?;
            writeln!(self.writer, "  durable indexes: {durable_indexes}")?;
            writeln!(self.writer, "  user-defined indexes: future work")?;
        }

        Ok(())
    }

    fn write_index_catalog(&mut self, verbose: bool) -> Result<()> {
        writeln!(self.writer, "Index Catalog")?;

        let headers = if verbose {
            vec![
                "name".into(),
                "kind".into(),
                "entity".into(),
                "fields".into(),
                "durable".into(),
                "derived".into(),
            ]
        } else {
            vec!["name".into(), "entity".into(), "fields".into()]
        };
        let rows = system_index_catalog()
            .into_iter()
            .map(|index| {
                if verbose {
                    vec![
                        index.name.to_string(),
                        format!("{:?}", index.kind).to_ascii_lowercase(),
                        format!("{:?}", index.entity).to_ascii_lowercase(),
                        index.fields.join(","),
                        index.durable.to_string(),
                        index.derived.to_string(),
                    ]
                } else {
                    vec![
                        index.name.to_string(),
                        format!("{:?}", index.entity).to_ascii_lowercase(),
                        index.fields.join(","),
                    ]
                }
            })
            .collect::<Vec<_>>();
        let header_kinds = vec![TableHeaderKind::Plain; headers.len()];
        write_table(
            &mut self.writer,
            &headers,
            &header_kinds,
            &rows,
            &self.colors,
        )?;

        if verbose {
            writeln!(self.writer, "Notes:")?;
            writeln!(
                self.writer,
                "  system indexes are backend-maintained derived acceleration structures"
            )?;
            writeln!(
                self.writer,
                "  durable=false means index contents are not source-of-truth data"
            )?;
            writeln!(self.writer, "  user-defined indexes are future work")?;
        }

        Ok(())
    }

    fn prompt_id_field_name(&mut self) -> Result<String> {
        let id_type = self.state.node_id_type();
        loop {
            let name = self.prompt(&format!(
                "Id field name (backend type: {}): ",
                id_type.keyword()
            ))?;
            match validate_field_name(&name) {
                Ok(()) => return Ok(name),
                Err(err) => writeln!(self.writer, "{err}")?,
            }
        }
    }

    fn prompt_rel_id_field_name(&mut self) -> Result<String> {
        let id_type = self.state.rel_id_type();
        loop {
            let name = self.prompt(&format!(
                "Relationship id field name (backend type: {}): ",
                id_type.keyword()
            ))?;
            match validate_field_name(&name) {
                Ok(()) => return Ok(name),
                Err(err) => writeln!(self.writer, "{err}")?,
            }
        }
    }

    fn prompt_existing_node_model(&mut self, prompt: &str) -> Result<String> {
        loop {
            let name = self.prompt(prompt)?;
            match self.state.model(&name) {
                Some(_) => return Ok(name),
                None => writeln!(self.writer, "Node model '{name}' is not defined.")?,
            }
        }
    }

    fn prompt_fields(&mut self, id_field_name: &str) -> Result<Vec<RuntimeField>> {
        let mut fields = Vec::new();

        loop {
            let prompt = if fields.is_empty() {
                "Field name (or 'done' to finish): "
            } else {
                "Next field name (or 'done' to finish): "
            };
            let field_name = self.prompt(prompt)?;
            if field_name.eq_ignore_ascii_case("done") {
                break;
            }

            if fields
                .iter()
                .any(|field: &RuntimeField| field.name == field_name)
            {
                writeln!(self.writer, "field '{field_name}' is already defined")?;
                continue;
            }

            if field_name == id_field_name {
                writeln!(
                    self.writer,
                    "field '{field_name}' is already reserved as the backend-assigned id field"
                )?;
                continue;
            }

            if let Err(err) = validate_field_name(&field_name) {
                writeln!(self.writer, "{err}")?;
                continue;
            }

            let value_type = self.prompt_value_type()?;
            let required = self.prompt_required_flag()?;
            fields.push(RuntimeField {
                name: field_name,
                value_type,
                required,
            });
        }

        Ok(fields)
    }

    fn prompt_value_type(&mut self) -> Result<RuntimeValueType> {
        loop {
            let raw = self.prompt("Field type [string|int|float|bool]: ")?;
            if let Some(value_type) = RuntimeValueType::parse_keyword(&raw) {
                return Ok(value_type);
            }
            writeln!(self.writer, "Invalid field type '{raw}'.")?;
        }
    }

    fn parse_field_spec(&self, field_spec: &str) -> Result<RuntimeField> {
        let segments: Vec<&str> = field_spec.split(':').collect();
        if segments.len() != 3 {
            return Err(crate::GrmError::Constraint(format!(
                "invalid field spec '{field_spec}'; expected name:type:required|optional"
            )));
        }

        let value_type = RuntimeValueType::parse_keyword(segments[1]).ok_or_else(|| {
            crate::GrmError::Constraint(format!(
                "invalid field type '{}' in '{}'",
                segments[1], field_spec
            ))
        })?;

        let required = match segments[2] {
            "required" => true,
            "optional" => false,
            _ => {
                return Err(crate::GrmError::Constraint(format!(
                    "invalid field requirement '{}' in '{}'",
                    segments[2], field_spec
                )));
            }
        };

        Ok(RuntimeField {
            name: segments[0].to_string(),
            value_type,
            required,
        })
    }

    /// Reload the session if the last autocommit save failed, so that no command
    /// reads or builds on a change that was not saved.
    fn recover_failed_save(&mut self) -> Result<()> {
        let Some(autocommit) = &mut self.autocommit else {
            return Ok(());
        };
        if !autocommit.recover(&mut self.state)? {
            return Ok(());
        }
        let path = autocommit.path().display().to_string();
        // The reload also drops the changes of a transaction that is still open.
        if let Some(tx) = self.script_tx.take() {
            self.bindings = tx.bindings_snapshot;
            self.script_summary = tx.script_summary_snapshot;
        }
        writeln!(
            self.writer,
            "Reloaded '{path}' after a failed save. Any change that was not saved has been dropped."
        )?;
        Ok(())
    }

    /// Save the whole session, after a change that has no durable operations.
    fn save_all_autocommit(&mut self) -> Result<()> {
        if let Some(autocommit) = &mut self.autocommit {
            autocommit.save_all(&mut self.state)?;
            self.clear_transaction_ops();
        }
        Ok(())
    }

    /// Forget the operations of an open transaction once the whole session,
    /// including their effect, has been saved.
    fn clear_transaction_ops(&mut self) {
        if let Some(tx) = &mut self.script_tx {
            tx.durable_ops.clear();
        }
    }

    fn load_session_file(&mut self, format: SessionFileFormat, path: &Path) -> Result<()> {
        let source = self
            .state
            .load_workspace_with_source(format.durability_format(), path)?;
        self.save_all_autocommit()?;

        match (format, source) {
            (SessionFileFormat::Json, LoadSource::Primary) => {
                writeln!(
                    self.writer,
                    "Loaded session from JSON file '{}'.",
                    path.display()
                )?;
            }
            (SessionFileFormat::Json, LoadSource::Backup) => {
                let backup = backup_path(path);
                writeln!(
                    self.writer,
                    "Recovered session from backup JSON file '{}'.",
                    backup.display()
                )?;
            }
            (SessionFileFormat::Binary, LoadSource::Primary) => {
                writeln!(
                    self.writer,
                    "Loaded session from binary file '{}'.",
                    path.display()
                )?;
            }
            (SessionFileFormat::Binary, LoadSource::Backup) => {
                let backup = backup_path(path);
                writeln!(
                    self.writer,
                    "Recovered session from backup binary file '{}'.",
                    backup.display()
                )?;
            }
        }

        Ok(())
    }

    fn enable_autocommit(&mut self, format: SessionFileFormat, path: PathBuf) -> Result<()> {
        self.recover_failed_save()?;
        self.autocommit = Some(
            Autocommit::create_replacing(
                &self.state,
                format.durability_format(),
                &path,
                self.autocommit.as_ref(),
            )?
            .with_checkpoint_interval(CHECKPOINT_INTERVAL),
        );
        self.clear_transaction_ops();
        self.write_unlocked_warning()
    }

    /// Enable autocommit in the storage format version `options` asks for. For
    /// version 1 this runs the recorded 0-to-1 format migration first.
    fn enable_autocommit_with_options(
        &mut self,
        format: SessionFileFormat,
        path: PathBuf,
        options: &WorkspaceCreateOptions,
    ) -> Result<()> {
        self.recover_failed_save()?;
        if self.script_tx.is_some() {
            return Err(crate::GrmError::Constraint(
                "session.autocommit --format-version cannot run inside a transaction".into(),
            ));
        }
        let created = Autocommit::create_with_options_replacing(
            &mut self.state,
            format.durability_format(),
            &path,
            options,
            self.autocommit.as_ref(),
        );
        match created {
            Ok(autocommit) => {
                self.autocommit = Some(autocommit.with_checkpoint_interval(CHECKPOINT_INTERVAL));
                self.write_unlocked_warning()
            }
            Err(failure)
                if failure.files_changed
                    && self
                        .autocommit
                        .as_ref()
                        .is_some_and(|previous| previous.targets(&path)) =>
            {
                // The previous autocommit saved to the files the create rewrote,
                // in their old format and with their old log; another save from it
                // could leave a workspace that no longer loads.
                self.autocommit = None;
                Err(crate::GrmError::FormatMigration(format!(
                    "{}. Autocommit on '{}' has been turned off, because it was saving to the \
                     files this command rewrote; {}. The session in memory is unchanged; load \
                     the workspace again with session.load, or enable autocommit again",
                    failure.error,
                    path.display(),
                    describe_workspace_files(format.durability_format(), &path)
                )))
            }
            Err(failure) => Err(failure.error),
        }
    }

    /// Warn in the session's output when autocommit runs without the workspace
    /// lock.
    fn write_unlocked_warning(&mut self) -> Result<()> {
        if let Some(warning) = self
            .autocommit
            .as_ref()
            .and_then(Autocommit::unlocked_warning)
        {
            writeln!(self.writer, "{warning}")?;
        }
        Ok(())
    }

    fn persist_autocommit_entry(&mut self, entry: DurableOperation) -> Result<()> {
        if let Some(tx) = &mut self.script_tx {
            tx.durable_ops.push(entry);
            return Ok(());
        }

        let Some(autocommit) = &mut self.autocommit else {
            return Ok(());
        };

        let checkpoint_was_failing = autocommit.checkpoint_error().is_some();
        autocommit.append(&self.state, &[entry])?;
        if !checkpoint_was_failing && let Some(error) = autocommit.checkpoint_error() {
            writeln!(
                self.writer,
                "Warning: the change is saved, but the autocommit checkpoint failed and will be retried: {error}"
            )?;
        }

        Ok(())
    }

    fn prompt_required_flag(&mut self) -> Result<bool> {
        loop {
            let raw = self.prompt("Required? [y/n]: ")?;
            if let Some(required) = parse_required_flag(&raw) {
                return Ok(required);
            }
            writeln!(self.writer, "Please answer y/n.")?;
        }
    }

    fn write_model_summary(&mut self, model: &RuntimeNodeModel) -> Result<()> {
        writeln!(self.writer, "Model summary:")?;
        writeln!(self.writer, "  Name: {}", model.name)?;
        writeln!(self.writer, "  Label: {}", model.label)?;
        writeln!(
            self.writer,
            "  Id: {} ({}, backend-assigned)",
            model.id_field_name,
            model.id_type.keyword()
        )?;
        if model.fields.is_empty() {
            writeln!(self.writer, "  Fields: none")?;
        } else {
            writeln!(self.writer, "  Fields:")?;
            for field in &model.fields {
                let req = if field.required {
                    "required"
                } else {
                    "optional"
                };
                writeln!(
                    self.writer,
                    "    {}: {} ({})",
                    field.name,
                    field.value_type.keyword(),
                    req
                )?;
            }
        }
        Ok(())
    }

    fn write_rel_model_summary(&mut self, model: &RuntimeRelModel) -> Result<()> {
        writeln!(self.writer, "Link summary:")?;
        writeln!(self.writer, "  Name: {}", model.name)?;
        writeln!(self.writer, "  Type: {}", model.rel_type)?;
        writeln!(self.writer, "  From: {}", model.from_model)?;
        writeln!(self.writer, "  To: {}", model.to_model)?;
        writeln!(
            self.writer,
            "  Id: {} ({}, backend-assigned)",
            model.id_field_name,
            model.id_type.keyword()
        )?;
        if model.fields.is_empty() {
            writeln!(self.writer, "  Fields: none")?;
        } else {
            writeln!(self.writer, "  Fields:")?;
            for field in &model.fields {
                let req = if field.required {
                    "required"
                } else {
                    "optional"
                };
                writeln!(
                    self.writer,
                    "    {}: {} ({})",
                    field.name,
                    field.value_type.keyword(),
                    req
                )?;
            }
        }
        Ok(())
    }

    fn handle_tx_begin(&mut self) -> Result<()> {
        if self.script_tx.is_some() {
            return Err(crate::GrmError::Constraint(
                "transaction is already open".into(),
            ));
        }

        self.script_tx = Some(ScriptTransaction {
            state_snapshot: self.state.snapshot(),
            bindings_snapshot: self.bindings.clone(),
            script_summary_snapshot: self.script_summary.clone(),
            durable_ops: Vec::new(),
        });

        if self.output_mode != SessionOutputMode::Script {
            writeln!(self.writer, "Transaction started.")?;
        }
        Ok(())
    }

    fn handle_tx_commit(&mut self) -> Result<()> {
        let Some(tx) = self.script_tx.take() else {
            return Err(crate::GrmError::Constraint(
                "no open transaction to commit".into(),
            ));
        };

        if !tx.durable_ops.is_empty() {
            // One record, so that a failed save cannot keep half the transaction.
            let saved = self.persist_autocommit_entry(DurableOperation::Batch {
                ops: tx.durable_ops,
            });
            if let Err(err) = saved {
                self.bindings = tx.bindings_snapshot;
                self.script_summary = tx.script_summary_snapshot;
                return Err(err);
            }
        }

        if self.output_mode != SessionOutputMode::Script {
            writeln!(self.writer, "Transaction committed.")?;
        }
        Ok(())
    }

    fn rollback_script_tx_after_error(&mut self) {
        if let Some(tx) = self.script_tx.take() {
            self.restore_script_transaction(tx);
        }
    }

    fn restore_script_transaction(&mut self, tx: ScriptTransaction) {
        self.state.restore(tx.state_snapshot);
        self.bindings = tx.bindings_snapshot;
        self.script_summary = tx.script_summary_snapshot;
    }

    async fn run_create_instance_wizard(&mut self, model_name: &str) -> Result<()> {
        let Some(model) = self.state.model(model_name).cloned() else {
            writeln!(self.writer, "Model '{model_name}' not found.")?;
            return Ok(());
        };

        writeln!(self.writer, "Creating instance of '{}'.", model.name)?;
        let mut values = BTreeMap::new();
        for field in &model.fields {
            let prompt = if field.required {
                format!(
                    "Value for {} ({}, required): ",
                    field.name,
                    field.value_type.keyword()
                )
            } else {
                format!(
                    "Value for {} ({}, optional, blank to skip): ",
                    field.name,
                    field.value_type.keyword()
                )
            };

            loop {
                let raw = self.prompt(&prompt)?;
                if raw.is_empty() && !field.required {
                    break;
                }

                match field.value_type.parse_value(&raw) {
                    Ok(_) => {
                        values.insert(field.name.clone(), raw);
                        break;
                    }
                    Err(err) => writeln!(self.writer, "{err}")?,
                }
            }
        }

        let created = self.state.create_instance(&model.name, &values).await?;
        writeln!(
            self.writer,
            "Created node {} with label '{}'. {}={}.",
            created.id, model.label, model.id_field_name, created.id
        )?;
        Ok(())
    }

    async fn run_create_relationship_wizard(&mut self, model_name: &str) -> Result<()> {
        let Some(model) = self.state.rel_model(model_name).cloned() else {
            writeln!(self.writer, "Link '{model_name}' not found.")?;
            return Ok(());
        };

        writeln!(self.writer, "Creating link '{}'.", model.name)?;
        let from_id = self.prompt(&format!(
            "From node id for model {} ({}): ",
            model.from_model,
            self.state.node_id_type().keyword()
        ))?;
        let to_id = self.prompt(&format!(
            "To node id for model {} ({}): ",
            model.to_model,
            self.state.node_id_type().keyword()
        ))?;

        let mut values = BTreeMap::new();
        for field in &model.fields {
            let prompt = if field.required {
                format!(
                    "Value for {} ({}, required): ",
                    field.name,
                    field.value_type.keyword()
                )
            } else {
                format!(
                    "Value for {} ({}, optional, blank to skip): ",
                    field.name,
                    field.value_type.keyword()
                )
            };

            loop {
                let raw = self.prompt(&prompt)?;
                if raw.is_empty() && !field.required {
                    break;
                }

                match field.value_type.parse_value(&raw) {
                    Ok(_) => {
                        values.insert(field.name.clone(), raw);
                        break;
                    }
                    Err(err) => writeln!(self.writer, "{err}")?,
                }
            }
        }

        let created = self
            .state
            .create_relationship_instance(&model.name, &from_id, &to_id, &values)
            .await?;
        writeln!(
            self.writer,
            "Created relationship {} of type '{}'. {}={}.",
            created.id, model.rel_type, model.id_field_name, created.id
        )?;
        Ok(())
    }

    fn prompt_yes_no(&mut self, prompt: &str) -> Result<bool> {
        loop {
            let raw = self.prompt(prompt)?;
            if let Some(answer) = parse_required_flag(&raw) {
                return Ok(answer);
            }
            writeln!(self.writer, "Please answer y/n.")?;
        }
    }

    fn prompt(&mut self, prompt: &str) -> Result<String> {
        write!(self.writer, "{prompt}")?;
        self.writer.flush()?;
        let Some(line) = self.read_line()? else {
            return Err(crate::GrmError::Backend(
                "interactive session ended unexpectedly".into(),
            ));
        };
        Ok(line.trim().to_string())
    }

    fn read_command_line(&mut self) -> Result<Option<String>> {
        let Some(first_line) = self.read_line()? else {
            return Ok(None);
        };

        let mut combined = String::new();
        let mut current = first_line;

        loop {
            let physical = current.trim_end_matches(&['\r', '\n'][..]);
            let trimmed_end = physical.trim_end();

            if let Some(content) = trimmed_end.strip_suffix('\\') {
                combined.push_str(content);
                combined.push('\n');
                current = self.read_line()?.ok_or_else(|| {
                    crate::GrmError::Constraint("line continuation ended unexpectedly".into())
                })?;
                continue;
            }

            combined.push_str(physical);
            return Ok(Some(combined));
        }
    }

    fn read_line(&mut self) -> Result<Option<String>> {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line)?;
        if read == 0 {
            return Ok(None);
        }
        Ok(Some(line))
    }
}

const AUTOCOMMIT_USAGE: &str = "usage: session.autocommit --json <path> | session.autocommit --bin <path> | session.autocommit --json|--bin <path> --format-version 0|1 [--operator <name>] | session.autocommit status | session.autocommit off";

/// Parse `--format-version <n>` and `--operator <name>` after
/// `session.autocommit --json|--bin <path>`. `None` when neither is given: the
/// workspace is then written in the session's own format.
fn parse_autocommit_create_options(args: &[&str]) -> Result<Option<WorkspaceCreateOptions>> {
    if args.is_empty() {
        return Ok(None);
    }
    let usage = || crate::GrmError::Constraint(AUTOCOMMIT_USAGE.into());
    let mut format_version = None;
    let mut operator = None;
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(usage)?;
        match *flag {
            "--format-version" if format_version.is_none() => {
                format_version = Some(value.parse::<u32>().map_err(|_| {
                    crate::GrmError::Constraint(format!(
                        "--format-version expects 0 or 1, not '{value}'"
                    ))
                })?);
            }
            "--operator" if operator.is_none() => {
                operator = Some(MigrationOperator::claimed(*value));
            }
            _ => return Err(usage()),
        }
    }
    let format_version = format_version.ok_or_else(|| {
        crate::GrmError::Constraint("--operator requires --format-version".into())
    })?;
    Ok(Some(WorkspaceCreateOptions {
        format_version,
        operator,
    }))
}

fn append_durable_operation_in(
    storage: &StorageFormat,
    path: &Path,
    entry: &DurableOperation,
) -> Result<()> {
    durability::append_operation(path, entry, storage).map_err(|err| {
        crate::GrmError::Backend(format!(
            "failed to append durable operation for '{}': {}",
            path.display(),
            err
        ))
    })
}

/// Read the workspace at `path`: its checkpoint, or the backup when the
/// checkpoint is damaged, with the append log replayed on top. Nothing is
/// installed until all of it has been read.
///
/// A file in a storage format this runtime does not read is refused outright.
/// The backup is not tried, because it holds the same bytes.
fn read_workspace(format: DurabilityFormat, path: &Path) -> Result<(LoadedWorkspace, LoadSource)> {
    let (mut loaded, source) = match read_checkpoint(format, path, false) {
        Ok(loaded) => (loaded, LoadSource::Primary),
        Err(CheckpointReadError::Fatal(err)) => return Err(err),
        Err(CheckpointReadError::Damaged(_)) => {
            let loaded =
                read_checkpoint(format, &backup_path(path), true).map_err(|err| match err {
                    CheckpointReadError::Fatal(err) | CheckpointReadError::Damaged(err) => err,
                })?;
            (loaded, LoadSource::Backup)
        }
    };
    replay_session_log(path, &mut loaded)?;
    Ok((loaded, source))
}

/// Refuse a plain save of content in `own` over a checkpoint at `path` whose
/// header declares a newer storage format version.
fn refuse_newer_format_target(own: &StorageFormat, path: &Path) -> Result<()> {
    use std::io::Read as _;
    let Ok(file) = fs::File::open(path) else {
        return Ok(());
    };
    let mut prefix = Vec::new();
    if file
        .take(storage_layout::FORMAT_PROBE_LEN)
        .read_to_end(&mut prefix)
        .is_err()
    {
        return Ok(());
    }
    let own = own.version();
    match storage_layout::declared_format_version(&prefix) {
        Some(target) if target > own => Err(crate::GrmError::StorageFormat(format!(
            "'{}' is a storage format version {target} workspace, newer than this session's \
             format version {own}; saving over it would move it back to version {own}, so \
             nothing was written. Save to another path, or load the workspace and save from \
             that session",
            path.display()
        ))),
        _ => Ok(()),
    }
}

/// What the files of the workspace at `path` hold, for an error after they may
/// have been rewritten.
fn describe_workspace_files(format: DurabilityFormat, path: &Path) -> String {
    match read_workspace(format, path) {
        Ok((loaded, _)) => format!(
            "the files at '{}' load, in storage format version {}",
            path.display(),
            loaded.format.version()
        ),
        Err(err) => format!("the files at '{}' do not load: {err}", path.display()),
    }
}

/// The storage format of one checkpoint file, read without its append log and
/// without falling back to another file.
pub(crate) fn read_checkpoint_storage_format(
    format: DurabilityFormat,
    path: &Path,
) -> Result<StorageFormat> {
    match read_checkpoint(format, path, false) {
        Ok(loaded) => Ok(loaded.format),
        Err(CheckpointReadError::Fatal(err) | CheckpointReadError::Damaged(err)) => Err(err),
    }
}

enum CheckpointReadError {
    /// Loading stops here: the file could not be read at all, was refused for its
    /// format version, or held a value that does not decode.
    Fatal(crate::GrmError),
    /// The file did not parse: the backup may be tried.
    Damaged(crate::GrmError),
}

/// Read one checkpoint file, with the same errors loading has always given.
fn read_checkpoint(
    format: DurabilityFormat,
    path: &Path,
    is_backup: bool,
) -> std::result::Result<LoadedWorkspace, CheckpointReadError> {
    use crate::error::GrmError::LoadAborted;
    use CheckpointReadError::{Damaged, Fatal};
    let classify = |error: DecodeError, damaged: crate::GrmError| match error {
        DecodeError::UnsupportedVersion(version) => Fatal(unsupported_version_error(path, version)),
        DecodeError::Corrupt => Damaged(damaged),
    };
    match format {
        DurabilityFormat::Json => {
            let json = fs::read_to_string(path).map_err(|_| {
                Fatal(LoadAborted(if is_backup {
                    "failed to deserialize JSON session file"
                } else {
                    "failed to read JSON session file"
                }))
            })?;
            let (format, session) =
                storage_layout::decode_json_checkpoint(&json).map_err(|err| {
                    classify(err, LoadAborted("failed to deserialize JSON session file"))
                })?;
            let (store, catalog) = session.into_live();
            Ok(LoadedWorkspace {
                store,
                catalog,
                format,
            })
        }
        DurabilityFormat::Binary => {
            let bytes = read_limited_binary_session_file(path, MAX_BINARY_SESSION_FILE_BYTES)
                .map_err(Fatal)?;
            let (format, session) =
                storage_layout::decode_binary_checkpoint(&bytes).map_err(|err| {
                    classify(
                        err,
                        LoadAborted("failed to deserialize binary session file"),
                    )
                })?;
            let (store, catalog) = session.into_live().map_err(Fatal)?;
            Ok(LoadedWorkspace {
                store,
                catalog,
                format,
            })
        }
    }
}

/// Replay the append log beside `path` onto `loaded`, whose format the log must
/// match.
fn replay_session_log(path: &Path, loaded: &mut LoadedWorkspace) -> Result<()> {
    let entries = durability::read_operations(path, &loaded.format)?;
    for entry in &entries {
        apply_session_log_entry(&mut loaded.store, &mut loaded.catalog, entry)
            .map_err(|_| crate::error::GrmError::LoadAborted("failed to apply session log file"))?;
    }
    Ok(())
}

fn read_limited_binary_session_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    let len = fs::metadata(path)
        .map_err(|_| crate::error::GrmError::LoadAborted("failed to read binary session file"))?
        .len();
    if len > max_bytes {
        return Err(crate::error::GrmError::LoadAborted(
            "binary session file exceeds maximum supported size",
        ));
    }
    fs::read(path)
        .map_err(|_| crate::error::GrmError::LoadAborted("failed to read binary session file"))
}

fn apply_session_log_entry(
    store: &mut GraphStore,
    catalog: &mut SessionModelCatalog,
    entry: &DurableOperation,
) -> Result<()> {
    match entry {
        DurableOperation::RegisterNodeModel { model } => {
            if catalog.get_node_model(&model.name).is_none() {
                catalog.register_node_model(model.clone())?;
            }
        }
        DurableOperation::RegisterRelModel { model } => {
            if catalog.get_rel_model(&model.name).is_none() {
                catalog.register_rel_model(model.clone())?;
            }
        }
        DurableOperation::UpsertNode { node } => {
            store.next_node_id = store.next_node_id.max(node.id + 1);
            store.insert_node(node.id, node.clone());
        }
        DurableOperation::DeleteNode { id } => {
            store.remove_node(*id);
        }
        DurableOperation::UpsertRel { rel } => {
            store.next_rel_id = store.next_rel_id.max(rel.id + 1);
            store.insert_relationship(rel.id, rel.clone());
        }
        DurableOperation::DeleteRel { id } => {
            store.remove_relationship(*id);
        }
        DurableOperation::Batch { ops } => {
            for op in ops {
                apply_session_log_entry(store, catalog, op)?;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn limited_binary_session_read_rejects_oversized_files_before_reading() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        let mut file = temp.reopen().unwrap();
        file.write_all(b"too large").unwrap();
        file.flush().unwrap();

        let err = read_limited_binary_session_file(temp.path(), 3).unwrap_err();
        assert!(err.to_string().contains("exceeds maximum supported size"));
    }

    #[test]
    fn limited_binary_session_read_accepts_files_within_limit() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        let mut file = temp.reopen().unwrap();
        file.write_all(b"ok").unwrap();
        file.flush().unwrap();

        let bytes = read_limited_binary_session_file(temp.path(), 2).unwrap();
        assert_eq!(bytes, b"ok");
    }

    #[test]
    fn limited_binary_session_deserialize_rejects_trailing_bytes() {
        let session = SessionState::new();
        let mut bytes = session
            .encode_checkpoint(DurabilityFormat::Binary, &StorageFormat::V0)
            .unwrap();
        assert!(storage_layout::decode_binary_checkpoint(&bytes).is_ok());
        bytes.extend_from_slice(b"trailing junk");

        assert!(storage_layout::decode_binary_checkpoint(&bytes).is_err());
    }
}

fn strip_script_comment(line: &str) -> String {
    let mut quote: Option<char> = None;
    let mut chars = line.char_indices().peekable();

    while let Some((index, ch)) = chars.next() {
        match quote {
            Some(q) => match ch {
                '\\' => {
                    chars.next();
                }
                _ if ch == q => quote = None,
                _ => {}
            },
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '#' => return line[..index].trim_end().to_string(),
                _ => {}
            },
        }
    }

    line.to_string()
}

impl From<io::Error> for crate::GrmError {
    fn from(err: io::Error) -> Self {
        crate::GrmError::Backend(err.to_string())
    }
}

/// Whether the graph engine's anchor filter gives the same answer as the typed
/// comparison of a flat find (`compare_typed_values`) for a root filter with
/// this operator and parsed value, on a stored value of the field's type.
///
/// The engine compares `=` and `!=` on the stored JSON and `~` on strings, as
/// the typed comparison does. Its range operators compare only numbers, as
/// `f64`: a range filter on a string, bool, bytes, decimal, date, datetime,
/// duration or uuid field matches nothing there, and two ints of 2^53 or more
/// can compare equal. Those filters are left out of the anchor and applied to
/// the traversal's rows with the typed comparison instead.
fn anchor_evaluates_root_filter(op: CompareOp, value: &Value) -> bool {
    // Every int below this magnitude is exact as an `f64`, and so are its
    // neighbours, so no other int converts to the same float.
    const EXACT_FLOAT_INT_LIMIT: u64 = 1 << 53;

    match op {
        CompareOp::Eq | CompareOp::Ne | CompareOp::Contains => true,
        CompareOp::Gt | CompareOp::Ge | CompareOp::Lt | CompareOp::Le => match value {
            Value::Number(number) => match number.as_i64() {
                Some(int) => int.unsigned_abs() < EXACT_FLOAT_INT_LIMIT,
                None => number.is_f64(),
            },
            _ => false,
        },
    }
}

fn matches_predicates(
    props: &BTreeMap<String, Value>,
    filters: &[(String, CompareOp, Value)],
) -> bool {
    filters.iter().all(|(key, op, value)| {
        props
            .get(key)
            .map(|stored| compare_values(stored, *op, value))
            .unwrap_or(false)
    })
}

fn validate_update_props(
    kind: &str,
    model_name: &str,
    fields: &[RuntimeField],
    values: &BTreeMap<String, Value>,
) -> Result<BTreeMap<String, Value>> {
    let mut props = BTreeMap::new();
    for (key, value) in values {
        let Some(field) = fields.iter().find(|field| field.name == *key) else {
            return Err(crate::GrmError::Constraint(format!(
                "unknown field '{key}' for {kind} '{model_name}'"
            )));
        };
        if !validate_value_for_kind(field.value_type.into(), value) {
            return Err(crate::GrmError::Constraint(format!(
                "field '{}' for {} '{}' must be {}",
                field.name,
                kind,
                model_name,
                field.value_type.keyword()
            )));
        }
        props.insert(key.clone(), value.clone());
    }
    Ok(props)
}

fn predicate_keys(filters: &[(String, CompareOp, Value)]) -> Vec<String> {
    filters.iter().map(|(key, _, _)| key.clone()).collect()
}

fn residual_predicate_keys(
    filters: &[(String, CompareOp, Value)],
    selected_equality_key: Option<&str>,
) -> Vec<String> {
    let mut skipped_selected = false;
    filters
        .iter()
        .filter_map(|(key, op, _)| {
            if *op == CompareOp::Eq
                && selected_equality_key == Some(key.as_str())
                && !skipped_selected
            {
                skipped_selected = true;
                None
            } else {
                Some(key.clone())
            }
        })
        .collect()
}

fn node_candidate_access_paths(
    query: &NodeFindQuery,
    filters: &[(String, CompareOp, Value)],
) -> Vec<AccessPath> {
    let mut paths = Vec::new();
    if query.id_filter.is_some() {
        paths.push(AccessPath::NodeIdLookup);
    }
    if filters.iter().any(|(_, op, _)| *op == CompareOp::Eq) {
        paths.push(AccessPath::NodePropertyIndex);
    }
    paths.push(AccessPath::NodeLabelIndex);
    paths
}

fn edge_candidate_access_paths(query: &EdgeFindQuery) -> Vec<AccessPath> {
    let mut paths = Vec::new();
    if query.id_filter.is_some() {
        paths.push(AccessPath::RelationshipIdLookup);
    }
    match (query.from_filter, query.to_filter) {
        (Some(_), Some(_)) => {
            paths.push(AccessPath::OutgoingAdjacency);
            paths.push(AccessPath::IncomingAdjacency);
        }
        (Some(_), None) => paths.push(AccessPath::OutgoingAdjacency),
        (None, Some(_)) => paths.push(AccessPath::IncomingAdjacency),
        (None, None) => {}
    }
    paths.push(AccessPath::RelationshipTypeIndex);
    paths
}

fn edge_endpoint_anchor(query: &EdgeFindQuery) -> String {
    match (query.from_filter, query.to_filter) {
        (Some(from), Some(to)) => format!("from={from},to={to}"),
        (Some(from), None) => format!("from={from}"),
        (None, Some(to)) => format!("to={to}"),
        (None, None) => "type".to_string(),
    }
}

fn order_terms(order: &[SessionOrder]) -> Vec<String> {
    order
        .iter()
        .map(|order| format!("{}:{}", order.field, order.direction.keyword()))
        .collect()
}

fn access_path_for_index_name(index: &str) -> Option<AccessPath> {
    match index {
        "system.node.id" => Some(AccessPath::NodeIdLookup),
        "system.node.label" => Some(AccessPath::NodeLabelIndex),
        "system.node.property" => Some(AccessPath::NodePropertyIndex),
        "system.edge.id" => Some(AccessPath::RelationshipIdLookup),
        "system.edge.type" => Some(AccessPath::RelationshipTypeIndex),
        "system.edge.outgoing_adjacency" => Some(AccessPath::OutgoingAdjacency),
        "system.edge.incoming_adjacency" => Some(AccessPath::IncomingAdjacency),
        _ => None,
    }
}

fn format_props(props: &BTreeMap<String, Value>, colors: &SessionColors) -> String {
    if props.is_empty() {
        return "{}".into();
    }

    let mut parts = Vec::new();
    for (key, value) in props {
        parts.push(format!(
            "{}={}",
            colors.property_name(key),
            format_value(value, colors)
        ));
    }
    format!("{{{}}}", parts.join(" "))
}

fn format_graph_props(
    props: &BTreeMap<String, Value>,
    limit: usize,
    colors: &SessionColors,
) -> String {
    props
        .iter()
        .take(limit)
        .map(|(key, value)| {
            format!(
                "{}={}",
                colors.property_name(key),
                format_value(value, colors)
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_value(value: &Value, colors: &SessionColors) -> String {
    match value {
        Value::String(s) => {
            if s.contains(char::is_whitespace) {
                colors.string_value(&format!("\"{s}\""))
            } else {
                colors.string_value(s)
            }
        }
        _ => value.to_string(),
    }
}

fn format_table_value(value: Option<&Value>, colors: &SessionColors) -> String {
    match value {
        Some(value) => format_value(value, colors),
        None => String::new(),
    }
}

fn write_table<W: Write>(
    writer: &mut W,
    headers: &[String],
    header_kinds: &[TableHeaderKind],
    rows: &[Vec<String>],
    colors: &SessionColors,
) -> Result<()> {
    let mut widths: Vec<usize> = headers.iter().map(|header| header.len()).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(visible_width(cell));
        }
    }

    let border = format_table_border(&widths);
    writeln!(writer, "{border}")?;
    writeln!(
        writer,
        "{}",
        format_table_header_row(headers, header_kinds, &widths, colors)
    )?;
    writeln!(writer, "{border}")?;
    for row in rows {
        writeln!(writer, "{}", format_table_row(row, &widths))?;
    }
    writeln!(writer, "{border}")?;
    Ok(())
}

fn format_table_border(widths: &[usize]) -> String {
    let mut line = String::new();
    line.push('+');
    for width in widths {
        let _ = write!(line, "{}+", "-".repeat(*width + 2));
    }
    line
}

fn format_table_row(cells: &[String], widths: &[usize]) -> String {
    let mut line = String::new();
    line.push('|');
    for (cell, width) in cells.iter().zip(widths.iter()) {
        let padding = width.saturating_sub(visible_width(cell));
        let _ = write!(line, " {}{} |", cell, " ".repeat(padding));
    }
    line
}

fn format_table_header_row(
    headers: &[String],
    header_kinds: &[TableHeaderKind],
    widths: &[usize],
    colors: &SessionColors,
) -> String {
    let styled = headers
        .iter()
        .zip(header_kinds.iter())
        .map(|(header, kind)| match kind {
            TableHeaderKind::Plain => header.clone(),
            TableHeaderKind::Property => colors.property_name(header),
            TableHeaderKind::Type => colors.type_name(header),
        })
        .collect::<Vec<_>>();
    format_table_row(&styled, widths)
}

#[derive(Debug, Clone, Copy)]
enum TableHeaderKind {
    Plain,
    Property,
    Type,
}

#[derive(Debug, Clone, Copy)]
struct SessionColors {
    enabled: bool,
}

impl SessionColors {
    const GREEN: &'static str = "\x1b[32m";
    const BLUE: &'static str = "\x1b[34m";
    const ORANGE: &'static str = "\x1b[38;5;208m";
    const RESET: &'static str = "\x1b[0m";

    fn plain() -> Self {
        Self { enabled: false }
    }

    fn for_terminal(enabled: bool) -> Self {
        Self { enabled }
    }

    fn type_name(&self, text: &str) -> String {
        self.wrap(text, Self::GREEN)
    }

    fn property_name(&self, text: &str) -> String {
        self.wrap(text, Self::BLUE)
    }

    fn string_value(&self, text: &str) -> String {
        self.wrap(text, Self::ORANGE)
    }

    fn wrap(&self, text: &str, color: &str) -> String {
        if self.enabled {
            format!("{color}{text}{}", Self::RESET)
        } else {
            text.to_string()
        }
    }
}

fn visible_width(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut width = 0;

    while index < bytes.len() {
        if bytes[index] == 0x1b {
            index += 1;
            if index < bytes.len() && bytes[index] == b'[' {
                index += 1;
                while index < bytes.len() && bytes[index] != b'm' {
                    index += 1;
                }
                if index < bytes.len() {
                    index += 1;
                }
                continue;
            }
        }

        if let Some(ch) = text[index..].chars().next() {
            width += 1;
            index += ch.len_utf8();
        } else {
            break;
        }
    }

    width
}

fn build_graph_render_paths(graph: &SessionGraphResult) -> Result<Vec<GraphRenderPath>> {
    let mut paths = Vec::new();

    for row in &graph.rows {
        let root = row
            .values
            .get(&graph.plan.root_var)
            .and_then(|value| value.as_node())
            .map(stored_node_from_kernel)
            .ok_or_else(|| crate::GrmError::Backend("graph result missing root node".into()))?;

        let mut steps = Vec::new();
        for clause in &graph.plan.graph_query.matches {
            if let MatchClause::Hop(hop) = clause {
                let rel = row
                    .values
                    .get(&hop.rel_var)
                    .and_then(|value| match value {
                        crate::dsl::KernelValue::Rel(rel) => Some(stored_rel_from_kernel(rel)),
                        _ => None,
                    })
                    .ok_or_else(|| {
                        crate::GrmError::Backend("graph result missing relationship".into())
                    })?;
                let node = row
                    .values
                    .get(&hop.end)
                    .and_then(|value| value.as_node())
                    .map(stored_node_from_kernel)
                    .ok_or_else(|| {
                        crate::GrmError::Backend("graph result missing end node".into())
                    })?;
                steps.push(GraphRenderStep { rel, node });
            }
        }

        paths.push(GraphRenderPath { root, steps });
    }

    Ok(paths)
}

fn shared_graph_step_count(left: &[GraphRenderStep], right: &[GraphRenderStep]) -> usize {
    left.iter()
        .zip(right)
        .take_while(|(left, right)| left.rel.id == right.rel.id && left.node.id == right.node.id)
        .count()
}

/// Keep the first row of each returned node or edge, in row order.
///
/// Path rows that passed the traversal filters can reach the same returned
/// entity more than once; node and edge results list it once.
fn first_row_per_returned_entity(
    rows: Vec<crate::dsl::QueryRow>,
    graph_query: &GraphQuery,
) -> Vec<crate::dsl::QueryRow> {
    let mut seen_ids = BTreeSet::new();
    rows.into_iter()
        .filter(|row| match row.get_returned(graph_query) {
            Some(crate::dsl::KernelValue::Node(node)) => seen_ids.insert(node.id),
            Some(crate::dsl::KernelValue::Rel(rel)) => seen_ids.insert(rel.id),
            _ => false,
        })
        .collect()
}

/// Apply `offset` and `limit` to graph path rows by returned entity.
///
/// The window counts distinct returned nodes or edges in row order, as it does
/// for table output, and every path that reaches a kept entity stays.
fn page_graph_rows_by_returned_entity(
    rows: Vec<crate::dsl::QueryRow>,
    graph_query: &GraphQuery,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Vec<crate::dsl::QueryRow> {
    let returned_id = |row: &crate::dsl::QueryRow| match row.get_returned(graph_query)? {
        crate::dsl::KernelValue::Node(node) => Some(node.id),
        crate::dsl::KernelValue::Rel(rel) => Some(rel.id),
        _ => None,
    };

    let mut ordered_ids = Vec::new();
    let mut known_ids = BTreeSet::new();
    for row in &rows {
        if let Some(id) = returned_id(row)
            && known_ids.insert(id)
        {
            ordered_ids.push(id);
        }
    }

    let kept_ids = apply_offset_limit(ordered_ids, offset, limit)
        .into_iter()
        .collect::<BTreeSet<_>>();
    rows.into_iter()
        .filter(|row| returned_id(row).is_some_and(|id| kept_ids.contains(&id)))
        .collect()
}

fn count_graph_entries(paths: &[GraphRenderPath]) -> (usize, usize) {
    let mut nodes = BTreeSet::new();
    let mut rels = BTreeSet::new();
    for path in paths {
        nodes.insert(path.root.id);
        for step in &path.steps {
            rels.insert(step.rel.id);
            nodes.insert(step.node.id);
        }
    }
    (nodes.len(), rels.len())
}

fn compare_graph_paths(left: &GraphRenderPath, right: &GraphRenderPath) -> std::cmp::Ordering {
    for (left_step, right_step) in left.steps.iter().zip(right.steps.iter()) {
        let rel_order = left_step.rel.id.cmp(&right_step.rel.id);
        if rel_order != std::cmp::Ordering::Equal {
            return rel_order;
        }

        let node_order = left_step.node.id.cmp(&right_step.node.id);
        if node_order != std::cmp::Ordering::Equal {
            return node_order;
        }
    }

    left.steps.len().cmp(&right.steps.len())
}

fn sort_query_rows_by_node_return(
    rows: &mut [crate::dsl::QueryRow],
    graph_query: &GraphQuery,
    model: &RuntimeNodeModel,
    orders: &[SessionOrder],
) -> Result<()> {
    validate_node_order_fields(model, orders)?;
    rows.sort_by(|left, right| {
        let left_node = left
            .get_returned(graph_query)
            .and_then(|value| value.as_node())
            .map(stored_node_from_kernel);
        let right_node = right
            .get_returned(graph_query)
            .and_then(|value| value.as_node())
            .map(stored_node_from_kernel);
        compare_optional_nodes(left_node.as_ref(), right_node.as_ref(), model, orders)
    });
    Ok(())
}

fn sort_query_rows_by_rel_return(
    rows: &mut [crate::dsl::QueryRow],
    graph_query: &GraphQuery,
    model: &RuntimeRelModel,
    orders: &[SessionOrder],
) -> Result<()> {
    validate_rel_order_fields(model, orders)?;
    rows.sort_by(|left, right| {
        let left_rel = left
            .get_returned(graph_query)
            .and_then(|value| match value {
                crate::dsl::KernelValue::Rel(rel) => Some(stored_rel_from_kernel(rel)),
                _ => None,
            });
        let right_rel = right
            .get_returned(graph_query)
            .and_then(|value| match value {
                crate::dsl::KernelValue::Rel(rel) => Some(stored_rel_from_kernel(rel)),
                _ => None,
            });
        compare_optional_rels(left_rel.as_ref(), right_rel.as_ref(), model, orders)
    });
    Ok(())
}

fn compare_optional_nodes(
    left: Option<&StoredNode>,
    right: Option<&StoredNode>,
    model: &RuntimeNodeModel,
    orders: &[SessionOrder],
) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => compare_node_order_values(left, right, model, orders),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn compare_optional_rels(
    left: Option<&StoredRel>,
    right: Option<&StoredRel>,
    model: &RuntimeRelModel,
    orders: &[SessionOrder],
) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => compare_rel_order_values(left, right, model, orders),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn parse_node_find_query(
    filters: &BTreeMap<String, String>,
    model: &RuntimeNodeModel,
    id_type: crate::BackendIdType,
) -> Result<NodeFindQuery> {
    let terms = filters
        .iter()
        .map(|(key, value)| QueryTerm {
            key: key.clone(),
            value: value.clone(),
        })
        .collect::<Vec<_>>();
    parse_node_find_terms(&terms, model, id_type)
}

fn parse_node_find_terms(
    terms: &[QueryTerm],
    model: &RuntimeNodeModel,
    id_type: crate::BackendIdType,
) -> Result<NodeFindQuery> {
    let mut query = NodeFindQuery::default();
    for term in terms {
        let raw_key = term.key.as_str();
        let raw_value = term.value.as_str();
        match raw_key {
            "format" => query.format = OutputFormat::parse(raw_value)?,
            "limit" => query.limit = Some(parse_usize_term(raw_value, "limit")?),
            "offset" => query.offset = Some(parse_usize_term(raw_value, "offset")?),
            "order" => query.order = parse_order_term(raw_value)?,
            "via" => query.traversals.push(parse_traversal_step(raw_value)?),
            "return" => query.return_mode = SessionTraversalReturn::parse(raw_value)?,
            key if key == "id" || key == model.id_field_name => {
                query.id_filter = Some(parse_backend_id(raw_value, id_type, key)?);
            }
            _ if raw_key.starts_with("end.") => {
                let inner = raw_key.trim_start_matches("end.");
                let (field, op) = split_predicate_key(inner)?;
                query.end_predicates.push(SessionPredicate {
                    field: field.to_string(),
                    op,
                    value: SessionPredicateValue::Lexical(raw_value.to_string()),
                });
            }
            _ if raw_key.starts_with("edge.") || raw_key.starts_with("rel.") => {
                let inner = raw_key
                    .strip_prefix("edge.")
                    .or_else(|| raw_key.strip_prefix("rel."))
                    .unwrap_or(raw_key);
                let (field, op) = split_predicate_key(inner)?;
                query.edge_predicates.push(SessionPredicate {
                    field: field.to_string(),
                    op,
                    value: SessionPredicateValue::Lexical(raw_value.to_string()),
                });
            }
            _ => {
                let (field, op) = split_predicate_key(raw_key)?;
                if field == "id" || field == model.id_field_name {
                    return Err(crate::GrmError::Constraint(format!(
                        "backend id filter '{field}' only supports '='"
                    )));
                }
                query.predicates.push(SessionPredicate {
                    field: field.to_string(),
                    op,
                    value: SessionPredicateValue::Lexical(raw_value.to_string()),
                });
            }
        }
    }
    if query.traversals.is_empty() {
        if !query.end_predicates.is_empty() || !query.edge_predicates.is_empty() {
            return Err(crate::GrmError::Constraint(
                "traversal filters require at least one via= traversal".into(),
            ));
        }
        if query.return_mode != SessionTraversalReturn::End {
            return Err(crate::GrmError::Constraint(
                "return=root|end|edge is only supported with via= traversal".into(),
            ));
        }
    }
    Ok(query)
}

fn parse_edge_find_query(
    filters: &BTreeMap<String, String>,
    model: &RuntimeRelModel,
    rel_id_type: crate::BackendIdType,
    node_id_type: crate::BackendIdType,
) -> Result<EdgeFindQuery> {
    let mut query = EdgeFindQuery::default();
    for (raw_key, raw_value) in filters {
        match raw_key.as_str() {
            "format" => query.format = OutputFormat::parse(raw_value)?,
            "limit" => query.limit = Some(parse_usize_term(raw_value, "limit")?),
            "offset" => query.offset = Some(parse_usize_term(raw_value, "offset")?),
            "order" => query.order = parse_order_term(raw_value)?,
            "from" => query.from_filter = Some(parse_backend_id(raw_value, node_id_type, "from")?),
            "to" => query.to_filter = Some(parse_backend_id(raw_value, node_id_type, "to")?),
            key if key == "id" || key == model.id_field_name => {
                query.id_filter = Some(parse_backend_id(raw_value, rel_id_type, key)?);
            }
            _ => {
                let (field, op) = split_predicate_key(raw_key)?;
                if field == "id" || field == model.id_field_name || field == "from" || field == "to"
                {
                    return Err(crate::GrmError::Constraint(format!(
                        "special filter '{field}' only supports '='"
                    )));
                }
                query.predicates.push(SessionPredicate {
                    field: field.to_string(),
                    op,
                    value: SessionPredicateValue::Lexical(raw_value.clone()),
                });
            }
        }
    }
    Ok(query)
}

fn split_predicate_key(raw_key: &str) -> Result<(&str, CompareOp)> {
    for (suffix, op) in [
        ("!", "Ne"),
        (">=", "Ge"),
        ("<=", "Le"),
        (">", "Gt"),
        ("<", "Lt"),
        ("~", "Contains"),
    ] {
        if let Some(field) = raw_key.strip_suffix(suffix) {
            if field.is_empty() {
                break;
            }
            let op = match op {
                "Ne" => CompareOp::Ne,
                "Ge" => CompareOp::Ge,
                "Le" => CompareOp::Le,
                "Gt" => CompareOp::Gt,
                "Lt" => CompareOp::Lt,
                _ => CompareOp::Contains,
            };
            return Ok((field, op));
        }
    }

    Ok((raw_key, CompareOp::Eq))
}

fn parse_order_term(raw: &str) -> Result<Vec<SessionOrder>> {
    let mut orders = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    for segment in raw.split(',') {
        let Some((field, direction)) = segment.split_once(':') else {
            return Err(crate::GrmError::Constraint(
                "order must use order=<field>:asc|desc[,<field>:asc|desc ...]".into(),
            ));
        };

        let direction = match direction {
            "asc" => SortDirection::Asc,
            "desc" => SortDirection::Desc,
            _ => {
                return Err(crate::GrmError::Constraint(
                    "order direction must be asc or desc".into(),
                ));
            }
        };

        if !seen.insert(field.to_string()) {
            return Err(crate::GrmError::Constraint(format!(
                "duplicate order field '{field}'"
            )));
        }

        orders.push(SessionOrder {
            field: field.to_string(),
            direction,
        });
    }

    Ok(orders)
}

fn parse_usize_term(raw: &str, subject: &str) -> Result<usize> {
    raw.parse::<usize>().map_err(|_| {
        crate::GrmError::Constraint(format!("{subject} must be a non-negative integer"))
    })
}

fn parse_backend_id(raw: &str, id_type: crate::BackendIdType, subject: &str) -> Result<i64> {
    match id_type {
        crate::BackendIdType::Int64 => raw
            .trim()
            .parse::<i64>()
            .map_err(|_| crate::GrmError::Constraint(format!("{subject} must be an int id"))),
        crate::BackendIdType::Uuid => Err(crate::GrmError::NotSupported(
            "uuid runtime session ids are not supported by this backend yet",
        )),
    }
}

fn session_predicate(predicate: &PropertyPredicate) -> SessionPredicate {
    SessionPredicate {
        field: predicate.field.clone(),
        op: predicate.op.into(),
        value: SessionPredicateValue::Typed(predicate.value.clone()),
    }
}

fn predicate_value(
    value: &SessionPredicateValue,
    value_type: RuntimeValueType,
    field: &str,
    model_kind: &str,
    model_name: &str,
) -> Result<Value> {
    match value {
        SessionPredicateValue::Lexical(raw) => value_type.parse_value(raw),
        SessionPredicateValue::Typed(value)
            if validate_value_for_kind(value_type.into(), value) =>
        {
            Ok(value.clone())
        }
        SessionPredicateValue::Typed(_) => Err(crate::GrmError::Constraint(format!(
            "predicate field '{field}' for {model_kind} '{model_name}' must be {}",
            value_type.keyword()
        ))),
    }
}

fn session_sort_direction(direction: OrderDirection) -> SortDirection {
    match direction {
        OrderDirection::Asc => SortDirection::Asc,
        OrderDirection::Desc => SortDirection::Desc,
    }
}

fn session_traversal_direction(direction: TraversalDirection) -> Direction {
    match direction {
        TraversalDirection::Out => Direction::Out,
        TraversalDirection::In => Direction::In,
        TraversalDirection::Both => Direction::Both,
    }
}

fn session_traversal_return(return_mode: TraversalReturn) -> SessionTraversalReturn {
    match return_mode {
        TraversalReturn::End => SessionTraversalReturn::End,
        TraversalReturn::Root => SessionTraversalReturn::Root,
        TraversalReturn::Edge => SessionTraversalReturn::Edge,
    }
}

fn require_eq_special_filter(predicate: &PropertyPredicate) -> Result<()> {
    if predicate.op == PredicateOp::Eq {
        return Ok(());
    }
    Err(crate::GrmError::Constraint(format!(
        "special filter '{}' only supports '='",
        predicate.field
    )))
}

fn typed_id_value_to_i64(
    value: &Value,
    id_type: crate::BackendIdType,
    subject: &str,
) -> Result<i64> {
    parse_backend_id(&typed_value_to_raw(value)?, id_type, subject)
}

fn typed_value_to_raw(value: &Value) -> Result<String> {
    match value {
        Value::String(value) => Ok(value.clone()),
        Value::Number(value) => Ok(value.to_string()),
        Value::Bool(value) => Ok(value.to_string()),
        Value::Object(_) if crate::typed_value_payload(value).is_some() => {
            Ok(crate::typed_value_payload(value)
                .unwrap_or_default()
                .to_string())
        }
        Value::Null => Err(crate::GrmError::Constraint(
            "null property values are not supported by runtime operations".into(),
        )),
        Value::Array(_) | Value::Object(_) => Err(crate::GrmError::Constraint(
            "structured property values are not supported by runtime operations".into(),
        )),
    }
}

fn compare_values(left: &Value, op: CompareOp, right: &Value) -> bool {
    compare_typed_values(left, op, right)
}

impl OutputFormat {
    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "default" => Ok(Self::Default),
            "jsonl" => Ok(Self::Jsonl),
            "table" => Ok(Self::Table),
            "graph" => Ok(Self::Graph),
            _ => Err(crate::GrmError::Constraint(
                "format must be one of: default, jsonl, table, graph".into(),
            )),
        }
    }
}

impl SessionTraversalReturn {
    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "end" => Ok(Self::End),
            "root" => Ok(Self::Root),
            "edge" | "rel" => Ok(Self::Edge),
            _ => Err(crate::GrmError::Constraint(
                "return must be one of: root, end, edge".into(),
            )),
        }
    }
}

fn parse_traversal_step(raw: &str) -> Result<SessionTraversalStep> {
    let mut parts = raw.split(':');
    let direction = match parts.next() {
        Some("out") | Some("outgoing") => Direction::Out,
        Some("in") | Some("incoming") => Direction::In,
        Some("both") => Direction::Both,
        _ => {
            return Err(crate::GrmError::Constraint(
                "via must use via=<out|in|both>:<LinkName|*>:<EndModel>".into(),
            ));
        }
    };

    let rel_model_name = match parts.next() {
        Some("*") => None,
        Some(name) if !name.is_empty() => Some(name.to_string()),
        _ => {
            return Err(crate::GrmError::Constraint(
                "via must use via=<out|in|both>:<LinkName|*>:<EndModel>".into(),
            ));
        }
    };

    let end_model_name = match parts.next() {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => {
            return Err(crate::GrmError::Constraint(
                "via must use via=<out|in|both>:<LinkName|*>:<EndModel>".into(),
            ));
        }
    };

    if parts.next().is_some() {
        return Err(crate::GrmError::Constraint(
            "via must use via=<out|in|both>:<LinkName|*>:<EndModel>".into(),
        ));
    }

    Ok(SessionTraversalStep {
        direction,
        rel_model_name,
        end_model_name,
    })
}

fn leak_string(value: String) -> &'static str {
    Box::leak(value.into_boxed_str())
}

fn leak_labels(label: &str) -> &'static [&'static str] {
    let leaked_label = leak_string(label.to_string());
    Box::leak(vec![leaked_label].into_boxed_slice())
}

fn validate_traversal_step_models(
    start_model: &RuntimeNodeModel,
    end_model: &RuntimeNodeModel,
    rel_model: &RuntimeRelModel,
    direction: Direction,
) -> Result<()> {
    if traversal_step_matches_models(start_model, end_model, rel_model, direction) {
        return Ok(());
    }

    Err(crate::GrmError::Constraint(format!(
        "link '{}' does not connect {} to {} in {:?} direction",
        rel_model.name, start_model.name, end_model.name, direction
    )))
}

fn traversal_step_matches_models(
    start_model: &RuntimeNodeModel,
    end_model: &RuntimeNodeModel,
    rel_model: &RuntimeRelModel,
    direction: Direction,
) -> bool {
    match direction {
        Direction::Out => {
            rel_model.from_model == start_model.name && rel_model.to_model == end_model.name
        }
        Direction::In => {
            rel_model.to_model == start_model.name && rel_model.from_model == end_model.name
        }
        Direction::Both => {
            (rel_model.from_model == start_model.name && rel_model.to_model == end_model.name)
                || (rel_model.to_model == start_model.name
                    && rel_model.from_model == end_model.name)
        }
    }
}

fn resolve_any_traversal_model(
    catalog: &SessionModelCatalog,
    start_model: &RuntimeNodeModel,
    end_model: &RuntimeNodeModel,
    direction: Direction,
) -> Result<Option<RuntimeRelModel>> {
    let matches = catalog
        .list_rel_models()
        .into_iter()
        .filter(|model| traversal_step_matches_models(start_model, end_model, model, direction))
        .cloned()
        .collect::<Vec<_>>();

    match matches.len() {
        0 => Err(crate::GrmError::Constraint(format!(
            "no link connects {} to {} in the requested direction",
            start_model.name, end_model.name
        ))),
        1 => Ok(matches.into_iter().next()),
        _ => Err(crate::GrmError::Constraint(format!(
            "multiple links connect {} to {}; use an explicit link name instead of '*'",
            start_model.name, end_model.name
        ))),
    }
}

fn stored_node_from_kernel(node: &crate::dsl::NodeValue) -> StoredNode {
    StoredNode {
        id: node.id,
        labels: node.labels.clone(),
        props: node.props.clone(),
    }
}

fn stored_rel_from_kernel(rel: &crate::dsl::RelValue) -> StoredRel {
    StoredRel {
        id: rel.id,
        rel_type: rel.ty.clone(),
        from: rel.from,
        to: rel.to,
        props: rel.props.clone(),
    }
}

fn validate_node_order_fields(model: &RuntimeNodeModel, orders: &[SessionOrder]) -> Result<()> {
    for order in orders {
        if order.field == "id" || order.field == model.id_field_name {
            continue;
        }
        if model.field(&order.field).is_none() {
            return Err(crate::GrmError::Constraint(format!(
                "unknown order field '{}' for model '{}'",
                order.field, model.name
            )));
        }
    }
    Ok(())
}

fn validate_rel_order_fields(model: &RuntimeRelModel, orders: &[SessionOrder]) -> Result<()> {
    for order in orders {
        if order.field == "id"
            || order.field == model.id_field_name
            || order.field == "from"
            || order.field == "to"
        {
            continue;
        }
        if model.field(&order.field).is_none() {
            return Err(crate::GrmError::Constraint(format!(
                "unknown order field '{}' for link '{}'",
                order.field, model.name
            )));
        }
    }
    Ok(())
}

fn compare_node_order_values(
    left: &StoredNode,
    right: &StoredNode,
    model: &RuntimeNodeModel,
    orders: &[SessionOrder],
) -> std::cmp::Ordering {
    for order in orders {
        let ordering = if order.field == "id" || order.field == model.id_field_name {
            left.id.cmp(&right.id)
        } else {
            compare_optional_values(left.props.get(&order.field), right.props.get(&order.field))
        };

        let ordering = match order.direction {
            SortDirection::Asc => ordering,
            SortDirection::Desc => ordering.reverse(),
        };

        if ordering != std::cmp::Ordering::Equal {
            return ordering;
        }
    }

    std::cmp::Ordering::Equal
}

fn compare_rel_order_values(
    left: &StoredRel,
    right: &StoredRel,
    model: &RuntimeRelModel,
    orders: &[SessionOrder],
) -> std::cmp::Ordering {
    for order in orders {
        let ordering = match order.field.as_str() {
            "id" => left.id.cmp(&right.id),
            "from" => left.from.cmp(&right.from),
            "to" => left.to.cmp(&right.to),
            field if field == model.id_field_name => left.id.cmp(&right.id),
            _ => {
                compare_optional_values(left.props.get(&order.field), right.props.get(&order.field))
            }
        };

        let ordering = match order.direction {
            SortDirection::Asc => ordering,
            SortDirection::Desc => ordering.reverse(),
        };

        if ordering != std::cmp::Ordering::Equal {
            return ordering;
        }
    }

    std::cmp::Ordering::Equal
}

fn compare_optional_values(left: Option<&Value>, right: Option<&Value>) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => compare_orderable_values(left, right),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn compare_orderable_values(left: &Value, right: &Value) -> std::cmp::Ordering {
    compare_typed_value_order(left, right).unwrap_or(std::cmp::Ordering::Equal)
}

fn apply_offset_limit<T>(items: Vec<T>, offset: Option<usize>, limit: Option<usize>) -> Vec<T> {
    let start = offset.unwrap_or(0);
    if start >= items.len() {
        return Vec::new();
    }

    let end = if let Some(limit) = limit {
        start.saturating_add(limit).min(items.len())
    } else {
        items.len()
    };

    items.into_iter().skip(start).take(end - start).collect()
}

fn collect_assignments(assignments: &[KeyValueArg]) -> BTreeMap<String, String> {
    assignments
        .iter()
        .map(|arg| (arg.key.clone(), arg.value.clone()))
        .collect()
}

fn field_specs_from_runtime(fields: Vec<RuntimeField>) -> Vec<FieldSpec> {
    fields
        .into_iter()
        .map(|field| FieldSpec {
            name: field.name,
            value_type: field_value_type_from_runtime(field.value_type),
            required: field.required,
        })
        .collect()
}

fn field_value_type_from_runtime(value_type: RuntimeValueType) -> FieldValueType {
    match value_type {
        RuntimeValueType::String => FieldValueType::String,
        RuntimeValueType::Int => FieldValueType::Int,
        RuntimeValueType::Float => FieldValueType::Float,
        RuntimeValueType::Bool => FieldValueType::Bool,
        RuntimeValueType::Bytes => FieldValueType::Bytes,
        RuntimeValueType::Decimal => FieldValueType::Decimal,
        RuntimeValueType::Date => FieldValueType::Date,
        RuntimeValueType::DateTime => FieldValueType::DateTime,
        RuntimeValueType::Duration => FieldValueType::Duration,
        RuntimeValueType::Uuid => FieldValueType::Uuid,
    }
}

fn is_binding_name_like(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };

    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn collect_query_terms(terms: &[QueryTerm]) -> BTreeMap<String, String> {
    terms
        .iter()
        .map(|term| (term.key.clone(), term.value.clone()))
        .collect()
}

fn reject_introspection_format_terms(terms: &[QueryTerm]) -> Result<()> {
    if terms.iter().any(|term| term.key == "format") {
        return Err(crate::GrmError::Constraint(
            "format= is not supported with session.explain or session.profile; introspection output is always text"
                .into(),
        ));
    }
    Ok(())
}

fn explain_value(command: &str, target: &str, plan: &ExecutionPlan) -> Value {
    json!({
        "command": command,
        "target": target,
        "plan": plan_value(plan),
    })
}

fn profile_value(
    command: &str,
    target: &str,
    plan: &ExecutionPlan,
    row_count: usize,
    elapsed: Duration,
    metrics: Option<&[ProfileStepMetrics]>,
) -> Value {
    json!({
        "command": command,
        "target": target,
        "plan": plan_value(plan),
        "result_rows": row_count,
        "elapsed": {
            "micros": elapsed.as_micros(),
            "display": format_profile_duration(elapsed),
        },
        "per_step_metrics": metrics
            .map(|metrics| serde_json::to_value(metrics).unwrap_or(Value::Null))
            .unwrap_or(Value::Null),
    })
}

fn profile_value_with_phase_timing(
    command: &str,
    target: &str,
    plan: &ExecutionPlan,
    row_count: usize,
    elapsed: Duration,
    metrics: Option<&[ProfileStepMetrics]>,
    phase_timings: Option<ProfilePhaseTimings>,
) -> Value {
    let started = Instant::now();
    let mut value = profile_value(command, target, plan, row_count, elapsed, metrics);
    let profile_value_elapsed = started.elapsed().as_micros();

    if let Some(mut phase_timings) = phase_timings {
        phase_timings.profile_value = Some(profile_value_elapsed);
        if let Some(object) = value.as_object_mut() {
            object.insert(
                "phase_timings".to_string(),
                serde_json::to_value(phase_timings).unwrap_or(Value::Null),
            );
        }
    }

    value
}

fn plan_value(plan: &ExecutionPlan) -> Value {
    json!({
        "steps": plan
            .steps
            .iter()
            .map(|step| step.to_string())
            .collect::<Vec<_>>(),
        "details": plan
            .steps
            .iter()
            .map(plan_step_value)
            .collect::<Vec<_>>(),
        "text": plan.to_string(),
    })
}

fn plan_step_value(step: &PlanStep) -> Value {
    let access_path = step.kind.access_path();
    json!({
        "kind": step.kind.logical_name(),
        "display": step.to_string(),
        "access_path": access_path,
        "index": access_path.and_then(|path| path.index_name()),
        "indexes": step.kind.candidate_index_names(),
        "scan": access_path.map(|path| path.is_scan()).unwrap_or(false),
        "planner": step.planner,
    })
}

fn format_plan_step_access_metadata(step: &PlanStep) -> String {
    let access_path = step
        .kind
        .access_path()
        .and_then(|path| serde_json::to_value(path).ok())
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "none".to_string());
    let index = step
        .kind
        .access_path()
        .and_then(|path| path.index_name())
        .unwrap_or("none");
    let indexes = step.kind.candidate_index_names();
    let indexes = if indexes.is_empty() {
        "none".to_string()
    } else {
        indexes.join(",")
    };
    let scan = step
        .kind
        .access_path()
        .map(|path| path.is_scan())
        .unwrap_or(false);

    let mut parts = vec![format!(
        "access_path={access_path} index={index} indexes={indexes} scan={scan}"
    )];
    if let Some(planner) = &step.planner {
        if let Some(anchor) = &planner.chosen_anchor {
            parts.push(format!("chosen_anchor={anchor}"));
        }
        if let Some(selected) = planner.selected_access_path
            && let Ok(value) = serde_json::to_value(selected)
            && let Some(selected) = value.as_str()
        {
            parts.push(format!("selected_access_path={selected}"));
        }
        if !planner.residual_filters.is_empty() {
            parts.push(format!(
                "residual_filters={}",
                planner.residual_filters.join(",")
            ));
        }
        if !planner.order.is_empty() {
            parts.push(format!("order={}", planner.order.join(",")));
        }
        if let Some(limit) = planner.limit {
            parts.push(format!("limit={limit}"));
        }
        if let Some(offset) = planner.offset {
            parts.push(format!("offset={offset}"));
        }
    }

    parts.join(" ")
}

fn format_profile_duration(duration: Duration) -> String {
    if duration.as_secs() > 0 {
        format!("{:.3}s", duration.as_secs_f64())
    } else if duration.as_millis() > 0 {
        format!("{:.3}ms", duration.as_secs_f64() * 1_000.0)
    } else {
        format!("{}us", duration.as_micros())
    }
}

fn push_step_metric(
    metrics: &mut Vec<ProfileStepMetrics>,
    plan: &ExecutionPlan,
    step_index: usize,
    input_rows: Option<usize>,
    output_rows: Option<usize>,
    elapsed: Option<Duration>,
) {
    if metrics.iter().any(|metric| metric.step_index == step_index) {
        return;
    }
    if let Some(step) = plan.steps.get(step_index) {
        metrics.push(ProfileStepMetrics::new(
            step_index,
            step.kind.logical_name(),
            step.kind.access_path(),
            input_rows,
            output_rows,
            elapsed.map(|elapsed| elapsed.as_micros()),
        ));
    }
}

fn plan_step_index(
    plan: &ExecutionPlan,
    predicate: impl Fn(&PlanStepKind) -> bool,
) -> Option<usize> {
    plan.steps.iter().position(|step| predicate(&step.kind))
}

fn format_optional_usize(value: Option<usize>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn format_flag(format: DurabilityFormat) -> &'static str {
    match format {
        DurabilityFormat::Json => "--json",
        DurabilityFormat::Binary => "--bin",
    }
}

impl SessionFileFormat {
    fn from_flag(flag: &str) -> Option<Self> {
        match flag {
            "--json" => Some(Self::Json),
            "--bin" => Some(Self::Binary),
            _ => None,
        }
    }

    fn flag(self) -> &'static str {
        format_flag(self.durability_format())
    }

    fn durability_format(self) -> DurabilityFormat {
        match self {
            Self::Json => DurabilityFormat::Json,
            Self::Binary => DurabilityFormat::Binary,
        }
    }
}
