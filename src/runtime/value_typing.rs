//! Value typing: how the text given for a field becomes the typed value its
//! schema declares.
//!
//! Every surface that holds a value as text and a schema to type it against
//! does so here: the local session for the filters and assignments of a
//! command, and the service-mode CLI before it sends a request, since the
//! service accepts typed values only. The same text is therefore accepted, or
//! rejected with the same message, wherever it is typed.
//!
//! Typing does not depend on the filter operator: `age>=30` and `age~30` both
//! type `30` as the declared type of `age`. Whether an operator suits a field
//! is for the engine that evaluates the filter to say.

use serde_json::Value;

use super::catalog::{RuntimeField, RuntimeNodeModel, RuntimeRelModel};
use super::ops::{PredicateOp, PropertyPredicate};
use super::value::validate_value_for_kind;
use crate::{GrmError, Result};

/// The declared fields of one node model or link, with the name they are
/// reported under when a value does not fit.
#[derive(Debug, Clone, Copy)]
pub struct FieldOwner<'a> {
    kind: &'static str,
    name: &'a str,
    fields: &'a [RuntimeField],
}

impl<'a> FieldOwner<'a> {
    /// The fields of a node model.
    pub fn model(model: &'a RuntimeNodeModel) -> Self {
        Self {
            kind: "model",
            name: &model.name,
            fields: &model.fields,
        }
    }

    /// The fields of a link.
    pub fn link(link: &'a RuntimeRelModel) -> Self {
        Self {
            kind: "link",
            name: &link.name,
            fields: &link.fields,
        }
    }

    /// The declared field of this name. The id, and the endpoints of a link,
    /// are not declared fields.
    pub fn field(&self, name: &str) -> Option<&'a RuntimeField> {
        self.fields.iter().find(|field| field.name == name)
    }

    /// Types the text assigned to a field by a create or an update.
    pub fn type_assignment_text(&self, field: &str, raw: &str) -> Result<Value> {
        self.type_text(field, "field", raw)
    }

    /// Types the text a filter compares a field with.
    pub fn type_filter_text(&self, field: &str, raw: &str) -> Result<Value> {
        self.type_text(field, "predicate field", raw)
    }

    /// Checks a filter value that arrived already typed. It must be exactly a
    /// value of the field's declared type; nothing is converted.
    pub fn check_filter_value(&self, field: &str, value: &Value) -> Result<Value> {
        let declared = self.declared(field)?;
        if validate_value_for_kind(declared.value_type.into(), value) {
            return Ok(value.clone());
        }
        Err(GrmError::Constraint(format!(
            "predicate field '{field}' for {} '{}' must be {}",
            self.kind,
            self.name,
            declared.value_type.keyword()
        )))
    }

    /// Types every filter value in a request that is still the text the user
    /// gave, for a client of the service. A filter on a name that is not a
    /// declared field is left as it is, for the service to judge.
    pub fn type_text_filters(&self, predicates: &mut [PropertyPredicate]) -> Result<()> {
        for predicate in predicates {
            let Value::String(raw) = &predicate.value else {
                continue;
            };
            if self.field(&predicate.field).is_none() {
                continue;
            }
            predicate.value = self.type_filter_text(&predicate.field, raw)?;
        }
        Ok(())
    }

    fn declared(&self, field: &str) -> Result<&'a RuntimeField> {
        self.field(field).ok_or_else(|| {
            GrmError::Constraint(format!(
                "unknown field '{field}' for {} '{}'",
                self.kind, self.name
            ))
        })
    }

    /// Parses `raw` with the declared type of `field`. Text that does not
    /// parse is rejected with the field, its owner, the expected type and the
    /// reason. `role` is `field` for a written value and `predicate field` for
    /// a filter.
    fn type_text(&self, field: &str, role: &str, raw: &str) -> Result<Value> {
        let declared = self.declared(field)?;
        declared.value_type.parse_value(raw).map_err(|error| {
            let detail = match error {
                GrmError::Constraint(detail) => detail,
                other => other.to_string(),
            };
            GrmError::Constraint(format!(
                "{role} '{field}' for {} '{}' must be {}: {detail}, got '{raw}'",
                self.kind,
                self.name,
                declared.value_type.keyword(),
            ))
        })
    }
}

