//! Aggregating the matched paths of a select (ADR 0017, step 2).
//!
//! The contract is the Aggregation section of [`crate::runtime::select`].
//! This module turns the matched paths into one row per group. It matches
//! nothing itself: the paths it is given were matched under the session's
//! `max_select_paths`, which is therefore also the bound on what an
//! aggregate reads. Nothing here may return a total over part of the paths.
//!
//! Every function gives the same answer whatever order the paths arrive in,
//! so a result never depends on match order: integer and decimal totals are
//! exact, a float total adds its values in ascending order, and a tie for a
//! minimum or maximum is between values that are written the same way.

use std::cmp::Ordering;

use serde_json::Value;

use super::{Names, Position, SeenRows, SortDirection, compare_optional_values, select_cell};
use crate::dsl::{ColumnValue, QueryRow, ReturnColumn, RowCell};
use crate::runtime::value::{
    DecimalTotal, compare_typed_value_order, duration_payload_nanos, duration_value_from_nanos,
    typed_value_kind, typed_value_payload,
};
use crate::runtime::{
    SelectAggregate, SelectAggregateFunction, SelectCell, SelectColumnInfo, SelectColumnKind,
};
use crate::{GrmError, Result, RuntimeValueType};

/// How an aggregate folds the values it reads, fixed when the request is
/// planned from the function and the declared type of the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fold {
    /// Count the paths.
    CountPaths,
    /// Count the paths that hold the value.
    CountPresent,
    /// Count the different values.
    CountDistinct,
    SumInt,
    SumFloat,
    SumDecimal,
    SumDuration,
    /// Keep the value that sorts first (`Less`) or last (`Greater`).
    Extreme(Ordering),
    AvgInt,
    AvgFloat,
}

/// One aggregate, resolved against the positions of the traversal.
pub(super) struct AggregatePlan {
    /// What the aggregate reads from a path. `None` for a count of paths.
    input: Option<ReturnColumn>,
    fold: Fold,
    /// The aggregate as the request wrote it, for errors.
    written: String,
}

/// What an order term of an aggregated select sorts by.
pub(super) enum GroupOrderBy {
    /// A value every path of the group agrees on, read from its first path.
    Grouped(ReturnColumn),
    /// The result of the aggregate at this index.
    Aggregate(usize),
}

pub(super) struct GroupOrderKey {
    pub(super) by: GroupOrderBy,
    pub(super) direction: SortDirection,
}

/// Resolve the aggregates of a request, and add a column to `columns` for
/// each. Everything that can be refused from the request and the schema
/// alone is refused here, before any path is matched.
pub(super) fn resolve_aggregates(
    requested: &[SelectAggregate],
    names: &Names,
    positions: &[Position],
    columns: &mut Vec<SelectColumnInfo>,
) -> Result<Vec<AggregatePlan>> {
    let mut plans = Vec::with_capacity(requested.len());
    for aggregate in requested {
        let written = aggregate.written();
        let function = aggregate.function;
        let (input, fold, value_type) = match (&aggregate.var, &aggregate.field) {
            (None, None) if function == SelectAggregateFunction::Count => {
                (None, Fold::CountPaths, RuntimeValueType::Int)
            }
            (None, None) => {
                return Err(GrmError::Constraint(format!(
                    "{written} reads nothing: only a count may leave out what it reads, and it \
                     then counts the matched paths"
                )));
            }
            (None, Some(field)) => {
                return Err(GrmError::Constraint(format!(
                    "{written} names the field '{field}' and no position to read it from"
                )));
            }
            (Some(var), field) => {
                let position = &positions[names.resolve(var, &written)?];
                let (value, field_type) = match field {
                    None => (ColumnValue::Entity, None),
                    Some(field) => {
                        let (value, value_type) = position.value_of(field)?;
                        (value, Some(value_type))
                    }
                };
                let (fold, value_type) = fold_for(function, field_type, &written)?;
                let input = ReturnColumn {
                    var: position.var,
                    value,
                    name: None,
                };
                (Some(input), fold, value_type)
            }
        };

        let name = aggregate.output_name();
        if name.is_empty() {
            return Err(GrmError::Constraint(format!("{written} has an empty name")));
        }
        if columns.iter().any(|known| known.name == name) {
            return Err(GrmError::Constraint(format!(
                "duplicate column name '{name}': give one of the columns its own name"
            )));
        }
        columns.push(SelectColumnInfo {
            name,
            kind: SelectColumnKind::Value { value_type },
        });
        plans.push(AggregatePlan {
            input,
            fold,
            written,
        });
    }
    Ok(plans)
}

