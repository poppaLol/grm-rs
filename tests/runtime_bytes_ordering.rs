//! Range filters and `order` on a `bytes` field follow the bytes: unsigned,
//! byte by byte, with a prefix before anything longer. The stored form is
//! base64 text, whose text order is different (0xfb is `+w==` and 0xff is
//! `/w==`, both before `AQ==`, which is 0x01), so every check here would fail
//! on a text comparison.

use std::collections::BTreeMap;

use grm_rs::{
    DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, EdgeFindRequest, FieldSpec,
    FieldValueType, NodeCreateRequest, NodeFindRequest, OrderDirection, OrderSpec, PredicateOp,
    PrimitiveKind, PropertyPredicate, SessionFindResult, SessionState, TraversalDirection,
    TraversalReturn, TraversalStepRequest, parse_typed_value,
};
use serde_json::{Value, json};

/// The rows, in byte order: key, bytes, canonical base64.
const ROWS: [(&str, &[u8], &str); 6] = [
    ("empty", &[], ""),
    ("01", &[0x01], "AQ=="),
    ("0100", &[0x01, 0x00], "AQA="),
    ("03", &[0x03], "Aw=="),
    ("fb", &[0xfb], "+w=="),
    ("ff", &[0xff], "/w=="),
];

/// Filter values: bytes and canonical base64. 0x02 is not a stored value.
const THRESHOLDS: [(&[u8], &str); 5] = [
    (&[], ""),
    (&[0x01], "AQ=="),
    (&[0x02], "Ag=="),
    (&[0xfb], "+w=="),
    (&[0xff], "/w=="),
];

const RANGE_OPS: [PredicateOp; 4] = [
    PredicateOp::Gt,
    PredicateOp::Ge,
    PredicateOp::Lt,
    PredicateOp::Le,
];

fn field(name: &str, value_type: FieldValueType) -> FieldSpec {
    FieldSpec {
        name: name.into(),
        value_type,
        required: true,
    }
}

fn raw(base64: &str) -> Value {
    parse_typed_value(PrimitiveKind::Bytes, base64).unwrap()
}

fn raw_predicate(op: PredicateOp, base64: &str) -> PropertyPredicate {
    PropertyPredicate {
        field: "raw".into(),
        op,
        value: raw(base64),
    }
}

fn order_by_raw(direction: OrderDirection) -> Vec<OrderSpec> {
    vec![OrderSpec {
        field: "raw".into(),
        direction,
    }]
}

fn holds(op: PredicateOp, stored: &[u8], threshold: &[u8]) -> bool {
    match op {
        PredicateOp::Gt => stored > threshold,
        PredicateOp::Ge => stored >= threshold,
        PredicateOp::Lt => stored < threshold,
        PredicateOp::Le => stored <= threshold,
        _ => unreachable!("only range operators are checked"),
    }
}

/// The keys of the rows whose bytes satisfy `op threshold`, in byte order.
fn keys_where(op: PredicateOp, threshold: &[u8]) -> Vec<String> {
    ROWS.iter()
        .filter(|(_, bytes, _)| holds(op, bytes, threshold))
        .map(|(key, _, _)| key.to_string())
        .collect()
}

fn via_next() -> Vec<TraversalStepRequest> {
    vec![TraversalStepRequest {
        direction: TraversalDirection::Out,
        edge_model: Some("Next".into()),
        end_model: "Item".into(),
    }]
}

