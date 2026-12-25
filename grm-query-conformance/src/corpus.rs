//! The generated query corpus.
//!
//! Generation is deterministic: no randomness, only counters. A case id is a
//! hash of the query itself, so adding cases never renames existing ones.
//!
//! The full cross product of the dimensions is far too large, so each family
//! below sweeps one or two dimensions fully and rotates the others.

use std::collections::BTreeSet;

use crate::evaluator::compare;
use crate::graph::{Field, Graph, KEY};
use crate::query::{Dir, Filter, Op, Order, Query, Ret, Step};
use crate::value::{Kind, Val};

#[derive(Debug, Clone)]
pub struct Case {
    /// Stable id, `q-` and ten hex digits.
    pub id: String,
    /// The query as a CLI-style line. Also the reproduction.
    pub description: String,
    pub query: Query,
}

impl Case {
    pub fn new(query: Query) -> Self {
        Self {
            id: case_id(&query),
            description: query.describe(),
            query,
        }
    }
}

/// FNV-1a over the query's JSON form.
pub fn case_id(query: &Query) -> String {
    let text = serde_json::to_string(query).expect("a query is plain data");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("q-{:010x}", hash & 0xff_ffff_ffff)
}

/// A traversal shape: a root model and its `via` steps.
#[derive(Debug, Clone)]
pub struct Shape {
    pub root: &'static str,
    pub via: Vec<Step>,
}

fn step(dir: Dir, link: &str, end: &str) -> Step {
    Step::new(dir, link, end)
}

/// Every traversal shape in the corpus: 13 of one hop, 7 of two, 6 of three.
pub fn shapes() -> Vec<Shape> {
    use Dir::{Both, In, Out};
    let shape = |root, via: Vec<Step>| Shape { root, via };
    vec![
        // One hop.
        shape("Item", vec![step(Out, "LINKS", "Item")]),
        shape("Item", vec![step(In, "LINKS", "Item")]),
        shape("Item", vec![step(Both, "LINKS", "Item")]),
        shape("Item", vec![step(Out, "TAGGED", "Tag")]),
        shape("Tag", vec![step(In, "TAGGED", "Item")]),
        shape("Item", vec![step(Both, "TAGGED", "Tag")]),
        shape("Owner", vec![step(Out, "OWNS", "Item")]),
        shape("Item", vec![step(In, "OWNS", "Owner")]),
        shape("Tag", vec![step(Both, "RELATED", "Tag")]),
        shape("Tag", vec![step(Out, "RELATED", "Tag")]),
        shape("Item", vec![step(Out, "GHOSTED", "Ghost")]),
        shape("Ghost", vec![step(In, "GHOSTED", "Item")]),
        shape(
            "Owner",
            vec![Step {
                dir: Out,
                link: None,
                end: "Item".to_string(),
            }],
        ),
        // Two hops.
        shape(
            "Item",
            vec![step(Out, "LINKS", "Item"), step(Out, "LINKS", "Item")],
        ),
        shape(
            "Item",
            vec![step(Out, "LINKS", "Item"), step(In, "LINKS", "Item")],
        ),
        shape(
            "Item",
            vec![step(Both, "LINKS", "Item"), step(Both, "LINKS", "Item")],
        ),
        shape(
            "Owner",
            vec![step(Out, "OWNS", "Item"), step(Out, "TAGGED", "Tag")],
        ),
        shape(
            "Tag",
            vec![step(In, "TAGGED", "Item"), step(In, "OWNS", "Owner")],
        ),
        shape(
            "Item",
            vec![step(Out, "TAGGED", "Tag"), step(In, "TAGGED", "Item")],
        ),
        shape(
            "Item",
            vec![step(In, "LINKS", "Item"), step(Out, "TAGGED", "Tag")],
        ),
        // Three hops.
        shape(
            "Item",
            vec![
                step(Out, "LINKS", "Item"),
                step(Out, "LINKS", "Item"),
                step(Out, "LINKS", "Item"),
            ],
        ),
        shape(
            "Item",
            vec![
                step(Both, "LINKS", "Item"),
                step(Both, "LINKS", "Item"),
                step(Both, "LINKS", "Item"),
            ],
        ),
        shape(
            "Owner",
            vec![
                step(Out, "OWNS", "Item"),
                step(Out, "LINKS", "Item"),
                step(Out, "TAGGED", "Tag"),
            ],
        ),
        shape(
            "Tag",
            vec![
                step(In, "TAGGED", "Item"),
                step(In, "LINKS", "Item"),
                step(In, "OWNS", "Owner"),
            ],
        ),
        shape(
            "Owner",
            vec![
                step(Out, "OWNS", "Item"),
                step(Out, "TAGGED", "Tag"),
                step(Both, "RELATED", "Tag"),
            ],
        ),
        shape(
            "Item",
            vec![
                step(In, "LINKS", "Item"),
                step(Both, "LINKS", "Item"),
                step(Out, "LINKS", "Item"),
            ],
        ),
    ]
}

