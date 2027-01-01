//! What the surfaces share for `select`: the command text a person types,
//! read into the typed request, and the plain JSON a result is shown as.
//!
//! A select is a typed request ([`SelectRequest`]) and that is what runs, in
//! a local session and on the service alike. The command text here is a way
//! of writing one at a prompt, in the position `node.find` command text has:
//! it is parsed where it is typed, its values are typed against the schema
//! ([`SelectRequest::type_text_filters`]), and only the typed request goes
//! any further. No surface sends this text to the service.
//!
//! # Command text
//!
//! ```text
//! select [<alias>=]<RootModel>
//!        [via=<out|in|both>:[<alias>=]<LinkName|*>:[<alias>=]<EndModel> ...]
//!        [[<position>.]<field><op><value> ...]
//!        return=[<name>=]<position>[.<field>][,...]
//!        [order=<column>|<position>.<field>:asc|desc[,...]]
//!        [distinct=true|false] [id=<root id>] [limit=<n>] [offset=<n>]
//! ```
//!
//! - A position is named as the typed request names it: `root`, `edge1`,
//!   `end1`, ..., `edge` and `end` for the last step, or an alias written
//!   before a model as `<alias>=<Model>`.
//! - A filter with no position is a filter on the root, as in `node.find`.
//!   `<op>` is one of `=`, `!=`, `>`, `>=`, `<`, `<=`, `~`.
//! - `return=` lists the columns: a whole node or edge (`p`), or one field of
//!   it (`p.name`), optionally named (`project=p.name`). It may be repeated.
//! - An `order` term that is the name of a column orders by that column;
//!   otherwise `<position>.<field>` orders by a field of that position,
//!   returned or not.
//!
//! For example, the name of each project a session worked on with the
//! minutes on the link, most minutes first:
//!
//! ```text
//! select WorkSession via=out:w=SESSION_WORKED_ON_PROJECT:p=Project return=p.name,minutes=w.minutes order=minutes:desc
//! ```
//!
//! A column name that holds `,` or `=`, and an order term that holds `:` or
//! `,`, cannot be written as command text. The typed request can say them.
//!
//! # Structured arguments
//!
//! A surface that takes structured input and not command text (the MCP
//! tool, the Python bindings, the Flight Deck gateway) takes a select as
//! [`SelectArguments`]: the typed request with its filters written as the
//! filter maps those surfaces already use for a find, `{"minutes>=": 30}`.
//!
//! ```json
//! {
//!   "model": "WorkSession",
//!   "steps": [
//!     {"dir": "out", "link": "SESSION_WORKED_ON_PROJECT", "model": "Project",
//!      "edge_alias": "w", "end_alias": "p", "edge_filters": {"minutes>=": 30}}
//!   ],
//!   "columns": [{"var": "p", "field": "name"},
//!               {"var": "w", "field": "minutes", "name": "minutes"}],
//!   "order": [{"column": "minutes", "direction": "desc"}]
//! }
//! ```

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::ops::{
    OrderDirection, PropertyPredicate, parse_i64_value, parse_usize_value,
    traversal_step_from_parts,
};
use super::parser::QueryTerm;
use super::select::{
    SelectCell, SelectColumn, SelectColumnInfo, SelectColumnKind, SelectOrder, SelectRequest,
    SelectResponse, SelectStep,
};
use super::value_typing::split_filter_key;
use crate::{GrmError, Result};

const ROOT_USAGE: &str = "select needs a root model: select [<alias>=]<RootModel> ...";
const VIA_USAGE: &str =
    "via must use via=<out|in|both>:[<alias>=]<LinkName|*>:[<alias>=]<EndModel>";
const RETURN_USAGE: &str = "return must use return=[<name>=]<position>[.<field>][,...]";
const ORDER_USAGE: &str = "order must use order=<column>|<position>.<field>:asc|desc[,<column>|<position>.<field>:asc|desc ...]";

/// `<alias>=<Name>` as its alias and name, or a bare name.
fn split_alias(raw: &str) -> (Option<String>, &str) {
    match raw.split_once('=') {
        Some((alias, name)) => (Some(alias.to_string()), name),
        None => (None, raw),
    }
}