/// Six items holding the rows, and a ring of `Next` edges: each item points at
/// the one after it in byte order and the last points at the first. An edge
/// holds the same key and bytes as the item it leaves.
async fn ring() -> SessionState {
    let mut state = SessionState::new();
    let fields = || {
        vec![
            field("key", FieldValueType::String),
            field("raw", FieldValueType::Bytes),
        ]
    };
    state
        .apply_define_node(DefineNodeRequest {
            name: "Item".into(),
            id_field: "itemId".into(),
            fields: fields(),
        })
        .unwrap();
    state
        .apply_define_edge(DefineEdgeRequest {
            name: "Next".into(),
            from_model: "Item".into(),
            to_model: "Item".into(),
            id_field: "nextId".into(),
            fields: fields(),
        })
        .unwrap();

    let props = |key: &str, base64: &str| {
        BTreeMap::from([("key".to_string(), json!(key)), ("raw".into(), raw(base64))])
    };
    // Created out of byte order and out of text order, so neither creation
    // order nor id order can pass for the right answer.
    let creation = [3, 5, 0, 2, 4, 1];
    let mut ids = [0i64; 6];
    for index in creation {
        let (key, _, base64) = ROWS[index];
        ids[index] = state
            .apply_node_create(NodeCreateRequest {
                model: "Item".into(),
                props: props(key, base64),
            })
            .await
            .unwrap()
            .value
            .id;
    }
    for index in creation {
        let (key, _, base64) = ROWS[index];
        state
            .apply_edge_create(EdgeCreateRequest {
                model: "Next".into(),
                from: ids[index],
                to: ids[(index + 1) % ROWS.len()],
                props: props(key, base64),
            })
            .await
            .unwrap();
    }
    state
}

fn key_of(props: &BTreeMap<String, Value>) -> String {
    props["key"].as_str().unwrap().to_string()
}

/// The keys of the rows a `node.find` returns, in the order returned.
async fn found(state: &SessionState, request: NodeFindRequest) -> Vec<String> {
    match state.node_find(request).await.unwrap() {
        SessionFindResult::Nodes(nodes) => nodes.iter().map(|node| key_of(&node.props)).collect(),
        SessionFindResult::Edges(edges) => edges.iter().map(|edge| key_of(&edge.props)).collect(),
    }
}

fn found_edges(state: &SessionState, request: EdgeFindRequest) -> Vec<String> {
    state
        .edge_find_response(request)
        .unwrap()
        .edges
        .iter()
        .map(|edge| key_of(&edge.props))
        .collect()
}

fn sorted(mut keys: Vec<String>) -> Vec<String> {
    keys.sort();
    keys
}

/// The key of the item after `key` in the ring.
fn next_key(key: &str) -> String {
    let index = ROWS.iter().position(|(row, _, _)| *row == key).unwrap();
    ROWS[(index + 1) % ROWS.len()].0.to_string()
}

fn byte_order_keys() -> Vec<String> {
    ROWS.iter().map(|(key, _, _)| key.to_string()).collect()
}

#[tokio::test]
async fn the_examples_in_the_issue_follow_byte_value() {
    let state = ring().await;
    let flat = |op, base64| NodeFindRequest {
        model: "Item".into(),
        predicates: vec![raw_predicate(op, base64)],
        ..Default::default()
    };

    // Greater than 0x02: 0x03, 0xfb and 0xff, not only 0x03.
    assert_eq!(
        sorted(found(&state, flat(PredicateOp::Gt, "Ag==")).await),
        ["03", "fb", "ff"]
    );
    // Nothing is greater than 0xff.
    assert!(
        found(&state, flat(PredicateOp::Gt, "/w=="))
            .await
            .is_empty()
    );
    // The empty value is below everything, and a prefix is below what it
    // starts: 0x01 < 0x01 0x00 < 0x03.
    assert_eq!(
        sorted(found(&state, flat(PredicateOp::Lt, "Ag==")).await),
        ["01", "0100", "empty"]
    );
    assert_eq!(
        sorted(found(&state, flat(PredicateOp::Gt, "AQ==")).await),
        ["0100", "03", "fb", "ff"]
    );
    assert!(found(&state, flat(PredicateOp::Lt, "")).await.is_empty());
}

#[tokio::test]
async fn flat_root_range_filters_on_bytes_follow_byte_value() {
    let state = ring().await;
    for op in RANGE_OPS {
        for (threshold, base64) in THRESHOLDS {
            let keys = found(
                &state,
                NodeFindRequest {
                    model: "Item".into(),
                    predicates: vec![raw_predicate(op, base64)],
                    ..Default::default()
                },
            )
            .await;
            assert_eq!(
                sorted(keys),
                sorted(keys_where(op, threshold)),
                "raw {op:?} {base64:?}"
            );
        }
    }
}