/// The fold and the result type of `function` over a field of `field_type`,
/// or over whole nodes or edges when it is `None`.
///
/// This is where a function is refused for a type it does not take. Nothing
/// is converted: a `string` is never read as a number, and a type is never
/// widened to make a request work.
fn fold_for(
    function: SelectAggregateFunction,
    field_type: Option<RuntimeValueType>,
    written: &str,
) -> Result<(Fold, RuntimeValueType)> {
    use RuntimeValueType as Type;
    use SelectAggregateFunction as Function;

    let whole = || {
        GrmError::Constraint(format!(
            "{written} reads whole nodes or edges: {} takes a field; only a count can read a \
             whole node or edge",
            function.keyword()
        ))
    };
    let not_taken = |field_type: Type, takes: &str| {
        GrmError::Constraint(format!(
            "{written} cannot be computed: the field is {}, and {} takes {takes}",
            field_type.keyword(),
            function.keyword()
        ))
    };
    Ok(match function {
        Function::Count => (Fold::CountPresent, Type::Int),
        Function::CountDistinct => (Fold::CountDistinct, Type::Int),
        Function::Sum => {
            let field_type = field_type.ok_or_else(whole)?;
            let fold = match field_type {
                Type::Int => Fold::SumInt,
                Type::Float => Fold::SumFloat,
                Type::Decimal => Fold::SumDecimal,
                Type::Duration => Fold::SumDuration,
                _ => return Err(not_taken(field_type, "int, float, decimal or duration")),
            };
            (fold, field_type)
        }
        Function::Avg => {
            let field_type = field_type.ok_or_else(whole)?;
            let fold = match field_type {
                Type::Int => Fold::AvgInt,
                Type::Float => Fold::AvgFloat,
                _ => return Err(not_taken(field_type, "int or float")),
            };
            (fold, Type::Float)
        }
        Function::Min => (Fold::Extreme(Ordering::Less), field_type.ok_or_else(whole)?),
        Function::Max => (
            Fold::Extreme(Ordering::Greater),
            field_type.ok_or_else(whole)?,
        ),
    })
}

/// The running state of one aggregate over one group.
enum Accumulator {
    Count(i64),
    Distinct {
        seen: SeenRows,
        kept: Vec<Vec<SelectCell>>,
    },
    /// The exact total. An `i128` cannot overflow here: it holds more than
    /// 10^19 values of the largest `int`, and the paths are bounded.
    SumInt(i128),
    /// The values, added up in ascending order at the end.
    SumFloat(Vec<f64>),
    SumDecimal(DecimalTotal),
    /// Nanoseconds. `None` once the total has left the supported range.
    SumDuration(Option<i128>),
    Extreme(Option<Value>),
    AvgInt {
        total: i128,
        count: u64,
    },
    AvgFloat(Vec<f64>),
}

impl Accumulator {
    fn new(fold: Fold) -> Self {
        match fold {
            Fold::CountPaths | Fold::CountPresent => Self::Count(0),
            Fold::CountDistinct => Self::Distinct {
                seen: SeenRows::new(),
                kept: Vec::new(),
            },
            Fold::SumInt => Self::SumInt(0),
            Fold::SumFloat => Self::SumFloat(Vec::new()),
            Fold::SumDecimal => Self::SumDecimal(DecimalTotal::default()),
            Fold::SumDuration => Self::SumDuration(Some(0)),
            Fold::Extreme(_) => Self::Extreme(None),
            Fold::AvgInt => Self::AvgInt { total: 0, count: 0 },
            Fold::AvgFloat => Self::AvgFloat(Vec::new()),
        }
    }
}

