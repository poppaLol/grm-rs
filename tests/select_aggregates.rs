//! Aggregation in the typed `select` request (ADR 0017 step 2, issue #154).
//!
//! A select with `aggregates` groups its matched paths by its `columns` and
//! returns one row per group. These tests pin what each function returns,
//! what it does with missing values and with nothing at all, what is
//! refused, how typed values are totalled, and that an aggregate is bounded
//! by the paths it reads.

use std::io::Cursor;

use grm_rs::{
    CliSession, DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType,
    GrmError, NodeCreateRequest, OrderDirection, PredicateOp, PrimitiveKind, PropertyPredicate,
    RuntimeValueType, SelectAggregate, SelectAggregateFunction, SelectCell, SelectColumn,
    SelectColumnKind, SelectOrder, SelectRequest, SelectResponse, SelectStep, SessionState,
    typed_json_object,
};
use serde_json::{Value, json};

/// The work day of `tests/select_rows.rs`: four sessions and three projects.
///
/// Minutes per project: grm-rs 175 + 20 + 45, time-rebuilder 30 + 60, and
/// sygnal 15 and one link with no `minutes`. `time-rebuilder` has no `lead`.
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

async fn work_day() -> SessionState {
    let input = Cursor::new(format!("{WORK_DAY}session.exit\n"));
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

const SAMPLE_FIELDS: [(&str, FieldValueType); 10] = [
    ("s", FieldValueType::String),
    ("n", FieldValueType::Int),
    ("f", FieldValueType::Float),
    ("ok", FieldValueType::Bool),
    ("raw", FieldValueType::Bytes),
    ("amt", FieldValueType::Decimal),
    ("day", FieldValueType::Date),
    ("at", FieldValueType::DateTime),
    ("dur", FieldValueType::Duration),
    ("uid", FieldValueType::Uuid),
];

/// A session with one model, `Sample`, that has an optional field of every
/// type named after it (`s`, `n`, `f`, `ok`, `raw`, `amt`, `day`, `at`,
/// `dur`, `uid`), and one node per entry of `nodes`.
async fn samples(nodes: &[Value]) -> SessionState {
    let mut session = SessionState::new();
    session
        .define_node(DefineNodeRequest {
            name: "Sample".into(),
            id_field: "sampleId".into(),
            fields: SAMPLE_FIELDS
                .iter()
                .map(|(name, value_type)| FieldSpec {
                    name: name.to_string(),
                    value_type: *value_type,
                    required: false,
                })
                .collect(),
        })
        .unwrap();
    for node in nodes {
        session
            .node_create(NodeCreateRequest {
                model: "Sample".into(),
                props: node
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            })
            .await
            .unwrap();
    }
    session
}

fn decimal(text: &str) -> Value {
    typed_json_object(PrimitiveKind::Decimal, text)
}

fn duration(text: &str) -> Value {
    typed_json_object(PrimitiveKind::Duration, text)
}

fn date(text: &str) -> Value {
    typed_json_object(PrimitiveKind::Date, text)
}

fn datetime(text: &str) -> Value {
    typed_json_object(PrimitiveKind::DateTime, text)
}

fn bytes(text: &str) -> Value {
    typed_json_object(PrimitiveKind::Bytes, text)
}

/// One aggregate over every `Sample`, with no grouping.
fn over_samples(aggregates: Vec<SelectAggregate>) -> SelectRequest {
    SelectRequest {
        model: "Sample".into(),
        aggregates,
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

fn value_types(result: &SelectResponse) -> Vec<RuntimeValueType> {
    result
        .columns
        .iter()
        .map(|column| match &column.kind {
            SelectColumnKind::Value { value_type } => *value_type,
            other => panic!("expected a value column, got {other:?}"),
        })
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

/// The one row of a select with no grouping columns, as plain JSON.
async fn one_row(session: &SessionState, request: SelectRequest) -> Vec<Value> {
    let result = session.select(request).await.unwrap();
    let mut rows = plain(&result);
    assert_eq!(rows.len(), 1, "no grouping columns means exactly one row");
    rows.remove(0)
}

fn error_of(result: grm_rs::Result<SelectResponse>) -> String {
    match result {
        Err(GrmError::Constraint(message)) => message,
        Err(other) => panic!("expected the request to be refused as invalid, got: {other}"),
        Ok(result) => panic!("expected a refusal, got {:?}", plain(&result)),
    }
}

fn by_column(name: &str, direction: OrderDirection) -> SelectOrder {
    SelectOrder::column(name, direction)
}

// ---------------------------------------------------------------------------
// What an aggregated select returns.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn minutes_and_sessions_per_project_in_one_request() {
    let session = work_day().await;
    let result = session
        .select(SelectRequest {
            columns: vec![SelectColumn::field("p", "name")],
            aggregates: vec![
                SelectAggregate::sum("w", "minutes").named("minutes"),
                SelectAggregate::count_rows().named("sessions"),
                SelectAggregate::count("w", "minutes"),
            ],
            order: vec![by_column("minutes", OrderDirection::Desc)],
            ..worked_on()
        })
        .await
        .unwrap();

    // The grouping columns come first, then the aggregates as written.
    assert_eq!(
        names(&result),
        ["p.name", "minutes", "sessions", "count(w.minutes)"]
    );
    assert_eq!(
        value_types(&result),
        [
            RuntimeValueType::String,
            RuntimeValueType::Int,
            RuntimeValueType::Int,
            RuntimeValueType::Int,
        ]
    );
    assert_eq!(
        plain(&result),
        vec![
            vec![json!("grm-rs"), json!(240), json!(3), json!(3)],
            vec![json!("time-rebuilder"), json!(90), json!(2), json!(2)],
            // One of sygnal's two links has no minutes: it is a path, so it
            // is counted, and it adds nothing to the total.
            vec![json!("sygnal"), json!(15), json!(2), json!(1)],
        ]
    );
}

#[tokio::test]
async fn with_no_columns_everything_is_one_group_and_one_row() {
    let session = work_day().await;
    let result = session
        .select(SelectRequest {
            aggregates: vec![
                SelectAggregate::count_rows(),
                SelectAggregate::count("w", "minutes"),
                SelectAggregate::count_distinct("w", "minutes"),
                SelectAggregate::count_distinct_records("p"),
                SelectAggregate::count_distinct("p", "lead"),
                SelectAggregate::sum("w", "minutes"),
                SelectAggregate::min("w", "minutes"),
                SelectAggregate::max("w", "minutes"),
                SelectAggregate::avg("w", "minutes"),
                SelectAggregate::min("p", "name"),
                SelectAggregate::max("root", "label"),
            ],
            ..worked_on()
        })
        .await
        .unwrap();

    assert_eq!(
        names(&result),
        [
            "count(*)",
            "count(w.minutes)",
            "count(distinct w.minutes)",
            "count(distinct p)",
            "count(distinct p.lead)",
            "sum(w.minutes)",
            "min(w.minutes)",
            "max(w.minutes)",
            "avg(w.minutes)",
            "min(p.name)",
            "max(root.label)",
        ]
    );
    assert_eq!(
        value_types(&result),
        [
            RuntimeValueType::Int,
            RuntimeValueType::Int,
            RuntimeValueType::Int,
            RuntimeValueType::Int,
            RuntimeValueType::Int,
            RuntimeValueType::Int,
            RuntimeValueType::Int,
            RuntimeValueType::Int,
            // An average is a float whatever it averages.
            RuntimeValueType::Float,
            RuntimeValueType::String,
            RuntimeValueType::String,
        ]
    );
    assert_eq!(
        plain(&result),
        vec![vec![
            json!(7),
            json!(6),
            json!(6),
            json!(3),
            // laurie and sam; the project with no lead adds no value.
            json!(2),
            json!(345),
            json!(15),
            json!(175),
            json!(57.5),
            json!("grm-rs"),
            json!("s136"),
        ]]
    );
}

#[tokio::test]
async fn a_count_of_a_whole_position_counts_the_paths() {
    let session = work_day().await;
    let row = one_row(
        &session,
        SelectRequest {
            aggregates: vec![
                SelectAggregate {
                    function: SelectAggregateFunction::Count,
                    var: Some("p".into()),
                    field: None,
                    name: None,
                },
                SelectAggregate::count_distinct_records("w"),
                SelectAggregate::count_distinct_records("root"),
                SelectAggregate::count_distinct("w", "to"),
                SelectAggregate::min("w", "id"),
                SelectAggregate::max("p", "projectId"),
            ],
            ..worked_on()
        },
    )
    .await;
    // A path always has a node at every position, so counting one counts
    // the paths; there are 7 links, from 4 sessions to 3 projects.
    assert_eq!(
        row,
        [json!(7), json!(7), json!(4), json!(3), json!(5), json!(8)]
    );
}

#[tokio::test]
async fn paths_that_lack_the_grouping_field_form_one_group() {
    let session = work_day().await;
    let request = SelectRequest {
        columns: vec![SelectColumn::field("p", "lead").named("lead")],
        aggregates: vec![
            SelectAggregate::sum("w", "minutes").named("minutes"),
            SelectAggregate::count_rows().named("links"),
        ],
        ..worked_on()
    };
    let ascending = session
        .select(SelectRequest {
            order: vec![by_column("lead", OrderDirection::Asc)],
            ..request.clone()
        })
        .await
        .unwrap();
    assert_eq!(
        plain(&ascending),
        vec![
            vec![json!("laurie"), json!(240), json!(3)],
            vec![json!("sam"), json!(15), json!(2)],
            // time-rebuilder has no lead. Its links are a group, and the
            // null sorts last ascending, as a null does in any select.
            vec![Value::Null, json!(90), json!(2)],
        ]
    );
    let descending = session
        .select(SelectRequest {
            order: vec![by_column("lead", OrderDirection::Desc)],
            ..request
        })
        .await
        .unwrap();
    assert_eq!(
        plain(&descending)
            .iter()
            .map(|row| &row[0])
            .collect::<Vec<_>>(),
        [&Value::Null, &json!("sam"), &json!("laurie")]
    );
}

#[tokio::test]
async fn a_group_may_be_a_whole_node_and_be_ordered_by_one_of_its_fields() {
    let session = work_day().await;
    let result = session
        .select(SelectRequest {
            columns: vec![SelectColumn::var("p")],
            aggregates: vec![SelectAggregate::count_rows().named("links")],
            order: vec![SelectOrder::field("p", "name", OrderDirection::Desc)],
            ..worked_on()
        })
        .await
        .unwrap();
    assert_eq!(
        result.columns[0].kind,
        SelectColumnKind::Node {
            model: "Project".into()
        }
    );
    assert_eq!(
        plain(&result),
        vec![
            vec![json!("node:7"), json!(2)],
            vec![json!("node:8"), json!(2)],
            vec![json!("node:6"), json!(3)],
        ]
    );
    // The cell is the whole node.
    let SelectCell::Node(project) = &result.rows[0][0] else {
        panic!("expected a node");
    };
    assert_eq!(project.props["name"], json!("time-rebuilder"));
}

#[tokio::test]
async fn several_grouping_columns_group_by_all_of_them() {
    let session = work_day().await;
    let result = session
        .select(SelectRequest {
            model: "Day".into(),
            steps: vec![
                SelectStep::out("DAY_HAS_SESSION", "WorkSession").end_alias("s"),
                SelectStep::out("SESSION_WORKED_ON_PROJECT", "Project")
                    .edge_alias("w")
                    .end_alias("p"),
            ],
            columns: vec![
                SelectColumn::field("root", "date").named("day"),
                SelectColumn::field("p", "name").named("project"),
            ],
            aggregates: vec![
                SelectAggregate::sum("w", "minutes").named("minutes"),
                SelectAggregate::count_distinct_records("s").named("sessions"),
            ],
            order: vec![by_column("project", OrderDirection::Asc)],
            ..Default::default()
        })
        .await
        .unwrap();
    let day = date("2026-10-09");
    assert_eq!(
        plain(&result),
        vec![
            vec![day.clone(), json!("grm-rs"), json!(240), json!(3)],
            vec![day.clone(), json!("sygnal"), json!(15), json!(2)],
            vec![day, json!("time-rebuilder"), json!(90), json!(2)],
        ]
    );
}

// ---------------------------------------------------------------------------
// Nothing matched, and nothing to add.
// ---------------------------------------------------------------------------

fn label_is(label: &str) -> Vec<PropertyPredicate> {
    vec![PropertyPredicate {
        field: "label".into(),
        op: PredicateOp::Eq,
        value: json!(label),
    }]
}

#[tokio::test]
async fn a_select_that_matches_nothing_has_no_groups_or_one_empty_group() {
    let session = work_day().await;
    let aggregates = vec![
        SelectAggregate::count_rows(),
        SelectAggregate::count("w", "minutes"),
        SelectAggregate::count_distinct("w", "minutes"),
        SelectAggregate::sum("w", "minutes"),
        SelectAggregate::min("w", "minutes"),
        SelectAggregate::max("w", "minutes"),
        SelectAggregate::avg("w", "minutes"),
    ];
    let nothing = SelectRequest {
        predicates: label_is("no-such-session"),
        aggregates,
        ..worked_on()
    };

    // With no grouping columns there is still the one group: a count of
    // nothing is 0, a sum of nothing is the zero of its type, and there is
    // no least, greatest or mean value of nothing.
    let row = one_row(&session, nothing.clone()).await;
    assert_eq!(
        row,
        [
            json!(0),
            json!(0),
            json!(0),
            json!(0),
            Value::Null,
            Value::Null,
            Value::Null,
        ]
    );

    // With a grouping column there is no path to make a group from.
    let grouped = session
        .select(SelectRequest {
            columns: vec![SelectColumn::field("p", "name")],
            ..nothing
        })
        .await
        .unwrap();
    assert_eq!(grouped.columns.len(), 8);
    assert!(grouped.rows.is_empty());
}

#[tokio::test]
async fn the_sum_of_nothing_is_the_zero_of_the_fields_type() {
    let session = samples(&[]).await;
    let result = session
        .select(over_samples(vec![
            SelectAggregate::sum("root", "n"),
            SelectAggregate::sum("root", "f"),
            SelectAggregate::sum("root", "amt"),
            SelectAggregate::sum("root", "dur"),
        ]))
        .await
        .unwrap();
    assert_eq!(
        value_types(&result),
        [
            RuntimeValueType::Int,
            RuntimeValueType::Float,
            RuntimeValueType::Decimal,
            RuntimeValueType::Duration,
        ]
    );
    let row = &plain(&result)[0];
    assert_eq!(row[0], json!(0));
    // A float zero, not the int 0: the two are different typed values.
    assert!(row[1].as_number().unwrap().is_f64());
    assert_eq!(row[1], json!(0.0));
    assert_eq!(row[2], decimal("0"));
    assert_eq!(row[3], duration("PT0S"));
}

#[tokio::test]
async fn a_group_whose_values_are_all_missing_counts_its_paths_and_totals_nothing() {
    let session = work_day().await;
    // s136 worked on sygnal with no minutes recorded, and on
    // time-rebuilder for 60.
    let result = session
        .select(SelectRequest {
            predicates: label_is("s136"),
            columns: vec![SelectColumn::field("p", "name")],
            aggregates: vec![
                SelectAggregate::count_rows(),
                SelectAggregate::count("w", "minutes"),
                SelectAggregate::count_distinct("w", "minutes"),
                SelectAggregate::sum("w", "minutes"),
                SelectAggregate::min("w", "minutes"),
                SelectAggregate::max("w", "minutes"),
                SelectAggregate::avg("w", "minutes"),
            ],
            order: vec![by_column("p.name", OrderDirection::Asc)],
            ..worked_on()
        })
        .await
        .unwrap();
    assert_eq!(
        plain(&result),
        vec![
            vec![
                json!("sygnal"),
                json!(1),
                json!(0),
                json!(0),
                json!(0),
                Value::Null,
                Value::Null,
                Value::Null,
            ],
            vec![
                json!("time-rebuilder"),
                json!(1),
                json!(1),
                json!(1),
                json!(60),
                json!(60),
                json!(60),
                json!(60.0),
            ],
        ]
    );
}

// ---------------------------------------------------------------------------
// Typed values.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn every_type_is_totalled_and_ranked_by_its_own_rules() {
    let session = samples(&[
        json!({
            "s": "pear", "n": 7, "f": 1.5, "ok": true, "raw": bytes("+w=="),
            "amt": decimal("12.5"), "day": date("2026-12-27"),
            "at": datetime("2026-12-27T10:30:00Z"), "dur": duration("PT90S"),
            "uid": typed_json_object(PrimitiveKind::Uuid, "22222222-2222-3333-4444-555555555555"),
        }),
        json!({
            "s": "Apple", "n": -3, "f": 0.25, "ok": false, "raw": bytes("AQ=="),
            "amt": decimal("-0.125"), "day": date("2026-02-01"),
            "at": datetime("2026-12-27T09:45:00Z"), "dur": duration("PT0.5S"),
            "uid": typed_json_object(PrimitiveKind::Uuid, "11111111-2222-3333-4444-555555555555"),
        }),
        // A node that holds nothing: every function skips it.
        json!({}),
        json!({"s": "fig", "n": 10, "f": 2.0, "amt": decimal("100"), "dur": duration("-PT30S")}),
    ])
    .await;

    let sums = session
        .select(over_samples(vec![
            SelectAggregate::sum("root", "n"),
            SelectAggregate::sum("root", "f"),
            SelectAggregate::sum("root", "amt"),
            SelectAggregate::sum("root", "dur"),
            SelectAggregate::avg("root", "n"),
            SelectAggregate::avg("root", "f"),
        ]))
        .await
        .unwrap();
    assert_eq!(
        plain(&sums),
        vec![vec![
            json!(14),
            json!(3.75),
            // Exact: 12.5 - 0.125 + 100.
            decimal("112.375"),
            // 90 + 0.5 - 30 seconds.
            duration("PT60.5S"),
            json!(14.0 / 3.0),
            json!(1.25),
        ]]
    );
    assert_eq!(
        value_types(&sums),
        [
            RuntimeValueType::Int,
            RuntimeValueType::Float,
            RuntimeValueType::Decimal,
            RuntimeValueType::Duration,
            RuntimeValueType::Float,
            RuntimeValueType::Float,
        ]
    );

    // Min and max take every type and return the field's own type, by the
    // order an order term uses.
    let fields = SAMPLE_FIELDS.map(|(name, _)| name);
    let extremes = session
        .select(over_samples(
            fields
                .iter()
                .flat_map(|field| {
                    [
                        SelectAggregate::min("root", *field),
                        SelectAggregate::max("root", *field),
                    ]
                })
                .collect(),
        ))
        .await
        .unwrap();
    let expected_types = SAMPLE_FIELDS
        .iter()
        .flat_map(|(_, value_type)| {
            let value_type = RuntimeValueType::from(*value_type);
            [value_type, value_type]
        })
        .collect::<Vec<_>>();
    assert_eq!(value_types(&extremes), expected_types);
    let row = plain(&extremes).remove(0);
    let pair = |field: &str| {
        let index = 2 * fields.iter().position(|known| *known == field).unwrap();
        (row[index].clone(), row[index + 1].clone())
    };
    // Strings compare by code point, so a capital sorts before lower case.
    assert_eq!(pair("s"), (json!("Apple"), json!("pear")));
    assert_eq!(pair("n"), (json!(-3), json!(10)));
    assert_eq!(pair("f"), (json!(0.25), json!(2.0)));
    assert_eq!(pair("ok"), (json!(false), json!(true)));
    // Bytes compare as bytes: 0x01 is below 0xfb though `+w==` sorts before
    // `AQ==` as text.
    assert_eq!(pair("raw"), (bytes("AQ=="), bytes("+w==")));
    // Decimals compare as numbers: as text "-0.125" < "100" < "12.5".
    assert_eq!(pair("amt"), (decimal("-0.125"), decimal("100")));
    assert_eq!(pair("day"), (date("2026-02-01"), date("2026-12-27")));
    assert_eq!(
        pair("at"),
        (
            datetime("2026-12-27T09:45:00Z"),
            datetime("2026-12-27T10:30:00Z")
        )
    );
    assert_eq!(pair("dur"), (duration("-PT30S"), duration("PT90S")));
    assert_eq!(
        pair("uid").0,
        typed_json_object(PrimitiveKind::Uuid, "11111111-2222-3333-4444-555555555555")
    );

    // Count and count distinct take every type too.
    let counts = session
        .select(over_samples(
            fields
                .iter()
                .flat_map(|field| {
                    [
                        SelectAggregate::count("root", *field),
                        SelectAggregate::count_distinct("root", *field),
                    ]
                })
                .collect(),
        ))
        .await
        .unwrap();
    let row = plain(&counts).remove(0);
    for (index, field) in fields.iter().enumerate() {
        let holders = if ["s", "n", "f", "amt", "dur"].contains(field) {
            3
        } else {
            2
        };
        assert_eq!(row[2 * index], json!(holders), "count({field})");
        assert_eq!(
            row[2 * index + 1],
            json!(holders),
            "count(distinct {field})"
        );
    }
}

#[tokio::test]
async fn a_function_is_refused_for_a_type_it_does_not_take() {
    let session = samples(&[json!({"s": "12", "n": 1})]).await;

    // Sum adds int, float, decimal and duration. A string that looks like a
    // number is still a string.
    for (field, type_name) in [
        ("s", "string"),
        ("ok", "bool"),
        ("raw", "bytes"),
        ("day", "date"),
        ("at", "datetime"),
        ("uid", "uuid"),
    ] {
        let message = error_of(
            session
                .select(over_samples(vec![SelectAggregate::sum("root", field)]))
                .await,
        );
        assert_eq!(
            message,
            format!(
                "sum(root.{field}) cannot be computed: the field is {type_name}, and sum takes \
                 int, float, decimal or duration"
            )
        );
    }

    // Avg returns a float, so it takes only what a float can hold.
    for (field, type_name) in [
        ("s", "string"),
        ("ok", "bool"),
        ("raw", "bytes"),
        ("amt", "decimal"),
        ("day", "date"),
        ("at", "datetime"),
        ("dur", "duration"),
        ("uid", "uuid"),
    ] {
        let message = error_of(
            session
                .select(over_samples(vec![SelectAggregate::avg("root", field)]))
                .await,
        );
        assert_eq!(
            message,
            format!(
                "avg(root.{field}) cannot be computed: the field is {type_name}, and avg takes \
                 int or float"
            )
        );
    }

    // Only a count reads a whole node or edge.
    for function in [
        SelectAggregateFunction::Sum,
        SelectAggregateFunction::Min,
        SelectAggregateFunction::Max,
        SelectAggregateFunction::Avg,
    ] {
        let message = error_of(
            session
                .select(over_samples(vec![SelectAggregate {
                    function,
                    var: Some("root".into()),
                    field: None,
                    name: None,
                }]))
                .await,
        );
        assert!(
            message.contains("reads whole nodes or edges") && message.contains("(root)"),
            "{message}"
        );
    }

    // Only a count of paths reads nothing.
    for function in [
        SelectAggregateFunction::CountDistinct,
        SelectAggregateFunction::Sum,
        SelectAggregateFunction::Min,
        SelectAggregateFunction::Max,
        SelectAggregateFunction::Avg,
    ] {
        let message = error_of(
            session
                .select(over_samples(vec![SelectAggregate {
                    function,
                    var: None,
                    field: None,
                    name: None,
                }]))
                .await,
        );
        assert!(message.contains("reads nothing"), "{message}");
    }
    let message = error_of(
        session
            .select(over_samples(vec![SelectAggregate {
                function: SelectAggregateFunction::Sum,
                var: None,
                field: Some("n".into()),
                name: None,
            }]))
            .await,
    );
    assert!(message.contains("no position to read it from"), "{message}");

    // A refused aggregate refuses the whole select, also beside a good one.
    let message = error_of(
        session
            .select(over_samples(vec![
                SelectAggregate::sum("root", "n"),
                SelectAggregate::sum("root", "s"),
            ]))
            .await,
    );
    assert!(message.starts_with("sum(root.s) cannot"), "{message}");
}

#[tokio::test]
async fn an_int_sum_that_overflows_is_an_error_and_never_a_wrapped_number() {
    let session = samples(&[
        json!({"s": "big", "n": i64::MAX}),
        json!({"s": "big", "n": 1}),
        json!({"s": "small", "n": 5}),
    ])
    .await;

    let message = error_of(
        session
            .select(over_samples(vec![
                SelectAggregate::sum("root", "n").named("total"),
            ]))
            .await,
    );
    assert_eq!(
        message,
        "sum(root.n) overflows: the total is outside the int range (-9223372036854775808 to \
         9223372036854775807). No total is returned."
    );

    // One group that overflows fails the select: the other group's total is
    // not returned beside a hole.
    let grouped = SelectRequest {
        columns: vec![SelectColumn::field("root", "s")],
        ..over_samples(vec![SelectAggregate::sum("root", "n")])
    };
    error_of(session.select(grouped.clone()).await);

    // The group that does not overflow is fine when it is asked for alone.
    let small = session
        .select(SelectRequest {
            predicates: vec![PropertyPredicate {
                field: "s".into(),
                op: PredicateOp::Eq,
                value: json!("small"),
            }],
            ..grouped
        })
        .await
        .unwrap();
    assert_eq!(plain(&small), vec![vec![json!("small"), json!(5)]]);

    // An average of the same values cannot overflow, and neither can min,
    // max or the counts.
    let row = one_row(
        &session,
        over_samples(vec![
            SelectAggregate::avg("root", "n"),
            SelectAggregate::max("root", "n"),
            SelectAggregate::count("root", "n"),
        ]),
    )
    .await;
    assert_eq!(
        row,
        [
            json!((i128::from(i64::MAX) + 6) as f64 / 3.0),
            json!(i64::MAX),
            json!(3)
        ]
    );
}

#[tokio::test]
async fn an_int_sum_checks_the_total_and_not_the_steps_to_it() {
    // In this order a running i64 total would overflow at the second value
    // and come back into range at the third.
    for (values, total) in [
        ([i64::MAX, 1, -1], i64::MAX),
        ([1, i64::MAX, -1], i64::MAX),
        ([-1, 1, i64::MAX], i64::MAX),
        ([i64::MIN, -1, 1], i64::MIN),
    ] {
        let session = samples(&values.map(|n| json!({"n": n}))).await;
        let row = one_row(
            &session,
            over_samples(vec![SelectAggregate::sum("root", "n")]),
        )
        .await;
        assert_eq!(row, [json!(total)]);
    }
    // The totals at the very ends of the range are returned.
    let session = samples(&[json!({"n": i64::MAX - 1}), json!({"n": 1})]).await;
    let row = one_row(
        &session,
        over_samples(vec![SelectAggregate::sum("root", "n")]),
    )
    .await;
    assert_eq!(row, [json!(i64::MAX)]);
    let session = samples(&[json!({"n": i64::MIN + 1}), json!({"n": -1})]).await;
    let row = one_row(
        &session,
        over_samples(vec![SelectAggregate::sum("root", "n")]),
    )
    .await;
    assert_eq!(row, [json!(i64::MIN)]);
    // One below the range is refused as one above is.
    let session = samples(&[json!({"n": i64::MIN}), json!({"n": -1})]).await;
    let message = error_of(
        session
            .select(over_samples(vec![SelectAggregate::sum("root", "n")]))
            .await,
    );
    assert!(message.contains("overflows"), "{message}");
}

fn float_of(value: &Value) -> f64 {
    let number = value.as_number().expect("a number");
    assert!(number.is_f64(), "{value} is not a float");
    number.as_f64().unwrap()
}

#[tokio::test]
async fn a_float_sum_does_not_depend_on_the_order_the_nodes_were_written_in() {
    // Added left to right these give 1.0, 0.0 or 2.0 depending on the order:
    // 1e16 + 1.0 is 1e16 in a float.
    let values = [1e16, 1.0, -1e16, 1.0, 0.1, 0.2, 0.3];
    let mut ascending = values.to_vec();
    ascending.sort_by(f64::total_cmp);
    // The rule: ascending order, from zero.
    let expected = ascending.iter().fold(0.0, |total, value| total + value);

    let mut orders = vec![values.to_vec()];
    let mut reversed = values.to_vec();
    reversed.reverse();
    orders.push(reversed);
    let mut rotated = values.to_vec();
    rotated.rotate_left(3);
    orders.push(rotated);
    orders.push(ascending);

    let mut naive = Vec::new();
    for order in orders {
        naive.push(
            order
                .iter()
                .fold(0.0, |total, value| total + value)
                .to_bits(),
        );
        let nodes = order.iter().map(|f| json!({"f": f})).collect::<Vec<_>>();
        let session = samples(&nodes).await;
        let row = one_row(
            &session,
            over_samples(vec![
                SelectAggregate::sum("root", "f"),
                SelectAggregate::avg("root", "f"),
            ]),
        )
        .await;
        assert_eq!(float_of(&row[0]).to_bits(), expected.to_bits());
        assert_eq!(
            float_of(&row[1]).to_bits(),
            (expected / values.len() as f64).to_bits()
        );
    }
    // The test means something: adding in the written order does differ.
    naive.dedup();
    assert!(naive.len() > 1);
}

#[tokio::test]
async fn negative_zero_is_one_value_with_positive_zero_and_sorts_below_it() {
    for nodes in [
        [json!({"f": 0.0}), json!({"f": -0.0})],
        [json!({"f": -0.0}), json!({"f": 0.0})],
    ] {
        let session = samples(&nodes).await;
        let row = one_row(
            &session,
            over_samples(vec![
                SelectAggregate::min("root", "f"),
                SelectAggregate::max("root", "f"),
                SelectAggregate::sum("root", "f"),
                SelectAggregate::avg("root", "f"),
                SelectAggregate::count_distinct("root", "f"),
                SelectAggregate::count("root", "f"),
            ]),
        )
        .await;
        // Whichever was written first, the least is the negative zero.
        assert!(float_of(&row[0]).is_sign_negative());
        assert!(float_of(&row[1]).is_sign_positive());
        assert!(float_of(&row[2]).is_sign_positive());
        assert!(float_of(&row[3]).is_sign_positive());
        // They are equal, as they are to `distinct` and to a filter.
        assert_eq!(row[4], json!(1));
        assert_eq!(row[5], json!(2));
    }

    // A sum of negative zeros alone is still positive zero.
    let session = samples(&[json!({"f": -0.0}), json!({"f": -0.0})]).await;
    let row = one_row(
        &session,
        over_samples(vec![SelectAggregate::sum("root", "f")]),
    )
    .await;
    assert_eq!(float_of(&row[0]).to_bits(), 0.0_f64.to_bits());

    // As a grouping value the two zeros are one group.
    let session = samples(&[
        json!({"f": 0.0, "n": 1}),
        json!({"f": -0.0, "n": 2}),
        json!({"f": 1.0, "n": 4}),
    ])
    .await;
    let grouped = session
        .select(SelectRequest {
            columns: vec![SelectColumn::field("root", "f")],
            order: vec![by_column("root.f", OrderDirection::Asc)],
            ..over_samples(vec![SelectAggregate::sum("root", "n")])
        })
        .await
        .unwrap();
    assert_eq!(
        plain(&grouped),
        vec![vec![json!(0.0), json!(3)], vec![json!(1.0), json!(4)]]
    );
}

#[tokio::test]
async fn a_float_total_that_is_not_finite_is_an_error() {
    // A stored float is finite, so there is never a NaN or an infinity to
    // add. Two finite values can still total past the float range.
    let session = samples(&[json!({"f": 1e308}), json!({"f": 1e308})]).await;
    for aggregate in [
        SelectAggregate::sum("root", "f"),
        SelectAggregate::avg("root", "f"),
    ] {
        let written = aggregate.written();
        let message = error_of(session.select(over_samples(vec![aggregate])).await);
        assert_eq!(
            message,
            format!(
                "{written} overflows: the total is outside the float range. No total is returned."
            )
        );
    }
    let row = one_row(
        &session,
        over_samples(vec![SelectAggregate::max("root", "f")]),
    )
    .await;
    assert_eq!(row, [json!(1e308)]);
}

#[tokio::test]
async fn a_decimal_sum_is_exact_where_a_float_sum_is_not() {
    let session = samples(&[
        json!({"amt": decimal("0.1"), "f": 0.1}),
        json!({"amt": decimal("0.2"), "f": 0.2}),
        json!({"amt": decimal("-0.3"), "f": -0.3}),
        json!({"amt": decimal("123456789012345678901234567890.000000000000000000001")}),
        json!({"amt": decimal("-123456789012345678901234567890")}),
    ])
    .await;
    let row = one_row(
        &session,
        over_samples(vec![
            SelectAggregate::sum("root", "amt"),
            SelectAggregate::sum("root", "f"),
            SelectAggregate::count_distinct("root", "amt"),
        ]),
    )
    .await;
    assert_eq!(row[0], decimal("0.000000000000000000001"));
    // The same three numbers as floats do not total zero.
    assert_ne!(float_of(&row[1]), 0.0);
    assert_eq!(row[2], json!(5));

    // A decimal total is written in canonical form: no trailing zeros.
    let session = samples(&[
        json!({"amt": decimal("1.25")}),
        json!({"amt": decimal("2.75")}),
    ])
    .await;
    let row = one_row(
        &session,
        over_samples(vec![SelectAggregate::sum("root", "amt")]),
    )
    .await;
    assert_eq!(row, [decimal("4")]);
}

// ---------------------------------------------------------------------------
// Order, paging, names.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rows_are_ordered_by_aggregates_and_grouping_columns_and_paged_as_groups() {
    let session = work_day().await;
    let request = SelectRequest {
        columns: vec![SelectColumn::field("p", "name").named("project")],
        aggregates: vec![
            SelectAggregate::count_rows().named("links"),
            SelectAggregate::sum("w", "minutes").named("minutes"),
        ],
        ..worked_on()
    };
    let projects = |result: &SelectResponse| {
        plain(result)
            .into_iter()
            .map(|row| row[0].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };

    // By an aggregate, then by a grouping column to settle the tie between
    // the two projects with two links.
    let ordered = SelectRequest {
        order: vec![
            by_column("links", OrderDirection::Asc),
            by_column("project", OrderDirection::Desc),
        ],
        ..request.clone()
    };
    let result = session.select(ordered.clone()).await.unwrap();
    assert_eq!(projects(&result), ["time-rebuilder", "sygnal", "grm-rs"]);

    // A field of the position a grouping column reads is fixed by the row.
    let by_field = session
        .select(SelectRequest {
            order: vec![SelectOrder::field("p", "name", OrderDirection::Asc)],
            ..request.clone()
        })
        .await
        .unwrap();
    assert_eq!(projects(&by_field), ["grm-rs", "sygnal", "time-rebuilder"]);

    // Offset and limit count groups, after the order.
    for (offset, limit, expected) in [
        (None, Some(2), vec!["time-rebuilder", "sygnal"]),
        (Some(1), None, vec!["sygnal", "grm-rs"]),
        (Some(1), Some(1), vec!["sygnal"]),
        (Some(3), Some(5), vec![]),
        (None, Some(0), vec![]),
    ] {
        let page = session
            .select(SelectRequest {
                offset,
                limit,
                ..ordered.clone()
            })
            .await
            .unwrap();
        assert_eq!(
            projects(&page),
            expected,
            "offset {offset:?} limit {limit:?}"
        );
    }
    // A page holds whole totals: the limit did not cut the paths short.
    let first = session
        .select(SelectRequest {
            order: vec![by_column("minutes", OrderDirection::Desc)],
            limit: Some(1),
            ..request.clone()
        })
        .await
        .unwrap();
    assert_eq!(
        plain(&first),
        vec![vec![json!("grm-rs"), json!(3), json!(240)]]
    );
    // And so does a limit with no order, which lets a plain select stop
    // matching early: an aggregated one reads every path all the same.
    let unordered = session
        .select(SelectRequest {
            limit: Some(1),
            ..request.clone()
        })
        .await
        .unwrap();
    let whole = plain(&session.select(request.clone()).await.unwrap());
    assert_eq!(plain(&unordered), whole[..1]);
    assert_eq!(whole.len(), 3);

    // With no grouping columns the one row can be skipped like any other.
    let skipped = session
        .select(SelectRequest {
            aggregates: vec![SelectAggregate::count_rows()],
            offset: Some(1),
            ..worked_on()
        })
        .await
        .unwrap();
    assert!(skipped.rows.is_empty());

    // `distinct` changes nothing: no two groups hold the same cells.
    let distinct = session
        .select(SelectRequest {
            distinct: true,
            ..ordered.clone()
        })
        .await
        .unwrap();
    assert_eq!(distinct, result);
}

#[tokio::test]
async fn the_same_request_gives_the_same_rows_in_the_same_order_every_time() {
    let session = work_day().await;
    let request = SelectRequest {
        columns: vec![SelectColumn::field("p", "lead")],
        aggregates: vec![
            SelectAggregate::count_rows(),
            SelectAggregate::count_distinct("w", "minutes"),
        ],
        ..worked_on()
    };
    let first = session.select(request.clone()).await.unwrap();
    assert_eq!(first.rows.len(), 3);
    for _ in 0..20 {
        assert_eq!(session.select(request.clone()).await.unwrap(), first);
    }
}

#[tokio::test]
async fn an_aggregated_select_is_ordered_only_by_what_its_rows_hold() {
    let session = work_day().await;
    let request = SelectRequest {
        columns: vec![SelectColumn::field("p", "name")],
        aggregates: vec![SelectAggregate::sum("w", "minutes").named("minutes")],
        ..worked_on()
    };
    let not_fixed = "an aggregated select can only be ordered by what its rows hold: a column or \
                     an aggregate by its name, or a field of a node or edge it is grouped by";
    for order in [
        // The field the aggregate reads differs from path to path.
        SelectOrder::field("w", "minutes", OrderDirection::Asc),
        // Another field of the grouped position, when only one is grouped.
        SelectOrder::field("p", "lead", OrderDirection::Asc),
        SelectOrder::field("root", "label", OrderDirection::Asc),
    ] {
        let message = error_of(
            session
                .select(SelectRequest {
                    order: vec![order],
                    ..request.clone()
                })
                .await,
        );
        assert_eq!(message, not_fixed);
    }

    // An aggregate is ordered by the name of its column, and a name the
    // result does not have is refused with the names it does.
    let message = error_of(
        session
            .select(SelectRequest {
                order: vec![by_column("sum(w.minutes)", OrderDirection::Asc)],
                ..request.clone()
            })
            .await,
    );
    assert_eq!(
        message,
        "unknown order column 'sum(w.minutes)'; the columns are: p.name, minutes"
    );

    // A whole node is grouped by, and not ordered by.
    let message = error_of(
        session
            .select(SelectRequest {
                columns: vec![SelectColumn::var("p")],
                order: vec![by_column("p", OrderDirection::Asc)],
                ..request.clone()
            })
            .await,
    );
    assert!(
        message.contains("it holds whole nodes or edges"),
        "{message}"
    );
}

#[tokio::test]
async fn column_names_are_unique_across_columns_and_aggregates() {
    let session = work_day().await;
    let request = |columns: Vec<SelectColumn>, aggregates: Vec<SelectAggregate>| SelectRequest {
        columns,
        aggregates,
        ..worked_on()
    };

    for (columns, aggregates, name) in [
        (
            vec![SelectColumn::field("p", "name").named("total")],
            vec![SelectAggregate::count_rows().named("total")],
            "total",
        ),
        (
            vec![],
            vec![
                SelectAggregate::sum("w", "minutes"),
                SelectAggregate::sum("w", "minutes"),
            ],
            "sum(w.minutes)",
        ),
        (
            vec![SelectColumn::field("p", "name").named("count(*)")],
            vec![SelectAggregate::count_rows()],
            "count(*)",
        ),
    ] {
        let message = error_of(session.select(request(columns, aggregates)).await);
        assert_eq!(
            message,
            format!("duplicate column name '{name}': give one of the columns its own name")
        );
    }

    // The same aggregate twice is fine under two names.
    let twice = session
        .select(request(
            vec![],
            vec![
                SelectAggregate::sum("w", "minutes").named("a"),
                SelectAggregate::sum("w", "minutes").named("b"),
            ],
        ))
        .await
        .unwrap();
    assert_eq!(plain(&twice), vec![vec![json!(345), json!(345)]]);

    let message = error_of(
        session
            .select(request(
                vec![],
                vec![SelectAggregate::count_rows().named("")],
            ))
            .await,
    );
    assert_eq!(message, "count(*) has an empty name");

    // An aggregate names positions as a column does, and is told the names
    // it could have used.
    let message = error_of(
        session
            .select(request(vec![], vec![SelectAggregate::sum("x", "minutes")]))
            .await,
    );
    assert_eq!(
        message,
        "unknown name 'x' in sum(x.minutes); this select defines: root, edge1, end1, edge, end, \
         w, p"
    );
    let message = error_of(
        session
            .select(request(vec![], vec![SelectAggregate::sum("w", "hours")]))
            .await,
    );
    assert_eq!(
        message,
        "unknown field 'hours' for link 'SESSION_WORKED_ON_PROJECT'"
    );

    // With neither a column nor an aggregate there is nothing to return.
    let message = error_of(session.select(request(vec![], vec![])).await);
    assert_eq!(message, "a select needs at least one column");
}

// ---------------------------------------------------------------------------
// The request is additive.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_request_written_before_aggregates_reads_as_a_plain_select() {
    let session = work_day().await;
    // The serialized form of a select from before the field existed.
    let stored = json!({
        "model": "WorkSession",
        "steps": [{
            "direction": "out",
            "edge_model": "SESSION_WORKED_ON_PROJECT",
            "end_model": "Project",
        }],
        "columns": [{"var": "end", "field": "name"}],
    });
    let request: SelectRequest = serde_json::from_value(stored).unwrap();
    assert!(request.aggregates.is_empty());
    // One row per path, as before.
    assert_eq!(session.select(request).await.unwrap().rows.len(), 7);

    // The default request has none either.
    assert!(SelectRequest::default().aggregates.is_empty());

    // And an aggregate survives being written and read back.
    let aggregate = SelectAggregate::count_distinct("w", "minutes").named("n");
    let text = serde_json::to_string(&aggregate).unwrap();
    assert_eq!(
        text,
        r#"{"function":"count_distinct","var":"w","field":"minutes","name":"n"}"#
    );
    assert_eq!(
        serde_json::from_str::<SelectAggregate>(&text).unwrap(),
        aggregate
    );
    assert_eq!(
        serde_json::from_str::<SelectAggregate>(r#"{"function":"count"}"#).unwrap(),
        SelectAggregate::count_rows()
    );
}

// ---------------------------------------------------------------------------
// Bounds.
// ---------------------------------------------------------------------------

/// Three layers of `width` nodes, every node linked to every node of the
/// next layer: `width` cubed paths from layer A to layer C. Each node's `k`
/// is its place in its layer.
async fn layers(width: usize) -> SessionState {
    let field = |name: &str| FieldSpec {
        name: name.to_string(),
        value_type: FieldValueType::Int,
        required: false,
    };
    let mut session = SessionState::new();
    for model in ["A", "B", "C"] {
        session
            .define_node(DefineNodeRequest {
                name: model.into(),
                id_field: format!("{}Id", model.to_lowercase()),
                fields: vec![field("k")],
            })
            .unwrap();
    }
    for (name, from, to) in [("AB", "A", "B"), ("BC", "B", "C")] {
        session
            .define_edge(DefineEdgeRequest {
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
                .node_create(NodeCreateRequest {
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
                    .edge_create(EdgeCreateRequest {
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

fn limit_exceeded(result: grm_rs::Result<SelectResponse>) -> String {
    match result {
        Err(GrmError::LimitExceeded(message)) => message,
        Err(other) => panic!("expected the path bound, got: {other}"),
        Ok(result) => panic!("expected the path bound, got {:?}", plain(&result)),
    }
}

/// The rule: an aggregate is bounded by the paths it reads, exactly as a
/// plain select is by the paths it matches. It returns few rows, and the
/// rows it returns say nothing about its work, so neither `limit` nor the
/// size of the result is a way under `max_select_paths`.
#[tokio::test]
async fn an_aggregate_is_bounded_by_the_paths_it_reads_and_not_the_rows_it_returns() {
    // 10 roots, 100 paths to B, 1,000 paths to C.
    let mut session = layers(10).await;
    let count = SelectRequest {
        aggregates: vec![
            SelectAggregate::count_rows(),
            SelectAggregate::sum("end2", "k"),
        ],
        ..through_the_layers()
    };

    // At the bound the aggregate reads every path.
    session.set_max_select_paths(1_000);
    assert_eq!(
        plain(&session.select(count.clone()).await.unwrap()),
        // Each of the 10 values of k, 0 to 9, ends 100 paths.
        vec![vec![json!(1_000), json!(4_500)]]
    );

    // One path over it, the one row of totals is refused: there is no total
    // over the first 999 paths.
    session.set_max_select_paths(999);
    let message = limit_exceeded(session.select(count.clone()).await);
    assert!(
        message.contains("more than 999 paths reach 'C' at step 2")
            && message.contains("max_select_paths is 999")
            && message.contains("No rows are returned"),
        "{message}"
    );
    // The advice is for an aggregate: a limit is not a way under the bound.
    assert!(
        message.contains(
            "offset and limit do not reduce it, because an aggregate reads every matched path"
        ),
        "{message}"
    );

    // A limit with no order lets a plain select stop at the rows it
    // returns. It does not let an aggregated one: its limit counts groups.
    let plain_select = SelectRequest {
        columns: vec![SelectColumn::field("end2", "k")],
        limit: Some(1),
        ..through_the_layers()
    };
    assert_eq!(session.select(plain_select).await.unwrap().rows.len(), 1);
    for limit in [Some(0), Some(1), Some(1_000_000)] {
        limit_exceeded(
            session
                .select(SelectRequest {
                    limit,
                    ..count.clone()
                })
                .await,
        );
        // Grouped so that there are 10 rows, or 1,000, the bound is on the
        // same 1,000 paths.
        for columns in [
            vec![SelectColumn::field("root", "k")],
            vec![
                SelectColumn::var("root"),
                SelectColumn::var("end1"),
                SelectColumn::var("end2"),
            ],
        ] {
            limit_exceeded(
                session
                    .select(SelectRequest {
                        columns,
                        limit,
                        ..count.clone()
                    })
                    .await,
            );
        }
    }

    // A lower bound is reached sooner, and refuses it the same way.
    for bound in [99, 9, 1] {
        session.set_max_select_paths(bound);
        let message = limit_exceeded(session.select(count.clone()).await);
        assert!(
            message.contains(&format!("max_select_paths is {bound}")),
            "{message}"
        );
    }

    // Narrowing the request is the way under it, as for any select: a
    // filter is applied while matching, and the paths it drops are not
    // counted. One root leaves 100 paths.
    session.set_max_select_paths(100);
    let narrowed = session
        .select(SelectRequest {
            predicates: vec![PropertyPredicate {
                field: "k".into(),
                op: PredicateOp::Eq,
                value: json!(3),
            }],
            ..count.clone()
        })
        .await
        .unwrap();
    assert_eq!(plain(&narrowed), vec![vec![json!(100), json!(450)]]);

    // A refused aggregate leaves the session as it was.
    session.set_max_select_paths(grm_rs::DEFAULT_MAX_SELECT_PATHS);
    assert_eq!(
        plain(&session.select(count).await.unwrap()),
        vec![vec![json!(1_000), json!(4_500)]]
    );
}

#[tokio::test]
async fn grouping_a_thousand_paths_gives_the_groups_their_whole_totals() {
    let session = layers(10).await;
    let result = session
        .select(SelectRequest {
            columns: vec![SelectColumn::field("root", "k").named("a")],
            aggregates: vec![
                SelectAggregate::count_rows().named("paths"),
                SelectAggregate::count_distinct_records("end1").named("middles"),
                SelectAggregate::sum("end2", "k").named("total"),
                SelectAggregate::avg("end2", "k").named("mean"),
            ],
            order: vec![by_column("a", OrderDirection::Desc)],
            limit: Some(3),
            ..through_the_layers()
        })
        .await
        .unwrap();
    assert_eq!(
        plain(&result),
        vec![
            vec![json!(9), json!(100), json!(10), json!(450), json!(4.5)],
            vec![json!(8), json!(100), json!(10), json!(450), json!(4.5)],
            vec![json!(7), json!(100), json!(10), json!(450), json!(4.5)],
        ]
    );
}
