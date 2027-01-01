//! The typed `select` request on the service: its service-shaped types and
//! how they map to and from the protobuf contract and the runtime.
//!
//! A select is a read that returns rows of columns (ADR 0017, step 1; the
//! behaviour is documented on `grm_rs::SelectRequest`). It travels as a
//! find does: a typed protobuf message inside `ExecuteWorkspace`, with filter
//! values as typed `PropertyValue`s. No part of it is query text.

use serde_json::Value;

use super::{
    GrpcWorkspaceClientError, GrpcWorkspaceClientResult, OrderDirection, PropertyPredicate,
    PropertyValue, TraversalDirection, convert_proto_vec, convert_u64_option_to_usize,
    missing_proto_field, proto, proto_field_value_type_from_runtime, proto_order_direction,
    proto_order_direction_from_service, proto_property_value, proto_stored_edge, proto_stored_node,
    proto_traversal_direction, proto_traversal_direction_from_service,
    runtime_value_type_from_proto, stored_edge_from_proto, stored_node_from_proto,
    unknown_proto_enum, usize_to_u64,
};

#[derive(Debug, Clone, PartialEq)]
pub struct SelectRequest {
    pub model: String,
    pub alias: Option<String>,
    pub id: Option<i64>,
    pub predicates: Vec<PropertyPredicate>,
    pub steps: Vec<SelectStep>,
    pub columns: Vec<SelectColumn>,
    pub order: Vec<SelectOrder>,
    pub distinct: bool,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    /// The aggregates of an aggregated select (ADR 0017, step 2). Empty for
    /// a plain select. An aggregate names a function, a position and a
    /// field, so the runtime's own type is the service's shape for it.
    pub aggregates: Vec<grm_rs::SelectAggregate>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectStep {
    pub direction: TraversalDirection,
    pub edge_model: Option<String>,
    pub end_model: String,
    pub edge_alias: Option<String>,
    pub end_alias: Option<String>,
    pub edge_predicates: Vec<PropertyPredicate>,
    pub end_predicates: Vec<PropertyPredicate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectColumn {
    pub var: String,
    pub field: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectOrder {
    pub by: SelectOrderBy,
    pub direction: OrderDirection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectOrderBy {
    Column(String),
    Field { var: String, field: String },
}

fn convert_vec<T, U>(values: Vec<T>) -> grm_rs::Result<Vec<U>>
where
    U: TryFrom<T, Error = grm_rs::GrmError>,
{
    values.into_iter().map(TryInto::try_into).collect()
}

// Service shape <-> runtime.

impl TryFrom<SelectRequest> for grm_rs::SelectRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: SelectRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            alias: request.alias,
            id: request.id,
            predicates: convert_vec(request.predicates)?,
            steps: convert_vec(request.steps)?,
            columns: request.columns.into_iter().map(Into::into).collect(),
            order: request.order.into_iter().map(Into::into).collect(),
            distinct: request.distinct,
            limit: convert_u64_option_to_usize(request.limit, "limit")?,
            offset: convert_u64_option_to_usize(request.offset, "offset")?,
            aggregates: request.aggregates,
        })
    }
}

impl TryFrom<grm_rs::SelectRequest> for SelectRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: grm_rs::SelectRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            alias: request.alias,
            id: request.id,
            predicates: convert_vec(request.predicates)?,
            steps: convert_vec(request.steps)?,
            columns: request.columns.into_iter().map(Into::into).collect(),
            order: request.order.into_iter().map(Into::into).collect(),
            distinct: request.distinct,
            limit: request.limit.map(usize_to_u64).transpose()?,
            offset: request.offset.map(usize_to_u64).transpose()?,
            aggregates: request.aggregates,
        })
    }
}

impl TryFrom<SelectStep> for grm_rs::SelectStep {
    type Error = grm_rs::GrmError;

    fn try_from(step: SelectStep) -> grm_rs::Result<Self> {
        Ok(Self {
            direction: step.direction.into(),
            edge_model: step.edge_model,
            end_model: step.end_model,
            edge_alias: step.edge_alias,
            end_alias: step.end_alias,
            edge_predicates: convert_vec(step.edge_predicates)?,
            end_predicates: convert_vec(step.end_predicates)?,
        })
    }
}

