//! Running a typed [`SelectRequest`] against the in-memory engine.
//!
//! The order of operations is fixed and is the contract documented on
//! [`crate::runtime::select`]: match every path, filter whole paths with the
//! typed comparison a find uses, sort the paths, project each to a row, drop
//! repeated rows when `distinct` is set, then offset, then limit.

use std::collections::BTreeMap;

use serde_json::Value;

use super::{
    SessionState, SortDirection, anchor_evaluates_root_filter, apply_offset_limit,
    compare_optional_values, intern_labels, intern_name, matches_predicates, require_eq_predicate,
    session_predicate, session_sort_direction, session_traversal_direction,
    stored_node_from_kernel, stored_rel_from_kernel, typed_filters, typed_id_value_to_i64,
};
use crate::dsl::{
    ColumnValue, CompareOp, GraphQuery, HopMatch, KernelValue, MatchClause, NodeMatch,
    PropertyFilter, QueryRow, Return, ReturnColumn, RowCell, VarGen, VarId,
};
use crate::runtime::value_typing::FieldOwner;
use crate::runtime::{
    SelectCell, SelectColumn, SelectColumnInfo, SelectColumnKind, SelectOrderBy, SelectRequest,
    SelectResponse,
};
use crate::{GrmError, Result, RuntimeNodeModel, RuntimeRelModel, RuntimeValueType};

type TypedFilter = (String, CompareOp, Value);

/// The model of one position of the chain.
enum PositionModel {
    Node(RuntimeNodeModel),
    Edge(RuntimeRelModel),
}

/// One position of the chain: the root, or a step's edge or end node.
struct Position {
    var: VarId,
    model: PositionModel,
    filters: Vec<TypedFilter>,
}

impl Position {
    /// The value a field name stands for at this position, with its type.
    ///
    /// A declared field comes first. Then the id, under `id` or the model's
    /// own id field name, and for an edge the ids of its endpoints.
    fn value_of(&self, field: &str) -> Result<(ColumnValue, RuntimeValueType)> {
        let (declared, id_field_name, kind, name) = match &self.model {
            PositionModel::Node(model) => (
                model.field(field),
                &model.id_field_name,
                "model",
                &model.name,
            ),
            PositionModel::Edge(model) => (
                model.field(field),
                &model.id_field_name,
                "link",
                &model.name,
            ),
        };
        if let Some(declared) = declared {
            return Ok((
                ColumnValue::Property(declared.name.clone()),
                declared.value_type,
            ));
        }
        if field == "id" || field == id_field_name {
            return Ok((ColumnValue::Id, RuntimeValueType::Int));
        }
        if matches!(self.model, PositionModel::Edge(_)) {
            match field {
                "from" => return Ok((ColumnValue::StartId, RuntimeValueType::Int)),
                "to" => return Ok((ColumnValue::EndId, RuntimeValueType::Int)),
                _ => {}
            }
        }
        Err(GrmError::Constraint(format!(
            "unknown field '{field}' for {kind} '{name}'"
        )))
    }

    fn entity_kind(&self) -> SelectColumnKind {
        match &self.model {
            PositionModel::Node(model) => SelectColumnKind::Node {
                model: model.name.clone(),
            },
            PositionModel::Edge(model) => SelectColumnKind::Edge {
                model: model.name.clone(),
            },
        }
    }

    /// Whether the path's record at this position passes its filters.
    fn admits(&self, row: &QueryRow) -> bool {
        if self.filters.is_empty() {
            return true;
        }
        match row.values.get(&self.var) {
            Some(KernelValue::Node(node)) => matches_predicates(&node.props, &self.filters),
            Some(KernelValue::Rel(rel)) => matches_predicates(&rel.props, &self.filters),
            _ => false,
        }
    }
}

/// The names a request may use for its positions, in the order they are
/// listed in an error.
struct Names {
    listed: Vec<String>,
    position: BTreeMap<String, usize>,
}

impl Names {
    fn new() -> Self {
        Self {
            listed: Vec::new(),
            position: BTreeMap::new(),
        }
    }

    fn define(&mut self, name: String, position: usize) {
        self.listed.push(name.clone());
        self.position.insert(name, position);
    }

