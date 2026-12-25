//! How the text of a CLI command is read into ids, bindings and schema requests.
//!
//! The local session and the service-mode CLI both read commands through this
//! module, so the same text is accepted or rejected with the same message in
//! either mode.

use std::collections::BTreeMap;

use super::catalog::{RuntimeField, RuntimeValueType};
use super::ops::{DefineEdgeRequest, DefineNodeRequest, FieldSpec, FieldValueType};
use super::parser::QueryTerm;
use crate::{GrmError, Result};

/// Reads one `name:type:required|optional` field spec.
pub fn parse_field_spec(field_spec: &str) -> Result<RuntimeField> {
    let segments: Vec<&str> = field_spec.split(':').collect();
    if segments.len() != 3 {
        return Err(GrmError::Constraint(format!(
            "invalid field spec '{field_spec}'; expected name:type:required|optional"
        )));
    }

    let value_type = RuntimeValueType::parse_keyword(segments[1]).ok_or_else(|| {
        GrmError::Constraint(format!(
            "invalid field type '{}' in '{}'; expected string, int, float, bool, bytes, \
             decimal, date, datetime, duration, or uuid",
            segments[1], field_spec
        ))
    })?;

    let required = match segments[2] {
        "required" => true,
        "optional" => false,
        _ => {
            return Err(GrmError::Constraint(format!(
                "invalid field requirement '{}' in '{}'",
                segments[2], field_spec
            )));
        }
    };

    Ok(RuntimeField {
        name: segments[0].to_string(),
        value_type,
        required,
    })
}

/// Reads the arguments of `model.define <Name> <id_field> [field specs ...]`.
pub fn parse_model_define_args<S: AsRef<str>>(args: &[S]) -> Result<DefineNodeRequest> {
    if args.len() < 2 {
        return Err(GrmError::Constraint(
            "usage: model.define <Name> <id_field> [field:type:required|optional ...]".into(),
        ));
    }
    Ok(DefineNodeRequest {
        name: args[0].as_ref().to_string(),
        id_field: args[1].as_ref().to_string(),
        fields: parse_field_specs(&args[2..])?,
    })
}

/// Reads the arguments of
/// `link.define <Name> <from_model> <to_model> <id_field> [field specs ...]`.
pub fn parse_link_define_args<S: AsRef<str>>(args: &[S]) -> Result<DefineEdgeRequest> {
    if args.len() < 4 {
        return Err(GrmError::Constraint(
            "usage: link.define <Name> <from_model> <to_model> <id_field> [field:type:required|optional ...]".into(),
        ));
    }
    Ok(DefineEdgeRequest {
        name: args[0].as_ref().to_string(),
        from_model: args[1].as_ref().to_string(),
        to_model: args[2].as_ref().to_string(),
        id_field: args[3].as_ref().to_string(),
        fields: parse_field_specs(&args[4..])?,
    })
}

fn parse_field_specs<S: AsRef<str>>(specs: &[S]) -> Result<Vec<FieldSpec>> {
    specs
        .iter()
        .map(|spec| parse_field_spec(spec.as_ref()).map(field_spec_from_runtime))
        .collect()
}

pub(crate) fn field_spec_from_runtime(field: RuntimeField) -> FieldSpec {
    FieldSpec {
        name: field.name,
        value_type: match field.value_type {
            RuntimeValueType::String => FieldValueType::String,
            RuntimeValueType::Int => FieldValueType::Int,
            RuntimeValueType::Float => FieldValueType::Float,
            RuntimeValueType::Bool => FieldValueType::Bool,
            RuntimeValueType::Bytes => FieldValueType::Bytes,
            RuntimeValueType::Decimal => FieldValueType::Decimal,
            RuntimeValueType::Date => FieldValueType::Date,
            RuntimeValueType::DateTime => FieldValueType::DateTime,
            RuntimeValueType::Duration => FieldValueType::Duration,
            RuntimeValueType::Uuid => FieldValueType::Uuid,
        },
        required: field.required,
    }
}

/// Reads an integer node or edge id. `subject` names what the id is, for example
/// `node id` or `from node`.
pub fn parse_int_id(raw: &str, subject: &str) -> Result<i64> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| GrmError::Constraint(format!("{subject} must be an int id")))
}

/// Rejects a `let <binding> = ...` whose name this session has already bound.
pub fn ensure_binding_available(bindings: &BTreeMap<String, i64>, binding: &str) -> Result<()> {
    if bindings.contains_key(binding) {
        return Err(GrmError::Constraint(format!(
            "binding '{binding}' is already defined"
        )));
    }
    Ok(())
}

/// Resolves the `from=` or `to=` of an `edge.create` to id text: a bound name
/// becomes its id and an integer stays as it is. A name that could be a binding
/// but is not bound is an error; anything else is returned for id parsing to
/// reject.
pub fn resolve_binding_or_id(
    bindings: &BTreeMap<String, i64>,
    raw: &str,
    field: &str,
) -> Result<String> {
    if let Some(id) = bindings.get(raw) {
        return Ok(id.to_string());
    }

    if raw.parse::<i64>().is_ok() {
        return Ok(raw.to_string());
    }

    if is_binding_name_like(raw) {
        return Err(GrmError::Constraint(format!(
            "unknown binding '{raw}' for edge.create {field}"
        )));
    }

    Ok(raw.to_string())
}

/// The id text of a node or edge id given where a command takes `<id|binding>`:
/// `node.update`, `node.delete`, `edge.update`, `edge.delete`, and the `from=` and
/// `to=` of `edge.find`. A bound name becomes its id; any other text is returned
/// as it is for id parsing to accept or reject, so a name that is not bound is
/// reported as a bad id, as it was before bindings were accepted there.
pub fn binding_id_or_text(bindings: &BTreeMap<String, i64>, raw: &str) -> String {
    match bindings.get(raw) {
        Some(id) => id.to_string(),
        None => raw.to_string(),
    }
}

/// Replaces a bound name in the `from=` or `to=` of an `edge.find` with its id.
pub fn resolve_endpoint_filter_bindings(bindings: &BTreeMap<String, i64>, terms: &mut [QueryTerm]) {
    for term in terms {
        if matches!(term.key.as_str(), "from" | "to") {
            term.value = binding_id_or_text(bindings, &term.value);
        }
    }
}

fn is_binding_name_like(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };

    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// The error for a command that names a node model the schema does not define.
pub fn unknown_model_error(name: &str) -> GrmError {
    GrmError::Constraint(format!("unknown model '{name}'"))
}

/// The error for a command that names a link the schema does not define.
pub fn unknown_link_error(name: &str) -> GrmError {
    GrmError::Constraint(format!("unknown link '{name}'"))
}

/// Rejects `format=` on `session.explain` and `session.profile`, whose output is
/// always text.
pub fn reject_introspection_format_terms(terms: &[QueryTerm]) -> Result<()> {
    if terms.iter().any(|term| term.key == "format") {
        return Err(GrmError::Constraint(
            "format= is not supported with session.explain or session.profile; introspection output is always text"
                .into(),
        ));
    }
    Ok(())
}