impl TryFrom<grm_rs::SelectStep> for SelectStep {
    type Error = grm_rs::GrmError;

    fn try_from(step: grm_rs::SelectStep) -> grm_rs::Result<Self> {
        Ok(Self {
            direction: step.direction.into(),
            edge_model: step.edge_model,
            end_model: step.end_model,
            edge_alias: step.edge_alias,
            end_alias: step.end_alias,
            edge_predicates: convert_vec(step.edge_predicates)?,
            end_predicates: convert_vec(step.end_predicates)?,
        })
    }
}

impl From<SelectColumn> for grm_rs::SelectColumn {
    fn from(column: SelectColumn) -> Self {
        Self {
            var: column.var,
            field: column.field,
            name: column.name,
        }
    }
}

impl From<grm_rs::SelectColumn> for SelectColumn {
    fn from(column: grm_rs::SelectColumn) -> Self {
        Self {
            var: column.var,
            field: column.field,
            name: column.name,
        }
    }
}

impl From<SelectOrder> for grm_rs::SelectOrder {
    fn from(order: SelectOrder) -> Self {
        Self {
            by: match order.by {
                SelectOrderBy::Column(name) => grm_rs::SelectOrderBy::Column(name),
                SelectOrderBy::Field { var, field } => grm_rs::SelectOrderBy::Field { var, field },
            },
            direction: order.direction.into(),
        }
    }
}

impl From<grm_rs::SelectOrder> for SelectOrder {
    fn from(order: grm_rs::SelectOrder) -> Self {
        Self {
            by: match order.by {
                grm_rs::SelectOrderBy::Column(name) => SelectOrderBy::Column(name),
                grm_rs::SelectOrderBy::Field { var, field } => SelectOrderBy::Field { var, field },
            },
            direction: order.direction.into(),
        }
    }
}

// Protobuf <-> service shape.

impl TryFrom<proto::SelectRequest> for SelectRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::SelectRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            alias: request.alias,
            id: request.id,
            predicates: convert_proto_vec(request.predicates)?,
            steps: convert_proto_vec(request.steps)?,
            columns: request.columns.into_iter().map(Into::into).collect(),
            order: convert_proto_vec(request.order)?,
            distinct: request.distinct,
            limit: request.limit,
            offset: request.offset,
            aggregates: request
                .aggregates
                .into_iter()
                .map(aggregate_from_proto)
                .collect::<grm_rs::Result<_>>()?,
        })
    }
}

impl TryFrom<SelectRequest> for proto::SelectRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: SelectRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            alias: request.alias,
            id: request.id,
            predicates: convert_proto_vec(request.predicates)?,
            steps: convert_proto_vec(request.steps)?,
            columns: request.columns.into_iter().map(Into::into).collect(),
            order: request.order.into_iter().map(Into::into).collect(),
            distinct: request.distinct,
            limit: request.limit,
            offset: request.offset,
            aggregates: request
                .aggregates
                .into_iter()
                .map(proto_aggregate)
                .collect(),
        })
    }
}

/// An aggregate as the service received it. A function that is unset, or
/// that this service does not know, is refused: it is never read as a
/// function the service does know.
fn aggregate_from_proto(
    aggregate: proto::SelectAggregate,
) -> grm_rs::Result<grm_rs::SelectAggregate> {
    use grm_rs::SelectAggregateFunction as Function;
    use proto::SelectAggregateFunction as Proto;

    let function = match Proto::try_from(aggregate.function)
        .map_err(|_| unknown_proto_enum("SelectAggregateFunction", aggregate.function))?
    {
        Proto::Unspecified => return Err(missing_proto_field("SelectAggregate.function")),
        Proto::Count => Function::Count,
        Proto::CountDistinct => Function::CountDistinct,
        Proto::Sum => Function::Sum,
        Proto::Min => Function::Min,
        Proto::Max => Function::Max,
        Proto::Avg => Function::Avg,
    };
    Ok(grm_rs::SelectAggregate {
        function,
        var: aggregate.var,
        field: aggregate.field,
        name: aggregate.name,
    })
}

