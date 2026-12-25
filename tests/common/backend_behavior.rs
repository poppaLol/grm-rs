#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use grm_rs::dsl::{Direction, HopMatch, MatchClause, NodeMatch, Return, VarId};
use grm_rs::{
    BackendIdType, BackendIdentity, CompareOp, GraphBackend, GraphQuery, GraphTx, GrmError,
    KernelValue, PropertyFilter, Result, ReturnKind,
};
use serde_json::{Value, json};

pub const BEHAVIOR_RUN_ID_PROP: &str = "grm_behavior_run_id";

#[derive(Debug, Clone, Copy)]
pub enum NativeQueryExpectation {
    Unsupported,
    Supported,
}

#[derive(Debug, Clone)]
pub struct BackendBehaviorConfig {
    pub run_id: String,
    pub native_query: NativeQueryExpectation,
}

impl BackendBehaviorConfig {
    pub fn in_memory() -> Self {
        Self {
            run_id: unique_smoke_id(),
            native_query: NativeQueryExpectation::Unsupported,
        }
    }
}

pub async fn run_shared_backend_behavior<B>(backend: B) -> Result<()>
where
    B: BackendIdentity + Clone,
{
    run_shared_backend_behavior_with_config(backend, BackendBehaviorConfig::in_memory()).await
}

pub async fn run_shared_backend_behavior_with_config<B>(
    backend: B,
    config: BackendBehaviorConfig,
) -> Result<()>
where
    B: BackendIdentity + Clone,
{
    capabilities_and_id_type_reporting(&backend, &config).await?;
    create_find_update_and_traverse(backend.clone(), &config).await?;
    delete_visibility_and_incident_relationships(backend.clone(), &config).await?;
    transaction_visibility(backend.clone(), &config).await?;
    rollback_discards_writes_updates_and_deletes(backend.clone(), &config).await?;
    execute_graph_row_shape(backend.clone(), &config).await?;
    traversal_query_returning_node_and_relationship(backend.clone(), &config).await?;
    stored_property_values_round_trip(backend.clone(), &config).await?;
    native_query_value_fidelity(backend.clone(), &config).await?;
    native_query_behavior(backend, &config).await?;
    Ok(())
}

async fn capabilities_and_id_type_reporting<B>(
    backend: &B,
    config: &BackendBehaviorConfig,
) -> Result<()>
where
    B: BackendIdentity + Clone,
{
    let capabilities = backend.capabilities();
    assert!(capabilities.graph_query);
    assert!(capabilities.transactions);
    assert!(capabilities.read_your_writes);
    assert!(capabilities.rollback);
    assert_eq!(
        capabilities.string_query,
        matches!(config.native_query, NativeQueryExpectation::Supported)
    );
    assert_eq!(backend.node_id_type(), BackendIdType::Int64);
    assert_eq!(backend.rel_id_type(), BackendIdType::Int64);
    Ok(())
}

async fn create_find_update_and_traverse<B>(
    backend: B,
    config: &BackendBehaviorConfig,
) -> Result<()>
where
    B: GraphBackend + Clone,
{
    let smoke_id = unique_smoke_id();
    let mut tx = backend.begin_tx().await?;
    let user = tx
        .create_node(
            vec!["GrmBehaviorUser".to_string()],
            props_with_run(
                config,
                [
                    ("name", json!("Alice")),
                    ("smoke_id", json!(smoke_id.clone())),
                ],
            ),
        )
        .await?;
    let post = tx
        .create_node(
            vec!["GrmBehaviorPost".to_string()],
            props_with_run(
                config,
                [
                    ("title", json!("Shared Backend Behavior")),
                    ("smoke_id", json!(smoke_id.clone())),
                ],
            ),
        )
        .await?;
    let rel = tx
        .create_relationship(
            user.id,
            post.id,
            "GRM_BEHAVIOR_AUTHORED",
            props_with_run(config, [("smoke_id", json!(smoke_id.clone()))]),
        )
        .await?;

    let found_by_id = tx.find_node_by_id(user.id).await?.expect("node by id");
    assert_eq!(found_by_id.id, user.id);
    assert_eq!(found_by_id.props.get("name"), Some(&json!("Alice")));

    let found_by_property = tx
        .find_nodes_by_property("smoke_id", &json!(smoke_id))
        .await?;
    assert_eq!(
        ids(found_by_property.iter().map(|node| node.id)),
        ids([user.id, post.id])
    );

    let updated_user = tx
        .update_node(user.id, props([("name", json!("Alicia"))]))
        .await?
        .expect("updated node");
    assert_eq!(updated_user.props.get("name"), Some(&json!("Alicia")));

    let updated_rel = tx
        .update_relationship(rel.id, props([("weight", json!(2))]))
        .await?
        .expect("updated relationship");
    assert_eq!(updated_rel.props.get("weight"), Some(&json!(2)));

    let outgoing = tx.outgoing(user.id, Some("GRM_BEHAVIOR_AUTHORED")).await?;
    assert_eq!(outgoing.len(), 1);
    assert_eq!(outgoing[0].0.id, rel.id);
    assert_eq!(outgoing[0].1.id, post.id);

    let incoming = tx.incoming(post.id, Some("GRM_BEHAVIOR_AUTHORED")).await?;
    assert_eq!(incoming.len(), 1);
    assert_eq!(incoming[0].0.id, rel.id);
    assert_eq!(incoming[0].1.id, user.id);

    let both_from_user = tx.both(user.id, Some("GRM_BEHAVIOR_AUTHORED")).await?;
    assert_eq!(both_from_user.len(), 1);
    assert_eq!(both_from_user[0].1.id, post.id);

    let all_outgoing = tx.outgoing(user.id, None).await?;
    assert!(
        all_outgoing
            .iter()
            .any(|(candidate, _)| candidate.id == rel.id)
    );

    tx.commit().await
}

