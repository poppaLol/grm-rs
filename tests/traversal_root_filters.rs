//! Filters on the starting model of a traversing `node.find` (issue #199).
//!
//! A root filter selects the same starting nodes whether or not the query has
//! a `via=`. Every test here runs a filter as a flat find and again with a
//! traversal, for each value kind and each comparison.

use std::io::Cursor;

use grm_rs::{
    CliSession, DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType,
    NodeCreateRequest, NodeFindRequest, PredicateOp, PropertyPredicate, SessionFindResult,
    SessionState, TraversalDirection, TraversalReturn, TraversalStepRequest,
};
use serde_json::{Value, json};

const PROMPT: &str = "grm(session)> ";

/// Three events, low, mid and high in every field, with ids 1 to 3. Targets
/// `t1` to `t3` have ids 4 to 6 and the two `U` nodes ids 7 and 8.
///
/// `HAS` links (ids 1 to 5): event 1 to t1 and t2, event 2 to t2, event 3 to
/// t2 and t3. So t2 is first reached from event 1. `NEXT` links (ids 6 to 8):
/// t1 and t2 to node 7, t3 to node 8.
///
/// The float, decimal and duration values are chosen so that comparing them
/// as text gives the wrong order (`10.5` sorts before `2.5`). The mid
/// datetime is written with an offset.
const EVENTS: &str = "\
model.define Ev evId label:string:required n:int:required f:float:required ok:bool:required \
raw:bytes:required amt:decimal:required day:date:required at:datetime:required \
dur:duration:required uid:uuid:required note:string:optional
model.define T tId name:string:required rank:int:required
model.define U uId name:string:required
link.define HAS Ev T hasId
link.define NEXT T U nextId
node.create Ev label=apple n=1 f=1.5 ok=false raw=AQ== amt=1.5 day=2026-01-10 \
at=2026-01-10T08:00:00Z dur=PT30S uid=11111111-1111-4111-8111-111111111111 note=first
node.create Ev label=banana n=5 f=2.5 ok=true raw=Ag== amt=2.25 day=2026-06-15 \
at=2026-06-15T12:00:00+02:00 dur=PT60S uid=22222222-2222-4222-8222-222222222222
node.create Ev label=cherry n=9 f=10.5 ok=true raw=Aw== amt=10 day=2026-12-25 \
at=2026-12-25T23:59:59Z dur=PT600S uid=33333333-3333-4333-8333-333333333333 note=third
node.create T name=t1 rank=1
node.create T name=t2 rank=2
node.create T name=t3 rank=3
node.create U name=u1
node.create U name=u2
edge.create HAS from=1 to=4
edge.create HAS from=1 to=5
edge.create HAS from=2 to=5
edge.create HAS from=3 to=5
edge.create HAS from=3 to=6
edge.create NEXT from=4 to=7
edge.create NEXT from=5 to=7
edge.create NEXT from=6 to=8
";

const ONE_HOP: &str = "via=out:HAS:T";
const TWO_HOPS: &str = "via=out:HAS:T via=out:NEXT:U";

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
    ids_after(EVENTS, query).await
}

/// Check `filter` on `Ev` as a flat find against `expected`, then check that
/// the same filter with a one-hop and a two-hop traversal and `return=root`
/// selects the same events. Every event has a link, so the lists are equal.
async fn assert_same_roots(filter: &str, expected: &[i64]) {
    let flat = ids(&format!("node.find Ev {filter}")).await;
    assert_eq!(flat, expected, "flat find Ev {filter}");
    for via in [ONE_HOP, TWO_HOPS] {
        let traversed = ids(&format!("node.find Ev {filter} {via} return=root")).await;
        assert_eq!(traversed, flat, "node.find Ev {filter} {via} return=root");
    }
}

/// The six comparisons of `field` against the mid event's value, written as
/// `pivot`. Expected ids assume low < mid < high.
async fn assert_ordered_kind(field: &str, pivot: &str) {
    assert_same_roots(&format!("{field}={pivot}"), &[2]).await;
    assert_same_roots(&format!("{field}!={pivot}"), &[1, 3]).await;
    assert_same_roots(&format!("{field}>{pivot}"), &[3]).await;
    assert_same_roots(&format!("{field}>={pivot}"), &[2, 3]).await;
    assert_same_roots(&format!("{field}<{pivot}"), &[1]).await;
    assert_same_roots(&format!("{field}<={pivot}"), &[1, 2]).await;
}

