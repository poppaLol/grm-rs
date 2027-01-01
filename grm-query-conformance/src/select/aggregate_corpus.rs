//! The generated corpus of aggregated selects (ADR 0017 step 2).
//!
//! It is a corpus of its own beside [`select_corpus`](super::corpus::select_corpus),
//! with its own answers file, so a surface that can send a select and cannot
//! yet send an aggregate runs the one and not the other: see
//! [`crate::surface::AGGREGATE_SURFACES`].
//!
//! Generation is deterministic, and a case id is a hash of the query, as in
//! the select corpus. A query whose answer the evaluator does not decide
//! (the total of ids) is never generated.

use crate::corpus::{Shape, catalogue, model_fields, shapes};
use crate::graph::{Graph, KEY};
use crate::query::{Filter, Op};
use crate::select::corpus::{
    SelectCase, duplicate_field, is_bulky, page, pick, position_models, position_names, steps_of,
};
use crate::select::query::{Aggregate, AggregateFn, Column, SelectOrder, SelectQuery};
use crate::value::{Kind, Val};

pub const AGGREGATE_ANSWERS_FILE: &str = "expected/select_aggregate_answers.json";

/// The functions that take a field of `kind`.
pub fn functions_for(kind: Kind) -> Vec<AggregateFn> {
    AggregateFn::ALL
        .into_iter()
        .filter(|function| match function {
            AggregateFn::Sum => {
                matches!(
                    kind,
                    Kind::Int | Kind::Float | Kind::Decimal | Kind::Duration
                )
            }
            AggregateFn::Avg => matches!(kind, Kind::Int | Kind::Float),
            _ => true,
        })
        .collect()
}

/// The fields of a model other than `key`, with their kinds.
fn fields_of(graph: &Graph, model: &str) -> Vec<(&'static str, Kind)> {
    model_fields(graph, model)
        .into_iter()
        .map(|(field, _)| (field.name, field.kind))
        .filter(|(name, _)| *name != KEY)
        .collect()
}

/// Every aggregate a field of `kind` takes.
fn every_function(var: &str, field: &str, kind: Kind) -> Vec<Aggregate> {
    functions_for(kind)
        .into_iter()
        .map(|function| Aggregate::of(function, var, field))
        .collect()
}