/// A stored value that is not of the field's declared type. The input checks
/// do not let one in, so this is a workspace written by other means; the
/// aggregate is refused rather than computed over what it can read.
fn mistyped(plan: &AggregatePlan, expected: &str) -> GrmError {
    GrmError::Constraint(format!(
        "{} cannot be computed: a stored value of the field is not {expected}",
        plan.written
    ))
}

fn as_int(plan: &AggregatePlan, value: &Value) -> Result<i64> {
    value
        .as_number()
        .filter(|number| number.is_i64())
        .and_then(serde_json::Number::as_i64)
        .ok_or_else(|| mistyped(plan, "an int"))
}

fn as_float(plan: &AggregatePlan, value: &Value) -> Result<f64> {
    value
        .as_number()
        .filter(|number| number.is_f64())
        .and_then(serde_json::Number::as_f64)
        .filter(|float| float.is_finite())
        .ok_or_else(|| mistyped(plan, "a finite float"))
}

/// The payload of a tagged value of `kind`.
fn payload_of<'a>(plan: &AggregatePlan, value: &'a Value, kind: &str) -> Result<&'a str> {
    match (typed_value_kind(value), typed_value_payload(value)) {
        (Some(actual), Some(payload)) if actual == kind => Ok(payload),
        _ => Err(mistyped(plan, &format!("a {kind}"))),
    }
}

/// Add one path's cell to an aggregate. A null cell is a missing value and
/// is skipped by everything but a count of paths, which is never given a
/// cell.
fn feed(plan: &AggregatePlan, state: &mut Accumulator, cell: RowCell) -> Result<()> {
    if cell.is_null() {
        return Ok(());
    }
    match state {
        Accumulator::Count(count) => *count += 1,
        Accumulator::Distinct { seen, kept } => {
            let row = vec![select_cell(cell)];
            if seen.is_first(&row, kept) {
                kept.push(row);
            }
        }
        _ => {
            let RowCell::Scalar(value) = cell else {
                // Planning lets only a count read a whole node or edge.
                return Err(mistyped(plan, "a value"));
            };
            feed_value(plan, state, value)?;
        }
    }
    Ok(())
}

fn feed_value(plan: &AggregatePlan, state: &mut Accumulator, value: Value) -> Result<()> {
    match state {
        Accumulator::SumInt(total) => *total += i128::from(as_int(plan, &value)?),
        Accumulator::AvgInt { total, count } => {
            *total += i128::from(as_int(plan, &value)?);
            *count += 1;
        }
        Accumulator::SumFloat(values) | Accumulator::AvgFloat(values) => {
            values.push(as_float(plan, &value)?);
        }
        Accumulator::SumDecimal(total) => {
            let payload = payload_of(plan, &value, "decimal")?;
            total
                .add(payload)
                .ok_or_else(|| mistyped(plan, "a decimal"))?;
        }
        Accumulator::SumDuration(total) => {
            let payload = payload_of(plan, &value, "duration")?;
            let nanos =
                duration_payload_nanos(payload).ok_or_else(|| mistyped(plan, "a duration"))?;
            *total = total.and_then(|total| total.checked_add(nanos));
        }
        Accumulator::Extreme(best) => {
            let Fold::Extreme(wanted) = plan.fold else {
                unreachable!("an extreme is only made for min and max");
            };
            let Some(current) = best else {
                *best = Some(value);
                return Ok(());
            };
            let ordering = compare_typed_value_order(&value, current)
                .ok_or_else(|| mistyped(plan, "of one type"))?;
            if ordering.then_with(|| zero_sign_order(&value, current)) == wanted {
                *best = Some(value);
            }
        }
        Accumulator::Count(_) | Accumulator::Distinct { .. } => {
            unreachable!("counts are fed by `feed`")
        }
    }
    Ok(())
}

