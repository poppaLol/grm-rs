//! Issue #151: in gRPC service mode the CLI must type its lexical filter values
//! from the declared schema field types, as the local session does, and send the
//! service canonical typed values. Every test drives the real `grm` binary against
//! an in-process workspace service bound to an ephemeral loopback port.

mod common;

use std::collections::BTreeMap;

use common::ServiceHarness;
use grm_rs::{
    DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType,
    NodeCreateRequest, PrimitiveKind, parse_typed_value,
};
use grm_service_api as svc;
use serde_json::{Value, json};

const WORKSPACE: &str = "typed-filters";
const ALPHA_REF: &str = "123e4567-e89b-12d3-a456-426614174000";
const BETA_REF: &str = "123e4567-e89b-12d3-a456-426614174001";

fn field(name: &str, value_type: FieldValueType) -> FieldSpec {
    FieldSpec {
        name: name.to_string(),
        value_type,
        required: true,
    }
}

fn typed(kind: PrimitiveKind, raw: &str) -> Value {
    parse_typed_value(kind, raw).unwrap()
}

fn props(entries: Vec<(&str, Value)>) -> BTreeMap<String, Value> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

/// Seeds through the structured client, which is the strict canonical contract:
///
/// - `Day` 1 (`label=Friday`)
/// - `WorkSession` 2 (`tag=alpha`): minutes 236, date 2026-10-09, ...
/// - `WorkSession` 3 (`tag=beta`): minutes 45, date 2026-10-11, ...
/// - `DAY_HAS_SESSION` 1 → alpha (`weight=3`, `loggedOn=2026-10-09`, `note=2026`)
/// - `DAY_HAS_SESSION` 2 → beta (`weight=7`, `loggedOn=2026-10-11`, `note=later`)
async fn seed_workspace(endpoint: &str) {
    let mut client =
        svc::GrpcWorkspaceClient::connect(endpoint, WORKSPACE, svc::GrpcWorkspaceMode::Create)
            .await
            .unwrap();
    client
        .define_node(DefineNodeRequest {
            name: "Day".into(),
            id_field: "dayId".into(),
            fields: vec![field("label", FieldValueType::String)],
        })
        .await
        .unwrap();
    client
        .define_node(DefineNodeRequest {
            name: "WorkSession".into(),
            id_field: "sessionId".into(),
            fields: vec![
                field("tag", FieldValueType::String),
                field("category", FieldValueType::String),
                field("code", FieldValueType::String),
                field("minutes", FieldValueType::Int),
                field("score", FieldValueType::Float),
                field("billable", FieldValueType::Bool),
                field("date", FieldValueType::Date),
                field("startedAt", FieldValueType::DateTime),
                field("cost", FieldValueType::Decimal),
                field("length", FieldValueType::Duration),
                field("ref", FieldValueType::Uuid),
            ],
        })
        .await
        .unwrap();
    client
        .define_edge(DefineEdgeRequest {
            name: "DAY_HAS_SESSION".into(),
            from_model: "Day".into(),
            to_model: "WorkSession".into(),
            id_field: "linkId".into(),
            fields: vec![
                field("weight", FieldValueType::Int),
                field("loggedOn", FieldValueType::Date),
                field("note", FieldValueType::String),
            ],
        })
        .await
        .unwrap();

    let day = client
        .create_node(NodeCreateRequest {
            model: "Day".into(),
            props: props(vec![("label", json!("Friday"))]),
        })
        .await
        .unwrap();
    let alpha = client
        .create_node(NodeCreateRequest {
            model: "WorkSession".into(),
            props: props(vec![
                ("tag", json!("alpha")),
                ("category", json!("Coding")),
                ("code", json!("123")),
                ("minutes", json!(236)),
                ("score", json!(1.5)),
                ("billable", json!(true)),
                ("date", typed(PrimitiveKind::Date, "2026-10-09")),
                (
                    "startedAt",
                    typed(PrimitiveKind::DateTime, "2026-10-09T08:00:00Z"),
                ),
                ("cost", typed(PrimitiveKind::Decimal, "12.5")),
                ("length", typed(PrimitiveKind::Duration, "PT90S")),
                ("ref", typed(PrimitiveKind::Uuid, ALPHA_REF)),
            ]),
        })
        .await
        .unwrap();
    let beta = client
        .create_node(NodeCreateRequest {
            model: "WorkSession".into(),
            props: props(vec![
                ("tag", json!("beta")),
                ("category", json!("Review")),
                ("code", json!("abc")),
                ("minutes", json!(45)),
                ("score", json!(0.25)),
                ("billable", json!(false)),
                ("date", typed(PrimitiveKind::Date, "2026-10-11")),
                (
                    "startedAt",
                    typed(PrimitiveKind::DateTime, "2026-10-11T09:30:00Z"),
                ),
                ("cost", typed(PrimitiveKind::Decimal, "3")),
                ("length", typed(PrimitiveKind::Duration, "PT30S")),
                ("ref", typed(PrimitiveKind::Uuid, BETA_REF)),
            ]),
        })
        .await
        .unwrap();
    assert_eq!((day.id, alpha.id, beta.id), (1, 2, 3));

    for (to, weight, logged_on, note) in [
        (alpha.id, 3, "2026-10-09", "2026"),
        (beta.id, 7, "2026-10-11", "later"),
    ] {
        client
            .create_edge(EdgeCreateRequest {
                model: "DAY_HAS_SESSION".into(),
                from: day.id,
                to,
                props: props(vec![
                    ("weight", json!(weight)),
                    ("loggedOn", typed(PrimitiveKind::Date, logged_on)),
                    ("note", json!(note)),
                ]),
            })
            .await
            .unwrap();
    }
    client.close().await.unwrap();
}

