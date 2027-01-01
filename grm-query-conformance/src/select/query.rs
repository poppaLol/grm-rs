//! A select in a neutral structured form.
//!
//! The same form is written to `expected/select_answers.json`, so a test on
//! another surface can rebuild the query without this crate.

use serde::{Deserialize, Serialize};

use crate::query::{Dir, Filter};
use crate::value::Val;

/// One step of the traversal, with the filters and aliases of its edge and
/// of the node at its end. `link: None` is the wildcard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelectStep {
    pub dir: Dir,
    pub link: Option<String>,
    pub end: String,
    pub edge_alias: Option<String>,
    pub end_alias: Option<String>,
    pub edge_filters: Vec<Filter>,
    pub end_filters: Vec<Filter>,
}

impl SelectStep {
    pub fn new(dir: Dir, link: Option<&str>, end: &str) -> Self {
        Self {
            dir,
            link: link.map(str::to_string),
            end: end.to_string(),
            edge_alias: None,
            end_alias: None,
            edge_filters: Vec::new(),
            end_filters: Vec::new(),
        }
    }
}

/// One column: a position of the chain by name, or one field of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column {
    pub var: String,
    pub field: Option<String>,
    pub name: Option<String>,
}

impl Column {
    pub fn var(var: &str) -> Self {
        Self {
            var: var.to_string(),
            field: None,
            name: None,
        }
    }

    pub fn field(var: &str, field: &str) -> Self {
        Self {
            var: var.to_string(),
            field: Some(field.to_string()),
            name: None,
        }
    }

    pub fn named(mut self, name: &str) -> Self {
        self.name = Some(name.to_string());
        self
    }

    /// The column's name in the result: the one given, or what was written.
    pub fn output_name(&self) -> String {
        match (&self.name, &self.field) {
            (Some(name), _) => name.clone(),
            (None, Some(field)) => format!("{}.{field}", self.var),
            (None, None) => self.var.clone(),
        }
    }
}

/// What an aggregate computes (ADR 0017 step 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggregateFn {
    Count,
    CountDistinct,
    Sum,
    Min,
    Max,
    Avg,
}

impl AggregateFn {
    pub const ALL: [AggregateFn; 6] = [
        AggregateFn::Count,
        AggregateFn::CountDistinct,
        AggregateFn::Sum,
        AggregateFn::Min,
        AggregateFn::Max,
        AggregateFn::Avg,
    ];

    pub fn keyword(self) -> &'static str {
        match self {
            AggregateFn::Count | AggregateFn::CountDistinct => "count",
            AggregateFn::Sum => "sum",
            AggregateFn::Min => "min",
            AggregateFn::Max => "max",
            AggregateFn::Avg => "avg",
        }
    }
}

/// One aggregate: a function over the paths of a group. `var: None` is the
/// count of paths; `field: None` is the whole node or edge at `var`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Aggregate {
    pub function: AggregateFn,
    pub var: Option<String>,
    pub field: Option<String>,
    pub name: Option<String>,
}

impl Aggregate {
    /// The count of paths.
    pub fn count_paths() -> Self {
        Self {
            function: AggregateFn::Count,
            var: None,
            field: None,
            name: None,
        }
    }

    pub fn of(function: AggregateFn, var: &str, field: &str) -> Self {
        Self {
            function,
            var: Some(var.to_string()),
            field: Some(field.to_string()),
            name: None,
        }
    }

    /// `function` over the whole node or edge at `var`.
    pub fn whole(function: AggregateFn, var: &str) -> Self {
        Self {
            function,
            var: Some(var.to_string()),
            field: None,
            name: None,
        }
    }

    pub fn named(mut self, name: &str) -> Self {
        self.name = Some(name.to_string());
        self
    }

    /// The aggregate as it is written, such as `sum(edge.w)`,
    /// `count(distinct end.grp)` and `count(*)`.
    pub fn written(&self) -> String {
        let input = match (&self.var, &self.field) {
            (None, _) => "*".to_string(),
            (Some(var), None) => var.clone(),
            (Some(var), Some(field)) => format!("{var}.{field}"),
        };
        let distinct = if self.function == AggregateFn::CountDistinct {
            "distinct "
        } else {
            ""
        };
        format!("{}({distinct}{input})", self.function.keyword())
    }

