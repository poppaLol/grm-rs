//! Select: every case of the select corpus, in-memory engine against the
//! reference evaluator, and properties that need no reference.

use std::collections::{BTreeMap, BTreeSet};

use grm_query_conformance::corpus::shapes;
use grm_query_conformance::engine::Engine;
use grm_query_conformance::evaluator::{Outcome, evaluate};
use grm_query_conformance::graph::reference_graph;
use grm_query_conformance::query::{Dir, Ret};
use grm_query_conformance::select::answers::{SELECT_ANSWERS_FILE, render_select};
use grm_query_conformance::select::compare::judge_select;
use grm_query_conformance::select::corpus::{select_corpus, steps_of};
use grm_query_conformance::select::evaluator::{SelectOutcome, evaluate_select, same_row};
use grm_query_conformance::select::query::{Cell, Column, OrderBy, Row, SelectQuery, row_text};
use grm_query_conformance::surface::{
    SELECT_SURFACES, select_cases_for_surface, select_on_surface,
};
use grm_query_conformance::{check_or_update, known};

#[tokio::test]
async fn select_matches_the_reference_evaluator() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;

    let mut ran = BTreeMap::new();
    let mut failed = BTreeMap::new();
    for case in select_corpus(&graph) {
        let id = format!("select/{}", case.id);
        let expected = evaluate_select(&graph, &case.query);
        let actual = engine.select(&case.query).await;
        if let Err(what) = judge_select(&case.query, &expected, &actual) {
            failed.insert(id.clone(), what);
        }
        ran.insert(id, case.description);
    }

    if let Err(report) = known::reconcile("select", &ran, &failed) {
        panic!("{report}");
    }
}

#[test]
fn expected_select_answers_file_is_current() {
    let graph = reference_graph();
    let text = render_select(&graph, &select_corpus(&graph));
    if let Err(message) = check_or_update(SELECT_ANSWERS_FILE, &text) {
        panic!("{message}");
    }
}

