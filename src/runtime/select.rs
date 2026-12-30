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
    /// The columns of each row, in order. At least one.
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
