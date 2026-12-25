//! Step 2: checks that hold whatever the right answer is. They compare the
//! engine with itself over the reference graph and the corpus, so they need
//! no evaluator. Failures are reconciled with `known_failures.json` exactly
//! as in the conformance suite.

use std::collections::{BTreeMap, BTreeSet};

use grm_query_conformance::corpus::{Case, catalogue, corpus, model_fields, shapes};
use grm_query_conformance::engine::Engine;
use grm_query_conformance::graph::{Graph, reference_graph};
use grm_query_conformance::known;
use grm_query_conformance::query::{Dir, Filter, Op, Query, Ret, Step};

type Keys = BTreeSet<String>;

/// One suite's results, reconciled with the known failures when it ends.
struct Suite {
    name: &'static str,
    ran: BTreeMap<String, String>,
    failed: BTreeMap<String, String>,
}

impl Suite {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            ran: BTreeMap::new(),
            failed: BTreeMap::new(),
        }
    }

    /// Record the check named after `query`. `problem` is `None` on a pass.
    fn record(&mut self, query: &Query, problem: Option<String>) {
        let case = Case::new(query.clone());
        let id = format!("{}/{}", self.name, case.id);
        if let Some(problem) = problem {
            self.failed.entry(id.clone()).or_insert(problem);
        }
        self.ran.insert(id, case.description);
    }

    fn finish(self) {
        assert!(!self.ran.is_empty(), "suite '{}' ran nothing", self.name);
        if let Err(report) = known::reconcile(self.name, &self.ran, &self.failed) {
            panic!("{report}");
        }
    }
}

/// The corpus queries the engine answers with rows, without paging, each
/// once.
async fn unpaged_queries(graph: &Graph, engine: &Engine) -> Vec<Query> {
    let mut seen = BTreeSet::new();
    let mut queries = Vec::new();
    for case in corpus(graph) {
        let query = case.query.unpaged();
        if seen.insert(Case::new(query.clone()).id) && engine.keys(&query).await.is_ok() {
            queries.push(query);
        }
    }
    queries
}

async fn key_set(engine: &Engine, query: &Query) -> Result<Keys, String> {
    Ok(engine.keys(query).await?.into_iter().collect())
}

fn pick(filters: &[Filter], counter: usize) -> Vec<Filter> {
    if filters.is_empty() {
        return Vec::new();
    }
    vec![filters[(counter * 7) % filters.len()].clone()]
}

fn end_model(query: &Query) -> &str {
    query
        .via
        .last()
        .map_or(query.root.as_str(), |step| step.end.as_str())
}

fn edge_model(query: &Query) -> Option<&str> {
    // The one wildcard step in the corpus resolves to OWNS.
    query
        .via
        .last()
        .map(|step| step.link.as_deref().unwrap_or("OWNS"))
}

#[tokio::test]
async fn pages_joined_in_order_equal_the_unpaged_result() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;
    let mut suite = Suite::new("pages");
    for query in unpaged_queries(&graph, &engine).await {
        let whole = engine.keys(&query).await.unwrap();
        let mut problem = None;
        for size in [2, 3] {
            let mut joined = Vec::new();
            for page in 0..=whole.len() / size + 1 {
                let mut paged = query.clone();
                paged.offset = Some(page * size);
                paged.limit = Some(size);
                match engine.keys(&paged).await {
                    Ok(rows) => joined.extend(rows),
                    Err(message) => problem = Some(format!("page failed: {message}")),
                }
            }
            if joined != whole && problem.is_none() {
                problem = Some(format!(
                    "pages of {size} give {joined:?}, unpaged gives {whole:?}"
                ));
            }
        }
        suite.record(&query, problem);
    }
    suite.finish();
}

#[tokio::test]
async fn a_limit_result_is_a_prefix_of_the_unlimited_result() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;
    let mut suite = Suite::new("limit-prefix");
    for query in unpaged_queries(&graph, &engine).await {
        let whole = engine.keys(&query).await.unwrap();
        let mut problem = None;
        for limit in [0, 1, 2, 5, 1000] {
            let mut limited = query.clone();
            limited.limit = Some(limit);
            let rows = engine.keys(&limited).await;
            let prefix = &whole[..limit.min(whole.len())];
            if rows.as_deref() != Ok(prefix) && problem.is_none() {
                problem = Some(format!(
                    "limit={limit} gives {rows:?}, unlimited gives {whole:?}"
                ));
            }
        }
        suite.record(&query, problem);
    }
    suite.finish();
}