fn proto_aggregate(aggregate: grm_rs::SelectAggregate) -> proto::SelectAggregate {
    use grm_rs::SelectAggregateFunction as Function;
    use proto::SelectAggregateFunction as Proto;

    proto::SelectAggregate {
        function: match aggregate.function {
            Function::Count => Proto::Count,
            Function::CountDistinct => Proto::CountDistinct,
            Function::Sum => Proto::Sum,
            Function::Min => Proto::Min,
            Function::Max => Proto::Max,
            Function::Avg => Proto::Avg,
        } as i32,
        var: aggregate.var,
        field: aggregate.field,
        name: aggregate.name,
    }
}

impl TryFrom<proto::SelectStep> for SelectStep {
    type Error = grm_rs::GrmError;

    fn try_from(step: proto::SelectStep) -> grm_rs::Result<Self> {
        Ok(Self {
            direction: proto_traversal_direction(step.direction)?,
            edge_model: step.edge_model,
            end_model: step.end_model,
            edge_alias: step.edge_alias,
            end_alias: step.end_alias,
            edge_predicates: convert_proto_vec(step.edge_predicates)?,
            end_predicates: convert_proto_vec(step.end_predicates)?,
        })
    }
}

impl TryFrom<SelectStep> for proto::SelectStep {
    type Error = grm_rs::GrmError;

    fn try_from(step: SelectStep) -> grm_rs::Result<Self> {
        Ok(Self {
            direction: proto_traversal_direction_from_service(step.direction),
            edge_model: step.edge_model,
            end_model: step.end_model,
            edge_alias: step.edge_alias,
            end_alias: step.end_alias,
            edge_predicates: convert_proto_vec(step.edge_predicates)?,
            end_predicates: convert_proto_vec(step.end_predicates)?,
        })
    }
}

impl From<proto::SelectColumn> for SelectColumn {
    fn from(column: proto::SelectColumn) -> Self {
        Self {
            var: column.var,
            field: column.field,
            name: column.name,
        }
    }
}

impl From<SelectColumn> for proto::SelectColumn {
    fn from(column: SelectColumn) -> Self {
        Self {
            var: column.var,
            field: column.field,
            name: column.name,
        }
    }
}

impl TryFrom<proto::SelectOrder> for SelectOrder {
    type Error = grm_rs::GrmError;

    fn try_from(order: proto::SelectOrder) -> grm_rs::Result<Self> {
        use proto::select_order::By;

        Ok(Self {
            by: match order
                .by
                .ok_or_else(|| missing_proto_field("SelectOrder.by"))?
            {
                By::Column(name) => SelectOrderBy::Column(name),
                By::Field(field) => SelectOrderBy::Field {
                    var: field.var,
                    field: field.field,
                },
            },
            direction: proto_order_direction(order.direction)?,
        })
    }
}

impl From<SelectOrder> for proto::SelectOrder {
    fn from(order: SelectOrder) -> Self {
        use proto::select_order::By;

        Self {
            by: Some(match order.by {
                SelectOrderBy::Column(name) => By::Column(name),
                SelectOrderBy::Field { var, field } => {
                    By::Field(proto::SelectFieldRef { var, field })
                }
            }),
            direction: proto_order_direction_from_service(order.direction),
        }
    }
}

// The response: runtime -> protobuf on the service, protobuf -> runtime in
// the client.

