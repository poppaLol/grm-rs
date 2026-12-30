//! The typed `select` request: rows of several columns (ADR 0017 step 1,
//! issue #153).
//!
//! One row per matched path; a cell is a node, an edge, a typed value or
//! null; order, offset and limit apply to rows.

use std::io::Cursor;

use grm_rs::{
    CliSession, NodeFindRequest, OrderDirection, OrderSpec, PredicateOp, PrimitiveKind,
    PropertyPredicate, RuntimeValueType, SelectCell, SelectColumn, SelectColumnKind, SelectOrder,
    SelectRequest, SelectResponse, SelectStep, SessionFindResult, SessionState, TraversalDirection,
    typed_json_object,
};
use serde_json::{Value, json};

/// One day, four work sessions and three projects. Node ids are 1 for the
/// day, 2 to 5 for the sessions and 6 to 8 for the projects. Edge ids are 1
/// to 4 for the day's sessions and 5 to 11 for the project links.
///
/// `time-rebuilder` has no `lead`, and the link from s136 to sygnal has no
/// `minutes`.
const WORK_DAY: &str = "\
model.define Day dayId date:date:required
model.define WorkSession sessionId label:string:required
model.define Project projectId name:string:required lead:string:optional
link.define DAY_HAS_SESSION Day WorkSession dayHasSessionId slot:int:optional
link.define SESSION_WORKED_ON_PROJECT WorkSession Project workedOnId minutes:int:optional note:string:optional
node.create Day date=2026-10-09
node.create WorkSession label=s106
node.create WorkSession label=s125
node.create WorkSession label=s128
node.create WorkSession label=s136
node.create Project name=grm-rs lead=laurie
node.create Project name=time-rebuilder
node.create Project name=sygnal lead=sam
edge.create DAY_HAS_SESSION from=1 to=2 slot=1
edge.create DAY_HAS_SESSION from=1 to=3 slot=2
edge.create DAY_HAS_SESSION from=1 to=4 slot=3
edge.create DAY_HAS_SESSION from=1 to=5 slot=4
edge.create SESSION_WORKED_ON_PROJECT from=2 to=6 minutes=175
edge.create SESSION_WORKED_ON_PROJECT from=3 to=6 minutes=20
edge.create SESSION_WORKED_ON_PROJECT from=4 to=6 minutes=45
edge.create SESSION_WORKED_ON_PROJECT from=4 to=7 minutes=30
edge.create SESSION_WORKED_ON_PROJECT from=4 to=8 minutes=15
edge.create SESSION_WORKED_ON_PROJECT from=5 to=7 minutes=60
edge.create SESSION_WORKED_ON_PROJECT from=5 to=8
";

async fn session_from(script: &str) -> SessionState {
    let input = Cursor::new(format!("{script}session.exit\n"));
    let mut session = CliSession::new(input, Vec::new());
    session.run().await.unwrap();
    let (state, _, output) = session.into_parts();
    let output = String::from_utf8(output).unwrap();
    assert!(
        !["error", "invalid", "violation"]
            .iter()
            .any(|sign| output.to_lowercase().contains(sign)),
        "setup failed:\n{output}"
    );
    state
}

async fn work_day() -> SessionState {
    session_from(WORK_DAY).await
}

fn worked_on() -> SelectRequest {
    SelectRequest {
        model: "WorkSession".into(),
        steps: vec![
            SelectStep::out("SESSION_WORKED_ON_PROJECT", "Project")
                .edge_alias("w")
                .end_alias("p"),
        ],
        ..Default::default()
    }
}

fn day_sessions_projects() -> SelectRequest {
    SelectRequest {
        model: "Day".into(),
        steps: vec![
            SelectStep::out("DAY_HAS_SESSION", "WorkSession"),
            SelectStep::out("SESSION_WORKED_ON_PROJECT", "Project"),
        ],
        ..Default::default()
    }
}

fn names(result: &SelectResponse) -> Vec<&str> {
    result
        .columns
        .iter()
        .map(|column| column.name.as_str())
        .collect()
}

/// Each row as plain JSON: a value as itself, null as null, a node as
/// `node:<id>` and an edge as `edge:<id>`.
fn plain(result: &SelectResponse) -> Vec<Vec<Value>> {
    result
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| match cell {
                    SelectCell::Node(node) => json!(format!("node:{}", node.id)),
                    SelectCell::Edge(edge) => json!(format!("edge:{}", edge.id)),
                    SelectCell::Value(value) => value.clone(),
                    SelectCell::Null => Value::Null,
                })
                .collect()
        })
        .collect()
}

fn sorted(mut rows: Vec<Vec<Value>>) -> Vec<Vec<Value>> {
    rows.sort_by_key(|row| serde_json::to_string(row).unwrap());
    rows
}

fn error_of(result: grm_rs::Result<SelectResponse>) -> String {
    result
        .expect_err("the select should be refused")
        .to_string()
}

fn asc(var: &str, field: &str) -> SelectOrder {
    SelectOrder::field(var, field, OrderDirection::Asc)
}

#[tokio::test]
async fn project_name_and_the_minutes_on_the_link_in_one_row() {
    let session = work_day().await;
    let result = session
        .select(SelectRequest {
            columns: vec![
                SelectColumn::field("root", "label"),
                SelectColumn::field("p", "name"),
                SelectColumn::field("w", "minutes").named("minutes"),
            ],
            order: vec![asc("root", "label"), asc("p", "name")],
            ..worked_on()
        })
        .await
        .unwrap();

    assert_eq!(names(&result), ["root.label", "p.name", "minutes"]);
    assert_eq!(
        result.columns[2].kind,
        SelectColumnKind::Value {
            value_type: RuntimeValueType::Int
        }
    );
    assert_eq!(
        plain(&result),
        vec![
            vec![json!("s106"), json!("grm-rs"), json!(175)],
            vec![json!("s125"), json!("grm-rs"), json!(20)],
            vec![json!("s128"), json!("grm-rs"), json!(45)],
            vec![json!("s128"), json!("sygnal"), json!(15)],
            vec![json!("s128"), json!("time-rebuilder"), json!(30)],
            // The link from s136 to sygnal has no minutes: the cell is null.
            vec![json!("s136"), json!("sygnal"), Value::Null],
            vec![json!("s136"), json!("time-rebuilder"), json!(60)],
        ]
    );
}