/// The order of two floats the value order calls equal: negative zero is
/// below positive zero. Every other pair of equal values is written the same
/// way, so which of them is kept cannot be seen.
fn zero_sign_order(left: &Value, right: &Value) -> Ordering {
    let float = |value: &Value| {
        value
            .as_number()
            .filter(|number| number.is_f64())
            .and_then(serde_json::Number::as_f64)
    };
    match (float(left), float(right)) {
        (Some(left), Some(right)) => left.total_cmp(&right),
        _ => Ordering::Equal,
    }
}

/// The total of `values`, added in ascending order from positive zero, so it
/// is the same whatever order the paths were matched in and is never
/// negative zero.
fn float_total(plan: &AggregatePlan, mut values: Vec<f64>) -> Result<f64> {
    values.sort_by(f64::total_cmp);
    let total = values.into_iter().fold(0.0, |total, value| total + value);
    if total.is_finite() {
        Ok(total)
    } else {
        Err(GrmError::Constraint(format!(
            "{} overflows: the total is outside the float range. No total is returned.",
            plan.written
        )))
    }
}

fn float_cell(plan: &AggregatePlan, float: f64) -> Result<SelectCell> {
    serde_json::Number::from_f64(float)
        .map(|number| SelectCell::Value(Value::Number(number)))
        .ok_or_else(|| mistyped(plan, "a finite float"))
}

/// The cell an aggregate ends as.
fn finish(plan: &AggregatePlan, state: Accumulator) -> Result<SelectCell> {
    Ok(match state {
        Accumulator::Count(count) => SelectCell::Value(Value::from(count)),
        Accumulator::Distinct { kept, .. } => SelectCell::Value(Value::from(kept.len())),
        Accumulator::SumInt(total) => {
            let total = i64::try_from(total).map_err(|_| {
                GrmError::Constraint(format!(
                    "{} overflows: the total is outside the int range ({} to {}). No total is \
                     returned.",
                    plan.written,
                    i64::MIN,
                    i64::MAX
                ))
            })?;
            SelectCell::Value(Value::from(total))
        }
        Accumulator::SumFloat(values) => float_cell(plan, float_total(plan, values)?)?,
        Accumulator::SumDecimal(total) => SelectCell::Value(total.value()),
        Accumulator::SumDuration(total) => {
            let nanos = total.ok_or_else(|| {
                GrmError::Constraint(format!(
                    "{} overflows: the total is outside the duration range. No total is \
                     returned.",
                    plan.written
                ))
            })?;
            SelectCell::Value(duration_value_from_nanos(nanos))
        }
        Accumulator::Extreme(best) => best.map_or(SelectCell::Null, SelectCell::Value),
        Accumulator::AvgInt { count: 0, .. } => SelectCell::Null,
        Accumulator::AvgInt { total, count } => float_cell(plan, total as f64 / count as f64)?,
        Accumulator::AvgFloat(values) if values.is_empty() => SelectCell::Null,
        Accumulator::AvgFloat(values) => {
            let count = values.len() as f64;
            float_cell(plan, float_total(plan, values)? / count)?
        }
    })
}

struct Group {
    /// The index of the first path of the group, for the order terms that
    /// read a grouped value. `None` only for the one group of a select with
    /// no grouping columns that matched nothing.
    first_path: Option<usize>,
    states: Vec<Accumulator>,
}

impl Group {
    fn new(first_path: Option<usize>, aggregates: &[AggregatePlan]) -> Self {
        Self {
            first_path,
            states: aggregates
                .iter()
                .map(|plan| Accumulator::new(plan.fold))
                .collect(),
        }
    }
}