    fn define_alias(&mut self, alias: &Option<String>, position: usize) -> Result<()> {
        let Some(alias) = alias else {
            return Ok(());
        };
        validate_alias(alias)?;
        if self.position.contains_key(alias) {
            return Err(GrmError::Constraint(format!(
                "duplicate alias '{alias}': each position of a select needs its own name"
            )));
        }
        self.define(alias.clone(), position);
        Ok(())
    }

    fn resolve(&self, name: &str, used_by: &str) -> Result<usize> {
        self.position.get(name).copied().ok_or_else(|| {
            GrmError::Constraint(format!(
                "unknown name '{name}' in {used_by}; this select defines: {}",
                self.listed.join(", ")
            ))
        })
    }
}

/// `root`, `edge`, `end`, and `edge` or `end` followed by digits.
fn is_default_name(name: &str) -> bool {
    if name == "root" {
        return true;
    }
    ["edge", "end"].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| rest.chars().all(|ch| ch.is_ascii_digit()))
    })
}

fn validate_alias(alias: &str) -> Result<()> {
    let mut chars = alias.chars();
    let starts_well = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_');
    if !starts_well || !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
        return Err(GrmError::Constraint(format!(
            "invalid alias '{alias}': an alias is a letter or underscore followed by letters, \
             digits or underscores"
        )));
    }
    if is_default_name(alias) {
        return Err(GrmError::Constraint(format!(
            "alias '{alias}' is a default name; default names (root, edge, end, edgeN, endN) \
             cannot be used as aliases"
        )));
    }
    Ok(())
}

/// One resolved order term: a value of a position, and the direction.
struct OrderKey {
    value: ReturnColumn,
    direction: SortDirection,
}

struct SelectPlan {
    graph_query: GraphQuery,
    positions: Vec<Position>,
    columns: Vec<SelectColumnInfo>,
    order: Vec<OrderKey>,
}

impl SessionState {
    /// Run a typed select and return its rows.
    ///
    /// See [`crate::runtime::select`] for what a select means: the names of
    /// the positions of the traversal, the order of operations, null cells
    /// and how nulls sort. Nothing is written, and a select needs the same
    /// read access as a find over the same models.
    pub async fn select(&self, request: SelectRequest) -> Result<SelectResponse> {
        let plan = self.plan_select(&request)?;

        let mut tx = self.client.transaction().await?;
        let paths = tx.tx_mut()?.execute_graph_paths(&plan.graph_query).await?;
        tx.commit().await?;

        let mut paths = paths
            .rows
            .into_iter()
            .filter(|row| plan.positions.iter().all(|position| position.admits(row)))
            .collect::<Vec<_>>();

        if !plan.order.is_empty() {
            paths = sort_paths(paths, &plan.order)?;
        }

        let mut rows = Vec::with_capacity(paths.len());
        for path in &paths {
            let row = plan
                .graph_query
                .project_row(path)?
                .into_iter()
                .map(select_cell)
                .collect::<Vec<_>>();
            // Repeated rows are few in practice and cells have no total
            // order to hash or sort by, so the first of each is found by
            // comparing with the rows already kept.
            if request.distinct && rows.contains(&row) {
                continue;
            }
            rows.push(row);
        }

        Ok(SelectResponse {
            columns: plan.columns,
            rows: apply_offset_limit(rows, request.offset, request.limit),
        })
    }