#[tokio::test]
async fn whole_nodes_and_edges_are_cells_beside_values() {
    let session = work_day().await;
    let result = session
        .select(SelectRequest {
            id: Some(2),
            columns: vec![
                SelectColumn::var("root"),
                SelectColumn::var("edge"),
                SelectColumn::var("end").named("project"),
                SelectColumn::field("end", "name"),
            ],
            ..worked_on()
        })
        .await
        .unwrap();

    assert_eq!(names(&result), ["root", "edge", "project", "end.name"]);
    assert_eq!(
        result.columns[0].kind,
        SelectColumnKind::Node {
            model: "WorkSession".into()
        }
    );
    assert_eq!(
        result.columns[1].kind,
        SelectColumnKind::Edge {
            model: "SESSION_WORKED_ON_PROJECT".into()
        }
    );
    assert_eq!(result.rows.len(), 1);
    let row = &result.rows[0];
    let session_node = row[0].as_node().unwrap();
    assert_eq!(
        (session_node.id, &session_node.props["label"]),
        (2, &json!("s106"))
    );
    let link = row[1].as_edge().unwrap();
    assert_eq!((link.id, link.from, link.to), (5, 2, 6));
    assert_eq!(link.props["minutes"], json!(175));
    assert_eq!(row[2].as_node().unwrap().props["name"], json!("grm-rs"));
    assert_eq!(row[3].as_value(), Some(&json!("grm-rs")));
}

#[tokio::test]
async fn the_first_steps_edge_and_end_have_their_own_names() {
    let session = work_day().await;
    let result = session
        .select(SelectRequest {
            columns: vec![
                SelectColumn::field("edge1", "slot"),
                SelectColumn::field("end1", "label"),
                SelectColumn::field("edge2", "minutes"),
                SelectColumn::field("end2", "name"),
            ],
            order: vec![asc("edge1", "slot"), asc("end", "name")],
            limit: Some(3),
            ..day_sessions_projects()
        })
        .await
        .unwrap();

    assert_eq!(
        names(&result),
        ["edge1.slot", "end1.label", "edge2.minutes", "end2.name"]
    );
    assert_eq!(
        plain(&result),
        vec![
            vec![json!(1), json!("s106"), json!(175), json!("grm-rs")],
            vec![json!(2), json!("s125"), json!(20), json!("grm-rs")],
            vec![json!(3), json!("s128"), json!(45), json!("grm-rs")],
        ]
    );

    // `edge` and `end` are the last step, so they name the same positions as
    // `edge2` and `end2` here.
    let last = session
        .select(SelectRequest {
            columns: vec![
                SelectColumn::field("edge", "minutes"),
                SelectColumn::field("end", "name"),
            ],
            order: vec![asc("edge1", "slot"), asc("end", "name")],
            limit: Some(1),
            ..day_sessions_projects()
        })
        .await
        .unwrap();
    assert_eq!(plain(&last), vec![vec![json!(175), json!("grm-rs")]]);
}

#[tokio::test]
async fn filters_apply_at_every_step() {
    let session = work_day().await;
    let mut request = day_sessions_projects();
    request.steps[0].edge_predicates = vec![PropertyPredicate {
        field: "slot".into(),
        op: PredicateOp::Ge,
        value: json!(3),
    }];
    request.steps[1].end_predicates = vec![PropertyPredicate {
        field: "name".into(),
        op: PredicateOp::Ne,
        value: json!("grm-rs"),
    }];
    request.columns = vec![
        SelectColumn::field("end1", "label"),
        SelectColumn::field("end2", "name"),
    ];
    request.order = vec![asc("end1", "label"), asc("end2", "name")];
    let result = session.select(request).await.unwrap();
    assert_eq!(
        plain(&result),
        vec![
            vec![json!("s128"), json!("sygnal")],
            vec![json!("s128"), json!("time-rebuilder")],
            vec![json!("s136"), json!("sygnal")],
            vec![json!("s136"), json!("time-rebuilder")],
        ]
    );
}

#[tokio::test]
async fn rows_are_one_per_path_and_distinct_only_when_asked() {
    let session = work_day().await;
    let columns = vec![SelectColumn::field("p", "name")];

    let every_path = session
        .select(SelectRequest {
            columns: columns.clone(),
            order: vec![asc("p", "name")],
            ..worked_on()
        })
        .await
        .unwrap();
    assert_eq!(
        plain(&every_path),
        vec![
            vec![json!("grm-rs")],
            vec![json!("grm-rs")],
            vec![json!("grm-rs")],
            vec![json!("sygnal")],
            vec![json!("sygnal")],
            vec![json!("time-rebuilder")],
            vec![json!("time-rebuilder")],
        ]
    );

    let distinct = session
        .select(SelectRequest {
            columns,
            order: vec![SelectOrder::column("p.name", OrderDirection::Desc)],
            distinct: true,
            ..worked_on()
        })
        .await
        .unwrap();
    assert_eq!(
        plain(&distinct),
        vec![
            vec![json!("time-rebuilder")],
            vec![json!("sygnal")],
            vec![json!("grm-rs")],
        ]
    );

    // Whole nodes are distinct by identity, and null is equal to null.
    let leads = session
        .select(SelectRequest {
            columns: vec![SelectColumn::var("p"), SelectColumn::field("p", "lead")],
            order: vec![asc("p", "name")],
            distinct: true,
            ..worked_on()
        })
        .await
        .unwrap();
    assert_eq!(
        plain(&leads),
        vec![
            vec![json!("node:6"), json!("laurie")],
            vec![json!("node:8"), json!("sam")],
            vec![json!("node:7"), Value::Null],
        ]
    );
}

