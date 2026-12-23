//! The frozen layout of storage format version 0.
//!
//! These types are copies of the live types as they were stored when format
//! version 0 was frozen: the checkpoint (`PersistedSession` and
//! `BinaryPersistedSession` before this module existed) and the append log record
//! (`DurableOperation`). Field names, field order, enum variant names and serde
//! attributes are the on-disk layout. Binary checkpoints are positional bincode,
//! so reordering, adding or removing a field changes the bytes. **Do not edit
//! these types.** A new layout is a new module and a new format version.
//!
//! Loading uses the owned types, which only implement `Deserialize`. Saving uses
//! the `*Ref` view types, which only implement `Serialize` and borrow from the
//! live types, so that a checkpoint does not copy the graph.
//!
//! Every conversion destructures or matches the live type exhaustively. A new
//! live field or enum variant therefore fails to compile here until someone
//! decides how version 0 stores it, which may be "it cannot" (see the module
//! docs of `storage_layout`).

use std::collections::BTreeMap;

use serde::ser::{Error as _, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::{GraphStore, PersistedGraphStore};
use crate::{
    BackendIdType, DurableOperation, GrmError, Result, RuntimeField, RuntimeNodeModel,
    RuntimeRelModel, RuntimeSchemaOrigin, RuntimeValueType, SessionModelCatalog, StoredNode,
    StoredRel,
};

// ---------------------------------------------------------------------------
// Enums, shared by the owned and view types.

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum ValueType {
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

impl From<RuntimeValueType> for ValueType {
    fn from(value: RuntimeValueType) -> Self {
        match value {
            RuntimeValueType::String => Self::String,
            RuntimeValueType::Int => Self::Int,
            RuntimeValueType::Float => Self::Float,
            RuntimeValueType::Bool => Self::Bool,
            RuntimeValueType::Bytes => Self::Bytes,
            RuntimeValueType::Decimal => Self::Decimal,
            RuntimeValueType::Date => Self::Date,
            RuntimeValueType::DateTime => Self::DateTime,
            RuntimeValueType::Duration => Self::Duration,
            RuntimeValueType::Uuid => Self::Uuid,
        }
    }
}

impl From<ValueType> for RuntimeValueType {
    fn from(value: ValueType) -> Self {
        match value {
            ValueType::String => Self::String,
            ValueType::Int => Self::Int,
            ValueType::Float => Self::Float,
            ValueType::Bool => Self::Bool,
            ValueType::Bytes => Self::Bytes,
            ValueType::Decimal => Self::Decimal,
            ValueType::Date => Self::Date,
            ValueType::DateTime => Self::DateTime,
            ValueType::Duration => Self::Duration,
            ValueType::Uuid => Self::Uuid,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum IdType {
    Int64,
    Uuid,
}

impl From<BackendIdType> for IdType {
    fn from(value: BackendIdType) -> Self {
        match value {
            BackendIdType::Int64 => Self::Int64,
            BackendIdType::Uuid => Self::Uuid,
        }
    }
}

impl From<IdType> for BackendIdType {
    fn from(value: IdType) -> Self {
        match value {
            IdType::Int64 => Self::Int64,
            IdType::Uuid => Self::Uuid,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Origin {
    Declared,
    Inferred,
}

fn default_origin() -> Origin {
    Origin::Declared
}

impl From<&RuntimeSchemaOrigin> for Origin {
    fn from(value: &RuntimeSchemaOrigin) -> Self {
        match value {
            RuntimeSchemaOrigin::Declared => Self::Declared,
            RuntimeSchemaOrigin::Inferred => Self::Inferred,
        }
    }
}

impl From<Origin> for RuntimeSchemaOrigin {
    fn from(value: Origin) -> Self {
        match value {
            Origin::Declared => Self::Declared,
            Origin::Inferred => Self::Inferred,
        }
    }
}

// ---------------------------------------------------------------------------
// Owned types, for loading.

#[derive(Debug, Deserialize)]
pub(crate) struct Field {
    name: String,
    value_type: ValueType,
    required: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct NodeModel {
    name: String,
    label: String,
    id_field_name: String,
    id_type: IdType,
    #[serde(default = "default_origin")]
    origin: Origin,
    fields: Vec<Field>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RelModel {
    name: String,
    rel_type: String,
    from_model: String,
    to_model: String,
    id_field_name: String,
    id_type: IdType,
    #[serde(default = "default_origin")]
    origin: Origin,
    fields: Vec<Field>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Catalog {
    node_models: BTreeMap<String, NodeModel>,
    rel_models: BTreeMap<String, RelModel>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Node {
    id: i64,
    labels: Vec<String>,
    props: BTreeMap<String, Value>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Rel {
    id: i64,
    rel_type: String,
    from: i64,
    to: i64,
    props: BTreeMap<String, Value>,
}

/// The JSON checkpoint's graph (`PersistedGraphStore`).
#[derive(Debug, Deserialize)]
pub(crate) struct Graph {
    next_node_id: i64,
    next_rel_id: i64,
    nodes: BTreeMap<i64, Node>,
    rels: BTreeMap<i64, Rel>,
}

/// The JSON checkpoint (`PersistedSession`).
#[derive(Debug, Deserialize)]
pub(crate) struct Session {
    graph: Graph,
    catalog: Catalog,
}

#[derive(Debug, Deserialize)]
pub(crate) struct BinaryNode {
    id: i64,
    labels: Vec<String>,
    props: BTreeMap<String, Vec<u8>>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct BinaryRel {
    id: i64,
    rel_type: String,
    from: i64,
    to: i64,
    props: BTreeMap<String, Vec<u8>>,
}

/// The binary checkpoint's graph (`BinaryPersistedGraphStore`), whose property
/// values are each stored as JSON bytes.
#[derive(Debug, Deserialize)]
pub(crate) struct BinaryGraph {
    next_node_id: i64,
    next_rel_id: i64,
    nodes: BTreeMap<i64, BinaryNode>,
    rels: BTreeMap<i64, BinaryRel>,
}

/// The binary checkpoint (`BinaryPersistedSession`).
#[derive(Debug, Deserialize)]
pub(crate) struct BinarySession {
    graph: BinaryGraph,
    catalog: Catalog,
}

/// One append log record (`DurableOperation`).
#[derive(Debug, Deserialize)]
pub(crate) enum Operation {
    RegisterNodeModel { model: NodeModel },
    RegisterRelModel { model: RelModel },
    UpsertNode { node: Node },
    DeleteNode { id: i64 },
    UpsertRel { rel: Rel },
    DeleteRel { id: i64 },
    Batch { ops: Vec<Operation> },
}

impl From<Field> for RuntimeField {
    fn from(field: Field) -> Self {
        let Field {
            name,
            value_type,
            required,
        } = field;
        Self {
            name,
            value_type: value_type.into(),
            required,
        }
    }
}

impl From<NodeModel> for RuntimeNodeModel {
    fn from(model: NodeModel) -> Self {
        let NodeModel {
            name,
            label,
            id_field_name,
            id_type,
            origin,
            fields,
        } = model;
        Self {
            name,
            label,
            id_field_name,
            id_type: id_type.into(),
            origin: origin.into(),
            fields: fields.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<RelModel> for RuntimeRelModel {
    fn from(model: RelModel) -> Self {
        let RelModel {
            name,
            rel_type,
            from_model,
            to_model,
            id_field_name,
            id_type,
            origin,
            fields,
        } = model;
        Self {
            name,
            rel_type,
            from_model,
            to_model,
            id_field_name,
            id_type: id_type.into(),
            origin: origin.into(),
            fields: fields.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<Catalog> for SessionModelCatalog {
    fn from(catalog: Catalog) -> Self {
        let Catalog {
            node_models,
            rel_models,
        } = catalog;
        SessionModelCatalog::from_stored_models(
            node_models
                .into_iter()
                .map(|(name, model)| (name, model.into()))
                .collect(),
            rel_models
                .into_iter()
                .map(|(name, model)| (name, model.into()))
                .collect(),
        )
    }
}

impl From<Node> for StoredNode {
    fn from(node: Node) -> Self {
        let Node { id, labels, props } = node;
        Self { id, labels, props }
    }
}

impl From<Rel> for StoredRel {
    fn from(rel: Rel) -> Self {
        let Rel {
            id,
            rel_type,
            from,
            to,
            props,
        } = rel;
        Self {
            id,
            rel_type,
            from,
            to,
            props,
        }
    }
}

impl From<Operation> for DurableOperation {
    fn from(op: Operation) -> Self {
        match op {
            Operation::RegisterNodeModel { model } => Self::RegisterNodeModel {
                model: model.into(),
            },
            Operation::RegisterRelModel { model } => Self::RegisterRelModel {
                model: model.into(),
            },
            Operation::UpsertNode { node } => Self::UpsertNode { node: node.into() },
            Operation::DeleteNode { id } => Self::DeleteNode { id },
            Operation::UpsertRel { rel } => Self::UpsertRel { rel: rel.into() },
            Operation::DeleteRel { id } => Self::DeleteRel { id },
            Operation::Batch { ops } => Self::Batch {
                ops: ops.into_iter().map(Into::into).collect(),
            },
        }
    }
}

impl Session {
    pub(crate) fn from_parts(graph: Graph, catalog: Catalog) -> Self {
        Self { graph, catalog }
    }

    pub(crate) fn into_live(self) -> (GraphStore, SessionModelCatalog) {
        let Session { graph, catalog } = self;
        let Graph {
            next_node_id,
            next_rel_id,
            nodes,
            rels,
        } = graph;
        let store = GraphStore::from_persisted(PersistedGraphStore {
            next_node_id,
            next_rel_id,
            nodes: nodes.into_iter().map(|(id, n)| (id, n.into())).collect(),
            rels: rels.into_iter().map(|(id, r)| (id, r.into())).collect(),
        });
        (store, catalog.into())
    }
}

fn decode_props(props: BTreeMap<String, Vec<u8>>) -> Result<BTreeMap<String, Value>> {
    props
        .into_iter()
        .map(|(key, bytes)| {
            serde_json::from_slice(&bytes)
                .map(|value| (key, value))
                .map_err(|_| GrmError::LoadAborted("failed to decode property value"))
        })
        .collect()
}

impl BinarySession {
    pub(crate) fn into_live(self) -> Result<(GraphStore, SessionModelCatalog)> {
        let BinarySession { graph, catalog } = self;
        let BinaryGraph {
            next_node_id,
            next_rel_id,
            nodes,
            rels,
        } = graph;
        let nodes = nodes
            .into_iter()
            .map(|(key, node)| {
                let BinaryNode { id, labels, props } = node;
                let props = decode_props(props)?;
                Ok((key, StoredNode { id, labels, props }))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let rels = rels
            .into_iter()
            .map(|(key, rel)| {
                let BinaryRel {
                    id,
                    rel_type,
                    from,
                    to,
                    props,
                } = rel;
                let props = decode_props(props)?;
                Ok((
                    key,
                    StoredRel {
                        id,
                        rel_type,
                        from,
                        to,
                        props,
                    },
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let store = GraphStore::from_persisted(PersistedGraphStore {
            next_node_id,
            next_rel_id,
            nodes,
            rels,
        });
        Ok((store, catalog.into()))
    }
}

// ---------------------------------------------------------------------------
// Borrowing view types, for saving. Each serializes exactly as its owned type
// above deserializes.

#[derive(Serialize)]
pub(crate) struct FieldRef<'a> {
    name: &'a str,
    value_type: ValueType,
    required: bool,
}

impl<'a> From<&'a RuntimeField> for FieldRef<'a> {
    fn from(field: &'a RuntimeField) -> Self {
        let RuntimeField {
            name,
            value_type,
            required,
        } = field;
        Self {
            name,
            value_type: (*value_type).into(),
            required: *required,
        }
    }
}

struct FieldsRef<'a>(&'a [RuntimeField]);

impl Serialize for FieldsRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(FieldRef::from))
    }
}

#[derive(Serialize)]
pub(crate) struct NodeModelRef<'a> {
    name: &'a str,
    label: &'a str,
    id_field_name: &'a str,
    id_type: IdType,
    origin: Origin,
    fields: FieldsRef<'a>,
}

impl<'a> From<&'a RuntimeNodeModel> for NodeModelRef<'a> {
    fn from(model: &'a RuntimeNodeModel) -> Self {
        let RuntimeNodeModel {
            name,
            label,
            id_field_name,
            id_type,
            origin,
            fields,
        } = model;
        Self {
            name,
            label,
            id_field_name,
            id_type: (*id_type).into(),
            origin: origin.into(),
            fields: FieldsRef(fields),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct RelModelRef<'a> {
    name: &'a str,
    rel_type: &'a str,
    from_model: &'a str,
    to_model: &'a str,
    id_field_name: &'a str,
    id_type: IdType,
    origin: Origin,
    fields: FieldsRef<'a>,
}

impl<'a> From<&'a RuntimeRelModel> for RelModelRef<'a> {
    fn from(model: &'a RuntimeRelModel) -> Self {
        let RuntimeRelModel {
            name,
            rel_type,
            from_model,
            to_model,
            id_field_name,
            id_type,
            origin,
            fields,
        } = model;
        Self {
            name,
            rel_type,
            from_model,
            to_model,
            id_field_name,
            id_type: (*id_type).into(),
            origin: origin.into(),
            fields: FieldsRef(fields),
        }
    }
}

struct NodeModelsRef<'a>(&'a BTreeMap<String, RuntimeNodeModel>);

impl Serialize for NodeModelsRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(
            self.0
                .iter()
                .map(|(name, model)| (name, NodeModelRef::from(model))),
        )
    }
}

struct RelModelsRef<'a>(&'a BTreeMap<String, RuntimeRelModel>);

impl Serialize for RelModelsRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(
            self.0
                .iter()
                .map(|(name, model)| (name, RelModelRef::from(model))),
        )
    }
}

#[derive(Serialize)]
pub(crate) struct CatalogRef<'a> {
    node_models: NodeModelsRef<'a>,
    rel_models: RelModelsRef<'a>,
}

impl<'a> From<&'a SessionModelCatalog> for CatalogRef<'a> {
    fn from(catalog: &'a SessionModelCatalog) -> Self {
        let (node_models, rel_models) = catalog.stored_models();
        Self {
            node_models: NodeModelsRef(node_models),
            rel_models: RelModelsRef(rel_models),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct NodeRef<'a> {
    id: i64,
    labels: &'a [String],
    props: &'a BTreeMap<String, Value>,
}

impl<'a> From<&'a StoredNode> for NodeRef<'a> {
    fn from(node: &'a StoredNode) -> Self {
        let StoredNode { id, labels, props } = node;
        Self {
            id: *id,
            labels,
            props,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct RelRef<'a> {
    id: i64,
    rel_type: &'a str,
    from: i64,
    to: i64,
    props: &'a BTreeMap<String, Value>,
}

impl<'a> From<&'a StoredRel> for RelRef<'a> {
    fn from(rel: &'a StoredRel) -> Self {
        let StoredRel {
            id,
            rel_type,
            from,
            to,
            props,
        } = rel;
        Self {
            id: *id,
            rel_type,
            from: *from,
            to: *to,
            props,
        }
    }
}

struct NodesRef<'a>(&'a BTreeMap<i64, StoredNode>);

impl Serialize for NodesRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(id, node)| (id, NodeRef::from(node))))
    }
}

struct RelsRef<'a>(&'a BTreeMap<i64, StoredRel>);

impl Serialize for RelsRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(id, rel)| (id, RelRef::from(rel))))
    }
}

#[derive(Serialize)]
struct GraphRef<'a> {
    next_node_id: i64,
    next_rel_id: i64,
    nodes: NodesRef<'a>,
    rels: RelsRef<'a>,
}

/// A view of a JSON checkpoint.
#[derive(Serialize)]
pub(crate) struct SessionRef<'a> {
    graph: GraphRef<'a>,
    catalog: CatalogRef<'a>,
}

impl<'a> SessionRef<'a> {
    pub(crate) fn new(store: &'a GraphStore, catalog: &'a SessionModelCatalog) -> Self {
        Self {
            graph: GraphRef {
                next_node_id: store.next_node_id,
                next_rel_id: store.next_rel_id,
                nodes: NodesRef(&store.nodes),
                rels: RelsRef(&store.rels),
            },
            catalog: catalog.into(),
        }
    }
}

/// A property value as the binary checkpoint stores it: its JSON bytes,
/// serialized as a sequence of `u8` like the `Vec<u8>` it was.
struct EncodedValue<'a>(&'a Value);

