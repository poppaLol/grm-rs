//! The aggregation rules of the select evaluator checked against answers
//! worked out by hand from the graph tables in `src/graph.rs`. The engine is
//! not involved.

use grm_query_conformance::graph::reference_graph;
use grm_query_conformance::query::{Dir, Filter, Op};
use grm_query_conformance::select::evaluator::{SelectOutcome, Table, evaluate_select};
use grm_query_conformance::select::query::{
    Aggregate, AggregateFn, Cell, Column, Row, SelectOrder, SelectQuery, SelectStep,
};
use grm_query_conformance::value::Val;

fn int(value: i64) -> Cell {
    Cell::Value(Val::Int(value))
}

fn float(value: f64) -> Cell {
    Cell::Value(Val::Float(value))
}

fn text(value: &str) -> Cell {
    Cell::Value(Val::String(value.to_string()))
}

fn decimal(value: &str) -> Cell {
    Cell::Value(Val::Decimal(value.to_string()))
}

fn duration(value: &str) -> Cell {
    Cell::Value(Val::Duration(value.to_string()))
}

fn date(value: &str) -> Cell {
    Cell::Value(Val::Date(value.to_string()))
}

fn table(query: &SelectQuery) -> Table {
    match evaluate_select(&reference_graph(), query) {
        SelectOutcome::Rows(table) => table,
        other => panic!("expected rows, got {other:?}"),
    }
}

fn refused(query: &SelectQuery) -> bool {
    matches!(
        evaluate_select(&reference_graph(), query),
        SelectOutcome::Error(_)
    )
}

fn sum(var: &str, field: &str) -> Aggregate {
    Aggregate::of(AggregateFn::Sum, var, field)
}

fn flat(model: &str, columns: Vec<Column>, aggregates: Vec<Aggregate>) -> SelectQuery {
    SelectQuery::aggregated(model, vec![], columns, aggregates)
}

/// Owner to Item over OWNS: o1 owns three items, o2 two, o3, o4 and o5 one
/// each, and o6 none.
fn owns(columns: Vec<Column>, aggregates: Vec<Aggregate>) -> SelectQuery {
    SelectQuery::aggregated(
        "Owner",
        vec![SelectStep::new(Dir::Out, Some("OWNS"), "Item")],
        columns,
        aggregates,
    )
}

/// The float of a cell, to look at its sign.
fn float_of(cell: &Cell) -> f64 {
    match cell {
        Cell::Value(Val::Float(float)) => *float,
        other => panic!("expected a float, got {other:?}"),
    }
}

#[test]
fn a_group_is_the_paths_that_share_the_grouping_cells() {
    // share and dur of each owner's links:
    //   o1: 0.5 and PT60S, 1 and none, 0.75 and PT30S
    //   o2: none and PT30S, 0.25 and PT60S
    //   o3: 1 and none     o4: 0.5 and PT0S     o5: none and PT3600S
    let mut query = owns(
        vec![Column::field("root", "key")],
        vec![
            Aggregate::count_paths(),
            sum("edge", "share"),
            sum("edge", "dur"),
            Aggregate::of(AggregateFn::Count, "edge", "share"),
        ],
    );
    query.order = vec![SelectOrder::column("root.key", false)];
    let table = table(&query);
    assert_eq!(
        table.columns,
        [
            "root.key",
            "count(*)",
            "sum(edge.share)",
            "sum(edge.dur)",
            "count(edge.share)"
        ]
    );
    assert_eq!(
        table.rows,
        vec![
            vec![
                text("o1"),
                int(3),
                decimal("2.25"),
                duration("PT90S"),
                int(3)
            ],
            vec![
                text("o2"),
                int(2),
                decimal("0.25"),
                duration("PT90S"),
                int(1)
            ],
            // A sum with nothing to add is the zero of its kind.
            vec![text("o3"), int(1), decimal("1"), duration("PT0S"), int(1)],
            vec![text("o4"), int(1), decimal("0.5"), duration("PT0S"), int(1)],
            vec![
                text("o5"),
                int(1),
                decimal("0"),
                duration("PT3600S"),
                int(0)
            ],
            // o6 owns nothing, so no path makes a group for it.
        ]
    );
    // The order tells every group apart: each run is one row.
    assert!(table.groups.iter().all(|run| run.len() == 1));
}