#[tokio::test]
async fn offset_and_limit_count_rows_after_distinct() {
    let session = work_day().await;
    let request = |distinct, offset, limit| SelectRequest {
        columns: vec![SelectColumn::field("p", "name")],
        order: vec![asc("p", "name")],
        distinct,
        offset,
        limit,
        ..worked_on()
    };

    let page = session
        .select(request(false, Some(2), Some(3)))
        .await
        .unwrap();
    assert_eq!(
        plain(&page),
        vec![
            vec![json!("grm-rs")],
            vec![json!("sygnal")],
            vec![json!("sygnal")]
        ]
    );

    let page = session
        .select(request(true, Some(1), Some(5)))
        .await
        .unwrap();
    assert_eq!(
        plain(&page),
        vec![vec![json!("sygnal")], vec![json!("time-rebuilder")]]
    );

    let nothing = session.select(request(false, None, Some(0))).await.unwrap();
    assert!(nothing.rows.is_empty());
    assert_eq!(names(&nothing), ["p.name"]);
    let past_the_end = session.select(request(false, Some(7), None)).await.unwrap();
    assert!(past_the_end.rows.is_empty());
}

#[tokio::test]
async fn nulls_sort_last_ascending_and_first_descending_as_in_a_find() {
    let session = work_day().await;
    let by_minutes = |direction| SelectRequest {
        columns: vec![
            SelectColumn::field("w", "minutes"),
            SelectColumn::field("p", "name"),
        ],
        order: vec![SelectOrder::field("w", "minutes", direction)],
        ..worked_on()
    };
    let minutes = |result: &SelectResponse| {
        plain(result)
            .into_iter()
            .map(|row| row[0].clone())
            .collect::<Vec<_>>()
    };

    let ascending = session
        .select(by_minutes(OrderDirection::Asc))
        .await
        .unwrap();
    assert_eq!(
        minutes(&ascending),
        [
            json!(15),
            json!(20),
            json!(30),
            json!(45),
            json!(60),
            json!(175),
            Value::Null
        ]
    );
    let descending = session
        .select(by_minutes(OrderDirection::Desc))
        .await
        .unwrap();
    assert_eq!(
        minutes(&descending),
        [
            Value::Null,
            json!(175),
            json!(60),
            json!(45),
            json!(30),
            json!(20),
            json!(15)
        ]
    );

    // What a find does today for records that lack the order field: the
    // project with no lead is last ascending and first descending.
    let find = |direction| {
        let session = &session;
        async move {
            let found = session
                .node_find(NodeFindRequest {
                    model: "Project".into(),
                    order: vec![OrderSpec {
                        field: "lead".into(),
                        direction,
                    }],
                    ..Default::default()
                })
                .await
                .unwrap();
            let SessionFindResult::Nodes(nodes) = found else {
                panic!("a flat find returns nodes");
            };
            nodes
                .iter()
                .map(|node| node.props["name"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(
        find(OrderDirection::Asc).await,
        ["grm-rs", "sygnal", "time-rebuilder"]
    );
    assert_eq!(
        find(OrderDirection::Desc).await,
        ["time-rebuilder", "sygnal", "grm-rs"]
    );

    // And the same question as a select gives the same order.
    let select = |direction| SelectRequest {
        model: "Project".into(),
        columns: vec![SelectColumn::field("root", "name")],
        order: vec![SelectOrder::field("root", "lead", direction)],
        ..Default::default()
    };
    let ascending = session.select(select(OrderDirection::Asc)).await.unwrap();
    assert_eq!(
        plain(&ascending),
        vec![
            vec![json!("grm-rs")],
            vec![json!("sygnal")],
            vec![json!("time-rebuilder")]
        ]
    );
    let descending = session.select(select(OrderDirection::Desc)).await.unwrap();
    assert_eq!(
        plain(&descending),
        vec![
            vec![json!("time-rebuilder")],
            vec![json!("sygnal")],
            vec![json!("grm-rs")]
        ]
    );
}

#[tokio::test]
async fn order_may_use_a_field_that_is_not_returned() {
    let session = work_day().await;
    let result = session
        .select(SelectRequest {
            columns: vec![SelectColumn::field("p", "name")],
            order: vec![
                SelectOrder::field("w", "minutes", OrderDirection::Desc),
                asc("root", "label"),
            ],
            limit: Some(3),
            ..worked_on()
        })
        .await
        .unwrap();
    // Null minutes first, then 175 and 60.
    assert_eq!(
        plain(&result),
        vec![
            vec![json!("sygnal")],
            vec![json!("grm-rs")],
            vec![json!("time-rebuilder")]
        ]
    );
}

#[tokio::test]
async fn ids_and_edge_endpoints_are_int_columns() {
    let session = work_day().await;
    let result = session
        .select(SelectRequest {
            id: Some(5),
            columns: vec![
                SelectColumn::field("root", "id"),
                SelectColumn::field("root", "sessionId").named("session"),
                SelectColumn::field("w", "id"),
                SelectColumn::field("w", "from"),
                SelectColumn::field("w", "to"),
                SelectColumn::field("p", "projectId"),
            ],
            order: vec![SelectOrder::field("w", "to", OrderDirection::Desc)],
            ..worked_on()
        })
        .await
        .unwrap();
    assert!(result.columns.iter().all(|column| column.kind
        == SelectColumnKind::Value {
            value_type: RuntimeValueType::Int
        }));
    assert_eq!(
        plain(&result),
        vec![
            vec![json!(5), json!(5), json!(11), json!(5), json!(8), json!(8)],
            vec![json!(5), json!(5), json!(10), json!(5), json!(7), json!(7)],
        ]
    );
}

#[tokio::test]
async fn a_select_with_no_steps_reads_the_root_alone() {
    let session = work_day().await;
    let result = session
        .select(SelectRequest {
            model: "Project".into(),
            alias: Some("p".into()),
            predicates: vec![PropertyPredicate {
                field: "name".into(),
                op: PredicateOp::Contains,
                value: json!("r"),
            }],
            columns: vec![
                SelectColumn::field("p", "name"),
                SelectColumn::field("root", "lead"),
            ],
            order: vec![asc("p", "name")],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(names(&result), ["p.name", "root.lead"]);
    assert_eq!(
        plain(&result),
        vec![
            vec![json!("grm-rs"), json!("laurie")],
            vec![json!("time-rebuilder"), Value::Null],
        ]
    );
}

#[tokio::test]
async fn both_directions_give_one_row_per_path_and_a_self_loop_once() {
    let session = session_from(
        "\
model.define Item itemId name:string:required
link.define LINKS Item Item linkId w:int:optional
node.create Item name=a
node.create Item name=b
node.create Item name=c
edge.create LINKS from=1 to=2 w=1
edge.create LINKS from=1 to=2 w=2
edge.create LINKS from=2 to=1 w=3
edge.create LINKS from=3 to=3 w=4
",
    )
    .await;
    let step = |direction| SelectRequest {
        model: "Item".into(),
        steps: vec![SelectStep::new(direction, "LINKS", "Item")],
        columns: vec![
            SelectColumn::field("root", "name"),
            SelectColumn::field("edge", "w"),
            SelectColumn::field("end", "name"),
        ],
        ..Default::default()
    };

    let both = session
        .select(step(TraversalDirection::Both))
        .await
        .unwrap();
    assert_eq!(
        sorted(plain(&both)),
        sorted(vec![
            // Parallel edges are separate paths.
            vec![json!("a"), json!(1), json!("b")],
            vec![json!("a"), json!(2), json!("b")],
            vec![json!("a"), json!(3), json!("b")],
            vec![json!("b"), json!(1), json!("a")],
            vec![json!("b"), json!(2), json!("a")],
            vec![json!("b"), json!(3), json!("a")],
            // The self-loop is followed once, not once per direction.
            vec![json!("c"), json!(4), json!("c")],
        ])
    );

    let out = session.select(step(TraversalDirection::Out)).await.unwrap();
    assert_eq!(out.rows.len(), 4);
    let incoming = session.select(step(TraversalDirection::In)).await.unwrap();
    assert_eq!(incoming.rows.len(), 4);
}

#[tokio::test]
async fn typed_values_come_back_as_a_find_returns_them() {
    let session = session_from(
        "\
model.define Sample sampleId s:string:optional n:int:optional f:float:optional ok:bool:optional raw:bytes:optional amt:decimal:optional day:date:optional at:datetime:optional dur:duration:optional uid:uuid:optional
node.create Sample s=text n=7 f=1.5 ok=true raw=AQID amt=12.5 day=2026-12-27 at=2026-12-27T10:30:00Z dur=PT90S uid=11111111-2222-3333-4444-555555555555
node.create Sample s=bare
",
    )
    .await;
    let fields = [
        ("s", RuntimeValueType::String),
        ("n", RuntimeValueType::Int),
        ("f", RuntimeValueType::Float),
        ("ok", RuntimeValueType::Bool),
        ("raw", RuntimeValueType::Bytes),
        ("amt", RuntimeValueType::Decimal),
        ("day", RuntimeValueType::Date),
        ("at", RuntimeValueType::DateTime),
        ("dur", RuntimeValueType::Duration),
        ("uid", RuntimeValueType::Uuid),
    ];
    let result = session
        .select(SelectRequest {
            model: "Sample".into(),
            columns: fields
                .iter()
                .map(|(name, _)| SelectColumn::field("root", *name).named(*name))
                .collect(),
            order: vec![asc("root", "id")],
            ..Default::default()
        })
        .await
        .unwrap();

    let SessionFindResult::Nodes(found) = session
        .node_find(NodeFindRequest {
            model: "Sample".into(),
            order: vec![OrderSpec {
                field: "id".into(),
                direction: OrderDirection::Asc,
            }],
            ..Default::default()
        })
        .await
        .unwrap()
    else {
        panic!("a flat find returns nodes");
    };

    for (index, (name, value_type)) in fields.iter().enumerate() {
        assert_eq!(
            result.columns[index].kind,
            SelectColumnKind::Value {
                value_type: *value_type
            }
        );
        // Exactly the stored value, as the find's record holds it.
        assert_eq!(
            result.rows[0][index].as_value(),
            Some(&found[0].props[*name]),
            "{name}"
        );
        // The second node holds only `s`: every other cell is null.
        assert_eq!(result.rows[1][index].is_null(), *name != "s", "{name}");
    }
    assert_eq!(result.rows[0][1].as_value(), Some(&json!(7)));
    assert_eq!(result.rows[0][2].as_value(), Some(&json!(1.5)));
    assert_eq!(
        result.rows[0][6].as_value(),
        Some(&typed_json_object(PrimitiveKind::Date, "2026-12-27"))
    );
}

#[tokio::test]
async fn a_column_on_an_undeclared_field_names_the_field_and_the_model() {
    let session = work_day().await;
    let with = |columns| SelectRequest {
        columns,
        ..worked_on()
    };
    assert!(
        error_of(
            session
                .select(with(vec![SelectColumn::field("p", "nope")]))
                .await
        )
        .contains("unknown field 'nope' for model 'Project'")
    );
    assert!(
        error_of(
            session
                .select(with(vec![SelectColumn::field("w", "nope")]))
                .await
        )
        .contains("unknown field 'nope' for link 'SESSION_WORKED_ON_PROJECT'")
    );
    // A node has no endpoints.
    assert!(
        error_of(
            session
                .select(with(vec![SelectColumn::field("p", "from")]))
                .await
        )
        .contains("unknown field 'from' for model 'Project'")
    );
    let ordered = SelectRequest {
        columns: vec![SelectColumn::var("p")],
        order: vec![asc("root", "nope")],
        ..worked_on()
    };
    assert!(
        error_of(session.select(ordered).await)
            .contains("unknown field 'nope' for model 'WorkSession'")
    );
}

#[tokio::test]
async fn names_must_be_known_unique_and_well_formed() {
    let session = work_day().await;
    let name_column = || vec![SelectColumn::field("root", "label")];

    let unknown = error_of(
        session
            .select(SelectRequest {
                columns: vec![SelectColumn::field("q", "name")],
                ..worked_on()
            })
            .await,
    );
    assert!(
        unknown.contains(
            "unknown name 'q' in column 1; this select defines: root, edge1, end1, edge, end, w, p"
        ),
        "{unknown}"
    );

    // A flat select has no `edge` or `end`.
    let flat = error_of(
        session
            .select(SelectRequest {
                model: "Project".into(),
                columns: vec![SelectColumn::field("end", "name")],
                ..Default::default()
            })
            .await,
    );
    assert!(flat.contains("unknown name 'end' in column 1; this select defines: root"));

    let mut duplicate = worked_on();
    duplicate.alias = Some("p".into());
    duplicate.columns = name_column();
    assert!(error_of(session.select(duplicate).await).contains("duplicate alias 'p'"));

    for reserved in ["root", "edge", "end", "edge1", "end7"] {
        let mut request = worked_on();
        request.steps[0].end_alias = Some(reserved.into());
        request.columns = name_column();
        let message = error_of(session.select(request).await);
        assert!(
            message.contains("is a default name"),
            "{reserved}: {message}"
        );
    }

    for malformed in ["", "1st", "has space", "a.b"] {
        let mut request = worked_on();
        request.alias = Some(malformed.into());
        request.columns = name_column();
        let message = error_of(session.select(request).await);
        assert!(message.contains("invalid alias"), "{malformed}: {message}");
    }

    let same_name = error_of(
        session
            .select(SelectRequest {
                columns: vec![
                    SelectColumn::field("p", "name"),
                    SelectColumn::field("root", "label").named("p.name"),
                ],
                ..worked_on()
            })
            .await,
    );
    assert!(same_name.contains("duplicate column name 'p.name'"));

    // `end` and `p` are one position, but the default column names differ,
    // so both may be returned.
    let twice = session
        .select(SelectRequest {
            columns: vec![
                SelectColumn::field("p", "name"),
                SelectColumn::field("end", "name"),
            ],
            limit: Some(1),
            ..worked_on()
        })
        .await
        .unwrap();
    assert_eq!(names(&twice), ["p.name", "end.name"]);

    let none = error_of(session.select(worked_on()).await);
    assert!(none.contains("at least one column"));
}

#[tokio::test]
async fn order_terms_are_checked() {
    let session = work_day().await;
    let with = |columns, order, distinct| SelectRequest {
        columns,
        order,
        distinct,
        ..worked_on()
    };

    let unknown = error_of(
        session
            .select(with(
                vec![SelectColumn::field("p", "name")],
                vec![SelectOrder::column("minutes", OrderDirection::Asc)],
                false,
            ))
            .await,
    );
    assert!(unknown.contains("unknown order column 'minutes'; the columns are: p.name"));

    let entity = error_of(
        session
            .select(with(
                vec![SelectColumn::var("p")],
                vec![SelectOrder::column("p", OrderDirection::Asc)],
                false,
            ))
            .await,
    );
    assert!(entity.contains("cannot order by column 'p'"));

    // A distinct row does not say which link's minutes it would sort by.
    let hidden = error_of(
        session
            .select(with(
                vec![SelectColumn::field("p", "name")],
                vec![asc("w", "minutes")],
                true,
            ))
            .await,
    );
    assert!(hidden.contains("a distinct select can only be ordered by what its rows hold"));

    // A field of a returned node is fixed by the row.
    session
        .select(with(
            vec![SelectColumn::var("p")],
            vec![asc("p", "name")],
            true,
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn filters_are_typed_as_in_a_find() {
    let session = work_day().await;
    let mut request = worked_on();
    request.columns = vec![SelectColumn::field("p", "name")];
    request.steps[0].edge_predicates = vec![PropertyPredicate {
        field: "minutes".into(),
        op: PredicateOp::Gt,
        value: json!("fifty"),
    }];
    let message = error_of(session.select(request).await);
    assert!(
        message
            .contains("predicate field 'minutes' for link 'SESSION_WORKED_ON_PROJECT' must be int"),
        "{message}"
    );

    // A missing field fails every operator, including `!=`.
    let mut request = worked_on();
    request.columns = vec![SelectColumn::field("p", "name")];
    request.steps[0].edge_predicates = vec![PropertyPredicate {
        field: "minutes".into(),
        op: PredicateOp::Ne,
        value: json!(175),
    }];
    assert_eq!(session.select(request).await.unwrap().rows.len(), 5);

    let unknown_model = session
        .select(SelectRequest {
            model: "Nope".into(),
            columns: vec![SelectColumn::var("root")],
            ..Default::default()
        })
        .await;
    assert!(unknown_model.is_err());
}

#[tokio::test]
async fn existing_finds_answer_as_before() {
    let session = work_day().await;
    let SessionFindResult::Nodes(projects) = session
        .node_find(NodeFindRequest {
            model: "WorkSession".into(),
            traversals: vec![grm_rs::TraversalStepRequest {
                direction: TraversalDirection::Out,
                edge_model: Some("SESSION_WORKED_ON_PROJECT".into()),
                end_model: "Project".into(),
            }],
            ..Default::default()
        })
        .await
        .unwrap()
    else {
        panic!("return=end returns nodes");
    };
    // A find lists each project once, however many paths reach it.
    assert_eq!(
        projects.iter().map(|node| node.id).collect::<Vec<_>>(),
        [6, 7, 8]
    );
}

/// What `distinct` means, written the slow way: keep a row unless it equals
/// one already kept. Any distinct select must return exactly this over the
/// rows of the same select without `distinct`.
fn first_of_each(rows: &[Vec<SelectCell>]) -> Vec<Vec<SelectCell>> {
    let mut kept: Vec<Vec<SelectCell>> = Vec::new();
    for row in rows {
        if !kept.contains(row) {
            kept.push(row.clone());
        }
    }
    kept
}

#[tokio::test]
async fn distinct_tells_values_apart_exactly_as_it_did_before_it_hashed() {
    // The writer accepts a decimal only in its one canonical form (`1.50`
    // is refused) and stores a datetime in UTC, so two stored values of
    // those types that are the same number or the same instant are also the
    // same JSON. The three datetimes below are one instant.
    let samples = [
        "f=0.0",
        "f=-0.0",
        "f=1.0",
        "n=1",
        "n=0",
        "amt=1.5",
        "amt=2.5",
        "at=2026-10-09T10:00:00Z",
        "at=2026-10-09T10:00:00+00:00",
        "at=2026-10-09T12:00:00+02:00",
        "",
        "",
        "f=1.0 n=1",
    ];
    // Sample nodes 1 to 13, then Bag nodes 14 and 15, each linked to every
    // sample, so every sample is on two paths.
    let mut script = String::from(
        "\
model.define Sample sampleId n:int:optional f:float:optional amt:decimal:optional at:datetime:optional
model.define Bag bagId name:string:required
link.define HOLDS Bag Sample holdsId
",
    );
    for sample in samples {
        script.push_str(&format!("node.create Sample {sample}\n"));
    }
    script.push_str("node.create Bag name=first\nnode.create Bag name=second\n");
    for bag in [14, 15] {
        for sample in 1..=samples.len() {
            script.push_str(&format!("edge.create HOLDS from={bag} to={sample}\n"));
        }
    }
    let session = session_from(&script).await;
    let field = |name: &str| SelectColumn::field("end", name).named(name);
    let over = |columns: Vec<SelectColumn>, distinct| SelectRequest {
        model: "Bag".into(),
        steps: vec![SelectStep::out("HOLDS", "Sample")],
        columns,
        distinct,
        ..Default::default()
    };

    // Every choice of columns answers as the slow definition does, in the
    // same order.
    for columns in [
        vec![field("f")],
        vec![field("n")],
        vec![field("amt")],
        vec![field("at")],
        vec![field("f"), field("n")],
        vec![field("n"), field("f")],
        vec![field("f"), field("n"), field("amt"), field("at")],
        vec![SelectColumn::var("end")],
        vec![SelectColumn::var("edge")],
        vec![SelectColumn::var("root"), field("f")],
        vec![SelectColumn::field("end", "id")],
    ] {
        let every_path = session.select(over(columns.clone(), false)).await.unwrap();
        let distinct = session.select(over(columns.clone(), true)).await.unwrap();
        assert_eq!(every_path.rows.len(), 2 * samples.len());
        assert_eq!(
            distinct.rows,
            first_of_each(&every_path.rows),
            "{columns:?}"
        );
        // Equal cells need not be identical (a node is equal by id), so the
        // kept row is also checked to be the first one, cell for cell.
        assert_eq!(
            serde_json::to_string(&distinct.rows).unwrap(),
            serde_json::to_string(&first_of_each(&every_path.rows)).unwrap(),
            "{columns:?}"
        );
    }

    // And these are the answers, so a change to the equality itself shows.
    let distinct_of = async |name: &str| {
        let result = session.select(over(vec![field(name)], true)).await.unwrap();
        result
            .rows
            .iter()
            .map(|row| match &row[0] {
                SelectCell::Value(value) => value.to_string(),
                SelectCell::Null => "null".to_string(),
                other => panic!("a field is a value or null, not {other:?}"),
            })
            .collect::<Vec<_>>()
    };
    // The two zeros are one value, and the first found is the one returned.
    assert_eq!(distinct_of("f").await, ["0.0", "1.0", "null"]);
    assert_eq!(distinct_of("n").await, ["null", "1", "0"]);
    assert_eq!(
        distinct_of("amt").await,
        [
            "null",
            r#"{"$grm_type":"decimal","value":"1.5"}"#,
            r#"{"$grm_type":"decimal","value":"2.5"}"#,
        ]
    );
    assert_eq!(
        distinct_of("at").await,
        [
            "null",
            r#"{"$grm_type":"datetime","value":"2026-10-09T10:00:00Z"}"#
        ]
    );
}

/// Three layers of `width` nodes, every node linked to every node of the
/// next layer: `width` cubed paths from layer A to layer C. Each node's `k`
/// is its place in its layer.
async fn layers(width: usize) -> SessionState {
    let field = |name: &str| grm_rs::FieldSpec {
        name: name.to_string(),
        value_type: grm_rs::FieldValueType::Int,
        required: false,
    };
    let mut session = SessionState::new();
    for model in ["A", "B", "C"] {
        session
            .define_node(grm_rs::DefineNodeRequest {
                name: model.into(),
                id_field: format!("{}Id", model.to_lowercase()),
                fields: vec![field("k")],
            })
            .unwrap();
    }
    for (name, from, to) in [("AB", "A", "B"), ("BC", "B", "C")] {
        session
            .define_edge(grm_rs::DefineEdgeRequest {
                name: name.into(),
                from_model: from.into(),
                to_model: to.into(),
                id_field: format!("{}Id", name.to_lowercase()),
                fields: vec![field("w")],
            })
            .unwrap();
    }
    let mut ids = Vec::new();
    for model in ["A", "B", "C"] {
        let mut layer = Vec::new();
        for k in 0..width {
            let node = session
                .node_create(grm_rs::NodeCreateRequest {
                    model: model.into(),
                    props: [("k".to_string(), json!(k))].into(),
                })
                .await
                .unwrap();
            layer.push(node.id);
        }
        ids.push(layer);
    }
    for (link, layer) in ["AB", "BC"].into_iter().enumerate() {
        for &from in &ids[link] {
            for &to in &ids[link + 1] {
                session
                    .edge_create(grm_rs::EdgeCreateRequest {
                        model: layer.into(),
                        from,
                        to,
                        props: Default::default(),
                    })
                    .await
                    .unwrap();
            }
        }
    }
    session
}

fn through_the_layers() -> SelectRequest {
    SelectRequest {
        model: "A".into(),
        steps: vec![SelectStep::out("AB", "B"), SelectStep::out("BC", "C")],
        ..Default::default()
    }
}

/// A distinct select over 97,336 paths, of which no two give the same row.
/// Comparing each row with every kept row is 4,700 million row comparisons.
/// With distinct put back to doing that, this select took 217 seconds in the
/// build tests run in, where the same select without `distinct` took 0.74;
/// hashing, it takes 0.81. The bound is in terms of the plain select on the
/// same machine, so a slow runner moves both sides. The unit test beside the
/// code covers 200,000 rows; this one covers a whole select at about the
/// most paths the default bound allows.
#[tokio::test]
async fn distinct_over_a_large_result_costs_about_what_the_select_costs() {
    let session = layers(46).await;
    let every_cell = vec![
        SelectColumn::field("root", "k").named("a"),
        SelectColumn::field("end1", "k").named("b"),
        SelectColumn::field("end2", "k").named("c"),
    ];

    let started = std::time::Instant::now();
    let plain = session
        .select(SelectRequest {
            columns: every_cell.clone(),
            ..through_the_layers()
        })
        .await
        .unwrap();
    let plain_took = started.elapsed();
    assert_eq!(plain.rows.len(), 97_336);

    let started = std::time::Instant::now();
    let all_different = session
        .select(SelectRequest {
            columns: every_cell,
            distinct: true,
            ..through_the_layers()
        })
        .await
        .unwrap();
    let distinct_took = started.elapsed();
    // No two paths agree on all three, so nothing is dropped.
    assert_eq!(all_different.rows, plain.rows);

    let many_repeats = session
        .select(SelectRequest {
            columns: vec![
                SelectColumn::field("root", "k").named("a"),
                SelectColumn::field("end2", "k").named("c"),
            ],
            distinct: true,
            ..through_the_layers()
        })
        .await
        .unwrap();
    assert_eq!(many_repeats.rows.len(), 2_116);

    let allowed = plain_took * 3 + std::time::Duration::from_secs(5);
    assert!(
        distinct_took < allowed,
        "the distinct select took {distinct_took:?}; the same select without distinct took \
         {plain_took:?}"
    );
}

// ---------------------------------------------------------------------------
// The bound on the paths a select may match.

fn limit_exceeded(result: grm_rs::Result<SelectResponse>) -> String {
    match result {
        Err(grm_rs::GrmError::LimitExceeded(message)) => message,
        Err(other) => panic!("expected the path bound, got: {other}"),
        Ok(result) => panic!("expected the path bound, got {} rows", result.rows.len()),
    }
}

/// `k` of A, B and C for every path through the layers.
fn every_k() -> SelectRequest {
    SelectRequest {
        columns: vec![
            SelectColumn::field("root", "k").named("a"),
            SelectColumn::field("end1", "k").named("b"),
            SelectColumn::field("end2", "k").named("c"),
        ],
        ..through_the_layers()
    }
}

fn k_is(value: i64) -> Vec<PropertyPredicate> {
    vec![PropertyPredicate {
        field: "k".into(),
        op: PredicateOp::Eq,
        value: json!(value),
    }]
}

#[tokio::test]
async fn a_session_starts_with_the_default_bound_and_a_snapshot_keeps_its_bound() {
    let mut session = SessionState::new();
    assert_eq!(session.max_select_paths(), grm_rs::DEFAULT_MAX_SELECT_PATHS);
    assert_eq!(grm_rs::DEFAULT_MAX_SELECT_PATHS, 100_000);
    session.set_max_select_paths(7);
    assert_eq!(session.max_select_paths(), 7);
    assert_eq!(session.snapshot().max_select_paths(), 7);
}

#[tokio::test]
async fn a_select_under_or_at_the_bound_answers_as_it_does_with_no_bound() {
    // 10 roots, 100 paths to B, 1,000 paths to C.
    let mut session = layers(10).await;
    let requests = [
        every_k(),
        SelectRequest {
            order: vec![
                SelectOrder::column("c", OrderDirection::Desc),
                SelectOrder::column("a", OrderDirection::Asc),
            ],
            offset: Some(7),
            limit: Some(40),
            ..every_k()
        },
        SelectRequest {
            columns: vec![SelectColumn::field("end1", "k")],
            distinct: true,
            ..through_the_layers()
        },
        SelectRequest {
            offset: Some(3),
            limit: Some(5),
            ..every_k()
        },
    ];
    session.set_max_select_paths(usize::MAX);
    let mut unbounded = Vec::new();
    for request in &requests {
        unbounded.push(session.select(request.clone()).await.unwrap());
    }
    assert_eq!(unbounded[0].rows.len(), 1_000);
    assert_eq!(unbounded[1].rows.len(), 40);
    assert_eq!(unbounded[2].rows.len(), 10);
    assert_eq!(unbounded[3].rows, unbounded[0].rows[3..8]);

    // The default, a bound well above the match, and exactly the match.
    for bound in [grm_rs::DEFAULT_MAX_SELECT_PATHS, 5_000, 1_000] {
        session.set_max_select_paths(bound);
        for (request, expected) in requests.iter().zip(&unbounded) {
            assert_eq!(
                &session.select(request.clone()).await.unwrap(),
                expected,
                "bound {bound}: {request:?}"
            );
        }
    }
}

#[tokio::test]
async fn one_path_over_the_bound_fails_with_an_error_that_names_it() {
    let mut session = layers(10).await;
    session.set_max_select_paths(999);

    let message = limit_exceeded(session.select(every_k()).await);
    assert_eq!(
        message,
        "this select matches too many paths: more than 999 paths reach 'C' at step 2, and \
         max_select_paths is 999. No rows are returned, because part of a result is not the \
         result. To narrow the select, give the root an id or a filter, or filter a step's edge \
         or end; set a limit, which lets a select with no order stop at the rows it returns. \
         Otherwise raise max_select_paths."
    );
    let shown = session.select(every_k()).await.unwrap_err().to_string();
    assert!(shown.starts_with("limit exceeded: this select matches too many paths"));

    // Neither order, distinct, offset nor limit rescues a match over the
    // bound when every path is needed to know the rows.
    let sorted = SelectRequest {
        order: vec![SelectOrder::column("c", OrderDirection::Asc)],
        limit: Some(5),
        ..every_k()
    };
    let sorted_message = limit_exceeded(session.select(sorted.clone()).await);
    assert!(
        sorted_message.contains(
            "offset and limit do not reduce it, because every path is matched before the rows \
             are sorted or made distinct"
        ),
        "{sorted_message}"
    );
    let distinct = SelectRequest {
        columns: vec![SelectColumn::field("root", "k")],
        distinct: true,
        offset: Some(1),
        limit: Some(2),
        ..through_the_layers()
    };
    limit_exceeded(session.select(distinct.clone()).await);

    // The step that went over is the one named, with the model it reaches.
    session.set_max_select_paths(99);
    let to_b = SelectRequest {
        model: "A".into(),
        steps: vec![SelectStep::out("AB", "B")],
        columns: vec![SelectColumn::field("end", "k")],
        order: vec![SelectOrder::column("end.k", OrderDirection::Asc)],
        ..Default::default()
    };
    let at_b = limit_exceeded(session.select(to_b).await);
    assert!(
        at_b.contains("more than 99 paths reach 'B' at step 1"),
        "{at_b}"
    );
    session.set_max_select_paths(9);
    let at_root = limit_exceeded(session.select(sorted.clone()).await);
    assert!(at_root.contains("more than 9 'A' roots match"), "{at_root}");

    // Exactly at the bound they all succeed.
    session.set_max_select_paths(1_000);
    assert_eq!(session.select(every_k()).await.unwrap().rows.len(), 1_000);
    assert_eq!(session.select(sorted).await.unwrap().rows.len(), 5);
    assert_eq!(
        plain(&session.select(distinct).await.unwrap()),
        vec![vec![json!(1)], vec![json!(2)]]
    );
}

#[tokio::test]
async fn the_bound_counts_paths_that_pass_the_filters() {
    let mut session = layers(10).await;

    // Only C 3: 10 roots, 100 paths to B, 100 paths to C.
    let mut to_one_c = SelectRequest {
        order: vec![SelectOrder::column("a", OrderDirection::Asc)],
        ..every_k()
    };
    to_one_c.steps[1].end_predicates = k_is(3);
    session.set_max_select_paths(100);
    assert_eq!(
        session.select(to_one_c.clone()).await.unwrap().rows.len(),
        100
    );
    session.set_max_select_paths(99);
    let message = limit_exceeded(session.select(to_one_c.clone()).await);
    assert!(
        message.contains("more than 99 paths reach 'B' at step 1"),
        "{message}"
    );

    // Only B 3 as well: 10 roots, 10 paths to B, 10 paths to C.
    let mut through_one_b = to_one_c.clone();
    through_one_b.steps[0].end_predicates = k_is(3);
    session.set_max_select_paths(10);
    assert_eq!(
        session
            .select(through_one_b.clone())
            .await
            .unwrap()
            .rows
            .len(),
        10
    );
    session.set_max_select_paths(9);
    let message = limit_exceeded(session.select(through_one_b.clone()).await);
    assert!(message.contains("more than 9 'A' roots match"), "{message}");

    // Only A 3 too, by a filter and then by id: one path.
    session.set_max_select_paths(1);
    let one_path = SelectRequest {
        predicates: k_is(3),
        ..through_one_b.clone()
    };
    assert_eq!(
        plain(&session.select(one_path).await.unwrap()),
        vec![vec![json!(3), json!(3), json!(3)]]
    );
    let root_id = session
        .select(SelectRequest {
            model: "A".into(),
            columns: vec![SelectColumn::field("root", "id")],
            predicates: k_is(3),
            ..Default::default()
        })
        .await
        .unwrap()
        .rows[0][0]
        .as_value()
        .and_then(Value::as_i64)
        .unwrap();
    let by_id = SelectRequest {
        id: Some(root_id),
        ..through_one_b
    };
    assert_eq!(
        plain(&session.select(by_id).await.unwrap()),
        vec![vec![json!(3), json!(3), json!(3)]]
    );
    session.set_max_select_paths(0);
    limit_exceeded(session.select(to_one_c).await);
}

#[tokio::test]
async fn a_select_with_a_limit_and_no_order_stops_at_the_rows_it_returns() {
    // 10 roots, 100 paths to B, 1,000 paths to C.
    let mut session = layers(10).await;
    session.set_max_select_paths(usize::MAX);
    let everything = session.select(every_k()).await.unwrap();

    // The first 25 rows need the first root, three of its B nodes and 25
    // paths to C. A bound of 25 allows that, though the match is 1,000.
    session.set_max_select_paths(25);
    let first = session
        .select(SelectRequest {
            limit: Some(25),
            ..every_k()
        })
        .await
        .unwrap();
    assert_eq!(first.rows, everything.rows[..25]);
    // Offset rows are matched too: 20 skipped and 5 returned is 25 paths.
    let page = session
        .select(SelectRequest {
            offset: Some(20),
            limit: Some(5),
            ..every_k()
        })
        .await
        .unwrap();
    assert_eq!(page.rows, everything.rows[20..25]);
    // One more row is one more path than the bound allows.
    let message = limit_exceeded(
        session
            .select(SelectRequest {
                offset: Some(20),
                limit: Some(6),
                ..every_k()
            })
            .await,
    );
    assert!(
        message.contains("more than 25 paths reach 'C' at step 2"),
        "{message}"
    );

    // Filters are applied while matching, so they do not prevent the stop.
    let mut filtered = SelectRequest {
        limit: Some(25),
        ..every_k()
    };
    filtered.steps[1].end_predicates = k_is(3);
    let expected = everything
        .rows
        .iter()
        .filter(|row| row[2] == SelectCell::Value(json!(3)))
        .take(25)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(session.select(filtered).await.unwrap().rows, expected);

    // An order or distinct needs every path, so the limit no longer helps.
    limit_exceeded(
        session
            .select(SelectRequest {
                order: vec![SelectOrder::column("a", OrderDirection::Asc)],
                limit: Some(25),
                ..every_k()
            })
            .await,
    );
    limit_exceeded(
        session
            .select(SelectRequest {
                distinct: true,
                limit: Some(25),
                ..every_k()
            })
            .await,
    );
    // And with no limit there is nothing to stop at.
    limit_exceeded(session.select(every_k()).await);
    // A limit of nothing matches nothing.
    session.set_max_select_paths(0);
    let none = session
        .select(SelectRequest {
            limit: Some(0),
            ..every_k()
        })
        .await
        .unwrap();
    assert!(none.rows.is_empty());
    assert_eq!(none.columns, everything.columns);
}

#[tokio::test]
async fn a_refused_select_leaves_the_session_as_it_was_and_a_find_is_not_bounded() {
    let mut session = layers(10).await;
    session.set_max_select_paths(1);
    limit_exceeded(session.select(every_k()).await);

    // A find over the same 1,000 paths answers as it always has.
    let SessionFindResult::Nodes(found) = session
        .node_find(NodeFindRequest {
            model: "A".into(),
            traversals: vec![
                grm_rs::TraversalStepRequest {
                    direction: TraversalDirection::Out,
                    edge_model: Some("AB".into()),
                    end_model: "B".into(),
                },
                grm_rs::TraversalStepRequest {
                    direction: TraversalDirection::Out,
                    edge_model: Some("BC".into()),
                    end_model: "C".into(),
                },
            ],
            end_predicates: vec![PropertyPredicate {
                field: "k".into(),
                op: PredicateOp::Ge,
                value: json!(0),
            }],
            ..Default::default()
        })
        .await
        .unwrap()
    else {
        panic!("return=end returns nodes");
    };
    assert_eq!(found.len(), 10);

    // And the select answers once the bound allows it.
    session.set_max_select_paths(1_000);
    assert_eq!(session.select(every_k()).await.unwrap().rows.len(), 1_000);
}
