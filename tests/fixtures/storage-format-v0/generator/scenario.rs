//! The data behind the storage format version 0 fixtures.
//!
//! This file is compiled twice: by the fixture generator, run against the commit
//! named in the README, and by `tests/runtime_storage_format.rs`, which replays the
//! same operations on the current runtime and compares the bytes. It must only use
//! public API that exists in both.
//!
//! The operations cover every `RuntimeValueType`, both `RuntimeSchemaOrigin`
//! values, both `BackendIdType` values, batches, updates and deletes.

#![allow(dead_code)]

use std::collections::BTreeMap;

use grm_rs::{
    BackendIdType, DurableOperation, RuntimeField, RuntimeNodeModel, RuntimeRelModel,
    RuntimeSchemaOrigin, RuntimeValueType, StoredNode, StoredRel,
};
use serde_json::Value;

/// Every value type, in declaration order, with a sample input for each.
pub const VALUE_TYPES: [(RuntimeValueType, &str, &str); 10] = [
    (
        RuntimeValueType::String,
        "text",
        "quote \" backslash \\ newline \n tab \t unicode \u{e9}\u{4e2d}\u{1f600}",
    ),
    (RuntimeValueType::Int, "count", "-9223372036854775808"),
    (RuntimeValueType::Float, "ratio", "0.1"),
    (RuntimeValueType::Bool, "flag", "true"),
    (RuntimeValueType::Bytes, "blob", "AAEC/f7/"),
    (
        RuntimeValueType::Decimal,
        "amount",
        "12345678901234567890.0001",
    ),
    (RuntimeValueType::Date, "day", "2026-12-23"),
    (RuntimeValueType::DateTime, "at", "2026-12-23T10:11:12.345Z"),
    (RuntimeValueType::Duration, "took", "-PT1.5S"),
    (
        RuntimeValueType::Uuid,
        "ref",
        "123e4567-e89b-12d3-a456-426614174000",
    ),
];

fn all_fields(first_required: bool) -> Vec<RuntimeField> {
    VALUE_TYPES
        .iter()
        .enumerate()
        .map(|(index, (value_type, name, _))| RuntimeField {
            name: (*name).to_string(),
            value_type: *value_type,
            required: first_required && index == 0,
        })
        .collect()
}

fn all_props() -> BTreeMap<String, Value> {
    VALUE_TYPES
        .iter()
        .map(|(value_type, name, input)| {
            (
                (*name).to_string(),
                value_type.parse_value(input).expect("sample value parses"),
            )
        })
        .collect()
}

fn props(entries: &[(&str, Value)]) -> BTreeMap<String, Value> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

pub fn all_types_model() -> RuntimeNodeModel {
    RuntimeNodeModel {
        name: "AllTypes".to_string(),
        label: "AllTypes".to_string(),
        id_field_name: "allTypesId".to_string(),
        id_type: BackendIdType::Int64,
        origin: RuntimeSchemaOrigin::Declared,
        fields: all_fields(true),
    }
}

pub fn tagged_model() -> RuntimeNodeModel {
    RuntimeNodeModel {
        name: "Tagged".to_string(),
        label: "Tagged".to_string(),
        id_field_name: "taggedId".to_string(),
        id_type: BackendIdType::Uuid,
        origin: RuntimeSchemaOrigin::Inferred,
        fields: vec![RuntimeField {
            name: "name".to_string(),
            value_type: RuntimeValueType::String,
            required: false,
        }],
    }
}

pub fn links_model() -> RuntimeRelModel {
    RuntimeRelModel {
        name: "Links".to_string(),
        rel_type: "LINKS".to_string(),
        from_model: "AllTypes".to_string(),
        to_model: "Tagged".to_string(),
        id_field_name: "linksId".to_string(),
        id_type: BackendIdType::Int64,
        origin: RuntimeSchemaOrigin::Declared,
        fields: all_fields(false),
    }
}

pub fn refers_model() -> RuntimeRelModel {
    RuntimeRelModel {
        name: "Refers".to_string(),
        rel_type: "REFERS".to_string(),
        from_model: "Tagged".to_string(),
        to_model: "AllTypes".to_string(),
        id_field_name: "refersId".to_string(),
        id_type: BackendIdType::Uuid,
        origin: RuntimeSchemaOrigin::Inferred,
        fields: Vec::new(),
    }
}

fn node(id: i64, label: &str, props: BTreeMap<String, Value>) -> StoredNode {
    StoredNode {
        id,
        labels: vec![label.to_string()],
        props,
    }
}

fn rel(id: i64, rel_type: &str, from: i64, to: i64, props: BTreeMap<String, Value>) -> StoredRel {
    StoredRel {
        id,
        rel_type: rel_type.to_string(),
        from,
        to,
        props,
    }
}

/// The schema half of the operations: what the `with-log` checkpoints hold
/// before their log is replayed.
pub fn schema_operations() -> Vec<DurableOperation> {
    vec![
        DurableOperation::RegisterNodeModel {
            model: all_types_model(),
        },
        DurableOperation::RegisterNodeModel {
            model: tagged_model(),
        },
        DurableOperation::RegisterRelModel {
            model: links_model(),
        },
        DurableOperation::RegisterRelModel {
            model: refers_model(),
        },
    ]
}

/// The data half of the operations.
pub fn data_operations() -> Vec<DurableOperation> {
    let required_only = props(&[("text", Value::String("only the required field".into()))]);
    let mut updated = all_props();
    updated.insert("count".to_string(), Value::from(i64::MAX));
    updated.insert("ratio".to_string(), Value::from(-1.0e-7));
    updated.insert("flag".to_string(), Value::Bool(false));

    vec![
        DurableOperation::UpsertNode {
            node: node(1, "AllTypes", all_props()),
        },
        DurableOperation::UpsertNode {
            node: node(2, "AllTypes", required_only),
        },
        DurableOperation::Batch {
            ops: vec![
                DurableOperation::UpsertNode {
                    node: node(
                        3,
                        "Tagged",
                        props(&[("name", Value::String("t\u{e9}".into()))]),
                    ),
                },
                DurableOperation::UpsertNode {
                    node: node(4, "Tagged", BTreeMap::new()),
                },
                DurableOperation::UpsertRel {
                    rel: rel(1, "LINKS", 1, 3, all_props()),
                },
                DurableOperation::UpsertRel {
                    rel: rel(2, "REFERS", 4, 2, BTreeMap::new()),
                },
            ],
        },
        DurableOperation::UpsertNode {
            node: node(1, "AllTypes", updated),
        },
        DurableOperation::UpsertRel {
            rel: rel(3, "LINKS", 2, 4, props(&[("ratio", Value::from(2.5))])),
        },
        DurableOperation::DeleteRel { id: 3 },
        DurableOperation::UpsertNode {
            node: node(
                5,
                "Tagged",
                props(&[("name", Value::String("gone".into()))]),
            ),
        },
        DurableOperation::DeleteNode { id: 5 },
    ]
}

/// Every operation, schema first: the known sequence whose log bytes the
/// fixtures record.
pub fn all_operations() -> Vec<DurableOperation> {
    let mut ops = schema_operations();
    ops.extend(data_operations());
    ops
}

/// The last complete record of the torn log, followed by the first half of
/// another record with no newline: what an interrupted append leaves behind.
pub fn torn_record_fragment() -> &'static [u8] {
    br#"{"UpsertNode":{"node":{"id":6,"labels":["Tagged"],"pro"#
}