#[test]
fn with_no_grouping_columns_there_is_one_row_even_over_nothing() {
    let aggregates = vec![
        Aggregate::count_paths(),
        sum("edge", "share"),
        sum("edge", "dur"),
        Aggregate::of(AggregateFn::Min, "edge", "share"),
        Aggregate::of(AggregateFn::Max, "edge", "share"),
        Aggregate::of(AggregateFn::Avg, "root", "level"),
        Aggregate::whole(AggregateFn::CountDistinct, "root"),
        Aggregate::whole(AggregateFn::CountDistinct, "end"),
        Aggregate::of(AggregateFn::CountDistinct, "edge", "share"),
    ];
    let all = owns(vec![], aggregates.clone());
    assert_eq!(
        table(&all).rows,
        vec![vec![
            int(8),
            // 0.5 + 1 + 0.25 + 1 + 0.5 + 0.75
            decimal("4"),
            // 60 + 30 + 60 + 0 + 3600 + 30 seconds
            duration("PT3780S"),
            decimal("0.25"),
            decimal("1"),
            // The level of the root of each path: 1, 1, 1, 2, 2, 2, 3, and
            // o5 has none.
            float(12.0 / 7.0),
            int(5),
            // i01 and i02 are each owned twice.
            int(6),
            // 0.5, 1, 0.25 and 0.75
            int(4),
        ]]
    );

    let mut nothing = all.clone();
    nothing.root_filters = vec![Filter::new("key", Op::Eq, Val::String("o6".into()))];
    assert_eq!(
        table(&nothing).rows,
        vec![vec![
            int(0),
            decimal("0"),
            duration("PT0S"),
            Cell::Null,
            Cell::Null,
            Cell::Null,
            int(0),
            int(0),
            int(0),
        ]]
    );
    // With a grouping column, nothing matched is no rows.
    nothing.columns = vec![Column::field("root", "key")];
    assert!(table(&nothing).rows.is_empty());
    // The one row is paged like any other.
    let mut skipped = all;
    skipped.offset = Some(1);
    assert!(table(&skipped).rows.is_empty());
}

#[test]
fn the_paths_that_lack_the_grouping_field_are_a_group_and_nulls_sort_last_ascending() {
    // Tag weights: t1 1, t2 2, t3 2, t4 none, t5 3, t6 1, t7 none.
    // Tag scores:  t1 0.5, t2 1.5, t4 0.5, t5 2.5, and the rest none.
    let mut query = flat(
        "Tag",
        vec![Column::field("root", "weight")],
        vec![Aggregate::count_paths(), sum("root", "score")],
    );
    query.order = vec![SelectOrder::column("root.weight", false)];
    let ascending: Vec<Row> = vec![
        vec![int(1), int(2), float(0.5)],
        vec![int(2), int(2), float(1.5)],
        vec![int(3), int(1), float(2.5)],
        vec![Cell::Null, int(2), float(0.5)],
    ];
    assert_eq!(table(&query).rows, ascending);

    query.order = vec![SelectOrder::column("root.weight", true)];
    let descending = ascending.iter().rev().cloned().collect::<Vec<_>>();
    assert_eq!(table(&query).rows, descending);

    // Ordered by an aggregate: the three groups of two paths tie and are
    // one run, in which any order is right.
    query.order = vec![SelectOrder::column("count(*)", false)];
    let by_count = table(&query);
    assert_eq!(by_count.groups.len(), 2);
    assert_eq!(by_count.groups[0], vec![vec![int(3), int(1), float(2.5)]]);
    assert_eq!(by_count.groups[1].len(), 3);

    // With no order at all the groups are one run: a bag of rows.
    query.order.clear();
    assert_eq!(table(&query).groups.len(), 1);
}