async fn delete_visibility_and_incident_relationships<B>(
    backend: B,
    config: &BackendBehaviorConfig,
) -> Result<()>
where
    B: GraphBackend + Clone,
{
    let mut tx = backend.begin_tx().await?;
    let left = tx
        .create_node(
            vec!["GrmBehaviorDeleteLeft".to_string()],
            props_with_run(config, []),
        )
        .await?;
    let right = tx
        .create_node(
            vec!["GrmBehaviorDeleteRight".to_string()],
            props_with_run(config, []),
        )
        .await?;
    let rel = tx
        .create_relationship(
            left.id,
            right.id,
            "GRM_BEHAVIOR_DELETE",
            props_with_run(config, []),
        )
        .await?;
    tx.commit().await?;

    let mut tx = backend.begin_tx().await?;
    tx.delete_relationship(rel.id).await?;
    assert!(
        tx.outgoing(left.id, Some("GRM_BEHAVIOR_DELETE"))
            .await?
            .is_empty()
    );
    tx.commit().await?;

    let mut tx = backend.begin_tx().await?;
    let rel = tx
        .create_relationship(
            left.id,
            right.id,
            "GRM_BEHAVIOR_DELETE",
            props_with_run(config, []),
        )
        .await?;
    tx.delete_node(left.id).await?;
    assert!(tx.find_node_by_id(left.id).await?.is_none());
    assert!(
        tx.outgoing(left.id, Some("GRM_BEHAVIOR_DELETE"))
            .await?
            .is_empty()
    );
    assert!(
        tx.incoming(right.id, Some("GRM_BEHAVIOR_DELETE"))
            .await?
            .is_empty()
    );
    assert!(
        tx.update_relationship(rel.id, props([("after_delete", json!(true))]))
            .await?
            .is_none()
    );
    tx.commit().await?;

    let mut verify = backend.begin_tx().await?;
    assert!(verify.find_node_by_id(left.id).await?.is_none());
    assert!(
        verify
            .incoming(right.id, Some("GRM_BEHAVIOR_DELETE"))
            .await?
            .is_empty()
    );
    verify.commit().await
}

async fn transaction_visibility<B>(backend: B, config: &BackendBehaviorConfig) -> Result<()>
where
    B: GraphBackend + Clone,
{
    let mut tx = backend.begin_tx().await?;
    let created = tx
        .create_node(
            vec!["GrmBehaviorVisibility".to_string()],
            props_with_run(config, [("name", json!("Read Your Writes"))]),
        )
        .await?;
    assert!(tx.find_node_by_id(created.id).await?.is_some());
    tx.commit().await?;

    let mut later = backend.begin_tx().await?;
    let loaded = later
        .find_node_by_id(created.id)
        .await?
        .expect("committed node visible to later tx");
    assert_eq!(loaded.props.get("name"), Some(&json!("Read Your Writes")));
    later.commit().await
}