pub(super) fn proto_select_response(
    response: grm_rs::SelectResponse,
) -> grm_rs::Result<proto::SelectResponse> {
    use proto::select_cell::Kind as CellKind;
    use proto::select_column_info::Kind as ColumnKind;

    Ok(proto::SelectResponse {
        columns: response
            .columns
            .into_iter()
            .map(|column| proto::SelectColumnInfo {
                name: column.name,
                kind: Some(match column.kind {
                    grm_rs::SelectColumnKind::Node { model } => ColumnKind::NodeModel(model),
                    grm_rs::SelectColumnKind::Edge { model } => ColumnKind::EdgeModel(model),
                    grm_rs::SelectColumnKind::Value { value_type } => {
                        ColumnKind::ValueType(proto_field_value_type_from_runtime(value_type))
                    }
                }),
            })
            .collect(),
        rows: response
            .rows
            .into_iter()
            .map(|row| {
                Ok(proto::SelectRow {
                    cells: row
                        .into_iter()
                        .map(|cell| {
                            Ok(proto::SelectCell {
                                kind: Some(match cell {
                                    grm_rs::SelectCell::Node(node) => {
                                        CellKind::Node(proto_stored_node(node)?)
                                    }
                                    grm_rs::SelectCell::Edge(edge) => {
                                        CellKind::Edge(proto_stored_edge(edge)?)
                                    }
                                    grm_rs::SelectCell::Value(value) => {
                                        CellKind::Value(proto_property_value(value)?)
                                    }
                                    grm_rs::SelectCell::Null => {
                                        CellKind::Null(proto::SelectNull {})
                                    }
                                }),
                            })
                        })
                        .collect::<grm_rs::Result<Vec<_>>>()?,
                })
            })
            .collect::<grm_rs::Result<Vec<_>>>()?,
    })
}

fn malformed(message: String) -> GrpcWorkspaceClientError {
    GrpcWorkspaceClientError::Runtime(grm_rs::GrmError::Constraint(message))
}

/// The rows a service returned, as the runtime's own types.
///
/// A column or a cell of a kind this client does not know is refused, never
/// read as null: a newer service may return kinds an older client cannot
/// hold.
pub fn select_response_from_proto(
    response: proto::SelectResponse,
) -> GrpcWorkspaceClientResult<grm_rs::SelectResponse> {
    use proto::select_cell::Kind as CellKind;
    use proto::select_column_info::Kind as ColumnKind;

    let columns = response
        .columns
        .into_iter()
        .map(|column| {
            let kind = match column.kind {
                Some(ColumnKind::NodeModel(model)) => grm_rs::SelectColumnKind::Node { model },
                Some(ColumnKind::EdgeModel(model)) => grm_rs::SelectColumnKind::Edge { model },
                Some(ColumnKind::ValueType(value_type)) => grm_rs::SelectColumnKind::Value {
                    value_type: runtime_value_type_from_proto(value_type)?,
                },
                None => {
                    return Err(malformed(format!(
                        "select column '{}' is of a kind this client does not know",
                        column.name
                    )));
                }
            };
            Ok(grm_rs::SelectColumnInfo {
                name: column.name,
                kind,
            })
        })
        .collect::<GrpcWorkspaceClientResult<Vec<_>>>()?;

    let rows = response
        .rows
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            if row.cells.len() != columns.len() {
                return Err(malformed(format!(
                    "select row {} has {} cells for {} columns",
                    index + 1,
                    row.cells.len(),
                    columns.len()
                )));
            }
            row.cells
                .into_iter()
                .zip(&columns)
                .map(|(cell, column)| {
                    Ok(match cell.kind {
                        Some(CellKind::Node(node)) => {
                            grm_rs::SelectCell::Node(stored_node_from_proto(node)?)
                        }
                        Some(CellKind::Edge(edge)) => {
                            grm_rs::SelectCell::Edge(stored_edge_from_proto(edge)?)
                        }
                        Some(CellKind::Value(value)) => grm_rs::SelectCell::Value(Value::try_from(
                            PropertyValue::try_from(value)?,
                        )?),
                        Some(CellKind::Null(_)) => grm_rs::SelectCell::Null,
                        None => {
                            return Err(malformed(format!(
                                "select row {} holds a cell of a kind this client does not know \
                                 in column '{}'",
                                index + 1,
                                column.name
                            )));
                        }
                    })
                })
                .collect::<GrpcWorkspaceClientResult<Vec<_>>>()
        })
        .collect::<GrpcWorkspaceClientResult<Vec<_>>>()?;

    Ok(grm_rs::SelectResponse { columns, rows })
}