/// The pass/fail corpus of aggregated selects. Every query here has one
/// decided right answer.
pub fn aggregate_corpus(graph: &Graph) -> Vec<SelectCase> {
    let mut queries: Vec<SelectQuery> = Vec::new();
    let shapes = shapes();
    let flat_models = ["Item", "Tag", "Owner", "Ghost"];
    let light = shapes
        .iter()
        .filter(|shape| !is_bulky(shape))
        .collect::<Vec<_>>();
    let aggregated = |shape: &Shape, columns: Vec<Column>, aggregates: Vec<Aggregate>| {
        SelectQuery::aggregated(shape.root, steps_of(shape), columns, aggregates)
    };

    // Family 1: every function over every field of every node model, with
    // no grouping: one row, also for `Ghost`, which has no nodes. `Item.n`
    // holds the largest and the smallest int, which cancel: the total is in
    // range though a running int total would leave it on the way.
    for model in flat_models {
        queries.push(SelectQuery::aggregated(
            model,
            vec![],
            vec![],
            vec![
                Aggregate::count_paths(),
                Aggregate::whole(AggregateFn::Count, "root"),
                Aggregate::whole(AggregateFn::CountDistinct, "root"),
            ],
        ));
        for (field, kind) in fields_of(graph, model) {
            for aggregate in every_function("root", field, kind) {
                queries.push(SelectQuery::aggregated(
                    model,
                    vec![],
                    vec![],
                    vec![aggregate],
                ));
            }
            // And all of them in one row.
            queries.push(SelectQuery::aggregated(
                model,
                vec![],
                vec![],
                every_function("root", field, kind),
            ));
        }
    }

    // Family 2: every function over every field of every link, over one
    // hop, for the whole traversal and for each root.
    for shape in light.iter().filter(|shape| shape.via.len() == 1) {
        let models = position_models(shape);
        for (field, kind) in fields_of(graph, &models[1]) {
            let aggregates = every_function("edge", field, kind);
            queries.push(aggregated(shape, vec![], aggregates.clone()));
            let mut per_root = aggregated(shape, vec![Column::field("root", KEY)], aggregates);
            per_root.order = vec![SelectOrder::column("root.key", false)];
            queries.push(per_root);
        }
    }

    // Family 3: counts for every shape, the bulky ones too. How many paths,
    // and how many different ends and edges, in all and for each root;
    // then for each end as a whole node, ordered by a field of it.
    for (counter, shape) in shapes.iter().enumerate() {
        let counts = vec![
            Aggregate::count_paths().named("paths"),
            Aggregate::whole(AggregateFn::CountDistinct, "end").named("ends"),
            Aggregate::whole(AggregateFn::CountDistinct, "edge").named("edges"),
            Aggregate::whole(AggregateFn::CountDistinct, "root").named("roots"),
        ];
        queries.push(aggregated(shape, vec![], counts.clone()));

        let mut per_root = aggregated(shape, vec![Column::field("root", KEY)], counts.clone());
        queries.push(per_root.clone());
        per_root.order = vec![
            SelectOrder::column("paths", true),
            SelectOrder::column("root.key", false),
        ];
        page(&mut per_root, counter);
        queries.push(per_root);

        let mut per_end = aggregated(shape, vec![Column::var("end")], counts);
        per_end.order = vec![
            SelectOrder::column("ends", false),
            SelectOrder::field("end", KEY, counter % 2 == 0),
        ];
        queries.push(per_end);
    }

    // Family 4: groups made by a field with few values and some missing, so
    // there is a group of the paths that lack it. Ordered by the grouping
    // column each way, by an aggregate with ties, and not at all.
    for (counter, shape) in light.iter().enumerate() {
        let models = position_models(shape);
        let names = position_names(shape.via.len());
        for position in [0, names.len() - 1] {
            let group = Column::field(&names[position], duplicate_field(&models[position]));
            let group_name = group.output_name();
            let query = aggregated(
                shape,
                vec![group],
                vec![
                    Aggregate::count_paths().named("paths"),
                    Aggregate::of(AggregateFn::Count, "root", KEY),
                    Aggregate::of(AggregateFn::CountDistinct, "end", KEY),
                    Aggregate::of(AggregateFn::Min, "end", KEY),
                    Aggregate::of(AggregateFn::Max, "root", KEY),
                ],
            );
            queries.push(query.clone());
            for desc in [false, true] {
                let mut ordered = query.clone();
                ordered.order = vec![SelectOrder::column(&group_name, desc)];
                queries.push(ordered);
            }
            let mut by_count = query.clone();
            by_count.order = vec![SelectOrder::column("paths", counter % 2 == 0)];
            page(&mut by_count, counter + position);
            queries.push(by_count);
            // `distinct` changes nothing: no two groups are the same row.
            let mut distinct = query;
            distinct.distinct = true;
            distinct.order = vec![SelectOrder::column(&group_name, false)];
            queries.push(distinct);
        }
    }

    // Family 5: the numbers of every position, grouped by the key of
    // another, in shapes of one and two steps. Sums, means, least and
    // greatest of ints, floats, decimals and durations where the shape has
    // them, with nulls skipped.
    for (counter, shape) in light.iter().enumerate() {
        let models = position_models(shape);
        let names = position_names(shape.via.len());
        for (position, model) in models.iter().enumerate() {
            let numbers = fields_of(graph, model)
                .into_iter()
                .filter(|(_, kind)| functions_for(*kind).contains(&AggregateFn::Sum))
                .collect::<Vec<_>>();
            if numbers.is_empty() {
                continue;
            }
            let (field, kind) = numbers[(counter + position) % numbers.len()];
            let by = (position + 1 + counter % (names.len() - 1)) % names.len();
            let group = Column::field(&names[by], KEY).named("by");
            let mut query = aggregated(
                shape,
                vec![group],
                every_function(&names[position], field, kind),
            );
            query.order = vec![SelectOrder::column("by", counter % 2 == 1)];
            page(&mut query, counter + position);
            queries.push(query);
        }
    }

    // Family 6: filters. A filter at one position narrows what is counted
    // and totalled, and a filter nothing passes leaves one row of zeros and
    // nulls with no grouping and no rows with it.
    for (counter, shape) in light.iter().enumerate() {
        let models = position_models(shape);
        let counts = vec![
            Aggregate::count_paths(),
            Aggregate::of(AggregateFn::CountDistinct, "edge", KEY),
            Aggregate::of(AggregateFn::Min, "edge", KEY),
        ];
        for (position, model) in models.iter().enumerate() {
            let filters = pick(&catalogue(graph, model).all, counter + position);
            for columns in [vec![], vec![Column::field("root", KEY)]] {
                let mut query = aggregated(shape, columns, counts.clone());
                match position {
                    0 => query.root_filters = filters.clone(),
                    odd if odd % 2 == 1 => query.steps[odd / 2].edge_filters = filters.clone(),
                    even => query.steps[even / 2 - 1].end_filters = filters.clone(),
                }
                if !query.columns.is_empty() {
                    query.order = vec![SelectOrder::column("root.key", false)];
                }
                queries.push(query);
            }
        }
        let nothing = vec![Filter::new(
            KEY,
            Op::Eq,
            Val::String("no such key".to_string()),
        )];
        for columns in [vec![], vec![Column::field("end", KEY)]] {
            let mut query = aggregated(
                shape,
                columns,
                vec![
                    Aggregate::count_paths(),
                    Aggregate::of(AggregateFn::Count, "end", KEY),
                    Aggregate::of(AggregateFn::CountDistinct, "end", KEY),
                    Aggregate::of(AggregateFn::Max, "end", KEY),
                ],
            );
            query.root_filters = nothing.clone();
            queries.push(query);
        }
    }
    // The zero of each kind a sum has, and the nulls of avg, min and max.
    for (field, kind) in fields_of(graph, "Item") {
        let mut query =
            SelectQuery::aggregated("Item", vec![], vec![], every_function("root", field, kind));
        query.root_filters = vec![Filter::new(
            KEY,
            Op::Eq,
            Val::String("no such key".to_string()),
        )];
        queries.push(query);
    }
    // `i06` holds a name and little else: a group of one path whose values
    // are all missing.
    for (field, kind) in fields_of(graph, "Item") {
        let mut query =
            SelectQuery::aggregated("Item", vec![], vec![], every_function("root", field, kind));
        query.root_filters = vec![Filter::new(KEY, Op::Eq, Val::String("i06".to_string()))];
        queries.push(query);
    }

    // Family 7: ids. The least and greatest id of a group, how many
    // different ones, and an id as what the paths are grouped by.
    for shape in light.iter() {
        let models = position_models(shape);
        let root_id = graph.node_model(&models[0]).expect("a node model").id_field;
        let mut query = aggregated(
            shape,
            vec![Column::field("end", "id").named("end id")],
            vec![
                Aggregate::of(AggregateFn::Min, "root", "id"),
                Aggregate::of(AggregateFn::Max, "root", root_id),
                Aggregate::of(AggregateFn::Min, "edge", "from"),
                Aggregate::of(AggregateFn::Max, "edge", "to"),
                Aggregate::of(AggregateFn::Max, "edge", "id"),
                Aggregate::of(AggregateFn::CountDistinct, "edge", "from"),
                Aggregate::of(AggregateFn::Count, "edge", "to"),
            ],
        );
        query.order = vec![SelectOrder::column("end id", false)];
        queries.push(query.clone());
        // Ordered by an id that is an aggregate.
        query.order = vec![
            SelectOrder::column("min(root.id)", true),
            SelectOrder::column("end id", true),
        ];
        queries.push(query);
    }

    // Family 8: paging. Every offset and limit over a small ordered result
    // of groups.
    let owns = &shapes[6];
    let by_owner = {
        let mut query = aggregated(
            owns,
            vec![Column::field("root", "name").named("owner")],
            vec![
                Aggregate::count_paths().named("items"),
                Aggregate::of(AggregateFn::Sum, "edge", "share").named("share"),
                Aggregate::of(AggregateFn::Sum, "edge", "dur"),
            ],
        );
        query.order = vec![
            SelectOrder::column("items", true),
            SelectOrder::column("owner", false),
        ];
        query
    };
    for offset in 0..6 {
        for limit in [None, Some(0), Some(1), Some(2), Some(10)] {
            let mut query = by_owner.clone();
            query.offset = (offset > 0).then_some(offset);
            query.limit = limit;
            queries.push(query);
        }
    }
    // The one row of a select with no grouping columns is paged too.
    for (limit, offset) in [(Some(0), None), (Some(1), None), (None, Some(1))] {
        let mut query = aggregated(owns, vec![], vec![Aggregate::count_paths()]);
        (query.limit, query.offset) = (limit, offset);
        queries.push(query);
    }

    // Family 9: names. Aliases for positions, names for aggregates, two
    // grouping columns, and the same aggregate under two names.
    {
        let mut query = aggregated(owns, vec![], vec![]);
        query.root_alias = Some("o".to_string());
        query.steps[0].edge_alias = Some("w".to_string());
        query.steps[0].end_alias = Some("i".to_string());
        query.columns = vec![Column::field("o", "active"), Column::field("i", "grp")];
        query.aggregates = vec![
            Aggregate::of(AggregateFn::Sum, "w", "share").named("a"),
            Aggregate::of(AggregateFn::Sum, "edge1", "share").named("b"),
            Aggregate::of(AggregateFn::Avg, "i", "rank"),
            Aggregate::whole(AggregateFn::Count, "w"),
        ];
        query.order = vec![
            SelectOrder::column("o.active", false),
            SelectOrder::field("end", "grp", true),
        ];
        queries.push(query);
    }

    // Family 10: queries that must be refused.
    let item = |aggregates: Vec<Aggregate>| {
        SelectQuery::aggregated(
            "Item",
            vec![],
            vec![Column::field("root", "grp")],
            aggregates,
        )
    };
    // A function over a field of a kind it does not take, for every kind.
    for (field, kind) in fields_of(graph, "Item") {
        for function in [AggregateFn::Sum, AggregateFn::Avg] {
            if !functions_for(kind).contains(&function) {
                queries.push(item(vec![Aggregate::of(function, "root", field)]));
            }
        }
    }
    // A refused aggregate beside a good one.
    queries.push(item(vec![
        Aggregate::count_paths(),
        Aggregate::of(AggregateFn::Sum, "root", "name"),
    ]));
    // An int total outside the int range: above it with no grouping, and
    // below it with none and in one group of several. Grouped, the positive
    // values are each group in range, and the mean of any of them is a
    // float and is never refused; those cases have rows.
    for (op, grouped) in [
        (Op::Gt, false),
        (Op::Gt, true),
        (Op::Lt, false),
        (Op::Lt, true),
    ] {
        for function in [AggregateFn::Sum, AggregateFn::Avg] {
            let mut query = item(vec![
                Aggregate::of(function, "root", "n"),
                Aggregate::count_paths(),
            ]);
            if !grouped {
                query.columns.clear();
            }
            query.root_filters = vec![Filter::new("n", op, Val::Int(0))];
            queries.push(query);
        }
    }
    // Only a count reads a whole node or edge, or nothing.
    for function in [
        AggregateFn::Sum,
        AggregateFn::Min,
        AggregateFn::Max,
        AggregateFn::Avg,
    ] {
        queries.push(item(vec![Aggregate::whole(function, "root")]));
    }
    for function in AggregateFn::ALL {
        if function != AggregateFn::Count {
            queries.push(item(vec![Aggregate {
                function,
                var: None,
                field: None,
                name: None,
            }]));
        }
        queries.push(item(vec![Aggregate {
            function,
            var: None,
            field: Some("rank".to_string()),
            name: None,
        }]));
    }
    // Names: unknown position, unknown field, and two columns with one name.
    queries.push(item(vec![Aggregate::of(AggregateFn::Sum, "end", "rank")]));
    queries.push(item(vec![Aggregate::of(AggregateFn::Sum, "root", "nope")]));
    queries.push(item(vec![Aggregate::of(AggregateFn::Max, "root", "from")]));
    queries.push(item(vec![Aggregate::count_paths().named("root.grp")]));
    queries.push(item(vec![
        Aggregate::of(AggregateFn::Sum, "root", "rank"),
        Aggregate::of(AggregateFn::Sum, "root", "rank"),
    ]));
    queries.push(item(vec![Aggregate::count_paths().named("")]));
    // Order terms the rows do not fix, do not have, or cannot be sorted by.
    for order in [
        SelectOrder::field("root", "rank", false),
        SelectOrder::field("root", KEY, true),
        SelectOrder::column("sum(root.rank)", false),
        SelectOrder::column("nope", false),
    ] {
        let mut query = item(vec![
            Aggregate::of(AggregateFn::Sum, "root", "rank").named("total"),
        ]);
        query.order = vec![order];
        queries.push(query);
    }
    {
        let mut query = SelectQuery::aggregated(
            "Item",
            vec![],
            vec![Column::var("root")],
            vec![Aggregate::count_paths()],
        );
        query.order = vec![SelectOrder::column("root", false)];
        queries.push(query);
    }
    // The same orders are fine when the rows do fix them.
    {
        let mut query = item(vec![
            Aggregate::of(AggregateFn::Sum, "root", "rank").named("total"),
        ]);
        query.order = vec![
            SelectOrder::column("total", true),
            SelectOrder::field("root", "grp", false),
        ];
        queries.push(query);
    }
    // Models, links and filters are checked as in any select.
    queries.push(SelectQuery::aggregated(
        "Nope",
        vec![],
        vec![],
        vec![Aggregate::count_paths()],
    ));
    {
        let mut query = item(vec![Aggregate::count_paths()]);
        query.root_filters = vec![Filter::new("nope", Op::Eq, Val::Int(1))];
        queries.push(query);
    }

    // Drop exact repeats, keeping the first.
    let mut cases: Vec<SelectCase> = Vec::new();
    for query in queries {
        if !cases.iter().any(|case| case.query == query) {
            cases.push(SelectCase::new(query));
        }
    }
    cases
}