async fn rollback_discards_writes_updates_and_deletes<B>(
    backend: B,
    config: &BackendBehaviorConfig,
) -> Result<()>
where
    B: GraphBackend + Clone,
{
    let mut setup = backend.begin_tx().await?;
    let user = setup
        .create_node(
            vec!["GrmBehaviorRollbackUser".to_string()],
            props_with_run(config, [("name", json!("Original"))]),
        )
        .await?;
    let post = setup
        .create_node(
            vec!["GrmBehaviorRollbackPost".to_string()],
            props_with_run(config, []),
        )
        .await?;
    let rel = setup
        .create_relationship(
            user.id,
            post.id,
            "GRM_BEHAVIOR_ROLLBACK",
            props_with_run(config, [("weight", json!(1))]),
        )
        .await?;
    setup.commit().await?;

    let mut tx = backend.begin_tx().await?;
    let transient = tx
        .create_node(
            vec!["GrmBehaviorRollbackTransient".to_string()],
            props_with_run(config, [("name", json!("Transient"))]),
        )
        .await?;
    tx.update_node(user.id, props([("name", json!("Changed"))]))
        .await?;
    tx.update_relationship(rel.id, props([("weight", json!(99))]))
        .await?;
    tx.delete_relationship(rel.id).await?;
    tx.delete_node(post.id).await?;
    tx.rollback().await?;

    let mut verify = backend.begin_tx().await?;
    assert!(verify.find_node_by_id(transient.id).await?.is_none());
    let loaded_user = verify
        .find_node_by_id(user.id)
        .await?
        .expect("original user");
    assert_eq!(loaded_user.props.get("name"), Some(&json!("Original")));
    assert!(verify.find_node_by_id(post.id).await?.is_some());
    let outgoing = verify
        .outgoing(user.id, Some("GRM_BEHAVIOR_ROLLBACK"))
        .await?;
    assert_eq!(outgoing.len(), 1);
    assert_eq!(outgoing[0].0.id, rel.id);
    assert_eq!(outgoing[0].0.props.get("weight"), Some(&json!(1)));
    verify.commit().await
}

async fn execute_graph_row_shape<B>(backend: B, config: &BackendBehaviorConfig) -> Result<()>
where
    B: GraphBackend + Clone,
{
    let (query, root, rel, end) = seed_graph_query_fixture(backend.clone(), config).await?;

    let mut tx = backend.begin_tx().await?;
    let result = tx.execute_graph(&query).await?;
    assert_eq!(result.rows.len(), 1);
    let row = &result.rows[0];
    for var in query.bound_vars() {
        assert!(row.contains_key(&var), "row missing bound var {var:?}");
    }
    assert!(
        row.get(&query.return_var()).is_some(),
        "row missing return var"
    );
    assert_eq!(query.return_kind(), ReturnKind::Node);
    match row.get(&end) {
        Some(KernelValue::Node(node)) => {
            assert_eq!(node.props.get("title"), Some(&json!("Graph Row Shape")));
        }
        other => panic!("expected returned node for {end:?}, got {other:?}"),
    }
    assert!(matches!(row.get(&root), Some(KernelValue::Node(_))));
    assert!(matches!(row.get(&rel), Some(KernelValue::Rel(_))));
    tx.commit().await
}

async fn traversal_query_returning_node_and_relationship<B>(
    backend: B,
    config: &BackendBehaviorConfig,
) -> Result<()>
where
    B: GraphBackend + Clone,
{
    let (mut node_query, _root, rel, end) =
        seed_graph_query_fixture(backend.clone(), config).await?;

    let mut tx = backend.begin_tx().await?;
    let node_result = tx.execute_graph(&node_query).await?;
    assert_eq!(node_result.rows.len(), 1);
    assert!(matches!(
        node_result.rows[0].get(&end),
        Some(KernelValue::Node(_))
    ));

    node_query.ret = Return::Rel(rel);
    let rel_result = tx.execute_graph(&node_query).await?;
    assert_eq!(rel_result.rows.len(), 1);
    assert!(matches!(
        rel_result.rows[0].get(&rel),
        Some(KernelValue::Rel(rel_value)) if rel_value.ty == "GRM_BEHAVIOR_QUERY"
    ));
    tx.commit().await
}

async fn native_query_behavior<B>(backend: B, config: &BackendBehaviorConfig) -> Result<()>
where
    B: GraphBackend + Clone,
{
    match config.native_query {
        NativeQueryExpectation::Unsupported => {
            let err = backend
                .execute_query("RETURN 1", json!({}))
                .await
                .expect_err("backend should not support native string queries");
            assert!(
                matches!(err, GrmError::Backend(_) | GrmError::NotSupported(_)),
                "expected a clear unsupported native-query error, got {err:?}"
            );
        }
        NativeQueryExpectation::Supported => {
            // The value itself, not only the absence of an error: a scalar
            // result must not come back as a row with no values.
            for text in ["RETURN 1", "RETURN 1 AS x"] {
                let result = backend.execute_query(text, json!({})).await?;
                assert_eq!(result.rows.len(), 1, "{text}");
                let values = result.rows[0].values.values().collect::<Vec<_>>();
                assert!(
                    matches!(values.as_slice(), [KernelValue::Scalar(value)] if *value == json!(1)),
                    "{text}: expected one scalar 1, got {values:?}"
                );
            }
        }
    }
    Ok(())
}

