//! The typed `select` request: a traversal that returns rows of columns.
//!
//! A find returns one node or one edge per row. A select returns a row of
//! several columns for every matched path, so a question such as "each
//! project's name with the minutes on the link that reaches it" is one
//! request and not two finds and a join in the client (ADR 0017, step 1).
//!
//! The request is data. It is built in code and no part of it is query text.
//!
//! # Naming the positions of a traversal
//!
//! A traversal is a chain: a root node, then for each step an edge and the
//! node at its end. Every position has a default name:
//!
//! | Position | Name |
//! | --- | --- |
//! | the root node | `root` |
//! | the edge of step *n* (counting from 1) | `edge1`, `edge2`, ... |
//! | the node at the end of step *n* | `end1`, `end2`, ... |
//! | the edge of the last step | `edge` |
//! | the node at the end of the last step | `end` |
//!
//! `edge` and `end` mean what they mean in a find's `edge.` and `end.`
//! filters: the last step. With one step, `edge` and `edge1` are the same
//! position.
//!
//! The caller may also give any position its own alias ([`SelectRequest::alias`],
//! [`SelectStep::edge_alias`], [`SelectStep::end_alias`]). The default names
//! keep working beside an alias. An alias is a letter or underscore followed
//! by letters, digits or underscores. It may not be one of the default names
//! (`root`, `edge`, `end`, or `edge` or `end` followed by digits), and no two
//! positions may share one. A column or an order term that uses a name the
//! request does not define is refused, and the error lists the names it could
//! have used.
//!
//! # Rows
//!
//! There is one row per matched path. Rows are **not** made distinct unless
//! [`SelectRequest::distinct`] is set, which is what Cypher's `RETURN` does:
//! two paths that produce the same cells produce two rows. Direction `both`
//! follows a self-loop once.
//!
//! The order of operations is: match every path that passes the filters,
//! sort the paths, project each path to a row, drop repeated rows when
//! `distinct` is set (keeping the first), then apply `offset`, then `limit`.
//! With no `order` the rows come back in match order, which a caller should
//! not rely on.
//!
//! # Bounds
//!
//! `offset` and `limit` bound the rows returned, not the work: every path is
//! matched before the rows are sorted or made distinct. So the paths a select
//! may match are bounded, by `max_select_paths` of the session
//! ([`SessionState::set_max_select_paths`](crate::SessionState::set_max_select_paths),
//! [`DEFAULT_MAX_SELECT_PATHS`](crate::DEFAULT_MAX_SELECT_PATHS) to begin
//! with).
//!
//! The bound holds at every step of the traversal: no more than that many
//! roots may match, no more than that many paths may reach the end of the
//! first step, and so on to the complete paths. A filter is applied at the
//! step that reaches the record it reads, and a path it drops is not
//! counted. A select that goes over the bound at any step fails with
//! [`GrmError::LimitExceeded`](crate::GrmError::LimitExceeded), which names
//! the bound, its value and the step. It never returns the rows of the paths
//! it had matched so far: part of a result is not the result (ADR 0017).
//! Matching stops at the first path over the bound, so the bound limits the
//! memory a select takes as well as its time.
//!
//! A select with a `limit`, no `order` and no `distinct` returns the first
//! rows in match order, so it stops matching once it has `offset + limit`
//! paths and is counted only for the paths it followed. Such a select can
//! look at the start of a traversal far larger than the bound. With an
//! `order` or `distinct` every path is needed and the limit does not help.
//!
//! There is no time limit. A find is not bounded by any of this.
//!
//! # Cells
//!
//! A cell is a node, an edge, a typed value, or null. A value comes back
//! exactly as a find returns it inside a record: a JSON string, number or
//! boolean for `string`, `int`, `float` and `bool`, and the tagged object of
//! ADR 0013 for `bytes`, `decimal`, `date`, `datetime`, `duration` and
//! `uuid`. A field the record does not hold is null. A column that names a
//! field the model does not declare is an error that names the field and the
//! model.
//!
//! Besides declared fields, a column or an order term may name the record's
//! id: `id`, or the model's own id field name. For an edge it may also name
//! `from` and `to`, the ids of the nodes the edge joins. Those cells are
//! `int` values.
//!
//! # Ordering and nulls
//!
//! Rows are ordered by a column of the result or by a field of any position,
//! returned or not. Nulls sort **last ascending and first descending**. That
//! is what a find does today for records that lack the order field, and it is
//! what Cypher does. The sort is stable, so rows the order cannot tell apart
//! stay in match order.
//!
//! With `distinct`, every order term must be fixed by the row's own cells: it
//! must be a column of the result, or a field of a position whose whole node
//! or edge is a column. Otherwise two paths that collapse into one row could
//! disagree about where that row sorts.
//!
//! # Aggregation
//!
//! A select with at least one entry in [`SelectRequest::aggregates`] is
//! aggregated (ADR 0017, step 2). Its `columns` say what the rows are
//! grouped by, and each aggregate is computed over the matched paths of a
//! group. A plain select, with no aggregates, is unchanged by any of this.
//!
//! **Groups.** Two paths are in the same group when their cells for
//! `columns` are equal by the equality `distinct` uses: a node or an edge by
//! id, a value by typed equality, and null equal to null, so the paths that
//! lack a grouping field form one group of their own. With no `columns`
//! there is one group, and the result is exactly one row, also when nothing
//! matches. With `columns`, a select that matches nothing has no rows.
//!
//! **Result.** One row per group: the cells of `columns`, then one cell per
//! aggregate, in the order written. Column names must be unique across both.
//! `distinct` changes nothing, since no two groups hold the same cells.
//!
//! **Functions.** A missing value is skipped by every function.
//!
//! | Function | Reads | Returns | Over no values |
//! | --- | --- | --- | --- |
//! | `Count`, no `var` | the paths | `int`: how many | `0` |
//! | `Count` | a field, or a whole node or edge | `int`: how many paths hold it | `0` |
//! | `CountDistinct` | a field, or a whole node or edge | `int`: how many different ones | `0` |
//! | `Sum` | an `int`, `float`, `decimal` or `duration` field | the field's type | the zero of the type |
//! | `Min`, `Max` | a field of any type | the field's type | null |
//! | `Avg` | an `int` or `float` field | `float` | null |
//!
//! An id, and the `from` and `to` of an edge, are `int` fields here as they
//! are in a column. A function given a field of a type it does not take is
//! refused before anything is matched, with an error that names the field
//! and its type. Nothing is converted to make a request work: `Sum` and
//! `Avg` do not read a `string` that looks like a number, and `Avg` does not
//! take a `decimal` or a `duration`, because its `float` result would not be
//! exact.
//!
//! **Typed values.** Every result is the same whatever order the paths were
//! matched in.
//!
//! - An `int` sum is exact. A total outside the `int` range fails the select
//!   with an error that names the aggregate; it is never wrapped or clamped,
//!   and no rows are returned. Only the total is checked, so values that
//!   pass out of the range and back again on the way are summed correctly.
//! - A `decimal` sum is exact, to any number of digits, and is written in
//!   canonical form.
//! - A `duration` sum is exact, to the nanosecond. A running total that
//!   leaves the range a duration can be written in fails the select.
//! - A `float` sum adds the values in ascending order, starting from `0.0`,
//!   so it does not depend on match order. It is never negative zero. A
//!   total that is not finite fails the select. A stored `float` is always
//!   finite, so there is no NaN to add.
//! - `Avg` of an `int` field divides the exact total by the count, as
//!   floats, so it cannot overflow. `Avg` of a `float` field is the `float`
//!   sum divided by the count.
//! - `Min` and `Max` use the order an `order` term uses, including for
//!   `date`, `datetime`, `bytes`, `decimal` and `duration`. Negative zero is
//!   below positive zero.
//! - `CountDistinct` tells values apart as `distinct` does: `0.0` and `-0.0`
//!   are one value.
//!
//! **Order.** An order term of an aggregated select must be fixed by the
//! row: a column or an aggregate by its name, or a field of a position that
//! is a grouping column, whole or as that field. Nulls sort last ascending
//! and first descending. With no order, groups come back in the order their
//! first path was matched, which a caller should not rely on.
//!
//! **Bounds.** `offset` and `limit` count the rows returned, which are
//! groups. They never reduce the work: every matched path is read to
//! produce the totals, so an aggregated select never stops early, with or
//! without a limit. The paths it may match are bounded by
//! `max_select_paths` exactly as a plain select's are, at every step and
//! after filters, and an aggregated select that goes over the bound fails
//! with [`GrmError::LimitExceeded`](crate::GrmError::LimitExceeded). A
//! total over part of the data is never returned. Since a group needs at
//! least one path, the bound also limits the rows and the values
//! `CountDistinct` holds.
//!
//! ```
//! use grm_rs::{SelectAggregate, SelectColumn, SelectRequest, SelectStep};
//!
//! // Minutes and sessions per project: the case from GitHub issue 154.
//! let request = SelectRequest {
//!     model: "WorkSession".into(),
//!     steps: vec![
//!         SelectStep::out("SESSION_WORKED_ON_PROJECT", "Project")
//!             .edge_alias("w")
//!             .end_alias("p"),
//!     ],
//!     columns: vec![SelectColumn::field("p", "name")],
//!     aggregates: vec![
//!         SelectAggregate::sum("w", "minutes").named("minutes"),
//!         SelectAggregate::count_rows().named("sessions"),
//!     ],
//!     ..Default::default()
//! };
//! assert_eq!(request.aggregates[0].written(), "sum(w.minutes)");
//! ```
//!
//! # Example
//!
//! The case from GitHub issue 153: the name of each project a work session
//! touched, with the minutes on the link that reaches it.
//!
//! ```
//! use grm_rs::{
//!     DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType,
//!     NodeCreateRequest, OrderDirection, SelectCell, SelectColumn, SelectOrder, SelectRequest,
//!     SelectStep, SessionState, TraversalDirection,
//! };
//! use serde_json::json;
//!
//! # fn main() -> grm_rs::Result<()> {
//! # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
//! let field = |name: &str, value_type| FieldSpec {
//!     name: name.to_string(),
//!     value_type,
//!     required: false,
//! };
//! let mut session = SessionState::new();
//! session.define_node(DefineNodeRequest {
//!     name: "WorkSession".into(),
//!     id_field: "sessionId".into(),
//!     fields: vec![field("title", FieldValueType::String)],
//! })?;
//! session.define_node(DefineNodeRequest {
//!     name: "Project".into(),
//!     id_field: "projectId".into(),
//!     fields: vec![field("name", FieldValueType::String)],
//! })?;
//! session.define_edge(DefineEdgeRequest {
//!     name: "SESSION_WORKED_ON_PROJECT".into(),
//!     from_model: "WorkSession".into(),
//!     to_model: "Project".into(),
//!     id_field: "workedOnId".into(),
//!     fields: vec![field("minutes", FieldValueType::Int)],
//! })?;
//!
//! let node = |model: &str, field: &str, value: &str| NodeCreateRequest {
//!     model: model.into(),
//!     props: [(field.to_string(), json!(value))].into(),
//! };
//! let morning = session.node_create(node("WorkSession", "title", "Morning")).await?;
//! let grm = session.node_create(node("Project", "name", "grm-rs")).await?;
//! let deck = session.node_create(node("Project", "name", "flight-deck")).await?;
//! for (project, minutes) in [(&grm, Some(90)), (&deck, None)] {
//!     session
//!         .edge_create(EdgeCreateRequest {
//!             model: "SESSION_WORKED_ON_PROJECT".into(),
//!             from: morning.id,
//!             to: project.id,
//!             // The link to flight-deck has no minutes recorded.
//!             props: minutes
//!                 .map(|minutes| ("minutes".to_string(), json!(minutes)))
//!                 .into_iter()
//!                 .collect(),
//!         })
//!         .await?;
//! }
//!
//! // "Project name and minutes on the link", most minutes first.
//! let result = session
//!     .select(SelectRequest {
//!         model: "WorkSession".into(),
//!         steps: vec![
//!             SelectStep::out("SESSION_WORKED_ON_PROJECT", "Project")
//!                 .edge_alias("w")
//!                 .end_alias("p"),
//!         ],
//!         columns: vec![
//!             SelectColumn::field("p", "name"),
//!             SelectColumn::field("w", "minutes").named("minutes"),
//!         ],
//!         order: vec![SelectOrder::column("minutes", OrderDirection::Desc)],
//!         ..Default::default()
//!     })
//!     .await?;
//!
//! let names = result.columns.iter().map(|column| column.name.as_str()).collect::<Vec<_>>();
//! assert_eq!(names, ["p.name", "minutes"]);
//! // Descending order puts the missing value first; ascending puts it last.
//! assert_eq!(
//!     result.rows,
//!     vec![
//!         vec![SelectCell::Value(json!("flight-deck")), SelectCell::Null],
//!         vec![SelectCell::Value(json!("grm-rs")), SelectCell::Value(json!(90))],
//!     ]
//! );
//! # Ok(())
//! # })
//! # }
//! ```

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ops::{OrderDirection, PropertyPredicate, TraversalDirection};
use crate::{RuntimeValueType, StoredNode, StoredRel};

