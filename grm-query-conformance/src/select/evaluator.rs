//! The reference evaluator for select.
//!
//! As naive as the find evaluator and, like it, sharing no code with the
//! engine. It is the statement of what the right answer is, so keep it simple
//! enough to check by reading. The order of operations is fixed:
//!
//! 1. enumerate every path for the steps;
//! 2. filter whole paths (the root's filters and every step's edge and end
//!    filters);
//! 3. stable sort the paths by the order terms;
//! 4. project each path to a row of cells;
//! 5. with `distinct`, drop a row equal to an earlier one;
//! 6. offset, then limit.
//!
//! Rules. There is one row per path: nothing is deduplicated unless
//! `distinct` is set. A field a record does not hold is a null cell. A
//! missing value sorts last ascending and first descending. Direction `both`
//! yields a self-loop once, and a relationship may repeat across hops. The
//! filter rules are the find evaluator's.
//!
//! Names. The root is `root`. Step `n`, counting from 1, has the edge
//! `edge<n>` and the end node `end<n>`; `edge` and `end` are the last step.
//! Any position may also have an alias: a letter or underscore, then letters,
//! digits or underscores; not a default name; not used twice.
//!
//! Fields. A column or an order term names a declared field, or the record's
//! id (`id`, or the model's id field), or for an edge `from` and `to`. An id
//! is compared across backends as the `key` of the record it identifies, and
//! ids ascend in the order the reference graph lists its records, which is
//! the order they are created in.
//!
//! With `distinct`, an order term must be fixed by the row: a column, or a
//! field of a position whose whole node or edge is a column.
//!
//! Aggregation (ADR 0017 step 2). A select with aggregates replaces steps 3
//! to 5: the filtered paths are put into groups, and there is one row per
//! group. The rules are written out on [`aggregated_table`].

use std::cmp::Ordering;

use crate::evaluator::{Outcome, check_filters, compare, connects, duration_nanos, matches};
use crate::graph::{EdgeModel, Field, Graph};
use crate::query::Dir;
use crate::select::query::{AggregateFn, Cell, OrderBy, Row, SelectQuery};
use crate::value::{Kind, Val};

#[derive(Debug, Clone, PartialEq)]
pub enum SelectOutcome {
    Rows(Table),
    /// The query must be rejected.
    Error(String),
    /// The project has not decided what this query means.
    Undecided(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub columns: Vec<String>,
    /// The whole result before paging, split into runs of rows the `order`
    /// cannot tell apart. With no `order` it is one run. Any order inside a
    /// run is a right answer.
    pub groups: Vec<Vec<Row>>,
    /// The result after paging, with ties in the evaluator's own order.
    pub rows: Vec<Row>,
}

/// One position of the chain: the root, or a step's edge or end node.
struct Position<'a> {
    is_edge: bool,
    model: &'a str,
    id_field: &'a str,
    fields: &'a [Field],
}

/// What a column or an order term takes from a position.
#[derive(Clone, PartialEq)]
enum Pick {
    Whole,
    Field(String),
    Id,
    From,
    To,
}

/// A sort key. Ids rank by where the graph lists the record.
#[derive(Clone)]
enum Key {
    Missing,
    Value(Val),
    Rank(usize),
}

/// Keys in ascending order. A missing value is greater than a present one,
/// so it comes last ascending and, because descending reverses the whole
/// comparison, first descending.
fn compare_keys(left: &Key, right: &Key) -> Ordering {
    match (left, right) {
        (Key::Value(left), Key::Value(right)) => compare(left, right).unwrap_or(Ordering::Equal),
        (Key::Rank(left), Key::Rank(right)) => left.cmp(right),
        (Key::Missing, Key::Missing) => Ordering::Equal,
        (Key::Missing, _) => Ordering::Greater,
        (_, Key::Missing) => Ordering::Less,
        _ => Ordering::Equal,
    }
}