/// What a service that predates `select` answers when it is sent one.
///
/// Such a service does not know the request's arm of `RuntimeRequest`, reads
/// the request as empty and refuses it as malformed. [`select`] turns that
/// into an error that says what is wrong.
///
/// [`select`]: super::GrpcWorkspaceClient::select
pub(super) fn select_unknown_to_service(status: &tonic::Status) -> bool {
    status.code() == tonic::Code::InvalidArgument
        && status
            .message()
            .contains("missing required protobuf field 'RuntimeRequest.request'")
}

pub(super) const SELECT_UNKNOWN_TO_SERVICE: &str = "this service does not support select: it predates the typed select request and must be \
     upgraded";

/// What the columns of an aggregated select must be called, in order: the
/// grouping columns, then the aggregates.
pub(super) fn aggregated_column_names(request: &grm_rs::SelectRequest) -> Vec<String> {
    request
        .columns
        .iter()
        .map(grm_rs::SelectColumn::output_name)
        .chain(
            request
                .aggregates
                .iter()
                .map(grm_rs::SelectAggregate::output_name),
        )
        .collect()
}

/// Whether `response` answers an aggregated select whose columns must be
/// `expected`.
///
/// A service that predates aggregation does not read the request's
/// aggregates and answers the plain select: one row per matched path, with a
/// column for each grouping column and none for an aggregate. Those rows are
/// not the answer to what was asked, so [`select`] refuses them. An answer
/// with exactly the columns asked for can only come from a service that read
/// the aggregates, since an aggregate always adds a column.
///
/// [`select`]: super::GrpcWorkspaceClient::select
pub(super) fn answers_the_aggregates(
    response: &proto::SelectResponse,
    expected: &[String],
) -> bool {
    response.columns.len() == expected.len()
        && response
            .columns
            .iter()
            .zip(expected)
            .all(|(column, name)| &column.name == name)
}

/// What a service that predates aggregation answers to an aggregated select
/// with no grouping columns: to it, a select with no columns at all.
pub(super) fn aggregates_unknown_to_service(status: &tonic::Status) -> bool {
    status.code() == tonic::Code::InvalidArgument
        && status
            .message()
            .contains("a select needs at least one column")
}

pub(super) const AGGREGATES_UNKNOWN_TO_SERVICE: &str =
    "this service does not support aggregation in a select: it predates it and must be upgraded";

#[cfg(test)]
mod tests {
    use super::super::{
        NodeFindRequest, SecurityAction, SecurityResourceKind, ServiceRequest, TraversalStep,
        WorkspaceOperationSummary, WorkspaceServiceError, security_operations,
        validate_secured_operation_scope, workspace_status,
    };
    use super::*;

    fn step(edge_model: Option<&str>, end_model: &str) -> SelectStep {
        SelectStep {
            direction: TraversalDirection::Both,
            edge_model: edge_model.map(str::to_string),
            end_model: end_model.into(),
            edge_alias: Some("anything".into()),
            end_alias: None,
            edge_predicates: vec![],
            end_predicates: vec![],
        }
    }

    fn select(model: &str, steps: Vec<SelectStep>) -> SelectRequest {
        SelectRequest {
            model: model.into(),
            alias: Some("Secret".into()),
            id: None,
            predicates: vec![],
            steps,
            // Columns and order terms name positions, never models, so they
            // add nothing to what must be allowed.
            columns: vec![SelectColumn {
                var: "end".into(),
                field: Some("title".into()),
                name: Some("Other".into()),
            }],
            order: vec![SelectOrder {
                by: SelectOrderBy::Field {
                    var: "edge1".into(),
                    field: "minutes".into(),
                },
                direction: OrderDirection::Asc,
            }],
            distinct: true,
            limit: None,
            offset: None,
            // Aggregates name positions and fields too, never models.
            aggregates: vec![
                grm_rs::SelectAggregate::sum("edge1", "minutes").named("Hidden"),
                grm_rs::SelectAggregate::count_rows(),
            ],
        }
    }