/// A traversal that returns rows of columns. See the [module
/// documentation](self) for the naming scheme, the order of operations and a
/// worked example.
///
/// The root is described as it is in a find: a model, an optional id and
/// filters. Each step carries its own edge and end filters.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SelectRequest {
    /// The root node model.
    pub model: String,
    /// An alias for the root, beside its default name `root`.
    #[serde(default)]
    pub alias: Option<String>,
    /// Match only the root with this id.
    #[serde(default)]
    pub id: Option<i64>,
    /// Filters on the root. All must hold.
    #[serde(default)]
    pub predicates: Vec<PropertyPredicate>,
    /// The traversal steps, in order. May be empty: the rows then come from
    /// the root alone.
    #[serde(default)]
    pub steps: Vec<SelectStep>,
    /// The columns of each row, in order. At least one, unless the select
    /// has `aggregates`, when the columns are what the rows are grouped by
    /// and there may be none.
    pub columns: Vec<SelectColumn>,
    /// How the rows are ordered. Earlier terms decide first.
    #[serde(default)]
    pub order: Vec<SelectOrder>,
    /// Drop repeated rows, keeping the first. Off by default: there is one
    /// row per matched path.
    #[serde(default)]
    pub distinct: bool,
    /// Return at most this many rows, counted after `offset`.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Skip this many rows.
    #[serde(default)]
    pub offset: Option<usize>,
    /// The aggregates of each row, in order. Empty, as it is by default,
    /// means a plain select of one row per matched path. With at least one,
    /// the select is aggregated: see [Aggregation](self#aggregation).
    #[serde(default)]
    pub aggregates: Vec<SelectAggregate>,
}

