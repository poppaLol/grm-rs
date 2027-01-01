//! Running a typed [`SelectRequest`] against the in-memory engine.
//!
//! The order of operations is fixed and is the contract documented on
//! [`crate::runtime::select`]: match every path that passes the filters, by
//! the typed comparison a find uses, sort the paths, project each to a row,
//! drop repeated rows when `distinct` is set, then offset, then limit. The
//! paths matched are bounded by the session's `max_select_paths`.
//!
//! An aggregated select (one with `aggregates`) matches its paths the same
//! way and under the same bound, then groups them: see [`aggregate`].

mod aggregate;

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, Hash, Hasher};

use serde_json::Value;

use super::{
    SessionState, SortDirection, anchor_evaluates_root_filter, apply_offset_limit,
    compare_optional_values, intern_labels, intern_name, matches_predicates, require_eq_predicate,
    session_predicate, session_sort_direction, session_traversal_direction,
    stored_node_from_kernel, stored_rel_from_kernel, typed_filters, typed_id_value_to_i64,
};
use crate::backend::{BoundedPaths, PathBounds};
use crate::dsl::{
    ColumnValue, CompareOp, GraphQuery, HopMatch, MatchClause, NodeMatch, PropertyFilter, QueryRow,
    Return, ReturnColumn, RowCell, VarGen, VarId,
};
use crate::runtime::value_typing::FieldOwner;
use crate::runtime::{
    SelectCell, SelectColumn, SelectColumnInfo, SelectColumnKind, SelectOrderBy, SelectRequest,
    SelectResponse,
};
use crate::{
    GrmError, Result, RuntimeNodeModel, RuntimeRelModel, RuntimeValueType, StoredNode, StoredRel,
};

use aggregate::{AggregatePlan, GroupOrderBy, GroupOrderKey, aggregate_rows, resolve_aggregates};

type TypedFilter = (String, CompareOp, Value);

/// The most paths a select may match unless the session says otherwise.
///
/// Matching, filtering and sorting a select's paths all happen before
/// `offset` and `limit` apply, so the rows returned do not bound the work.
/// This does. See [`SessionState::set_max_select_paths`].
///
/// The value keeps one select to a fraction of a second and a few hundred
/// megabytes. Measured with `examples/select_cost.rs` on an Apple M5 Pro, a
/// select of three small columns over two steps, sorted by two columns, took
/// 0.02 s and 48 MB at 10,000 paths, 0.23 s and 375 MB at 100,000, 0.63 s
/// and 950 MB at 250,000, and 2.6 s and 3.9 GB at 1,000,000. Memory is what
/// limits it: each matched path holds its own copy of every record on it.
pub const DEFAULT_MAX_SELECT_PATHS: usize = 100_000;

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

    /// Whether a record at this position with these props passes the
    /// position's filters.
    fn admits(&self, props: &BTreeMap<String, Value>) -> bool {
        self.filters.is_empty() || matches_predicates(props, &self.filters)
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
    /// `Some` for an aggregated select, whose `order` is then empty.
    aggregation: Option<Aggregation>,
}

/// What an aggregated select does with its matched paths.
struct Aggregation {
    /// The grouping columns: the request's `columns`.
    group_columns: Vec<ReturnColumn>,
    aggregates: Vec<AggregatePlan>,
    order: Vec<GroupOrderKey>,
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

        // Every filter is applied while the paths are matched, at the step
        // that reaches the record it reads, so the bound counts only paths
        // that are still candidates.
        let admit_root = |node: &StoredNode| plan.positions[0].admits(&node.props);
        let admit_step = |step: usize, edge: &StoredRel, end: &StoredNode| {
            plan.positions[1 + 2 * step].admits(&edge.props)
                && plan.positions[2 + 2 * step].admits(&end.props)
        };
        // Rows that are neither sorted nor made distinct come back in match
        // order, so the first `offset + limit` paths are all the answer
        // needs and matching may stop there.
        //
        // An aggregated select never stops early. Its limit counts groups,
        // and every matched path must be read to produce a group's totals:
        // stopping at `offset + limit` paths would return totals over part
        // of the data. So an aggregate is bounded only by `max_select_paths`,
        // and going over it fails the select like any other.
        let enough = match request.limit {
            Some(limit)
                if request.order.is_empty()
                    && !request.distinct
                    && request.aggregates.is_empty() =>
            {
                Some(request.offset.unwrap_or(0).saturating_add(limit))
            }
            _ => None,
        };
        let bounds = PathBounds {
            max_paths: Some(self.max_select_paths),
            enough,
            admit_root: Some(&admit_root),
            admit_step: Some(&admit_step),
        };