/// Seeds a workspace, runs each command in one service-mode `grm session`, and
/// returns what the CLI printed for each command, in order.
async fn run_service_commands(commands: &[&str]) -> Vec<String> {
    let service = ServiceHarness::start().await;
    seed_workspace(&service.endpoint).await;
    let run = service.run_session(WORKSPACE, "open", commands).await;
    service.stop().await;
    run.sections
}

/// Runs `commands` and checks which of the two seeded sessions (or links to them)
/// each one printed. `expected` is `(alpha, beta)`.
async fn assert_matches(cases: &[(&str, (bool, bool))]) {
    let commands = cases
        .iter()
        .map(|(command, _)| *command)
        .collect::<Vec<_>>();
    let outputs = run_service_commands(&commands).await;
    for ((command, (alpha, beta)), output) in cases.iter().zip(&outputs) {
        assert!(
            !output.contains("error"),
            "`{command}` reported an error: {output}"
        );
        assert_eq!(
            (output.contains(ALPHA_MARK), output.contains(BETA_MARK)),
            (*alpha, *beta),
            "`{command}` printed: {output}"
        );
    }
}

/// Node rows carry `tag=alpha`; link rows carry `to=2` (alpha's node id).
const ALPHA_MARK: &str = "alpha";
const BETA_MARK: &str = "beta";

const ONLY_ALPHA: (bool, bool) = (true, false);
const ONLY_BETA: (bool, bool) = (false, true);
const BOTH: (bool, bool) = (true, true);
const NEITHER: (bool, bool) = (false, false);

#[tokio::test]
async fn service_mode_node_find_filters_int_fields() {
    assert_matches(&[
        ("node.find WorkSession minutes=236", ONLY_ALPHA),
        ("node.find WorkSession minutes!=236", ONLY_BETA),
        ("node.find WorkSession minutes>=100", ONLY_ALPHA),
        ("node.find WorkSession minutes>45", ONLY_ALPHA),
        ("node.find WorkSession minutes<100", ONLY_BETA),
        ("node.find WorkSession minutes<=236", BOTH),
        ("node.find WorkSession minutes=7", NEITHER),
    ])
    .await;
}

#[tokio::test]
async fn service_mode_node_find_filters_date_fields() {
    assert_matches(&[
        ("node.find WorkSession date=2026-10-09", ONLY_ALPHA),
        ("node.find WorkSession date!=2026-10-09", ONLY_BETA),
        ("node.find WorkSession date>2026-10-09", ONLY_BETA),
        ("node.find WorkSession date>=2026-10-09", BOTH),
        ("node.find WorkSession date<2026-10-11", ONLY_ALPHA),
        ("node.find WorkSession date<=2026-10-08", NEITHER),
    ])
    .await;
}