/// Every value a backend accepts as a property reads back as the value that
/// was written, with its JSON type, through each read path.
async fn stored_property_values_round_trip<B>(
    backend: B,
    config: &BackendBehaviorConfig,
) -> Result<()>
where
    B: GraphBackend + Clone,
{
    let smoke_id = unique_smoke_id();
    // The integers sit on both sides of each boundary of Bolt's integer
    // encodings: one byte holds -16 to 127, and neo4rs 0.8.0 read -16 to -1
    // back as 240 to 255.
    let written = props([
        ("text", json!("Zo\u{eb} \u{2603} \"quoted\"")),
        ("empty_text", json!("")),
        ("zero", json!(0)),
        ("int_127", json!(127)),
        ("int_128", json!(128)),
        ("int_240", json!(240)),
        ("int_255", json!(255)),
        ("int_minus_1", json!(-1)),
        ("int_minus_5", json!(-5)),
        ("int_minus_16", json!(-16)),
        ("int_minus_17", json!(-17)),
        ("int_minus_128", json!(-128)),
        ("int_minus_129", json!(-129)),
        ("int_max", json!(i64::MAX)),
        ("int_min", json!(i64::MIN)),
        ("whole_float", json!(1.0)),
        ("negative_float", json!(-0.5)),
        ("large_float", json!(1e300)),
        ("yes", json!(true)),
        ("no", json!(false)),
    ]);
    let mut node_props = written.clone();
    node_props.insert("smoke_id".to_string(), json!(smoke_id.clone()));
    node_props.insert(BEHAVIOR_RUN_ID_PROP.to_string(), json!(config.run_id));

    let assert_written = |what: &str, actual: &BTreeMap<String, Value>| {
        for (key, expected) in &written {
            assert_eq!(actual.get(key), Some(expected), "{what}: property '{key}'");
        }
    };

    let mut tx = backend.begin_tx().await?;
    let start = tx
        .create_node(
            vec!["GrmBehaviorValueStart".to_string()],
            props_with_run(config, []),
        )
        .await?;
    let node = tx
        .create_node(vec!["GrmBehaviorValue".to_string()], node_props.clone())
        .await?;
    assert_written("created node", &node.props);
    let rel = tx
        .create_relationship(start.id, node.id, "GRM_BEHAVIOR_VALUE", written.clone())
        .await?;
    assert_written("created relationship", &rel.props);
    tx.commit().await?;

    let mut tx = backend.begin_tx().await?;
    let by_id = tx.find_node_by_id(node.id).await?.expect("node by id");
    assert_written("node by id", &by_id.props);
    let by_property = tx
        .find_nodes_by_property("smoke_id", &json!(smoke_id))
        .await?;
    assert_eq!(by_property.len(), 1);
    assert_written("node by property", &by_property[0].props);
    let outgoing = tx.outgoing(start.id, Some("GRM_BEHAVIOR_VALUE")).await?;
    assert_eq!(outgoing.len(), 1);
    assert_written("outgoing relationship", &outgoing[0].0.props);
    assert_written("outgoing node", &outgoing[0].1.props);

    let (root_var, rel_var, end_var) = (VarId(0), VarId(1), VarId(2));
    let query = GraphQuery {
        matches: vec![
            MatchClause::Node(NodeMatch {
                var: root_var,
                labels: &["GrmBehaviorValueStart"],
                id_filter: None,
                property_filters: vec![PropertyFilter {
                    key: BEHAVIOR_RUN_ID_PROP,
                    op: CompareOp::Eq,
                    value: json!(config.run_id),
                }],
            }),
            MatchClause::Hop(HopMatch {
                start: root_var,
                rel_type: Some("GRM_BEHAVIOR_VALUE"),
                rel_var,
                dir: Direction::Out,
                end: end_var,
                end_labels: &["GrmBehaviorValue"],
            }),
        ],
        where_: vec![],
        ret: Return::Node(end_var),
        limit: None,
        offset: None,
    };
    let result = tx.execute_graph(&query).await?;
    let row = result
        .rows
        .iter()
        .find(|row| matches!(row.get(&end_var), Some(KernelValue::Node(found)) if found.id == node.id))
        .expect("graph query row for the value node");
    match (row.get(&rel_var), row.get(&end_var)) {
        (Some(KernelValue::Rel(found_rel)), Some(KernelValue::Node(found_node))) => {
            assert_written("graph query relationship", &found_rel.props);
            assert_written("graph query node", &found_node.props);
        }
        other => panic!("expected a relationship and a node, got {other:?}"),
    }
    tx.commit().await
}