#[tokio::test]
async fn adding_a_filter_never_adds_rows() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;
    let mut suite = Suite::new("filter-narrows");
    for (counter, query) in unpaged_queries(&graph, &engine).await.iter().enumerate() {
        let before = key_set(&engine, query).await.unwrap();
        let mut narrowed = vec![{
            let mut on_root = query.clone();
            on_root
                .root_filters
                .extend(pick(&catalogue(&graph, &query.root).core, counter));
            on_root
        }];
        if let Some(edge_model) = edge_model(query) {
            let mut on_end = query.clone();
            on_end
                .end_filters
                .extend(pick(&catalogue(&graph, end_model(query)).core, counter));
            narrowed.push(on_end);
            let mut on_edge = query.clone();
            on_edge
                .edge_filters
                .extend(pick(&catalogue(&graph, edge_model).core, counter));
            narrowed.push(on_edge);
        }
        let mut problem = None;
        for narrower in narrowed {
            match key_set(&engine, &narrower).await {
                Ok(after) if after.is_subset(&before) => {}
                Ok(after) => {
                    let added = after.difference(&before).collect::<Vec<_>>();
                    problem.get_or_insert(format!("{} adds {added:?}", narrower.describe()));
                }
                Err(message) => {
                    problem.get_or_insert(format!("{} fails: {message}", narrower.describe()));
                }
            }
        }
        suite.record(query, problem);
    }
    suite.finish();
}

/// `return=root` is the set of roots of the paths `return=edge` returns the
/// final edges of. With one hop the root is an endpoint of the edge, so the
/// two can be compared exactly. With more hops the final edge does not name
/// the root, and the check is only that both are empty or neither is.
#[tokio::test]
async fn return_root_equals_the_distinct_roots_of_return_edge() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;
    let mut suite = Suite::new("root-of-edge");
    let mut seen = BTreeSet::new();
    for query in unpaged_queries(&graph, &engine).await {
        if query.via.is_empty() {
            continue;
        }
        let mut for_edges = query.clone();
        for_edges.ret = Ret::Edge;
        for_edges.order.clear();
        if !seen.insert(Case::new(for_edges.clone()).id) {
            continue;
        }
        let mut for_roots = for_edges.clone();
        for_roots.ret = Ret::Root;

        let roots = key_set(&engine, &for_roots).await.unwrap();
        let edges = engine.rows(&for_edges).await.unwrap();
        let from = edges
            .iter()
            .filter_map(|row| row.from.clone())
            .collect::<Keys>();
        let to = edges
            .iter()
            .filter_map(|row| row.to.clone())
            .collect::<Keys>();
        let step = &query.via[0];
        let link = edge_model(&query).and_then(|name| graph.edge_model(name));
        let same_models = link.is_some_and(|link| link.from == link.to);
        let unfiltered_nodes = query.root_filters.is_empty() && query.end_filters.is_empty();

        let agree = if query.via.len() > 1 {
            roots.is_empty() == edges.is_empty()
        } else {
            match step.dir {
                Dir::Out => roots == from,
                Dir::In => roots == to,
                Dir::Both if !same_models => {
                    let root_side = if link.is_some_and(|link| link.from == query.root) {
                        &from
                    } else {
                        &to
                    };
                    &roots == root_side
                }
                // Either endpoint may be the root. With no node filter both
                // are; with one, every edge still has a root at one end.
                Dir::Both if unfiltered_nodes => roots == from.union(&to).cloned().collect(),
                Dir::Both => {
                    roots
                        .iter()
                        .all(|root| from.contains(root) || to.contains(root))
                        && edges.iter().all(|row| {
                            row.from.as_ref().is_some_and(|key| roots.contains(key))
                                || row.to.as_ref().is_some_and(|key| roots.contains(key))
                        })
                }
            }
        };
        let problem = (!agree).then(|| {
            format!("return=root gives {roots:?}; return=edge gives edges from {from:?} to {to:?}")
        });
        suite.record(&for_edges, problem);
    }
    suite.finish();
}

/// `A out L B` and `B in L A` walk the same edges from opposite ends.
#[tokio::test]
async fn in_over_a_link_equals_out_from_the_other_side() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;
    let mut suite = Suite::new("mirror");
    for link in &graph.edge_models {
        let from_filters = catalogue(&graph, link.from).core;
        let to_filters = catalogue(&graph, link.to).core;
        let edge_filters = catalogue(&graph, link.name).core;
        for variant in 0..24 {
            // Variants 0 to 3 use no filter, one side, the other, the edge;
            // later ones rotate through the catalogues and mix positions.
            let on_from = if variant % 4 == 1 || variant >= 16 {
                pick(&from_filters, variant)
            } else {
                Vec::new()
            };
            let on_to = if variant % 4 == 2 || variant >= 20 {
                pick(&to_filters, variant)
            } else {
                Vec::new()
            };
            let on_edge = if variant % 4 == 3 {
                pick(&edge_filters, variant)
            } else {
                Vec::new()
            };

            let mut out = Query::traverse(
                link.from,
                vec![Step::new(Dir::Out, link.name, link.to)],
                Ret::Edge,
            );
            out.root_filters = on_from.clone();
            out.end_filters = on_to.clone();
            out.edge_filters = on_edge.clone();
            let mut inward = Query::traverse(
                link.to,
                vec![Step::new(Dir::In, link.name, link.from)],
                Ret::Edge,
            );
            inward.root_filters = on_to;
            inward.end_filters = on_from;
            inward.edge_filters = on_edge;

            let mut problem = None;
            for (out_ret, in_ret) in [
                (Ret::Edge, Ret::Edge),
                (Ret::Root, Ret::End),
                (Ret::End, Ret::Root),
            ] {
                let mut left = out.clone();
                left.ret = out_ret;
                let mut right = inward.clone();
                right.ret = in_ret;
                let left_keys = key_set(&engine, &left).await;
                let right_keys = key_set(&engine, &right).await;
                if left_keys != right_keys {
                    problem.get_or_insert(format!(
                        "{} gives {left_keys:?}; {} gives {right_keys:?}",
                        left.describe(),
                        right.describe()
                    ));
                }
            }
            suite.record(&out, problem);
        }
    }
    suite.finish();
}

