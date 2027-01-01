use std::collections::BTreeMap;

use grm_rs::{GrmError, Result as GrmResult};
use rmcp::ErrorData as McpError;
use rmcp::model::JsonObject;
use rmcp::schemars;
use rmcp::schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldParam {
    pub name: String,
    #[serde(rename = "type")]
    pub value_type: String,
    pub required: bool,
}

impl JsonSchema for FieldParam {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "FieldParam".into()
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        field_schema_value()
            .try_into()
            .expect("valid FieldParam schema")
    }
}

fn field_schema_value() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {
                "type": "string",
                "description": "Runtime property field name."
            },
            "type": {
                "type": "string",
                "enum": ["string", "int", "float", "bool"],
                "description": "Runtime property value type."
            },
            "required": {
                "type": "boolean",
                "description": "Whether this field must be present when creating an instance."
            }
        },
        "required": ["name", "type", "required"],
        "additionalProperties": false
    })
}

fn fields_schema() -> Value {
    json!({
        "type": "array",
        "default": [],
        "items": field_schema_value()
    })
}

fn props_schema() -> Value {
    json!({
        "type": "object",
        "default": {},
        "additionalProperties": {
            "anyOf": [
                { "type": "string" },
                { "type": "number" },
                { "type": "boolean" }
            ]
        }
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DefineNodeParams {
    pub name: String,
    pub id_field: String,
    #[serde(default)]
    pub fields: Vec<FieldParam>,
}

impl JsonSchema for DefineNodeParams {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "DefineNodeParams".into()
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "id_field": { "type": "string" },
                "fields": fields_schema()
            },
            "required": ["name", "id_field"],
            "additionalProperties": false
        })
        .try_into()
        .expect("valid DefineNodeParams schema")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DefineEdgeParams {
    pub name: String,
    pub from_model: String,
    pub to_model: String,
    pub id_field: String,
    #[serde(default)]
    pub fields: Vec<FieldParam>,
}

impl JsonSchema for DefineEdgeParams {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "DefineEdgeParams".into()
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "from_model": { "type": "string" },
                "to_model": { "type": "string" },
                "id_field": { "type": "string" },
                "fields": fields_schema()
            },
            "required": ["name", "from_model", "to_model", "id_field"],
            "additionalProperties": false
        })
        .try_into()
        .expect("valid DefineEdgeParams schema")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct NodeCreateParams {
    pub model: String,
    #[serde(default)]
    pub props: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct NodeUpdateParams {
    pub model: String,
    pub id: i64,
    #[serde(default)]
    pub props: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct NodeDeleteParams {
    pub model: String,
    pub id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct NodeFindParams {
    pub model: String,
    #[serde(default)]
    pub filters: BTreeMap<String, Value>,
    #[serde(default)]
    pub via: Vec<String>,
    #[serde(default)]
    pub end_filters: BTreeMap<String, Value>,
    #[serde(default)]
    pub edge_filters: BTreeMap<String, Value>,
    #[serde(default, rename = "return")]
    pub return_mode: Option<String>,
    #[serde(default)]
    pub order: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub offset: Option<u64>,
}

impl NodeFindParams {
    pub(crate) fn into_node_find_request(self) -> grm_rs::Result<grm_rs::NodeFindRequest> {
        let mut filters = self.filters;
        for (key, value) in self.end_filters {
            filters.insert(format!("end.{key}"), value);
        }
        for (key, value) in self.edge_filters {
            filters.insert(format!("edge.{key}"), value);
        }
        if let Some(return_mode) = self.return_mode {
            filters.insert("return".to_string(), Value::String(return_mode));
        }
        if let Some(order) = self.order {
            filters.insert("order".to_string(), Value::String(order));
        }
        if let Some(limit) = self.limit {
            filters.insert("limit".to_string(), Value::from(limit));
        }
        if let Some(offset) = self.offset {
            filters.insert("offset".to_string(), Value::from(offset));
        }

        let mut request =
            grm_rs::NodeFindRequest::from_adapter_filter_values(&self.model, filters)?;
        for via in self.via {
            let parsed = grm_rs::NodeFindRequest::from_adapter_query_terms(
                &self.model,
                [grm_rs::QueryTerm {
                    key: "via".to_string(),
                    value: via,
                }],
            )?;
            request.traversals.extend(parsed.traversals);
        }
        Ok(request)
    }
}

/// The arguments of `grm_select`: a typed select (ADR 0017), with its filters
/// written as the filter maps `grm_node_find` takes. It has no query text in
/// it; see `grm_rs::SelectArguments`, which this mirrors field for field.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelectParams {
    /// The root node model.
    pub model: String,
    /// An alias for the root, beside its default name `root`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// Match only the root with this id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    /// Filters on the root, keyed by field and operator suffix, as in
    /// grm_node_find: `name`, `age>=`, `title~`.
    #[serde(default)]
    pub filters: BTreeMap<String, Value>,
    /// The traversal steps, in order. May be empty.
    #[serde(default)]
    pub steps: Vec<SelectStepParam>,
    /// The columns of each row, in order. At least one.
    pub columns: Vec<SelectColumnParam>,
    /// How the rows are ordered. Earlier terms decide first.
    #[serde(default)]
    pub order: Vec<SelectOrderParam>,
    /// Drop repeated rows. Off by default: there is one row per matched path.
    #[serde(default)]
    pub distinct: bool,
    /// Return at most this many rows, counted after `offset`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// Skip this many rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelectStepParam {
    /// `out`, `in` or `both`.
    pub dir: String,
    /// The link to follow. Left out, or `*`, means the one link that joins
    /// the two models in this direction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// The node model at the end of the step.
    pub model: String,
    /// An alias for this step's edge, beside `edge<n>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge_alias: Option<String>,
    /// An alias for the node at the end of this step, beside `end<n>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_alias: Option<String>,
    /// Filters on this step's edge, keyed as `filters` is.
    #[serde(default)]
    pub edge_filters: BTreeMap<String, Value>,
    /// Filters on the node at the end of this step, keyed as `filters` is.
    #[serde(default)]
    pub end_filters: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelectColumnParam {
    /// The position: `root`, `edge<n>`, `end<n>`, `edge` or `end` (the last
    /// step), or an alias.
    pub var: String,
    /// The field to return. Left out, the column is the whole node or edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// The column's name in the result. Left out, it is `var` or `var.field`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Either `column`, or `var` and `field`.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelectOrderParam {
    /// Order by this column of the result, by its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    /// Order by a field of this position, returned or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub var: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// `asc` (the default) or `desc`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
}

impl SelectParams {
    /// The typed request these arguments write. Filter values given as
    /// plain strings are still text; the caller types them from the schema.
    pub(crate) fn into_select_request(self) -> grm_rs::Result<grm_rs::SelectRequest> {
        grm_rs::SelectArguments::from_json(serde_json::to_value(self).map_err(json_error)?)?
            .into_request()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EdgeCreateParams {
    pub model: String,
    pub from: i64,
    pub to: i64,
    #[serde(default)]
    pub props: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EdgeUpdateParams {
    pub model: String,
    pub id: i64,
    #[serde(default)]
    pub props: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EdgeDeleteParams {
    pub model: String,
    pub id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EdgeFindParams {
    pub model: String,
    #[serde(default)]
    pub filters: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct QueryParams {
    pub command: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileFormat {
    Json,
    Binary,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FileFormatParams {
    pub format: FileFormat,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PathParams {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ExportParams {
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ToolHelpParams {
    pub tool: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BatchResponse {
    Summary,
    Detailed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchParams {
    #[serde(flatten)]
    pub batch: grm_rs::SessionBatchParams,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

impl JsonSchema for BatchParams {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "BatchParams".into()
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json!({
            "type": "object",
            "properties": {
                "atomic": {
                    "type": "boolean",
                    "default": true,
                    "description": "Whether the batch should apply all operations or roll back all successful operations after the first failure."
                },
                "allow_deletes": {
                    "type": "boolean",
                    "default": false,
                    "description": "Must be true for node_delete or edge_delete operations to run."
                },
                "response": {
                    "type": "string",
                    "enum": ["summary", "detailed"],
                    "default": "summary",
                    "description": "Use detailed to include created, updated, or deleted ids in the response."
                },
                "idempotency_key": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 128,
                    "description": "gRPC mode only. A new unique value for each intended batch, such as a UUID; recommended when the batch creates nodes or edges. If the same batch is sent again with the same key, the original result is returned with replayed=true and nothing is written again. Omit it in other modes, which reject it."
                },
                "ops": {
                    "type": "array",
                    "description": "Ordered structured schema/node/edge operation objects. Do not pass CLI command strings or JSON-encoded strings; each item must be an object such as {\"op\":\"node_create\",\"args\":{\"model\":\"File\",\"props\":{\"path\":\"src/lib.rs\"}}}.",
                    "items": batch_op_schema()
                }
            },
            "required": ["ops"],
            "additionalProperties": false
        })
        .try_into()
        .expect("valid BatchParams schema")
    }
}

fn object_schema(properties: Value, required: Vec<&str>) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

fn batch_op_variant_schema(op: &str, args: Value) -> Value {
    object_schema(
        json!({
            "op": {
                "type": "string",
                "enum": [op]
            },
            "args": args
        }),
        vec!["op", "args"],
    )
}

fn batch_op_schema() -> Value {
    let define_node_args = json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" },
            "id_field": { "type": "string" },
            "fields": fields_schema()
        },
        "required": ["name", "id_field"],
        "additionalProperties": false
    });
    let define_edge_args = json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" },
            "from_model": { "type": "string" },
            "to_model": { "type": "string" },
            "id_field": { "type": "string" },
            "fields": fields_schema()
        },
        "required": ["name", "from_model", "to_model", "id_field"],
        "additionalProperties": false
    });
    let node_create_args = object_schema(
        json!({
            "ref": {
                "type": "string",
                "description": "Batch-local reference that later edge_create operations may use as an endpoint."
            },
            "model": { "type": "string" },
            "props": props_schema()
        }),
        vec!["model"],
    );
    let node_update_args = object_schema(
        json!({
            "model": { "type": "string" },
            "id": { "type": "integer", "format": "int64" },
            "props": props_schema()
        }),
        vec!["model", "id"],
    );
    let node_delete_args = object_schema(
        json!({
            "model": { "type": "string" },
            "id": { "type": "integer", "format": "int64" }
        }),
        vec!["model", "id"],
    );
    let endpoint_schema = json!({
        "anyOf": [
            { "type": "integer", "format": "int64" },
            { "type": "string" }
        ],
        "description": "Numeric node id or batch-local ref created by an earlier node_create operation."
    });
    let edge_create_args = object_schema(
        json!({
            "model": { "type": "string" },
            "from": endpoint_schema.clone(),
            "to": endpoint_schema,
            "props": props_schema()
        }),
        vec!["model", "from", "to"],
    );
    let edge_update_args = object_schema(
        json!({
            "model": { "type": "string" },
            "id": { "type": "integer", "format": "int64" },
            "props": props_schema()
        }),
        vec!["model", "id"],
    );
    let edge_delete_args = object_schema(
        json!({
            "model": { "type": "string" },
            "id": { "type": "integer", "format": "int64" }
        }),
        vec!["model", "id"],
    );

    json!({
        "oneOf": [
            batch_op_variant_schema("schema_define_node", define_node_args),
            batch_op_variant_schema("schema_define_edge", define_edge_args),
            batch_op_variant_schema("node_create", node_create_args),
            batch_op_variant_schema("node_update", node_update_args),
            batch_op_variant_schema("node_delete", node_delete_args),
            batch_op_variant_schema("edge_create", edge_create_args),
            batch_op_variant_schema("edge_update", edge_update_args),
            batch_op_variant_schema("edge_delete", edge_delete_args)
        ]
    })
}

pub(crate) fn value_map_to_raw(
    values: BTreeMap<String, Value>,
) -> GrmResult<BTreeMap<String, String>> {
    values
        .into_iter()
        .map(|(key, value)| Ok((key, value_to_raw(value)?)))
        .collect()
}

pub(crate) fn json_error(err: serde_json::Error) -> GrmError {
    GrmError::Backend(err.to_string())
}

pub(crate) fn to_object(value: Value) -> Result<JsonObject, McpError> {
    match value {
        Value::Object(object) => Ok(object),
        other => Err(McpError::internal_error(
            "tool result was not a JSON object",
            Some(json!({ "result": other })),
        )),
    }
}

fn value_to_raw(value: Value) -> GrmResult<String> {
    match value {
        Value::String(value) => Ok(value),
        Value::Bool(value) => Ok(value.to_string()),
        Value::Number(value) => Ok(value.to_string()),
        Value::Object(ref object) if object.contains_key("$grm_type") => {
            grm_rs::typed_value_payload(&Value::Object(object.clone()))
                .map(str::to_string)
                .ok_or_else(|| {
                    GrmError::Constraint(
                        "typed primitive objects must have '$grm_type' and string 'value' fields"
                            .into(),
                    )
                })
        }
        Value::Null => Err(GrmError::Constraint(
            "null is not a supported graph value; omit the field instead".into(),
        )),
        Value::Array(_) | Value::Object(_) => Err(GrmError::Constraint(
            "graph values must be primitive values or canonical typed primitive objects".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_values_to_runtime_strings() {
        let raw = value_map_to_raw(BTreeMap::from([
            ("name".to_string(), json!("Alice")),
            ("age".to_string(), json!(42)),
            ("published".to_string(), json!(true)),
        ]))
        .unwrap();

        assert_eq!(raw["name"], "Alice");
        assert_eq!(raw["age"], "42");
        assert_eq!(raw["published"], "true");
    }
}
