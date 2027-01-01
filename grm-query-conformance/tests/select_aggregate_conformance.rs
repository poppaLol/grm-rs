//! Aggregated selects (ADR 0017 step 2): every case of the aggregate corpus,
//! in-memory engine against the reference evaluator, and properties that tie
//! an aggregated select to the plain select over the same paths.

use std::collections::{BTreeMap, BTreeSet};

use grm_query_conformance::engine::Engine;
use grm_query_conformance::graph::reference_graph;
use grm_query_conformance::select::aggregate_corpus::{
    AGGREGATE_ANSWERS_FILE, aggregate_corpus, functions_for,
};
use grm_query_conformance::select::answers::render_select;
use grm_query_conformance::select::compare::judge_select;
use grm_query_conformance::select::corpus::select_corpus;
use grm_query_conformance::select::evaluator::{SelectOutcome, evaluate_select, same_row};
use grm_query_conformance::select::query::{
    Aggregate, AggregateFn, Cell, OrderBy, Row, SelectQuery,
};
use grm_query_conformance::surface::{
    AGGREGATE_SURFACES, SELECT_SURFACES, aggregate_cases_for_surface,
};
use grm_query_conformance::value::{Kind, Val};
use grm_query_conformance::{check_or_update, known};

#[tokio::test]
async fn aggregated_select_matches_the_reference_evaluator() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;

    let mut ran = BTreeMap::new();
    let mut failed = BTreeMap::new();
    for case in aggregate_corpus(&graph) {
        let id = format!("select-aggregate/{}", case.id);
        let expected = evaluate_select(&graph, &case.query);
        let actual = engine.select(&case.query).await;
        if let Err(what) = judge_select(&case.query, &expected, &actual) {
            failed.insert(id.clone(), what);
        }
        ran.insert(id, case.description);
    }

    if let Err(report) = known::reconcile("select-aggregate", &ran, &failed) {
        panic!("{report}");
    }
}

#[test]
fn expected_aggregate_answers_file_is_current() {
    let graph = reference_graph();
    let text = render_select(&graph, &aggregate_corpus(&graph));
    if let Err(message) = check_or_update(AGGREGATE_ANSWERS_FILE, &text) {
        panic!("{message}");
    }
}

