//! What the surfaces share for `select` (`grm_rs::runtime::select_surface`):
//! command text read into the typed request, structured arguments read into
//! the typed request, text filters typed from the schema, and a result as
//! plain JSON.

use grm_rs::runtime::{SessionCommand, parse_command_line};
use grm_rs::{
    DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType, GrmError,
    NodeCreateRequest, OrderDirection, PredicateOp, SelectArguments, SelectColumn, SelectOrder,
    SelectRequest, SessionState, TraversalDirection,
};
use serde_json::{Value, json};

/// The typed request a `select` command line writes.
fn parsed(line: &str) -> grm_rs::Result<SelectRequest> {
    match parse_command_line(line)? {
        SessionCommand::Select { root, terms } => SelectRequest::from_command_terms(&root, terms),
        other => panic!("not a select: {other:?}"),
    }
}

fn message(error: GrmError) -> String {
    error.to_string()
}

fn field(name: &str, value_type: FieldValueType) -> FieldSpec {
    FieldSpec {
        name: name.to_string(),
        value_type,
        required: false,
    }
}

/// A session, a project and two links between them: 90 minutes on
/// 2026-12-26 and a link with no minutes on 2026-12-27.
async fn work_time() -> SessionState {
    let mut session = SessionState::new();
    session
        .define_node(DefineNodeRequest {
            name: "WorkSession".into(),
            id_field: "sessionId".into(),
            fields: vec![
                field("title", FieldValueType::String),
                field("day", FieldValueType::Date),
            ],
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
            fields: vec![
                field("minutes", FieldValueType::Int),
                field("on", FieldValueType::Date),
            ],
        })
        .unwrap();
    let morning = session
        .node_create(NodeCreateRequest {
            model: "WorkSession".into(),
            props: [
                ("title".to_string(), json!("Morning")),
                (
                    "day".to_string(),
                    json!({"$grm_type": "date", "value": "2026-12-26"}),
                ),
            ]
            .into(),
        })
        .await
        .unwrap();
    let grm = session
        .node_create(NodeCreateRequest {
            model: "Project".into(),
            props: [("name".to_string(), json!("grm-rs"))].into(),
        })
        .await
        .unwrap();
    for (minutes, on) in [(Some(90), "2026-12-26"), (None, "2026-12-27")] {
        let mut props: std::collections::BTreeMap<String, Value> =
            [("on".to_string(), json!({"$grm_type": "date", "value": on}))].into();
        if let Some(minutes) = minutes {
            props.insert("minutes".to_string(), json!(minutes));
        }
        session
            .edge_create(EdgeCreateRequest {
                model: "WORKED_ON".into(),
                from: morning.id,
                to: grm.id,
                props,
            })
            .await
            .unwrap();
    }
    session
}