impl Shape {
    pub fn end_model(&self) -> &str {
        self.via.last().map_or(self.root, |step| step.end.as_str())
    }

    /// The link of the final hop. The one wildcard shape resolves to `OWNS`.
    pub fn edge_model(&self) -> &str {
        self.via
            .last()
            .and_then(|step| step.link.as_deref())
            .unwrap_or("OWNS")
    }

    pub fn returned_model(&self, ret: Ret) -> &str {
        match ret {
            Ret::Root => self.root,
            Ret::End => self.end_model(),
            Ret::Edge => self.edge_model(),
        }
    }

    pub fn query(&self, ret: Ret) -> Query {
        Query::traverse(self.root, self.via.clone(), ret)
    }
}

/// The fields of a node or link model, and the distinct values each field
/// holds in the graph, smallest first.
pub fn model_fields(graph: &Graph, model: &str) -> Vec<(Field, Vec<Val>)> {
    let (fields, rows) = if let Some(node_model) = graph.node_model(model) {
        let rows = graph
            .nodes
            .iter()
            .filter(|node| node.model == model)
            .map(|node| &node.props)
            .collect::<Vec<_>>();
        (&node_model.fields, rows)
    } else {
        let edge_model = graph
            .edge_model(model)
            .unwrap_or_else(|| panic!("unknown model {model}"));
        let rows = graph
            .edges
            .iter()
            .filter(|edge| edge.model == model)
            .map(|edge| &edge.props)
            .collect::<Vec<_>>();
        (&edge_model.fields, rows)
    };
    fields
        .iter()
        .map(|field| {
            let mut values: Vec<Val> = Vec::new();
            for row in &rows {
                if let Some(value) = row.get(field.name)
                    && !values
                        .iter()
                        .any(|seen| compare(seen, value) == Some(std::cmp::Ordering::Equal))
                {
                    values.push(value.clone());
                }
            }
            values.sort_by(|left, right| compare(left, right).expect("one kind per field"));
            (field.clone(), values)
        })
        .collect()
}

/// A value of each kind that no field in the graph holds.
fn absent_value(kind: Kind) -> Option<Val> {
    Some(match kind {
        Kind::String => Val::String("zzz-none".into()),
        Kind::Int => Val::Int(424_242),
        Kind::Float => Val::Float(123.25),
        Kind::Bool => return None,
        Kind::Bytes => Val::Bytes("enp6".into()),
        Kind::Decimal => Val::Decimal("424242.5".into()),
        Kind::Date => Val::Date("2000-01-01".into()),
        Kind::DateTime => Val::DateTime("2000-01-01T00:00:00Z".into()),
        Kind::Duration => Val::Duration("PT424242S".into()),
        Kind::Uuid => Val::Uuid("44444444-4444-4444-4444-444444444444".into()),
    })
}

/// Substrings for contains filters: the operator characters, a space, both
/// quotes, a case pair, the empty string and one that matches nothing.
const NEEDLES: [&str; 12] = [
    ">", "<", "~", "!=", "=", " ", "\"", "'", "a", "A", "", "zzz",
];

/// Filters for one model. `core` is the six comparisons against each field's
/// middle value plus the contains filters. `all` adds the boundary filters:
/// beyond the largest and smallest value, and a value no row holds.
pub struct Catalogue {
    pub core: Vec<Filter>,
    pub all: Vec<Filter>,
}

