use std::collections::BTreeMap;

use crate::{
    GraphQuery, GrmError, KernelValue, Result,
    dsl::{ColumnValue, NodeValue, RelValue, Return, ReturnColumn, VarId, graph::Value},
};

#[derive(Debug, Clone)]
pub struct QueryRow {
    /// Values bound by a backend for one `GraphQuery` result row.
    ///
    /// Backend contract:
    /// - keys are kernel `VarId`s introduced by `GraphQuery::bound_vars()`
    /// - every returned row must include all variables bound by the executed
    ///   graph query
    /// - every returned row must include `GraphQuery::return_var()`
    /// - the returned value variant must match `GraphQuery::return_kind()`
    pub values: BTreeMap<VarId, Value>,
}

#[derive(Debug, Clone)]
pub struct QueryResult {
    /// Ordered query rows. Empty means the query matched no rows.
    pub rows: Vec<QueryRow>,
}

/// One cell of a [`RowSet`].
#[derive(Debug, Clone)]
pub enum RowCell {
    /// A whole node.
    Node(NodeValue),
    /// A whole relationship.
    Rel(RelValue),
    /// One value, exactly as it is stored.
    Scalar(serde_json::Value),
    /// The property is absent.
    Null,
}

impl RowCell {
    pub fn is_null(&self) -> bool {
        matches!(self, RowCell::Null)
    }

    pub fn as_scalar(&self) -> Option<&serde_json::Value> {
        match self {
            RowCell::Scalar(value) => Some(value),
            _ => None,
        }
    }
}

/// The result of a [`Return::Row`] query: named columns, then rows.
///
/// Every row has one cell per column, in column order.
#[derive(Debug, Clone)]
pub struct RowSet {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<RowCell>>,
}

impl ReturnColumn {
    /// This column's cell for one matched path.
    ///
    /// `row` holds the variables the path bound. A property that is absent,
    /// or stored as JSON null, is [`RowCell::Null`].
    pub fn cell(&self, row: &QueryRow) -> Result<RowCell> {
        let bound = row.values.get(&self.var).ok_or_else(|| {
            GrmError::Mapping(format!(
                "row column refers to {:?}, which the matched path does not bind",
                self.var
            ))
        })?;
        let scalar = |value: Option<&serde_json::Value>| match value {
            None | Some(serde_json::Value::Null) => RowCell::Null,
            Some(value) => RowCell::Scalar(value.clone()),
        };
        Ok(match (bound, &self.value) {
            (Value::Node(node), ColumnValue::Entity) => RowCell::Node(node.clone()),
            (Value::Rel(rel), ColumnValue::Entity) => RowCell::Rel(rel.clone()),
            (Value::Node(node), ColumnValue::Property(key)) => scalar(node.props.get(key)),
            (Value::Rel(rel), ColumnValue::Property(key)) => scalar(rel.props.get(key)),
            (Value::Node(node), ColumnValue::Id) => RowCell::Scalar(node.id.into()),
            (Value::Rel(rel), ColumnValue::Id) => RowCell::Scalar(rel.id.into()),
            (Value::Rel(rel), ColumnValue::StartId) => RowCell::Scalar(rel.from.into()),
            (Value::Rel(rel), ColumnValue::EndId) => RowCell::Scalar(rel.to.into()),
            (Value::Node(_), ColumnValue::StartId | ColumnValue::EndId) => {
                return Err(GrmError::Mapping(format!(
                    "row column asks for an endpoint of {:?}, which is not a relationship",
                    self.var
                )));
            }
            (Value::Scalar(_), _) => {
                return Err(GrmError::Mapping(format!(
                    "row column refers to {:?}, which is not a node or a relationship",
                    self.var
                )));
            }
        })
    }
}

impl GraphQuery {
    /// The cells of a [`Return::Row`] query for one matched path.
    pub fn project_row(&self, row: &QueryRow) -> Result<Vec<RowCell>> {
        let columns = self.row_columns().ok_or_else(|| {
            GrmError::Mapping("project_row needs a GraphQuery that returns a row".into())
        })?;
        columns.iter().map(|column| column.cell(row)).collect()
    }

    /// The output column names of a [`Return::Row`] query, in column order.
    /// Empty for a node or relationship return.
    pub fn column_names(&self) -> Vec<String> {
        self.row_columns()
            .unwrap_or_default()
            .iter()
            .map(ReturnColumn::output_name)
            .collect()
    }
}

impl QueryRow {
    /// The returned node or relationship. `None` for a [`Return::Row`]
    /// query, which has no single returned value; use
    /// [`GraphQuery::project_row`] for its cells.
    pub fn get_returned(&self, gq: &GraphQuery) -> Option<&Value> {
        match &gq.ret {
            Return::Node(var) | Return::Rel(var) => self.values.get(var),
            Return::Row(_) => None,
        }
    }

    pub fn contains_key(&self, v: &VarId) -> bool {
        self.values.contains_key(v)
    }

    pub fn get(&self, v: &VarId) -> Option<&KernelValue> {
        self.values.get(v)
    }

    pub fn keys(&self) -> impl Iterator<Item = &VarId> {
        self.values.keys()
    }
}
