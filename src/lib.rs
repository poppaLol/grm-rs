pub mod backend;
pub mod client;
pub mod decode;
pub mod dsl;
pub mod error;
mod fsutil;
pub mod macros;
pub mod model;
pub mod repo;
pub mod runtime;

// Re-exports for convenient use
pub use backend::{
    AccessPath, BackendCapabilities, BackendIdType, BackendIdentity, CypherQuery, ExecutionPlan,
    GraphBackend, GraphPersistence, GraphTx, InMemoryBackend, IndexEntity, IndexKind,
    IndexMetadata, PlanStep, PlanStepKind, StoredNode, StoredRel, graph_query_to_cypher,
    system_index_catalog,
};
#[cfg(feature = "neo4j")]
pub use backend::{Neo4jBackend, Neo4jConfig, Neo4jTx};
pub use client::{GraphClient, GraphPersistenceAccess};
pub use decode::{DecodeFromRow, ResultShape, labels_match, node, rel};
pub use dsl::{
    CompareOp, GraphQuery, KernelValue, NodePattern, Property, PropertyFilter, Props, Query,
    QueryKind, QueryResult, QueryRow, ReturnKind, RowCell, RowSet, VarGen,
};
pub use error::{GrmError, Result};
pub use grm_rs_macros::*;
pub use model::{NodeModel, RelModel};
pub use repo::{NodeRepository, RelRepository, Repo};
pub use runtime::{
    AdminRequest, Autocommit, BatchRequest, CliSession, DEFAULT_MAX_SELECT_PATHS,
    DefineEdgeRequest, DefineNodeRequest, DurabilityFormat, DurableOperation, EdgeCreateRequest,
    EdgeDeleteRequest, EdgeFindRequest, EdgeRequest, EdgeResponse, EdgeUpdateRequest,
    ExplainRequest, ExportRequest, FieldOwner, FieldSpec, FieldValueType, FormatMigrationReport,
    ImportRequest, LoadRequest, MigrationOperator, NodeCreateRequest, NodeDeleteRequest,
    NodeFindModels, NodeFindRequest, NodeRequest, NodeResponse, NodeUpdateRequest, OperatorSource,
    OrderDirection, OrderSpec, PredicateOp, PrimitiveKind, ProfileRequest, PropertyPredicate,
    QueryRequest, QueryTerm, RuntimeBatchResponse, RuntimeDelete, RuntimeDispatchOutcome,
    RuntimeEdgeDeleteOutcome, RuntimeEdgeFindResponse, RuntimeEdgeOutcome, RuntimeField,
    RuntimeModelCount, RuntimeNodeDeleteOutcome, RuntimeNodeFindResponse,
    RuntimeNodeFindResultResponse, RuntimeNodeModel, RuntimeNodeOutcome, RuntimeOperationOutcome,
    RuntimeRelModel, RuntimeRequest, RuntimeResponse, RuntimeSchemaListResponse,
    RuntimeSchemaOrigin, RuntimeSummaryResponse, RuntimeValueType, SaveRequest, SchemaModels,
    SchemaRequest, SchemaResponse, SelectAggregate, SelectAggregateFunction, SelectArguments,
    SelectCell, SelectColumn, SelectColumnArguments, SelectColumnInfo, SelectColumnKind,
    SelectOrder, SelectOrderArguments, SelectOrderBy, SelectRequest, SelectResponse, SelectStep,
    SelectStepArguments, SessionBatchDefineEdgeParams, SessionBatchDefineNodeParams,
    SessionBatchEdgeCreateParams, SessionBatchEdgeDeleteParams, SessionBatchEdgeUpdateParams,
    SessionBatchEndpoint, SessionBatchFieldParam, SessionBatchNodeCreateParams,
    SessionBatchNodeDeleteParams, SessionBatchNodeUpdateParams, SessionBatchOp,
    SessionBatchOutcome, SessionBatchParams, SessionBatchResponse, SessionCompactSummary,
    SessionFindResult, SessionModelCatalog, SessionState, StorageCounts, StorageFormat,
    TraversalDirection, TraversalRequest, TraversalReturn, TraversalStepRequest, Workspace,
    WorkspaceCreateOptions, apply_session_batch, compare_typed_value_order, compare_typed_values,
    parse_typed_value, split_filter_key, typed_json_object, typed_value_kind, typed_value_payload,
    upgrade_storage_format, validate_value_for_kind, value_kind_requirement,
};
#[cfg(feature = "neo4j")]
pub use runtime::{
    Neo4jBatchOutcome, apply_neo4j_batch, apply_neo4j_batch_saving_schema, neo4j_edge_create,
    neo4j_edge_delete, neo4j_edge_find, neo4j_edge_update, neo4j_node_create, neo4j_node_delete,
    neo4j_node_find, neo4j_node_update, neo4j_select,
};

#[cfg(feature = "neo4j")]
pub async fn connect_neo4j_backend(config: Neo4jConfig) -> Result<Neo4jBackend> {
    Neo4jBackend::connect(config).await
}
