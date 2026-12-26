//! The in-memory engine under test, reached through the structured
//! `node.find` path of `SessionState`.
//!
//! Nothing here decides an answer. It loads the reference graph through the
//! typed API, turns a neutral query into a `NodeFindRequest`, and maps the
//! rows that come back to their `key`.

use std::collections::BTreeMap;

use grm_rs::{
    DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType,
    NodeCreateRequest, NodeFindRequest, OrderDirection, OrderSpec, PredicateOp, PrimitiveKind,
    ProfileRequest, PropertyPredicate, QueryRequest, SessionFindResult, SessionState,
    TraversalDirection, TraversalReturn, TraversalStepRequest, typed_json_object,
};
use serde_json::Value;

use crate::graph::{Field, Graph, KEY};
use crate::query::{Dir, Filter, Op, Query, Ret};
use crate::value::{Kind, Val};

/// One returned row. `from` and `to` are the endpoint keys of an edge row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub key: String,
    pub from: Option<String>,
    pub to: Option<String>,
}

pub struct Engine {
    session: SessionState,
    node_keys: BTreeMap<i64, String>,
}

pub fn engine_value(value: &Val) -> Value {
    match value {
        Val::String(text) => Value::String(text.clone()),
        Val::Int(int) => Value::from(*int),
        Val::Float(float) => Value::from(*float),
        Val::Bool(flag) => Value::Bool(*flag),
        Val::Bytes(text) => typed_json_object(PrimitiveKind::Bytes, text.clone()),
        Val::Decimal(text) => typed_json_object(PrimitiveKind::Decimal, text.clone()),
        Val::Date(text) => typed_json_object(PrimitiveKind::Date, text.clone()),
        Val::DateTime(text) => typed_json_object(PrimitiveKind::DateTime, text.clone()),
        Val::Duration(text) => typed_json_object(PrimitiveKind::Duration, text.clone()),
        Val::Uuid(text) => typed_json_object(PrimitiveKind::Uuid, text.clone()),
    }
}

pub fn field_specs(fields: &[Field]) -> Vec<FieldSpec> {
    fields
        .iter()
        .map(|field| FieldSpec {
            name: field.name.to_string(),
            value_type: match field.kind {
                Kind::String => FieldValueType::String,
                Kind::Int => FieldValueType::Int,
                Kind::Float => FieldValueType::Float,
                Kind::Bool => FieldValueType::Bool,
                Kind::Bytes => FieldValueType::Bytes,
                Kind::Decimal => FieldValueType::Decimal,
                Kind::Date => FieldValueType::Date,
                Kind::DateTime => FieldValueType::DateTime,
                Kind::Duration => FieldValueType::Duration,
                Kind::Uuid => FieldValueType::Uuid,
            },
            required: field.required,
        })
        .collect()
}

pub fn engine_props(props: &BTreeMap<&'static str, Val>) -> BTreeMap<String, Value> {
    props
        .iter()
        .map(|(name, value)| (name.to_string(), engine_value(value)))
        .collect()
}

fn predicates(filters: &[Filter]) -> Vec<PropertyPredicate> {
    filters
        .iter()
        .map(|filter| PropertyPredicate {
            field: filter.field.clone(),
            op: match filter.op {
                Op::Eq => PredicateOp::Eq,
                Op::Ne => PredicateOp::Ne,
                Op::Gt => PredicateOp::Gt,
                Op::Ge => PredicateOp::Ge,
                Op::Lt => PredicateOp::Lt,
                Op::Le => PredicateOp::Le,
                Op::Contains => PredicateOp::Contains,
            },
            value: engine_value(&filter.value),
        })
        .collect()
}