impl Serialize for EncodedValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let bytes = serde_json::to_vec(self.0).map_err(S::Error::custom)?;
        bytes.serialize(serializer)
    }
}

struct EncodedProps<'a>(&'a BTreeMap<String, Value>);

impl Serialize for EncodedProps<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(key, value)| (key, EncodedValue(value))))
    }
}

#[derive(Serialize)]
struct BinaryNodeRef<'a> {
    id: i64,
    labels: &'a [String],
    props: EncodedProps<'a>,
}

#[derive(Serialize)]
struct BinaryRelRef<'a> {
    id: i64,
    rel_type: &'a str,
    from: i64,
    to: i64,
    props: EncodedProps<'a>,
}

struct BinaryNodesRef<'a>(&'a BTreeMap<i64, StoredNode>);

impl Serialize for BinaryNodesRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(key, node)| {
            let StoredNode { id, labels, props } = node;
            (
                key,
                BinaryNodeRef {
                    id: *id,
                    labels,
                    props: EncodedProps(props),
                },
            )
        }))
    }
}

struct BinaryRelsRef<'a>(&'a BTreeMap<i64, StoredRel>);

impl Serialize for BinaryRelsRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(key, rel)| {
            let StoredRel {
                id,
                rel_type,
                from,
                to,
                props,
            } = rel;
            (
                key,
                BinaryRelRef {
                    id: *id,
                    rel_type,
                    from: *from,
                    to: *to,
                    props: EncodedProps(props),
                },
            )
        }))
    }
}