/// What an order term sorts by.
enum OrderTerm {
    /// A value read from a path.
    Path(usize, Pick),
    /// The result of the aggregate at this index.
    Aggregate(usize),
}

/// One aggregate, resolved: its function, and what it reads from a path.
/// `None` is the count of paths.
struct Aggregation {
    function: AggregateFn,
    reads: Option<(usize, Pick)>,
    /// The declared kind of the field it reads, when it reads a field.
    kind: Option<Kind>,
}

pub fn evaluate_select(graph: &Graph, query: &SelectQuery) -> SelectOutcome {
    match evaluate_inner(graph, query) {
        Ok(table) => SelectOutcome::Rows(table),
        Err(Outcome::Undecided(why)) => SelectOutcome::Undecided(why),
        Err(Outcome::TypeError(why)) => SelectOutcome::Error(why),
        Err(Outcome::Rows(_)) => unreachable!("an error is never rows"),
    }
}

fn error<T>(message: impl Into<String>) -> Result<T, Outcome> {
    Err(Outcome::TypeError(message.into()))
}

fn is_default_name(name: &str) -> bool {
    name == "root"
        || ["edge", "end"].iter().any(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|rest| rest.chars().all(|ch| ch.is_ascii_digit()))
        })
}

fn is_well_formed_alias(alias: &str) -> bool {
    let mut chars = alias.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn pick(position: &Position, field: &str) -> Result<Pick, Outcome> {
    if position.fields.iter().any(|known| known.name == field) {
        return Ok(Pick::Field(field.to_string()));
    }
    if field == "id" || field == position.id_field {
        return Ok(Pick::Id);
    }
    match field {
        "from" if position.is_edge => Ok(Pick::From),
        "to" if position.is_edge => Ok(Pick::To),
        _ => error(format!("unknown field {field} of {}", position.model)),
    }
}

fn evaluate_inner(graph: &Graph, query: &SelectQuery) -> Result<Table, Outcome> {
    let Some(root_model) = graph.node_model(&query.root) else {
        return error(format!("unknown model {}", query.root));
    };

    // The positions of the chain and the one link each step follows.
    let mut positions = vec![Position {
        is_edge: false,
        model: root_model.name,
        id_field: root_model.id_field,
        fields: &root_model.fields,
    }];
    let mut step_links: Vec<&EdgeModel> = Vec::new();
    let mut current = root_model;
    for step in &query.steps {
        let Some(end_model) = graph.node_model(&step.end) else {
            return error(format!("unknown model {}", step.end));
        };
        let links = graph
            .edge_models
            .iter()
            .filter(|link| step.link.as_deref().is_none_or(|name| name == link.name))
            .filter(|link| connects(link, current.name, end_model.name, step.dir))
            .collect::<Vec<_>>();
        let [link] = links[..] else {
            return error("a step needs exactly one link between its models");
        };
        step_links.push(link);
        positions.push(Position {
            is_edge: true,
            model: link.name,
            id_field: link.id_field,
            fields: &link.fields,
        });
        positions.push(Position {
            is_edge: false,
            model: end_model.name,
            id_field: end_model.id_field,
            fields: &end_model.fields,
        });
        current = end_model;
    }

    check_filters(&query.root_filters, positions[0].fields)?;
    for (index, step) in query.steps.iter().enumerate() {
        check_filters(&step.edge_filters, positions[1 + 2 * index].fields)?;
        check_filters(&step.end_filters, positions[2 + 2 * index].fields)?;
    }

    // Names: the defaults, then the aliases.
    let mut names: Vec<(String, usize)> = vec![("root".to_string(), 0)];
    for index in 0..query.steps.len() {
        names.push((format!("edge{}", index + 1), 1 + 2 * index));
        names.push((format!("end{}", index + 1), 2 + 2 * index));
    }
    if !query.steps.is_empty() {
        names.push(("edge".to_string(), positions.len() - 2));
        names.push(("end".to_string(), positions.len() - 1));
    }
    let mut aliases = vec![(&query.root_alias, 0)];
    for (index, step) in query.steps.iter().enumerate() {
        aliases.push((&step.edge_alias, 1 + 2 * index));
        aliases.push((&step.end_alias, 2 + 2 * index));
    }
    for (alias, position) in aliases {
        let Some(alias) = alias else { continue };
        if !is_well_formed_alias(alias) {
            return error(format!("malformed alias {alias:?}"));
        }
        if is_default_name(alias) {
            return error(format!("the alias {alias} is a default name"));
        }
        if names.iter().any(|(name, _)| name == alias) {
            return error(format!("the alias {alias} is used twice"));
        }
        names.push((alias.clone(), position));
    }
    let position_of = |name: &str| {
        names
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, position)| *position)
            .ok_or_else(|| Outcome::TypeError(format!("unknown name {name}")))
    };

    // Columns.
    let aggregated = !query.aggregates.is_empty();
    if query.columns.is_empty() && !aggregated {
        return error("a select needs a column");
    }
    let mut columns: Vec<(String, usize, Pick)> = Vec::new();
    for column in &query.columns {
        let position = position_of(&column.var)?;
        let picked = match &column.field {
            None => Pick::Whole,
            Some(field) => pick(&positions[position], field)?,
        };
        let name = column.output_name();
        if name.is_empty() {
            return error("a column has an empty name");
        }
        if columns.iter().any(|(known, _, _)| *known == name) {
            return error(format!("two columns are called {name}"));
        }
        columns.push((name, position, picked));
    }

    // Aggregates. Their columns come after the grouping columns, and a name
    // is used once across both.
    let mut aggregations: Vec<Aggregation> = Vec::new();
    let mut aggregate_names: Vec<String> = Vec::new();
    for aggregate in &query.aggregates {
        let function = aggregate.function;
        let (reads, kind) = match (&aggregate.var, &aggregate.field) {
            (None, None) if function == AggregateFn::Count => (None, None),
            (None, _) => return error("only a count may read nothing, and it reads no field"),
            (Some(var), None) => {
                if !matches!(function, AggregateFn::Count | AggregateFn::CountDistinct) {
                    return error("only a count reads a whole node or edge");
                }
                (Some((position_of(var)?, Pick::Whole)), None)
            }
            (Some(var), Some(field)) => {
                let position = position_of(var)?;
                let picked = pick(&positions[position], field)?;
                // An id is an int; a declared field has its declared kind.
                let kind = match &picked {
                    Pick::Field(name) => positions[position]
                        .fields
                        .iter()
                        .find(|known| known.name == name)
                        .map(|known| known.kind),
                    _ => Some(Kind::Int),
                };
                (Some((position, picked)), kind)
            }
        };
        let takes = match function {
            AggregateFn::Sum => &[Kind::Int, Kind::Float, Kind::Decimal, Kind::Duration][..],
            AggregateFn::Avg => &[Kind::Int, Kind::Float][..],
            _ => &Kind::ALL[..],
        };
        if kind.is_some_and(|kind| !takes.contains(&kind)) {
            return error(format!(
                "{} does not take a {} field",
                function.keyword(),
                kind.map_or("", Kind::keyword)
            ));
        }
        let name = aggregate.output_name();
        if name.is_empty() {
            return error("an aggregate has an empty name");
        }
        if columns.iter().any(|(known, _, _)| *known == name) || aggregate_names.contains(&name) {
            return error(format!("two columns are called {name}"));
        }
        aggregate_names.push(name);
        aggregations.push(Aggregation {
            function,
            reads,
            kind,
        });
    }

    // Order terms.
    let mut order: Vec<(OrderTerm, bool)> = Vec::new();
    for term in &query.order {
        let (position, picked) = match &term.by {
            OrderBy::Column(name) => {
                if let Some(index) = aggregate_names.iter().position(|known| known == name) {
                    order.push((OrderTerm::Aggregate(index), term.desc));
                    continue;
                }
                let Some((_, position, picked)) =
                    columns.iter().find(|(known, _, _)| known == name)
                else {
                    return error(format!("unknown order column {name}"));
                };
                if *picked == Pick::Whole {
                    return error(format!("the order column {name} is a whole node or edge"));
                }
                (*position, picked.clone())
            }
            OrderBy::Field { var, field } => {
                let position = position_of(var)?;
                (position, pick(&positions[position], field)?)
            }
        };
        let fixed_by_the_row = columns.iter().any(|(_, column_position, column_pick)| {
            *column_position == position && (*column_pick == Pick::Whole || *column_pick == picked)
        });
        // A row that stands for several paths, because the select is
        // distinct or aggregated, is ordered only by what those paths share.
        if (query.distinct || aggregated) && !fixed_by_the_row {
            return error(if aggregated {
                "an aggregated select is ordered by something its rows do not hold"
            } else {
                "a distinct select is ordered by something its rows do not hold"
            });
        }
        order.push((OrderTerm::Path(position, picked), term.desc));
    }

    // 1. Every path: the root node, then an edge and a node for each step.
    let mut paths = (0..graph.nodes.len())
        .filter(|&node| graph.nodes[node].model == root_model.name)
        .map(|node| vec![node])
        .collect::<Vec<_>>();
    for (step, link) in query.steps.iter().zip(&step_links) {
        let mut longer = Vec::new();
        for path in &paths {
            let here = *path.last().expect("a path starts at its root");
            for (edge_index, edge) in graph.edges.iter().enumerate() {
                if edge.model != link.name {
                    continue;
                }
                let from = graph.node_index(edge.from);
                let to = graph.node_index(edge.to);
                // A self-loop has `from == to == here` and is taken once.
                let neighbour = match step.dir {
                    Dir::Out if from == here => Some(to),
                    Dir::In if to == here => Some(from),
                    Dir::Both if from == here => Some(to),
                    Dir::Both if to == here => Some(from),
                    _ => None,
                };
                if let Some(neighbour) = neighbour
                    && graph.nodes[neighbour].model == step.end
                {
                    let mut extended = path.clone();
                    extended.push(edge_index);
                    extended.push(neighbour);
                    longer.push(extended);
                }
            }
        }
        paths = longer;
    }

    // 2. Filter whole paths.
    paths.retain(|path| {
        matches(&graph.nodes[path[0]].props, &query.root_filters)
            && query.steps.iter().enumerate().all(|(index, step)| {
                matches(&graph.edges[path[1 + 2 * index]].props, &step.edge_filters)
                    && matches(&graph.nodes[path[2 + 2 * index]].props, &step.end_filters)
            })
    });

    // 3. Stable sort the paths.
    let key = |path: &[usize], position: usize, picked: &Pick| -> Key {
        let record = path[position];
        if positions[position].is_edge {
            let edge = &graph.edges[record];
            match picked {
                Pick::Field(field) => edge
                    .props
                    .get(field.as_str())
                    .map_or(Key::Missing, |value| Key::Value(value.clone())),
                Pick::Id => Key::Rank(record),
                Pick::From => Key::Rank(graph.node_index(edge.from)),
                Pick::To => Key::Rank(graph.node_index(edge.to)),
                Pick::Whole => unreachable!("an order term is never a whole record"),
            }
        } else {
            match picked {
                Pick::Field(field) => graph.nodes[record]
                    .props
                    .get(field.as_str())
                    .map_or(Key::Missing, |value| Key::Value(value.clone())),
                Pick::Id => Key::Rank(record),
                _ => unreachable!("a node has only fields and an id"),
            }
        }
    };
    let by_order = |left: &Vec<usize>, right: &Vec<usize>| {
        for (term, desc) in &order {
            // Only an aggregated select has a term that is not read from a
            // path, and it does not sort its paths.
            let OrderTerm::Path(position, picked) = term else {
                continue;
            };
            let ascending = compare_keys(
                &key(left, *position, picked),
                &key(right, *position, picked),
            );
            let ordering = if *desc {
                ascending.reverse()
            } else {
                ascending
            };
            if ordering != Ordering::Equal {
                return ordering;
            }
        }
        Ordering::Equal
    };
    if !aggregated {
        paths.sort_by(by_order);
    }

    // 4. Project each path to a row.
    let cell = |path: &[usize], position: usize, picked: &Pick| -> Cell {
        let record = path[position];
        let value =
            |value: Option<&Val>| value.map_or(Cell::Null, |value| Cell::Value(value.clone()));
        if positions[position].is_edge {
            let edge = &graph.edges[record];
            match picked {
                Pick::Whole => Cell::Edge(edge.key.to_string()),
                Pick::Field(field) => value(edge.props.get(field.as_str())),
                Pick::Id => Cell::Id(edge.key.to_string()),
                Pick::From => Cell::Id(edge.from.to_string()),
                Pick::To => Cell::Id(edge.to.to_string()),
            }
        } else {
            let node = &graph.nodes[record];
            match picked {
                Pick::Whole => Cell::Node(node.key.to_string()),
                Pick::Field(field) => value(node.props.get(field.as_str())),
                Pick::Id => Cell::Id(node.key.to_string()),
                _ => unreachable!("a node has only fields and an id"),
            }
        }
    };
    if aggregated {
        let mut names = columns
            .iter()
            .map(|(name, _, _)| name.clone())
            .collect::<Vec<_>>();
        names.extend(aggregate_names);
        let group_by = columns
            .iter()
            .map(|(_, position, picked)| (*position, picked.clone()))
            .collect::<Vec<_>>();
        return aggregated_table(
            query,
            &paths,
            names,
            &group_by,
            &aggregations,
            &order,
            &cell,
            &key,
        );
    }

    let mut kept: Vec<(&Vec<usize>, Row)> = Vec::new();
    for path in &paths {
        let row = columns
            .iter()
            .map(|(_, position, picked)| cell(path, *position, picked))
            .collect::<Row>();
        // 5. With `distinct`, drop a row equal to an earlier one.
        if query.distinct && kept.iter().any(|(_, earlier)| same_row(earlier, &row)) {
            continue;
        }
        kept.push((path, row));
    }

    let mut groups: Vec<Vec<Row>> = Vec::new();
    for (index, (path, row)) in kept.iter().enumerate() {
        let tied =
            index > 0 && (order.is_empty() || by_order(kept[index - 1].0, path) == Ordering::Equal);
        if tied {
            groups.last_mut().expect("a run is open").push(row.clone());
        } else {
            groups.push(vec![row.clone()]);
        }
    }

    // 6. Offset, then limit.
    let rows = kept
        .iter()
        .skip(query.offset.unwrap_or(0))
        .take(query.limit.unwrap_or(usize::MAX))
        .map(|(_, row)| row.clone())
        .collect();
    Ok(Table {
        columns: columns.into_iter().map(|(name, _, _)| name).collect(),
        groups,
        rows,
    })
}