/// The structured request for a neutral query.
pub fn node_find_request(query: &Query) -> NodeFindRequest {
    NodeFindRequest {
        model: query.root.clone(),
        predicates: predicates(&query.root_filters),
        end_predicates: predicates(&query.end_filters),
        edge_predicates: predicates(&query.edge_filters),
        traversals: query
            .via
            .iter()
            .map(|step| TraversalStepRequest {
                direction: match step.dir {
                    Dir::Out => TraversalDirection::Out,
                    Dir::In => TraversalDirection::In,
                    Dir::Both => TraversalDirection::Both,
                },
                edge_model: step.link.clone(),
                end_model: step.end.clone(),
            })
            .collect(),
        order: query
            .order
            .iter()
            .map(|order| OrderSpec {
                field: order.field.clone(),
                direction: if order.desc {
                    OrderDirection::Desc
                } else {
                    OrderDirection::Asc
                },
            })
            .collect(),
        limit: query.limit,
        offset: query.offset,
        id: None,
        // A flat find has no return mode: the root is the only entity.
        return_mode: (!query.via.is_empty()).then_some(match query.ret {
            Ret::Root => TraversalReturn::Root,
            Ret::End => TraversalReturn::End,
            Ret::Edge => TraversalReturn::Edge,
        }),
    }
}

fn key_of(props: &BTreeMap<String, Value>) -> String {
    props
        .get(KEY)
        .and_then(Value::as_str)
        .expect("every node and edge of the reference graph has a key")
        .to_string()
}

impl Engine {
    /// A fresh in-memory session holding the reference graph.
    pub async fn load(graph: &Graph) -> Self {
        let mut session = SessionState::new();
        for model in &graph.node_models {
            session
                .define_node(DefineNodeRequest {
                    name: model.name.to_string(),
                    id_field: model.id_field.to_string(),
                    fields: field_specs(&model.fields),
                })
                .unwrap_or_else(|err| panic!("define {}: {err}", model.name));
        }
        for model in &graph.edge_models {
            session
                .define_edge(DefineEdgeRequest {
                    name: model.name.to_string(),
                    from_model: model.from.to_string(),
                    to_model: model.to.to_string(),
                    id_field: model.id_field.to_string(),
                    fields: field_specs(&model.fields),
                })
                .unwrap_or_else(|err| panic!("define {}: {err}", model.name));
        }

        let mut node_ids = BTreeMap::new();
        let mut node_keys = BTreeMap::new();
        for node in &graph.nodes {
            let created = session
                .node_create(NodeCreateRequest {
                    model: node.model.to_string(),
                    props: engine_props(&node.props),
                })
                .await
                .unwrap_or_else(|err| panic!("create node {}: {err}", node.key));
            node_ids.insert(node.key, created.id);
            node_keys.insert(created.id, node.key.to_string());
        }
        for edge in &graph.edges {
            session
                .edge_create(EdgeCreateRequest {
                    model: edge.model.to_string(),
                    from: node_ids[edge.from],
                    to: node_ids[edge.to],
                    props: engine_props(&edge.props),
                })
                .await
                .unwrap_or_else(|err| panic!("create edge {}: {err}", edge.key));
        }
        Self { session, node_keys }
    }

    /// Run a query. `Err` carries the engine's error text.
    pub async fn rows(&self, query: &Query) -> Result<Vec<Row>, String> {
        match self.session.node_find(node_find_request(query)).await {
            Ok(SessionFindResult::Nodes(nodes)) => Ok(nodes
                .iter()
                .map(|node| Row {
                    key: key_of(&node.props),
                    from: None,
                    to: None,
                })
                .collect()),
            Ok(SessionFindResult::Edges(edges)) => Ok(edges
                .iter()
                .map(|edge| Row {
                    key: key_of(&edge.props),
                    from: self.node_keys.get(&edge.from).cloned(),
                    to: self.node_keys.get(&edge.to).cloned(),
                })
                .collect()),
            Err(err) => Err(err.to_string()),
        }
    }

    /// Run a query and keep only the keys, in the order returned.
    pub async fn keys(&self, query: &Query) -> Result<Vec<String>, String> {
        Ok(self
            .rows(query)
            .await?
            .into_iter()
            .map(|row| row.key)
            .collect())
    }

    /// `result_rows` as `profile` reports it for the query.
    pub async fn profile_result_rows(&self, query: &Query) -> Result<u64, String> {
        let profile = self
            .session
            .profile(ProfileRequest {
                query: QueryRequest::NodeFind(node_find_request(query)),
            })
            .await
            .map_err(|err| err.to_string())?;
        profile
            .get("result_rows")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("profile has no result_rows: {profile}"))
    }
}