/// For a field `x` and a value `v`, `x=v` and `x!=v` share no row, and
/// together they are exactly the rows that have `x`. Which rows have `x` is
/// read from the graph tables, and the rows in play from the same query
/// without the filter.
#[tokio::test]
async fn equal_and_not_equal_split_the_rows_that_have_the_field() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;
    let mut suite = Suite::new("partition");

    let has_field = |key: &str, field: &str| {
        graph
            .nodes
            .iter()
            .find(|node| node.key == key)
            .map(|node| &node.props)
            .or_else(|| {
                graph
                    .edges
                    .iter()
                    .find(|edge| edge.key == key)
                    .map(|edge| &edge.props)
            })
            .is_some_and(|props| props.contains_key(field))
    };
    // Every (field, value) pair of a model: each value a row holds.
    let pairs = |model: &str| {
        model_fields(&graph, model)
            .into_iter()
            .flat_map(|(field, values)| {
                values
                    .into_iter()
                    .map(move |value| (field.name, value))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };

    // (query without the filter, which filter list, which model, how many
    // pairs to try, where to start in the pairs)
    let mut plans: Vec<(Query, Ret, String, usize, usize)> = Vec::new();
    for model in ["Item", "Tag", "Owner"] {
        plans.push((
            Query::flat(model),
            Ret::Root,
            model.to_string(),
            usize::MAX,
            0,
        ));
    }
    for (index, shape) in shapes().iter().enumerate() {
        for ret in Ret::ALL {
            let model = shape.returned_model(ret).to_string();
            plans.push((shape.query(ret), ret, model, 8, index * 5));
        }
    }

    for (base, position, model, count, start) in plans {
        let pairs = pairs(&model);
        if pairs.is_empty() {
            continue;
        }
        let in_play = key_set(&engine, &base).await.unwrap();
        for offset in 0..count.min(pairs.len()) {
            let (field, value) = &pairs[(start + offset) % pairs.len()];
            let with = |op: Op| {
                let mut query = base.clone();
                let filter = Filter::new(field, op, value.clone());
                match position {
                    _ if base.via.is_empty() => query.root_filters.push(filter),
                    Ret::Root => query.root_filters.push(filter),
                    Ret::End => query.end_filters.push(filter),
                    Ret::Edge => query.edge_filters.push(filter),
                }
                query
            };
            let equal_query = with(Op::Eq);
            let equal = key_set(&engine, &equal_query).await;
            let not_equal = key_set(&engine, &with(Op::Ne)).await;
            let problem = match (equal, not_equal) {
                (Ok(equal), Ok(not_equal)) => {
                    let having = in_play
                        .iter()
                        .filter(|key| has_field(key, field))
                        .cloned()
                        .collect::<Keys>();
                    let both = equal.intersection(&not_equal).collect::<Vec<_>>();
                    let either = equal.union(&not_equal).cloned().collect::<Keys>();
                    if !both.is_empty() {
                        Some(format!("{both:?} match both = and !="))
                    } else if either != having {
                        Some(format!(
                            "= gives {equal:?}, != gives {not_equal:?}, rows with {field} are {having:?}"
                        ))
                    } else {
                        None
                    }
                }
                (equal, not_equal) => Some(format!("= gives {equal:?}, != gives {not_equal:?}")),
            };
            suite.record(&equal_query, problem);
        }
    }
    suite.finish();
}

/// `profile` runs the query and reports `result_rows`; `node.find` returns
/// the rows. Both go through `SessionState`, so the counts must agree.
#[tokio::test]
async fn profile_reports_the_number_of_rows_returned() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;
    let mut suite = Suite::new("profile-rows");
    for case in corpus(&graph) {
        let found = engine.keys(&case.query).await.map(|rows| rows.len() as u64);
        let profiled = engine.profile_result_rows(&case.query).await;
        let agree = match (&found, &profiled) {
            (Ok(found), Ok(profiled)) => found == profiled,
            (Err(_), Err(_)) => true,
            _ => false,
        };
        let problem =
            (!agree).then(|| format!("find returns {found:?} rows, profile reports {profiled:?}"));
        suite.record(&case.query, problem);
    }
    suite.finish();
}