/// The names the positions of a select go by, in the order an error lists
/// them: the default names, then the aliases.
struct PositionNames {
    listed: Vec<String>,
    position: BTreeMap<String, usize>,
    /// How many of `listed` are default names. They come first.
    defaults: usize,
}

impl PositionNames {
    fn of(request: &SelectRequest) -> Result<Self> {
        let mut names = Self {
            listed: Vec::new(),
            position: BTreeMap::new(),
            defaults: 0,
        };
        names.define("root".to_string(), 0);
        for index in 0..request.steps.len() {
            names.define(format!("edge{}", index + 1), 1 + 2 * index);
            names.define(format!("end{}", index + 1), 2 + 2 * index);
        }
        if let Some(last) = request.steps.len().checked_sub(1) {
            names.define("edge".to_string(), 1 + 2 * last);
            names.define("end".to_string(), 2 + 2 * last);
        }
        names.defaults = names.listed.len();
        names.define_alias(&request.alias, 0)?;
        for (index, step) in request.steps.iter().enumerate() {
            names.define_alias(&step.edge_alias, 1 + 2 * index)?;
            names.define_alias(&step.end_alias, 2 + 2 * index)?;
        }
        Ok(names)
    }

    fn define(&mut self, name: String, position: usize) {
        self.listed.push(name.clone());
        self.position.insert(name, position);
    }

    /// Two positions with one alias are refused here, in the engine's words,
    /// because a filter could mean either. An alias that is also a default
    /// name keeps the default meaning here and is left for the engine to
    /// refuse; it says why.
    fn define_alias(&mut self, alias: &Option<String>, position: usize) -> Result<()> {
        let Some(alias) = alias else {
            return Ok(());
        };
        if !self.position.contains_key(alias) {
            self.define(alias.clone(), position);
        } else if !self.listed[..self.defaults].contains(alias) {
            return Err(GrmError::Constraint(format!(
                "duplicate alias '{alias}': each position of a select needs its own name"
            )));
        }
        Ok(())
    }

    fn resolve(&self, name: &str, filter: &str) -> Result<usize> {
        self.position.get(name).copied().ok_or_else(|| {
            GrmError::Constraint(format!(
                "unknown name '{name}' in filter '{filter}'; this select defines: {}",
                self.listed.join(", ")
            ))
        })
    }
}

fn parse_columns(raw: &str, columns: &mut Vec<SelectColumn>) -> Result<()> {
    for segment in raw.split(',') {
        let (name, written) = split_alias(segment);
        let (var, field) = match written.split_once('.') {
            Some((var, field)) => (var, Some(field)),
            None => (written, None),
        };
        if var.is_empty() || field.is_some_and(str::is_empty) || name.as_deref() == Some("") {
            return Err(GrmError::Constraint(RETURN_USAGE.into()));
        }
        let column = match field {
            Some(field) => SelectColumn::field(var, field),
            None => SelectColumn::var(var),
        };
        columns.push(match name {
            Some(name) => column.named(name),
            None => column,
        });
    }
    Ok(())
}

