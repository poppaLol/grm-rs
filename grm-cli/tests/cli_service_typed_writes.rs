//! Issue #191: in gRPC service mode the CLI must define fields of every declared
//! type and type the values it writes from the schema's field types, as the local
//! session does, and send the service canonical typed values. Every test drives the
//! real `grm` binary against an in-process workspace service bound to an ephemeral
//! loopback port; where the local session prints the same shape, the same commands
//! are also run through a local `grm session` and the output compared.

mod common;

use common::{ServiceHarness, SessionRun, run_local_session};
use grm_rs::{FieldValueType, PrimitiveKind, parse_typed_value};
use grm_service_api as svc;
use serde_json::{Value, json};

const WORKSPACE: &str = "typed-writes";
const REF_A: &str = "123e4567-e89b-12d3-a456-426614174000";
const REF_B: &str = "123e4567-e89b-12d3-a456-426614174001";

/// One field of every declared type. `DateTime` is written in mixed case because
/// type keywords are case-insensitive in the local session.
const DEFINE_SAMPLE: &str = "model.define Sample sampleId \
    title:string:required count:int:optional score:float:optional active:bool:optional \
    raw:bytes:optional cost:decimal:optional day:date:required at:DateTime:optional \
    length:duration:optional ref:uuid:optional";
const DEFINE_OWNER: &str = "model.define Owner ownerId label:string:required";
const DEFINE_LINK: &str = "link.define OWNS Owner Sample ownsId \
    note:string:optional weight:int:optional ratio:float:optional checked:bool:optional \
    blob:bytes:optional price:decimal:optional since:date:required seenAt:datetime:optional \
    span:duration:optional token:uuid:optional";

const FIELD_TYPES: [FieldValueType; 10] = [
    FieldValueType::String,
    FieldValueType::Int,
    FieldValueType::Float,
    FieldValueType::Bool,
    FieldValueType::Bytes,
    FieldValueType::Decimal,
    FieldValueType::Date,
    FieldValueType::DateTime,
    FieldValueType::Duration,
    FieldValueType::Uuid,
];

fn typed(kind: PrimitiveKind, raw: &str) -> Value {
    parse_typed_value(kind, raw).unwrap()
}

/// Runs `commands` in one service-mode session on a fresh workspace.
async fn run_service(commands: &[&str]) -> SessionRun {
    let service = ServiceHarness::start().await;
    let run = service.run_session(WORKSPACE, "create", commands).await;
    service.stop().await;
    run
}

/// The `props` of each row a `format=jsonl` find printed.
fn jsonl_props(section: &str) -> Vec<Value> {
    section
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let row: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("not a jsonl row ({error}): {section}"));
            row["props"].clone()
        })
        .collect()
}

fn assert_no_errors(run: &SessionRun) {
    for section in &run.sections {
        assert!(
            !section.contains("error") && !section.contains("violation"),
            "unexpected error: {section}"
        );
    }
    assert!(!run.stderr.contains("warning"), "{}", run.stderr);
}