    fn plan_select(&self, request: &SelectRequest) -> Result<SelectPlan> {
        let root_model = self
            .catalog
            .get_node_model(&request.model)
            .ok_or(GrmError::NotFound)?
            .clone();

        // The root's id may be given as the `id` of the request or as an
        // equality filter on the id, as in a find.
        let mut id_filter = request.id;
        let mut root_predicates = Vec::new();
        for predicate in &request.predicates {
            if predicate.field == "id" || predicate.field == root_model.id_field_name {
                require_eq_predicate(predicate, "backend id filter")?;
                id_filter = Some(typed_id_value_to_i64(
                    &predicate.value,
                    self.node_id_type(),
                    &predicate.field,
                )?);
                continue;
            }
            root_predicates.push(session_predicate(predicate));
        }
        let root_filters = typed_filters(FieldOwner::model(&root_model), &root_predicates)?;

        let mut vars = VarGen::default();
        let root_var = vars.fresh();
        let mut names = Names::new();
        names.define("root".to_string(), 0);

        // Only the root filters the engine evaluates as the typed comparison
        // does go into the anchor. Every filter is applied to the paths.
        let mut matches = vec![MatchClause::Node(NodeMatch {
            var: root_var,
            labels: intern_labels(&root_model.label),
            id_filter,
            property_filters: root_filters
                .iter()
                .filter(|(_, op, value)| anchor_evaluates_root_filter(*op, value))
                .map(|(key, op, value)| PropertyFilter {
                    // `key` is a declared field: `typed_filters` refuses any
                    // other name.
                    key: intern_name(key),
                    op: *op,
                    value: value.clone(),
                })
                .collect(),
        })];

        let mut current_var = root_var;
        let mut current_model = root_model.clone();
        let mut positions = vec![Position {
            var: root_var,
            model: PositionModel::Node(root_model),
            filters: root_filters,
        }];

        for (index, step) in request.steps.iter().enumerate() {
            let direction = session_traversal_direction(step.direction);
            let (end_model, rel_model) = self.resolve_traversal_step_models(
                &current_model,
                direction,
                step.edge_model.as_deref(),
                &step.end_model,
            )?;
            let rel_model = rel_model.ok_or_else(|| {
                GrmError::Constraint(format!(
                    "no link connects {} to {} in the requested direction",
                    current_model.name, end_model.name
                ))
            })?;

            let edge_filters = typed_filters(
                FieldOwner::link(&rel_model),
                &step
                    .edge_predicates
                    .iter()
                    .map(session_predicate)
                    .collect::<Vec<_>>(),
            )?;
            let end_filters = typed_filters(
                FieldOwner::model(&end_model),
                &step
                    .end_predicates
                    .iter()
                    .map(session_predicate)
                    .collect::<Vec<_>>(),
            )?;

            let rel_var = vars.fresh();
            let end_var = vars.fresh();
            let end_labels = intern_labels(&end_model.label);
            matches.push(MatchClause::Hop(HopMatch {
                start: current_var,
                rel_type: Some(intern_name(&rel_model.rel_type)),
                rel_var,
                dir: direction,
                end: end_var,
                end_labels,
            }));
            matches.push(MatchClause::Node(NodeMatch {
                var: end_var,
                labels: end_labels,
                id_filter: None,
                property_filters: vec![],
            }));

            names.define(format!("edge{}", index + 1), positions.len());
            positions.push(Position {
                var: rel_var,
                model: PositionModel::Edge(rel_model),
                filters: edge_filters,
            });
            names.define(format!("end{}", index + 1), positions.len());
            positions.push(Position {
                var: end_var,
                model: PositionModel::Node(end_model.clone()),
                filters: end_filters,
            });

            current_var = end_var;
            current_model = end_model;
        }

        // `edge` and `end` are the last step, as in a find's filters.
        if !request.steps.is_empty() {
            names.define("edge".to_string(), positions.len() - 2);
            names.define("end".to_string(), positions.len() - 1);
        }

        names.define_alias(&request.alias, 0)?;
        for (index, step) in request.steps.iter().enumerate() {
            names.define_alias(&step.edge_alias, 1 + 2 * index)?;
            names.define_alias(&step.end_alias, 2 + 2 * index)?;
        }

        let (return_columns, columns) = resolve_columns(&request.columns, &names, &positions)?;

        let mut order = Vec::with_capacity(request.order.len());
        for term in &request.order {
            let value = match &term.by {
                SelectOrderBy::Column(name) => {
                    let Some(index) = columns.iter().position(|column| &column.name == name) else {
                        return Err(GrmError::Constraint(format!(
                            "unknown order column '{name}'; the columns are: {}",
                            columns
                                .iter()
                                .map(|column| column.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )));
                    };
                    if return_columns[index].value == ColumnValue::Entity {
                        return Err(GrmError::Constraint(format!(
                            "cannot order by column '{name}': it holds whole nodes or edges; \
                             order by one of its fields"
                        )));
                    }
                    return_columns[index].clone()
                }
                SelectOrderBy::Field { var, field } => {
                    let position = &positions[names.resolve(var, "the order")?];
                    let (value, _) = position.value_of(field)?;
                    ReturnColumn {
                        var: position.var,
                        value,
                        name: None,
                    }
                }
            };
            if request.distinct
                && !return_columns.iter().any(|column| {
                    column.var == value.var
                        && (column.value == ColumnValue::Entity || column.value == value.value)
                })
            {
                return Err(GrmError::Constraint(
                    "a distinct select can only be ordered by what its rows hold: a column, or \
                     a field of a node or edge that is a column"
                        .into(),
                ));
            }
            order.push(OrderKey {
                value,
                direction: session_sort_direction(term.direction),
            });
        }

        let graph_query = GraphQuery {
            matches,
            where_: vec![],
            ret: Return::Row(return_columns),
            limit: None,
            offset: None,
        };
        graph_query.validate()?;

        Ok(SelectPlan {
            graph_query,
            positions,
            columns,
            order,
        })
    }
}

fn resolve_columns(
    requested: &[SelectColumn],
    names: &Names,
    positions: &[Position],
) -> Result<(Vec<ReturnColumn>, Vec<SelectColumnInfo>)> {
    if requested.is_empty() {
        return Err(GrmError::Constraint(
            "a select needs at least one column".into(),
        ));
    }
    let mut return_columns = Vec::with_capacity(requested.len());
    let mut columns: Vec<SelectColumnInfo> = Vec::with_capacity(requested.len());
    for (index, column) in requested.iter().enumerate() {
        let position = &positions[names.resolve(&column.var, &format!("column {}", index + 1))?];
        let (value, kind) = match &column.field {
            None => (ColumnValue::Entity, position.entity_kind()),
            Some(field) => {
                let (value, value_type) = position.value_of(field)?;
                (value, SelectColumnKind::Value { value_type })
            }
        };
        let name = column.output_name();
        if name.is_empty() {
            return Err(GrmError::Constraint(format!(
                "column {} has an empty name",
                index + 1
            )));
        }
        if columns.iter().any(|known| known.name == name) {
            return Err(GrmError::Constraint(format!(
                "duplicate column name '{name}': give one of the columns its own name"
            )));
        }
        return_columns.push(ReturnColumn {
            var: position.var,
            value,
            name: Some(name.clone()),
        });
        columns.push(SelectColumnInfo { name, kind });
    }
    Ok((return_columns, columns))
}

/// Stable sort of the matched paths by the order terms. A missing value
/// sorts after every present one, and a descending term reverses the whole
/// comparison, so nulls come last ascending and first descending: the rule a
/// find follows for records that lack the order field.
fn sort_paths(paths: Vec<QueryRow>, order: &[OrderKey]) -> Result<Vec<QueryRow>> {
    let mut keyed = Vec::with_capacity(paths.len());
    for path in paths {
        let mut keys = Vec::with_capacity(order.len());
        for term in order {
            keys.push(match term.value.cell(&path)? {
                RowCell::Scalar(value) => Some(value),
                _ => None,
            });
        }
        keyed.push((keys, path));
    }
    keyed.sort_by(|(left, _), (right, _)| {
        for (term, (left, right)) in order.iter().zip(left.iter().zip(right)) {
            let ordering = compare_optional_values(left.as_ref(), right.as_ref());
            let ordering = match term.direction {
                SortDirection::Asc => ordering,
                SortDirection::Desc => ordering.reverse(),
            };
            if ordering != std::cmp::Ordering::Equal {
                return ordering;
            }
        }
        std::cmp::Ordering::Equal
    });
    Ok(keyed.into_iter().map(|(_, path)| path).collect())
}

fn select_cell(cell: RowCell) -> SelectCell {
    match cell {
        RowCell::Node(node) => SelectCell::Node(stored_node_from_kernel(&node)),
        RowCell::Rel(rel) => SelectCell::Edge(stored_rel_from_kernel(&rel)),
        RowCell::Scalar(value) => SelectCell::Value(value),
        RowCell::Null => SelectCell::Null,
    }
}