#[test]
fn command_text_writes_the_typed_request() {
    let request = parsed(
        "select s=WorkSession title~Morn s.day>=2026-12-01 via=out:w=WORKED_ON:p=Project \
         w.minutes>=30 end.name=grm-rs return=p.name,minutes=w.minutes,s \
         order=minutes:desc,p.projectId:asc distinct=true id=7 limit=10 offset=2 format=jsonl",
    )
    .unwrap();

    assert_eq!(request.model, "WorkSession");
    assert_eq!(request.alias.as_deref(), Some("s"));
    assert_eq!(request.id, Some(7));
    assert!(request.distinct);
    assert_eq!((request.limit, request.offset), (Some(10), Some(2)));

    let root = request
        .predicates
        .iter()
        .map(|predicate| (predicate.field.as_str(), predicate.op, &predicate.value))
        .collect::<Vec<_>>();
    assert_eq!(
        root,
        [
            ("title", PredicateOp::Contains, &json!("Morn")),
            ("day", PredicateOp::Ge, &json!("2026-12-01")),
        ]
    );

    let [step] = &request.steps[..] else {
        panic!("one step: {:?}", request.steps)
    };
    assert_eq!(step.direction, TraversalDirection::Out);
    assert_eq!(step.edge_model.as_deref(), Some("WORKED_ON"));
    assert_eq!(step.end_model, "Project");
    assert_eq!(step.edge_alias.as_deref(), Some("w"));
    assert_eq!(step.end_alias.as_deref(), Some("p"));
    assert_eq!(step.edge_predicates.len(), 1);
    assert_eq!(step.edge_predicates[0].field, "minutes");
    assert_eq!(step.edge_predicates[0].op, PredicateOp::Ge);
    assert_eq!(step.end_predicates.len(), 1);
    assert_eq!(step.end_predicates[0].field, "name");

    assert_eq!(
        request.columns,
        [
            SelectColumn::field("p", "name"),
            SelectColumn::field("w", "minutes").named("minutes"),
            SelectColumn::var("s"),
        ]
    );
    // `minutes` is a column; `p.projectId` is not, so it is a field of `p`.
    assert_eq!(
        request.order,
        [
            SelectOrder::column("minutes", OrderDirection::Desc),
            SelectOrder::field("p", "projectId", OrderDirection::Asc),
        ]
    );
}