/// A backend with native queries returns each native value without dropping
/// what it carries, and reads it the same from a query result, from a stored
/// property, and from inside an entity.
async fn native_query_value_fidelity<B>(backend: B, config: &BackendBehaviorConfig) -> Result<()>
where
    B: GraphBackend + Clone,
{
    if !matches!(config.native_query, NativeQueryExpectation::Supported) {
        return Ok(());
    }
    let smoke_id = unique_smoke_id();
    let params = json!({
        "run_id": config.run_id,
        "smoke_id": smoke_id,
        "int_min": i64::MIN,
        "int_max": i64::MAX,
    });

    // (property name, Cypher expression, expected value)
    let cases = [
        // A time keeps its offset.
        ("time_utc", "time('03:04:05Z')", json!("03:04:05+00:00")),
        (
            "time_east",
            "time('03:04:05.123+01:00')",
            json!("03:04:05.123+01:00"),
        ),
        (
            "time_west",
            "time('03:04:05-08:30')",
            json!("03:04:05-08:30"),
        ),
        // A datetime in a named zone keeps the zone as well as the offset.
        (
            "zoned_summer",
            "datetime('2024-06-01T03:04:05[Europe/London]')",
            json!("2024-06-01T03:04:05+01:00[Europe/London]"),
        ),
        (
            "zoned_winter",
            "datetime('2024-01-01T03:04:05.5[Europe/London]')",
            json!("2024-01-01T03:04:05.500+00:00[Europe/London]"),
        ),
        // The temporal kinds that were already complete stay as they were.
        (
            "datetime_offset",
            "datetime('2024-06-01T03:04:05.123456789+02:00')",
            json!("2024-06-01T03:04:05.123456789+02:00"),
        ),
        (
            "datetime_utc",
            "datetime('2024-06-01T03:04:05Z')",
            json!("2024-06-01T03:04:05+00:00"),
        ),
        (
            "local_datetime",
            "localdatetime('2024-06-01T03:04:05')",
            json!("2024-06-01T03:04:05"),
        ),
        (
            "local_time",
            "localtime('03:04:05.5')",
            json!("03:04:05.500"),
        ),
        ("day", "date('2024-06-01')", json!("2024-06-01")),
        ("int_list", "[1, 2, 300]", json!([1, 2, 300])),
        // Integers on both sides of each boundary of Bolt's integer encodings.
        ("int_minus_17", "-17", json!(-17)),
        ("int_minus_16", "-16", json!(-16)),
        ("int_minus_1", "-1", json!(-1)),
        ("int_zero", "0", json!(0)),
        ("int_127", "127", json!(127)),
        ("int_128", "128", json!(128)),
        ("int_240", "240", json!(240)),
        ("int_255", "255", json!(255)),
        ("int_min", "$int_min", json!(i64::MIN)),
        ("int_max", "$int_max", json!(i64::MAX)),
        (
            "negative_int_list",
            "[-16, -1, 240, 255]",
            json!([-16, -1, 240, 255]),
        ),
        // A duration is its ISO-8601 string, with months, days and seconds
        // kept apart.
        ("duration_zero", "duration('PT0S')", json!("PT0S")),
        ("duration_day", "duration('P1DT2H')", json!("P1DT2H")),
        (
            "duration_parts",
            "duration({months: 1, days: 2, seconds: 3, nanoseconds: 4})",
            json!("P1M2DT3.000000004S"),
        ),
        ("duration_years", "duration('P14M')", json!("P1Y2M")),
        ("duration_days", "duration('P400D')", json!("P400D")),
        (
            "duration_time",
            "duration('PT3661.5S')",
            json!("PT1H1M1.5S"),
        ),
        // Wholly negative: one leading sign.
        ("duration_negative", "duration('-PT1.5S')", json!("-PT1.5S")),
        (
            "duration_negative_parts",
            "duration({months: -14, days: -3, hours: -4, minutes: -5, seconds: -6, milliseconds: -500})",
            json!("-P1Y2M3DT4H5M6.5S"),
        ),
        (
            "duration_negative_nanosecond",
            "duration({nanoseconds: -1})",
            json!("-PT0.000000001S"),
        ),
        // Mixed signs: each part carries its own.
        (
            "duration_mixed",
            "duration({months: 1, days: -2, seconds: 3})",
            json!("P1M-2DT3S"),
        ),
        (
            "duration_mixed_time",
            "duration({days: 1, minutes: -90})",
            json!("P1DT-1H-30M"),
        ),
        (
            "duration_mixed_months",
            "duration({months: -1, days: 2})",
            json!("P-1M2D"),
        ),
        // A point is its coordinate reference system and coordinates.
        (
            "point_cartesian",
            "point({x: 1.0, y: -2.5})",
            json!({ "srid": 7203, "x": 1.0, "y": -2.5 }),
        ),
        (
            "point_cartesian_3d",
            "point({x: 1.0, y: 2.0, z: 3.0})",
            json!({ "srid": 9157, "x": 1.0, "y": 2.0, "z": 3.0 }),
        ),
        (
            "point_geographic",
            "point({longitude: -0.5, latitude: 51.5})",
            json!({ "srid": 4326, "x": -0.5, "y": 51.5 }),
        ),
        (
            "point_geographic_3d",
            "point({longitude: -0.5, latitude: 51.5, height: 10.0})",
            json!({ "srid": 4979, "x": -0.5, "y": 51.5, "z": 10.0 }),
        ),
        ("text_list", "['a', 'b']", json!(["a", "b"])),
        ("float_list", "[1.0, 2.5]", json!([1.0, 2.5])),
    ];

    let scalar = |text: String| {
        let backend = backend.clone();
        let params = params.clone();
        async move {
            let result = backend.execute_query(&text, params).await?;
            assert_eq!(result.rows.len(), 1, "{text}");
            let mut values = result.rows.into_iter().next().unwrap().values.into_values();
            match (values.next(), values.next()) {
                (Some(KernelValue::Scalar(value)), None) => Ok::<_, GrmError>(value),
                other => panic!("{text}: expected one scalar, got {other:?}"),
            }
        }
    };

    // As a query result.
    for (name, expression, expected) in &cases {
        assert_eq!(
            &scalar(format!("RETURN {expression} AS v")).await?,
            expected,
            "query result {name}: {expression}"
        );
    }
    // Inside a list and a map.
    assert_eq!(
        scalar("RETURN [time('03:04:05+01:00'), {at: datetime('2024-06-01T03:04:05[Europe/London]')}, null] AS v".to_string()).await?,
        json!(["03:04:05+01:00", { "at": "2024-06-01T03:04:05+01:00[Europe/London]" }, null])
    );
    assert_eq!(
        scalar(
            "RETURN [duration('-PT1.5S'), {place: point({x: 1.0, y: 2.0}), n: -1}] AS v"
                .to_string()
        )
        .await?,
        json!(["-PT1.5S", { "place": { "srid": 7203, "x": 1.0, "y": 2.0 }, "n": -1 }])
    );
    // Each duration string is one Neo4j itself reads back as the same value.
    for (name, expression, expected) in &cases {
        if !name.starts_with("duration_") {
            continue;
        }
        let text = expected.as_str().expect("duration string");
        assert_eq!(
            scalar(format!("RETURN duration('{text}') = {expression} AS v")).await?,
            json!(true),
            "{name}: Neo4j reads '{text}' as {expression}"
        );
    }
    // An integer computed by the server, not only one sent as a literal.
    for (expression, expected) in [
        ("0 - 1", -1),
        ("-8 * 2", -16),
        ("120 + 120", 240),
        ("size([]) - 5", -5),
    ] {
        assert_eq!(
            scalar(format!("RETURN {expression} AS v")).await?,
            json!(expected),
            "{expression}"
        );
    }
    // JSON has no NaN or infinity: a float that is not finite reads as null.
    for expression in ["0.0 / 0.0", "1.0 / 0.0", "-1.0 / 0.0"] {
        assert_eq!(
            scalar(format!("RETURN {expression} AS v")).await?,
            Value::Null,
            "{expression}"
        );
    }

    // As stored properties, on a node and on a relationship.
    let assignments = cases
        .iter()
        .map(|(name, expression, _)| format!("{name}: {expression}"))
        .collect::<Vec<_>>()
        .join(", ");
    backend
        .execute_query(
            &format!(
                "CREATE (a:GrmBehaviorNativeValue {{{run}: $run_id, smoke_id: $smoke_id, name: 'a', {assignments}}})\
                 -[:GRM_BEHAVIOR_NATIVE_VALUE {{{run}: $run_id, {assignments}}}]->\
                 (b:GrmBehaviorNativeValue {{{run}: $run_id, smoke_id: $smoke_id, name: 'b'}})",
                run = BEHAVIOR_RUN_ID_PROP
            ),
            params.clone(),
        )
        .await?;
    let assert_cases = |what: &str, actual: &dyn Fn(&str) -> Option<Value>| {
        for (name, expression, expected) in &cases {
            assert_eq!(
                actual(name).as_ref(),
                Some(expected),
                "{what} {name}: {expression}"
            );
        }
    };

    let mut tx = backend.begin_tx().await?;
    let stored = tx
        .find_nodes_by_property("smoke_id", &json!(smoke_id))
        .await?;
    let node_a = stored
        .iter()
        .find(|node| node.props.get("name") == Some(&json!("a")))
        .expect("stored node a");
    let node_b = stored
        .iter()
        .find(|node| node.props.get("name") == Some(&json!("b")))
        .expect("stored node b");
    assert_cases("stored node property", &|name| {
        node_a.props.get(name).cloned()
    });
    let outgoing = tx
        .outgoing(node_a.id, Some("GRM_BEHAVIOR_NATIVE_VALUE"))
        .await?;
    assert_eq!(outgoing.len(), 1);
    let stored_rel = &outgoing[0].0;
    assert_cases("stored relationship property", &|name| {
        stored_rel.props.get(name).cloned()
    });
    tx.commit().await?;

    let match_a = "MATCH (a:GrmBehaviorNativeValue {smoke_id: $smoke_id, name: 'a'})";
    for (name, expression, expected) in &cases {
        assert_eq!(
            &scalar(format!("{match_a} RETURN a.{name} AS v")).await?,
            expected,
            "property read by a query {name}: {expression}"
        );
    }
    let property_map = scalar(format!("{match_a} RETURN properties(a) AS v")).await?;
    assert_cases("properties() map", &|name| property_map.get(name).cloned());

    // A node or relationship inside a list or map keeps its identity as well
    // as its properties.
    let nested = scalar(format!(
        "{match_a}-[x]->(b) RETURN {{nodes: [a, b], rel: x}} AS v"
    ))
    .await?;
    assert_eq!(nested["nodes"][0]["id"], json!(node_a.id));
    assert_eq!(
        nested["nodes"][0]["labels"],
        json!(["GrmBehaviorNativeValue"])
    );
    assert_cases("nested node property", &|name| {
        nested["nodes"][0]["props"].get(name).cloned()
    });
    assert_eq!(nested["nodes"][1]["id"], json!(node_b.id));
    assert_eq!(nested["nodes"][1]["props"]["name"], json!("b"));
    assert_eq!(nested["rel"]["id"], json!(stored_rel.id));
    assert_eq!(nested["rel"]["type"], json!("GRM_BEHAVIOR_NATIVE_VALUE"));
    assert_eq!(nested["rel"]["from"], json!(node_a.id));
    assert_eq!(nested["rel"]["to"], json!(node_b.id));
    assert_cases("nested relationship property", &|name| {
        nested["rel"]["props"].get(name).cloned()
    });

    // A path keeps every node and relationship it walks, in order, and each
    // relationship keeps its own direction whichever way it is walked.
    for (text, walk) in [
        (
            "MATCH p = (a:GrmBehaviorNativeValue {smoke_id: $smoke_id, name: 'a'})-[]->(b) RETURN p"
                .to_string(),
            [node_a.id, node_b.id],
        ),
        (
            "MATCH p = (b:GrmBehaviorNativeValue {smoke_id: $smoke_id, name: 'b'})<-[]-(a) RETURN p"
                .to_string(),
            [node_b.id, node_a.id],
        ),
    ] {
        let path = scalar(text.clone()).await?;
        let nodes = path["nodes"].as_array().expect("path nodes");
        assert_eq!(
            nodes
                .iter()
                .map(|node| node["id"].clone())
                .collect::<Vec<_>>(),
            vec![json!(walk[0]), json!(walk[1])],
            "{text}"
        );
        for node in nodes {
            assert_eq!(node["labels"], json!(["GrmBehaviorNativeValue"]), "{text}");
            let expected = if node["id"] == json!(node_a.id) {
                "a"
            } else {
                "b"
            };
            assert_eq!(node["props"]["name"], json!(expected), "{text}");
        }
        let rels = path["relationships"]
            .as_array()
            .expect("path relationships");
        assert_eq!(rels.len(), 1, "{text}");
        assert_eq!(rels[0]["id"], json!(stored_rel.id), "{text}");
        assert_eq!(
            rels[0]["type"],
            json!("GRM_BEHAVIOR_NATIVE_VALUE"),
            "{text}"
        );
        assert_eq!(rels[0]["from"], json!(node_a.id), "{text}");
        assert_eq!(rels[0]["to"], json!(node_b.id), "{text}");
        assert_cases("path relationship property", &|name| {
            rels[0]["props"].get(name).cloned()
        });
    }

    // A long path walked against its relationships. Bolt gives such a step a
    // negative relationship index, and with 240 or more relationships those
    // indices pass through every value neo4rs 0.8.0 misread.
    let hops = 260;
    backend
        .execute_query(
            &format!(
                "UNWIND range(0, $hops) AS i \
                 CREATE (n:GrmBehaviorChain {{{run}: $run_id, chain_smoke_id: $smoke_id, i: i}}) \
                 WITH collect(n) AS chain \
                 UNWIND range(0, $hops - 1) AS i \
                 WITH chain[i] AS from, chain[i + 1] AS to, i \
                 CREATE (from)-[:GRM_BEHAVIOR_CHAIN {{i: i - $hops}}]->(to)",
                run = BEHAVIOR_RUN_ID_PROP
            ),
            json!({ "run_id": config.run_id, "smoke_id": smoke_id, "hops": hops }),
        )
        .await?;
    for (pattern, first, step) in [
        // From the last node back to the first: every step is reversed.
        (
            "(start {i: $hops})<-[:GRM_BEHAVIOR_CHAIN*]-(finish {i: 0})",
            hops,
            -1,
        ),
        // From the first node to the last.
        (
            "(start {i: 0})-[:GRM_BEHAVIOR_CHAIN*]->(finish {i: $hops})",
            0,
            1,
        ),
    ] {
        let text = format!(
            "MATCH p = {pattern} \
             WHERE start.chain_smoke_id = $smoke_id AND finish.chain_smoke_id = $smoke_id \
             RETURN p"
        );
        let result = backend
            .execute_query(&text, json!({ "smoke_id": smoke_id, "hops": hops }))
            .await?;
        assert_eq!(result.rows.len(), 1, "{text}");
        let Some(KernelValue::Scalar(path)) = result.rows[0].values.values().next() else {
            panic!("{text}: expected a path");
        };
        let nodes = path["nodes"].as_array().expect("path nodes");
        let rels = path["relationships"]
            .as_array()
            .expect("path relationships");
        assert_eq!(nodes.len(), hops as usize + 1, "{text}");
        assert_eq!(rels.len(), hops as usize, "{text}");
        for (index, rel) in rels.iter().enumerate() {
            let (before, after) = (&nodes[index], &nodes[index + 1]);
            let position = first + step * index as i64;
            assert_eq!(before["props"]["i"], json!(position), "{text}");
            assert_eq!(after["props"]["i"], json!(position + step), "{text}");
            // The relationship always points from the lower `i` to the higher.
            let (from, to) = if step < 0 {
                (after, before)
            } else {
                (before, after)
            };
            assert_eq!(rel["from"], from["id"], "{text}: step {index}");
            assert_eq!(rel["to"], to["id"], "{text}: step {index}");
            assert_eq!(
                rel["props"]["i"],
                json!(from["props"]["i"].as_i64().unwrap() - hops),
                "{text}: step {index}"
            );
        }
    }
    Ok(())
}