pub fn catalogue(graph: &Graph, model: &str) -> Catalogue {
    let mut core = Vec::new();
    let mut edges = Vec::new();
    for (field, values) in model_fields(graph, model) {
        let name = field.name;
        if name == KEY {
            if let (Some(first), Some(middle)) = (values.first(), values.get(values.len() / 2)) {
                core.push(Filter::new(name, Op::Eq, first.clone()));
                core.push(Filter::new(name, Op::Ne, first.clone()));
                core.push(Filter::new(name, Op::Ge, middle.clone()));
                core.push(Filter::new(name, Op::Contains, Val::String("0".into())));
            }
            continue;
        }
        if let Some(middle) = values.get(values.len() / 2) {
            for op in Op::COMPARISONS {
                core.push(Filter::new(name, op, middle.clone()));
            }
        }
        if let (Some(smallest), Some(largest)) = (values.first(), values.last()) {
            edges.push(Filter::new(name, Op::Gt, largest.clone()));
            edges.push(Filter::new(name, Op::Le, largest.clone()));
            edges.push(Filter::new(name, Op::Lt, smallest.clone()));
            edges.push(Filter::new(name, Op::Ge, smallest.clone()));
        }
        if let Some(absent) = absent_value(field.kind) {
            edges.push(Filter::new(name, Op::Eq, absent.clone()));
            edges.push(Filter::new(name, Op::Ne, absent));
        }
        if field.kind == Kind::String {
            for needle in NEEDLES {
                core.push(Filter::new(name, Op::Contains, Val::String(needle.into())));
            }
        }
    }
    let mut all = core.clone();
    all.extend(edges);
    Catalogue { core, all }
}

/// How each model is ordered in the order and paging family: a field with
/// duplicate and missing values, and a counter-chosen field of any kind.
fn duplicate_field(model: &str) -> &'static str {
    match model {
        "Item" => "rank",
        "Tag" => "weight",
        "Owner" => "level",
        "OWNS" => "share",
        "Ghost" => "name",
        _ => "w",
    }
}

const RETS: [Ret; 3] = Ret::ALL;

/// The five order options crossed with the six paging options. 5 and 6 share
/// no factor, so stepping both together visits all thirty pairs.
fn order_and_paging(graph: &Graph, model: &str, pair: usize, query: &mut Query) {
    let fields = model_fields(graph, model);
    let duplicates = duplicate_field(model);
    let any = fields[1 + pair % (fields.len() - 1)].0.name;
    query.order = match pair % 5 {
        0 => vec![],
        1 => vec![Order::asc(KEY)],
        2 => vec![Order::desc(any)],
        3 => vec![Order::asc(duplicates), Order::desc(KEY)],
        _ if pair % 2 == 0 => vec![Order::asc(duplicates)],
        _ => vec![Order::desc(duplicates)],
    };
    (query.limit, query.offset) = match pair % 6 {
        0 => (None, None),
        1 => (Some(2), None),
        2 => (None, Some(1)),
        3 => (Some(3), Some(2)),
        4 => (Some(0), None),
        _ => (None, Some(1000)),
    };
}

fn pick(filters: &[Filter], counter: usize) -> Vec<Filter> {
    if filters.is_empty() {
        return Vec::new();
    }
    // 7 shares no factor with any catalogue length used here that would stop
    // the rotation reaching every filter.
    vec![filters[(counter * 7) % filters.len()].clone()]
}