/// One step of a select's traversal: follow an edge to a node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectStep {
    pub direction: TraversalDirection,
    /// The link to follow. `None` means the one link that joins the two
    /// models in this direction; more than one is an error.
    pub edge_model: Option<String>,
    /// The node model at the end of the step.
    pub end_model: String,
    /// An alias for this step's edge, beside its default name.
    #[serde(default)]
    pub edge_alias: Option<String>,
    /// An alias for the node at the end of this step, beside its default
    /// name.
    #[serde(default)]
    pub end_alias: Option<String>,
    /// Filters on this step's edge. All must hold.
    #[serde(default)]
    pub edge_predicates: Vec<PropertyPredicate>,
    /// Filters on the node at the end of this step. All must hold.
    #[serde(default)]
    pub end_predicates: Vec<PropertyPredicate>,
}

impl SelectStep {
    /// A step along `edge_model` in `direction` to a node of `end_model`.
    pub fn new(
        direction: TraversalDirection,
        edge_model: impl Into<String>,
        end_model: impl Into<String>,
    ) -> Self {
        Self {
            direction,
            edge_model: Some(edge_model.into()),
            end_model: end_model.into(),
            edge_alias: None,
            end_alias: None,
            edge_predicates: Vec::new(),
            end_predicates: Vec::new(),
        }
    }

