//! Value typing: how the text given for a field becomes the typed value its
//! schema declares.
//!
//! Every surface that holds a value as text and a schema to type it against
//! does so here: the local session for the filters and assignments of a
//! command, and every client of the service that takes command text (the
//! service-mode CLI, the MCP server and the Flight Deck gateway) before it
//! sends a request, since the service accepts typed values only. The same text is therefore accepted, or
//! rejected with the same message, wherever it is typed.
//!
//! The structured surfaces (the MCP find tools and the Python bindings) use
//! the same rule for a filter value given as a plain string: it is the text
//! of the value, typed here from the field's declared type, so `"2026-10-08"`
//! finds a `date` and `"42"` stays a string for a `string` field. A value they
//! give already typed (a number, a boolean, a tagged value) is not text and
//! is left for the strict check.
//!
//! Typing does not depend on the filter operator: `age>=30` and `age~30` both
//! type `30` as the declared type of `age`. Whether an operator suits a field
//! is for the engine that evaluates the filter to say.

use serde_json::Value;

use super::catalog::{RuntimeField, RuntimeNodeModel, RuntimeRelModel, SessionModelCatalog};
use super::command_input::parse_int_id;
use super::ops::{
    EdgeFindRequest, NodeFindRequest, PredicateOp, PropertyPredicate, RuntimeSchemaListResponse,
    TraversalDirection, TraversalReturn,
};
use super::select::SelectRequest;
use super::value::{validate_value_for_kind, value_kind_requirement};
use crate::{GrmError, Result};

/// The declared fields of one node model or link, with the name they are
/// reported under when a value does not fit.
#[derive(Debug, Clone, Copy)]
pub struct FieldOwner<'a> {
    kind: &'static str,
    name: &'a str,
    id_field: &'a str,
    fields: &'a [RuntimeField],
}

impl<'a> FieldOwner<'a> {
    /// The fields of a node model.
    pub fn model(model: &'a RuntimeNodeModel) -> Self {
        Self {
            kind: "model",
            name: &model.name,
            id_field: &model.id_field_name,
            fields: &model.fields,
        }
    }