/// `~` only matches string fields. On any other kind the flat find and the
/// traversal must still agree, whatever the flat find answers.
async fn assert_contains_agrees(field: &str, needle: &str) {
    let flat = output_after(
        EVENTS,
        &format!("node.find Ev {field}~{needle} format=table"),
    )
    .await;
    let flat_ids = ids(&format!("node.find Ev {field}~{needle}")).await;
    let traversed = ids(&format!(
        "node.find Ev {field}~{needle} {ONE_HOP} return=root"
    ))
    .await;
    assert_eq!(traversed, flat_ids, "{field}~{needle}; flat reply:\n{flat}");
}

#[tokio::test]
async fn string_root_filters_match_the_flat_find() {
    assert_ordered_kind("label", "banana").await;
    assert_same_roots("label~an", &[2]).await;
    assert_same_roots("label~e", &[1, 3]).await;
    assert_same_roots("label~zzz", &[]).await;
}

#[tokio::test]
async fn int_root_filters_match_the_flat_find() {
    assert_ordered_kind("n", "5").await;
    assert_contains_agrees("n", "5").await;
}

#[tokio::test]
async fn float_root_filters_match_the_flat_find() {
    assert_ordered_kind("f", "2.5").await;
    // A float literal with no fraction is still a float.
    assert_same_roots("f>2", &[2, 3]).await;
    assert_same_roots("f<=2", &[1]).await;
    assert_contains_agrees("f", "2").await;
}

#[tokio::test]
async fn bool_root_filters_match_the_flat_find() {
    // false < true. Event 1 is false, events 2 and 3 are true.
    assert_same_roots("ok=true", &[2, 3]).await;
    assert_same_roots("ok!=true", &[1]).await;
    assert_same_roots("ok>true", &[]).await;
    assert_same_roots("ok>=true", &[2, 3]).await;
    assert_same_roots("ok<true", &[1]).await;
    assert_same_roots("ok<=true", &[1, 2, 3]).await;
    assert_same_roots("ok>false", &[2, 3]).await;
    assert_contains_agrees("ok", "true").await;
}

#[tokio::test]
async fn bytes_root_filters_match_the_flat_find() {
    assert_ordered_kind("raw", "Ag==").await;
    assert_contains_agrees("raw", "Ag==").await;
}

#[tokio::test]
async fn decimal_root_filters_match_the_flat_find() {
    assert_ordered_kind("amt", "2.25").await;
    // Between the stored values.
    assert_same_roots("amt>=1", &[1, 2, 3]).await;
    assert_same_roots("amt>2", &[2, 3]).await;
    assert_same_roots("amt<9.99", &[1, 2]).await;
    assert_contains_agrees("amt", "2.25").await;
}

#[tokio::test]
async fn date_root_filters_match_the_flat_find() {
    assert_ordered_kind("day", "2026-06-15").await;
    assert_same_roots("day>=2026-01-01", &[1, 2, 3]).await;
    assert_same_roots("day>=2026-07-01 day<2027-01-01", &[3]).await;
    assert_contains_agrees("day", "2026-06-15").await;
}

#[tokio::test]
async fn datetime_root_filters_match_the_flat_find() {
    // The same instant as the mid event, written in UTC.
    assert_ordered_kind("at", "2026-06-15T10:00:00Z").await;
    assert_same_roots("at>=2026-06-15T12:00:00+02:00", &[2, 3]).await;
    assert_same_roots("at<2026-06-15T10:00:01Z", &[1, 2]).await;
    assert_contains_agrees("at", "2026-06-15T10:00:00Z").await;
}

#[tokio::test]
async fn duration_root_filters_match_the_flat_find() {
    assert_ordered_kind("dur", "PT60S").await;
    assert_same_roots("dur>PT59S", &[2, 3]).await;
    assert_same_roots("dur<PT100S", &[1, 2]).await;
    assert_contains_agrees("dur", "PT60S").await;
}