/// Two cells hold the same thing: the same node, edge or id, values that
/// compare equal, or two nulls.
pub fn same_cell(left: &Cell, right: &Cell) -> bool {
    match (left, right) {
        (Cell::Value(left), Cell::Value(right)) => compare(left, right) == Some(Ordering::Equal),
        _ => left == right,
    }
}

pub fn same_row(left: &[Cell], right: &[Cell]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| same_cell(left, right))
}

/// One row of an aggregated select: its cells, the sort key of each of its
/// aggregates, and the first path of its group.
type GroupRow<'a> = (Row, Vec<Key>, Option<&'a Vec<usize>>);

/// The table of an aggregated select, from its filtered paths.
///
/// 1. Group the paths: two paths are in one group when their cells for the
///    grouping columns are the same row, by [`same_row`]. Groups are in the
///    order of their first path. With no grouping columns there is exactly
///    one group, also when there are no paths.
/// 2. One row per group: the grouping cells, then each aggregate over the
///    group's paths.
/// 3. Stable sort the rows by the order terms. An order term is a grouping
///    value, read from the group's first path, or an aggregate.
/// 4. Offset, then limit. They count rows, which are groups.
///
/// An aggregate reads one cell from each path of the group and skips the
/// null ones:
///
/// - `count` with nothing to read is the number of paths; otherwise the
///   number of cells. `count distinct` is the number of different cells.
/// - `sum` is the exact total of ints (an error outside the int range), of
///   decimals and of durations; the total of floats added in ascending
///   order starting from `0.0` (an error when not finite). The sum of no
///   cells is the zero of the field's kind.
/// - `min` and `max` are the least and greatest cell by the order an order
///   term uses, with `-0.0` below `0.0`; null over no cells. Ids rank as
///   they do in an order term.
/// - `avg` is the exact int total, or the float total, divided by the number
///   of cells, as a float; null over no cells.
#[allow(clippy::too_many_arguments)]
fn aggregated_table(
    query: &SelectQuery,
    paths: &[Vec<usize>],
    columns: Vec<String>,
    group_by: &[(usize, Pick)],
    aggregations: &[Aggregation],
    order: &[(OrderTerm, bool)],
    cell: &dyn Fn(&[usize], usize, &Pick) -> Cell,
    key: &dyn Fn(&[usize], usize, &Pick) -> Key,
) -> Result<Table, Outcome> {
    // 1. Group the paths.
    let mut groups: Vec<(Row, Vec<&Vec<usize>>)> = Vec::new();
    if group_by.is_empty() {
        groups.push((Row::new(), paths.iter().collect()));
    } else {
        for path in paths {
            let cells = group_by
                .iter()
                .map(|(position, picked)| cell(path, *position, picked))
                .collect::<Row>();
            match groups.iter_mut().find(|(known, _)| same_row(known, &cells)) {
                Some((_, members)) => members.push(path),
                None => groups.push((cells, vec![path])),
            }
        }
    }

    // 2. One row per group, with the sort key of each aggregate beside it.
    let mut rows: Vec<GroupRow<'_>> = Vec::new();
    for (mut row, members) in groups {
        let mut keys = Vec::new();
        for aggregation in aggregations {
            let (result, result_key) = aggregate(aggregation, &members, cell, key)?;
            row.push(result);
            keys.push(result_key);
        }
        rows.push((row, keys, members.first().copied()));
    }

    // 3. Stable sort the rows.
    let term_key = |(_, keys, first): &GroupRow<'_>, term: &OrderTerm| match term {
        OrderTerm::Aggregate(index) => keys[*index].clone(),
        OrderTerm::Path(position, picked) => {
            first.map_or(Key::Missing, |path| key(path, *position, picked))
        }
    };
    let by_order = |left: &GroupRow<'_>, right: &GroupRow<'_>| {
        for (term, desc) in order {
            let ascending = compare_keys(&term_key(left, term), &term_key(right, term));
            let ordering = if *desc {
                ascending.reverse()
            } else {
                ascending
            };
            if ordering != Ordering::Equal {
                return ordering;
            }
        }
        Ordering::Equal
    };
    rows.sort_by(by_order);

    let mut runs: Vec<Vec<Row>> = Vec::new();
    for (index, entry) in rows.iter().enumerate() {
        let tied =
            index > 0 && (order.is_empty() || by_order(&rows[index - 1], entry) == Ordering::Equal);
        if tied {
            runs.last_mut()
                .expect("a run is open")
                .push(entry.0.clone());
        } else {
            runs.push(vec![entry.0.clone()]);
        }
    }

    // 4. Offset, then limit.
    let page = rows
        .iter()
        .skip(query.offset.unwrap_or(0))
        .take(query.limit.unwrap_or(usize::MAX))
        .map(|(row, _, _)| row.clone())
        .collect();
    Ok(Table {
        columns,
        groups: runs,
        rows: page,
    })
}