fn parse_order(raw: &str, columns: &[SelectColumn]) -> Result<Vec<SelectOrder>> {
    let mut order = Vec::new();
    for segment in raw.split(',') {
        let Some((term, direction)) = segment.split_once(':') else {
            return Err(GrmError::Constraint(ORDER_USAGE.into()));
        };
        if term.is_empty() {
            return Err(GrmError::Constraint(ORDER_USAGE.into()));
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
        let is_column = columns.iter().any(|column| column.output_name() == term);
        order.push(match term.split_once('.') {
            Some((var, field)) if !is_column && !var.is_empty() && !field.is_empty() => {
                SelectOrder::field(var, field, direction)
            }
            _ => SelectOrder::column(term, direction),
        });
    }
    Ok(order)
}

impl SelectRequest {
    /// The typed request a `select` command line writes. `root` is the
    /// command's first argument, `[<alias>=]<RootModel>`, and `terms` are the
    /// rest. The grammar is on the [module](self).
    ///
    /// Filter values are left as the text that was typed; type them with
    /// [`SelectRequest::type_text_filters`] before the request is run, since
    /// a select accepts typed values only. A `format=` term says how the
    /// result is printed and is no part of the request.
    pub fn from_command_terms(
        root: &str,
        terms: impl IntoIterator<Item = QueryTerm>,
    ) -> Result<Self> {
        let (alias, model) = split_alias(root);
        if model.is_empty() || alias.as_deref() == Some("") {
            return Err(GrmError::Constraint(ROOT_USAGE.into()));
        }
        let mut request = Self {
            model: model.to_string(),
            alias,
            ..Default::default()
        };

        let mut filters = Vec::new();
        let mut order = Vec::new();
        for term in terms {
            match term.key.as_str() {
                "format" => {}
                "limit" => request.limit = Some(parse_usize_value(&term.value, "limit")?),
                "offset" => request.offset = Some(parse_usize_value(&term.value, "offset")?),
                "id" => request.id = Some(parse_i64_value(&term.value, "id")?),
                "distinct" => {
                    request.distinct = match term.value.as_str() {
                        "true" => true,
                        "false" => false,
                        _ => {
                            return Err(GrmError::Constraint(
                                "distinct must be true or false".into(),
                            ));
                        }
                    }
                }
                "via" => {
                    let parts = term.value.split(':').collect::<Vec<_>>();
                    let [direction, link, end] = parts[..] else {
                        return Err(GrmError::Constraint(VIA_USAGE.into()));
                    };
                    let (edge_alias, link) = split_alias(link);
                    let (end_alias, end) = split_alias(end);
                    if edge_alias.as_deref() == Some("") || end_alias.as_deref() == Some("") {
                        return Err(GrmError::Constraint(VIA_USAGE.into()));
                    }
                    let step = traversal_step_from_parts(direction, link, end)?;
                    request.steps.push(SelectStep {
                        direction: step.direction,
                        edge_model: step.edge_model,
                        end_model: step.end_model,
                        edge_alias,
                        end_alias,
                        edge_predicates: Vec::new(),
                        end_predicates: Vec::new(),
                    });
                }
                "return" => parse_columns(&term.value, &mut request.columns)?,
                "order" => order.push(term.value),
                _ => filters.push(term),
            }
        }

        // An order term may name a column, so the order is read once every
        // `return=` has been.
        for raw in order {
            request.order.extend(parse_order(&raw, &request.columns)?);
        }

        // A filter may name any position, so the filters are placed once
        // every `via=` has been read.
        let names = PositionNames::of(&request)?;
        for term in filters {
            let (path, op) = split_filter_key(&term.key);
            let (position, field) = match path.split_once('.') {
                Some((name, field)) => (names.resolve(name, path)?, field),
                None => (0, path),
            };
            if field.is_empty() {
                return Err(GrmError::Constraint(format!(
                    "filter '{path}' names no field"
                )));
            }
            if position == 0 && path == "id" {
                return Err(GrmError::Constraint(
                    "backend id filter 'id' only supports '='".into(),
                ));
            }
            let predicate = PropertyPredicate {
                field: field.to_string(),
                op,
                value: Value::String(term.value),
            };
            match position {
                0 => request.predicates.push(predicate),
                position if position % 2 == 1 => request.steps[(position - 1) / 2]
                    .edge_predicates
                    .push(predicate),
                position => request.steps[(position - 2) / 2]
                    .end_predicates
                    .push(predicate),
            }
        }

        Ok(request)
    }
}

/// A select as a structured surface takes it. See the [module](self).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectArguments {
    /// The root node model.
    pub model: String,
    /// An alias for the root, beside its default name `root`.
    #[serde(default)]
    pub alias: Option<String>,
    /// Match only the root with this id.
    #[serde(default)]
    pub id: Option<i64>,
    /// Filters on the root, keyed by field and operator suffix: `name`,
    /// `age>=`, `title~`. All must hold.
    #[serde(default)]
    pub filters: BTreeMap<String, Value>,
    /// The traversal steps, in order.
    #[serde(default)]
    pub steps: Vec<SelectStepArguments>,
    /// The columns of each row, in order. At least one.
    #[serde(default)]
    pub columns: Vec<SelectColumnArguments>,
    /// How the rows are ordered. Earlier terms decide first.
    #[serde(default)]
    pub order: Vec<SelectOrderArguments>,
    /// Drop repeated rows, keeping the first.
    #[serde(default)]
    pub distinct: bool,
    /// Return at most this many rows, counted after `offset`.
    #[serde(default)]
    pub limit: Option<u64>,
    /// Skip this many rows.
    #[serde(default)]
    pub offset: Option<u64>,
}