/// The pass/fail corpus. Every query here has one decided right answer.
pub fn corpus(graph: &Graph) -> Vec<Case> {
    let mut queries: Vec<Query> = Vec::new();
    let shapes = shapes();
    let item = catalogue(graph, "Item");

    // Family 1: flat finds. No filter on every model, every Item filter, and
    // every third filter of the smaller models.
    for model in ["Item", "Tag", "Owner", "Ghost"] {
        queries.push(Query::flat(model));
    }
    for filter in &item.all {
        let mut query = Query::flat("Item");
        query.root_filters = vec![filter.clone()];
        queries.push(query);
    }
    for model in ["Tag", "Owner"] {
        for filter in catalogue(graph, model).all.iter().step_by(3) {
            let mut query = Query::flat(model);
            query.root_filters = vec![filter.clone()];
            queries.push(query);
        }
    }

    // Family 2: a root filter with a traversal. Each core Item filter goes to
    // one Item-rooted shape and one return kind, by rotation.
    let item_shapes = shapes
        .iter()
        .filter(|shape| shape.root == "Item")
        .collect::<Vec<_>>();
    for (counter, filter) in item.core.iter().enumerate() {
        let shape = item_shapes[counter % item_shapes.len()];
        let ret = RETS[(counter + counter / item_shapes.len()) % 3];
        let mut query = shape.query(ret);
        query.root_filters = vec![filter.clone()];
        queries.push(query);
    }
    // A range filter of every value kind on the root of the plainest
    // traversal, for every return kind (the shape of issue #199).
    for filter in item.core.iter().filter(|filter| filter.op == Op::Ge) {
        for ret in RETS {
            let mut query = shapes[0].query(ret);
            query.root_filters = vec![filter.clone()];
            queries.push(query);
        }
    }
    // Four root filters for each shape rooted elsewhere.
    let mut counter = 0;
    for shape in shapes.iter().filter(|shape| shape.root != "Item") {
        let filters = catalogue(graph, shape.root).all;
        for _ in 0..4 {
            let mut query = shape.query(RETS[counter % 3]);
            query.root_filters = pick(&filters, counter);
            queries.push(query);
            counter += 1;
        }
    }

    for (shape_index, shape) in shapes.iter().enumerate() {
        let root_filters = catalogue(graph, shape.root).core;
        let end_filters = catalogue(graph, shape.end_model()).core;
        let edge_filters = catalogue(graph, shape.edge_model()).core;
        for (ret_index, ret) in RETS.into_iter().enumerate() {
            let pair_index = shape_index * 3 + ret_index;

            // Family 3: every shape and return kind with no filter, and two
            // of the four end and edge filter mixes.
            queries.push(shape.query(ret));
            for variant in 0..2 {
                let counter = pair_index * 2 + variant;
                let mut query = shape.query(ret);
                let mix = (pair_index + variant) % 4;
                if mix != 1 {
                    query.end_filters = pick(&end_filters, counter);
                }
                if mix != 0 {
                    query.edge_filters = pick(&edge_filters, counter + 3);
                }
                if mix == 3 {
                    query.root_filters = pick(&root_filters, counter + 5);
                }
                queries.push(query);
            }

            // Family 4: order and paging, three of the thirty pairs each.
            for variant in 0..3 {
                let mut query = shape.query(ret);
                let pair = pair_index * 3 + variant;
                order_and_paging(graph, shape.returned_model(ret), pair, &mut query);
                queries.push(query);
            }

            // Family 5: everything at once.
            let mut query = shape.query(ret);
            query.root_filters = pick(&root_filters, pair_index + 1);
            if pair_index % 2 == 0 {
                query.end_filters = pick(&end_filters, pair_index + 2);
            } else {
                query.edge_filters = pick(&edge_filters, pair_index + 2);
            }
            order_and_paging(graph, shape.returned_model(ret), pair_index + 7, &mut query);
            queries.push(query);
        }
    }

    // Family 4 again, flat: all thirty order and paging pairs on Item, then
    // every Item field ascending and descending.
    for pair in 0..30 {
        let mut query = Query::flat("Item");
        order_and_paging(graph, "Item", pair, &mut query);
        queries.push(query);
    }
    for (field, _) in model_fields(graph, "Item") {
        for desc in [false, true] {
            let mut query = Query::flat("Item");
            query.order = vec![Order {
                field: field.name.to_string(),
                desc,
            }];
            queries.push(query);
        }
    }

    // Family 6: an int field compared with a float value is a type error, in
    // every filter position.
    let float_for_int = |field: &str, value: f64| Filter::new(field, Op::Ge, Val::Float(value));
    let mut flat = Query::flat("Item");
    flat.root_filters = vec![float_for_int("n", 2.5)];
    queries.push(flat);
    let mut whole = Query::flat("Item");
    whole.root_filters = vec![Filter::new("n", Op::Eq, Val::Float(5.0))];
    queries.push(whole);
    let mut on_root = shapes[0].query(Ret::Root);
    on_root.root_filters = vec![float_for_int("rank", 1.5)];
    queries.push(on_root);
    let mut on_end = shapes[3].query(Ret::End);
    on_end.end_filters = vec![float_for_int("weight", 1.5)];
    queries.push(on_end);
    let mut on_edge = shapes[0].query(Ret::Edge);
    on_edge.edge_filters = vec![float_for_int("w", 2.0)];
    queries.push(on_edge);

    // Family 7: the two float zeros. `i04` holds -0.0 and `i05` holds 0.0;
    // they are one number, so every comparison treats them alike. The
    // catalogue never picks zero as a middle value, so it is spelled out.
    for zero in [0.0, -0.0] {
        for op in Op::COMPARISONS {
            let filter = Filter::new("f", op, Val::Float(zero));
            let mut flat = Query::flat("Item");
            flat.root_filters = vec![filter.clone()];
            queries.push(flat);
            if matches!(op, Op::Eq | Op::Ne) {
                for ret in RETS {
                    let mut on_root = shapes[0].query(ret);
                    on_root.root_filters = vec![filter.clone()];
                    queries.push(on_root);
                    let mut on_end = shapes[0].query(ret);
                    on_end.end_filters = vec![filter.clone()];
                    queries.push(on_end);
                }
            }
        }
    }

    // Family 8: integers around 2^53, where an `f64` stops telling
    // neighbours apart. `i08` holds 2^53 and `i07` holds 2^53 + 1.
    const TWO_53: i64 = 1 << 53;
    for (op, int) in [
        (Op::Gt, TWO_53 - 1),
        (Op::Ge, TWO_53),
        (Op::Gt, TWO_53),
        (Op::Eq, TWO_53 + 1),
        (Op::Ne, TWO_53),
        (Op::Lt, TWO_53 + 1),
        (Op::Le, TWO_53),
        (Op::Ge, -TWO_53),
    ] {
        let filter = Filter::new("n", op, Val::Int(int));
        let mut flat = Query::flat("Item");
        flat.root_filters = vec![filter.clone()];
        queries.push(flat);
        for ret in RETS {
            let mut on_root = shapes[0].query(ret);
            on_root.root_filters = vec![filter.clone()];
            queries.push(on_root);
        }
    }

    // Family 9: two filters in one position. Both must hold.
    let text = |value: &str| Val::String(value.to_string());
    let pairs = [
        [
            Filter::new("n", Op::Ge, Val::Int(1)),
            Filter::new("n", Op::Le, Val::Int(9)),
        ],
        [
            Filter::new("grp", Op::Eq, text("a")),
            Filter::new("rank", Op::Ge, Val::Int(2)),
        ],
        [
            Filter::new("rank", Op::Ge, Val::Int(2)),
            Filter::new("grp", Op::Eq, text("a")),
        ],
        [
            Filter::new("grp", Op::Eq, text("a")),
            Filter::new("name", Op::Contains, text("a")),
        ],
        [
            Filter::new("ok", Op::Eq, Val::Bool(true)),
            Filter::new("f", Op::Gt, Val::Float(1.5)),
        ],
        [
            Filter::new("grp", Op::Eq, text("a")),
            Filter::new("grp", Op::Ne, text("a")),
        ],
        [
            Filter::new("day", Op::Ge, Val::Date("2026-01-10".into())),
            Filter::new("day", Op::Lt, Val::Date("2026-12-25".into())),
        ],
    ];
    for pair in &pairs {
        let mut flat = Query::flat("Item");
        flat.root_filters = pair.to_vec();
        queries.push(flat);
    }
    for ret in RETS {
        let mut on_root = shapes[0].query(ret);
        on_root.root_filters = pairs[1].to_vec();
        queries.push(on_root);
        let mut on_end = shapes[0].query(ret);
        on_end.end_filters = pairs[0].to_vec();
        queries.push(on_end);
        let mut on_edge = shapes[0].query(ret);
        on_edge.edge_filters = vec![
            Filter::new("w", Op::Ge, Val::Int(2)),
            Filter::new("kind", Op::Eq, text("x")),
        ];
        queries.push(on_edge);
    }

    let mut seen = BTreeSet::new();
    queries
        .into_iter()
        .map(Case::new)
        .filter(|case| seen.insert(case.id.clone()))
        .collect()
}

