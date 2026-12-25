//! The evaluator checked against answers worked out by hand from the graph
//! tables in `src/graph.rs`. The engine is not involved.

use grm_query_conformance::evaluator::{Outcome, evaluate};
use grm_query_conformance::graph::reference_graph;
use grm_query_conformance::query::{Dir, Filter, Op, Order, Query, Ret, Step};
use grm_query_conformance::value::Val;

fn text(value: &str) -> Val {
    Val::String(value.to_string())
}

fn key_is(key: &str) -> Vec<Filter> {
    vec![Filter::new("key", Op::Eq, text(key))]
}

fn links(dir: Dir) -> Step {
    Step::new(dir, "LINKS", "Item")
}

/// The result as a sorted set of keys.
fn set(query: &Query) -> Vec<String> {
    let mut keys = sequence(query);
    keys.sort();
    keys
}

fn sequence(query: &Query) -> Vec<String> {
    match evaluate(&reference_graph(), query) {
        Outcome::Rows(answer) => answer.keys,
        other => panic!("expected rows, got {other:?}"),
    }
}

fn groups(query: &Query) -> Vec<Vec<String>> {
    match evaluate(&reference_graph(), query) {
        Outcome::Rows(answer) => answer
            .groups
            .into_iter()
            .map(|mut group| {
                group.sort();
                group
            })
            .collect(),
        other => panic!("expected rows, got {other:?}"),
    }
}

fn flat_item(filter: Filter) -> Query {
    let mut query = Query::flat("Item");
    query.root_filters = vec![filter];
    query
}

#[test]
fn both_takes_a_self_loop_once() {
    let mut query = Query::traverse("Item", vec![links(Dir::Both)], Ret::Edge);
    query.root_filters = key_is("i10");
    assert_eq!(sequence(&query), ["l15", "l17"]);
    query.ret = Ret::End;
    assert_eq!(set(&query), ["i10", "i11"]);
}

#[test]
fn a_missing_field_fails_every_operator() {
    let named = [
        "i01", "i02", "i03", "i04", "i05", "i06", "i07", "i08", "i09", "i10", "i11",
    ];
    assert_eq!(
        set(&flat_item(Filter::new("name", Op::Ne, text("zzz-none")))),
        named
    );
    assert_eq!(
        set(&flat_item(Filter::new("name", Op::Contains, text("")))),
        named
    );
    assert_eq!(
        set(&flat_item(Filter::new("rank", Op::Ne, Val::Int(2)))),
        ["i01", "i05", "i06", "i08", "i10"]
    );
}

#[test]
fn missing_values_sort_last_ascending_and_first_descending() {
    let mut query = Query::flat("Item");
    query.order = vec![Order::asc("rank")];
    let ascending = groups(&query);
    assert_eq!(
        ascending,
        [
            vec!["i01", "i05", "i10"],
            vec!["i02", "i03", "i09"],
            vec!["i06", "i08"],
            vec!["i04", "i07", "i11", "i12"],
        ]
    );
    query.order = vec![Order::desc("rank")];
    let mut descending = groups(&query);
    descending.reverse();
    assert_eq!(descending, ascending);
}

#[test]
fn a_relationship_may_repeat_across_hops() {
    let mut query = Query::traverse("Item", vec![links(Dir::Out), links(Dir::In)], Ret::End);
    query.root_filters = key_is("i01");
    // Out to i02, i03 and i04, then back in: i01 over the same edges, and
    // i02 over the parallel edges into i03.
    assert_eq!(set(&query), ["i01", "i02"]);
}

#[test]
fn filters_see_every_path_before_dedupe() {
    let mut query = Query::traverse(
        "Owner",
        vec![Step::new(Dir::Out, "OWNS", "Item")],
        Ret::Root,
    );
    query.end_filters = key_is("i02");
    // o1 reaches i01 first; its path to i02 still counts.
    assert_eq!(set(&query), ["o1", "o2"]);
}

#[test]
fn parallel_edges_are_two_edges_and_one_end() {
    let mut query = Query::traverse("Item", vec![links(Dir::Out)], Ret::Edge);
    query.root_filters = key_is("i02");
    assert_eq!(set(&query), ["l04", "l07", "l08"]);
    query.ret = Ret::End;
    assert_eq!(set(&query), ["i03", "i05"]);
}

#[test]
fn a_three_cycle_comes_back_to_its_start() {
    let out = links(Dir::Out);
    let mut query = Query::traverse("Item", vec![out.clone(), out.clone(), out], Ret::End);
    query.root_filters = key_is("i07");
    assert_eq!(set(&query), ["i01", "i07"]);
}

#[test]
fn paging_is_offset_then_limit_and_limit_zero_is_empty() {
    let mut query = Query::flat("Item");
    query.order = vec![Order::desc("key")];
    query.offset = Some(2);
    query.limit = Some(3);
    assert_eq!(sequence(&query), ["i10", "i09", "i08"]);
    query.limit = Some(0);
    assert!(sequence(&query).is_empty());
    query.limit = None;
    query.offset = Some(1000);
    assert!(sequence(&query).is_empty());
}

#[test]
fn values_compare_by_meaning_not_by_text() {
    let greater = |field: &str, value: Val| set(&flat_item(Filter::new(field, Op::Gt, value)));
    // 10 and 1e20 are greater than 2.25; as text "10" is smaller.
    assert_eq!(
        greater("amt", Val::Decimal("2.25".into())),
        ["i03", "i07", "i11"]
    );
    // One nanosecond later counts; as text ".000000001Z" sorts before "Z".
    assert_eq!(
        greater("at", Val::DateTime("2026-06-15T10:00:00Z".into())),
        ["i03", "i07", "i11"]
    );
    assert_eq!(
        greater("dur", Val::Duration("PT60S".into())),
        ["i03", "i08"]
    );
    assert_eq!(greater("f", Val::Float(2.5)), ["i03", "i07"]);
    // Bytes 0xfb and 0xff are greater than 0x03; their base64 text is not.
    assert_eq!(greater("raw", Val::Bytes("Aw==".into())), ["i04", "i08"]);
    // -0.0 equals 0.0.
    assert_eq!(
        set(&flat_item(Filter::new("f", Op::Eq, Val::Float(0.0)))),
        ["i04", "i05"]
    );
}

#[test]
fn a_value_of_the_wrong_kind_is_a_type_error() {
    let graph = reference_graph();
    let float_on_int = flat_item(Filter::new("n", Op::Ge, Val::Float(2.5)));
    assert!(matches!(
        evaluate(&graph, &float_on_int),
        Outcome::TypeError(_)
    ));
    let int_on_float = flat_item(Filter::new("f", Op::Ge, Val::Int(2)));
    assert!(matches!(
        evaluate(&graph, &int_on_float),
        Outcome::TypeError(_)
    ));
    let contains_on_int = flat_item(Filter::new("n", Op::Contains, Val::Int(5)));
    assert!(matches!(
        evaluate(&graph, &contains_on_int),
        Outcome::Undecided(_)
    ));
}