/// One aggregate over the paths of a group: its cell, and the key an order
/// term sorts it by.
fn aggregate(
    aggregation: &Aggregation,
    members: &[&Vec<usize>],
    cell: &dyn Fn(&[usize], usize, &Pick) -> Cell,
    key: &dyn Fn(&[usize], usize, &Pick) -> Key,
) -> Result<(Cell, Key), Outcome> {
    let value = |value: Val| (Cell::Value(value.clone()), Key::Value(value));
    let Some((position, picked)) = &aggregation.reads else {
        return Ok(value(Val::Int(members.len() as i64)));
    };
    // The cell each path gives, without the nulls.
    let cells = members
        .iter()
        .map(|path| cell(path, *position, picked))
        .filter(|cell| *cell != Cell::Null)
        .collect::<Vec<_>>();
    let is_id = matches!(picked, Pick::Id | Pick::From | Pick::To);
    let ints = || {
        cells
            .iter()
            .map(|cell| match cell {
                Cell::Value(Val::Int(int)) => i128::from(*int),
                other => panic!("an int field holds {other:?}"),
            })
            .sum::<i128>()
    };
    // Ascending by the total order of floats, then added from zero.
    let floats = || {
        let mut floats = cells
            .iter()
            .map(|cell| match cell {
                Cell::Value(Val::Float(float)) => *float,
                other => panic!("a float field holds {other:?}"),
            })
            .collect::<Vec<_>>();
        floats.sort_by(f64::total_cmp);
        let total = floats.iter().fold(0.0, |total, float| total + float);
        if total.is_finite() {
            Ok(total)
        } else {
            error("a float total is not finite")
        }
    };

    Ok(match aggregation.function {
        AggregateFn::Count => value(Val::Int(cells.len() as i64)),
        AggregateFn::CountDistinct => {
            let mut different: Vec<&Cell> = Vec::new();
            for cell in &cells {
                if !different.iter().any(|known| same_cell(known, cell)) {
                    different.push(cell);
                }
            }
            value(Val::Int(different.len() as i64))
        }
        AggregateFn::Min | AggregateFn::Max => {
            // The path whose key is least or greatest. Two zeros of
            // different sign compare equal, and the negative one is lesser.
            let wanted = if aggregation.function == AggregateFn::Min {
                Ordering::Less
            } else {
                Ordering::Greater
            };
            let mut best: Option<(&Vec<usize>, Key)> = None;
            for path in members {
                let candidate = key(path, *position, picked);
                if matches!(candidate, Key::Missing) {
                    continue;
                }
                let better = match &best {
                    None => true,
                    Some((_, current)) => {
                        let ordering = compare_keys(&candidate, current).then_with(|| {
                            match (&candidate, current) {
                                (Key::Value(Val::Float(left)), Key::Value(Val::Float(right))) => {
                                    left.total_cmp(right)
                                }
                                _ => Ordering::Equal,
                            }
                        });
                        ordering == wanted
                    }
                };
                if better {
                    best = Some((path, candidate));
                }
            }
            match best {
                Some((path, key)) => (cell(path, *position, picked), key),
                None => (Cell::Null, Key::Missing),
            }
        }
        AggregateFn::Sum | AggregateFn::Avg if is_id => {
            return Err(Outcome::Undecided(
                "the total of ids is a number of the backend's own".to_string(),
            ));
        }
        AggregateFn::Sum => match aggregation.kind {
            Some(Kind::Int) => match i64::try_from(ints()) {
                Ok(total) => value(Val::Int(total)),
                Err(_) => return error("an int total is outside the int range"),
            },
            Some(Kind::Float) => value(Val::Float(floats()?)),
            Some(Kind::Decimal) => {
                let texts = cells.iter().map(|cell| match cell {
                    Cell::Value(Val::Decimal(text)) => text.as_str(),
                    other => panic!("a decimal field holds {other:?}"),
                });
                value(Val::Decimal(decimal_total(texts)))
            }
            Some(Kind::Duration) => {
                let nanos = cells
                    .iter()
                    .map(|cell| match cell {
                        Cell::Value(Val::Duration(text)) => {
                            duration_nanos(text).expect("a duration")
                        }
                        other => panic!("a duration field holds {other:?}"),
                    })
                    .sum::<i128>();
                value(Val::Duration(duration_text(nanos)))
            }
            other => unreachable!("sum was checked against {other:?}"),
        },
        AggregateFn::Avg if cells.is_empty() => (Cell::Null, Key::Missing),
        AggregateFn::Avg => {
            let count = cells.len() as f64;
            match aggregation.kind {
                Some(Kind::Int) => value(Val::Float(ints() as f64 / count)),
                Some(Kind::Float) => value(Val::Float(floats()? / count)),
                other => unreachable!("avg was checked against {other:?}"),
            }
        }
    })
}

