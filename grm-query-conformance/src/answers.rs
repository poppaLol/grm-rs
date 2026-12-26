//! The expected answers as a checked-in file, `expected/answers.json`.
//!
//! A JSON array with one record per corpus case, one record per line:
//!
//! - `id` and `description`;
//! - `query`, in the neutral form of [`crate::query::Query`];
//! - `expected.outcome`: `rows` or `error`;
//! - `expected.keys`: the keys after paging, ties in the evaluator's order;
//! - `expected.groups`: the keys before paging, as runs of tied entities.
//!
//! To judge a result without this crate, do what [`crate::compare::judge`]
//! does: lay the runs end to end, and require as many rows as `keys` has,
//! no duplicates, and row `n` in the run that covers position `offset + n`.
//! When every run has one key that is plain equality with `keys`.

use crate::corpus::Case;
use crate::evaluator::{Outcome, evaluate};
use crate::graph::Graph;

pub const ANSWERS_FILE: &str = "expected/answers.json";

/// The reference graph as a file, for a test outside Rust that has to load
/// it: the models with their fields, then every node and edge with its
/// values in the neutral typed form of [`crate::value::Val`].
pub const GRAPH_FILE: &str = "expected/graph.json";

/// The text of the graph file.
pub fn render_graph(graph: &Graph) -> String {
    let mut text = serde_json::to_string_pretty(graph).expect("plain data");
    text.push('\n');
    text
}

fn json<T: serde::Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).expect("plain data")
}

/// The text of the answers file for `cases`. Field order is written out by
/// hand so the file does not depend on how `serde_json` orders a map.
pub fn render(graph: &Graph, cases: &[Case]) -> String {
    let records = cases
        .iter()
        .map(|case| {
            let expected = match evaluate(graph, &case.query) {
                Outcome::Rows(answer) => format!(
                    r#"{{"outcome":"rows","keys":{},"groups":{}}}"#,
                    json(&answer.keys),
                    json(&answer.groups)
                ),
                Outcome::TypeError(why) => {
                    format!(r#"{{"outcome":"error","why":{}}}"#, json(&why))
                }
                Outcome::Undecided(why) => {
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