/// Splits a filter key into its field and operator: `age>=` is `age` with
/// `>=`, and a key with no operator suffix is an equality filter. A key that
/// is only an operator is read as a field of that name.
pub fn split_filter_key(raw_key: &str) -> (&str, PredicateOp) {
    for (suffix, op) in [
        ("!", PredicateOp::Ne),
        (">=", PredicateOp::Ge),
        ("<=", PredicateOp::Le),
        (">", PredicateOp::Gt),
        ("<", PredicateOp::Lt),
        ("~", PredicateOp::Contains),
    ] {
        if let Some(field) = raw_key.strip_suffix(suffix) {
            if field.is_empty() {
                break;
            }
            return (field, op);
        }
    }

    (raw_key, PredicateOp::Eq)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::BackendIdType;
    use crate::runtime::catalog::RuntimeValueType;

    /// What typing a text is expected to give: the typed value, or the reason
    /// it is refused (the part of the message after the declared type).
    enum Typed {
        Value(Value),
        Refused(&'static str),
    }
    use Typed::{Refused, Value as Is};

    const KINDS: [(&str, RuntimeValueType); 10] = [
        ("s", RuntimeValueType::String),
        ("i", RuntimeValueType::Int),
        ("f", RuntimeValueType::Float),
        ("b", RuntimeValueType::Bool),
        ("by", RuntimeValueType::Bytes),
        ("dec", RuntimeValueType::Decimal),
        ("d", RuntimeValueType::Date),
        ("dt", RuntimeValueType::DateTime),
        ("dur", RuntimeValueType::Duration),
        ("u", RuntimeValueType::Uuid),
    ];

    /// Every operator suffix a filter key can carry, with the operator it means.
    const OPERATORS: [(&str, PredicateOp); 7] = [
        ("", PredicateOp::Eq),
        ("!", PredicateOp::Ne),
        (">", PredicateOp::Gt),
        (">=", PredicateOp::Ge),
        ("<", PredicateOp::Lt),
        ("<=", PredicateOp::Le),
        ("~", PredicateOp::Contains),
    ];

    const INT: &str = "expected int value";
    const FLOAT: &str = "expected finite float value";
    const BOOL: &str = "expected bool value (true/false)";
    const BYTES: &str = "expected canonical base64 bytes value";
    const DECIMAL: &str = "expected canonical finite decimal value";
    const DATE: &str = "expected canonical date value YYYY-MM-DD";
    const DATETIME: &str = "expected RFC3339 datetime with explicit offset";
    const DURATION: &str = "expected canonical duration value like PT0S or -PT1.5S";
    const UUID: &str = "expected canonical uuid value";

    fn fields() -> Vec<RuntimeField> {
        KINDS
            .iter()
            .map(|(name, value_type)| RuntimeField {
                name: (*name).to_string(),
                value_type: *value_type,
                required: false,
            })
            .collect()
    }

    fn thing() -> RuntimeNodeModel {
        RuntimeNodeModel::new("Thing", "thing_id", BackendIdType::Int64, fields()).unwrap()
    }

    fn joins() -> RuntimeRelModel {
        RuntimeRelModel::new(
            "Joins",
            "Thing",
            "Thing",
            "join_id",
            BackendIdType::Int64,
            fields(),
        )
        .unwrap()
    }

    fn tagged(kind: &str, value: &str) -> Value {
        json!({ "$grm_type": kind, "value": value })
    }

    /// (field, text, expected) for every value kind a schema can declare.
    fn table() -> Vec<(&'static str, &'static str, Typed)> {
        vec![
            // string: kept exactly as given.
            ("s", "hello", Is(json!("hello"))),
            ("s", "", Is(json!(""))),
            ("s", " padded ", Is(json!(" padded "))),
            ("s", "42", Is(json!("42"))),
            ("s", "true", Is(json!("true"))),
            // int
            ("i", "42", Is(json!(42))),
            ("i", "-7", Is(json!(-7))),
            ("i", "+5", Is(json!(5))),
            ("i", " 42 ", Is(json!(42))),
            ("i", "9223372036854775807", Is(json!(i64::MAX))),
            ("i", "9223372036854775808", Refused(INT)),
            ("i", "4.5", Refused(INT)),
            ("i", "abc", Refused(INT)),
            ("i", "", Refused(INT)),
            // float
            ("f", "1.5", Is(json!(1.5))),
            ("f", "2", Is(json!(2.0))),
            ("f", "1e3", Is(json!(1000.0))),
            ("f", " -0.25 ", Is(json!(-0.25))),
            ("f", "NaN", Refused(FLOAT)),
            ("f", "inf", Refused(FLOAT)),
            ("f", "abc", Refused(FLOAT)),
            // bool
            ("b", "true", Is(json!(true))),
            ("b", "false", Is(json!(false))),
            ("b", "TRUE", Is(json!(true))),
            ("b", " false ", Is(json!(false))),
            ("b", "yes", Refused(BOOL)),
            ("b", "1", Refused(BOOL)),
            // bytes: canonical base64 only.
            ("by", "AQ==", Is(tagged("bytes", "AQ=="))),
            ("by", "", Is(tagged("bytes", ""))),
            ("by", " +w== ", Is(tagged("bytes", "+w=="))),
            ("by", "AQ", Refused(BYTES)),
            ("by", "AR==", Refused(BYTES)),
            ("by", "!!", Refused(BYTES)),
            // decimal: canonical digits only.
            ("dec", "12.5", Is(tagged("decimal", "12.5"))),
            ("dec", "-0.001", Is(tagged("decimal", "-0.001"))),
            ("dec", "10", Is(tagged("decimal", "10"))),
            ("dec", "12.50", Refused(DECIMAL)),
            ("dec", "+1", Refused(DECIMAL)),
            ("dec", "1e3", Refused(DECIMAL)),
            ("dec", "-0", Refused(DECIMAL)),
            ("dec", "007", Refused(DECIMAL)),
            ("dec", ".5", Refused(DECIMAL)),
            // date
            ("d", "2024-06-01", Is(tagged("date", "2024-06-01"))),
            ("d", " 2024-06-01 ", Is(tagged("date", "2024-06-01"))),
            ("d", "2024-6-1", Refused(DATE)),
            ("d", "2024-13-01", Refused(DATE)),
            ("d", "2024-06-01T00:00:00Z", Refused(DATE)),
            // datetime: an offset is required, and text is normalised to UTC.
            (
                "dt",
                "2024-06-01T02:04:05Z",
                Is(tagged("datetime", "2024-06-01T02:04:05Z")),
            ),
            (
                "dt",
                "2024-06-01T04:04:05+02:00",
                Is(tagged("datetime", "2024-06-01T02:04:05Z")),
            ),
            (
                "dt",
                "2024-06-01T02:04:05.120Z",
                Is(tagged("datetime", "2024-06-01T02:04:05.12Z")),
            ),
            ("dt", "2024-06-01T02:04:05", Refused(DATETIME)),
            ("dt", "2024-06-01", Refused(DATETIME)),
            // duration
            ("dur", "PT0S", Is(tagged("duration", "PT0S"))),
            ("dur", "-PT1.5S", Is(tagged("duration", "-PT1.5S"))),
            ("dur", "PT1.50S", Refused(DURATION)),
            ("dur", "-PT0S", Refused(DURATION)),
            ("dur", "P1D", Refused(DURATION)),
            ("dur", "", Refused(DURATION)),
            // uuid: lower-case hyphenated only.
            (
                "u",
                "123e4567-e89b-12d3-a456-426614174000",
                Is(tagged("uuid", "123e4567-e89b-12d3-a456-426614174000")),
            ),
            ("u", "123E4567-E89B-12D3-A456-426614174000", Refused(UUID)),
            ("u", "123e4567e89b12d3a456426614174000", Refused(UUID)),
            ("u", "not-a-uuid", Refused(UUID)),
        ]
    }

    fn keyword(field: &str) -> &'static str {
        KINDS
            .iter()
            .find(|(name, _)| *name == field)
            .map(|(_, value_type)| value_type.keyword())
            .unwrap()
    }

    fn message(result: Result<Value>) -> String {
        match result {
            Err(GrmError::Constraint(message)) => message,
            other => panic!("expected a constraint error, got {other:?}"),
        }
    }

    #[test]
    fn the_table_covers_every_value_kind_with_a_value_and_a_refusal() {
        let table = table();
        for (field, value_type) in KINDS {
            assert!(
                table
                    .iter()
                    .any(|(name, _, expected)| *name == field && matches!(expected, Is(_))),
                "no accepted text for {field}"
            );
            // Any text is a string, so a string field has nothing to refuse.
            if value_type != RuntimeValueType::String {
                assert!(
                    table
                        .iter()
                        .any(|(name, _, expected)| *name == field && matches!(expected, Refused(_))),
                    "no refused text for {field}"
                );
            }
        }
    }

    #[test]
    fn filter_text_is_typed_by_the_declared_field_type_under_every_operator() {
        let model = thing();
        let link = joins();
        for (owner, kind, name) in [
            (FieldOwner::model(&model), "model", "Thing"),
            (FieldOwner::link(&link), "link", "Joins"),
        ] {
            for (field, raw, expected) in table() {
                for (suffix, expected_op) in OPERATORS {
                    let key = format!("{field}{suffix}");
                    let (split_field, op) = split_filter_key(&key);
                    assert_eq!((split_field, op), (field, expected_op), "{key}");
                    let typed = owner.type_filter_text(split_field, raw);
                    match &expected {
                        Is(value) => assert_eq!(&typed.unwrap(), value, "{key} '{raw}'"),
                        Refused(reason) => assert_eq!(
                            message(typed),
                            format!(
                                "predicate field '{field}' for {kind} '{name}' must be {}: \
                                 {reason}, got '{raw}'",
                                keyword(field)
                            ),
                            "{key} '{raw}'"
                        ),
                    }
                }
            }
        }
    }

    #[test]
    fn assignment_text_is_typed_the_same_way_and_reported_as_a_field() {
        let model = thing();
        let link = joins();
        for (owner, kind, name) in [
            (FieldOwner::model(&model), "model", "Thing"),
            (FieldOwner::link(&link), "link", "Joins"),
        ] {
            for (field, raw, expected) in table() {
                let typed = owner.type_assignment_text(field, raw);
                match expected {
                    Is(value) => assert_eq!(typed.unwrap(), value, "{field} '{raw}'"),
                    Refused(reason) => assert_eq!(
                        message(typed),
                        format!(
                            "field '{field}' for {kind} '{name}' must be {}: {reason}, got '{raw}'",
                            keyword(field)
                        ),
                        "{field} '{raw}'"
                    ),
                }
            }
        }
    }

    #[test]
    fn a_name_that_is_not_a_declared_field_is_refused() {
        let model = thing();
        let link = joins();
        let model_fields = FieldOwner::model(&model);
        let link_fields = FieldOwner::link(&link);
        // The id, and the endpoints of a link, are not declared fields.
        for field in ["nope", "id", "thing_id"] {
            let expected = format!("unknown field '{field}' for model 'Thing'");
            assert_eq!(message(model_fields.type_filter_text(field, "1")), expected);
            assert_eq!(
                message(model_fields.type_assignment_text(field, "1")),
                expected
            );
            assert_eq!(
                message(model_fields.check_filter_value(field, &json!(1))),
                expected
            );
        }
        for field in ["nope", "id", "join_id", "from", "to"] {
            assert_eq!(
                message(link_fields.type_filter_text(field, "1")),
                format!("unknown field '{field}' for link 'Joins'")
            );
        }
    }

    #[test]
    fn a_typed_filter_value_must_already_be_of_the_declared_type() {
        let model = thing();
        let owner = FieldOwner::model(&model);
        // Every value text types to is accepted back unchanged.
        for (field, raw, expected) in table() {
            if let Is(value) = expected {
                assert_eq!(
                    owner.check_filter_value(field, &value).unwrap(),
                    value,
                    "{field} '{raw}'"
                );
            }
        }
        // Nothing is converted: text for a typed field, a number of the other
        // kind, a value tagged as another type, and a spelling that is not
        // canonical are all refused. A datetime with an offset is the case
        // where text is accepted (and normalised) but a typed value is not.
        for (field, value) in [
            ("i", json!("42")),
            ("i", json!(4.5)),
            ("f", json!(2)),
            ("b", json!("true")),
            ("s", json!(42)),
            ("d", json!("2024-06-01")),
            ("d", tagged("datetime", "2024-06-01T02:04:05Z")),
            ("dt", tagged("datetime", "2024-06-01T04:04:05+02:00")),
            ("dec", tagged("decimal", "12.50")),
            ("u", tagged("uuid", "123E4567-E89B-12D3-A456-426614174000")),
            ("by", tagged("bytes", "AQ")),
            ("dur", tagged("duration", "PT1.50S")),
            ("s", Value::Null),
        ] {
            assert_eq!(
                message(owner.check_filter_value(field, &value)),
                format!(
                    "predicate field '{field}' for model 'Thing' must be {}",
                    keyword(field)
                ),
                "{field} {value}"
            );
        }
    }

    #[test]
    fn request_filters_held_as_text_are_typed_and_the_rest_are_left_alone() {
        let model = thing();
        let predicate = |field: &str, op, value: Value| PropertyPredicate {
            field: field.to_string(),
            op,
            value,
        };
        let mut predicates = vec![
            predicate("i", PredicateOp::Ge, json!("30")),
            predicate("dt", PredicateOp::Lt, json!("2024-06-01T04:04:05+02:00")),
            predicate("s", PredicateOp::Contains, json!("30")),
            // Already typed, even wrongly: not this function's to judge.
            predicate("i", PredicateOp::Eq, json!(7)),
            predicate("b", PredicateOp::Eq, json!(7)),
            // Not declared fields: left for the service to judge.
            predicate("nope", PredicateOp::Eq, json!("30")),
            predicate("thing_id", PredicateOp::Eq, json!("30")),
        ];
        FieldOwner::model(&model)
            .type_text_filters(&mut predicates)
            .unwrap();
        let typed: Vec<_> = predicates
            .iter()
            .map(|predicate| (predicate.field.as_str(), predicate.op, &predicate.value))
            .collect();
        assert_eq!(
            typed,
            vec![
                ("i", PredicateOp::Ge, &json!(30)),
                (
                    "dt",
                    PredicateOp::Lt,
                    &tagged("datetime", "2024-06-01T02:04:05Z")
                ),
                ("s", PredicateOp::Contains, &json!("30")),
                ("i", PredicateOp::Eq, &json!(7)),
                ("b", PredicateOp::Eq, &json!(7)),
                ("nope", PredicateOp::Eq, &json!("30")),
                ("thing_id", PredicateOp::Eq, &json!("30")),
            ]
        );

        let mut bad = vec![predicate("i", PredicateOp::Gt, json!("abc"))];
        assert_eq!(
            FieldOwner::model(&model)
                .type_text_filters(&mut bad)
                .unwrap_err()
                .to_string(),
            GrmError::Constraint(
                "predicate field 'i' for model 'Thing' must be int: expected int value, got 'abc'"
                    .into()
            )
            .to_string()
        );
    }

    #[test]
    fn a_filter_key_splits_into_its_field_and_operator() {
        for (key, field, op) in [
            ("age", "age", PredicateOp::Eq),
            ("age!", "age", PredicateOp::Ne),
            ("age>", "age", PredicateOp::Gt),
            ("age>=", "age", PredicateOp::Ge),
            ("age<", "age", PredicateOp::Lt),
            ("age<=", "age", PredicateOp::Le),
            ("age~", "age", PredicateOp::Contains),
            // Only the last suffix is an operator.
            ("age>!", "age>", PredicateOp::Ne),
            ("age!>=", "age!", PredicateOp::Ge),
            ("age=", "age=", PredicateOp::Eq),
            // A key that is only an operator is a field of that name.
            ("", "", PredicateOp::Eq),
            ("!", "!", PredicateOp::Eq),
            (">=", ">=", PredicateOp::Eq),
            ("<=", "<=", PredicateOp::Eq),
            (">", ">", PredicateOp::Eq),
            ("<", "<", PredicateOp::Eq),
            ("~", "~", PredicateOp::Eq),
        ] {
            assert_eq!(split_filter_key(key), (field, op), "{key}");
        }
    }
}