        let mut tx = self.client.transaction().await?;
        let matched = tx
            .tx_mut()?
            .execute_graph_paths_bounded(&plan.graph_query, bounds)
            .await?;
        tx.commit().await?;
        let mut paths = match matched {
            BoundedPaths::Matched(paths) => paths.rows,
            BoundedPaths::TooMany { step } => {
                return Err(too_many_paths(self.max_select_paths, step, &request));
            }
        };

        if let Some(aggregation) = &plan.aggregation {
            // `paths` is every matched path: the match above had no `enough`.
            // Offset and limit apply to the groups, after they are sorted.
            let rows = aggregate_rows(
                &paths,
                &aggregation.group_columns,
                &aggregation.aggregates,
                &aggregation.order,
            )?;
            return Ok(SelectResponse {
                columns: plan.columns,
                rows: apply_offset_limit(rows, request.offset, request.limit),
            });
        }

        if !plan.order.is_empty() {
            paths = sort_paths(paths, &plan.order)?;
        }

        let mut rows = Vec::with_capacity(paths.len());
        let mut seen = request.distinct.then(SeenRows::new);
        for path in &paths {
            let row = plan
                .graph_query
                .project_row(path)?
                .into_iter()
                .map(select_cell)
                .collect::<Vec<_>>();
            if let Some(seen) = &mut seen
                && !seen.is_first(&row, &rows)
            {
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

        let aggregated = !request.aggregates.is_empty();
        let (return_columns, mut columns) =
            resolve_columns(&request.columns, &names, &positions, aggregated)?;
        let aggregates = resolve_aggregates(&request.aggregates, &names, &positions, &mut columns)?;

        let mut order = Vec::with_capacity(request.order.len());
        let mut group_order = Vec::new();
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
                    if index >= return_columns.len() {
                        // The column of an aggregate, which comes after the
                        // grouping columns.
                        group_order.push(GroupOrderKey {
                            by: GroupOrderBy::Aggregate(index - return_columns.len()),
                            direction: session_sort_direction(term.direction),
                        });
                        continue;
                    }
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
            // One rule for both: a row that stands for several paths can
            // only be ordered by what all of those paths agree on, which is
            // what the row's own cells fix.
            if (request.distinct || aggregated)
                && !return_columns.iter().any(|column| {
                    column.var == value.var
                        && (column.value == ColumnValue::Entity || column.value == value.value)
                })
            {
                return Err(GrmError::Constraint(if aggregated {
                    "an aggregated select can only be ordered by what its rows hold: a column \
                     or an aggregate by its name, or a field of a node or edge it is grouped by"
                        .into()
                } else {
                    "a distinct select can only be ordered by what its rows hold: a column, or \
                     a field of a node or edge that is a column"
                        .into()
                }));
            }
            let direction = session_sort_direction(term.direction);
            if aggregated {
                group_order.push(GroupOrderKey {
                    by: GroupOrderBy::Grouped(value),
                    direction,
                });
            } else {
                order.push(OrderKey { value, direction });
            }
        }

        // The engine's row return needs a column. An aggregated select with
        // no grouping columns has none to give it, so it is given the root's
        // id, which nothing reads: the aggregates read the matched paths.
        let matched_columns = if return_columns.is_empty() {
            vec![ReturnColumn {
                var: root_var,
                value: ColumnValue::Id,
                name: None,
            }]
        } else {
            return_columns.clone()
        };
        let aggregation = aggregated.then_some(Aggregation {
            group_columns: return_columns,
            aggregates,
            order: group_order,
        });

        let graph_query = GraphQuery {
            matches,
            where_: vec![],
            ret: Return::Row(matched_columns),
            limit: None,
            offset: None,
        };
        graph_query.validate()?;

        Ok(SelectPlan {
            graph_query,
            positions,
            columns,
            order,
            aggregation,
        })
    }
}

/// The error for a select that matches more paths than the session allows.
fn too_many_paths(max: usize, step: usize, request: &SelectRequest) -> GrmError {
    let place = match step {
        0 => format!("more than {max} '{}' roots match", request.model),
        step => format!(
            "more than {max} paths reach '{}' at step {step}",
            request.steps[step - 1].end_model
        ),
    };
    let stops_early = if !request.aggregates.is_empty() {
        "offset and limit do not reduce it, because an aggregate reads every matched path to \
         produce its rows"
    } else if request.order.is_empty() && !request.distinct {
        "set a limit, which lets a select with no order stop at the rows it returns"
    } else {
        "offset and limit do not reduce it, because every path is matched before the rows are \
         sorted or made distinct"
    };
    GrmError::LimitExceeded(format!(
        "this select matches too many paths: {place}, and max_select_paths is {max}. No rows \
         are returned, because part of a result is not the result. To narrow the select, give \
         the root an id or a filter, or filter a step's edge or end; {stops_early}. Otherwise \
         raise max_select_paths."
    ))
}