#[tokio::test]
async fn service_mode_defines_models_and_links_with_every_field_type() {
    let service = ServiceHarness::start().await;
    let run = service
        .run_session(
            WORKSPACE,
            "create",
            &[DEFINE_SAMPLE, DEFINE_OWNER, DEFINE_LINK],
        )
        .await;
    assert_no_errors(&run);
    assert_eq!(run.sections[0], "Defined node model Sample\n");
    assert_eq!(run.sections[2], "Defined edge model OWNS\n");

    // The schema the service holds, read through the structured client.
    let mut client = svc::GrpcWorkspaceClient::connect(
        &service.endpoint,
        WORKSPACE,
        svc::GrpcWorkspaceMode::Open,
    )
    .await
    .unwrap();
    let schema = client.schema_list().await.unwrap();
    client.close().await.unwrap();
    service.stop().await;

    let sample = schema
        .node_models
        .iter()
        .find(|model| model.name == "Sample")
        .expect("Sample is defined");
    let owns = schema
        .edge_models
        .iter()
        .find(|model| model.name == "OWNS")
        .expect("OWNS is defined");
    for (owner, fields) in [("Sample", &sample.fields), ("OWNS", &owns.fields)] {
        let types = fields
            .iter()
            .map(|field| field.value_type)
            .collect::<Vec<_>>();
        let expected = FIELD_TYPES.map(grm_rs::RuntimeValueType::from);
        assert_eq!(types, expected, "{owner} field types");
    }
    let required = |fields: &[grm_rs::RuntimeField]| {
        fields
            .iter()
            .filter(|field| field.required)
            .map(|field| field.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(required(&sample.fields), ["title", "day"]);
    assert_eq!(required(&owns.fields), ["since"]);
}

#[tokio::test]
async fn service_mode_rejects_unknown_field_type_keywords() {
    let run = run_service(&[
        "model.define Bad badId amount:money:required",
        "link.define BAD Bad Bad linkId amount:timestamp:optional",
        "model.list",
    ])
    .await;
    for (section, keyword) in run.sections.iter().zip(["money", "timestamp"]) {
        assert!(
            section.contains(&format!("invalid field type '{keyword}'")),
            "{section}"
        );
        for expected in ["date", "datetime", "decimal", "duration", "uuid", "bytes"] {
            assert!(section.contains(expected), "{section}");
        }
    }
    assert!(!run.sections[2].contains("Bad"), "{}", run.sections[2]);
}

#[tokio::test]
async fn service_mode_node_create_and_update_write_every_field_type() {
    let create = format!(
        "node.create Sample title=first count=7 score=1.5 active=true raw=aGk= cost=12.5 \
         day=2026-10-09 at=2026-10-09T10:00:00+02:00 length=PT90S ref={REF_A}"
    );
    let update = format!(
        "node.update Sample 1 title=second count=-3 score=0.25 active=false raw=Ynll cost=-0.75 \
         day=2026-10-11 at=2026-10-11T09:30:00Z length=PT30S ref={REF_B}"
    );
    let commands = [
        DEFINE_SAMPLE,
        create.as_str(),
        "node.find Sample format=jsonl",
        update.as_str(),
        "node.find Sample format=jsonl",
        // The values written are found again by typed filters (#151).
        "node.find Sample day=2026-10-11 cost<0 format=jsonl",
        "node.find Sample day=2026-10-09 format=jsonl",
    ];
    let run = run_service(&commands).await;
    assert_no_errors(&run);

    assert_eq!(
        jsonl_props(&run.sections[2]),
        [json!({
            "title": "first",
            "count": 7,
            "score": 1.5,
            "active": true,
            "raw": typed(PrimitiveKind::Bytes, "aGk="),
            "cost": typed(PrimitiveKind::Decimal, "12.5"),
            "day": typed(PrimitiveKind::Date, "2026-10-09"),
            // Lexical input with an offset is normalised to UTC.
            "at": typed(PrimitiveKind::DateTime, "2026-10-09T08:00:00Z"),
            "length": typed(PrimitiveKind::Duration, "PT90S"),
            "ref": typed(PrimitiveKind::Uuid, REF_A),
        })]
    );
    // The write commands print the stored node too, typed values as their text.
    assert!(
        run.sections[1].contains("day=2026-10-09"),
        "{}",
        run.sections[1]
    );
    let updated = json!({
        "title": "second",
        "count": -3,
        "score": 0.25,
        "active": false,
        "raw": typed(PrimitiveKind::Bytes, "Ynll"),
        "cost": typed(PrimitiveKind::Decimal, "-0.75"),
        "day": typed(PrimitiveKind::Date, "2026-10-11"),
        "at": typed(PrimitiveKind::DateTime, "2026-10-11T09:30:00Z"),
        "length": typed(PrimitiveKind::Duration, "PT30S"),
        "ref": typed(PrimitiveKind::Uuid, REF_B),
    });
    for index in [4, 5] {
        assert_eq!(
            jsonl_props(&run.sections[index]),
            std::slice::from_ref(&updated)
        );
    }
    assert!(jsonl_props(&run.sections[6]).is_empty());

    // The local session stores and prints exactly the same rows.
    let local = run_local_session(&commands);
    for index in [2, 4, 5, 6] {
        assert_eq!(
            run.sections[index], local.sections[index],
            "`{}` differs from the local session",
            commands[index]
        );
    }
}

#[tokio::test]
async fn service_mode_edge_create_and_update_write_every_field_type() {
    let create = format!(
        "edge.create OWNS from=owner to=sample note=first weight=3 ratio=0.5 checked=true \
         blob=aGk= price=9.99 since=2026-10-09 seenAt=2026-10-09T08:00:00Z span=PT1.5S \
         token={REF_A}"
    );
    let update = format!(
        "edge.update OWNS 1 note=second weight=8 ratio=2.5 checked=false blob=Ynll price=10 \
         since=2026-10-12 seenAt=2026-10-12T23:00:00-01:00 span=-PT2S token={REF_B}"
    );
    let commands = [
        DEFINE_SAMPLE,
        DEFINE_OWNER,
        DEFINE_LINK,
        "let owner = node.create Owner label=Laurie",
        "let sample = node.create Sample title=first day=2026-10-09",
        create.as_str(),
        "edge.find OWNS format=jsonl",
        update.as_str(),
        "edge.find OWNS format=jsonl",
        // The values written are found again by typed filters (#151).
        "edge.find OWNS since=2026-10-12 weight>5 format=jsonl",
        // Endpoints given as ids rather than bindings.
        "edge.create OWNS from=1 to=2 since=2026-10-13",
        "edge.find OWNS since=2026-10-13 format=jsonl",
    ];
    let run = run_service(&commands).await;
    assert_no_errors(&run);

    assert_eq!(
        jsonl_props(&run.sections[6]),
        [json!({
            "note": "first",
            "weight": 3,
            "ratio": 0.5,
            "checked": true,
            "blob": typed(PrimitiveKind::Bytes, "aGk="),
            "price": typed(PrimitiveKind::Decimal, "9.99"),
            "since": typed(PrimitiveKind::Date, "2026-10-09"),
            "seenAt": typed(PrimitiveKind::DateTime, "2026-10-09T08:00:00Z"),
            "span": typed(PrimitiveKind::Duration, "PT1.5S"),
            "token": typed(PrimitiveKind::Uuid, REF_A),
        })]
    );
    assert!(
        run.sections[5].contains("Edge OWNS ownsId=1 from=1 to=2"),
        "{}",
        run.sections[5]
    );
    let updated = json!({
        "note": "second",
        "weight": 8,
        "ratio": 2.5,
        "checked": false,
        "blob": typed(PrimitiveKind::Bytes, "Ynll"),
        "price": typed(PrimitiveKind::Decimal, "10"),
        "since": typed(PrimitiveKind::Date, "2026-10-12"),
        "seenAt": typed(PrimitiveKind::DateTime, "2026-10-13T00:00:00Z"),
        "span": typed(PrimitiveKind::Duration, "-PT2S"),
        "token": typed(PrimitiveKind::Uuid, REF_B),
    });
    for index in [8, 9] {
        assert_eq!(
            jsonl_props(&run.sections[index]),
            std::slice::from_ref(&updated)
        );
    }
    assert_eq!(
        jsonl_props(&run.sections[11]),
        [json!({ "since": typed(PrimitiveKind::Date, "2026-10-13") })]
    );

    // The local session stores and prints exactly the same rows.
    let local = run_local_session(&commands);
    for index in [6, 8, 9, 11] {
        assert_eq!(
            run.sections[index], local.sections[index],
            "`{}` differs from the local session",
            commands[index]
        );
    }
}

#[tokio::test]
async fn service_mode_writes_keep_text_that_looks_like_another_type() {
    let commands = [
        DEFINE_SAMPLE,
        DEFINE_OWNER,
        DEFINE_LINK,
        // A string field keeps numeric- and bool-looking text; a float field takes
        // `2` as the float 2.0; bool text is case-insensitive.
        "node.create Sample title=2026 score=2 active=TRUE day=2026-10-09",
        "node.create Owner label=true",
        "edge.create OWNS from=2 to=1 note=42 ratio=1 since=2026-10-09",
        "node.update Sample 1 title=1.5",
        "edge.update OWNS 1 note=false",
        "node.find Sample format=jsonl",
        "node.find Owner format=jsonl",
        "edge.find OWNS format=jsonl",
        // An empty value is an empty string.
        "node.update Sample 1 title=",
        "node.find Sample title=2026 format=jsonl",
    ];
    let run = run_service(&commands).await;
    assert_no_errors(&run);

    assert_eq!(
        jsonl_props(&run.sections[8]),
        [json!({
            "title": "1.5",
            "score": 2.0,
            "active": true,
            "day": typed(PrimitiveKind::Date, "2026-10-09"),
        })]
    );
    assert!(
        run.sections[8].contains(r#""score":2.0"#),
        "{}",
        run.sections[8]
    );
    assert_eq!(jsonl_props(&run.sections[9]), [json!({ "label": "true" })]);
    assert_eq!(
        jsonl_props(&run.sections[10]),
        [json!({
            "note": "false",
            "ratio": 1.0,
            "since": typed(PrimitiveKind::Date, "2026-10-09"),
        })]
    );
    assert!(run.sections[11].contains("title=}"), "{}", run.sections[11]);

    let local = run_local_session(&commands);
    for index in [8, 9, 10, 12] {
        assert_eq!(
            run.sections[index], local.sections[index],
            "`{}` differs from the local session",
            commands[index]
        );
    }
}

#[tokio::test]
async fn service_mode_invalid_write_values_name_the_field_and_expected_type() {
    let setup = [
        DEFINE_SAMPLE,
        DEFINE_OWNER,
        DEFINE_LINK,
        "node.create Sample title=first day=2026-10-09",
        "node.create Owner label=Laurie",
        "edge.create OWNS from=2 to=1 since=2026-10-09",
    ];
    // (command, field, owner, type keyword, reason)
    let model = "model 'Sample'";
    let link = "link 'OWNS'";
    let cases = [
        (
            "node.create Sample title=x day=2026-13-45",
            "day",
            model,
            "date",
            "YYYY-MM-DD",
        ),
        (
            "node.create Sample title=x day=09/10/2026",
            "day",
            model,
            "date",
            "YYYY-MM-DD",
        ),
        (
            "node.create Sample title=x day=2026-10-09 count=1.5",
            "count",
            model,
            "int",
            "expected int",
        ),
        (
            "node.create Sample title=x day=2026-10-09 score=fast",
            "score",
            model,
            "float",
            "finite float",
        ),
        (
            "node.create Sample title=x day=2026-10-09 active=yes",
            "active",
            model,
            "bool",
            "true/false",
        ),
        (
            "node.create Sample title=x day=2026-10-09 raw=zz!",
            "raw",
            model,
            "bytes",
            "base64",
        ),
        (
            "node.create Sample title=x day=2026-10-09 cost=12.50",
            "cost",
            model,
            "decimal",
            "canonical finite decimal",
        ),
        (
            "node.update Sample 1 at=2026-10-09",
            "at",
            model,
            "datetime",
            "RFC3339",
        ),
        (
            "node.update Sample 1 length=90s",
            "length",
            model,
            "duration",
            "PT0S",
        ),
        (
            "node.update Sample 1 ref=not-a-uuid",
            "ref",
            model,
            "uuid",
            "canonical uuid",
        ),
        (
            "edge.create OWNS from=2 to=1 since=tomorrow",
            "since",
            link,
            "date",
            "YYYY-MM-DD",
        ),
        (
            "edge.update OWNS 1 weight=heavy",
            "weight",
            link,
            "int",
            "expected int",
        ),
        (
            "edge.update OWNS 1 since=2026-1-1",
            "since",
            link,
            "date",
            "YYYY-MM-DD",
        ),
    ];
    let mut commands = setup.to_vec();
    commands.extend(cases.iter().map(|case| case.0));
    // The session keeps going, and no rejected command wrote anything.
    commands.extend([
        "node.find Sample format=jsonl",
        "edge.find OWNS format=jsonl",
    ]);
    let run = run_service(&commands).await;

    let local = run_local_session(&commands);
    for (offset, (command, field, owner, type_name, reason)) in cases.iter().enumerate() {
        let output = &run.sections[setup.len() + offset];
        for needle in [
            format!("field '{field}' for {owner}"),
            format!("must be {type_name}"),
            reason.to_string(),
        ] {
            assert!(
                output.contains(&needle),
                "`{command}`: missing `{needle}` in: {output}"
            );
        }
        // The CLI adapter rejects the text itself; nothing is sent to the service.
        assert!(!output.contains("backend error"), "{output}");
        // The local session rejects the same command.
        let local_output = &local.sections[setup.len() + offset];
        assert!(
            local_output.contains("constraint violation") && local_output.contains(reason),
            "`{command}` locally: {local_output}"
        );
    }

    let nodes = &run.sections[setup.len() + cases.len()];
    let edges = &run.sections[setup.len() + cases.len() + 1];
    assert_eq!(
        jsonl_props(nodes),
        [json!({ "title": "first", "day": typed(PrimitiveKind::Date, "2026-10-09") })]
    );
    assert_eq!(
        jsonl_props(edges),
        [json!({ "since": typed(PrimitiveKind::Date, "2026-10-09") })]
    );
    assert_eq!(nodes, &local.sections[setup.len() + cases.len()]);
    assert_eq!(edges, &local.sections[setup.len() + cases.len() + 1]);
}

#[tokio::test]
async fn service_mode_unknown_and_missing_write_fields_are_still_reported() {
    let run = run_service(&[
        DEFINE_SAMPLE,
        DEFINE_OWNER,
        DEFINE_LINK,
        "node.create Sample title=first day=2026-10-09 nope=1",
        "node.create Sample title=first",
        "node.create Missing day=2026-10-09",
        "node.create Sample title=first day=2026-10-09",
        "node.create Owner label=Laurie",
        "node.update Sample 1 nope=1",
        "edge.create OWNS from=2 to=1 since=2026-10-09 nope=1",
        "edge.create OWNS from=2 to=1",
        "edge.create OWNS to=1 since=2026-10-09",
        "edge.create OWNS from=nobody to=1 since=2026-10-09",
        "edge.create MISSING from=2 to=1 since=2026-10-09",
    ])
    .await;
    let expected = [
        (3, "unknown field 'nope' for model 'Sample'"),
        (4, "missing required field 'day'"),
        (5, "unknown model 'Missing'"),
        (8, "unknown field 'nope' for model 'Sample'"),
        (9, "unknown field 'nope'"),
        (10, "missing required field 'since'"),
        (11, "edge.create requires from=<id>"),
        (12, "unknown binding 'nobody' for edge.create from"),
        (13, "unknown link 'MISSING'"),
    ];
    for (index, needle) in expected {
        assert!(
            run.sections[index].contains(needle),
            "missing `{needle}` in: {}",
            run.sections[index]
        );
    }
}
