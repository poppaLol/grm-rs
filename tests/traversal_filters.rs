//! `end.` and `edge.` filters on traversing `node.find` queries (issue #190).
//!
//! A filter decides which paths match. The returned nodes or edges are then
//! taken from the matching paths, each one once, and `order`, `offset` and
//! `limit` apply to that list. These tests use graphs where a returned entity
//! is reached by several paths and the first path is not the matching one.

use std::io::Cursor;

use grm_rs::{
    CliSession, DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType,
    NodeCreateRequest, NodeFindRequest, OrderDirection, OrderSpec, PredicateOp, PropertyPredicate,
    SessionFindResult, SessionState, TraversalDirection, TraversalReturn, TraversalStepRequest,
};
use serde_json::{Value, json};

const PROMPT: &str = "grm(session)> ";

/// One day, four work sessions and three projects, with projects shared
/// between sessions. Node ids are 1 for the day, 2 to 5 for the sessions and
/// 6 to 8 for the projects. Edge ids are 1 to 4 for the day's sessions and 5
/// to 11 for the project links, in the order written.
const WORK_DAY: &str = "\
model.define Day dayId date:string:required
model.define WorkSession sessionId label:string:required
model.define Project projectId name:string:required
link.define DAY_HAS_SESSION Day WorkSession dayHasSessionId
link.define SESSION_WORKED_ON_PROJECT WorkSession Project workedOnId minutes:int:required
node.create Day date=2026-10-09
node.create WorkSession label=s106
node.create WorkSession label=s125
node.create WorkSession label=s128
node.create WorkSession label=s136
node.create Project name=grm-rs
node.create Project name=time-rebuilder
node.create Project name=sygnal
edge.create DAY_HAS_SESSION from=1 to=2
edge.create DAY_HAS_SESSION from=1 to=3
edge.create DAY_HAS_SESSION from=1 to=4
edge.create DAY_HAS_SESSION from=1 to=5
edge.create SESSION_WORKED_ON_PROJECT from=2 to=6 minutes=175
edge.create SESSION_WORKED_ON_PROJECT from=3 to=6 minutes=20
edge.create SESSION_WORKED_ON_PROJECT from=4 to=6 minutes=45
edge.create SESSION_WORKED_ON_PROJECT from=4 to=7 minutes=30
edge.create SESSION_WORKED_ON_PROJECT from=4 to=8 minutes=15
edge.create SESSION_WORKED_ON_PROJECT from=5 to=7 minutes=60
edge.create SESSION_WORKED_ON_PROJECT from=5 to=8 minutes=10
";

const ONE_HOP: &str = "node.find WorkSession via=out:SESSION_WORKED_ON_PROJECT:Project";
const TWO_HOPS: &str =
    "node.find Day via=out:DAY_HAS_SESSION:WorkSession via=out:SESSION_WORKED_ON_PROJECT:Project";

/// Run `setup` and then `query` in a fresh local CLI session, and return only
/// what the query printed.
async fn output_after(setup: &str, query: &str) -> String {
    let input = Cursor::new(format!("{setup}{query}\nsession.exit\n"));
    let mut session = CliSession::new(input, Vec::new());
    session.run().await.unwrap();
    let (_, _, output) = session.into_parts();
    let output = String::from_utf8(output).unwrap();

    let mut replies = output.split(PROMPT).collect::<Vec<_>>();
    assert_eq!(replies.pop(), Some(""), "session should end at a prompt");
    replies
        .pop()
        .expect("query should have printed a reply")
        .to_string()
}

async fn query_output(query: &str) -> String {
    output_after(WORK_DAY, query).await
}

/// The first column (the model id) of each data row of the `format=table`
/// reply to `query` after `setup`, in the order printed.
async fn ids_after(setup: &str, query: &str) -> Vec<i64> {
    let text = output_after(setup, &format!("{query} format=table")).await;
    text.lines()
        .filter(|line| line.starts_with('|'))
        .skip(1)
        .map(|line| {
            line.trim_matches('|')
                .split('|')
                .next()
                .unwrap()
                .trim()
                .parse()
                .unwrap_or_else(|_| panic!("no id in row '{line}' of:\n{text}"))
        })
        .collect()
}