#[tokio::test]
async fn node_order_on_bytes_follows_byte_value() {
    let state = ring().await;
    let ordered = |direction| NodeFindRequest {
        model: "Item".into(),
        order: order_by_raw(direction),
        ..Default::default()
    };

    assert_eq!(
        found(&state, ordered(OrderDirection::Asc)).await,
        byte_order_keys()
    );
    let mut descending = byte_order_keys();
    descending.reverse();
    assert_eq!(
        found(&state, ordered(OrderDirection::Desc)).await,
        descending
    );

    // A range filter and an order together, with a page cut from the order.
    let page = found(
        &state,
        NodeFindRequest {
            model: "Item".into(),
            predicates: vec![raw_predicate(PredicateOp::Ge, "AQ==")],
            order: order_by_raw(OrderDirection::Asc),
            offset: Some(1),
            limit: Some(3),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(page, ["0100", "03", "fb"]);
}

#[tokio::test]
async fn edge_find_range_filters_and_order_on_bytes_follow_byte_value() {
    let state = ring().await;
    for op in RANGE_OPS {
        for (threshold, base64) in THRESHOLDS {
            let keys = found_edges(
                &state,
                EdgeFindRequest {
                    model: "Next".into(),
                    predicates: vec![raw_predicate(op, base64)],
                    ..Default::default()
                },
            );
            assert_eq!(
                sorted(keys),
                sorted(keys_where(op, threshold)),
                "edge raw {op:?} {base64:?}"
            );
        }
    }

    let ordered = |direction| EdgeFindRequest {
        model: "Next".into(),
        order: order_by_raw(direction),
        ..Default::default()
    };
    assert_eq!(
        found_edges(&state, ordered(OrderDirection::Asc)),
        byte_order_keys()
    );
    let mut descending = byte_order_keys();
    descending.reverse();
    assert_eq!(
        found_edges(&state, ordered(OrderDirection::Desc)),
        descending
    );
}

#[tokio::test]
async fn traversal_root_range_filters_on_bytes_follow_byte_value() {
    let state = ring().await;
    for op in RANGE_OPS {
        for (threshold, base64) in THRESHOLDS {
            let roots = keys_where(op, threshold);
            let request = |return_mode| NodeFindRequest {
                model: "Item".into(),
                predicates: vec![raw_predicate(op, base64)],
                traversals: via_next(),
                return_mode: Some(return_mode),
                ..Default::default()
            };

            // Every item leaves by one edge, which holds the item's own key.
            assert_eq!(
                sorted(found(&state, request(TraversalReturn::Root)).await),
                sorted(roots.clone()),
                "root raw {op:?} {base64:?} return=root"
            );
            assert_eq!(
                sorted(found(&state, request(TraversalReturn::Edge)).await),
                sorted(roots.clone()),
                "root raw {op:?} {base64:?} return=edge"
            );
            assert_eq!(
                sorted(found(&state, request(TraversalReturn::End)).await),
                sorted(roots.iter().map(|key| next_key(key)).collect()),
                "root raw {op:?} {base64:?} return=end"
            );
        }
    }
}

#[tokio::test]
async fn traversal_end_range_filters_on_bytes_follow_byte_value() {
    let state = ring().await;
    for op in RANGE_OPS {
        for (threshold, base64) in THRESHOLDS {
            let ends = keys_where(op, threshold);
            let request = |return_mode| NodeFindRequest {
                model: "Item".into(),
                end_predicates: vec![raw_predicate(op, base64)],
                traversals: via_next(),
                return_mode: Some(return_mode),
                ..Default::default()
            };

            assert_eq!(
                sorted(found(&state, request(TraversalReturn::End)).await),
                sorted(ends.clone()),
                "end.raw {op:?} {base64:?} return=end"
            );
            // The root, and the edge that holds its key, is the item before.
            let before: Vec<String> = byte_order_keys()
                .into_iter()
                .filter(|key| ends.contains(&next_key(key)))
                .collect();
            assert_eq!(
                sorted(found(&state, request(TraversalReturn::Root)).await),
                sorted(before.clone()),
                "end.raw {op:?} {base64:?} return=root"
            );
            assert_eq!(
                sorted(found(&state, request(TraversalReturn::Edge)).await),
                sorted(before),
                "end.raw {op:?} {base64:?} return=edge"
            );
        }
    }
}

#[tokio::test]
async fn traversal_edge_range_filters_on_bytes_follow_byte_value() {
    let state = ring().await;
    for op in RANGE_OPS {
        for (threshold, base64) in THRESHOLDS {
            let edges = keys_where(op, threshold);
            let request = |return_mode| NodeFindRequest {
                model: "Item".into(),
                edge_predicates: vec![raw_predicate(op, base64)],
                traversals: via_next(),
                return_mode: Some(return_mode),
                ..Default::default()
            };

            assert_eq!(
                sorted(found(&state, request(TraversalReturn::Edge)).await),
                sorted(edges.clone()),
                "edge.raw {op:?} {base64:?} return=edge"
            );
            assert_eq!(
                sorted(found(&state, request(TraversalReturn::Root)).await),
                sorted(edges.clone()),
                "edge.raw {op:?} {base64:?} return=root"
            );
            assert_eq!(
                sorted(found(&state, request(TraversalReturn::End)).await),
                sorted(edges.iter().map(|key| next_key(key)).collect()),
                "edge.raw {op:?} {base64:?} return=end"
            );
        }
    }
}

#[tokio::test]
async fn traversal_order_on_bytes_follows_byte_value() {
    let state = ring().await;
    for return_mode in [
        TraversalReturn::Root,
        TraversalReturn::End,
        TraversalReturn::Edge,
    ] {
        let request = |direction| NodeFindRequest {
            model: "Item".into(),
            traversals: via_next(),
            return_mode: Some(return_mode),
            order: order_by_raw(direction),
            ..Default::default()
        };
        // Every item is a root and an end once, and every edge is crossed
        // once, so each return mode gives all six keys in byte order.
        assert_eq!(
            found(&state, request(OrderDirection::Asc)).await,
            byte_order_keys(),
            "{return_mode:?} asc"
        );
        let mut descending = byte_order_keys();
        descending.reverse();
        assert_eq!(
            found(&state, request(OrderDirection::Desc)).await,
            descending,
            "{return_mode:?} desc"
        );
    }

    // Filters at all three positions with an order: roots above 0x01, edges
    // below 0xff (the edge holds its root's bytes), ends at or above 0x03.
    let combined = found(
        &state,
        NodeFindRequest {
            model: "Item".into(),
            predicates: vec![raw_predicate(PredicateOp::Gt, "AQ==")],
            edge_predicates: vec![raw_predicate(PredicateOp::Lt, "/w==")],
            end_predicates: vec![raw_predicate(PredicateOp::Ge, "Aw==")],
            traversals: via_next(),
            return_mode: Some(TraversalReturn::End),
            order: order_by_raw(OrderDirection::Desc),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(combined, ["ff", "fb", "03"]);
}

#[test]
fn bytes_input_accepts_only_the_canonical_base64_spelling() {
    // One spelling per value is accepted, so two accepted values that hold
    // the same bytes are the same text.
    for canonical in ["", "AQ==", "AQA=", "+w==", "/w=="] {
        assert_eq!(
            raw(canonical),
            json!({"$grm_type": "bytes", "value": canonical})
        );
    }
    for rejected in ["AQ", "AR==", "-w==", "_w==", "A", "AQ=", "not base64"] {
        assert!(
            parse_typed_value(PrimitiveKind::Bytes, rejected).is_err(),
            "{rejected:?} should be rejected"
        );
    }
}
