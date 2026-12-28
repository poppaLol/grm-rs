//! The select evaluator checked against answers worked out by hand from the
//! graph tables in `src/graph.rs`. The engine is not involved.

use grm_query_conformance::graph::reference_graph;
use grm_query_conformance::query::{Dir, Filter, Op};
use grm_query_conformance::select::evaluator::{SelectOutcome, Table, evaluate_select};
use grm_query_conformance::select::query::{
    Cell, Column, Row, SelectOrder, SelectQuery, SelectStep,
};
use grm_query_conformance::value::Val;

fn text(value: &str) -> Cell {
    Cell::Value(Val::String(value.to_string()))
}

fn decimal(value: &str) -> Cell {
    Cell::Value(Val::Decimal(value.to_string()))
}

fn key_is(key: &str) -> Vec<Filter> {
    vec![Filter::new("key", Op::Eq, Val::String(key.to_string()))]
}

fn step(dir: Dir, link: &str, end: &str) -> SelectStep {
    SelectStep::new(dir, Some(link), end)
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

/// The first cell of each row, as the key or text it holds.
fn first_cells(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match &row[0] {
            Cell::Node(key) | Cell::Edge(key) | Cell::Id(key) => key.clone(),
            Cell::Value(Val::String(text)) => text.clone(),
            Cell::Null => "null".to_string(),
            other => panic!("unexpected cell {other:?}"),
        })
        .collect()
}

fn owns() -> SelectQuery {
    SelectQuery::new(
        "Owner",
        vec![step(Dir::Out, "OWNS", "Item")],
        vec![Column::field("edge", "key")],
    )
}

#[test]
fn a_row_holds_a_field_of_the_end_and_a_field_of_the_link() {
    // o1 owns i01 (share 0.5), i02 (share 1) and i06 (share 0.75).
    let mut query = owns();
    query.root_filters = key_is("o1");
    query.columns = vec![
        Column::field("end", "name"),
        Column::field("edge", "share").named("share"),
    ];
    query.order = vec![SelectOrder::column("share", true)];
    let table = table(&query);
    assert_eq!(table.columns, ["end.name", "share"]);
    assert_eq!(
        table.rows,
        vec![
            vec![text("a>b"), decimal("1")],
            vec![text("k=v"), decimal("0.75")],
            vec![text("alpha"), decimal("0.5")],
        ]
    );
}