#[test]
fn every_function_over_the_tags() {
    let row = table(&flat(
        "Tag",
        vec![],
        vec![
            sum("root", "weight"),
            Aggregate::of(AggregateFn::Avg, "root", "weight"),
            sum("root", "score"),
            Aggregate::of(AggregateFn::Avg, "root", "score"),
            Aggregate::of(AggregateFn::CountDistinct, "root", "weight"),
            Aggregate::of(AggregateFn::Count, "root", "label"),
            Aggregate::of(AggregateFn::Min, "root", "on"),
            Aggregate::of(AggregateFn::Max, "root", "on"),
            // Strings order by their bytes: "=" is before every letter, and
            // "re>d" is before "red".
            Aggregate::of(AggregateFn::Min, "root", "label"),
            Aggregate::of(AggregateFn::Max, "root", "label"),
        ],
    ))
    .rows
    .remove(0);
    assert_eq!(
        row,
        vec![
            int(9),
            float(1.8),
            float(5.0),
            float(1.25),
            int(3),
            int(6),
            date("2026-01-01"),
            date("2026-03-01"),
            text("="),
            text("red"),
        ]
    );
}

#[test]
fn an_int_total_is_exact_and_an_error_outside_the_int_range() {
    // Item.n: 1, 5, 9, -3, 0, 9007199254740993, 9007199254740992, the
    // largest int, the smallest int, 5. The largest and the smallest cancel
    // to -1, so the whole total is in range, though adding them in the
    // order they are listed passes out of it at the largest int.
    let all = flat("Item", vec![], vec![sum("root", "n")]);
    assert_eq!(
        table(&all).rows,
        vec![vec![int(17
            + 9_007_199_254_740_993
            + 9_007_199_254_740_992
            - 1)]]
    );

    // Without the smallest int the total is past the largest.
    let mut positive = all.clone();
    positive.root_filters = vec![Filter::new("n", Op::Gt, Val::Int(0))];
    assert!(refused(&positive));
    // And without the largest, below the smallest: -3 and the smallest.
    let mut negative = all.clone();
    negative.root_filters = vec![Filter::new("n", Op::Lt, Val::Int(0))];
    assert!(refused(&negative));

    // One group out of range refuses the whole select: grouped by `grp`,
    // -3 and the smallest int are both in group b. The positive values
    // fall into groups that are each in range, the largest int alone in
    // the group with no `grp`.
    negative.columns = vec![Column::field("root", "grp")];
    assert!(refused(&negative));
    positive.columns = vec![Column::field("root", "grp")];
    assert!(!refused(&positive));

    // A mean of the same values is a float and is not refused.
    positive.columns.clear();
    positive.aggregates = vec![Aggregate::of(AggregateFn::Avg, "root", "n")];
    let total =
        1_i128 + 5 + 9 + 9_007_199_254_740_993 + 9_007_199_254_740_992 + i128::from(i64::MAX) + 5;
    assert_eq!(table(&positive).rows, vec![vec![float(total as f64 / 7.0)]]);
}

#[test]
fn a_decimal_total_is_exact_to_the_last_digit() {
    // Item.amt: 1.5, 2.25, 10, -2.5, 0, 100000000000000000000.000000000000000001,
    // 0.1, 2.25, -0.000001, 10.
    assert_eq!(
        table(&flat("Item", vec![], vec![sum("root", "amt")])).rows,
        vec![vec![decimal("100000000000000000023.599999000000000001")]]
    );
    // TAGGED.amt of the links to t1: 1.5, none, 1.5, none.
    let mut to_t1 = SelectQuery::aggregated(
        "Tag",
        vec![SelectStep::new(Dir::In, Some("TAGGED"), "Item")],
        vec![],
        vec![sum("edge", "amt"), Aggregate::count_paths()],
    );
    to_t1.root_filters = vec![Filter::new("key", Op::Eq, Val::String("t1".into()))];
    assert_eq!(table(&to_t1).rows, vec![vec![decimal("3"), int(4)]]);
}

#[test]
fn zeros_of_either_sign_are_one_value_and_the_negative_one_is_least() {
    // The items with n <= 0: i04 (f -0.0), i05 (f 0.0) and i10 (no f).
    let mut query = flat(
        "Item",
        vec![],
        vec![
            Aggregate::of(AggregateFn::Min, "root", "f"),
            Aggregate::of(AggregateFn::Max, "root", "f"),
            sum("root", "f"),
            Aggregate::of(AggregateFn::CountDistinct, "root", "f"),
            Aggregate::of(AggregateFn::Count, "root", "f"),
        ],
    );
    query.root_filters = vec![Filter::new("n", Op::Le, Val::Int(0))];
    let row = table(&query).rows.remove(0);
    assert!(float_of(&row[0]).is_sign_negative());
    assert!(float_of(&row[1]).is_sign_positive());
    assert!(float_of(&row[2]).is_sign_positive());
    assert_eq!(row[3..], [int(1), int(2)]);
}