    fn find(select: &SelectRequest) -> NodeFindRequest {
        NodeFindRequest {
            model: select.model.clone(),
            predicates: vec![],
            end_predicates: vec![],
            edge_predicates: vec![],
            traversals: select
                .steps
                .iter()
                .map(|step| TraversalStep {
                    direction: step.direction,
                    edge_model: step.edge_model.clone(),
                    end_model: step.end_model.clone(),
                })
                .collect(),
            order: vec![],
            limit: None,
            offset: None,
            id: None,
            return_mode: None,
        }
    }

    #[test]
    fn a_select_needs_exactly_what_the_find_over_its_root_and_steps_needs() {
        for steps in [
            vec![],
            vec![step(Some("Authored"), "Post")],
            vec![
                step(Some("Follows"), "User"),
                step(Some("Authored"), "Post"),
            ],
            vec![step(None, "Post")],
        ] {
            let select = select("User", steps);
            let as_find = security_operations(&ServiceRequest::FindNodes(find(&select)), "w");
            let as_select = security_operations(&ServiceRequest::Select(select.clone()), "w");
            assert_eq!(as_select, as_find);

            // Every model the select names is a read the principal must hold.
            let reads = |action, kind, model: &str| {
                as_select.iter().any(|operation| {
                    operation.action == action
                        && operation.resource.kind == kind
                        && operation.resource.model.as_deref() == Some(model)
                })
            };
            assert!(reads(
                SecurityAction::NodeRead,
                SecurityResourceKind::NodeModel,
                &select.model
            ));
            for step in &select.steps {
                assert!(reads(
                    SecurityAction::NodeRead,
                    SecurityResourceKind::NodeModel,
                    &step.end_model
                ));
                if let Some(edge_model) = &step.edge_model {
                    assert!(reads(
                        SecurityAction::EdgeRead,
                        SecurityResourceKind::EdgeModel,
                        edge_model
                    ));
                }
            }
            assert_eq!(
                as_select
                    .iter()
                    .any(|operation| operation.action == SecurityAction::Traverse),
                !select.steps.is_empty()
            );

            // The secured profile holds a select's steps to the rule a
            // find's are held to.
            assert_eq!(
                validate_secured_operation_scope(&ServiceRequest::Select(select.clone())),
                validate_secured_operation_scope(&ServiceRequest::FindNodes(find(&select)))
            );
        }
        assert!(
            validate_secured_operation_scope(&ServiceRequest::Select(select(
                "User",
                vec![step(None, "Post")]
            )))
            .is_err()
        );
    }

    #[test]
    fn aggregates_add_nothing_to_what_a_select_must_be_allowed() {
        let aggregated = select("User", vec![step(Some("Authored"), "Post")]);
        assert!(!aggregated.aggregates.is_empty());
        let plain = SelectRequest {
            aggregates: vec![],
            ..aggregated.clone()
        };
        assert_eq!(
            security_operations(&ServiceRequest::Select(aggregated.clone()), "w"),
            security_operations(&ServiceRequest::Select(plain.clone()), "w")
        );
        assert_eq!(
            validate_secured_operation_scope(&ServiceRequest::Select(aggregated)),
            validate_secured_operation_scope(&ServiceRequest::Select(plain))
        );
    }