#[tokio::test]
async fn uuid_root_filters_match_the_flat_find() {
    assert_ordered_kind("uid", "22222222-2222-4222-8222-222222222222").await;
    assert_contains_agrees("uid", "22222222-2222-4222-8222-222222222222").await;
}

#[tokio::test]
async fn an_unset_optional_field_fails_every_root_filter() {
    // Event 2 has no `note`.
    assert_same_roots("note=first", &[1]).await;
    assert_same_roots("note!=first", &[3]).await;
    assert_same_roots("note>=a", &[1, 3]).await;
    assert_same_roots("note<g", &[1]).await;
    assert_same_roots("note~ir", &[1, 3]).await;
}

#[tokio::test]
async fn int_range_filters_keep_full_precision() {
    // These two ints are the same number once converted to a float.
    let setup = "\
model.define Big bigId n:int:required
model.define T tId name:string:required
link.define HAS Big T hasId
node.create Big n=9007199254740992
node.create Big n=9007199254740993
node.create T name=t
edge.create HAS from=1 to=3
edge.create HAS from=2 to=3
";
    for (filter, expected) in [
        ("n>9007199254740992", vec![2]),
        ("n>=9007199254740993", vec![2]),
        ("n<9007199254740993", vec![1]),
        ("n<=9007199254740992", vec![1]),
    ] {
        let flat = ids_after(setup, &format!("node.find Big {filter}")).await;
        assert_eq!(flat, expected, "flat find Big {filter}");
        let traversed = ids_after(
            setup,
            &format!("node.find Big {filter} via=out:HAS:T return=root"),
        )
        .await;
        assert_eq!(traversed, flat, "node.find Big {filter} via return=root");
    }
}

#[tokio::test]
async fn a_root_range_filter_decides_which_ends_and_edges_are_returned() {
    // Only event 3 is after June. It reaches t2 and t3, and t2 is first
    // reached from event 1.
    for filter in ["day>2026-06-15", "n>5", "f>2.5", "label>banana"] {
        let query = format!("node.find Ev {filter} {ONE_HOP}");
        assert_eq!(ids(&format!("{query} return=root")).await, [3], "{query}");
        assert_eq!(ids(&format!("{query} return=end")).await, [5, 6], "{query}");
        assert_eq!(
            ids(&format!("{query} return=edge")).await,
            [4, 5],
            "{query}"
        );
    }

    // Events 1 and 2: t1 and t2 by the first three links.
    let early = format!("node.find Ev at<=2026-06-15T10:00:00Z {ONE_HOP}");
    assert_eq!(ids(&format!("{early} return=root")).await, [1, 2]);
    assert_eq!(ids(&format!("{early} return=end")).await, [4, 5]);
    assert_eq!(ids(&format!("{early} return=edge")).await, [1, 2, 3]);

    // Event 2 alone reaches t2 by link 3, not by link 2 from event 1.
    let middle = format!("node.find Ev amt>2 amt<10 {ONE_HOP}");
    assert_eq!(ids(&format!("{middle} return=root")).await, [2]);
    assert_eq!(ids(&format!("{middle} return=end")).await, [5]);
    assert_eq!(ids(&format!("{middle} return=edge")).await, [3]);
}

#[tokio::test]
async fn a_root_range_filter_applies_across_two_hops() {
    for filter in ["day>2026-06-15", "n>5", "dur>PT60S"] {
        let query = format!("node.find Ev {filter} {TWO_HOPS}");
        assert_eq!(ids(&format!("{query} return=root")).await, [3], "{query}");
        // Event 3 reaches u1 through t2 and u2 through t3. u1 is first
        // reached from event 1.
        assert_eq!(ids(&format!("{query} return=end")).await, [7, 8], "{query}");
        assert_eq!(
            ids(&format!("{query} return=edge")).await,
            [7, 8],
            "{query}"
        );
    }

    let early = format!("node.find Ev day<2026-06-15 {TWO_HOPS}");
    assert_eq!(ids(&format!("{early} return=root")).await, [1]);
    assert_eq!(ids(&format!("{early} return=end")).await, [7]);
    assert_eq!(ids(&format!("{early} return=edge")).await, [6, 7]);
}

