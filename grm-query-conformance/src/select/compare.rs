//! Judging a select's rows against the evaluator's table.
//!
//! The evaluator gives its own page and the whole result as runs of tied
//! rows. A returned page is right when its columns are the evaluator's, it
//! is as long as the evaluator's page, and the rows returned at the positions
//! a run covers are rows of that run, each used no more often than the run
//! holds it. So an ordered select is held to its order, an unordered one is
//! compared as a bag of rows, and ties may come back in any order.
//!
//! Rows are a bag, not a set: a select without `distinct` may hold the same
//! row many times, and each copy counts.

use crate::select::evaluator::{SelectOutcome, Table, same_row};
use crate::select::query::{Row, SelectQuery, row_text};

/// What a surface returned for a select: column names, then rows.
#[derive(Debug, Clone, PartialEq)]
pub struct Returned {
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
}

fn rows_text(rows: &[Row]) -> String {
    let lines = rows.iter().map(|row| row_text(row)).collect::<Vec<_>>();
    format!("[{}]", lines.join(", "))
}

/// `Ok` when `actual` is a right answer. `Err` describes the disagreement.
pub fn judge_select(
    query: &SelectQuery,
    expected: &SelectOutcome,
    actual: &Result<Returned, String>,
) -> Result<(), String> {
    let table: &Table = match (expected, actual) {
        (SelectOutcome::Undecided(why), _) => {
            panic!("an undecided select must not be judged: {why}")
        }
        (SelectOutcome::Error(_), Err(_)) => return Ok(()),
        (SelectOutcome::Error(why), Ok(returned)) => {
            return Err(format!(
                "expected an error ({why}), engine returned {}",
                rows_text(&returned.rows)
            ));
        }
        (SelectOutcome::Rows(table), Err(message)) => {
            return Err(format!(
                "expected {}, engine failed: {message}",
                rows_text(&table.rows)
            ));
        }
        (SelectOutcome::Rows(table), Ok(_)) => table,
    };
    let returned = actual.as_ref().expect("matched above");
    let disagreement = |what: &str| {
        Err(format!(
            "{what}: expected {}, engine returned {}",
            rows_text(&table.rows),
            rows_text(&returned.rows)
        ))
    };

    if returned.columns != table.columns {
        return Err(format!(
            "wrong columns: expected {:?}, engine returned {:?}",
            table.columns, returned.columns
        ));
    }
    if returned
        .rows
        .iter()
        .any(|row| row.len() != table.columns.len())
    {
        return disagreement("a row is not as wide as the columns");
    }
    if returned.rows.len() < table.rows.len() {
        return disagreement("missing rows");
    }
    if returned.rows.len() > table.rows.len() {
        return disagreement("extra rows");
    }

    // Walk the runs of the unpaged result. The rows returned at the
    // positions a run covers must come from that run, each copy once.
    let total: usize = table.groups.iter().map(Vec::len).sum();
    let start = query.offset.unwrap_or(0).min(total);
    let end = start + returned.rows.len();
    let mut run_start = 0;
    for run in &table.groups {
        let run_end = run_start + run.len();
        let from = run_start.max(start);
        let to = run_end.min(end);
        if from < to {
            let mut unused = run.iter().collect::<Vec<_>>();
            for row in &returned.rows[from - start..to - start] {
                let Some(found) = unused.iter().position(|candidate| same_row(candidate, row))
                else {
                    return disagreement(if table.groups.len() == 1 {
                        "wrong rows"
                    } else {
                        "wrong rows or wrong order"
                    });
                };
                unused.swap_remove(found);
            }
        }
        run_start = run_end;
    }
    assert!(
        end <= run_start,
        "the evaluator's page does not fit its own unpaged result"
    );
    Ok(())
}
