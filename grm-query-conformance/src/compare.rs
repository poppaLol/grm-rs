//! Judging an engine's result against the evaluator's answer.
//!
//! Rows are compared by `key`. The evaluator gives its own page and the
//! whole result as runs of tied entities. A returned page is right when it
//! is as long as the evaluator's page, has no duplicates, and each row comes
//! from the run that covers its position.
//! So an ordered query is held to its order, an unordered one is compared as
//! a set, and ties may come back in any order.

use std::collections::BTreeSet;

use crate::evaluator::Outcome;
use crate::query::Query;

/// `Ok` when `actual` is a right answer. `Err` describes the disagreement.
pub fn judge(
    query: &Query,
    expected: &Outcome,
    actual: &Result<Vec<String>, String>,
) -> Result<(), String> {
    let answer = match (expected, actual) {
        (Outcome::Undecided(why), _) => {
            panic!("an undecided query must not be judged: {why}")
        }
        (Outcome::TypeError(_), Err(_)) => return Ok(()),
        (Outcome::TypeError(why), Ok(rows)) => {
            return Err(format!(
                "expected an error ({why}), engine returned {rows:?}"
            ));
        }
        (Outcome::Rows(answer), Err(message)) => {
            return Err(format!(
                "expected {:?}, engine failed: {message}",
                answer.keys
            ));
        }
        (Outcome::Rows(answer), Ok(_)) => answer,
    };
    let rows = actual.as_ref().expect("matched above");
    let disagreement = |what: &str| {
        Err(format!(
            "{what}: expected {:?}, engine returned {rows:?}",
            answer.keys
        ))
    };

    // The run each position of the unpaged result belongs to.
    let runs = answer
        .groups
        .iter()
        .flat_map(|group| std::iter::repeat_n(group, group.len()))
        .collect::<Vec<_>>();
    // The evaluator did the paging: its page says how many rows there are,
    // and the offset says which runs they come from.
    let start = query.offset.unwrap_or(0).min(runs.len());
    let length = answer.keys.len();
    assert!(
        start + length <= runs.len(),
        "the evaluator's page does not fit its own unpaged result"
    );

    let distinct = rows.iter().collect::<BTreeSet<_>>();
    if distinct.len() != rows.len() {
        return disagreement("duplicate rows");
    }
    let everything = answer.groups.iter().flatten().collect::<BTreeSet<_>>();
    if rows.iter().any(|row| !everything.contains(row)) {
        return disagreement("rows that match nothing");
    }
    if rows.len() < length {
        return disagreement("missing rows");
    }
    if rows.len() > length {
        return disagreement("extra rows");
    }
    for (position, row) in rows.iter().enumerate() {
        if !runs[start + position].contains(row) {
            return disagreement("wrong order");
        }
    }
    Ok(())
}