fn resolve_columns(
    requested: &[SelectColumn],
    names: &Names,
    positions: &[Position],
    aggregated: bool,
) -> Result<(Vec<ReturnColumn>, Vec<SelectColumnInfo>)> {
    // An aggregated select may have no columns: it is then one group.
    if requested.is_empty() && !aggregated {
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

/// The rows a distinct select has kept so far, found by hash.
///
/// What makes two rows the same row is decided only by the equality of
/// [`SelectCell`]. The hash narrows the search to the kept rows that could be
/// equal, and each of those is then compared with that equality. The one
/// thing the hash must guarantee is that equal rows hash alike, which
/// [`hash_cell`] does by hashing no more than the equality looks at.
///
/// The hasher is seeded per select, so a caller cannot prepare values that
/// all land in one bucket.
struct SeenRows {
    hasher: RandomState,
    /// Hash of a row to the indexes, in the kept rows, of the rows with it.
    by_hash: HashMap<u64, Vec<usize>>,
}

impl SeenRows {
    fn new() -> Self {
        Self {
            hasher: RandomState::new(),
            by_hash: HashMap::new(),
        }
    }

    /// Whether `row` equals none of `kept`. A first row is remembered as the
    /// next kept row, so the caller must push it onto `kept`.
    fn is_first(&mut self, row: &[SelectCell], kept: &[Vec<SelectCell>]) -> bool {
        self.position(row, kept).is_none()
    }

    /// The index in `kept` of the row equal to `row`, or `None` when there
    /// is none. The row is then remembered as the next kept row, so the
    /// caller must push it onto `kept`.
    fn position(&mut self, row: &[SelectCell], kept: &[Vec<SelectCell>]) -> Option<usize> {
        let mut hasher = self.hasher.build_hasher();
        row.len().hash(&mut hasher);
        for cell in row {
            hash_cell(cell, &self.hasher, &mut hasher);
        }
        let same_hash = self.by_hash.entry(hasher.finish()).or_default();
        if let Some(&index) = same_hash.iter().find(|&&index| kept[index] == row) {
            return Some(index);
        }
        same_hash.push(kept.len());
        None
    }
}

/// Hash what the equality of [`SelectCell`] compares: the id of a node or an
/// edge, and the whole of a value.
fn hash_cell(cell: &SelectCell, build: &RandomState, hasher: &mut impl Hasher) {
    match cell {
        SelectCell::Node(node) => {
            0u8.hash(hasher);
            node.id.hash(hasher);
        }
        SelectCell::Edge(edge) => {
            1u8.hash(hasher);
            edge.id.hash(hasher);
        }
        SelectCell::Value(value) => {
            2u8.hash(hasher);
            hash_value(value, build, hasher);
        }
        SelectCell::Null => 3u8.hash(hasher),
    }
}

/// Hash a JSON value so that two values `serde_json` calls equal hash alike.
///
/// A number is hashed by `serde_json`'s own hash, which agrees with its
/// equality: `0.0` and `-0.0` are equal and hash alike, and an integer and a
/// float are never equal. The entries of an object are combined without
/// regard to their order, because the equality of two objects does not look
/// at it.
fn hash_value(value: &Value, build: &RandomState, hasher: &mut impl Hasher) {
    match value {
        Value::Null => 0u8.hash(hasher),
        Value::Bool(value) => {
            1u8.hash(hasher);
            value.hash(hasher);
        }
        Value::Number(number) => {
            2u8.hash(hasher);
            number.hash(hasher);
        }
        Value::String(text) => {
            3u8.hash(hasher);
            text.hash(hasher);
        }
        Value::Array(items) => {
            4u8.hash(hasher);
            items.len().hash(hasher);
            for item in items {
                hash_value(item, build, hasher);
            }
        }
        Value::Object(entries) => {
            5u8.hash(hasher);
            entries.len().hash(hasher);
            let mut combined = 0u64;
            for (key, value) in entries {
                let mut entry = build.build_hasher();
                key.hash(&mut entry);
                hash_value(value, build, &mut entry);
                combined = combined.wrapping_add(entry.finish());
            }
            combined.hash(hasher);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::*;

    /// Drop repeated rows the way a distinct select does.
    fn distinct_by_hash(rows: &[Vec<SelectCell>]) -> Vec<Vec<SelectCell>> {
        let mut seen = SeenRows::new();
        let mut kept = Vec::new();
        for row in rows {
            if seen.is_first(row, &kept) {
                kept.push(row.clone());
            }
        }
        kept
    }

    /// What distinct did before it hashed: compare each row with every row
    /// already kept. This is the definition the hashed version must match.
    fn distinct_by_comparison(rows: &[Vec<SelectCell>]) -> Vec<Vec<SelectCell>> {
        let mut kept: Vec<Vec<SelectCell>> = Vec::new();
        for row in rows {
            if !kept.contains(row) {
                kept.push(row.clone());
            }
        }
        kept
    }

    /// Rows compared cell for cell including the props of nodes and edges,
    /// which the equality of a cell leaves out: the kept row must be the
    /// first of its kind, not just one equal to it.
    fn exactly(rows: &[Vec<SelectCell>]) -> Vec<String> {
        rows.iter()
            .map(|row| serde_json::to_string(row).unwrap())
            .collect()
    }

    fn node(id: i64, name: &str) -> SelectCell {
        SelectCell::Node(StoredNode {
            id,
            labels: vec!["Thing".into()],
            props: [("name".to_string(), json!(name))].into(),
        })
    }

    fn edge(id: i64, from: i64, to: i64, note: &str) -> SelectCell {
        SelectCell::Edge(StoredRel {
            id,
            rel_type: "LINK".into(),
            from,
            to,
            props: [("note".to_string(), json!(note))].into(),
        })
    }

    fn value(value: Value) -> SelectCell {
        SelectCell::Value(value)
    }

    /// Cells chosen so that every pair is a case where "the same" could be
    /// argued either way.
    fn edge_case_cells() -> Vec<SelectCell> {
        let reordered: Value =
            serde_json::from_str(r#"{"value":"1.50","$grm_type":"decimal"}"#).unwrap();
        vec![
            SelectCell::Null,
            // A JSON null inside a value cell is not the null cell.
            value(Value::Null),
            value(json!(0.0)),
            value(json!(-0.0)),
            value(json!(0)),
            value(json!(1)),
            value(json!(1.0)),
            value(json!(-1)),
            value(json!(u64::MAX)),
            value(json!(i64::MIN)),
            value(json!(1e300)),
            value(json!(0.1 + 0.2)),
            value(json!(0.3)),
            value(json!(true)),
            value(json!(false)),
            value(json!("")),
            value(json!("1")),
            value(json!("true")),
            value(json!("a")),
            value(json!("A")),
            // Decimals of the same number and a different scale.
            value(json!({"$grm_type": "decimal", "value": "1.5"})),
            value(json!({"$grm_type": "decimal", "value": "1.50"})),
            value(reordered),
            // The same instant written with two offsets.
            value(json!({"$grm_type": "datetime", "value": "2026-10-09T10:00:00Z"})),
            value(json!({"$grm_type": "datetime", "value": "2026-10-09T10:00:00+00:00"})),
            value(json!({"$grm_type": "datetime", "value": "2026-10-09T12:00:00+02:00"})),
            // The same text under two types.
            value(json!({"$grm_type": "date", "value": "2026-10-09"})),
            value(json!({"$grm_type": "uuid", "value": "2026-10-09"})),
            value(json!([1, 2])),
            value(json!([2, 1])),
            value(json!([1, 2.0])),
            value(json!([])),
            value(json!({})),
            // A node and an edge are the same by id alone, and a node is
            // never the same as an edge.
            node(1, "one"),
            node(1, "one, renamed"),
            node(2, "one"),
            edge(1, 1, 2, "first"),
            edge(1, 5, 6, "first, moved"),
            edge(2, 1, 2, "first"),
        ]
    }

    #[test]
    fn equal_cells_hash_alike() {
        let cells = edge_case_cells();
        let build = RandomState::new();
        let hash = |cell: &SelectCell| {
            let mut hasher = build.build_hasher();
            hash_cell(cell, &build, &mut hasher);
            hasher.finish()
        };
        let mut equal_pairs = 0;
        for left in &cells {
            for right in &cells {
                if left == right {
                    equal_pairs += 1;
                    assert_eq!(hash(left), hash(right), "{left:?} and {right:?}");
                }
            }
        }
        // Every cell equals itself, and these are the pairs that are equal
        // without being identical: the two zeros, the decimal whose keys are
        // in another order, the two nodes with id 1 and the two edges with
        // id 1, each counted in both directions.
        assert_eq!(equal_pairs, cells.len() + 2 * 4);
    }

    #[test]
    fn the_equality_distinct_uses_is_the_one_it_always_used() {
        let equal = |left: Value, right: Value| value(left) == value(right);
        // Zero is zero whatever its sign.
        assert!(equal(json!(0.0), json!(-0.0)));
        // An integer and a float are different values even when they are the
        // same number, and so are decimals of different scale and one instant
        // written with two offsets. The comparison is of the stored JSON.
        assert!(!equal(json!(1), json!(1.0)));
        assert!(!equal(json!(0), json!(0.0)));
        assert!(!equal(
            json!({"$grm_type": "decimal", "value": "1.5"}),
            json!({"$grm_type": "decimal", "value": "1.50"})
        ));
        assert!(!equal(
            json!({"$grm_type": "datetime", "value": "2026-10-09T10:00:00Z"}),
            json!({"$grm_type": "datetime", "value": "2026-10-09T12:00:00+02:00"})
        ));
        assert!(SelectCell::Null == SelectCell::Null);
        assert!(SelectCell::Null != value(Value::Null));
        assert!(node(1, "one") == node(1, "one, renamed"));
        assert!(node(1, "one") != edge(1, 1, 2, "first"));
    }

    #[test]
    fn hashing_keeps_the_rows_that_comparing_kept() {
        let cells = edge_case_cells();

        // Every cell alone, twice over, so each has a repeat.
        let mut rows: Vec<Vec<SelectCell>> = cells.iter().map(|cell| vec![cell.clone()]).collect();
        rows.extend(cells.iter().rev().map(|cell| vec![cell.clone()]));
        // Every pair of cells, so equality is tested at both positions and a
        // row is not confused with the row of its cells swapped.
        for left in &cells {
            for right in &cells {
                rows.push(vec![left.clone(), right.clone()]);
            }
        }
        // Rows of different lengths, and the row with no cells.
        rows.push(vec![]);
        rows.push(vec![]);
        rows.push(vec![SelectCell::Null, SelectCell::Null, SelectCell::Null]);

        let hashed = distinct_by_hash(&rows);
        let compared = distinct_by_comparison(&rows);
        assert_eq!(exactly(&hashed), exactly(&compared));
        assert!(hashed.len() < rows.len());

        // The first of two equal rows is the one kept.
        let renamed = distinct_by_hash(&[vec![node(1, "one")], vec![node(1, "one, renamed")]]);
        assert_eq!(exactly(&renamed), exactly(&[vec![node(1, "one")]]));
        let zeros = distinct_by_hash(&[vec![value(json!(-0.0))], vec![value(json!(0.0))]]);
        assert_eq!(exactly(&zeros), exactly(&[vec![value(json!(-0.0))]]));
    }

    #[test]
    fn hashing_keeps_the_rows_that_comparing_kept_over_many_mixed_rows() {
        let cells = edge_case_cells();
        // A fixed pseudo-random sequence: the test is the same every run.
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        let rows: Vec<Vec<SelectCell>> = (0..4_000)
            .map(|_| (0..2).map(|_| cells[next(cells.len())].clone()).collect())
            .collect();
        let hashed = distinct_by_hash(&rows);
        assert_eq!(exactly(&hashed), exactly(&distinct_by_comparison(&rows)));
        assert!(hashed.len() > 100 && hashed.len() < rows.len());
    }

    /// 200,000 rows of which 100,000 are different. Comparing each row with
    /// every kept row is ten thousand million row comparisons: on the
    /// machine this was written on, 31 seconds in an optimised build and 330
    /// in the unoptimised build tests run in. Hashing took 0.13 seconds
    /// unoptimised. The bound sits between the two with a wide margin on
    /// both sides, so a slow runner does not fail it and the quadratic
    /// version cannot pass it.
    #[test]
    fn distinct_over_a_large_result_is_linear() {
        const ROWS: usize = 200_000;
        const DIFFERENT: usize = 100_000;
        let rows: Vec<Vec<SelectCell>> = (0..ROWS)
            .map(|index| {
                let key = index % DIFFERENT;
                vec![
                    value(json!(format!("project-{}", key % 1_000))),
                    value(json!(key / 1_000)),
                    SelectCell::Null,
                ]
            })
            .collect();

        let started = Instant::now();
        let kept = distinct_by_hash(&rows);
        let elapsed = started.elapsed();

        assert_eq!(kept.len(), DIFFERENT);
        assert_eq!(exactly(&kept), exactly(&rows[..DIFFERENT]));
        assert!(
            elapsed < Duration::from_secs(10),
            "distinct over {ROWS} rows took {elapsed:?}"
        );
    }
}
