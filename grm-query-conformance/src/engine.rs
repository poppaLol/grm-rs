//! The in-memory engine under test, reached through the structured
//! `node.find` path of `SessionState`.
//!
//! Nothing here decides an answer. It loads the reference graph through the
//! typed API, turns a neutral query into a `NodeFindRequest` or a
//! `SelectRequest`, and maps what comes back to a backend-neutral form: a
//! record to its `key`, an id to the `key` of the record it identifies, a
//! value to its typed form.

use std::collections::{BTreeMap, BTreeSet};

use grm_rs::{
    DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType,
    NodeCreateRequest, NodeFindRequest, OrderDirection, OrderSpec, PredicateOp, PrimitiveKind,
    ProfileRequest, PropertyPredicate, QueryRequest, SelectAggregate, SelectAggregateFunction,
    SelectCell, SelectColumn, SelectOrderBy, SelectRequest, SelectResponse, SessionFindResult,
    SessionState, TraversalDirection, TraversalReturn, TraversalStepRequest, typed_json_object,
};
use serde_json::Value;

use crate::graph::{Field, Graph, KEY};
use crate::query::{Dir, Filter, Op, Query, Ret};
use crate::select::compare::Returned;
use crate::select::query::{AggregateFn, Cell, OrderBy, SelectQuery};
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
    graph: Graph,
    node_keys: BTreeMap<i64, String>,
    edge_keys: BTreeMap<i64, String>,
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

/// The typed select request for a neutral select.
pub fn select_request(query: &SelectQuery) -> SelectRequest {
    SelectRequest {
        model: query.root.clone(),
        alias: query.root_alias.clone(),
        id: None,
        predicates: predicates(&query.root_filters),
        steps: query
            .steps
            .iter()
            .map(|step| grm_rs::SelectStep {
                direction: match step.dir {
                    Dir::Out => TraversalDirection::Out,
                    Dir::In => TraversalDirection::In,
                    Dir::Both => TraversalDirection::Both,
                },
                edge_model: step.link.clone(),
                end_model: step.end.clone(),
                edge_alias: step.edge_alias.clone(),
                end_alias: step.end_alias.clone(),
                edge_predicates: predicates(&step.edge_filters),
                end_predicates: predicates(&step.end_filters),
            })
            .collect(),
        columns: query
            .columns
            .iter()
            .map(|column| SelectColumn {
                var: column.var.clone(),
                field: column.field.clone(),
                name: column.name.clone(),
            })
            .collect(),
        order: query
            .order
            .iter()
            .map(|term| grm_rs::SelectOrder {
                by: match &term.by {
                    OrderBy::Column(name) => SelectOrderBy::Column(name.clone()),
                    OrderBy::Field { var, field } => SelectOrderBy::Field {
                        var: var.clone(),
                        field: field.clone(),
                    },
                },
                direction: if term.desc {
                    OrderDirection::Desc
                } else {
                    OrderDirection::Asc
                },
            })
            .collect(),
        distinct: query.distinct,
        limit: query.limit,
        offset: query.offset,
        aggregates: query
            .aggregates
            .iter()
            .map(|aggregate| SelectAggregate {
                function: match aggregate.function {
                    AggregateFn::Count => SelectAggregateFunction::Count,
                    AggregateFn::CountDistinct => SelectAggregateFunction::CountDistinct,
                    AggregateFn::Sum => SelectAggregateFunction::Sum,
                    AggregateFn::Min => SelectAggregateFunction::Min,
                    AggregateFn::Max => SelectAggregateFunction::Max,
                    AggregateFn::Avg => SelectAggregateFunction::Avg,
                },
                var: aggregate.var.clone(),
                field: aggregate.field.clone(),
                name: aggregate.name.clone(),
            })
            .collect(),
    }
}

/// A value cell in the neutral typed form. The JSON says which kind it is:
/// a string, a boolean, a whole or a fractional number, or a tagged object.
pub fn neutral_value(value: &Value) -> Result<Val, String> {
    let unreadable = || format!("{value} is not a typed value");
    Ok(match value {
        Value::String(text) => Val::String(text.clone()),
        Value::Bool(flag) => Val::Bool(*flag),
        Value::Number(number) if number.is_f64() => {
            Val::Float(number.as_f64().ok_or_else(unreadable)?)
        }
        Value::Number(number) => Val::Int(number.as_i64().ok_or_else(unreadable)?),
        Value::Object(_) => {
            let payload = grm_rs::typed_value_payload(value)
                .ok_or_else(unreadable)?
                .to_string();
            match grm_rs::typed_value_kind(value).ok_or_else(unreadable)? {
                "bytes" => Val::Bytes(payload),
                "decimal" => Val::Decimal(payload),
                "date" => Val::Date(payload),
                "datetime" => Val::DateTime(payload),
                "duration" => Val::Duration(payload),
                "uuid" => Val::Uuid(payload),
                _ => return Err(unreadable()),
            }
        }
        Value::Null | Value::Array(_) => return Err(unreadable()),
    })
}

/// Whose id an id column holds.
#[derive(Clone, Copy)]
enum IdOf {
    Node,
    Edge,
}