async fn ids(query: &str) -> Vec<i64> {
    ids_after(WORK_DAY, query).await
}

/// The `Result rows:` count of a `session.profile` reply.
fn profiled_rows(reply: &str) -> usize {
    reply
        .lines()
        .find_map(|line| line.strip_prefix("Result rows: "))
        .unwrap_or_else(|| panic!("no row count in profile:\n{reply}"))
        .trim()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn one_hop_end_filter_returns_every_root_with_a_matching_path() {
    // Sessions 4 and 5 reach sygnal, but not on their first link.
    let query = format!("{ONE_HOP} end.name=sygnal");
    assert_eq!(ids(&format!("{query} return=root")).await, [4, 5]);
    assert_eq!(ids(&format!("{query} return=end")).await, [8]);
    assert_eq!(ids(&format!("{query} return=edge")).await, [9, 11]);
}

#[tokio::test]
async fn one_hop_edge_filter_returns_every_root_and_end_with_a_matching_link() {
    // The short links are the third of session 4 and the second of session 5.
    let short = format!("{ONE_HOP} edge.minutes<=15");
    assert_eq!(ids(&format!("{short} return=root")).await, [4, 5]);
    assert_eq!(ids(&format!("{short} return=end")).await, [8]);
    assert_eq!(ids(&format!("{short} return=edge")).await, [9, 11]);

    // time-rebuilder is first reached by a 30 minute link, then by a 60 one.
    let long = format!("{ONE_HOP} edge.minutes>=60");
    assert_eq!(ids(&format!("{long} return=root")).await, [2, 5]);
    assert_eq!(ids(&format!("{long} return=end")).await, [6, 7]);
    assert_eq!(ids(&format!("{long} return=edge")).await, [5, 10]);
}

#[tokio::test]
async fn two_hop_end_filter_returns_the_root_of_a_matching_path() {
    let query = format!("{TWO_HOPS} end.name=sygnal");
    assert_eq!(ids(&format!("{query} return=root")).await, [1]);
    assert_eq!(ids(&format!("{query} return=end")).await, [8]);
    assert_eq!(ids(&format!("{query} return=edge")).await, [9, 11]);
}

#[tokio::test]
async fn two_hop_edge_filter_applies_to_the_last_link_of_each_path() {
    let short = format!("{TWO_HOPS} edge.minutes<=15");
    assert_eq!(ids(&format!("{short} return=root")).await, [1]);
    assert_eq!(ids(&format!("{short} return=end")).await, [8]);
    assert_eq!(ids(&format!("{short} return=edge")).await, [9, 11]);

    let long = format!("{TWO_HOPS} edge.minutes>=60");
    assert_eq!(ids(&format!("{long} return=root")).await, [1]);
    assert_eq!(ids(&format!("{long} return=end")).await, [6, 7]);
    assert_eq!(ids(&format!("{long} return=edge")).await, [5, 10]);
}

#[tokio::test]
async fn end_and_edge_filters_must_hold_on_the_same_path() {
    // Session 4 reaches time-rebuilder (30 minutes) and has a 45 minute link
    // to another project. Only session 5 has one path that meets both filters.
    let query = format!("{ONE_HOP} end.name=time-rebuilder edge.minutes>=45");
    assert_eq!(ids(&format!("{query} return=root")).await, [5]);
    assert_eq!(ids(&format!("{query} return=end")).await, [7]);
    assert_eq!(ids(&format!("{query} return=edge")).await, [10]);

    let none = format!("{ONE_HOP} end.name=sygnal edge.minutes>=45");
    assert_eq!(ids(&format!("{none} return=root")).await, Vec::<i64>::new());
    assert_eq!(ids(&format!("{none} return=end")).await, Vec::<i64>::new());
    assert_eq!(ids(&format!("{none} return=edge")).await, Vec::<i64>::new());
}

#[tokio::test]
async fn an_entity_with_several_matching_paths_is_returned_once() {
    // Session 4 has three links of 45 minutes or less; sygnal is reached by
    // two sessions.
    assert_eq!(
        ids(&format!("{ONE_HOP} edge.minutes<=45 return=root")).await,
        [3, 4, 5]
    );
    assert_eq!(
        ids(&format!("{ONE_HOP} edge.minutes<=45 return=end")).await,
        [6, 7, 8]
    );
    assert_eq!(
        ids(&format!("{TWO_HOPS} edge.minutes<=45 return=end")).await,
        [6, 7, 8]
    );
}

#[tokio::test]
async fn limit_and_offset_count_filtered_roots() {
    let query = format!("{ONE_HOP} end.name=sygnal return=root");
    assert_eq!(ids(&format!("{query} limit=1")).await, [4]);
    assert_eq!(ids(&format!("{query} offset=1")).await, [5]);
    assert_eq!(ids(&format!("{query} offset=1 limit=1")).await, [5]);
    assert_eq!(ids(&format!("{query} offset=2")).await, Vec::<i64>::new());

    let two_hops = format!("{TWO_HOPS} end.name=sygnal return=root");
    assert_eq!(ids(&format!("{two_hops} limit=1")).await, [1]);
    assert_eq!(
        ids(&format!("{two_hops} offset=1")).await,
        Vec::<i64>::new()
    );
}

#[tokio::test]
async fn order_and_paging_apply_after_filtering() {
    // Sessions 3, 4 and 5 have a link of 45 minutes or less. Session 5's is
    // its second link.
    let roots = format!("{ONE_HOP} edge.minutes<=45 return=root order=label:desc");
    assert_eq!(ids(&roots).await, [5, 4, 3]);
    assert_eq!(ids(&format!("{roots} limit=1")).await, [5]);
    assert_eq!(ids(&format!("{roots} offset=1 limit=1")).await, [4]);
    assert_eq!(ids(&format!("{roots} offset=2 limit=5")).await, [3]);

    let ends = format!("{ONE_HOP} edge.minutes>=60 return=end order=name:desc");
    assert_eq!(ids(&ends).await, [7, 6]);
    assert_eq!(ids(&format!("{ends} limit=1")).await, [7]);
    assert_eq!(ids(&format!("{ends} offset=1 limit=1")).await, [6]);

    let edges = format!("{ONE_HOP} end.name=sygnal return=edge order=minutes:asc");
    assert_eq!(ids(&edges).await, [11, 9]);
    assert_eq!(ids(&format!("{edges} offset=1 limit=1")).await, [9]);
}

#[tokio::test]
async fn default_output_and_graph_output_agree_with_the_table() {
    let query = format!("{ONE_HOP} end.name=sygnal return=root");

    let plain = query_output(&query).await;
    assert!(
        plain.starts_with("2 nodes matched model 'WorkSession'."),
        "{plain}"
    );
    assert!(plain.contains("sessionId=4"), "{plain}");
    assert!(plain.contains("sessionId=5"), "{plain}");

    // Graph output already filtered per path; it draws the same two roots.
    let graph = query_output(&format!("{query} format=graph")).await;
    assert!(graph.starts_with("graph: 3 nodes, 2 links"), "{graph}");
}

#[tokio::test]
async fn unfiltered_traversals_still_return_each_entity_once_in_first_seen_order() {
    assert_eq!(ids(&format!("{ONE_HOP} return=root")).await, [2, 3, 4, 5]);
    assert_eq!(ids(&format!("{ONE_HOP} return=end")).await, [6, 7, 8]);
    assert_eq!(
        ids(&format!("{ONE_HOP} return=edge")).await,
        [5, 6, 7, 8, 9, 10, 11]
    );
    assert_eq!(ids(&format!("{TWO_HOPS} return=root")).await, [1]);
    assert_eq!(ids(&format!("{TWO_HOPS} return=end")).await, [6, 7, 8]);
    assert_eq!(
        ids(&format!("{TWO_HOPS} return=end offset=1 limit=1")).await,
        [7]
    );
}

#[tokio::test]
async fn parallel_links_between_one_pair_are_filtered_one_by_one() {
    // Two links from `a` to `b`. The first one found is the one that fails.
    let setup = "\
model.define A aId name:string:required
model.define B bId name:string:required
link.define L A B lId w:int:required
node.create A name=a
node.create B name=b
edge.create L from=1 to=2 w=1
edge.create L from=1 to=2 w=2
";
    let query = "node.find A via=out:L:B edge.w>=2";
    assert_eq!(ids_after(setup, &format!("{query} return=root")).await, [1]);
    assert_eq!(ids_after(setup, &format!("{query} return=end")).await, [2]);
    assert_eq!(ids_after(setup, &format!("{query} return=edge")).await, [2]);
}

#[tokio::test]
async fn a_link_crossed_from_both_ends_matches_when_either_end_does() {
    // With `via=both` on a same-model link, the one link is a path from alice
    // to bob and a path from bob to alice. An end filter matches one of them.
    let setup = "\
model.define Person personId name:string:required
link.define KNOWS Person Person knowsId
node.create Person name=alice
node.create Person name=bob
edge.create KNOWS from=1 to=2
";
    let query = "node.find Person via=both:KNOWS:Person";
    for (name, root, end) in [("alice", 2, 1), ("bob", 1, 2)] {
        let filtered = format!("{query} end.name={name}");
        assert_eq!(
            ids_after(setup, &format!("{filtered} return=edge")).await,
            [1]
        );
        assert_eq!(
            ids_after(setup, &format!("{filtered} return=root")).await,
            [root]
        );
        assert_eq!(
            ids_after(setup, &format!("{filtered} return=end")).await,
            [end]
        );
    }
    assert_eq!(
        ids_after(setup, &format!("{query} end.name=carol return=edge")).await,
        Vec::<i64>::new()
    );
}

#[tokio::test]
async fn profile_reports_the_filtered_row_count() {
    let roots = format!("session.profile {ONE_HOP} end.name=sygnal return=root");
    assert_eq!(profiled_rows(&query_output(&roots).await), 2);

    let ends = format!("session.profile {ONE_HOP} edge.minutes>=60 return=end");
    assert_eq!(profiled_rows(&query_output(&ends).await), 2);

    let two_hops = format!("session.profile {TWO_HOPS} end.name=sygnal return=root");
    assert_eq!(profiled_rows(&query_output(&two_hops).await), 1);
}

// ---- Structured requests, the entry point the service, MCP and Python use ----

fn field(name: &str, value_type: FieldValueType) -> FieldSpec {
    FieldSpec {
        name: name.into(),
        value_type,
        required: true,
    }
}

fn predicate(field: &str, op: PredicateOp, value: Value) -> PropertyPredicate {
    PropertyPredicate {
        field: field.into(),
        op,
        value,
    }
}

/// Two sessions and two projects. Session `a` links to grm-rs (45 minutes)
/// and then sygnal (15); session `b` links to grm-rs (60). Returns the node
/// ids `[a, b, grm_rs, sygnal]`.
async fn small_session() -> (SessionState, [i64; 4]) {
    let mut session = SessionState::new();
    session
        .define_node(DefineNodeRequest {
            name: "WorkSession".into(),
            id_field: "sessionId".into(),
            fields: vec![field("label", FieldValueType::String)],
        })
        .unwrap();
    session
        .define_node(DefineNodeRequest {
            name: "Project".into(),
            id_field: "projectId".into(),
            fields: vec![field("name", FieldValueType::String)],
        })
        .unwrap();
    session
        .define_edge(DefineEdgeRequest {
            name: "WORKED_ON".into(),
            from_model: "WorkSession".into(),
            to_model: "Project".into(),
            id_field: "workedOnId".into(),
            fields: vec![field("minutes", FieldValueType::Int)],
        })
        .unwrap();

    let mut node_ids = [0; 4];
    for (slot, (model, key, value)) in [
        ("WorkSession", "label", "a"),
        ("WorkSession", "label", "b"),
        ("Project", "name", "grm-rs"),
        ("Project", "name", "sygnal"),
    ]
    .into_iter()
    .enumerate()
    {
        node_ids[slot] = session
            .node_create(NodeCreateRequest {
                model: model.into(),
                props: [(key.to_string(), json!(value))].into_iter().collect(),
            })
            .await
            .unwrap()
            .id;
    }
    let [a, b, grm_rs, sygnal] = node_ids;
    for (from, to, minutes) in [(a, grm_rs, 45), (a, sygnal, 15), (b, grm_rs, 60)] {
        session
            .edge_create(EdgeCreateRequest {
                model: "WORKED_ON".into(),
                from,
                to,
                props: [("minutes".to_string(), json!(minutes))]
                    .into_iter()
                    .collect(),
            })
            .await
            .unwrap();
    }
    (session, node_ids)
}

fn worked_on(return_mode: TraversalReturn) -> NodeFindRequest {
    NodeFindRequest {
        model: "WorkSession".into(),
        traversals: vec![TraversalStepRequest {
            direction: TraversalDirection::Out,
            edge_model: Some("WORKED_ON".into()),
            end_model: "Project".into(),
        }],
        return_mode: Some(return_mode),
        ..Default::default()
    }
}

async fn found_node_ids(session: &SessionState, request: NodeFindRequest) -> Vec<i64> {
    match session.node_find(request).await.unwrap() {
        SessionFindResult::Nodes(nodes) => nodes.into_iter().map(|node| node.id).collect(),
        SessionFindResult::Edges(_) => panic!("expected nodes"),
    }
}

#[tokio::test]
async fn structured_node_find_filters_paths_before_picking_returned_entities() {
    let (session, [a, b, grm_rs, sygnal]) = small_session().await;

    // `a` reaches sygnal on its second link.
    let mut root_by_end = worked_on(TraversalReturn::Root);
    root_by_end.end_predicates = vec![predicate("name", PredicateOp::Eq, json!("sygnal"))];
    assert_eq!(found_node_ids(&session, root_by_end).await, [a]);

    // grm-rs is first reached by the 45 minute link, then by the 60 one.
    let mut end_by_edge = worked_on(TraversalReturn::End);
    end_by_edge.edge_predicates = vec![predicate("minutes", PredicateOp::Ge, json!(60))];
    assert_eq!(found_node_ids(&session, end_by_edge).await, [grm_rs]);

    let mut root_by_edge = worked_on(TraversalReturn::Root);
    root_by_edge.edge_predicates = vec![predicate("minutes", PredicateOp::Le, json!(15))];
    assert_eq!(found_node_ids(&session, root_by_edge).await, [a]);

    let mut edge_by_end = worked_on(TraversalReturn::Edge);
    edge_by_end.end_predicates = vec![predicate("name", PredicateOp::Eq, json!("sygnal"))];
    match session.node_find(edge_by_end).await.unwrap() {
        SessionFindResult::Edges(edges) => {
            assert_eq!(edges.len(), 1);
            assert_eq!((edges[0].from, edges[0].to), (a, sygnal));
        }
        SessionFindResult::Nodes(_) => panic!("expected edges"),
    }

    // Paging counts the roots that passed the filter.
    let mut paged = worked_on(TraversalReturn::Root);
    paged.edge_predicates = vec![predicate("minutes", PredicateOp::Ge, json!(45))];
    paged.order = vec![OrderSpec {
        field: "label".into(),
        direction: OrderDirection::Desc,
    }];
    assert_eq!(found_node_ids(&session, paged.clone()).await, [b, a]);
    paged.offset = Some(1);
    paged.limit = Some(1);
    assert_eq!(found_node_ids(&session, paged).await, [a]);
}
