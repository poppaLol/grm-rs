//! The generated select corpus.
//!
//! Like the find corpus, generation is deterministic (counters, no
//! randomness) and a case id is a hash of the query, so adding cases never
//! renames existing ones. It reuses the find corpus's traversal shapes and
//! filter catalogues.

use crate::corpus::{Shape, catalogue, model_fields, shapes};
use crate::graph::{Graph, KEY};
use crate::query::{Dir, Filter, Op};
use crate::select::query::{Column, SelectOrder, SelectQuery, SelectStep};
use crate::value::{Kind, Val};

#[derive(Debug, Clone)]
pub struct SelectCase {
    /// Stable id, `s-` and ten hex digits.
    pub id: String,
    /// The query on one line, for a person to read.
    pub description: String,
    pub query: SelectQuery,
}

impl SelectCase {
    pub fn new(query: SelectQuery) -> Self {
        Self {
            id: select_case_id(&query),
            description: query.describe(),
            query,
        }
    }
}

/// FNV-1a over the query's JSON form.
pub fn select_case_id(query: &SelectQuery) -> String {
    let text = serde_json::to_string(query).expect("a query is plain data");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("s-{:010x}", hash & 0xff_ffff_ffff)
}

/// The steps of a find shape, with no filters and no aliases.
pub fn steps_of(shape: &Shape) -> Vec<SelectStep> {
    shape
        .via
        .iter()
        .map(|step| SelectStep::new(step.dir, step.link.as_deref(), &step.end))
        .collect()
}

/// Whether a shape matches hundreds of paths: three steps in both
/// directions over `LINKS`. It runs in the families that are about row
/// counts, and is left out of the two that sweep fields and filters, where
/// it would add bulk to the answers file and nothing else.
pub(super) fn is_bulky(shape: &Shape) -> bool {
    shape.via.len() == 3 && shape.via.iter().all(|step| step.dir == Dir::Both)
}

/// The model at each position of a shape: the root, then each step's link
/// and end model. The one wildcard step resolves to `OWNS`.
pub(super) fn position_models(shape: &Shape) -> Vec<String> {
    let mut models = vec![shape.root.to_string()];
    for step in &shape.via {
        models.push(step.link.clone().unwrap_or_else(|| "OWNS".to_string()));
        models.push(step.end.clone());
    }
    models
}

/// The default name of each position of a chain of `steps` steps: `root`,
/// then `edge<n>` and `end<n>`.
pub(super) fn position_names(steps: usize) -> Vec<String> {
    let mut names = vec!["root".to_string()];
    for step in 1..=steps {
        names.push(format!("edge{step}"));
        names.push(format!("end{step}"));
    }
    names
}

/// The fields of a model other than `key`.
fn optional_fields(graph: &Graph, model: &str) -> Vec<&'static str> {
    model_fields(graph, model)
        .into_iter()
        .map(|(field, _)| field.name)
        .filter(|name| *name != KEY)
        .collect()
}

/// A field of the model with few distinct values, and some missing.
pub(super) fn duplicate_field(model: &str) -> &'static str {
    match model {
        "Item" => "grp",
        "Tag" => "weight",
        "Owner" => "level",
        "OWNS" => "primary",
        "LINKS" => "kind",
        "TAGGED" => "note",
        "Ghost" => "name",
        _ => "w",
    }
}

/// Order by the `key` of every position, so no two paths tie.
fn total_order(names: &[String]) -> Vec<SelectOrder> {
    names
        .iter()
        .map(|name| SelectOrder::field(name, KEY, false))
        .collect()
}

pub(super) fn page(query: &mut SelectQuery, counter: usize) {
    (query.limit, query.offset) = match counter % 6 {
        0 => (None, None),
        1 => (Some(2), None),
        2 => (None, Some(1)),
        3 => (Some(3), Some(2)),
        4 => (Some(0), None),
        _ => (None, Some(1000)),
    };
}

pub(super) fn pick(filters: &[Filter], counter: usize) -> Vec<Filter> {
    // Contains on a non-string field is undecided, and `catalogue` writes it
    // only for strings and for `key`, which is a string.
    if filters.is_empty() {
        return Vec::new();
    }
    vec![filters[(counter * 7) % filters.len()].clone()]
}