#[tokio::test]
async fn service_mode_node_find_filters_datetime_fields() {
    assert_matches(&[
        (
            "node.find WorkSession startedAt=2026-10-09T08:00:00Z",
            ONLY_ALPHA,
        ),
        // The same instant with an offset: lexical input is normalised to UTC,
        // exactly as the local session does.
        (
            "node.find WorkSession startedAt=2026-10-09T10:00:00+02:00",
            ONLY_ALPHA,
        ),
        (
            "node.find WorkSession startedAt>=2026-10-10T00:00:00Z",
            ONLY_BETA,
        ),
        (
            "node.find WorkSession startedAt<2026-10-10T00:00:00Z",
            ONLY_ALPHA,
        ),
        ("node.find WorkSession startedAt>2026-10-01T00:00:00Z", BOTH),
    ])
    .await;
}

#[tokio::test]
async fn service_mode_node_find_filters_other_typed_fields() {
    let by_ref = format!("node.find WorkSession ref={ALPHA_REF}");
    assert_matches(&[
        ("node.find WorkSession score=1.5", ONLY_ALPHA),
        // A float field takes `1` as the float 1.0, not as an int.
        ("node.find WorkSession score>1", ONLY_ALPHA),
        ("node.find WorkSession score<1", ONLY_BETA),
        ("node.find WorkSession billable=true", ONLY_ALPHA),
        ("node.find WorkSession billable=false", ONLY_BETA),
        ("node.find WorkSession cost=12.5", ONLY_ALPHA),
        ("node.find WorkSession cost>5", ONLY_ALPHA),
        ("node.find WorkSession cost<=3", ONLY_BETA),
        ("node.find WorkSession length=PT90S", ONLY_ALPHA),
        ("node.find WorkSession length<PT60S", ONLY_BETA),
        (&by_ref, ONLY_ALPHA),
    ])
    .await;
}

#[tokio::test]
async fn service_mode_string_and_id_filters_still_work() {
    assert_matches(&[
        ("node.find WorkSession category=Coding", ONLY_ALPHA),
        ("node.find WorkSession category~view", ONLY_BETA),
        // A string field whose value looks like a number stays a string.
        ("node.find WorkSession code=123", ONLY_ALPHA),
        ("node.find WorkSession code=abc", ONLY_BETA),
        ("node.find WorkSession sessionId=2", ONLY_ALPHA),
        ("node.find WorkSession id=3", ONLY_BETA),
        (
            "node.find WorkSession category=Coding minutes>=100 date=2026-10-09 limit=1",
            ONLY_ALPHA,
        ),
        (
            "node.find Day dayId=1 via=out:DAY_HAS_SESSION:WorkSession return=end",
            BOTH,
        ),
    ])
    .await;
}

#[tokio::test]
async fn service_mode_traversal_end_and_edge_filters_use_field_types() {
    let via = "node.find Day label=Friday via=out:DAY_HAS_SESSION:WorkSession";
    let any = "node.find Day label=Friday via=out:*:WorkSession";
    let cases = [
        (format!("{via} end.date=2026-10-11"), ONLY_BETA),
        (format!("{via} end.minutes>100"), ONLY_ALPHA),
        (
            format!("{via} end.startedAt<2026-10-10T00:00:00Z"),
            ONLY_ALPHA,
        ),
        (format!("{via} edge.weight>=5"), ONLY_BETA),
        (format!("{via} edge.loggedOn=2026-10-09"), ONLY_ALPHA),
        (format!("{via} rel.loggedOn>2026-10-09"), ONLY_BETA),
        (format!("{via} edge.note=2026"), ONLY_ALPHA),
        (
            format!("{via} end.date>=2026-10-09 edge.weight<5 end.category=Coding"),
            ONLY_ALPHA,
        ),
        // `*` resolves to the only link between the two models.
        (format!("{any} edge.weight=7 end.minutes=45"), ONLY_BETA),
        // Reverse direction: the typed filter is on the root, the end is the Day.
        (
            "node.find WorkSession date=2026-10-11 via=in:DAY_HAS_SESSION:Day return=root"
                .to_string(),
            ONLY_BETA,
        ),
    ];
    let cases = cases
        .iter()
        .map(|(command, expected)| (command.as_str(), *expected))
        .collect::<Vec<_>>();
    assert_matches(&cases).await;
}