/// The corpus is the same on every run, every case is decided, none of its
/// cases is a plain select, and every kind of case the aggregation contract
/// names is there in numbers.
#[test]
fn aggregate_corpus_is_deterministic_decided_and_covers_the_contract() {
    let graph = reference_graph();
    let first = aggregate_corpus(&graph);
    let second = aggregate_corpus(&graph);
    assert_eq!(first.len(), second.len());

    let plain_ids = select_corpus(&graph)
        .into_iter()
        .map(|case| case.id)
        .collect::<BTreeSet<_>>();
    let mut ids = BTreeSet::new();
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    let mut tally = |what: &str, holds: bool| {
        *count.entry(what.to_string()).or_default() += usize::from(holds);
    };
    for (left, right) in first.iter().zip(&second) {
        assert_eq!(left.id, right.id);
        assert_eq!(left.query, right.query);
        assert!(ids.insert(left.id.clone()), "duplicate id {}", left.id);
        assert!(!plain_ids.contains(&left.id), "{} is a plain case", left.id);

        let query = &left.query;
        assert!(!query.aggregates.is_empty(), "{}", left.description);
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
        let width = query.columns.len();
        let aggregate_cells = || {
            all_rows.iter().flat_map(|row| {
                row[width..]
                    .iter()
                    .zip(&query.aggregates)
                    .map(|(cell, aggregate)| (cell, aggregate.function))
            })
        };
        let result_of = |kind: Kind| {
            aggregate_cells().any(|(cell, function)| {
                function == AggregateFn::Sum
                    && matches!(cell, Cell::Value(value) if value.kind() == kind)
            })
        };

        for function in AggregateFn::ALL {
            tally(
                &format!("{function:?}"),
                query
                    .aggregates
                    .iter()
                    .any(|aggregate| aggregate.function == function),
            );
        }
        tally(
            "a count of paths",
            query.aggregates.contains(&Aggregate::count_paths()),
        );
        tally("no grouping columns", width == 0);
        tally("several grouping columns", width > 1);
        tally("several aggregates", query.aggregates.len() > 1);
        tally(
            "grouped by a whole node or edge",
            query.columns.iter().any(|column| column.field.is_none()),
        );
        tally(
            "a group of the paths that lack the grouping field",
            all_rows
                .iter()
                .any(|row| row[..width].contains(&Cell::Null)),
        );
        tally(
            "a null aggregate",
            aggregate_cells().any(|(cell, _)| *cell == Cell::Null),
        );
        tally(
            "a sum of nothing",
            aggregate_cells().any(|(cell, function)| {
                function == AggregateFn::Sum
                    && matches!(
                        cell,
                        Cell::Value(Val::Int(0)) | Cell::Value(Val::Float(0.0))
                    )
            }),
        );
        tally("an int sum", result_of(Kind::Int));
        tally("a float sum", result_of(Kind::Float));
        tally("a decimal sum", result_of(Kind::Decimal));
        tally("a duration sum", result_of(Kind::Duration));
        tally(
            "an id aggregate",
            aggregate_cells().any(|(cell, _)| matches!(cell, Cell::Id(_))),
        );
        tally(
            "nothing matched, one row",
            width == 0 && {
                let paths = aggregate_cells()
                    .find(|(_, function)| *function == AggregateFn::Count)
                    .map(|(cell, _)| cell.clone());
                paths == Some(Cell::Value(Val::Int(0)))
            },
        );
        tally("nothing matched, no rows", width > 0 && all_rows.is_empty());
        tally(
            "ordered by an aggregate",
            query.order.iter().any(|term| match &term.by {
                OrderBy::Column(name) => query
                    .aggregates
                    .iter()
                    .any(|aggregate| aggregate.output_name() == *name),
                OrderBy::Field { .. } => false,
            }),
        );
        tally(
            "ordered by a grouping value",
            query.order.iter().any(|term| match &term.by {
                OrderBy::Column(name) => query
                    .columns
                    .iter()
                    .any(|column| column.output_name() == *name),
                OrderBy::Field { .. } => true,
            }),
        );
        tally("unordered", query.order.is_empty() && all_rows.len() > 1);
        tally(
            "tied rows",
            !query.order.is_empty() && table.groups.iter().any(|run| run.len() > 1),
        );
        tally("paged", query.limit.is_some() || query.offset.is_some());
        tally("several steps", query.steps.len() > 1);
        tally(
            "a filter",
            !query.root_filters.is_empty()
                || query
                    .steps
                    .iter()
                    .any(|step| !step.edge_filters.is_empty() || !step.end_filters.is_empty()),
        );
        tally("distinct", query.distinct);
    }

    assert!(
        first.len() >= 500,
        "the aggregate corpus has only {} cases",
        first.len()
    );
    for (what, at_least) in [
        ("Count", 150),
        ("CountDistinct", 150),
        ("Sum", 60),
        ("Min", 100),
        ("Max", 100),
        ("Avg", 40),
        ("a count of paths", 150),
        ("no grouping columns", 150),
        ("several grouping columns", 1),
        ("several aggregates", 200),
        ("grouped by a whole node or edge", 20),
        ("a group of the paths that lack the grouping field", 40),
        ("a null aggregate", 40),
        ("a sum of nothing", 5),
        ("an int sum", 20),
        ("a float sum", 10),
        ("a decimal sum", 10),
        ("a duration sum", 5),
        ("an id aggregate", 20),
        ("nothing matched, one row", 20),
        ("nothing matched, no rows", 20),
        ("ordered by an aggregate", 40),
        ("ordered by a grouping value", 100),
        ("unordered", 20),
        ("tied rows", 10),
        ("paged", 60),
        ("several steps", 100),
        ("a filter", 100),
        ("distinct", 20),
        ("refused", 30),
    ] {
        let found = count.get(what).copied().unwrap_or(0);
        assert!(
            found >= at_least,
            "only {found} aggregate cases with {what}, expected at least {at_least}"
        );
    }

    // Every kind is summed or refused by name, so a kind cannot drop out of
    // the corpus unseen if a field of the graph changes.
    for kind in Kind::ALL {
        let summed = functions_for(kind).contains(&AggregateFn::Sum);
        assert_eq!(
            summed,
            matches!(
                kind,
                Kind::Int | Kind::Float | Kind::Decimal | Kind::Duration
            ),
            "{kind:?}"
        );
    }
}

fn bag(rows: impl Iterator<Item = Row>) -> Vec<String> {
    let mut lines = rows
        .map(|row| grm_query_conformance::select::query::row_text(&row))
        .collect::<Vec<_>>();
    lines.sort();
    lines
}