#[test]
fn ids_are_counted_and_ranked_and_never_totalled() {
    // The least and greatest id of a group are the first and last of its
    // records as the graph lists them.
    let mut query = owns(
        vec![],
        vec![
            Aggregate::of(AggregateFn::Min, "root", "id"),
            Aggregate::of(AggregateFn::Max, "edge", "to"),
            Aggregate::of(AggregateFn::Max, "edge", "ownsId"),
            Aggregate::of(AggregateFn::CountDistinct, "edge", "from"),
        ],
    );
    assert_eq!(
        table(&query).rows,
        vec![vec![
            Cell::Id("o1".into()),
            Cell::Id("i10".into()),
            Cell::Id("w08".into()),
            int(5),
        ]]
    );
    // The total of ids is a backend's own number: not decided, so not in
    // the corpus.
    query.aggregates = vec![sum("root", "id")];
    assert!(matches!(
        evaluate_select(&reference_graph(), &query),
        SelectOutcome::Undecided(_)
    ));
}

#[test]
fn functions_names_and_orders_are_checked() {
    let item = |aggregates| flat("Item", vec![Column::field("root", "grp")], aggregates);

    // A sum adds ints, floats, decimals and durations, and a mean takes
    // only ints and floats.
    for field in ["name", "ok", "raw", "day", "at", "uid", "grp", "key"] {
        assert!(refused(&item(vec![sum("root", field)])), "sum of {field}");
    }
    for field in ["name", "ok", "raw", "amt", "day", "at", "dur", "uid"] {
        assert!(
            refused(&item(vec![Aggregate::of(AggregateFn::Avg, "root", field)])),
            "avg of {field}"
        );
    }
    for field in ["rank", "f", "amt", "dur"] {
        assert!(!refused(&item(vec![sum("root", field)])), "sum of {field}");
    }
    // Min and max take every kind.
    for field in [
        "name", "n", "f", "ok", "raw", "amt", "day", "at", "dur", "uid",
    ] {
        assert!(!refused(&item(vec![Aggregate::of(
            AggregateFn::Max,
            "root",
            field
        )])));
    }

    // Only a count reads a whole node, or nothing at all.
    assert!(!refused(&item(vec![Aggregate::whole(
        AggregateFn::Count,
        "root"
    )])));
    assert!(refused(&item(vec![Aggregate::whole(
        AggregateFn::Max,
        "root"
    )])));
    assert!(refused(&item(vec![Aggregate {
        function: AggregateFn::Sum,
        var: None,
        field: None,
        name: None
    }])));
    assert!(refused(&item(vec![Aggregate {
        function: AggregateFn::Count,
        var: None,
        field: Some("rank".into()),
        name: None
    }])));

    // Names.
    assert!(refused(&item(vec![sum("end", "rank")])));
    assert!(refused(&item(vec![sum("root", "nope")])));
    assert!(refused(&item(vec![
        Aggregate::count_paths().named("root.grp")
    ])));
    assert!(refused(&item(vec![
        sum("root", "rank"),
        sum("root", "rank")
    ])));
    assert!(!refused(&item(vec![
        sum("root", "rank").named("a"),
        sum("root", "rank").named("b")
    ])));

    // An order term must be fixed by the row.
    let ordered = |order| {
        let mut query = item(vec![sum("root", "rank").named("total")]);
        query.order = vec![order];
        query
    };
    assert!(refused(&ordered(SelectOrder::field("root", "rank", false))));
    assert!(refused(&ordered(SelectOrder::column("nope", false))));
    assert!(!refused(&ordered(SelectOrder::column("total", true))));
    assert!(!refused(&ordered(SelectOrder::column("root.grp", true))));
    assert!(!refused(&ordered(SelectOrder::field("root", "grp", true))));

    // A select with neither a column nor an aggregate has nothing to return.
    assert!(refused(&flat("Item", vec![], vec![])));
}