async fn seed_graph_query_fixture<B>(
    backend: B,
    config: &BackendBehaviorConfig,
) -> Result<(GraphQuery, VarId, VarId, VarId)>
where
    B: GraphBackend + Clone,
{
    let smoke_id = unique_smoke_id();
    let mut tx = backend.begin_tx().await?;
    let user = tx
        .create_node(
            vec!["GrmBehaviorQueryUser".to_string()],
            props_with_run(
                config,
                [
                    ("name", json!("Query User")),
                    ("smoke_id", json!(smoke_id.clone())),
                ],
            ),
        )
        .await?;
    let post = tx
        .create_node(
            vec!["GrmBehaviorQueryPost".to_string()],
            props_with_run(
                config,
                [
                    ("title", json!("Graph Row Shape")),
                    ("smoke_id", json!(smoke_id.clone())),
                ],
            ),
        )
        .await?;
    tx.create_relationship(
        user.id,
        post.id,
        "GRM_BEHAVIOR_QUERY",
        props_with_run(config, [("smoke_id", json!(smoke_id.clone()))]),
    )
    .await?;
    tx.commit().await?;

    let root = VarId(0);
    let rel = VarId(1);
    let end = VarId(2);
    let query = GraphQuery {
        matches: vec![
            MatchClause::Node(NodeMatch {
                var: root,
                labels: &["GrmBehaviorQueryUser"],
                id_filter: None,
                property_filters: vec![PropertyFilter {
                    key: "smoke_id",
                    op: CompareOp::Eq,
                    value: json!(smoke_id),
                }],
            }),
            MatchClause::Hop(HopMatch {
                start: root,
                rel_type: Some("GRM_BEHAVIOR_QUERY"),
                rel_var: rel,
                dir: Direction::Out,
                end,
                end_labels: &["GrmBehaviorQueryPost"],
            }),
        ],
        where_: vec![],
        ret: Return::Node(end),
        limit: Some(1),
        offset: None,
    };

    Ok((query, root, rel, end))
}

fn props<const N: usize>(entries: [(&str, Value); N]) -> BTreeMap<String, Value> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

fn props_with_run<const N: usize>(
    config: &BackendBehaviorConfig,
    entries: [(&str, Value); N],
) -> BTreeMap<String, Value> {
    let mut props = props(entries);
    props.insert(BEHAVIOR_RUN_ID_PROP.to_string(), json!(config.run_id));
    props
}

fn ids(ids: impl IntoIterator<Item = i64>) -> BTreeSet<i64> {
    ids.into_iter().collect()
}

fn unique_smoke_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_nanos();
    // The clock alone does not separate ids taken close together.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("grm-rs-behavior-{nanos}-{}-{sequence}", std::process::id())
}