    /// The column's name in the result: the one given, or what was written.
    pub fn output_name(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.written())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrderBy {
    /// A column of the result, by its output name.
    Column(String),
    /// A field of any position, returned or not.
    Field { var: String, field: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectOrder {
    pub by: OrderBy,
    pub desc: bool,
}

impl SelectOrder {
    pub fn column(name: &str, desc: bool) -> Self {
        Self {
            by: OrderBy::Column(name.to_string()),
            desc,
        }
    }

    pub fn field(var: &str, field: &str, desc: bool) -> Self {
        Self {
            by: OrderBy::Field {
                var: var.to_string(),
                field: field.to_string(),
            },
            desc,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelectQuery {
    pub root: String,
    pub root_alias: Option<String>,
    pub root_filters: Vec<Filter>,
    pub steps: Vec<SelectStep>,
    pub columns: Vec<Column>,
    pub order: Vec<SelectOrder>,
    pub distinct: bool,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    /// The aggregates. Empty for a plain select, and then left out of the
    /// JSON form, so the records and ids of the plain select corpus are what
    /// they were before aggregates existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aggregates: Vec<Aggregate>,
}

impl SelectQuery {
    pub fn new(root: &str, steps: Vec<SelectStep>, columns: Vec<Column>) -> Self {
        Self {
            root: root.to_string(),
            root_alias: None,
            root_filters: Vec::new(),
            steps,
            columns,
            order: Vec::new(),
            distinct: false,
            limit: None,
            offset: None,
            aggregates: Vec::new(),
        }
    }

    /// An aggregated select: `columns` are what the paths are grouped by.
    pub fn aggregated(
        root: &str,
        steps: Vec<SelectStep>,
        columns: Vec<Column>,
        aggregates: Vec<Aggregate>,
    ) -> Self {
        Self {
            aggregates,
            ..Self::new(root, steps, columns)
        }
    }

    /// The same query with no `limit` and no `offset`.
    pub fn unpaged(&self) -> Self {
        Self {
            limit: None,
            offset: None,
            ..self.clone()
        }
    }

    /// The query on one line, for a person to read. It is the case's
    /// description. It is not the command text the CLI accepts
    /// ([`crate::surface::select_command_line`] writes that), so it is not a
    /// reproduction any surface accepts: the `query` record is.
    pub fn describe(&self) -> String {
        let filters = |prefix: &str, filters: &[Filter]| {
            filters
                .iter()
                .map(|filter| {
                    format!(
                        " {prefix}.{}{}{}",
                        filter.field,
                        filter.op.symbol(),
                        filter.value.display()
                    )
                })
                .collect::<String>()
        };
        let alias = |alias: &Option<String>| {
            alias
                .as_ref()
                .map(|alias| format!(" as {alias}"))
                .unwrap_or_default()
        };

        let mut text = format!("select {}{}", self.root, alias(&self.root_alias));
        text.push_str(&filters("root", &self.root_filters));
        for (index, step) in self.steps.iter().enumerate() {
            let number = index + 1;
            text.push_str(&format!(
                " via={}:{}{}:{}{}",
                step.dir.keyword(),
                step.link.as_deref().unwrap_or("*"),
                alias(&step.edge_alias),
                step.end,
                alias(&step.end_alias),
            ));
            text.push_str(&filters(&format!("edge{number}"), &step.edge_filters));
            text.push_str(&filters(&format!("end{number}"), &step.end_filters));
        }
        let columns = self
            .columns
            .iter()
            .map(|column| {
                let written = match &column.field {
                    Some(field) => format!("{}.{field}", column.var),
                    None => column.var.clone(),
                };
                match &column.name {
                    Some(name) => format!("{written} as {name:?}"),
                    None => written,
                }
            })
            .collect::<Vec<_>>();
        text.push_str(&format!(" columns={}", columns.join(",")));
        if !self.aggregates.is_empty() {
            let aggregates = self
                .aggregates
                .iter()
                .map(|aggregate| match &aggregate.name {
                    Some(name) => format!("{} as {name:?}", aggregate.written()),
                    None => aggregate.written(),
                })
                .collect::<Vec<_>>();
            text.push_str(&format!(" aggregates={}", aggregates.join(",")));
        }
        if self.distinct {
            text.push_str(" distinct");
        }
        if !self.order.is_empty() {
            let terms = self
                .order
                .iter()
                .map(|term| {
                    let by = match &term.by {
                        OrderBy::Column(name) => format!("column {name:?}"),
                        OrderBy::Field { var, field } => format!("{var}.{field}"),
                    };
                    format!("{by}:{}", if term.desc { "desc" } else { "asc" })
                })
                .collect::<Vec<_>>();
            text.push_str(&format!(" order={}", terms.join(",")));
        }
        if let Some(limit) = self.limit {
            text.push_str(&format!(" limit={limit}"));
        }
        if let Some(offset) = self.offset {
            text.push_str(&format!(" offset={offset}"));
        }
        text
    }
}

/// One cell of a row, in a form that does not depend on a backend's ids.
///
/// As JSON a cell is `null`, or a pair of what it is and what it holds:
/// `["node", key]`, `["edge", key]`, `["id", key]`, or a value's kind and
/// value such as `["int", 5]` and `["date", "2026-01-10"]`. The pair keeps
/// `expected/select_answers.json` a third of the size the tagged form of
/// [`Val`] would make it.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    /// A whole node, by its `key`.
    Node(String),
    /// A whole edge, by its `key`.
    Edge(String),
    /// An id (a record's own, or an endpoint of an edge), as the `key` of
    /// the record it identifies.
    Id(String),
    /// A typed value.
    Value(Val),
    /// The record does not hold the field.
    Null,
}

impl Serialize for Cell {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Cell::Null => serializer.serialize_unit(),
            Cell::Node(key) => ("node", key).serialize(serializer),
            Cell::Edge(key) => ("edge", key).serialize(serializer),
            Cell::Id(key) => ("id", key).serialize(serializer),
            Cell::Value(value) => {
                let kind = value.kind().keyword();
                match value {
                    Val::Int(int) => (kind, int).serialize(serializer),
                    Val::Float(float) => (kind, float).serialize(serializer),
                    Val::Bool(flag) => (kind, flag).serialize(serializer),
                    Val::String(text)
                    | Val::Bytes(text)
                    | Val::Decimal(text)
                    | Val::Date(text)
                    | Val::DateTime(text)
                    | Val::Duration(text)
                    | Val::Uuid(text) => (kind, text).serialize(serializer),
                }
            }
        }
    }
}

pub type Row = Vec<Cell>;

/// A row as one line of text, for messages and for comparing rows.
pub fn row_text(row: &[Cell]) -> String {
    serde_json::to_string(row).expect("a row is plain data")
}