/// One step of a select as a structured surface takes it. The keys `dir`,
/// `link` and `model` are the ones a find's `via` step uses.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectStepArguments {
    /// `out`, `in` or `both`.
    pub dir: String,
    /// The link to follow. Left out, or `*`, means the one link that joins
    /// the two models in this direction.
    #[serde(default)]
    pub link: Option<String>,
    /// The node model at the end of the step.
    pub model: String,
    /// An alias for this step's edge.
    #[serde(default)]
    pub edge_alias: Option<String>,
    /// An alias for the node at the end of this step.
    #[serde(default)]
    pub end_alias: Option<String>,
    /// Filters on this step's edge, keyed as `filters` is.
    #[serde(default)]
    pub edge_filters: BTreeMap<String, Value>,
    /// Filters on the node at the end of this step, keyed as `filters` is.
    #[serde(default)]
    pub end_filters: BTreeMap<String, Value>,
}

/// One column as a structured surface takes it: the whole node or edge at
/// the position `var`, or one `field` of it, with an optional `name` for the
/// column in the result.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectColumnArguments {
    pub var: String,
    #[serde(default)]
    pub field: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// One order term as a structured surface takes it: either `column`, the
/// name of a column of the result, or `var` and `field`, a field of any
/// position of the traversal.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectOrderArguments {
    #[serde(default)]
    pub column: Option<String>,
    #[serde(default)]
    pub var: Option<String>,
    #[serde(default)]
    pub field: Option<String>,
    /// `asc` (the default) or `desc`.
    #[serde(default)]
    pub direction: Option<String>,
}

fn filter_predicates(filters: BTreeMap<String, Value>) -> Vec<PropertyPredicate> {
    filters
        .into_iter()
        .map(|(key, value)| {
            let (field, op) = split_filter_key(&key);
            PropertyPredicate {
                field: field.to_string(),
                op,
                value,
            }
        })
        .collect()
}

fn usize_argument(value: Option<u64>, name: &str) -> Result<Option<usize>> {
    value
        .map(|value| {
            usize::try_from(value)
                .map_err(|_| GrmError::Constraint(format!("{name} must be a non-negative integer")))
        })
        .transpose()
}

impl SelectArguments {
    /// The typed request these arguments write. A filter value given as a
    /// plain string is left as text; type it with
    /// [`SelectRequest::type_text_filters`] before the request is run.
    pub fn into_request(self) -> Result<SelectRequest> {
        let mut steps = Vec::with_capacity(self.steps.len());
        for step in self.steps {
            let parsed = traversal_step_from_parts(
                &step.dir,
                step.link.as_deref().unwrap_or("*"),
                &step.model,
            )?;
            steps.push(SelectStep {
                direction: parsed.direction,
                edge_model: parsed.edge_model,
                end_model: parsed.end_model,
                edge_alias: step.edge_alias,
                end_alias: step.end_alias,
                edge_predicates: filter_predicates(step.edge_filters),
                end_predicates: filter_predicates(step.end_filters),
            });
        }

        let mut order = Vec::with_capacity(self.order.len());
        for term in self.order {
            let direction = match term.direction.as_deref() {
                None | Some("asc") => OrderDirection::Asc,
                Some("desc") => OrderDirection::Desc,
                Some(_) => {
                    return Err(GrmError::Constraint(
                        "order direction must be asc or desc".into(),
                    ));
                }
            };
            order.push(match (term.column, term.var, term.field) {
                (Some(column), None, None) => SelectOrder::column(column, direction),
                (None, Some(var), Some(field)) => SelectOrder::field(var, field, direction),
                _ => {
                    return Err(GrmError::Constraint(
                        "an order term is either a column (\"column\") or a field of a \
                         position (\"var\" and \"field\")"
                            .into(),
                    ));
                }
            });
        }

        Ok(SelectRequest {
            model: self.model,
            alias: self.alias,
            id: self.id,
            predicates: filter_predicates(self.filters),
            steps,
            columns: self
                .columns
                .into_iter()
                .map(|column| {
                    let written = match column.field {
                        Some(field) => SelectColumn::field(column.var, field),
                        None => SelectColumn::var(column.var),
                    };
                    match column.name {
                        Some(name) => written.named(name),
                        None => written,
                    }
                })
                .collect(),
            // No surface writes an aggregate yet: the structured arguments and
            // the command line describe plain columns only.
            aggregates: Vec::new(),
            order,
            distinct: self.distinct,
            limit: usize_argument(self.limit, "limit")?,
            offset: usize_argument(self.offset, "offset")?,
        })
    }