#[tokio::test]
async fn service_mode_edge_find_filters_use_field_types() {
    let outputs = run_service_commands(&[
        "edge.find DAY_HAS_SESSION weight=3",
        "edge.find DAY_HAS_SESSION weight>5",
        "edge.find DAY_HAS_SESSION loggedOn=2026-10-09",
        "edge.find DAY_HAS_SESSION loggedOn>=2026-10-10",
        // A string field whose value looks like a number stays a string.
        "edge.find DAY_HAS_SESSION note=2026",
        "edge.find DAY_HAS_SESSION from=1 loggedOn<=2026-10-11",
        "edge.find DAY_HAS_SESSION linkId=2",
    ])
    .await;
    let to_alpha = "Edge DAY_HAS_SESSION linkId=1 from=1 to=2";
    let to_beta = "Edge DAY_HAS_SESSION linkId=2 from=1 to=3";
    let expected = [
        (true, false),
        (false, true),
        (true, false),
        (false, true),
        (true, false),
        (true, true),
        (false, true),
    ];
    for (index, (output, expected)) in outputs.iter().zip(expected).enumerate() {
        assert!(
            !output.contains("error"),
            "command {index} reported an error: {output}"
        );
        assert_eq!(
            (output.contains(to_alpha), output.contains(to_beta)),
            expected,
            "command {index} printed: {output}"
        );
    }
}

#[tokio::test]
async fn service_mode_explain_and_profile_accept_typed_filters() {
    let outputs = run_service_commands(&[
        "session.explain node.find WorkSession minutes>=100 date=2026-10-09",
        "session.profile node.find WorkSession date=2026-10-09",
        "session.explain edge.find DAY_HAS_SESSION loggedOn=2026-10-09",
        "session.profile edge.find DAY_HAS_SESSION loggedOn=2026-10-09 weight=3",
    ])
    .await;
    assert!(outputs[0].contains("Current logical plan for node.find WorkSession\n"));
    assert!(outputs[1].contains("Profile for node.find WorkSession\n"));
    assert!(outputs[1].contains("Result rows: 1"), "{}", outputs[1]);
    assert!(outputs[2].contains("Current logical plan for edge.find DAY_HAS_SESSION\n"));
    assert!(outputs[3].contains("Profile for edge.find DAY_HAS_SESSION\n"));
    assert!(outputs[3].contains("Result rows: 1"), "{}", outputs[3]);
    for output in &outputs {
        assert!(!output.contains("error"), "{output}");
    }
}

#[tokio::test]
async fn service_mode_invalid_lexical_values_name_the_field_and_expected_type() {
    let outputs = run_service_commands(&[
        "node.find WorkSession date=2026-13-45",
        "node.find WorkSession date=09/10/2026",
        "node.find WorkSession minutes=abc",
        "node.find WorkSession minutes>=1.5",
        "node.find WorkSession startedAt=2026-10-09",
        "node.find WorkSession billable=yes",
        "node.find Day label=Friday via=out:DAY_HAS_SESSION:WorkSession end.date=tomorrow",
        "node.find Day label=Friday via=out:DAY_HAS_SESSION:WorkSession edge.weight=heavy",
        "edge.find DAY_HAS_SESSION loggedOn=2026-1-1",
        // The session keeps going after a rejected filter.
        "node.find WorkSession date=2026-10-09",
    ])
    .await;

    let expected = [
        ("'date'", "model 'WorkSession'", "date", "YYYY-MM-DD"),
        ("'date'", "model 'WorkSession'", "date", "YYYY-MM-DD"),
        ("'minutes'", "model 'WorkSession'", "int", "expected int"),
        ("'minutes'", "model 'WorkSession'", "int", "expected int"),
        ("'startedAt'", "model 'WorkSession'", "datetime", "RFC3339"),
        ("'billable'", "model 'WorkSession'", "bool", "true/false"),
        ("'date'", "model 'WorkSession'", "date", "YYYY-MM-DD"),
        ("'weight'", "link 'DAY_HAS_SESSION'", "int", "expected int"),
        ("'loggedOn'", "link 'DAY_HAS_SESSION'", "date", "YYYY-MM-DD"),
    ];
    for (output, (field, owner, type_name, hint)) in outputs.iter().zip(expected) {
        for needle in [field, owner, &format!("must be {type_name}"), hint] {
            assert!(output.contains(needle), "missing `{needle}` in: {output}");
        }
        // The CLI adapter rejects the text itself; nothing is sent to the service.
        assert!(!output.contains("backend error"), "{output}");
        assert!(!output.contains("Node "), "{output}");
    }
    assert!(outputs[9].contains("tag=alpha"), "{}", outputs[9]);
}