/// The corpus is the same on every run, every case is decided, and every
/// kind of case the select contract names is there in numbers.
#[test]
fn select_corpus_is_deterministic_decided_and_covers_the_contract() {
    let graph = reference_graph();
    let first = select_corpus(&graph);
    let second = select_corpus(&graph);
    assert_eq!(first.len(), second.len());

    let mut ids = BTreeSet::new();
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    let mut tally = |what: &'static str, holds: bool| {
        *count.entry(what).or_default() += usize::from(holds);
    };
    for (left, right) in first.iter().zip(&second) {
        assert_eq!(left.id, right.id);
        assert_eq!(left.query, right.query);
        assert!(ids.insert(left.id.clone()), "duplicate id {}", left.id);

        let query = &left.query;
        let table = match evaluate_select(&graph, query) {
            SelectOutcome::Undecided(why) => {
                panic!("{} is undecided ({why}): {}", left.id, left.description)
            }
            SelectOutcome::Error(_) => {
                tally("refused", true);
                continue;
            }
            SelectOutcome::Rows(table) => table,
        };
        let all_rows = table.groups.iter().flatten().collect::<Vec<_>>();
        let returned = |var: &str, field: &str| {
            query
                .columns
                .iter()
                .any(|column| column.var == var && column.field.as_deref() == Some(field))
        };
        tally("several columns", query.columns.len() > 1);
        tally(
            "a field projection",
            query.columns.iter().any(|column| column.field.is_some()),
        );
        tally(
            "a whole node or edge",
            query.columns.iter().any(|column| column.field.is_none()),
        );
        tally(
            "a null cell",
            all_rows.iter().any(|row| row.contains(&Cell::Null)),
        );
        tally(
            "ordered by a field that is not returned",
            query.order.iter().any(|term| match &term.by {
                OrderBy::Field { var, field } => !returned(var, field),
                OrderBy::Column(_) => false,
            }),
        );
        tally(
            "ordered by a column",
            query
                .order
                .iter()
                .any(|term| matches!(term.by, OrderBy::Column(_))),
        );
        tally("distinct", query.distinct);
        let repeats = (0..all_rows.len()).any(|index| {
            all_rows[..index]
                .iter()
                .any(|row| same_row(row, all_rows[index]))
        });
        tally("repeated rows kept", !query.distinct && repeats);
        tally("paged", query.limit.is_some() || query.offset.is_some());
        tally(
            "the first step's edge, of several steps",
            query.steps.len() > 1
                && query.columns.iter().any(|column| {
                    column.var == "edge1" || Some(&column.var) == query.steps[0].edge_alias.as_ref()
                }),
        );
        tally(
            "direction both",
            query.steps.iter().any(|step| step.dir == Dir::Both),
        );
        tally(
            "a filter on an earlier step",
            query.steps.len() > 1
                && (!query.steps[0].edge_filters.is_empty()
                    || !query.steps[0].end_filters.is_empty()),
        );
        tally(
            "an alias",
            query.root_alias.is_some()
                || query
                    .steps
                    .iter()
                    .any(|step| step.edge_alias.is_some() || step.end_alias.is_some()),
        );
        tally(
            "an id cell",
            all_rows
                .iter()
                .any(|row| row.iter().any(|cell| matches!(cell, Cell::Id(_)))),
        );
        tally("no rows", all_rows.is_empty());
    }

    assert!(
        first.len() >= 500,
        "the select corpus has only {} cases",
        first.len()
    );
    for (what, at_least) in [
        ("several columns", 200),
        ("a field projection", 300),
        ("a whole node or edge", 40),
        ("a null cell", 100),
        ("ordered by a field that is not returned", 100),
        ("ordered by a column", 80),
        ("distinct", 80),
        ("repeated rows kept", 20),
        ("paged", 100),
        ("the first step's edge, of several steps", 40),
        ("direction both", 60),
        ("a filter on an earlier step", 20),
        ("an alias", 20),
        ("an id cell", 15),
        ("no rows", 20),
        ("refused", 40),
    ] {
        let found = count.get(what).copied().unwrap_or(0);
        assert!(
            found >= at_least,
            "only {found} select cases with {what}, expected at least {at_least}"
        );
    }
}

fn bag(rows: &[Row]) -> Vec<String> {
    let mut lines = rows.iter().map(|row| row_text(row)).collect::<Vec<_>>();
    lines.sort();
    lines
}

/// Paging is a window on the unpaged result: pages of three laid end to end
/// hold the rows of the unpaged select, each as often. Where the order tells
/// every row apart, they are the same sequence.
#[tokio::test]
async fn select_pages_tile_the_unpaged_result() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;

    let mut ran = BTreeMap::new();
    let mut failed = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for case in select_corpus(&graph) {
        let query = case.query.unpaged();
        let SelectOutcome::Rows(table) = evaluate_select(&graph, &query) else {
            continue;
        };
        // An unordered select promises no order, so its pages need not agree
        // from one call to the next.
        if query.order.is_empty() || !seen.insert(serde_json::to_string(&query).unwrap()) {
            continue;
        }
        let id = format!("select-pages/{}", case.id);
        ran.insert(id.clone(), query.describe());

        let whole = match engine.select(&query).await {
            Ok(returned) => returned.rows,
            Err(message) => {
                failed.insert(id, format!("the unpaged select failed: {message}"));
                continue;
            }
        };
        let mut tiled: Vec<Row> = Vec::new();
        let mut offset = 0;
        loop {
            let mut page = query.clone();
            (page.limit, page.offset) = (Some(3), Some(offset));
            match engine.select(&page).await {
                Ok(returned) if returned.rows.is_empty() => break,
                Ok(returned) => tiled.extend(returned.rows),
                Err(message) => {
                    failed.insert(id.clone(), format!("page at {offset} failed: {message}"));
                    break;
                }
            }
            offset += 3;
        }
        let total_order = table.groups.iter().all(|group| group.len() == 1);
        if bag(&tiled) != bag(&whole) {
            failed.insert(id, "the pages do not hold the unpaged rows".to_string());
        } else if total_order && tiled != whole {
            failed.insert(id, "the pages are not in the unpaged order".to_string());
        }
    }
    assert!(ran.len() >= 200, "only {} selects were paged", ran.len());

    if let Err(report) = known::reconcile("select-pages", &ran, &failed) {
        panic!("{report}");
    }
}

