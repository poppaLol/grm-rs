//! The expected select answers as a checked-in file,
//! `expected/select_answers.json`.
//!
//! A JSON array with one record per select case, one record per line:
//!
//! - `id` and `description`;
//! - `query`, in the neutral form of [`crate::select::query::SelectQuery`];
//! - `expected.outcome`: `rows` or `error`;
//! - `expected.columns`: the column names;
//! - `expected.groups`: the rows before paging, as runs of tied rows;
//! - `expected.rows`: the rows after paging, ties in the evaluator's order.
//!   Left out when the query has no `limit` and no `offset`: the rows are
//!   then the groups laid end to end.
//!
//! A cell is `null`, or a pair: `["node", key]` or `["edge", key]` for a
//! whole record, `["id", key]` for an id (the `key` of the record it
//! identifies), or a value's kind and value, such as `["int", 5]` and
//! `["date", "2026-01-10"]`, with the kinds and texts of
//! [`crate::value::Val`].
//!
//! To judge a result without this crate, do what
//! [`crate::select::compare::judge_select`] does.

use crate::graph::Graph;
use crate::select::corpus::SelectCase;
use crate::select::evaluator::{SelectOutcome, evaluate_select};

pub const SELECT_ANSWERS_FILE: &str = "expected/select_answers.json";

fn json<T: serde::Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).expect("plain data")
}

/// The text of the select answers file for `cases`. Field order is written
/// out by hand so the file does not depend on how `serde_json` orders a map.
pub fn render_select(graph: &Graph, cases: &[SelectCase]) -> String {
    let records = cases
        .iter()
        .map(|case| {
            let expected = match evaluate_select(graph, &case.query) {
                // An unpaged select's rows are its groups laid end to end, so
                // they are not written twice.
                SelectOutcome::Rows(table)
                    if case.query.limit.is_none() && case.query.offset.is_none() =>
                {
                    format!(
                        r#"{{"outcome":"rows","columns":{},"groups":{}}}"#,
                        json(&table.columns),
                        json(&table.groups)
                    )
                }
                SelectOutcome::Rows(table) => format!(
                    r#"{{"outcome":"rows","columns":{},"rows":{},"groups":{}}}"#,
                    json(&table.columns),
                    json(&table.rows),
                    json(&table.groups)
                ),
                SelectOutcome::Error(why) => {
                    format!(r#"{{"outcome":"error","why":{}}}"#, json(&why))
                }
                SelectOutcome::Undecided(why) => {
                    panic!("{} is undecided and must leave the corpus: {why}", case.id)
                }
            };
            format!(
                r#"{{"id":{},"description":{},"query":{},"expected":{expected}}}"#,
                json(&case.id),
                json(&case.description),
                json(&case.query)
            )
        })
        .collect::<Vec<_>>();
    format!("[\n{}\n]\n", records.join(",\n"))
}