    /// Reads the arguments from JSON. Anything that is not an argument of a
    /// select is refused by name.
    pub fn from_json(value: Value) -> Result<Self> {
        serde_json::from_value(value)
            .map_err(|err| GrmError::Constraint(format!("invalid select arguments: {err}")))
    }
}

/// One cell as plain JSON. A node or an edge is the object a find prints as a
/// `jsonl` row, under the model of its column; a value is the value, exactly
/// as it stands inside a record; a null cell is `null`.
fn cell_json(cell: &SelectCell, kind: &SelectColumnKind) -> Value {
    let model = match kind {
        SelectColumnKind::Node { model } | SelectColumnKind::Edge { model } => model.as_str(),
        SelectColumnKind::Value { .. } => "",
    };
    match cell {
        SelectCell::Node(node) => json!({
            "kind": "node",
            "model": model,
            "id": node.id,
            "labels": node.labels,
            "props": node.props,
        }),
        SelectCell::Edge(edge) => json!({
            "kind": "edge",
            "model": model,
            "id": edge.id,
            "from": edge.from,
            "to": edge.to,
            "type": edge.rel_type,
            "props": edge.props,
        }),
        SelectCell::Value(value) => value.clone(),
        SelectCell::Null => Value::Null,
    }
}

impl SelectColumnInfo {
    /// The column as plain JSON: its `name`, its `kind` (`node`, `edge` or
    /// `value`), and the `model` of a node or edge column or the `type` of a
    /// value column.
    pub fn to_plain_json(&self) -> Value {
        match &self.kind {
            SelectColumnKind::Node { model } => {
                json!({"name": self.name, "kind": "node", "model": model})
            }
            SelectColumnKind::Edge { model } => {
                json!({"name": self.name, "kind": "edge", "model": model})
            }
            SelectColumnKind::Value { value_type } => {
                json!({"name": self.name, "kind": "value", "type": value_type.keyword()})
            }
        }
    }
}

impl SelectResponse {
    /// The result as plain JSON, for a surface that answers in JSON:
    /// `columns` (see [`SelectColumnInfo::to_plain_json`]) and `rows`, each
    /// row a list of cells in column order. A node or an edge cell is the
    /// object a find prints as a `jsonl` row, a value cell is the value as it
    /// stands inside a record, and a null cell is `null`.
    pub fn to_plain_json(&self) -> Value {
        let rows = self
            .rows
            .iter()
            .map(|row| {
                Value::Array(
                    row.iter()
                        .zip(&self.columns)
                        .map(|(cell, column)| cell_json(cell, &column.kind))
                        .collect(),
                )
            })
            .collect::<Vec<_>>();
        json!({
            "columns": self.columns.iter().map(SelectColumnInfo::to_plain_json).collect::<Vec<_>>(),
            "rows": rows,
        })
    }

    /// Each row as a JSON object from column name to cell, the cells as in
    /// [`SelectResponse::to_plain_json`]. Column names are unique.
    pub fn rows_as_json_objects(&self) -> Vec<Value> {
        self.rows
            .iter()
            .map(|row| {
                Value::Object(
                    row.iter()
                        .zip(&self.columns)
                        .map(|(cell, column)| (column.name.clone(), cell_json(cell, &column.kind)))
                        .collect::<Map<_, _>>(),
                )
            })
            .collect()
    }
}