/// The pass/fail select corpus. Every query here has one decided right
/// answer.
pub fn select_corpus(graph: &Graph) -> Vec<SelectCase> {
    let mut queries: Vec<SelectQuery> = Vec::new();
    let shapes = shapes();
    let flat_models = ["Item", "Tag", "Owner", "Ghost"];

    // Family 1: the key of every position, for every shape. Unordered (a bag
    // of rows), then in a total order with a rotating page.
    for (counter, shape) in shapes.iter().enumerate() {
        let names = position_names(shape.via.len());
        let columns = names
            .iter()
            .map(|name| Column::field(name, KEY))
            .collect::<Vec<_>>();
        let query = SelectQuery::new(shape.root, steps_of(shape), columns);
        queries.push(query.clone());

        let mut ordered = query;
        ordered.order = total_order(&names);
        page(&mut ordered, counter);
        queries.push(ordered);
    }

    // Family 2: whole nodes and edges as cells, beside a value, for every
    // shape. `edge` and `end` are the last step.
    for shape in &shapes {
        let names = position_names(shape.via.len());
        let mut columns = vec![Column::var("root"), Column::var("edge"), Column::var("end")];
        columns.push(Column::field("end", KEY).named("end key"));
        if shape.via.len() > 1 {
            columns.push(Column::var("edge1"));
            columns.push(Column::var("end1"));
        }
        let mut query = SelectQuery::new(shape.root, steps_of(shape), columns);
        query.order = total_order(&names);
        queries.push(query);
    }

    // Family 3: one optional field of every position, so nulls sit in most
    // rows, ordered by a field that is not returned, with ties and a page.
    let mut counter = 0;
    for shape in shapes.iter().filter(|shape| !is_bulky(shape)) {
        let names = position_names(shape.via.len());
        let models = position_models(shape);
        for round in 0..3 {
            counter += 1;
            let field_of = |position: usize, shift: usize| {
                let fields = optional_fields(graph, &models[position]);
                fields[(counter + position + shift) % fields.len()]
            };
            let columns = (0..names.len())
                .map(|position| Column::field(&names[position], field_of(position, 0)))
                .collect::<Vec<_>>();
            let mut query = SelectQuery::new(shape.root, steps_of(shape), columns);
            let by = (counter + round) % names.len();
            query.order = vec![SelectOrder::field(
                &names[by],
                field_of(by, 1),
                counter % 2 == 0,
            )];
            if round == 2 {
                // A second term, and then the keys, so the page is exact.
                query
                    .order
                    .push(SelectOrder::field("root", field_of(0, 2), counter % 3 == 0));
                query.order.extend(total_order(&names));
            }
            page(&mut query, counter);
            queries.push(query);
        }
    }

    // Family 4: distinct. A field with few values at the end of every shape,
    // with and without `distinct`, ordered by the column each way; the whole
    // end node; and two columns with a page.
    for (counter, shape) in shapes.iter().enumerate() {
        let models = position_models(shape);
        let end_field = duplicate_field(models.last().expect("a shape has a root"));
        let root_field = duplicate_field(&models[0]);
        for distinct in [false, true] {
            let mut query = SelectQuery::new(
                shape.root,
                steps_of(shape),
                vec![Column::field("end", end_field).named("value")],
            );
            query.distinct = distinct;
            query.order = vec![SelectOrder::column("value", counter % 2 == 0)];
            queries.push(query);
        }

        let mut whole = SelectQuery::new(shape.root, steps_of(shape), vec![Column::var("end")]);
        whole.distinct = true;
        whole.order = vec![SelectOrder::field("end", KEY, counter % 2 == 1)];
        queries.push(whole);

        let mut pair = SelectQuery::new(
            shape.root,
            steps_of(shape),
            vec![
                Column::field("root", root_field),
                Column::field("end", end_field),
            ],
        );
        pair.distinct = true;
        pair.order = vec![
            SelectOrder::field("root", root_field, false),
            SelectOrder::column(&format!("end.{end_field}"), true),
        ];
        page(&mut pair, counter);
        queries.push(pair.clone());
        // The same rows with no order at all: a bag.
        pair.order = Vec::new();
        (pair.limit, pair.offset) = (None, None);
        queries.push(pair);
    }

    // Family 5: the first step's edge and end, in shapes of two and three
    // steps, where `edge` and `end` cannot reach them. Aliases on every
    // position, mixed with default names.
    for (counter, shape) in shapes
        .iter()
        .filter(|shape| shape.via.len() > 1)
        .enumerate()
    {
        let models = position_models(shape);
        let first_edge_fields = optional_fields(graph, &models[1]);
        let first_edge_field = first_edge_fields[counter % first_edge_fields.len()];
        let last_edge_field = duplicate_field(&models[models.len() - 2]);

        let mut steps = steps_of(shape);
        steps[0].edge_alias = Some("first".to_string());
        steps[0].end_alias = Some("mid".to_string());
        let last = steps.len() - 1;
        steps[last].edge_alias = Some("last".to_string());
        steps[last].end_alias = Some("_tail9".to_string());

        let mut query = SelectQuery::new(
            shape.root,
            steps,
            vec![
                Column::field("first", first_edge_field).named("first hop"),
                Column::field("edge1", KEY),
                Column::field("mid", KEY),
                Column::field("last", last_edge_field),
                Column::field("_tail9", KEY).named("tail"),
                Column::field("src", KEY),
            ],
        );
        query.root_alias = Some("src".to_string());
        query.order = vec![
            SelectOrder::column("first hop", counter % 2 == 0),
            SelectOrder::field("edge1", KEY, false),
            SelectOrder::field("edge", KEY, false),
            SelectOrder::field("end", KEY, true),
            SelectOrder::field("root", KEY, false),
        ];
        page(&mut query, counter + 1);
        queries.push(query.clone());

        // The same question with `distinct`, ordered only by what it returns.
        query.distinct = true;
        query.columns.truncate(2);
        query.order.truncate(2);
        (query.limit, query.offset) = (None, None);
        queries.push(query);
    }

    // Family 6: a filter at every position, one position at a time, then on
    // all of them together.
    let mut counter = 0;
    for shape in shapes.iter().filter(|shape| !is_bulky(shape)) {
        let names = position_names(shape.via.len());
        let models = position_models(shape);
        // The edges of a path name it, so their keys are enough to tell
        // which paths a filter kept.
        let columns = names
            .iter()
            .filter(|name| name.starts_with("edge"))
            .map(|name| Column::field(name, KEY))
            .collect::<Vec<_>>();
        let filters = models
            .iter()
            .map(|model| catalogue(graph, model).core)
            .collect::<Vec<_>>();
        let apply = |query: &mut SelectQuery, position: usize, counter: usize| {
            let chosen = pick(&filters[position], counter);
            match position {
                0 => query.root_filters = chosen,
                odd if odd % 2 == 1 => query.steps[odd / 2].edge_filters = chosen,
                even => query.steps[even / 2 - 1].end_filters = chosen,
            }
        };
        for position in 0..names.len() {
            for _ in 0..2 {
                counter += 1;
                let mut query = SelectQuery::new(shape.root, steps_of(shape), columns.clone());
                apply(&mut query, position, counter);
                queries.push(query);
            }
        }
        counter += 1;
        let mut query = SelectQuery::new(shape.root, steps_of(shape), columns.clone());
        for position in 0..names.len() {
            apply(&mut query, position, counter + position);
        }
        queries.push(query);
    }
    // A missing field fails every operator, so `!=` drops the rows whose
    // first edge has no `w`.
    let mut missing = SelectQuery::new(
        "Item",
        vec![
            SelectStep::new(Dir::Out, Some("LINKS"), "Item"),
            SelectStep::new(Dir::Out, Some("LINKS"), "Item"),
        ],
        vec![Column::field("edge1", "w"), Column::field("edge2", "w")],
    );
    missing.steps[0].edge_filters = vec![Filter::new("w", Op::Ne, Val::Int(424_242))];
    queries.push(missing);

    // Family 7: every value kind. A flat select of every field of every node
    // model, ordered by each field in turn, each way; then every field of
    // each link over one hop.
    for model in flat_models {
        let fields = model_fields(graph, model);
        let columns = fields
            .iter()
            .map(|(field, _)| Column::field("root", field.name).named(field.name))
            .collect::<Vec<_>>();
        queries.push(SelectQuery::new(model, Vec::new(), columns.clone()));
        for (field, _) in &fields {
            for desc in [false, true] {
                let mut query = SelectQuery::new(model, Vec::new(), columns.clone());
                query.order = vec![SelectOrder::column(field.name, desc)];
                queries.push(query);
                // The same order by a field that is not returned.
                let mut hidden =
                    SelectQuery::new(model, Vec::new(), vec![Column::field("root", KEY)]);
                hidden.order = vec![SelectOrder::field("root", field.name, desc)];
                queries.push(hidden);
            }
        }
    }
    for shape in shapes.iter().filter(|shape| shape.via.len() == 1) {
        let link = position_models(shape)[1].clone();
        let fields = model_fields(graph, &link);
        let columns = fields
            .iter()
            .map(|(field, _)| Column::field("edge", field.name))
            .collect::<Vec<_>>();
        for (index, (field, _)) in fields.iter().enumerate() {
            let mut query = SelectQuery::new(shape.root, steps_of(shape), columns.clone());
            query.order = vec![
                SelectOrder::field("edge1", field.name, index % 2 == 0),
                SelectOrder::field("edge", KEY, false),
            ];
            queries.push(query);
        }
    }
    // Each kind once more by name, so a kind cannot drop out of the corpus
    // unseen if a field of the graph changes.
    for kind in Kind::ALL {
        let field = model_fields(graph, "Item")
            .into_iter()
            .map(|(field, _)| field)
            .find(|field| field.kind == kind && field.name != KEY)
            .unwrap_or_else(|| panic!("Item has no {} field", kind.keyword()));
        let mut query = SelectQuery::new(
            "Item",
            vec![SelectStep::new(Dir::Both, Some("LINKS"), "Item")],
            vec![
                Column::field("root", field.name).named("from"),
                Column::field("end", field.name).named("to"),
            ],
        );
        query.order = vec![
            SelectOrder::column("to", true),
            SelectOrder::column("from", false),
        ];
        queries.push(query);
    }

    // Family 8: ids. A record's own id under `id` and under the model's id
    // field name, and the endpoints of an edge.
    for (counter, shape) in shapes
        .iter()
        .filter(|shape| shape.via.len() <= 2)
        .enumerate()
    {
        let names = position_names(shape.via.len());
        let root_id_field = graph
            .node_model(shape.root)
            .expect("a shape's root is a model")
            .id_field;
        let mut query = SelectQuery::new(
            shape.root,
            steps_of(shape),
            vec![
                Column::field("root", "id"),
                Column::field("root", root_id_field).named("own id field"),
                Column::field("edge1", "id"),
                Column::field("edge", "from"),
                Column::field("edge", "to"),
                Column::field("end", "id"),
            ],
        );
        query.order = match counter % 3 {
            0 => total_order(&names),
            1 => vec![
                SelectOrder::field("edge", "id", true),
                SelectOrder::field("edge1", "id", false),
            ],
            _ => vec![
                SelectOrder::field("edge", "to", false),
                SelectOrder::field("edge", "from", true),
                SelectOrder::column("root.id", false),
                SelectOrder::field("edge", "id", false),
                SelectOrder::field("edge1", "id", false),
            ],
        };
        queries.push(query);
    }

    // Family 9: paging. Every offset and limit over a small ordered result
    // with repeated rows, with and without `distinct`.
    for distinct in [false, true] {
        for offset in [
            None,
            Some(0),
            Some(1),
            Some(3),
            Some(11),
            Some(12),
            Some(500),
        ] {
            for limit in [None, Some(0), Some(1), Some(4), Some(500)] {
                let mut query = SelectQuery::new(
                    "Item",
                    vec![SelectStep::new(Dir::Out, Some("TAGGED"), "Tag")],
                    vec![Column::field("end", "weight"), Column::field("root", "grp")],
                );
                query.distinct = distinct;
                query.order = vec![
                    SelectOrder::column("end.weight", true),
                    SelectOrder::column("root.grp", false),
                ];
                (query.limit, query.offset) = (limit, offset);
                queries.push(query);
            }
        }
    }

    // Family 10: queries that must be refused.
    let one_hop = || {
        let mut query = SelectQuery::new(
            "Item",
            vec![SelectStep::new(Dir::Out, Some("TAGGED"), "Tag")],
            vec![Column::field("root", KEY)],
        );
        query.steps[0].edge_alias = Some("t".to_string());
        query.steps[0].end_alias = Some("tag".to_string());
        query
    };
    let with_columns = |columns: Vec<Column>| {
        let mut query = one_hop();
        query.columns = columns;
        query
    };
    // Names that are not defined.
    queries.push(with_columns(vec![Column::field("nobody", KEY)]));
    queries.push(with_columns(vec![Column::var("edge2")]));
    queries.push(with_columns(vec![Column::var("end0")]));
    queries.push(with_columns(vec![Column::var("Root")]));
    queries.push(SelectQuery::new(
        "Item",
        Vec::new(),
        vec![Column::field("end", KEY)],
    ));
    queries.push(SelectQuery::new(
        "Item",
        Vec::new(),
        vec![Column::var("edge")],
    ));
    // Fields the model does not declare.
    queries.push(with_columns(vec![Column::field("root", "nope")]));
    queries.push(with_columns(vec![Column::field("t", "nope")]));
    queries.push(with_columns(vec![Column::field("tag", "name")]));
    queries.push(with_columns(vec![Column::field("root", "from")]));
    queries.push(with_columns(vec![Column::field("tag", "to")]));
    queries.push(with_columns(vec![Column::field("root", "tagId")]));
    // No columns, and two columns with one name.
    queries.push(with_columns(Vec::new()));
    queries.push(with_columns(vec![
        Column::field("root", KEY),
        Column::field("root", KEY),
    ]));
    queries.push(with_columns(vec![
        Column::field("root", KEY),
        Column::field("tag", KEY).named("root.key"),
    ]));
    queries.push(with_columns(vec![
        Column::var("tag").named("x"),
        Column::var("t").named("x"),
    ]));
    queries.push(with_columns(vec![Column::field("root", KEY).named("")]));
    // Aliases: used twice, a default name, malformed.
    for (edge_alias, end_alias, root_alias) in [
        (Some("a"), Some("a"), None),
        (Some("a"), None, Some("a")),
        (None, Some("root"), None),
        (None, Some("end"), None),
        (Some("edge"), None, None),
        (Some("edge1"), None, None),
        (None, Some("end2"), None),
        (None, None, Some("end10")),
        (None, None, Some("")),
        (None, None, Some("9lives")),
        (Some("has space"), None, None),
        (None, Some("a.b"), None),
        (None, Some("naïve"), None),
    ] {
        let mut query = one_hop();
        query.steps[0].edge_alias = edge_alias.map(str::to_string);
        query.steps[0].end_alias = end_alias.map(str::to_string);
        query.root_alias = root_alias.map(str::to_string);
        queries.push(query);
    }
    // Order terms.
    let with_order = |columns: Vec<Column>, order: Vec<SelectOrder>, distinct: bool| {
        let mut query = with_columns(columns);
        query.order = order;
        query.distinct = distinct;
        query
    };
    let key_column = || vec![Column::field("root", KEY)];
    queries.push(with_order(
        key_column(),
        vec![SelectOrder::column("nope", false)],
        false,
    ));
    // The name of a position is not the name of a column.
    queries.push(with_order(
        key_column(),
        vec![SelectOrder::column("root", false)],
        false,
    ));
    queries.push(with_order(
        vec![Column::var("tag")],
        vec![SelectOrder::column("tag", false)],
        false,
    ));
    queries.push(with_order(
        key_column(),
        vec![SelectOrder::field("nobody", KEY, false)],
        false,
    ));
    queries.push(with_order(
        key_column(),
        vec![SelectOrder::field("tag", "nope", true)],
        false,
    ));
    queries.push(with_order(
        key_column(),
        vec![SelectOrder::field("root", "to", true)],
        false,
    ));
    // A distinct select ordered by something its rows do not hold.
    queries.push(with_order(
        vec![Column::field("tag", "label")],
        vec![SelectOrder::field("t", "w", false)],
        true,
    ));
    queries.push(with_order(
        vec![Column::field("tag", "label")],
        vec![SelectOrder::field("tag", "weight", false)],
        true,
    ));
    queries.push(with_order(
        vec![Column::var("tag")],
        vec![SelectOrder::field("root", KEY, false)],
        true,
    ));
    // The same orders are fine without `distinct`, and with it when the
    // whole node is a column.
    queries.push(with_order(
        vec![Column::field("tag", "label")],
        vec![SelectOrder::field("t", "w", false)],
        false,
    ));
    queries.push(with_order(
        vec![Column::var("tag")],
        vec![SelectOrder::field("end", "weight", true)],
        true,
    ));
    // Models and links.
    queries.push(SelectQuery::new("Nope", Vec::new(), key_column()));
    for step in [
        SelectStep::new(Dir::Out, Some("TAGGED"), "Nope"),
        SelectStep::new(Dir::Out, Some("NOPE"), "Tag"),
        SelectStep::new(Dir::In, Some("TAGGED"), "Tag"),
        SelectStep::new(Dir::Out, Some("OWNS"), "Tag"),
        SelectStep::new(Dir::Out, None, "Owner"),
    ] {
        queries.push(SelectQuery::new("Item", vec![step], key_column()));
    }
    // A filter value of the wrong kind, and a filter on an unknown field, at
    // each position.
    let wrong_kind = Filter::new("w", Op::Eq, Val::String("1".to_string()));
    let unknown = Filter::new("nope", Op::Eq, Val::Int(1));
    for filter in [wrong_kind, unknown] {
        let mut on_edge = one_hop();
        on_edge.steps[0].edge_filters = vec![filter.clone()];
        queries.push(on_edge);
        let mut on_end = one_hop();
        on_end.steps[0].end_filters = vec![Filter {
            field: if filter.field == "w" {
                "weight"
            } else {
                "nope"
            }
            .to_string(),
            ..filter.clone()
        }];
        queries.push(on_end);
        let mut on_root = one_hop();
        on_root.root_filters = vec![Filter {
            field: if filter.field == "w" { "n" } else { "nope" }.to_string(),
            ..filter
        }];
        queries.push(on_root);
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