/// For each column of a select, whether it holds ids and of what. A backend
/// id means nothing outside its backend, so an id cell is compared as the
/// `key` of the record it identifies; this says which map to look it up in.
///
/// It reads only names: a column holds an id when its field is not a
/// declared field of the position's model and is `id`, the model's id field,
/// or `from` or `to`. A query the engine refuses never gets this far.
fn id_columns(graph: &Graph, query: &SelectQuery) -> Vec<Option<IdOf>> {
    // Each name of each position, with whether it is an edge and its model.
    let mut names: Vec<(String, bool, String)> =
        vec![("root".to_string(), false, query.root.clone())];
    if let Some(alias) = &query.root_alias {
        names.push((alias.clone(), false, query.root.clone()));
    }
    let mut current = query.root.clone();
    for (index, step) in query.steps.iter().enumerate() {
        let link = step.link.clone().or_else(|| {
            graph
                .edge_models
                .iter()
                .find(|link| {
                    (link.from == current && link.to == step.end)
                        || (link.to == current && link.from == step.end)
                })
                .map(|link| link.name.to_string())
        });
        let last = index + 1 == query.steps.len();
        let mut edge_names = vec![Some(format!("edge{}", index + 1)), step.edge_alias.clone()];
        let mut end_names = vec![Some(format!("end{}", index + 1)), step.end_alias.clone()];
        if last {
            edge_names.push(Some("edge".to_string()));
            end_names.push(Some("end".to_string()));
        }
        for name in edge_names.into_iter().flatten() {
            names.push((name, true, link.clone().unwrap_or_default()));
        }
        for name in end_names.into_iter().flatten() {
            names.push((name, false, step.end.clone()));
        }
        current = step.end.clone();
    }

    // The cells that hold ids: a column over an id, and the least or the
    // greatest id of a group. A count of ids is a plain number.
    let columns = query
        .columns
        .iter()
        .map(|column| (Some(column.var.as_str()), column.field.as_deref()));
    let aggregates = query.aggregates.iter().map(|aggregate| {
        if matches!(aggregate.function, AggregateFn::Min | AggregateFn::Max) {
            (aggregate.var.as_deref(), aggregate.field.as_deref())
        } else {
            (None, None)
        }
    });
    columns
        .chain(aggregates)
        .map(|(var, field)| {
            let field = field?;
            let var = var?;
            let (_, is_edge, model) = names.iter().find(|(name, _, _)| name == var)?;
            let (declared, id_field) = if *is_edge {
                let model = graph.edge_model(model)?;
                (&model.fields, model.id_field)
            } else {
                let model = graph.node_model(model)?;
                (&model.fields, model.id_field)
            };
            if declared.iter().any(|known| known.name == field) {
                return None;
            }
            match field {
                "from" | "to" if *is_edge => Some(IdOf::Node),
                _ if field == "id" || field == id_field => {
                    Some(if *is_edge { IdOf::Edge } else { IdOf::Node })
                }
                _ => None,
            }
        })
        .collect()
}

fn key_of(props: &BTreeMap<String, Value>) -> String {
    props
        .get(KEY)
        .and_then(Value::as_str)
        .expect("every node and edge of the reference graph has a key")
        .to_string()
}

/// A select's response in the neutral form: a record as its `key`, an id as
/// the `key` of the record it identifies, a value in its typed form.
///
/// `node_keys` and `edge_keys` map the backend's ids to keys. They belong to
/// whoever loaded the graph: the engine here, or a surface's own harness.
pub fn returned_rows(
    graph: &Graph,
    query: &SelectQuery,
    response: SelectResponse,
    node_keys: &BTreeMap<i64, String>,
    edge_keys: &BTreeMap<i64, String>,
) -> Result<Returned, String> {
    let ids = id_columns(graph, query);
    let rows = response
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .enumerate()
                .map(|(index, cell)| match cell {
                    SelectCell::Node(node) => Ok(Cell::Node(key_of(&node.props))),
                    SelectCell::Edge(edge) => Ok(Cell::Edge(key_of(&edge.props))),
                    SelectCell::Null => Ok(Cell::Null),
                    SelectCell::Value(value) => match ids.get(index).copied().flatten() {
                        None => neutral_value(value).map(Cell::Value),
                        Some(kind) => {
                            let keys = match kind {
                                IdOf::Node => node_keys,
                                IdOf::Edge => edge_keys,
                            };
                            value
                                .as_i64()
                                .and_then(|id| keys.get(&id))
                                .map(|key| Cell::Id(key.clone()))
                                .ok_or_else(|| format!("{value} is not a known id"))
                        }
                    },
                })
                .collect::<Result<Vec<_>, String>>()
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Returned {
        columns: response
            .columns
            .into_iter()
            .map(|column| column.name)
            .collect(),
        rows,
    })
}