/// A distinct select of one whole node or edge is the find that returns it:
/// the same records, each once. This ties the two query forms together, in
/// the engine and in the two evaluators.
#[tokio::test]
async fn a_distinct_select_of_one_entity_is_the_find() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;

    let mut ran = BTreeMap::new();
    let mut failed = BTreeMap::new();
    for shape in shapes() {
        for ret in Ret::ALL {
            let find = shape.query(ret);
            let var = match ret {
                Ret::Root => "root",
                Ret::End => "end",
                Ret::Edge => "edge",
            };
            let mut select = SelectQuery::new(shape.root, steps_of(&shape), vec![Column::var(var)]);
            select.distinct = true;
            let id = format!(
                "select-find/{}",
                grm_query_conformance::corpus::case_id(&find)
            );
            ran.insert(id.clone(), select.describe());

            let keys_of = |rows: &[Row]| {
                rows.iter()
                    .map(|row| match &row[0] {
                        Cell::Node(key) | Cell::Edge(key) => key.clone(),
                        other => panic!("expected a node or an edge, got {other:?}"),
                    })
                    .collect::<BTreeSet<_>>()
            };

            // The two evaluators agree with each other.
            let Outcome::Rows(found) = evaluate(&graph, &find) else {
                panic!("{} has no answer", find.describe());
            };
            let SelectOutcome::Rows(selected) = evaluate_select(&graph, &select) else {
                panic!("{} has no answer", select.describe());
            };
            let expected = found.keys.iter().cloned().collect::<BTreeSet<_>>();
            assert_eq!(
                keys_of(&selected.rows),
                expected,
                "the evaluators disagree on {}",
                select.describe()
            );
            assert_eq!(selected.rows.len(), expected.len());

            // And so does the engine.
            let verdict = match (engine.keys(&find).await, engine.select(&select).await) {
                (Ok(found), Ok(selected)) => {
                    let found = found.into_iter().collect::<BTreeSet<_>>();
                    if selected.rows.len() != found.len() {
                        Err(format!(
                            "the select returned {} rows for {} records",
                            selected.rows.len(),
                            found.len()
                        ))
                    } else if keys_of(&selected.rows) != found {
                        Err("the select and the find return different records".to_string())
                    } else {
                        Ok(())
                    }
                }
                (found, selected) => Err(format!(
                    "find: {:?}; select: {:?}",
                    found.err(),
                    selected.err()
                )),
            };
            if let Err(what) = verdict {
                failed.insert(id, what);
            }
        }
    }

    if let Err(report) = known::reconcile("select-find", &ran, &failed) {
        panic!("{report}");
    }
}

/// The list in `surface.rs` is the one place that decides which of the other
/// surfaces run select cases: a surface that can send a select runs the
/// whole select corpus, and one that cannot yet runs none.
#[test]
fn the_other_surfaces_take_select_cases_from_one_list() {
    let graph = reference_graph();
    let whole = select_corpus(&graph).len();
    let surfaces = known::SUITES
        .iter()
        .map(|(_, surface)| *surface)
        .filter(|surface| *surface != known::ENGINE)
        .collect::<BTreeSet<_>>();
    for listed in SELECT_SURFACES {
        assert!(surfaces.contains(listed), "'{listed}' is not a surface");
    }
    for surface in surfaces {
        let cases = select_cases_for_surface(&graph, surface);
        if select_on_surface(surface) {
            assert_eq!(cases.len(), whole, "{surface}");
        } else {
            assert!(cases.is_empty(), "{surface}");
        }
    }
    assert_eq!(
        SELECT_SURFACES,
        [
            "grpc-service",
            "cli-service",
            "mcp-local",
            "mcp-grpc",
            "python-embedded",
            "python-service"
        ]
    );
}