    #[test]
    fn aggregates_cross_the_protobuf_contract_unchanged() {
        use grm_rs::SelectAggregateFunction as Function;

        let aggregates = vec![
            grm_rs::SelectAggregate::count_rows(),
            grm_rs::SelectAggregate::count("w", "minutes").named("held"),
            grm_rs::SelectAggregate::count_distinct_records("p"),
            grm_rs::SelectAggregate::sum("w", "minutes"),
            grm_rs::SelectAggregate::min("w", "minutes"),
            grm_rs::SelectAggregate::max("w", "minutes"),
            grm_rs::SelectAggregate::avg("w", "minutes").named(""),
        ];
        // Every function is there, so a new one cannot be left unmapped.
        for function in [
            Function::Count,
            Function::CountDistinct,
            Function::Sum,
            Function::Min,
            Function::Max,
            Function::Avg,
        ] {
            assert!(aggregates.iter().any(|one| one.function == function));
        }
        let request = SelectRequest {
            aggregates: aggregates.clone(),
            ..select("User", vec![])
        };
        let wire = proto::SelectRequest::try_from(request.clone()).unwrap();
        assert_eq!(wire.aggregates.len(), aggregates.len());
        assert_eq!(wire.aggregates[0].var, None);
        assert_eq!(
            wire.aggregates[2].function,
            proto::SelectAggregateFunction::CountDistinct as i32
        );
        let back = SelectRequest::try_from(wire).unwrap();
        assert_eq!(back, request);
        assert_eq!(
            grm_rs::SelectRequest::try_from(back).unwrap().aggregates,
            aggregates
        );

        // A request from a client that predates aggregates has none.
        let old = proto::SelectRequest {
            model: "User".into(),
            columns: vec![proto::SelectColumn {
                var: "root".into(),
                field: None,
                name: None,
            }],
            ..Default::default()
        };
        assert!(SelectRequest::try_from(old).unwrap().aggregates.is_empty());
    }

    #[test]
    fn an_aggregate_with_no_function_or_an_unknown_one_is_refused() {
        let with_function = |function: i32| proto::SelectRequest {
            model: "User".into(),
            aggregates: vec![proto::SelectAggregate {
                function,
                var: None,
                field: None,
                name: None,
            }],
            ..Default::default()
        };
        // Unset is zero on the wire. It is not read as a count.
        let unset = SelectRequest::try_from(with_function(0)).unwrap_err();
        assert_eq!(
            unset.to_string(),
            missing_proto_field("SelectAggregate.function").to_string()
        );
        // A function a newer client knows and this service does not.
        let unknown = SelectRequest::try_from(with_function(99)).unwrap_err();
        assert!(
            unknown
                .to_string()
                .contains("unknown SelectAggregateFunction enum value 99"),
            "{unknown}"
        );
        assert!(SelectRequest::try_from(with_function(1)).is_ok());
    }

    #[test]
    fn the_answer_of_a_service_without_aggregates_is_recognised() {
        let column = |name: &str| proto::SelectColumnInfo {
            name: name.into(),
            kind: Some(proto::select_column_info::Kind::ValueType(
                proto::FieldValueType::Int as i32,
            )),
        };
        let response = |names: &[&str]| proto::SelectResponse {
            columns: names.iter().map(|name| column(name)).collect(),
            rows: vec![],
        };
        let request = grm_rs::SelectRequest {
            model: "WorkSession".into(),
            columns: vec![grm_rs::SelectColumn::field("end", "name")],
            aggregates: vec![
                grm_rs::SelectAggregate::sum("edge", "minutes").named("minutes"),
                grm_rs::SelectAggregate::count_rows(),
            ],
            ..Default::default()
        };
        let expected = aggregated_column_names(&request);
        assert_eq!(expected, ["end.name", "minutes", "count(*)"]);

        // What a service that read the aggregates answers.
        assert!(answers_the_aggregates(
            &response(&["end.name", "minutes", "count(*)"]),
            &expected
        ));
        // What a service that did not read them answers: the plain select.
        assert!(!answers_the_aggregates(&response(&["end.name"]), &expected));
        // Anything else is not the answer either.
        assert!(!answers_the_aggregates(
            &response(&["end.name", "count(*)", "minutes"]),
            &expected
        ));
        assert!(!answers_the_aggregates(&response(&[]), &expected));

        // With no grouping columns the older service sees a select with no
        // columns, and refuses it.
        assert!(aggregates_unknown_to_service(
            &tonic::Status::invalid_argument("a select needs at least one column")
        ));
        assert!(!aggregates_unknown_to_service(
            &tonic::Status::invalid_argument("unknown field 'nope' for model 'Post'")
        ));
        assert!(!aggregates_unknown_to_service(
            &tonic::Status::permission_denied("a select needs at least one column")
        ));
    }