#[tokio::test]
async fn root_and_end_filters_must_hold_on_the_same_path() {
    let query = format!("node.find Ev day>=2026-06-15 {ONE_HOP} end.name=t2");
    assert_eq!(ids(&format!("{query} return=root")).await, [2, 3]);
    assert_eq!(ids(&format!("{query} return=end")).await, [5]);
    assert_eq!(ids(&format!("{query} return=edge")).await, [3, 4]);

    let query = format!("node.find Ev day<2026-06-15 {ONE_HOP} end.rank>=2");
    assert_eq!(ids(&format!("{query} return=root")).await, [1]);
    assert_eq!(ids(&format!("{query} return=end")).await, [5]);
    assert_eq!(ids(&format!("{query} return=edge")).await, [2]);

    // Event 2 does not reach t3, and event 3 is not before December.
    let none = format!("node.find Ev day<2026-12-01 {ONE_HOP} end.name=t3");
    assert_eq!(ids(&format!("{none} return=root")).await, Vec::<i64>::new());
    assert_eq!(ids(&format!("{none} return=end")).await, Vec::<i64>::new());
    assert_eq!(ids(&format!("{none} return=edge")).await, Vec::<i64>::new());
}

#[tokio::test]
async fn equality_and_range_root_filters_combine() {
    assert_same_roots("ok=true day>2026-06-15", &[3]).await;
    assert_same_roots("ok=true day<=2026-06-15", &[2]).await;
    assert_same_roots("label=apple n>=1", &[1]).await;
    assert_same_roots("label=apple n>1", &[]).await;

    let query = format!("node.find Ev ok=true day>2026-06-15 {ONE_HOP}");
    assert_eq!(ids(&format!("{query} return=end")).await, [5, 6]);
    assert_eq!(ids(&format!("{query} return=edge")).await, [4, 5]);
}

#[tokio::test]
async fn order_and_paging_apply_after_a_root_range_filter() {
    let roots = format!("node.find Ev day>=2026-06-15 {ONE_HOP} return=root order=label:desc");
    assert_eq!(ids(&roots).await, [3, 2]);
    assert_eq!(ids(&format!("{roots} limit=1")).await, [3]);
    assert_eq!(ids(&format!("{roots} offset=1 limit=1")).await, [2]);

    let ends = format!("node.find Ev day>2026-06-15 {ONE_HOP} return=end order=name:desc");
    assert_eq!(ids(&ends).await, [6, 5]);
    assert_eq!(ids(&format!("{ends} offset=1")).await, [5]);
}

#[tokio::test]
async fn graph_output_and_profile_agree_with_a_root_range_filter() {
    let query = format!("node.find Ev day>2026-06-15 {ONE_HOP}");

    // Event 3 and its two targets.
    let graph = output_after(EVENTS, &format!("{query} format=graph")).await;
    assert!(graph.starts_with("graph: 3 nodes, 2 links"), "{graph}");

    for (return_mode, rows) in [("root", 1), ("end", 2), ("edge", 2)] {
        let reply = output_after(
            EVENTS,
            &format!("session.profile {query} return={return_mode}"),
        )
        .await;
        let profiled = reply
            .lines()
            .find_map(|line| line.strip_prefix("Result rows: "))
            .unwrap_or_else(|| panic!("no row count in profile:\n{reply}"))
            .trim()
            .parse::<usize>()
            .unwrap();
        assert_eq!(profiled, rows, "return={return_mode}:\n{reply}");
    }
}

// ---- Structured requests, the entry point the service, MCP and Python use ----

fn tagged(kind: &str, value: &str) -> Value {
    json!({ "$grm_type": kind, "value": value })
}