/// A select's rows as a surface's JSON gives them, in the neutral form.
///
/// `columns` are the column names the surface reported and `rows` its rows,
/// each a list of cells in column order. A cell is what
/// `grm_rs::SelectResponse::to_plain_json` writes: `null`, a typed value as
/// it stands inside a record, or for a whole node or edge an object with its
/// `props`. Which of those a column holds is read from the query, as the id
/// columns are.
pub fn returned_json_rows(
    graph: &Graph,
    query: &SelectQuery,
    columns: Vec<String>,
    rows: &[Vec<Value>],
    node_keys: &BTreeMap<i64, String>,
    edge_keys: &BTreeMap<i64, String>,
) -> Result<Returned, String> {
    let ids = id_columns(graph, query);
    let record_key = |cell: &Value| {
        cell.pointer("/props/key")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("a record cell has no key: {cell}"))
    };
    let rows = rows
        .iter()
        .map(|row| {
            row.iter()
                .enumerate()
                .map(|(index, cell)| {
                    if cell.is_null() {
                        return Ok(Cell::Null);
                    }
                    let whole_record = query
                        .columns
                        .get(index)
                        .is_some_and(|column| column.field.is_none());
                    if whole_record {
                        return match cell.get("kind").and_then(Value::as_str) {
                            Some("node") => record_key(cell).map(Cell::Node),
                            Some("edge") => record_key(cell).map(Cell::Edge),
                            _ => Err(format!("{cell} is not a node or an edge")),
                        };
                    }
                    match ids.get(index).copied().flatten() {
                        None => neutral_value(cell).map(Cell::Value),
                        Some(kind) => {
                            let keys = match kind {
                                IdOf::Node => node_keys,
                                IdOf::Edge => edge_keys,
                            };
                            cell.as_i64()
                                .and_then(|id| keys.get(&id))
                                .map(|key| Cell::Id(key.clone()))
                                .ok_or_else(|| format!("{cell} is not a known id"))
                        }
                    }
                })
                .collect::<Result<Vec<_>, String>>()
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Returned { columns, rows })
}

/// A select's answer as `grm_rs::SelectResponse::to_plain_json` writes it
/// (`columns`, each with a `name`, and `rows`), in the neutral form.
pub fn returned_plain_json(
    graph: &Graph,
    query: &SelectQuery,
    result: &Value,
    node_keys: &BTreeMap<i64, String>,
    edge_keys: &BTreeMap<i64, String>,
) -> Result<Returned, String> {
    let list = |name: &str| {
        result
            .get(name)
            .and_then(Value::as_array)
            .ok_or_else(|| format!("'{name}' is not a list: {result}"))
    };
    let columns = list("columns")?
        .iter()
        .map(|column| {
            column
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| format!("a column has no name: {column}"))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let rows = list("rows")?
        .iter()
        .map(|row| {
            row.as_array()
                .cloned()
                .ok_or_else(|| format!("a row is not a list: {row}"))
        })
        .collect::<Result<Vec<_>, String>>()?;
    returned_json_rows(graph, query, columns, &rows, node_keys, edge_keys)
}

/// A select's rows as JSON objects from column name to cell, which is how
/// the CLI prints them as `jsonl`, in the neutral form. An object has no
/// column order, so the columns are taken to be the query's when every row
/// holds exactly those names, and are the names the rows do hold otherwise,
/// which the judge then reports as the wrong columns.
pub fn returned_json_objects(
    graph: &Graph,
    query: &SelectQuery,
    objects: &[Value],
    node_keys: &BTreeMap<i64, String>,
    edge_keys: &BTreeMap<i64, String>,
) -> Result<Returned, String> {
    let names = query
        .columns
        .iter()
        .map(|column| column.output_name())
        .collect::<Vec<_>>();
    let mut rows = Vec::with_capacity(objects.len());
    for object in objects {
        let object = object
            .as_object()
            .ok_or_else(|| format!("a row is not an object: {object}"))?;
        let held = object.keys().cloned().collect::<BTreeSet<_>>();
        if held != names.iter().cloned().collect::<BTreeSet<_>>() || held.len() != names.len() {
            return Ok(Returned {
                columns: held.into_iter().collect(),
                rows: Vec::new(),
            });
        }
        rows.push(names.iter().map(|name| object[name].clone()).collect());
    }
    returned_json_rows(graph, query, names, &rows, node_keys, edge_keys)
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
        let mut edge_keys = BTreeMap::new();
        for edge in &graph.edges {
            let created = session
                .edge_create(EdgeCreateRequest {
                    model: edge.model.to_string(),
                    from: node_ids[edge.from],
                    to: node_ids[edge.to],
                    props: engine_props(&edge.props),
                })
                .await
                .unwrap_or_else(|err| panic!("create edge {}: {err}", edge.key));
            edge_keys.insert(created.id, edge.key.to_string());
        }
        Self {
            session,
            graph: graph.clone(),
            node_keys,
            edge_keys,
        }
    }

    /// Run a select. `Err` carries the engine's error text.
    pub async fn select(&self, query: &SelectQuery) -> Result<Returned, String> {
        let response = self
            .session
            .select(select_request(query))
            .await
            .map_err(|err| err.to_string())?;
        returned_rows(
            &self.graph,
            query,
            response,
            &self.node_keys,
            &self.edge_keys,
        )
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