/// The exact total of plain decimal texts such as `-2.5` and `10`, in the
/// canonical form: no trailing zeros after the point, and zero as `0`.
///
/// Done as on paper. The values are written one under another with their
/// points aligned, each column of digits is added up on its own (a digit of
/// a negative value counts as negative), and the carries are then taken
/// from the right. No column total comes near the size of an integer, so
/// the values may have any number of digits.
fn decimal_total<'a>(texts: impl Iterator<Item = &'a str> + Clone) -> String {
    let parts = |text: &'a str| {
        let unsigned = text.trim_start_matches('-');
        let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        (text.starts_with('-'), whole, fraction)
    };
    let width = texts
        .clone()
        .map(|text| parts(text).1.len())
        .max()
        .unwrap_or(0);
    let scale = texts
        .clone()
        .map(|text| parts(text).2.len())
        .max()
        .unwrap_or(0);

    // The column totals, most significant first.
    let mut columns = vec![0i64; width + scale];
    for text in texts {
        let (negative, whole, fraction) = parts(text);
        let digits = format!("{whole:0>width$}{fraction:0<scale$}");
        for (column, digit) in columns.iter_mut().zip(digits.bytes()) {
            let digit = i64::from(digit - b'0');
            *column += if negative { -digit } else { digit };
        }
    }

    // The sign of the total is the sign of its first column that is not
    // zero. A negative total is written as the total of the negated columns.
    let negative = columns
        .iter()
        .find(|column| **column != 0)
        .is_some_and(|first| *first < 0);
    if negative {
        for column in &mut columns {
            *column = -*column;
        }
    }
    let mut carry = 0;
    for column in columns.iter_mut().rev() {
        let total = *column + carry;
        *column = total.rem_euclid(10);
        carry = total.div_euclid(10);
    }
    let digit = |column: &i64| char::from(b'0' + *column as u8);
    let whole = format!(
        "{carry}{}",
        columns[..width].iter().map(digit).collect::<String>()
    );
    let whole = whole.trim_start_matches('0');
    let fraction = columns[width..].iter().map(digit).collect::<String>();
    let fraction = fraction.trim_end_matches('0');

    let mut text = String::new();
    if negative {
        text.push('-');
    }
    text.push_str(if whole.is_empty() { "0" } else { whole });
    if !fraction.is_empty() {
        text.push('.');
        text.push_str(fraction);
    }
    text
}

/// Nanoseconds as a duration text such as `-PT1.5S`.
fn duration_text(nanos: i128) -> String {
    let sign = if nanos < 0 { "-" } else { "" };
    let (seconds, fraction) = (nanos.abs() / 1_000_000_000, nanos.abs() % 1_000_000_000);
    if fraction == 0 {
        format!("{sign}PT{seconds}S")
    } else {
        let fraction = format!("{fraction:09}");
        format!("{sign}PT{seconds}.{}S", fraction.trim_end_matches('0'))
    }
}