    /// A step along an outgoing `edge_model` edge.
    pub fn out(edge_model: impl Into<String>, end_model: impl Into<String>) -> Self {
        Self::new(TraversalDirection::Out, edge_model, end_model)
    }

    /// A step back along an incoming `edge_model` edge.
    pub fn incoming(edge_model: impl Into<String>, end_model: impl Into<String>) -> Self {
        Self::new(TraversalDirection::In, edge_model, end_model)
    }

    /// A step along an `edge_model` edge in either direction.
    pub fn both(edge_model: impl Into<String>, end_model: impl Into<String>) -> Self {
        Self::new(TraversalDirection::Both, edge_model, end_model)
    }

    /// Give this step's edge an alias.
    pub fn edge_alias(mut self, alias: impl Into<String>) -> Self {
        self.edge_alias = Some(alias.into());
        self
    }

    /// Give the node at the end of this step an alias.
    pub fn end_alias(mut self, alias: impl Into<String>) -> Self {
        self.end_alias = Some(alias.into());
        self
    }
}

/// One column of a select: a position of the traversal, or one field of it.
///
/// With no `name`, the column is called what the request wrote: `p` for a
/// whole node or edge, `p.name` for a field. Column names must be unique.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectColumn {
    /// The position's default name or alias.
    pub var: String,
    /// The field to return. `None` returns the whole node or edge.
    #[serde(default)]
    pub field: Option<String>,
    /// The column's name in the result.
    #[serde(default)]
    pub name: Option<String>,
}