/// An aggregated select is tied to the plain selects over the same paths,
/// in the engine, with no reference:
///
/// - its groups are the rows of the distinct select of its grouping columns;
/// - the counts of its groups add up to the rows of the plain select;
/// - a limit does not change a group's totals: each row of a page is a row
///   of the unpaged result.
#[tokio::test]
async fn the_groups_are_the_distinct_rows_and_their_counts_are_the_plain_rows() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;

    let mut ran = BTreeMap::new();
    let mut failed = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for case in aggregate_corpus(&graph) {
        let mut query = case.query.unpaged();
        if !matches!(evaluate_select(&graph, &query), SelectOutcome::Rows(_)) {
            continue;
        }
        // The grouping of the case, with a count of paths as its only
        // aggregate, and no order: the property is about which groups there
        // are, not where they come.
        query.aggregates = vec![Aggregate::count_paths().named("paths in the group")];
        query.order.clear();
        query.distinct = false;
        if query.columns.is_empty() || !seen.insert(serde_json::to_string(&query).unwrap()) {
            continue;
        }
        let id = format!("select-aggregate-rows/{}", case.id);
        ran.insert(id.clone(), query.describe());

        let plain = SelectQuery {
            aggregates: vec![],
            ..query.clone()
        };
        let distinct = SelectQuery {
            distinct: true,
            ..plain.clone()
        };
        let first_page = SelectQuery {
            limit: Some(2),
            ..query.clone()
        };
        let verdict = match (
            engine.select(&query).await,
            engine.select(&plain).await,
            engine.select(&distinct).await,
            engine.select(&first_page).await,
        ) {
            (Ok(grouped), Ok(plain), Ok(distinct), Ok(page)) => {
                let width = query.columns.len();
                let keys = || grouped.rows.iter().map(|row| row[..width].to_vec());
                let total = grouped
                    .rows
                    .iter()
                    .map(|row| match &row[width] {
                        Cell::Value(Val::Int(count)) => *count,
                        other => panic!("a count is an int, got {other:?}"),
                    })
                    .sum::<i64>();
                if bag(keys()) != bag(distinct.rows.iter().cloned()) {
                    Err("the groups are not the distinct rows".to_string())
                } else if total != plain.rows.len() as i64 {
                    Err(format!(
                        "the counts add up to {total} for {} paths",
                        plain.rows.len()
                    ))
                } else if page.rows.len() != grouped.rows.len().min(2)
                    || !page
                        .rows
                        .iter()
                        .all(|row| grouped.rows.iter().any(|whole| same_row(whole, row)))
                {
                    Err("a page holds a row the unpaged result does not".to_string())
                } else {
                    Ok(())
                }
            }
            (grouped, plain, distinct, page) => Err(format!(
                "grouped: {:?}; plain: {:?}; distinct: {:?}; page: {:?}",
                grouped.err(),
                plain.err(),
                distinct.err(),
                page.err()
            )),
        };
        if let Err(what) = verdict {
            failed.insert(id, what);
        }
    }
    assert!(ran.len() >= 60, "only {} groupings were checked", ran.len());

    if let Err(report) = known::reconcile("select-aggregate-rows", &ran, &failed) {
        panic!("{report}");
    }
}

/// The list in `surface.rs` decides which surfaces run aggregate cases: the
/// gRPC service does, and no surface runs them that cannot send a select.
#[test]
fn the_other_surfaces_take_aggregate_cases_from_one_list() {
    let graph = reference_graph();
    let whole = aggregate_corpus(&graph).len();
    let surfaces = known::SUITES
        .iter()
        .map(|(_, surface)| *surface)
        .filter(|surface| *surface != known::ENGINE)
        .collect::<BTreeSet<_>>();
    for listed in AGGREGATE_SURFACES {
        assert!(surfaces.contains(listed), "'{listed}' is not a surface");
        assert!(
            SELECT_SURFACES.contains(&listed),
            "'{listed}' sends aggregates and not selects"
        );
    }
    for surface in surfaces {
        let cases = aggregate_cases_for_surface(&graph, surface);
        if AGGREGATE_SURFACES.contains(&surface) {
            assert_eq!(cases.len(), whole, "{surface}");
        } else {
            assert!(cases.is_empty(), "{surface}");
        }
    }
    assert_eq!(AGGREGATE_SURFACES, ["grpc-service"]);
}