/// Turn the matched paths into one row per group: the grouping cells, then
/// the aggregates. Rows are in the order of each group's first path, then
/// sorted by `order`.
///
/// `paths` must be every path the select matches. The caller never passes a
/// page or a prefix of them: `offset` and `limit` are applied to the rows
/// this returns.
pub(super) fn aggregate_rows(
    paths: &[QueryRow],
    group_columns: &[ReturnColumn],
    aggregates: &[AggregatePlan],
    order: &[GroupOrderKey],
) -> Result<Vec<Vec<SelectCell>>> {
    let mut keys: Vec<Vec<SelectCell>> = Vec::new();
    let mut groups: Vec<Group> = Vec::new();
    let mut seen = SeenRows::new();
    if group_columns.is_empty() {
        // One group, which exists even when nothing matched.
        keys.push(Vec::new());
        groups.push(Group::new(None, aggregates));
    }

    for (index, path) in paths.iter().enumerate() {
        let group = if group_columns.is_empty() {
            0
        } else {
            let key = group_columns
                .iter()
                .map(|column| column.cell(path).map(select_cell))
                .collect::<Result<Vec<_>>>()?;
            match seen.position(&key, &keys) {
                Some(known) => known,
                None => {
                    keys.push(key);
                    groups.push(Group::new(Some(index), aggregates));
                    groups.len() - 1
                }
            }
        };
        let group = &mut groups[group];
        group.first_path.get_or_insert(index);
        for (plan, state) in aggregates.iter().zip(&mut group.states) {
            match &plan.input {
                None => {
                    let Accumulator::Count(count) = state else {
                        unreachable!("a count of paths is a count");
                    };
                    *count += 1;
                }
                Some(input) => feed(plan, state, input.cell(path)?)?,
            }
        }
    }

    let mut rows = Vec::with_capacity(groups.len());
    for (mut row, group) in keys.into_iter().zip(groups) {
        let mut sort_keys = Vec::new();
        let mut results = Vec::with_capacity(aggregates.len());
        for (plan, state) in aggregates.iter().zip(group.states) {
            results.push(finish(plan, state)?);
        }
        for term in order {
            sort_keys.push(match &term.by {
                GroupOrderBy::Aggregate(index) => results[*index].as_value().cloned(),
                GroupOrderBy::Grouped(column) => match group.first_path {
                    Some(first) => match column.cell(&paths[first])? {
                        RowCell::Scalar(value) => Some(value),
                        _ => None,
                    },
                    None => None,
                },
            });
        }
        row.extend(results);
        rows.push((sort_keys, row));
    }

    if !order.is_empty() {
        // Stable, so groups the order cannot tell apart stay in the order of
        // their first path.
        rows.sort_by(|(left, _), (right, _)| {
            for (term, (left, right)) in order.iter().zip(left.iter().zip(right)) {
                let ordering = compare_optional_values(left.as_ref(), right.as_ref());
                let ordering = match term.direction {
                    SortDirection::Asc => ordering,
                    SortDirection::Desc => ordering.reverse(),
                };
                if ordering != Ordering::Equal {
                    return ordering;
                }
            }
            Ordering::Equal
        });
    }
    Ok(rows.into_iter().map(|(_, row)| row).collect())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::runtime::value::{PrimitiveKind, typed_json_object};

    fn plan(fold: Fold) -> AggregatePlan {
        AggregatePlan {
            input: None,
            fold,
            written: "f(x.y)".into(),
        }
    }

    fn refused(fold: Fold, values: &[Value]) -> String {
        let plan = plan(fold);
        let mut state = Accumulator::new(fold);
        for value in values {
            if let Err(error) = feed_value(&plan, &mut state, value.clone()) {
                return error.to_string();
            }
        }
        panic!("{fold:?} took {values:?}");
    }

    /// The input checks keep a value of another type out of a field, so
    /// these values can only come from a workspace written by other means.
    /// An aggregate over one is refused: the value is not converted, and it
    /// is not skipped, which would give a total over part of the data.
    #[test]
    fn a_stored_value_of_another_type_is_refused_and_never_converted() {
        let decimal = typed_json_object(PrimitiveKind::Decimal, "1.5");
        let duration = typed_json_object(PrimitiveKind::Duration, "PT1S");
        for (fold, value, expected) in [
            (Fold::SumInt, json!(1.5), "an int"),
            (Fold::SumInt, json!("3"), "an int"),
            (Fold::SumInt, json!(true), "an int"),
            (Fold::SumInt, json!(u64::MAX), "an int"),
            (Fold::SumInt, decimal.clone(), "an int"),
            (Fold::AvgInt, json!(2.0), "an int"),
            // A whole number in a float field is an int, not a float.
            (Fold::SumFloat, json!(1), "a finite float"),
            (Fold::SumFloat, json!("1.5"), "a finite float"),
            (Fold::AvgFloat, json!(7), "a finite float"),
            (Fold::SumDecimal, json!(1.5), "a decimal"),
            (Fold::SumDecimal, json!("1.5"), "a decimal"),
            (Fold::SumDecimal, duration.clone(), "a decimal"),
            (
                Fold::SumDecimal,
                typed_json_object(PrimitiveKind::Decimal, "1e3"),
                "a decimal",
            ),
            (Fold::SumDuration, json!(90), "a duration"),
            (Fold::SumDuration, decimal.clone(), "a duration"),
            (
                Fold::SumDuration,
                typed_json_object(PrimitiveKind::Duration, "90 seconds"),
                "a duration",
            ),
        ] {
            assert_eq!(
                refused(fold, &[value]),
                format!(
                    "constraint violation: f(x.y) cannot be computed: a stored value of the \
                     field is not {expected}"
                )
            );
        }

        // Min and max compare values of one type. An int and a float are
        // not compared as numbers.
        for values in [
            [json!(1), json!(1.5)],
            [json!(1), json!("1")],
            [decimal, duration],
        ] {
            for wanted in [Ordering::Less, Ordering::Greater] {
                assert!(refused(Fold::Extreme(wanted), &values).contains("is not of one type"));
            }
        }
    }

    #[test]
    fn a_duration_total_outside_the_range_is_an_error_and_stays_one() {
        let fold = Fold::SumDuration;
        let plan = plan(fold);
        let mut state = Accumulator::new(fold);
        // The largest whole number of seconds a duration's nanoseconds hold.
        let largest = typed_json_object(
            PrimitiveKind::Duration,
            format!("PT{}S", i128::MAX / 1_000_000_000),
        );
        feed_value(&plan, &mut state, largest.clone()).unwrap();
        feed_value(&plan, &mut state, largest.clone()).unwrap();
        // Coming back into range does not bring the total back.
        let back = typed_json_object(
            PrimitiveKind::Duration,
            format!("-PT{}S", i128::MAX / 1_000_000_000),
        );
        feed_value(&plan, &mut state, back).unwrap();
        let error = match finish(&plan, state) {
            Err(error) => error.to_string(),
            Ok(cell) => panic!("expected an overflow, got {cell:?}"),
        };
        assert!(
            error.contains("f(x.y) overflows: the total is outside the duration range"),
            "{error}"
        );
    }

    #[test]
    fn a_float_total_is_added_in_ascending_order_from_positive_zero() {
        let plan = plan(Fold::SumFloat);
        assert_eq!(
            float_total(&plan, vec![]).unwrap().to_bits(),
            0.0_f64.to_bits()
        );
        assert_eq!(
            float_total(&plan, vec![-0.0]).unwrap().to_bits(),
            0.0_f64.to_bits()
        );
        let values = vec![1e16, 1.0, -1e16, 1.0];
        let mut other = values.clone();
        other.reverse();
        assert_eq!(
            float_total(&plan, values).unwrap().to_bits(),
            float_total(&plan, other).unwrap().to_bits()
        );
        assert!(float_total(&plan, vec![f64::MAX, f64::MAX]).is_err());
        assert!(float_total(&plan, vec![-f64::MAX, -f64::MAX]).is_err());
    }
}