/// Three events (low, mid, high) and two targets. Event 1 links to both
/// targets, event 2 to the first, event 3 to the second. Returns the ids
/// `[e1, e2, e3, t1, t2]`.
async fn typed_session() -> (SessionState, [i64; 5]) {
    let field = |name: &str, value_type| FieldSpec {
        name: name.into(),
        value_type,
        required: true,
    };
    let mut session = SessionState::new();
    session
        .define_node(DefineNodeRequest {
            name: "Ev".into(),
            id_field: "evId".into(),
            fields: vec![
                field("label", FieldValueType::String),
                field("n", FieldValueType::Int),
                field("f", FieldValueType::Float),
                field("ok", FieldValueType::Bool),
                field("raw", FieldValueType::Bytes),
                field("amt", FieldValueType::Decimal),
                field("day", FieldValueType::Date),
                field("at", FieldValueType::DateTime),
                field("dur", FieldValueType::Duration),
                field("uid", FieldValueType::Uuid),
            ],
        })
        .unwrap();
    session
        .define_node(DefineNodeRequest {
            name: "T".into(),
            id_field: "tId".into(),
            fields: vec![field("name", FieldValueType::String)],
        })
        .unwrap();
    session
        .define_edge(DefineEdgeRequest {
            name: "HAS".into(),
            from_model: "Ev".into(),
            to_model: "T".into(),
            id_field: "hasId".into(),
            fields: vec![],
        })
        .unwrap();

    let events = [
        json!({
            "label": "apple", "n": 1, "f": 1.5, "ok": false,
            "raw": tagged("bytes", "AQ=="),
            "amt": tagged("decimal", "1.5"),
            "day": tagged("date", "2026-01-10"),
            "at": tagged("datetime", "2026-01-10T08:00:00Z"),
            "dur": tagged("duration", "PT30S"),
            "uid": tagged("uuid", "11111111-1111-4111-8111-111111111111"),
        }),
        json!({
            "label": "banana", "n": 5, "f": 2.5, "ok": true,
            "raw": tagged("bytes", "Ag=="),
            "amt": tagged("decimal", "2.25"),
            "day": tagged("date", "2026-06-15"),
            "at": tagged("datetime", "2026-06-15T10:00:00Z"),
            "dur": tagged("duration", "PT60S"),
            "uid": tagged("uuid", "22222222-2222-4222-8222-222222222222"),
        }),
        json!({
            "label": "cherry", "n": 9, "f": 10.5, "ok": true,
            "raw": tagged("bytes", "Aw=="),
            "amt": tagged("decimal", "10"),
            "day": tagged("date", "2026-12-25"),
            "at": tagged("datetime", "2026-12-25T23:59:59Z"),
            "dur": tagged("duration", "PT600S"),
            "uid": tagged("uuid", "33333333-3333-4333-8333-333333333333"),
        }),
    ];
    let mut ids = [0; 5];
    for (slot, props) in events.into_iter().enumerate() {
        ids[slot] = session
            .node_create(NodeCreateRequest {
                model: "Ev".into(),
                props: serde_json::from_value(props).unwrap(),
            })
            .await
            .unwrap()
            .id;
    }
    for (slot, name) in ["t1", "t2"].into_iter().enumerate() {
        ids[3 + slot] = session
            .node_create(NodeCreateRequest {
                model: "T".into(),
                props: [("name".to_string(), json!(name))].into_iter().collect(),
            })
            .await
            .unwrap()
            .id;
    }
    let [e1, e2, e3, t1, t2] = ids;
    for (from, to) in [(e1, t1), (e1, t2), (e2, t1), (e3, t2)] {
        session
            .edge_create(EdgeCreateRequest {
                model: "HAS".into(),
                from,
                to,
                props: Default::default(),
            })
            .await
            .unwrap();
    }
    (session, ids)
}

async fn found_node_ids(session: &SessionState, request: NodeFindRequest) -> Vec<i64> {
    match session.node_find(request).await.unwrap() {
        SessionFindResult::Nodes(nodes) => nodes.into_iter().map(|node| node.id).collect(),
        SessionFindResult::Edges(_) => panic!("expected nodes"),
    }
}

fn has_target() -> Vec<TraversalStepRequest> {
    vec![TraversalStepRequest {
        direction: TraversalDirection::Out,
        edge_model: Some("HAS".into()),
        end_model: "T".into(),
    }]
}