#[test]
fn a_missing_field_is_a_null_cell_and_sorts_last_ascending_first_descending() {
    // Shares: w04 0.25; w01 and w06 0.5; w08 0.75; w02 and w05 1; w03 and
    // w07 have none.
    let mut query = owns();
    query.order = vec![SelectOrder::field("edge", "share", false)];
    let groups = |query: &SelectQuery| {
        table(query)
            .groups
            .iter()
            .map(|group| {
                let mut keys = first_cells(group);
                keys.sort();
                keys
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        groups(&query),
        [
            vec!["w04"],
            vec!["w01", "w06"],
            vec!["w08"],
            vec!["w02", "w05"],
            vec!["w03", "w07"]
        ]
    );
    query.order[0].desc = true;
    assert_eq!(
        groups(&query),
        [
            vec!["w03", "w07"],
            vec!["w02", "w05"],
            vec!["w08"],
            vec!["w01", "w06"],
            vec!["w04"]
        ]
    );

    query.columns = vec![Column::field("edge", "share")];
    let nulls = table(&query)
        .rows
        .iter()
        .filter(|row| row[0] == Cell::Null)
        .count();
    assert_eq!(nulls, 2);
}

#[test]
fn rows_are_one_per_path_unless_distinct() {
    // Twelve TAGGED edges reach t1 four times, t2 twice, t3 once, t4 twice,
    // t5 (no label) twice and t6 once.
    let mut query = SelectQuery::new(
        "Item",
        vec![step(Dir::Out, "TAGGED", "Tag")],
        vec![Column::field("end", "label")],
    );
    query.order = vec![SelectOrder::column("end.label", false)];
    assert_eq!(
        first_cells(&table(&query).rows),
        [
            "a b", "blue", "green", "green", "re>d", "re>d", "red", "red", "red", "red", "null",
            "null"
        ]
    );

    query.distinct = true;
    assert_eq!(
        first_cells(&table(&query).rows),
        ["a b", "blue", "green", "re>d", "red", "null"]
    );

    // Offset and limit count rows, after distinct.
    (query.offset, query.limit) = (Some(4), Some(5));
    assert_eq!(first_cells(&table(&query).rows), ["red", "null"]);
}

#[test]
fn the_first_steps_edge_is_edge1_and_the_last_is_edge() {
    // o2 owns i02 (w03, 30 seconds) and i05 (w04, 60 seconds). i02 is tagged
    // t1 by g03 (note a=b) and i05 is tagged t4 by g07 (note first).
    let mut query = SelectQuery::new(
        "Owner",
        vec![
            step(Dir::Out, "OWNS", "Item"),
            step(Dir::Out, "TAGGED", "Tag"),
        ],
        vec![
            Column::field("edge1", "dur"),
            Column::field("mid", "key"),
            Column::field("edge", "note"),
            Column::field("edge2", "key"),
            Column::var("end"),
        ],
    );
    query.steps[0].end_alias = Some("mid".to_string());
    query.root_filters = key_is("o2");
    query.order = vec![SelectOrder::field("edge1", "key", false)];
    assert_eq!(
        table(&query).rows,
        vec![
            vec![
                Cell::Value(Val::Duration("PT30S".into())),
                text("i02"),
                text("a=b"),
                text("g03"),
                Cell::Node("t1".into()),
            ],
            vec![
                Cell::Value(Val::Duration("PT60S".into())),
                text("i05"),
                text("first"),
                text("g07"),
                Cell::Node("t4".into()),
            ],
        ]
    );
}

#[test]
fn both_directions_follow_each_edge_from_each_end_and_a_self_loop_once() {
    // RELATED: r01 t1 to t2, r02 t2 to t1, r03 t3 to t3, r04 t5 to t6.
    let mut query = SelectQuery::new(
        "Tag",
        vec![step(Dir::Both, "RELATED", "Tag")],
        vec![
            Column::field("root", "key"),
            Column::var("edge"),
            Column::var("end"),
            Column::field("edge", "from"),
        ],
    );
    query.order = vec![
        SelectOrder::field("root", "key", false),
        SelectOrder::field("edge", "key", false),
    ];
    let row = |root: &str, edge: &str, end: &str, from: &str| {
        vec![
            text(root),
            Cell::Edge(edge.into()),
            Cell::Node(end.into()),
            Cell::Id(from.into()),
        ]
    };
    assert_eq!(
        table(&query).rows,
        vec![
            row("t1", "r01", "t2", "t1"),
            row("t1", "r02", "t2", "t2"),
            row("t2", "r01", "t1", "t1"),
            row("t2", "r02", "t1", "t2"),
            row("t3", "r03", "t3", "t3"),
            row("t5", "r04", "t6", "t5"),
            row("t6", "r04", "t5", "t5"),
        ]
    );
}

#[test]
fn a_filter_applies_at_the_step_it_is_written_on() {
    // Owners of items, then the items' tags. Only w01 and w03 are primary
    // links to an item with tags: o1 to i01 (t1, t2) and o2 to i02 (t1).
    // w05 (o3 to i07, tag t5) and w08 (o1 to i06, tag t4) are primary too.
    let mut query = SelectQuery::new(
        "Owner",
        vec![
            step(Dir::Out, "OWNS", "Item"),
            step(Dir::Out, "TAGGED", "Tag"),
        ],
        vec![Column::field("edge1", "key"), Column::field("end", "key")],
    );
    query.steps[0].edge_filters = vec![Filter::new("primary", Op::Eq, Val::Bool(true))];
    query.steps[1].end_filters = vec![Filter::new("weight", Op::Le, Val::Int(2))];
    query.order = vec![
        SelectOrder::field("edge1", "key", false),
        SelectOrder::field("end", "key", false),
    ];
    // t4 and t7 have no weight, and t5 weighs 3, so w05 and w08 drop out.
    assert_eq!(
        table(&query).rows,
        vec![
            vec![text("w01"), text("t1")],
            vec![text("w01"), text("t2")],
            vec![text("w03"), text("t1")],
        ]
    );
}

#[test]
fn ids_rank_in_the_order_the_graph_lists_its_records() {
    let mut query = owns();
    query.root_filters = key_is("o1");
    query.columns = vec![Column::field("end", "id"), Column::field("edge", "ownsId")];
    query.order = vec![SelectOrder::field("end", "itemId", true)];
    assert_eq!(
        table(&query).rows,
        vec![
            vec![Cell::Id("i06".into()), Cell::Id("w08".into())],
            vec![Cell::Id("i02".into()), Cell::Id("w02".into())],
            vec![Cell::Id("i01".into()), Cell::Id("w01".into())],
        ]
    );
}

#[test]
fn names_fields_and_orders_are_checked() {
    let with = |change: &dyn Fn(&mut SelectQuery)| {
        let mut query = owns();
        change(&mut query);
        query
    };
    assert!(!refused(&owns()));

    // Unknown names and fields.
    assert!(refused(&with(
        &|query| query.columns = vec![Column::var("edge2")]
    )));
    assert!(refused(&with(&|query| {
        query.columns = vec![Column::field("end", "nope")]
    })));
    assert!(refused(&with(&|query| {
        query.columns = vec![Column::field("root", "from")]
    })));
    assert!(refused(&with(&|query| query.columns = Vec::new())));
    assert!(refused(&with(&|query| {
        query.columns = vec![Column::var("root"), Column::var("end").named("root")]
    })));

    // Aliases.
    assert!(refused(&with(&|query| {
        query.root_alias = Some("end".to_string())
    })));
    assert!(refused(&with(&|query| {
        query.root_alias = Some("edge3".to_string())
    })));
    assert!(refused(&with(&|query| {
        query.root_alias = Some("two words".to_string())
    })));
    assert!(refused(&with(&|query| {
        query.root_alias = Some("x".to_string());
        query.steps[0].end_alias = Some("x".to_string());
    })));
    assert!(!refused(&with(&|query| {
        query.root_alias = Some("ender".to_string());
        query.columns = vec![Column::var("ender"), Column::var("root").named("again")];
    })));

    // Orders.
    assert!(refused(&with(&|query| {
        query.order = vec![SelectOrder::column("nope", false)]
    })));
    assert!(refused(&with(&|query| {
        query.columns = vec![Column::var("end")];
        query.order = vec![SelectOrder::column("end", false)];
    })));
    assert!(refused(&with(&|query| {
        query.distinct = true;
        query.order = vec![SelectOrder::field("end", "name", false)];
    })));
    assert!(!refused(&with(&|query| {
        query.distinct = true;
        query.columns = vec![Column::var("end")];
        query.order = vec![SelectOrder::field("end", "name", false)];
    })));

    // A step needs exactly one link between its models.
    assert!(refused(&SelectQuery::new(
        "Owner",
        vec![step(Dir::In, "OWNS", "Item")],
        vec![Column::var("root")],
    )));
}