impl SelectColumn {
    /// The whole node or edge at `var`.
    pub fn var(var: impl Into<String>) -> Self {
        Self {
            var: var.into(),
            field: None,
            name: None,
        }
    }

    /// One field of the node or edge at `var`.
    pub fn field(var: impl Into<String>, field: impl Into<String>) -> Self {
        Self {
            var: var.into(),
            field: Some(field.into()),
            name: None,
        }
    }

    /// Name the column in the result.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// The column's name in the result: the one given, or the default.
    pub fn output_name(&self) -> String {
        match (&self.name, &self.field) {
            (Some(name), _) => name.clone(),
            (None, Some(field)) => format!("{}.{field}", self.var),
            (None, None) => self.var.clone(),
        }
    }
}

/// One aggregate of an aggregated select: a function over the matched paths
/// of a group. See [Aggregation](self#aggregation) for what each function
/// takes, what it returns and how it treats missing values.
///
/// With no `name`, the column is called what the request wrote: `count(*)`,
/// `count(w)`, `count(distinct p.name)`, `sum(w.minutes)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectAggregate {
    pub function: SelectAggregateFunction,
    /// The position whose records or field the function reads, by default
    /// name or alias. `None` is allowed only for `Count`, and counts the
    /// matched paths.
    #[serde(default)]
    pub var: Option<String>,
    /// The field the function reads. `None` means the whole node or edge,
    /// which only `Count` and `CountDistinct` accept.
    #[serde(default)]
    pub field: Option<String>,
    /// The column's name in the result.
    #[serde(default)]
    pub name: Option<String>,
}

/// What an aggregate computes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectAggregateFunction {
    /// How many matched paths, or how many of them hold the value.
    Count,
    /// How many different values, by the equality `distinct` uses.
    CountDistinct,
    /// The total of an `int`, `float`, `decimal` or `duration` field.
    Sum,
    /// The least value, by the order an `order` term uses.
    Min,
    /// The greatest value, by the order an `order` term uses.
    Max,
    /// The mean of an `int` or `float` field, as a `float`.
    Avg,
}

impl SelectAggregateFunction {
    /// The function's name as it is written in a default column name and in
    /// an error.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Count | Self::CountDistinct => "count",
            Self::Sum => "sum",
            Self::Min => "min",
            Self::Max => "max",
            Self::Avg => "avg",
        }
    }
}

impl SelectAggregate {
    /// `function` over one field of the node or edge at `var`.
    pub fn of(
        function: SelectAggregateFunction,
        var: impl Into<String>,
        field: impl Into<String>,
    ) -> Self {
        Self {
            function,
            var: Some(var.into()),
            field: Some(field.into()),
            name: None,
        }
    }

    /// The number of matched paths in the group: Cypher's `count(*)`.
    pub fn count_rows() -> Self {
        Self {
            function: SelectAggregateFunction::Count,
            var: None,
            field: None,
            name: None,
        }
    }

    /// The number of paths in the group whose record at `var` holds `field`.
    pub fn count(var: impl Into<String>, field: impl Into<String>) -> Self {
        Self::of(SelectAggregateFunction::Count, var, field)
    }

    /// The number of different values of `field` in the group.
    pub fn count_distinct(var: impl Into<String>, field: impl Into<String>) -> Self {
        Self::of(SelectAggregateFunction::CountDistinct, var, field)
    }

    /// The number of different nodes or edges at `var` in the group.
    pub fn count_distinct_records(var: impl Into<String>) -> Self {
        Self {
            function: SelectAggregateFunction::CountDistinct,
            var: Some(var.into()),
            field: None,
            name: None,
        }
    }

