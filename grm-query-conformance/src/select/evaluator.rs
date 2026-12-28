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

use std::cmp::Ordering;

use crate::evaluator::{Outcome, check_filters, compare, connects, matches};
use crate::graph::{EdgeModel, Field, Graph};
use crate::query::Dir;
use crate::select::query::{Cell, OrderBy, Row, SelectQuery};
use crate::value::Val;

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
enum Key {
    Missing,
    Value(Val),
    Rank(usize),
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
    if query.columns.is_empty() {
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

    // Order terms.
    let mut order: Vec<(usize, Pick, bool)> = Vec::new();
    for term in &query.order {
        let (position, picked) = match &term.by {
            OrderBy::Column(name) => {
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
        if query.distinct && !fixed_by_the_row {
            return error("a distinct select is ordered by something its rows do not hold");
        }
        order.push((position, picked, term.desc));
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
        for (position, picked, desc) in &order {
            // A missing value is greater than a present one, so it comes last
            // ascending and, because descending reverses the whole
            // comparison, first descending.
            let ascending = match (key(left, *position, picked), key(right, *position, picked)) {
                (Key::Value(left), Key::Value(right)) => {
                    compare(&left, &right).unwrap_or(Ordering::Equal)
                }
                (Key::Rank(left), Key::Rank(right)) => left.cmp(&right),
                (Key::Missing, Key::Missing) => Ordering::Equal,
                (Key::Missing, _) => Ordering::Greater,
                (_, Key::Missing) => Ordering::Less,
                _ => Ordering::Equal,
            };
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
    paths.sort_by(by_order);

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