    /// `SelectRequest` as a service built before aggregation declares it:
    /// fields 1 to 10, and no field 11.
    #[derive(Clone, PartialEq, prost::Message)]
    struct SelectRequestBeforeAggregates {
        #[prost(string, tag = "1")]
        model: String,
        #[prost(message, repeated, tag = "6")]
        columns: Vec<proto::SelectColumn>,
        #[prost(uint64, optional, tag = "9")]
        limit: Option<u64>,
    }

    #[test]
    fn a_service_without_aggregates_reads_the_plain_select_and_the_client_can_tell() {
        use prost::Message;

        let request = grm_rs::SelectRequest {
            model: "WorkSession".into(),
            columns: vec![grm_rs::SelectColumn::field("root", "label")],
            aggregates: vec![grm_rs::SelectAggregate::count_rows()],
            limit: Some(3),
            ..Default::default()
        };
        let expected = aggregated_column_names(&request);
        let sent = proto::SelectRequest::try_from(SelectRequest::try_from(request).unwrap())
            .unwrap()
            .encode_to_vec();

        // The older service decodes what it knows and does not see the rest.
        let read = SelectRequestBeforeAggregates::decode(sent.as_slice()).unwrap();
        assert_eq!(read.model, "WorkSession");
        assert_eq!(read.columns.len(), 1);
        assert_eq!(read.limit, Some(3));

        // So it answers with the columns it read, which are not the columns
        // of the aggregated select, and the client refuses the answer.
        let answer = proto::SelectResponse {
            columns: read
                .columns
                .iter()
                .map(|column| proto::SelectColumnInfo {
                    name: format!("{}.{}", column.var, column.field.as_deref().unwrap()),
                    kind: None,
                })
                .collect(),
            rows: vec![],
        };
        assert!(!answers_the_aggregates(&answer, &expected));

        // A client built before aggregation sends no field 11, and this
        // service reads its request as the plain select it is.
        let old_request = SelectRequestBeforeAggregates {
            model: "WorkSession".into(),
            columns: read.columns,
            limit: None,
        }
        .encode_to_vec();
        let read = proto::SelectRequest::decode(old_request.as_slice()).unwrap();
        assert!(read.aggregates.is_empty());
        assert_eq!(read.columns.len(), 1);
    }

    #[test]
    fn a_backend_without_row_results_answers_unimplemented() {
        // What a select against the Neo4j backend returns (ADR 0017,
        // section 6), as the service reports it.
        let status = workspace_status(WorkspaceServiceError::Runtime(
            grm_rs::GrmError::NotSupported(grm_rs::backend::ROW_RESULTS_NOT_SUPPORTED),
        ));
        assert_eq!(status.code(), tonic::Code::Unimplemented);
        assert_eq!(status.message(), grm_rs::backend::ROW_RESULTS_NOT_SUPPORTED);
    }

    #[test]
    fn the_answer_of_a_service_without_select_is_recognised() {
        let old_service = super::super::proto_status(missing_proto_field("RuntimeRequest.request"));
        assert!(select_unknown_to_service(&old_service));

        // Nothing else is read that way.
        for other in [
            super::super::proto_status(missing_proto_field("SelectOrder.by")),
            tonic::Status::invalid_argument("unknown field 'nope' for model 'Post'"),
            tonic::Status::permission_denied(
                "missing required protobuf field 'RuntimeRequest.request'",
            ),
        ] {
            assert!(!select_unknown_to_service(&other));
        }
    }

    #[test]
    fn the_operation_log_counts_a_select_rows_and_holds_none_of_them() {
        let response = grm_rs::RuntimeResponse::Select(grm_rs::SelectResponse {
            columns: vec![grm_rs::SelectColumnInfo {
                name: "SecretColumn".into(),
                kind: grm_rs::SelectColumnKind::Node {
                    model: "SecretModel".into(),
                },
            }],
            rows: vec![
                vec![grm_rs::SelectCell::Value(serde_json::json!("not-for-logs"))],
                vec![grm_rs::SelectCell::Null],
            ],
        });
        let log = WorkspaceOperationSummary::from_response(&response).render("safe-workspace");
        assert_eq!(
            log,
            "workspace_operation completed workspace=safe-workspace operation=select rows_read=2"
        );
    }
}