    /// The total of `field` over the group.
    pub fn sum(var: impl Into<String>, field: impl Into<String>) -> Self {
        Self::of(SelectAggregateFunction::Sum, var, field)
    }

    /// The least value of `field` in the group.
    pub fn min(var: impl Into<String>, field: impl Into<String>) -> Self {
        Self::of(SelectAggregateFunction::Min, var, field)
    }

    /// The greatest value of `field` in the group.
    pub fn max(var: impl Into<String>, field: impl Into<String>) -> Self {
        Self::of(SelectAggregateFunction::Max, var, field)
    }

    /// The mean of `field` over the group.
    pub fn avg(var: impl Into<String>, field: impl Into<String>) -> Self {
        Self::of(SelectAggregateFunction::Avg, var, field)
    }

    /// Name the column in the result.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// What the aggregate reads, as the request wrote it: `*`, `w` or
    /// `w.minutes`.
    pub fn input_text(&self) -> String {
        match (&self.var, &self.field) {
            (None, _) => "*".to_string(),
            (Some(var), None) => var.clone(),
            (Some(var), Some(field)) => format!("{var}.{field}"),
        }
    }

    /// The aggregate as the request wrote it, such as `sum(w.minutes)`. This
    /// is the column's default name, and how an error refers to it.
    pub fn written(&self) -> String {
        let distinct = match self.function {
            SelectAggregateFunction::CountDistinct => "distinct ",
            _ => "",
        };
        format!(
            "{}({distinct}{})",
            self.function.keyword(),
            self.input_text()
        )
    }

    /// The column's name in the result: the one given, or the default.
    pub fn output_name(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.written())
    }
}

/// One order term of a select.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectOrder {
    pub by: SelectOrderBy,
    pub direction: OrderDirection,
}

/// What a select's order term sorts by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectOrderBy {
    /// A column of the result, by its name. The column must hold a value,
    /// not a whole node or edge.
    Column(String),
    /// A field of any position of the traversal, whether or not it is a
    /// column.
    Field { var: String, field: String },
}

impl SelectOrder {
    /// Order by a column of the result.
    pub fn column(name: impl Into<String>, direction: OrderDirection) -> Self {
        Self {
            by: SelectOrderBy::Column(name.into()),
            direction,
        }
    }

    /// Order by a field of a position of the traversal.
    pub fn field(
        var: impl Into<String>,
        field: impl Into<String>,
        direction: OrderDirection,
    ) -> Self {
        Self {
            by: SelectOrderBy::Field {
                var: var.into(),
                field: field.into(),
            },
            direction,
        }
    }
}

/// The rows of a select: the columns, then one row of cells per matched
/// path, each row as long as `columns`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelectResponse {
    pub columns: Vec<SelectColumnInfo>,
    pub rows: Vec<Vec<SelectCell>>,
}

/// One column of a select's result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectColumnInfo {
    pub name: String,
    pub kind: SelectColumnKind,
}

/// What the cells of a column hold when they are not null.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectColumnKind {
    /// Whole nodes of this model.
    Node { model: String },
    /// Whole edges of this link.
    Edge { model: String },
    /// Values of this declared type. An id, and the `from` and `to` of an
    /// edge, are `Int`.
    Value { value_type: RuntimeValueType },
}

/// One cell of a select's result.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectCell {
    Node(StoredNode),
    Edge(StoredRel),
    /// A typed value, exactly as a find returns it inside a record.
    Value(Value),
    /// The record does not hold the field.
    Null,
}

impl SelectCell {
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// The value of a value cell.
    pub fn as_value(&self) -> Option<&Value> {
        match self {
            Self::Value(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_node(&self) -> Option<&StoredNode> {
        match self {
            Self::Node(node) => Some(node),
            _ => None,
        }
    }

    pub fn as_edge(&self) -> Option<&StoredRel> {
        match self {
            Self::Edge(edge) => Some(edge),
            _ => None,
        }
    }
}

/// Cells are equal when they hold the same thing: a node or an edge by id,
/// a value by typed equality. This is the equality `distinct` uses.
impl PartialEq for SelectCell {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Node(left), Self::Node(right)) => left.id == right.id,
            (Self::Edge(left), Self::Edge(right)) => left.id == right.id,
            (Self::Value(left), Self::Value(right)) => left == right,
            (Self::Null, Self::Null) => true,
            _ => false,
        }
    }
}