    /// The fields of a link.
    pub fn link(link: &'a RuntimeRelModel) -> Self {
        Self {
            kind: "link",
            name: &link.name,
            id_field: &link.id_field_name,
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
    /// value of the field's declared type; nothing is converted. A tagged
    /// value that is refused is told why.
    pub fn check_filter_value(&self, field: &str, value: &Value) -> Result<Value> {
        let declared = self.declared(field)?;
        if validate_value_for_kind(declared.value_type.into(), value) {
            return Ok(value.clone());
        }
        Err(GrmError::Constraint(format!(
            "predicate field '{field}' for {} '{}' {}",
            self.kind,
            self.name,
            value_kind_requirement(declared.value_type.into(), value)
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

    /// Types the text filters of one owner for a find that is sent on to be
    /// judged, so that the mistake reported is the one the engine would
    /// report first. The engine checks filters in the order they are given:
    /// once one names a field that is not declared, that is its error, and a
    /// value after it that does not fit is left as text rather than reported
    /// here. `deferred` carries that across the owners of one find. A filter
    /// on the id field is not a declared field and is not a mistake.
    fn type_text_filters_in_order(
        &self,
        predicates: &mut [PropertyPredicate],
        deferred: &mut bool,
    ) -> Result<()> {
        for predicate in predicates {
            let Value::String(raw) = &predicate.value else {
                continue;
            };
            if self.field(&predicate.field).is_none() {
                *deferred |= predicate.field != self.id_field;
                continue;
            }
            match self.type_filter_text(&predicate.field, raw) {
                Ok(value) => predicate.value = value,
                Err(_) if *deferred => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Whether a filter on the id field is one the engine refuses, which it
    /// does before it looks at any value: an operator other than `=`, or
    /// text that is not an integer id.
    fn has_refused_id_filter(&self, predicates: &[PropertyPredicate]) -> bool {
        predicates.iter().any(|predicate| {
            predicate.field == self.id_field
                && (predicate.op != PredicateOp::Eq
                    || matches!(&predicate.value, Value::String(raw) if parse_int_id(raw, "id").is_err()))
        })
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

/// Where the models and links a find names are looked up: the schema a
/// service lists, or the catalog of a local session.
pub trait SchemaModels {
    /// The node model of this name.
    fn node_model(&self, name: &str) -> Option<&RuntimeNodeModel>;
    /// The link of this name.
    fn link(&self, name: &str) -> Option<&RuntimeRelModel>;
    /// Every link.
    fn links(&self) -> impl Iterator<Item = &RuntimeRelModel>;
}

impl SchemaModels for RuntimeSchemaListResponse {
    fn node_model(&self, name: &str) -> Option<&RuntimeNodeModel> {
        self.node_models.iter().find(|model| model.name == name)
    }

    fn link(&self, name: &str) -> Option<&RuntimeRelModel> {
        self.edge_models.iter().find(|model| model.name == name)
    }

    fn links(&self) -> impl Iterator<Item = &RuntimeRelModel> {
        self.edge_models.iter()
    }
}

impl SchemaModels for SessionModelCatalog {
    fn node_model(&self, name: &str) -> Option<&RuntimeNodeModel> {
        self.get_node_model(name)
    }

    fn link(&self, name: &str) -> Option<&RuntimeRelModel> {
        self.get_rel_model(name)
    }

    fn links(&self) -> impl Iterator<Item = &RuntimeRelModel> {
        self.list_rel_models().into_iter()
    }
}

fn holds_text(predicates: &[PropertyPredicate]) -> bool {
    predicates
        .iter()
        .any(|predicate| predicate.value.is_string())
}

/// The models a `node.find` names, as a schema defines them: its root model
/// and, when it traverses and every step's end model is known, the last step's
/// end model and link.
#[derive(Debug, Clone, Copy)]
pub struct NodeFindModels<'a> {
    pub root: &'a RuntimeNodeModel,
    pub end: Option<&'a RuntimeNodeModel>,
    pub last_link: Option<&'a RuntimeRelModel>,
}

impl<'a> NodeFindModels<'a> {
    /// `None` when the schema does not define the root model.
    pub fn resolve(request: &NodeFindRequest, schema: &'a impl SchemaModels) -> Option<Self> {
        let node_model = |name: &str| schema.node_model(name);
        let root = node_model(&request.model)?;
        let mut models = NodeFindModels {
            root,
            end: None,
            last_link: None,
        };
        let mut current = root;
        let mut last_link = None;
        for step in &request.traversals {
            let Some(end) = node_model(&step.end_model) else {
                return Some(models);
            };
            last_link = match &step.edge_model {
                Some(name) => schema.link(name),
                None => sole_link_between(schema, &current.name, &end.name, step.direction),
            };
            current = end;
        }
        if !request.traversals.is_empty() {
            models.end = Some(current);
            models.last_link = last_link;
        }
        Some(models)
    }
}

/// The link a `via=<dir>:*:<End>` step resolves to: the only link joining the two
/// models in that direction. Anything else is left for the service to report.
fn sole_link_between<'a>(
    schema: &'a impl SchemaModels,
    start: &str,
    end: &str,
    direction: TraversalDirection,
) -> Option<&'a RuntimeRelModel> {
    let mut links = schema
        .links()
        .filter(|link| link_joins(link, start, end, direction));
    let link = links.next()?;
    links.next().is_none().then_some(link)
}

/// Whether `link` joins a `start` node to an `end` node in `direction`.
fn link_joins(
    link: &RuntimeRelModel,
    start: &str,
    end: &str,
    direction: TraversalDirection,
) -> bool {
    let forward = link.from_model == start && link.to_model == end;
    let backward = link.to_model == start && link.from_model == end;
    match direction {
        TraversalDirection::Out => forward,
        TraversalDirection::In => backward,
        TraversalDirection::Both => forward || backward,
    }
}

impl NodeFindRequest {
    /// Whether any filter value is still text, so that there is something for
    /// [`NodeFindRequest::type_text_filters`] to type.
    pub fn has_text_filters(&self) -> bool {
        holds_text(&self.predicates)
            || holds_text(&self.end_predicates)
            || holds_text(&self.edge_predicates)
    }

    /// Types the filter values of a `node.find` that are still the text the
    /// user gave, from the declared field types, for a client of the service:
    /// the service accepts typed values only. Root filters use the root model,
    /// `end.` filters the last traversal step's end model, and `edge.`/`rel.`
    /// filters its link.
    ///
    /// Models, links and fields the schema does not know are left as text so
    /// the service reports them.
    ///
    /// A value that does not fit its field is an error here only when it is
    /// the first mistake the engine would report. The engine refuses a
    /// traversal filter without a traversal, and an id filter with an
    /// operator other than `=` or an id that is not one, before it looks at
    /// any value; and it checks
    /// the root filters, then the `end.` filters, then the `edge.` filters,
    /// each in the order given, so a filter on an unknown field is reported
    /// before a bad value that follows it. In those cases the value is left
    /// as text and the request is sent on, so the same command gets the same
    /// error from a local session and from a service.
    pub fn type_text_filters(&mut self, schema: &impl SchemaModels) -> Result<()> {
        let Some(models) = NodeFindModels::resolve(self, schema) else {
            return Ok(());
        };
        let root = FieldOwner::model(models.root);
        let traversal_parts_without_traversal = self.traversals.is_empty()
            && (!self.end_predicates.is_empty()
                || !self.edge_predicates.is_empty()
                || self
                    .return_mode
                    .is_some_and(|mode| mode != TraversalReturn::End));
        if traversal_parts_without_traversal || root.has_refused_id_filter(&self.predicates) {
            return Ok(());
        }
        let mut deferred = false;
        root.type_text_filters_in_order(&mut self.predicates, &mut deferred)?;
        let Some(end) = models.end else {
            return Ok(());
        };
        FieldOwner::model(end)
            .type_text_filters_in_order(&mut self.end_predicates, &mut deferred)?;
        if let Some(link) = models.last_link {
            FieldOwner::link(link)
                .type_text_filters_in_order(&mut self.edge_predicates, &mut deferred)?;
        }
        Ok(())
    }
}

impl EdgeFindRequest {
    /// Whether any filter value is still text; see
    /// [`NodeFindRequest::has_text_filters`].
    pub fn has_text_filters(&self) -> bool {
        holds_text(&self.predicates)
    }

    /// Types the filter values of an `edge.find` that are still the text the
    /// user gave; see [`NodeFindRequest::type_text_filters`].
    pub fn type_text_filters(&mut self, schema: &impl SchemaModels) -> Result<()> {
        if let Some(link) = schema.link(&self.model) {
            let link = FieldOwner::link(link);
            if link.has_refused_id_filter(&self.predicates) {
                return Ok(());
            }
            link.type_text_filters_in_order(&mut self.predicates, &mut false)?;
        }
        Ok(())
    }
}

impl FieldOwner<'_> {
    /// Types the text filters of one position of a select, in the order the
    /// engine checks them. `false` means the engine will refuse a filter
    /// here (a field that is not declared, or a typed value that does not
    /// fit), so nothing after it is typed and the engine reports it.
    fn type_select_filters(
        &self,
        predicates: &mut [PropertyPredicate],
        is_root: bool,
    ) -> Result<bool> {
        for predicate in predicates {
            // The root's id may be given as a filter; it is not a declared
            // field and its text is read as an id by the engine.
            if is_root && (predicate.field == "id" || predicate.field == self.id_field) {
                continue;
            }
            if self.field(&predicate.field).is_none() {
                return Ok(false);
            }
            match &predicate.value {
                Value::String(raw) => {
                    predicate.value = self.type_filter_text(&predicate.field, raw)?;
                }
                typed => {
                    if self.check_filter_value(&predicate.field, typed).is_err() {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }
}

impl SelectRequest {
    /// Whether any filter value is still text, so that there is something for
    /// [`SelectRequest::type_text_filters`] to type.
    pub fn has_text_filters(&self) -> bool {
        holds_text(&self.predicates)
            || self
                .steps
                .iter()
                .any(|step| holds_text(&step.edge_predicates) || holds_text(&step.end_predicates))
    }

    /// Types the filter values of a select that are still text, from the
    /// declared field types. A select accepts typed values only, in a local
    /// session and on the service alike, so every surface that holds a value
    /// as text calls this before the request is run: command text, and the
    /// plain strings the structured surfaces accept for a typed field.
    ///
    /// The root's filters use the root model, and each step's edge and end
    /// filters use that step's link and end model. A value that is not text
    /// is left for the engine's strict check.
    ///
    /// Models, links and fields the schema does not know are left as they
    /// are, and so is everything after the first of them in the order the
    /// engine checks a select (the root, then each step's edge and end), so
    /// that the engine reports that mistake and not a later one.
    pub fn type_text_filters(&mut self, schema: &impl SchemaModels) -> Result<()> {
        let Some(root) = schema.node_model(&self.model) else {
            return Ok(());
        };
        let owner = FieldOwner::model(root);
        if owner.has_refused_id_filter(&self.predicates)
            || self.predicates.iter().any(|predicate| {
                predicate.field == "id"
                    && (predicate.op != PredicateOp::Eq
                        || matches!(&predicate.value, Value::String(raw) if parse_int_id(raw, "id").is_err()))
            })
            || !owner.type_select_filters(&mut self.predicates, true)?
        {
            return Ok(());
        }
        let mut current = root;
        for step in &mut self.steps {
            let Some(end) = schema.node_model(&step.end_model) else {
                return Ok(());
            };
            let link = match &step.edge_model {
                Some(name) => schema
                    .link(name)
                    .filter(|link| link_joins(link, &current.name, &end.name, step.direction)),
                None => sole_link_between(schema, &current.name, &end.name, step.direction),
            };
            let Some(link) = link else {
                return Ok(());
            };
            if !FieldOwner::link(link).type_select_filters(&mut step.edge_predicates, false)?
                || !FieldOwner::model(end).type_select_filters(&mut step.end_predicates, false)?
            {
                return Ok(());
            }
            current = end;
        }
        Ok(())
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
        // A tagged value is told why: it is tagged as another type, it is
        // valid but not canonical (the accepted spelling is shown), or it does
        // not parse.
        for (field, value, reason) in [
            ("i", json!("42"), ""),
            ("i", json!(4.5), ""),
            ("f", json!(2), ""),
            ("b", json!("true"), ""),
            ("s", json!(42), ""),
            ("d", json!("2024-06-01"), ""),
            ("s", Value::Null, ""),
            (
                "d",
                tagged("datetime", "2024-06-01T02:04:05Z"),
                ", got datetime",
            ),
            (
                "s",
                tagged("uuid", "123e4567-e89b-12d3-a456-426614174000"),
                ", got uuid",
            ),
            (
                "dec",
                tagged("decimal", "12.50"),
                ": expected canonical finite decimal value, got '12.50'",
            ),
            (
                "u",
                tagged("uuid", "123E4567-E89B-12D3-A456-426614174000"),
                ": expected canonical uuid value, got '123E4567-E89B-12D3-A456-426614174000'",
            ),
            (
                "by",
                tagged("bytes", "AQ"),
                ": expected canonical base64 bytes value, got 'AQ'",
            ),
            (
                "dur",
                tagged("duration", "PT1.50S"),
                ": expected canonical duration value like PT0S or -PT1.5S, got 'PT1.50S'",
            ),
        ] {
            assert_eq!(
                message(owner.check_filter_value(field, &value)),
                format!(
                    "predicate field '{field}' for model 'Thing' must be {}{reason}",
                    keyword(field)
                ),
                "{field} {value}"
            );
        }
        for (raw, canonical) in [
            ("2024-06-01T04:04:05+02:00", "2024-06-01T02:04:05Z"),
            ("2024-06-01T02:04:05.000Z", "2024-06-01T02:04:05Z"),
            ("2024-06-01T02:04:05.120Z", "2024-06-01T02:04:05.12Z"),
        ] {
            assert_eq!(
                message(owner.check_filter_value("dt", &tagged("datetime", raw))),
                format!(
                    "predicate field 'dt' for model 'Thing' must be a canonical datetime: \
                     got \"{raw}\", expected \"{canonical}\""
                ),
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

    /// A schema with `Thing` and `Other` models: one link `Joins` from
    /// `Thing` to `Thing`, and two links, `Holds` and `Keeps`, from `Thing`
    /// to `Other`.
    fn schema() -> RuntimeSchemaListResponse {
        let other =
            RuntimeNodeModel::new("Other", "other_id", BackendIdType::Int64, fields()).unwrap();
        let link = |name: &str, to: &str| {
            RuntimeRelModel::new(name, "Thing", to, "link_id", BackendIdType::Int64, fields())
                .unwrap()
        };
        RuntimeSchemaListResponse {
            node_models: vec![thing(), other],
            edge_models: vec![joins(), link("Holds", "Other"), link("Keeps", "Other")],
            backend_id_type: BackendIdType::Int64,
        }
    }

    fn node_find(model: &str, terms: &[(&str, &str)]) -> NodeFindRequest {
        NodeFindRequest::from_adapter_query_terms(
            model,
            terms.iter().map(|(key, value)| crate::QueryTerm {
                key: (*key).to_string(),
                value: (*value).to_string(),
            }),
        )
        .unwrap()
    }

    fn values(predicates: &[PropertyPredicate]) -> Vec<&Value> {
        predicates
            .iter()
            .map(|predicate| &predicate.value)
            .collect()
    }

    #[test]
    fn node_find_filters_are_typed_by_the_root_the_end_model_and_the_last_link() {
        let schema = schema();

        // A named link, and a `*` step that only one link fits.
        for via in [
            "out:Joins:Thing",
            "out:*:Thing",
            "in:*:Thing",
            "both:*:Thing",
        ] {
            let mut request = node_find(
                "Thing",
                &[
                    ("i>=", "5"),
                    ("via", via),
                    ("end.d", "2024-06-01"),
                    ("edge.by", "AQ=="),
                ],
            );
            request.type_text_filters(&schema).unwrap();
            assert_eq!(values(&request.predicates), [&json!(5)], "{via}");
            assert_eq!(
                values(&request.end_predicates),
                [&tagged("date", "2024-06-01")],
                "{via}"
            );
            assert_eq!(
                values(&request.edge_predicates),
                [&tagged("bytes", "AQ==")],
                "{via}"
            );
        }

        // The last step decides, whatever came before it.
        let mut request = node_find(
            "Thing",
            &[
                ("via", "out:Joins:Thing"),
                ("via", "out:Holds:Other"),
                ("end.i", "5"),
                ("edge.i", "6"),
            ],
        );
        request.type_text_filters(&schema).unwrap();
        assert_eq!(values(&request.end_predicates), [&json!(5)]);
        assert_eq!(values(&request.edge_predicates), [&json!(6)]);

        let models = NodeFindModels::resolve(&request, &schema).unwrap();
        assert_eq!(models.root.name, "Thing");
        assert_eq!(models.end.map(|model| model.name.as_str()), Some("Other"));
        assert_eq!(
            models.last_link.map(|link| link.name.as_str()),
            Some("Holds")
        );
    }

    #[test]
    fn node_find_filters_the_schema_cannot_place_are_left_as_text() {
        let schema = schema();

        // A `*` step that two links fit: the end model is known, the link is not.
        let mut request = node_find(
            "Thing",
            &[("via", "out:*:Other"), ("end.i", "5"), ("edge.i", "6")],
        );
        request.type_text_filters(&schema).unwrap();
        assert_eq!(values(&request.end_predicates), [&json!(5)]);
        assert_eq!(values(&request.edge_predicates), [&json!("6")]);

        // An end model the schema does not define: the root is still typed.
        let mut request = node_find(
            "Thing",
            &[
                ("i", "4"),
                ("via", "out:Joins:Nope"),
                ("end.i", "5"),
                ("edge.i", "6"),
            ],
        );
        request.type_text_filters(&schema).unwrap();
        assert_eq!(values(&request.predicates), [&json!(4)]);
        assert_eq!(values(&request.end_predicates), [&json!("5")]);
        assert_eq!(values(&request.edge_predicates), [&json!("6")]);

        // A root model the schema does not define: nothing is typed.
        let mut request = node_find("Nope", &[("i", "4")]);
        assert!(NodeFindModels::resolve(&request, &schema).is_none());
        request.type_text_filters(&schema).unwrap();
        assert_eq!(values(&request.predicates), [&json!("4")]);

        // Text that does not fit is refused with the owner it belongs to.
        let mut request = node_find("Thing", &[("via", "out:Joins:Thing"), ("edge.i", "abc")]);
        assert_eq!(
            request.type_text_filters(&schema).unwrap_err().to_string(),
            "constraint violation: predicate field 'i' for link 'Joins' must be int: \
             expected int value, got 'abc'"
        );
    }

    /// The engine checks a find's filters in order and reports the first
    /// mistake. Typing reports a value that does not fit only when nothing the
    /// engine would refuse comes before it; otherwise the value stays text and
    /// the request is sent on for the engine to answer.
    #[test]
    fn a_bad_value_is_reported_only_when_it_is_the_first_mistake() {
        let schema = schema();
        let bad_i = "constraint violation: predicate field 'i' for model 'Thing' must be int: \
                     expected int value, got 'abc'";
        let via = ("via", "out:Joins:Thing");
        let typing = |terms: &[(&str, &str)]| {
            let mut request = node_find("Thing", terms);
            let outcome = request.type_text_filters(&schema);
            (request, outcome.map_err(|error| error.to_string()))
        };

        // The bad value comes first: it is the error.
        for terms in [
            &[("i", "abc"), ("nope", "1")][..],
            &[("i", "abc"), via, ("end.nope", "1")],
            &[("thing_id", "1"), ("i", "abc")],
        ] {
            assert_eq!(typing(terms).1.unwrap_err(), bad_i, "{terms:?}");
        }

        // An unknown field comes first, on the root or on an earlier part of
        // the traversal: nothing is reported, and what fits is still typed.
        let (request, outcome) = typing(&[("nope", "1"), ("i", "abc"), ("f", "1.5")]);
        assert_eq!(outcome, Ok(()));
        assert_eq!(
            values(&request.predicates),
            [&json!("1"), &json!("abc"), &json!(1.5)]
        );
        for terms in [
            &[via, ("nope", "1"), ("end.i", "abc")][..],
            &[via, ("nope", "1"), ("edge.i", "abc")],
            &[via, ("end.nope", "1"), ("edge.i", "abc")],
            &[via, ("end.nope", "1"), ("end.i", "abc")],
        ] {
            assert_eq!(typing(terms).1, Ok(()), "{terms:?}");
        }
        // The edge filters are checked after the end filters.
        assert_eq!(
            typing(&[via, ("edge.nope", "1"), ("end.i", "abc")])
                .1
                .unwrap_err(),
            bad_i
        );

        // What the engine refuses before it looks at a value: nothing is
        // typed, wherever the bad value stands.
        for terms in [
            &[("end.i", "1"), ("i", "abc")][..],
            &[("edge.i", "1"), ("i", "abc")],
            &[("return", "root"), ("i", "abc")],
            &[("i", "abc"), ("thing_id>", "1")],
            &[("i", "abc"), ("thing_id", "one")],
        ] {
            let (request, outcome) = typing(terms);
            assert_eq!(outcome, Ok(()), "{terms:?}");
            assert!(request.has_text_filters(), "{terms:?}");
        }

        // The same for an edge find, whose filters are in field-name order.
        let edge_find = |filters: &[(&str, &str)]| {
            let mut request = EdgeFindRequest::from_adapter_filter_values(
                "Joins",
                filters
                    .iter()
                    .map(|(key, value)| ((*key).to_string(), json!(value)))
                    .collect(),
            )
            .unwrap();
            request
                .type_text_filters(&schema)
                .map_err(|error| error.to_string())
        };
        assert_eq!(edge_find(&[("a_nope", "1"), ("i", "abc")]), Ok(()));
        assert_eq!(edge_find(&[("i", "abc"), ("join_id>", "1")]), Ok(()));
        assert_eq!(edge_find(&[("i", "abc"), ("join_id", "one")]), Ok(()));
        for filters in [
            &[("i", "abc"), ("z_nope", "1")][..],
            &[("i", "abc"), ("join_id", "1")],
        ] {
            assert_eq!(
                edge_find(filters).unwrap_err(),
                "constraint violation: predicate field 'i' for link 'Joins' must be int: \
                 expected int value, got 'abc'"
            );
        }
    }

    #[test]
    fn edge_find_filters_are_typed_by_the_link() {
        let schema = schema();
        let edge_find = |model: &str, field: &str, value: &str| {
            EdgeFindRequest::from_adapter_filter_values(
                model,
                std::collections::BTreeMap::from([(field.to_string(), json!(value))]),
            )
            .unwrap()
        };

        let mut request = edge_find("Joins", "d>=", "2024-06-01");
        request.type_text_filters(&schema).unwrap();
        assert_eq!(values(&request.predicates), [&tagged("date", "2024-06-01")]);

        // A link the schema does not define is left for the service to judge.
        let mut request = edge_find("Nope", "i", "5");
        request.type_text_filters(&schema).unwrap();
        assert_eq!(values(&request.predicates), [&json!("5")]);

        let mut request = edge_find("Joins", "i", "abc");
        assert_eq!(
            request.type_text_filters(&schema).unwrap_err().to_string(),
            "constraint violation: predicate field 'i' for link 'Joins' must be int: \
             expected int value, got 'abc'"
        );
    }

    /// A structured surface gives a filter value as JSON. A string is the text
    /// of the value and is typed from the declared type, so a string field
    /// keeps text that looks like a number; anything else arrived typed and
    /// is not converted.
    #[test]
    fn a_structured_find_types_plain_strings_and_leaves_typed_values_alone() {
        let schema = schema();
        let filters = |pairs: &[(&str, Value)]| -> std::collections::BTreeMap<String, Value> {
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_string(), value.clone()))
                .collect()
        };

        let mut request = NodeFindRequest::from_adapter_filter_values(
            "Thing",
            filters(&[
                ("b", json!("true")),
                ("d>=", json!("2024-06-01")),
                ("dec<", json!("12.5")),
                ("dt<=", json!("2024-06-01T04:04:05+02:00")),
                ("f>", json!("1.5")),
                ("i!", json!("42")),
                ("s", json!("42")),
                ("u", tagged("uuid", "123e4567-e89b-12d3-a456-426614174000")),
            ]),
        )
        .unwrap();
        assert!(request.has_text_filters());
        request.type_text_filters(&schema).unwrap();
        assert_eq!(
            values(&request.predicates),
            [
                &json!(true),
                &tagged("date", "2024-06-01"),
                &tagged("decimal", "12.5"),
                &tagged("datetime", "2024-06-01T02:04:05Z"),
                &json!(1.5),
                &json!(42),
                &json!("42"),
                &tagged("uuid", "123e4567-e89b-12d3-a456-426614174000"),
            ]
        );
        assert!(
            request.has_text_filters(),
            "the string field keeps its text"
        );

        // Nothing given as text: nothing to type, and nothing is changed.
        let typed = filters(&[
            ("i", json!(42)),
            ("b", json!(true)),
            ("d", tagged("date", "2024-06-01")),
            // Typed, and wrong for the field: left for the strict check.
            ("f", json!(2)),
            ("dt", tagged("datetime", "2024-06-01T04:04:05+02:00")),
        ]);
        let mut request =
            NodeFindRequest::from_adapter_filter_values("Thing", typed.clone()).unwrap();
        assert!(!request.has_text_filters());
        request.type_text_filters(&schema).unwrap();
        assert_eq!(
            values(&request.predicates),
            typed.values().collect::<Vec<_>>()
        );

        let mut request =
            EdgeFindRequest::from_adapter_filter_values("Joins", typed.clone()).unwrap();
        assert!(!request.has_text_filters());
        let mut request_text =
            EdgeFindRequest::from_adapter_filter_values("Joins", filters(&[("s", json!("x"))]))
                .unwrap();
        assert!(request_text.has_text_filters());
        request.type_text_filters(&schema).unwrap();
        request_text.type_text_filters(&schema).unwrap();
        assert_eq!(
            values(&request.predicates),
            typed.values().collect::<Vec<_>>()
        );

        // Text among the end or link filters counts too.
        for key in ["end.i", "edge.i"] {
            let request = node_find("Thing", &[("via", "out:Joins:Thing"), (key, "5")]);
            assert!(request.has_text_filters(), "{key}");
        }
    }

    /// The catalog of a local session answers as the schema a service lists.
    #[test]
    fn a_session_catalog_types_filters_as_a_listed_schema_does() {
        let schema = schema();
        let mut catalog = SessionModelCatalog::default();
        for model in &schema.node_models {
            catalog.register_node_model(model.clone()).unwrap();
        }
        for link in &schema.edge_models {
            catalog.register_rel_model(link.clone()).unwrap();
        }

        for via in [
            "out:Joins:Thing",
            "out:*:Thing",
            "out:*:Other",
            "out:Holds:Other",
        ] {
            let terms = [
                ("i>=", "5"),
                ("via", via),
                ("end.d", "2024-06-01"),
                ("edge.by", "AQ=="),
            ];
            let mut listed = node_find("Thing", &terms);
            let mut local = node_find("Thing", &terms);
            listed.type_text_filters(&schema).unwrap();
            local.type_text_filters(&catalog).unwrap();
            for (listed, local) in [
                (&listed.predicates, &local.predicates),
                (&listed.end_predicates, &local.end_predicates),
                (&listed.edge_predicates, &local.edge_predicates),
            ] {
                assert_eq!(values(listed), values(local), "{via}");
            }
        }

        let edge_find = |value: &str| {
            EdgeFindRequest::from_adapter_filter_values(
                "Joins",
                std::collections::BTreeMap::from([("d<".to_string(), json!(value))]),
            )
            .unwrap()
        };
        let mut request = edge_find("2024-06-01");
        request.type_text_filters(&catalog).unwrap();
        assert_eq!(values(&request.predicates), [&tagged("date", "2024-06-01")]);
        assert_eq!(
            edge_find("June")
                .type_text_filters(&catalog)
                .unwrap_err()
                .to_string(),
            "constraint violation: predicate field 'd' for link 'Joins' must be date: \
             expected canonical date value YYYY-MM-DD, got 'June'"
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
