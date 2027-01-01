//! The reference evaluator.
//!
//! A deliberately naive `node.find` that shares no code with the engine. It
//! is the statement of what the right answer is, so keep it simple enough to
//! check by reading. The order of operations is fixed:
//!
//! 1. enumerate every path for the `via` steps;
//! 2. filter whole paths (root, edge and end filters);
//! 3. project each path to the returned entity (root, end or final edge);
//! 4. dedupe by entity, keeping the first;
//! 5. stable sort;
//! 6. offset, then limit.
//!
//! Rules: a missing field fails every operator, including `!=`. Missing
//! values sort last ascending and first descending. A relationship may repeat
//! across hops. Direction `both` yields a self-loop once. `limit=0` returns
//! nothing. A filter value whose kind differs from the field's kind is a type
//! error, never a coercion. Contains (`~`) on a non-string field is not
//! decided, and the evaluator refuses to answer it.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::graph::{EdgeModel, Field, Graph};
use crate::query::{Dir, Filter, Op, Order, Query, Ret};
use crate::value::{Kind, Val};

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Rows(Answer),
    /// The query must be rejected.
    TypeError(String),
    /// The project has not decided what this query means.
    Undecided(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// The whole result before paging, split into runs of entities the
    /// `order` cannot tell apart. With no `order` it is one run. Any order
    /// inside a run is a right answer.
    pub groups: Vec<Vec<String>>,
    /// The result after paging, with ties in the evaluator's own order.
    pub keys: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Entity {
    Node(usize),
    Edge(usize),
}

struct Path {
    root: usize,
    end: usize,
    last_edge: Option<usize>,
}

pub fn evaluate(graph: &Graph, query: &Query) -> Outcome {
    match evaluate_inner(graph, query) {
        Ok(answer) => Outcome::Rows(answer),
        Err(outcome) => outcome,
    }
}

fn type_error<T>(message: impl Into<String>) -> Result<T, Outcome> {
    Err(Outcome::TypeError(message.into()))
}

pub(crate) fn connects(link: &EdgeModel, start: &str, end: &str, dir: Dir) -> bool {
    let forward = link.from == start && link.to == end;
    let backward = link.to == start && link.from == end;
    match dir {
        Dir::Out => forward,
        Dir::In => backward,
        Dir::Both => forward || backward,
    }
}

fn evaluate_inner(graph: &Graph, query: &Query) -> Result<Answer, Outcome> {
    let Some(root_model) = graph.node_model(&query.root) else {
        return type_error(format!("unknown model {}", query.root));
    };

    // Which link models each step may follow.
    let mut step_links: Vec<Vec<&EdgeModel>> = Vec::new();
    let mut current = root_model;
    for step in &query.via {
        let Some(end_model) = graph.node_model(&step.end) else {
            return type_error(format!("unknown model {}", step.end));
        };
        let links = graph
            .edge_models
            .iter()
            .filter(|link| step.link.as_deref().is_none_or(|name| name == link.name))
            .filter(|link| connects(link, current.name, end_model.name, step.dir))
            .collect::<Vec<_>>();
        if links.is_empty() {
            return type_error("no such link between these models");
        }
        step_links.push(links);
        current = end_model;
    }
    let end_model = current;
    let edge_fields: &[Field] = match step_links.last() {
        Some(links) if links.len() == 1 => &links[0].fields,
        Some(_) => return type_error("the final step matches more than one link"),
        None => &[],
    };
    if query.via.is_empty()
        && (query.ret != Ret::Root
            || !query.end_filters.is_empty()
            || !query.edge_filters.is_empty())
    {
        return type_error("end filters, edge filters and return need a via step");
    }

    check_filters(&query.root_filters, &root_model.fields)?;
    check_filters(&query.end_filters, &end_model.fields)?;
    check_filters(&query.edge_filters, edge_fields)?;
    let returned_fields = match query.ret {
        Ret::Root => &root_model.fields[..],
        Ret::End => &end_model.fields[..],
        Ret::Edge => edge_fields,
    };
    for order in &query.order {
        if !returned_fields
            .iter()
            .any(|field| field.name == order.field)
        {
            return type_error(format!("unknown order field {}", order.field));
        }
    }

    // 1. Every path.
    let mut paths = (0..graph.nodes.len())
        .filter(|&node| graph.nodes[node].model == root_model.name)
        .map(|node| Path {
            root: node,
            end: node,
            last_edge: None,
        })
        .collect::<Vec<_>>();
    for (step, links) in query.via.iter().zip(&step_links) {
        let mut longer = Vec::new();
        for path in &paths {
            for (edge_index, edge) in graph.edges.iter().enumerate() {
                if !links.iter().any(|link| link.name == edge.model) {
                    continue;
                }
                let from = graph.node_index(edge.from);
                let to = graph.node_index(edge.to);
                // A self-loop has `from == to == path.end` and is taken once.
                let neighbour = match step.dir {
                    Dir::Out if from == path.end => Some(to),
                    Dir::In if to == path.end => Some(from),
                    Dir::Both if from == path.end => Some(to),
                    Dir::Both if to == path.end => Some(from),
                    _ => None,
                };
                if let Some(neighbour) = neighbour
                    && graph.nodes[neighbour].model == step.end
                {
                    longer.push(Path {
                        root: path.root,
                        end: neighbour,
                        last_edge: Some(edge_index),
                    });
                }
            }
        }
        paths = longer;
    }

    // 2. Filter whole paths.
    paths.retain(|path| {
        matches(&graph.nodes[path.root].props, &query.root_filters)
            && matches(&graph.nodes[path.end].props, &query.end_filters)
            && path
                .last_edge
                .is_none_or(|edge| matches(&graph.edges[edge].props, &query.edge_filters))
    });

    // 3 and 4. Project, then dedupe by entity.
    let mut entities: Vec<Entity> = Vec::new();
    for path in &paths {
        let entity = match query.ret {
            Ret::Root => Entity::Node(path.root),
            Ret::End => Entity::Node(path.end),
            Ret::Edge => Entity::Edge(path.last_edge.expect("checked above")),
        };
        if !entities.contains(&entity) {
            entities.push(entity);
        }
    }

    // 5. Stable sort.
    let props_of = |entity: &Entity| match entity {
        Entity::Node(node) => &graph.nodes[*node].props,
        Entity::Edge(edge) => &graph.edges[*edge].props,
    };
    let key_of = |entity: &Entity| match entity {
        Entity::Node(node) => graph.nodes[*node].key.to_string(),
        Entity::Edge(edge) => graph.edges[*edge].key.to_string(),
    };
    let by_order = |left: &Entity, right: &Entity| {
        compare_for_order(props_of(left), props_of(right), &query.order)
    };
    entities.sort_by(by_order);

    let mut groups: Vec<Vec<String>> = Vec::new();
    for (index, entity) in entities.iter().enumerate() {
        let tied = index > 0
            && (query.order.is_empty()
                || by_order(&entities[index - 1], entity) == Ordering::Equal);
        if tied {
            groups
                .last_mut()
                .expect("a run is open")
                .push(key_of(entity));
        } else {
            groups.push(vec![key_of(entity)]);
        }
    }

    // 6. Offset, then limit.
    let keys = entities
        .iter()
        .skip(query.offset.unwrap_or(0))
        .take(query.limit.unwrap_or(usize::MAX))
        .map(key_of)
        .collect();
    Ok(Answer { groups, keys })
}

pub(crate) fn check_filters(filters: &[Filter], fields: &[Field]) -> Result<(), Outcome> {
    for filter in filters {
        let Some(field) = fields.iter().find(|field| field.name == filter.field) else {
            return type_error(format!("unknown field {}", filter.field));
        };
        if filter.op == Op::Contains && field.kind != Kind::String {
            return Err(Outcome::Undecided(format!(
                "contains on the {} field {}",
                field.kind.keyword(),
                field.name
            )));
        }
        if filter.value.kind() != field.kind {
            return type_error(format!(
                "{} value compared with the {} field {}",
                filter.value.kind().keyword(),
                field.kind.keyword(),
                field.name
            ));
        }
    }
    Ok(())
}

/// Every filter must hold. A missing field fails every operator.
pub(crate) fn matches(props: &BTreeMap<&'static str, Val>, filters: &[Filter]) -> bool {
    filters.iter().all(|filter| {
        let Some(stored) = props.get(filter.field.as_str()) else {
            return false;
        };
        if filter.op == Op::Contains {
            return match (stored, &filter.value) {
                (Val::String(text), Val::String(needle)) => text.contains(needle.as_str()),
                _ => false,
            };
        }
        let Some(ordering) = compare(stored, &filter.value) else {
            return false;
        };
        match filter.op {
            Op::Eq => ordering == Ordering::Equal,
            Op::Ne => ordering != Ordering::Equal,
            Op::Gt => ordering == Ordering::Greater,
            Op::Ge => ordering != Ordering::Less,
            Op::Lt => ordering == Ordering::Less,
            Op::Le => ordering != Ordering::Greater,
            Op::Contains => unreachable!("handled above"),
        }
    })
}

/// Missing values are greater than present ones, so they come last ascending
/// and, because descending reverses the whole comparison, first descending.
fn compare_for_order(
    left: &BTreeMap<&'static str, Val>,
    right: &BTreeMap<&'static str, Val>,
    order: &[Order],
) -> Ordering {
    for term in order {
        let ascending = match (
            left.get(term.field.as_str()),
            right.get(term.field.as_str()),
        ) {
            (Some(left), Some(right)) => compare(left, right).unwrap_or(Ordering::Equal),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        let ordering = if term.desc {
            ascending.reverse()
        } else {
            ascending
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

/// Compare two values of the same kind by what they mean, not by their text.
/// `None` when the kinds differ or a value cannot be read.
pub fn compare(left: &Val, right: &Val) -> Option<Ordering> {
    match (left, right) {
        (Val::String(left), Val::String(right)) => Some(left.as_bytes().cmp(right.as_bytes())),
        (Val::Int(left), Val::Int(right)) => Some(left.cmp(right)),
        (Val::Float(left), Val::Float(right)) => left.partial_cmp(right),
        (Val::Bool(left), Val::Bool(right)) => Some(left.cmp(right)),
        (Val::Bytes(left), Val::Bytes(right)) => {
            Some(base64_bytes(left)?.cmp(&base64_bytes(right)?))
        }
        (Val::Decimal(left), Val::Decimal(right)) => Some(decimal_cmp(left, right)),
        (Val::Date(left), Val::Date(right)) => Some(date_parts(left)?.cmp(&date_parts(right)?)),
        (Val::DateTime(left), Val::DateTime(right)) => Some(instant(left)?.cmp(&instant(right)?)),
        (Val::Duration(left), Val::Duration(right)) => {
            Some(duration_nanos(left)?.cmp(&duration_nanos(right)?))
        }
        (Val::Uuid(left), Val::Uuid(right)) => Some(uuid_number(left)?.cmp(&uuid_number(right)?)),
        _ => None,
    }
}

/// Bytes order as unsigned bytes, shorter first when one is a prefix.
fn base64_bytes(text: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::new();
    let (mut buffer, mut bits) = (0u32, 0);
    for symbol in text.bytes().filter(|symbol| *symbol != b'=') {
        let value = ALPHABET.iter().position(|entry| *entry == symbol)? as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(bytes)
}

/// Compare plain decimal texts such as `-2.5` and `10` as numbers.
fn decimal_cmp(left: &str, right: &str) -> Ordering {
    // Sign, then the digits with both fractions padded to the same length and
    // leading zeros removed. Longer digit strings are larger.
    fn split(text: &str) -> (bool, &str, &str) {
        let negative = text.starts_with('-');
        let unsigned = text.trim_start_matches('-');
        let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        (negative, whole, fraction)
    }
    let (left_negative, left_whole, left_fraction) = split(left);
    let (right_negative, right_whole, right_fraction) = split(right);
    let scale = left_fraction.len().max(right_fraction.len());
    let digits = |whole: &str, fraction: &str| {
        let all = format!("{whole}{fraction:0<scale$}");
        all.trim_start_matches('0').to_string()
    };
    let left_digits = digits(left_whole, left_fraction);
    let right_digits = digits(right_whole, right_fraction);
    let magnitude = left_digits
        .len()
        .cmp(&right_digits.len())
        .then_with(|| left_digits.cmp(&right_digits));
    // Zero has no digits left, so `-0` and `0` are equal whatever the sign.
    let left_negative = left_negative && !left_digits.is_empty();
    let right_negative = right_negative && !right_digits.is_empty();
    match (left_negative, right_negative) {
        (false, false) => magnitude,
        (true, true) => magnitude.reverse(),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
    }
}

fn date_parts(text: &str) -> Option<(i64, i64, i64)> {
    let mut parts = text.split('-').map(|part| part.parse::<i64>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// An RFC 3339 datetime as nanoseconds since 1970-01-01T00:00:00Z.
fn instant(text: &str) -> Option<i128> {
    let (date, rest) = text.split_once('T')?;
    let (year, month, day) = date_parts(date)?;
    let (clock, offset_seconds) = if let Some(clock) = rest.strip_suffix('Z') {
        (clock, 0)
    } else {
        let sign_at = rest.rfind(['+', '-'])?;
        let (clock, offset) = rest.split_at(sign_at);
        let (hours, minutes) = offset[1..].split_once(':')?;
        let seconds = hours.parse::<i128>().ok()? * 3600 + minutes.parse::<i128>().ok()? * 60;
        (
            clock,
            if offset.starts_with('-') {
                -seconds
            } else {
                seconds
            },
        )
    };
    let (whole, fraction) = clock.split_once('.').unwrap_or((clock, ""));
    let mut fields = whole.split(':').map(|part| part.parse::<i128>().ok());
    let (hour, minute, second) = (fields.next()??, fields.next()??, fields.next()??);
    let nanos = format!("{fraction:0<9}").parse::<i128>().ok()?;

    // Days since 1970-01-01 in the proleptic Gregorian calendar, counting
    // the year from March so the leap day is the last day of the year.
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era_days = 365 * shifted_year + shifted_year.div_euclid(4) - shifted_year.div_euclid(100)
        + shifted_year.div_euclid(400);
    let month_from_march = (month + 9) % 12;
    let days = era_days + (153 * month_from_march + 2) / 5 + day - 1 - 719_468;

    let seconds = days as i128 * 86_400 + hour * 3600 + minute * 60 + second - offset_seconds;
    Some(seconds * 1_000_000_000 + nanos)
}

/// A duration such as `-PT1.5S` as nanoseconds.
pub(crate) fn duration_nanos(text: &str) -> Option<i128> {
    let negative = text.starts_with('-');
    let seconds = text
        .trim_start_matches('-')
        .strip_prefix("PT")?
        .strip_suffix('S')?;
    let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    let nanos = whole.parse::<i128>().ok()? * 1_000_000_000
        + format!("{fraction:0<9}").parse::<i128>().ok()?;
    Some(if negative { -nanos } else { nanos })
}

fn uuid_number(text: &str) -> Option<u128> {
    u128::from_str_radix(&text.replace('-', ""), 16).ok()
}