#[tokio::test]
async fn structured_node_find_applies_typed_root_filters_with_a_traversal() {
    let (session, [e1, e2, e3, t1, t2]) = typed_session().await;

    // The mid event's value of every field, as the typed JSON a structured
    // caller sends.
    let pivots = [
        ("label", json!("banana")),
        ("n", json!(5)),
        ("f", json!(2.5)),
        ("raw", tagged("bytes", "Ag==")),
        ("amt", tagged("decimal", "2.25")),
        ("day", tagged("date", "2026-06-15")),
        ("at", tagged("datetime", "2026-06-15T10:00:00Z")),
        ("dur", tagged("duration", "PT60S")),
        (
            "uid",
            tagged("uuid", "22222222-2222-4222-8222-222222222222"),
        ),
    ];
    let cases = [
        (PredicateOp::Eq, vec![e2]),
        (PredicateOp::Ne, vec![e1, e3]),
        (PredicateOp::Gt, vec![e3]),
        (PredicateOp::Ge, vec![e2, e3]),
        (PredicateOp::Lt, vec![e1]),
        (PredicateOp::Le, vec![e1, e2]),
    ];
    for (field, pivot) in &pivots {
        for (op, expected) in &cases {
            let flat = NodeFindRequest {
                model: "Ev".into(),
                predicates: vec![PropertyPredicate {
                    field: (*field).into(),
                    op: *op,
                    value: pivot.clone(),
                }],
                ..Default::default()
            };
            let mut traversed = flat.clone();
            traversed.traversals = has_target();
            traversed.return_mode = Some(TraversalReturn::Root);

            let flat_ids = found_node_ids(&session, flat).await;
            assert_eq!(&flat_ids, expected, "flat {field} {op:?}");
            assert_eq!(
                found_node_ids(&session, traversed).await,
                flat_ids,
                "traversed {field} {op:?}"
            );
        }
    }

    // Bool: event 1 is false, the others true.
    for (op, expected) in [(PredicateOp::Ge, vec![e2, e3]), (PredicateOp::Lt, vec![e1])] {
        let flat = NodeFindRequest {
            model: "Ev".into(),
            predicates: vec![PropertyPredicate {
                field: "ok".into(),
                op,
                value: json!(true),
            }],
            ..Default::default()
        };
        let mut traversed = flat.clone();
        traversed.traversals = has_target();
        traversed.return_mode = Some(TraversalReturn::Root);
        let flat_ids = found_node_ids(&session, flat).await;
        assert_eq!(flat_ids, expected, "flat ok {op:?}");
        assert_eq!(found_node_ids(&session, traversed).await, flat_ids);
    }

    // Only event 3 is after June. It reaches t2, which is first reached from
    // event 1.
    let late = |return_mode| NodeFindRequest {
        model: "Ev".into(),
        predicates: vec![PropertyPredicate {
            field: "day".into(),
            op: PredicateOp::Gt,
            value: tagged("date", "2026-06-15"),
        }],
        traversals: has_target(),
        return_mode: Some(return_mode),
        ..Default::default()
    };
    assert_eq!(
        found_node_ids(&session, late(TraversalReturn::End)).await,
        [t2]
    );
    match session
        .node_find(late(TraversalReturn::Edge))
        .await
        .unwrap()
    {
        SessionFindResult::Edges(edges) => {
            assert_eq!(edges.len(), 1);
            assert_eq!((edges[0].from, edges[0].to), (e3, t2));
        }
        SessionFindResult::Nodes(_) => panic!("expected edges"),
    }

    // Event 2 is the only one from June on that reaches t1.
    let mut both = late(TraversalReturn::Root);
    both.predicates[0].op = PredicateOp::Ge;
    both.end_predicates = vec![PropertyPredicate {
        field: "name".into(),
        op: PredicateOp::Eq,
        value: json!("t1"),
    }];
    assert_eq!(found_node_ids(&session, both.clone()).await, [e2]);
    both.return_mode = Some(TraversalReturn::End);
    assert_eq!(found_node_ids(&session, both).await, [t1]);
}