#[derive(Serialize)]
struct BinaryGraphRef<'a> {
    next_node_id: i64,
    next_rel_id: i64,
    nodes: BinaryNodesRef<'a>,
    rels: BinaryRelsRef<'a>,
}

/// A view of a binary checkpoint.
#[derive(Serialize)]
pub(crate) struct BinarySessionRef<'a> {
    graph: BinaryGraphRef<'a>,
    catalog: CatalogRef<'a>,
}

impl<'a> BinarySessionRef<'a> {
    pub(crate) fn new(store: &'a GraphStore, catalog: &'a SessionModelCatalog) -> Self {
        Self {
            graph: BinaryGraphRef {
                next_node_id: store.next_node_id,
                next_rel_id: store.next_rel_id,
                nodes: BinaryNodesRef(&store.nodes),
                rels: BinaryRelsRef(&store.rels),
            },
            catalog: catalog.into(),
        }
    }
}

pub(crate) struct OperationsRef<'a>(&'a [DurableOperation]);

impl Serialize for OperationsRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(OperationRef::from))
    }
}

/// A view of one append log record.
#[derive(Serialize)]
pub(crate) enum OperationRef<'a> {
    RegisterNodeModel { model: NodeModelRef<'a> },
    RegisterRelModel { model: RelModelRef<'a> },
    UpsertNode { node: NodeRef<'a> },
    DeleteNode { id: i64 },
    UpsertRel { rel: RelRef<'a> },
    DeleteRel { id: i64 },
    Batch { ops: OperationsRef<'a> },
}

impl<'a> From<&'a DurableOperation> for OperationRef<'a> {
    fn from(op: &'a DurableOperation) -> Self {
        match op {
            DurableOperation::RegisterNodeModel { model } => Self::RegisterNodeModel {
                model: model.into(),
            },
            DurableOperation::RegisterRelModel { model } => Self::RegisterRelModel {
                model: model.into(),
            },
            DurableOperation::UpsertNode { node } => Self::UpsertNode { node: node.into() },
            DurableOperation::DeleteNode { id } => Self::DeleteNode { id: *id },
            DurableOperation::UpsertRel { rel } => Self::UpsertRel { rel: rel.into() },
            DurableOperation::DeleteRel { id } => Self::DeleteRel { id: *id },
            DurableOperation::Batch { ops } => Self::Batch {
                ops: OperationsRef(ops),
            },
        }
    }
}