#[test]
fn command_text_places_a_filter_by_the_name_of_its_position() {
    let request = parsed(
        "select A via=out:L:B via=in:*:C edge1.x=1 end1.y=2 edge2.x=3 end2.y=4 edge.x=5 end.y=6 \
         root.z=7 return=root",
    )
    .unwrap();
    let fields = |predicates: &[grm_rs::PropertyPredicate]| {
        predicates
            .iter()
            .map(|predicate| format!("{}={}", predicate.field, predicate.value))
            .collect::<Vec<_>>()
    };
    assert_eq!(fields(&request.predicates), [r#"z="7""#]);
    assert_eq!(fields(&request.steps[0].edge_predicates), [r#"x="1""#]);
    assert_eq!(fields(&request.steps[0].end_predicates), [r#"y="2""#]);
    // `edge` and `end` are the last step.
    assert_eq!(
        fields(&request.steps[1].edge_predicates),
        [r#"x="3""#, r#"x="5""#]
    );
    assert_eq!(
        fields(&request.steps[1].end_predicates),
        [r#"y="4""#, r#"y="6""#]
    );
    assert_eq!(request.steps[1].edge_model, None);
    assert_eq!(request.steps[1].direction, TraversalDirection::In);
}

#[test]
fn an_order_term_that_names_a_column_orders_by_the_column() {
    let request = parsed("select A return=root.key order=root.key:desc").unwrap();
    assert_eq!(
        request.order,
        [SelectOrder::column("root.key", OrderDirection::Desc)]
    );
}

#[test]
fn command_text_mistakes_are_refused_with_what_to_write() {
    for (line, expected) in [
        (
            "select A x.key=1 return=root",
            "unknown name 'x' in filter 'x.key'; this select defines: root",
        ),
        (
            "select A via=out:L:B end2.key=1 return=root",
            "unknown name 'end2' in filter 'end2.key'; this select defines: root, edge1, end1, \
             edge, end",
        ),
        (
            "select A via=out:a=L:a=B return=root",
            "duplicate alias 'a': each position of a select needs its own name",
        ),
        ("select A via=out:L return=root", "via must use via="),
        (
            "select A via=up:L:B return=root",
            "via direction must be one of: out, in, both",
        ),
        ("select A return=root,", "return must use return="),
        ("select A return==root.key", "return must use return="),
        (
            "select A return=root distinct=yes",
            "distinct must be true or false",
        ),
        (
            "select A return=root limit=-1",
            "limit must be a non-negative integer",
        ),
        ("select A return=root id=x", "id must be an int id"),
        (
            "select A return=root id>3",
            "backend id filter 'id' only supports '='",
        ),
        ("select =A return=root", "select needs a root model"),
        ("select", "missing required argument for select"),
    ] {
        let error = message(parsed(line).expect_err(line));
        assert!(error.contains(expected), "{line}: {error}");
    }
}

#[test]
fn structured_arguments_write_the_typed_request() {
    let request = SelectArguments::from_json(json!({
        "model": "WorkSession",
        "alias": "s",
        "filters": {"title~": "Morn"},
        "steps": [{
            "dir": "out",
            "link": "WORKED_ON",
            "model": "Project",
            "edge_alias": "w",
            "end_alias": "p",
            "edge_filters": {"minutes>=": 30},
            "end_filters": {"name": "grm-rs"},
        }, {"dir": "both", "model": "Project"}],
        "columns": [{"var": "p", "field": "name"}, {"var": "w", "field": "minutes", "name": "minutes"}],
        "order": [{"column": "minutes", "direction": "desc"}, {"var": "p", "field": "name"}],
        "distinct": true,
        "limit": 5,
    }))
    .unwrap()
    .into_request()
    .unwrap();

    assert_eq!(request.alias.as_deref(), Some("s"));
    assert_eq!(request.predicates[0].op, PredicateOp::Contains);
    assert_eq!(request.steps[0].edge_predicates[0].value, json!(30));
    assert_eq!(request.steps[0].edge_predicates[0].op, PredicateOp::Ge);
    assert_eq!(request.steps[0].end_predicates[0].field, "name");
    // A step with no link, like `*`, is the one link that joins the models.
    assert_eq!(request.steps[1].edge_model, None);
    assert_eq!(request.steps[1].direction, TraversalDirection::Both);
    assert_eq!(
        request.columns,
        [
            SelectColumn::field("p", "name"),
            SelectColumn::field("w", "minutes").named("minutes"),
        ]
    );
    assert_eq!(
        request.order,
        [
            SelectOrder::column("minutes", OrderDirection::Desc),
            SelectOrder::field("p", "name", OrderDirection::Asc),
        ]
    );
    assert!(request.distinct);
    assert_eq!(request.limit, Some(5));
}

#[test]
fn structured_arguments_refuse_what_is_not_an_argument() {
    let error = message(
        SelectArguments::from_json(json!({"model": "A", "query": "MATCH (a) RETURN a"}))
            .unwrap_err(),
    );
    assert!(error.contains("invalid select arguments"), "{error}");
    assert!(error.contains("query"), "{error}");
    for misplaced in [
        json!({"model": "A", "columns": [{"var": "root", "sum": "n"}]}),
        json!({"model": "A", "steps": [{"dir": "out", "model": "B", "via": "out:L:B"}]}),
        json!({"model": "A", "order": [{"column": "a", "desc": true}]}),
    ] {
        let error = message(SelectArguments::from_json(misplaced.clone()).unwrap_err());
        assert!(error.contains("unknown field"), "{misplaced}: {error}");
    }

    let order = |term: Value| {
        SelectArguments::from_json(json!({"model": "A", "order": [term]}))
            .unwrap()
            .into_request()
            .map_err(message)
    };
    assert!(order(json!({"column": "a", "var": "root", "field": "x"})).is_err());
    assert!(order(json!({"var": "root"})).is_err());
    assert!(
        order(json!({"column": "a", "direction": "down"}))
            .unwrap_err()
            .contains("order direction must be asc or desc")
    );
}

#[tokio::test]
async fn text_filters_are_typed_from_the_schema_before_the_strict_engine_sees_them() {
    let session = work_time().await;
    let line = "select WorkSession day=2026-12-26 via=out:w=WORKED_ON:p=Project w.on>=2026-12-27 \
                return=p.name,w.minutes";
    let mut request = parsed(line).unwrap();
    assert!(request.has_text_filters());

    // The engine takes typed values only: the text of a date is refused.
    let refused = message(session.select(request.clone()).await.unwrap_err());
    assert!(refused.contains("predicate field 'day'"), "{refused}");

    request.type_text_filters(session.catalog()).unwrap();
    assert_eq!(
        request.predicates[0].value,
        json!({"$grm_type": "date", "value": "2026-12-26"})
    );
    let result = session.select(request).await.unwrap();
    assert_eq!(
        result.to_plain_json(),
        json!({
            "columns": [
                {"name": "p.name", "kind": "value", "type": "string"},
                {"name": "w.minutes", "kind": "value", "type": "int"},
            ],
            "rows": [["grm-rs", null]],
        })
    );
}

#[tokio::test]
async fn a_text_value_that_does_not_fit_its_field_is_refused_with_the_reason() {
    let session = work_time().await;
    for (line, expected) in [
        (
            "select WorkSession day=tomorrow return=root",
            "predicate field 'day' for model 'WorkSession' must be date",
        ),
        (
            "select WorkSession via=out:WORKED_ON:Project edge.minutes=many return=root",
            "predicate field 'minutes' for link 'WORKED_ON' must be int",
        ),
    ] {
        let mut request = parsed(line).unwrap();
        let error = message(request.type_text_filters(session.catalog()).unwrap_err());
        assert!(error.contains(expected), "{line}: {error}");
    }
}

/// Typing stops at the first thing the engine will refuse, so the engine's
/// error is the one reported and not a later bad value.
#[tokio::test]
async fn the_first_mistake_in_engine_order_is_the_one_reported() {
    let session = work_time().await;
    for (line, expected) in [
        (
            "select WorkSession nope=1 day=tomorrow return=root",
            "unknown field 'nope' for model 'WorkSession'",
        ),
        (
            "select WorkSession via=out:WORKED_ON:Nope end.name=1 return=root",
            "unknown traversal end model 'Nope'",
        ),
        (
            "select WorkSession via=in:WORKED_ON:Project edge.minutes=many return=root",
            "WORKED_ON",
        ),
        (
            "select WorkSession root.sessionId=abc day=tomorrow return=root",
            "sessionId",
        ),
    ] {
        let mut request = parsed(line).unwrap();
        request
            .type_text_filters(session.catalog())
            .unwrap_or_else(|err| panic!("{line}: typing reported {err}"));
        let error = message(session.select(request).await.unwrap_err());
        assert!(error.contains(expected), "{line}: {error}");
    }
}

#[tokio::test]
async fn a_result_as_plain_json_says_what_each_column_holds() {
    let session = work_time().await;
    let mut request = parsed(
        "select s=WorkSession via=out:w=WORKED_ON:p=Project w.minutes=90 \
         return=s.day,w,p,w.from,missing=w.minutes",
    )
    .unwrap();
    request.type_text_filters(session.catalog()).unwrap();
    let result = session.select(request).await.unwrap();

    let plain = result.to_plain_json();
    assert_eq!(
        plain["columns"],
        json!([
            {"name": "s.day", "kind": "value", "type": "date"},
            {"name": "w", "kind": "edge", "model": "WORKED_ON"},
            {"name": "p", "kind": "node", "model": "Project"},
            {"name": "w.from", "kind": "value", "type": "int"},
            {"name": "missing", "kind": "value", "type": "int"},
        ])
    );
    let row = &plain["rows"][0];
    assert_eq!(row[0], json!({"$grm_type": "date", "value": "2026-12-26"}));
    assert_eq!(row[1]["kind"], "edge");
    assert_eq!(row[1]["model"], "WORKED_ON");
    assert_eq!(row[1]["props"]["minutes"], 90);
    assert_eq!(row[1]["from"], row[3]);
    assert_eq!(row[2]["kind"], "node");
    assert_eq!(row[2]["props"]["name"], "grm-rs");
    assert_eq!(row[4], 90);

    // The same rows keyed by column name.
    let objects = result.rows_as_json_objects();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0]["p"], row[2]);
    assert_eq!(objects[0]["missing"], 90);
}