/// Queries whose meaning the project has not decided. They are never judged;
/// `expected/undecided.json` only records what the engine does today.
pub fn undecided() -> Vec<(Case, &'static str)> {
    let flat = |filter: Filter| {
        let mut query = Query::flat("Item");
        query.root_filters = vec![filter];
        Case::new(query)
    };
    vec![
        (
            flat(Filter::new("n", Op::Contains, Val::Int(5))),
            "contains on an int field",
        ),
        (
            flat(Filter::new(
                "day",
                Op::Contains,
                Val::Date("2026-06-15".into()),
            )),
            "contains on a date field",
        ),
        (
            flat(Filter::new("ok", Op::Contains, Val::Bool(true))),
            "contains on a bool field",
        ),
        (
            flat(Filter::new("f", Op::Eq, Val::Int(0))),
            "a whole number compared with a float field (=)",
        ),
        (
            flat(Filter::new("f", Op::Gt, Val::Int(2))),
            "a whole number compared with a float field (>)",
        ),
        (
            flat(Filter::new("day", Op::Eq, Val::String("2026-06-15".into()))),
            "a plain string compared with a date field (=)",
        ),
        (
            flat(Filter::new("day", Op::Ge, Val::String("2026-06-15".into()))),
            "a plain string compared with a date field (>=)",
        ),
        (
            flat(Filter::new(
                "at",
                Op::Eq,
                Val::String("2026-06-15T10:00:00Z".into()),
            )),
            "a plain string compared with a datetime field",
        ),
        (
            flat(Filter::new(
                "at",
                Op::Eq,
                Val::DateTime("2026-06-15T12:00:00+02:00".into()),
            )),
            "a datetime value written with an offset instead of in UTC",
        ),
    ]
}