#[tokio::test]
async fn service_mode_unknown_fields_and_models_are_still_reported() {
    let outputs = run_service_commands(&[
        "node.find WorkSession nope=1",
        "node.find Missing minutes=1",
        "edge.find DAY_HAS_SESSION nope=1",
    ])
    .await;
    assert!(
        outputs[0].contains("unknown field 'nope'"),
        "{}",
        outputs[0]
    );
    assert!(!outputs[1].contains("Node "), "{}", outputs[1]);
    assert!(!outputs[1].trim().is_empty(), "{}", outputs[1]);
    assert!(
        outputs[2].contains("unknown field 'nope'"),
        "{}",
        outputs[2]
    );
}

/// Issue #199: a filter on the starting model selects the same nodes with or
/// without `via=`. Alpha is the larger session in every field but `date` and
/// `startedAt`, where beta is the later one.
#[tokio::test]
async fn service_mode_root_filters_select_the_same_nodes_with_a_traversal() {
    let filters = [
        ("tag>alpha", ONLY_BETA),
        ("tag<=alpha", ONLY_ALPHA),
        ("category~view", ONLY_BETA),
        ("tag!=alpha", ONLY_BETA),
        ("minutes>=100", ONLY_ALPHA),
        ("minutes<100", ONLY_BETA),
        ("score>1", ONLY_ALPHA),
        ("score<=1", ONLY_BETA),
        ("billable>=true", ONLY_ALPHA),
        ("billable<true", ONLY_BETA),
        ("date>2026-10-09", ONLY_BETA),
        ("date>=2026-10-09", BOTH),
        ("date<2026-10-11", ONLY_ALPHA),
        ("date<=2026-10-08", NEITHER),
        ("date!=2026-10-09", ONLY_BETA),
        ("startedAt>=2026-10-10T00:00:00Z", ONLY_BETA),
        ("startedAt<2026-10-09T10:00:01+02:00", ONLY_ALPHA),
        ("cost>5", ONLY_ALPHA),
        ("cost<=3", ONLY_BETA),
        ("length>=PT60S", ONLY_ALPHA),
        ("length<PT60S", ONLY_BETA),
        ("ref>123e4567-e89b-12d3-a456-426614174000", ONLY_BETA),
        ("ref<=123e4567-e89b-12d3-a456-426614174000", ONLY_ALPHA),
        ("date>=2026-10-09 cost>5", ONLY_ALPHA),
    ];
    let mut cases = Vec::new();
    for (filter, expected) in filters {
        cases.push((format!("node.find WorkSession {filter}"), expected));
        cases.push((
            format!("node.find WorkSession {filter} via=in:DAY_HAS_SESSION:Day return=root"),
            expected,
        ));
    }
    let cases = cases
        .iter()
        .map(|(command, expected)| (command.as_str(), *expected))
        .collect::<Vec<_>>();
    assert_matches(&cases).await;

    // `return=edge` prints the link to the session the root filter selected.
    // Node rows carry the tag; link rows carry the session's node id.
    let via = "via=in:DAY_HAS_SESSION:Day return=edge";
    let outputs = run_service_commands(&[
        &format!("node.find WorkSession date>2026-10-09 {via}"),
        &format!("node.find WorkSession date<2026-10-11 {via}"),
    ])
    .await;
    assert!(outputs[0].contains("to=3"), "{}", outputs[0]);
    assert!(!outputs[0].contains("to=2"), "{}", outputs[0]);
    assert!(outputs[1].contains("to=2"), "{}", outputs[1]);
    assert!(!outputs[1].contains("to=3"), "{}", outputs[1]);
}
