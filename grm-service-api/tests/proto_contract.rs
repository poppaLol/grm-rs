use std::fs;

use grm_rs::{
    BatchRequest, DurableOperation, EdgeRequest, NodeRequest, NodeResponse, QueryRequest,
    RuntimeDelete, RuntimeDispatchOutcome, RuntimeRequest, RuntimeResponse, SchemaRequest,
    SchemaResponse, SessionState,
};
use grm_service_api as svc;
use grm_service_api::proto::{DefineNodeRequest, FieldSpec, FieldValueType};
use grm_service_api::{PROTO_FILES, ServiceRequest, proto, proto_files, proto_root};
use serde_json::json;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;

#[test]
fn proto_files_are_packaged() {
    let files = proto_files().collect::<Vec<_>>();

    assert_eq!(files.len(), PROTO_FILES.len());
    for file in files {
        assert!(file.exists(), "missing proto file {}", file.display());
    }
}

#[test]
fn workspace_handles_do_not_alias_across_service_instances() {
    let request = svc::WorkspaceCreateRequest {
        mode: svc::WorkspaceCreateMode::InMemory,
        workspace: None,
        format: svc::DurabilityFormat::Binary,
        format_version: 0,
    };
    let mut original = svc::InProcessWorkspaceService::new();
    let old_handle = original.create_workspace(request.clone()).unwrap().handle;
    let mut restarted = svc::InProcessWorkspaceService::new();
    let new_handle = restarted.create_workspace(request).unwrap().handle;
    assert_ne!(old_handle, new_handle);
    assert!(matches!(
        restarted.workspace(&old_handle),
        Err(svc::WorkspaceServiceError::UnknownWorkspaceHandle { .. })
    ));
    assert!(restarted.workspace(&new_handle).is_ok());
}

#[test]
fn service_surface_covers_runtime_request_families() {
    let service = read_proto("grm/service/v1/service.proto");

    for rpc in [
        "CreateWorkspace",
        "OpenWorkspace",
        "ExecuteWorkspace",
        "CloseWorkspace",
        "DefineNode",
        "DefineEdge",
        "SchemaList",
        "CreateNode",
        "UpdateNode",
        "DeleteNode",
        "FindNodes",
        "CreateEdge",
        "UpdateEdge",
        "DeleteEdge",
        "FindEdges",
        "Query",
        "Explain",
        "Profile",
        "ApplyBatch",
        "Save",
        "Load",
        "Export",
        "Import",
        "IndexList",
        "Summary",
    ] {
        assert!(
            service.contains(&format!("rpc {rpc}(")),
            "missing rpc {rpc}"
        );
    }
}

#[test]
fn proto_contract_compiles_with_codegen() {
    let out_dir = tempfile::tempdir().expect("temporary output directory");
    let protoc = protoc_bin_vendored::protoc_bin_path().expect("vendored protoc path");
    let files = proto_files().collect::<Vec<_>>();
    let includes = [proto_root()];

    let mut config = prost_build::Config::new();
    config.out_dir(out_dir.path());
    config.protoc_executable(protoc);
    config
        .compile_protos(&files, &includes)
        .expect("proto contract should compile");
}

#[test]
fn soml_primitive_proto_values_are_additive_and_typed() {
    assert_eq!(proto::FieldValueType::String as i32, 1);
    assert_eq!(proto::FieldValueType::Bool as i32, 4);
    assert_eq!(proto::FieldValueType::Bytes as i32, 5);
    assert_eq!(proto::FieldValueType::Uuid as i32, 10);

    let uuid_value: serde_json::Value =
        svc::PropertyValue::Uuid("123e4567-e89b-12d3-a456-426614174000".into())
            .try_into()
            .unwrap();
    assert_eq!(
        uuid_value,
        json!({"$grm_type": "uuid", "value": "123e4567-e89b-12d3-a456-426614174000"})
    );

    let proto_bytes = proto::PropertyValue {
        kind: Some(proto::property_value::Kind::BytesValue(vec![1, 2, 3])),
    };
    let service_value: svc::PropertyValue = proto_bytes.try_into().unwrap();
    let json_value: serde_json::Value = service_value.try_into().unwrap();
    assert_eq!(json_value, json!({"$grm_type": "bytes", "value": "AQID"}));

    let non_finite: grm_rs::Result<serde_json::Value> =
        svc::PropertyValue::Float(f64::INFINITY).try_into();
    assert!(non_finite.is_err());
}

#[test]
fn proto_contract_keeps_query_typed_instead_of_textual() {
    let joined = all_proto_text();

    assert!(
        !joined.contains("command_text"),
        "service contract must not expose CLI command text"
    );
    assert!(
        !joined.contains("string query ="),
        "query contract must be typed request messages, not a query string"
    );
    assert!(
        joined.contains("message QueryRequest") && joined.contains("oneof query"),
        "typed query union is missing"
    );
}

#[test]
fn public_admin_contract_does_not_accept_server_file_paths() {
    let proto = all_proto_text();

    assert!(
        !proto.contains("string path") && !proto.contains("optional string path"),
        "public service proto must not expose client-supplied server file paths"
    );
    assert!(
        proto.contains("message SnapshotHandle")
            && proto.contains("bytes document")
            && proto.contains("message WorkspaceHandle")
            && proto.contains("message WorkspaceRuntimeRequest"),
        "service proto should use managed handles and bytes for workspace/snapshot flows"
    );
}

#[test]
fn write_responses_expose_durable_mutation_outcomes() {
    for (file, message) in [
        ("grm/service/v1/schema.proto", "DefineNodeResponse"),
        ("grm/service/v1/schema.proto", "DefineEdgeResponse"),
        ("grm/service/v1/node.proto", "NodeCreateResponse"),
        ("grm/service/v1/node.proto", "NodeUpdateResponse"),
        ("grm/service/v1/node.proto", "NodeDeleteResponse"),
        ("grm/service/v1/edge.proto", "EdgeCreateResponse"),
        ("grm/service/v1/edge.proto", "EdgeUpdateResponse"),
        ("grm/service/v1/edge.proto", "EdgeDeleteResponse"),
        ("grm/service/v1/batch.proto", "BatchResponse"),
        ("grm/service/v1/admin.proto", "ImportResponse"),
    ] {
        let proto = read_proto(file);
        let body = message_body(&proto, message);
        assert!(
            body.contains("DurableMutationOutcome durability"),
            "{message} must include durable mutation outcome"
        );
    }
}

#[test]
fn durable_operation_shape_matches_current_runtime_outcome() {
    let proto = read_proto("grm/service/v1/common.proto");
    for variant in [
        "register_node_model",
        "register_edge_model",
        "upsert_node",
        "delete_node_id",
        "upsert_edge",
        "delete_edge_id",
        "batch",
    ] {
        assert!(
            proto.contains(variant),
            "DurableOperation proto missing {variant}"
        );
    }

    let outcome = RuntimeDispatchOutcome {
        response: RuntimeResponse::Node(NodeResponse::Delete(RuntimeDelete {
            model: "User".into(),
            id: 7,
        })),
        durable_ops: vec![DurableOperation::DeleteNode { id: 7 }],
    };

    assert_eq!(outcome.durable_ops.len(), 1);
    assert!(matches!(
        outcome.durable_ops.as_slice(),
        [DurableOperation::DeleteNode { id: 7 }]
    ));
}

#[test]
fn runtime_family_mapping_notes_stay_true_for_public_types() {
    let requests = [
        RuntimeRequest::Schema(SchemaRequest::DefineNode(grm_rs::DefineNodeRequest {
            name: "User".into(),
            id_field: "user_id".into(),
            fields: Vec::new(),
        })),
        RuntimeRequest::Node(NodeRequest::Create(grm_rs::NodeCreateRequest {
            model: "User".into(),
            props: [("name".into(), json!("Ada"))].into_iter().collect(),
        })),
        RuntimeRequest::Edge(EdgeRequest::Find(grm_rs::EdgeFindRequest {
            model: "Follows".into(),
            ..Default::default()
        })),
        RuntimeRequest::Query(QueryRequest::NodeFind(grm_rs::NodeFindRequest {
            model: "User".into(),
            ..Default::default()
        })),
        RuntimeRequest::Batch(BatchRequest {
            atomic: true,
            allow_deletes: false,
            response: grm_rs::SessionBatchResponse::Summary,
            ops: Vec::new(),
        }),
    ];

    let mapped = requests
        .into_iter()
        .map(|request| match request {
            RuntimeRequest::Schema(_) => "schema",
            RuntimeRequest::Node(_) => "node",
            RuntimeRequest::Edge(_) => "edge",
            RuntimeRequest::Query(_) => "query",
            RuntimeRequest::Explain(_) => "explain",
            RuntimeRequest::Profile(_) => "profile",
            RuntimeRequest::Batch(_) => "batch",
            RuntimeRequest::Admin(_) => "admin",
            RuntimeRequest::Select(_) => "select",
        })
        .collect::<Vec<_>>();

    assert_eq!(mapped, ["schema", "node", "edge", "query", "batch"]);
}

#[tokio::test]
async fn generated_proto_schema_request_executes_through_runtime_dispatcher() {
    let mut state = SessionState::new();

    let generated = DefineNodeRequest {
        name: "User".into(),
        id_field: "userId".into(),
        fields: vec![FieldSpec {
            name: "name".into(),
            value_type: FieldValueType::String as i32,
            required: true,
        }],
    };
    let request = ServiceRequest::DefineNode(generated.try_into().unwrap());

    let outcome = request.execute(&mut state).await.unwrap();

    assert!(matches!(
        outcome.response,
        RuntimeResponse::Schema(SchemaResponse::DefineNode(model))
            if model.name == "User" && model.fields[0].name == "name"
    ));
    assert!(matches!(
        outcome.durable_ops.as_slice(),
        [DurableOperation::RegisterNodeModel { model }] if model.name == "User"
    ));
}

#[tokio::test]
async fn generated_proto_batch_request_executes_existing_runtime_batch_path() {
    let mut state = SessionState::new();

    let generated = proto::BatchRequest {
        atomic: true,
        allow_deletes: false,
        response_mode: proto::BatchResponseMode::Detailed as i32,
        ops: vec![
            proto::BatchOperation {
                op: Some(proto::batch_operation::Op::SchemaDefineNode(
                    proto::DefineNodeRequest {
                        name: "User".into(),
                        id_field: "userId".into(),
                        fields: vec![proto::FieldSpec {
                            name: "name".into(),
                            value_type: proto::FieldValueType::String as i32,
                            required: true,
                        }],
                    },
                )),
            },
            proto::BatchOperation {
                op: Some(proto::batch_operation::Op::NodeCreate(
                    proto::BatchNodeCreate {
                        model: "User".into(),
                        props: Some(proto_property_map([(
                            "name",
                            proto::property_value::Kind::StringValue("Ada".into()),
                        )])),
                        local_ref: Some("ada".into()),
                    },
                )),
            },
        ],
    };
    let request = svc::ServiceRequest::ApplyBatch(generated.try_into().unwrap());

    let outcome = request.execute(&mut state).await.unwrap();

    assert!(matches!(
        outcome.response,
        RuntimeResponse::Batch(batch)
            if batch.should_persist
                && batch.value["applied"] == json!(true)
                && batch.value["ids"][0]["ref"] == json!("ada")
    ));
    assert!(matches!(
        outcome.durable_ops.as_slice(),
        [DurableOperation::Batch { ops }] if ops.len() == 2
    ));
}

#[tokio::test]
async fn service_shaped_node_and_edge_requests_execute_through_runtime_dispatcher() {
    let mut state = SessionState::new();
    define_user_post_schema(&mut state).await;

    let user_outcome = svc::ServiceRequest::CreateNode(svc::NodeCreateRequest {
        model: "User".into(),
        props: property_map([("name", svc::PropertyValue::String("Ada".into()))]),
    })
    .execute(&mut state)
    .await
    .unwrap();
    let RuntimeResponse::Node(grm_rs::NodeResponse::Create(user)) = user_outcome.response else {
        panic!("expected node create response");
    };
    assert!(matches!(
        user_outcome.durable_ops.as_slice(),
        [DurableOperation::UpsertNode { node }] if node.id == user.id
    ));

    let post_outcome = svc::ServiceRequest::CreateNode(svc::NodeCreateRequest {
        model: "Post".into(),
        props: property_map([]),
    })
    .execute(&mut state)
    .await
    .unwrap();
    let RuntimeResponse::Node(grm_rs::NodeResponse::Create(post)) = post_outcome.response else {
        panic!("expected node create response");
    };

    let edge_outcome = svc::ServiceRequest::CreateEdge(svc::EdgeCreateRequest {
        model: "Authored".into(),
        from: user.id,
        to: post.id,
        props: property_map([("year", svc::PropertyValue::Int(2026))]),
    })
    .execute(&mut state)
    .await
    .unwrap();

    assert!(matches!(
        edge_outcome.response,
        RuntimeResponse::Edge(grm_rs::EdgeResponse::Create(edge))
            if edge.from == user.id && edge.to == post.id
    ));
    assert!(matches!(
        edge_outcome.durable_ops.as_slice(),
        [DurableOperation::UpsertRel { rel }] if rel.rel_type == "Authored"
    ));

    let found = svc::ServiceRequest::FindEdges(svc::EdgeFindRequest {
        model: "Authored".into(),
        predicates: Vec::new(),
        order: Vec::new(),
        limit: None,
        offset: None,
        id: None,
        from: Some(user.id),
        to: Some(post.id),
    })
    .execute(&mut state)
    .await
    .unwrap();
    assert!(matches!(
        found.response,
        RuntimeResponse::Edge(grm_rs::EdgeResponse::Find(found))
            if found.model == "Authored" && found.edges.len() == 1
    ));
    assert!(found.durable_ops.is_empty());
}

#[tokio::test]
async fn service_shaped_unsupported_request_returns_explicit_runtime_error() {
    let mut state = SessionState::new();

    let err = svc::ServiceRequest::Query(svc::QueryRequest {
        query: svc::Query::Traversal(svc::TraversalRequest {
            root: svc::NodeFindShape {
                model: "User".into(),
                predicates: Vec::new(),
                end_predicates: Vec::new(),
                edge_predicates: Vec::new(),
                traversals: Vec::new(),
                order: Vec::new(),
                limit: None,
                offset: None,
                id: None,
                return_mode: None,
            },
        }),
    })
    .execute(&mut state)
    .await
    .unwrap_err();

    assert!(matches!(err, grm_rs::GrmError::NotSupported(_)));
    assert!(err.to_string().contains("traversal query requests yet"));
}

#[tokio::test]
async fn in_process_workspace_service_executes_generated_requests_against_handle() {
    let mut service = svc::InProcessWorkspaceService::new();
    let created = service
        .create_workspace(
            proto::WorkspaceCreateRequest {
                mode: proto::WorkspaceCreateMode::InMemory as i32,
                workspace: None,
                format: proto::DurabilityFormat::Json as i32,
                format_version: 0,
            }
            .try_into()
            .unwrap(),
        )
        .unwrap();
    let generated_created: proto::WorkspaceCreateResponse = created.clone().into();
    assert_eq!(generated_created.handle.unwrap().id, created.handle.id);
    assert!(!created.handle.id.is_empty());

    let generated_schema = proto::DefineNodeRequest {
        name: "User".into(),
        id_field: "userId".into(),
        fields: vec![proto::FieldSpec {
            name: "name".into(),
            value_type: proto::FieldValueType::String as i32,
            required: true,
        }],
    };
    let schema_response = service
        .execute_runtime(
            proto::WorkspaceRuntimeRequest {
                handle: Some(created.handle.clone().into()),
                request: Some(proto::RuntimeRequest {
                    request: Some(proto::runtime_request::Request::DefineNode(
                        generated_schema,
                    )),
                }),
                idempotency_key: String::new(),
            }
            .try_into()
            .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(schema_response.handle, created.handle);
    assert!(matches!(
        schema_response.response,
        RuntimeResponse::Schema(grm_rs::SchemaResponse::DefineNode(ref model))
            if model.name == "User"
    ));
    assert!(matches!(
        schema_response.durable_operations.as_slice(),
        [DurableOperation::RegisterNodeModel { model }] if model.name == "User"
    ));
    let generated_schema_response: proto::WorkspaceRuntimeResponse =
        schema_response.try_into().unwrap();
    assert!(matches!(
        generated_schema_response
            .response
            .and_then(|response| response.response),
        Some(proto::runtime_response::Response::DefineNode(response))
            if response.model.as_ref().unwrap().name == "User"
                && response.durability.as_ref().unwrap().has_durable_mutation
    ));

    let generated_batch = proto::BatchRequest {
        atomic: true,
        allow_deletes: false,
        response_mode: proto::BatchResponseMode::Detailed as i32,
        ops: vec![proto::BatchOperation {
            op: Some(proto::batch_operation::Op::NodeCreate(
                proto::BatchNodeCreate {
                    model: "User".into(),
                    props: Some(proto_property_map([(
                        "name",
                        proto::property_value::Kind::StringValue("Ada".into()),
                    )])),
                    local_ref: Some("ada".into()),
                },
            )),
        }],
    };
    let batch_response = service
        .execute_runtime(
            proto::WorkspaceRuntimeRequest {
                handle: Some(created.handle.clone().into()),
                request: Some(proto::RuntimeRequest {
                    request: Some(proto::runtime_request::Request::ApplyBatch(generated_batch)),
                }),
                idempotency_key: String::new(),
            }
            .try_into()
            .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(batch_response.handle, created.handle);
    assert!(matches!(
        batch_response.response,
        RuntimeResponse::Batch(ref batch)
            if batch.value["applied"] == json!(true)
                && batch.value["ids"][0]["ref"] == json!("ada")
    ));
    assert!(matches!(
        batch_response.durable_operations.as_slice(),
        [DurableOperation::UpsertNode { node }] if node.labels.iter().any(|label| label == "User")
    ));
    let generated_batch_response: proto::WorkspaceRuntimeResponse =
        batch_response.try_into().unwrap();
    assert!(matches!(
        generated_batch_response
            .response
            .and_then(|response| response.response),
        Some(proto::runtime_response::Response::ApplyBatch(response))
            if response.applied
                && response.ids[0].local_ref.as_deref() == Some("ada")
                && response.durability.as_ref().unwrap().durable_op_count == 1
    ));
}

#[tokio::test]
async fn in_process_workspace_service_reopens_closed_loop_snapshot_by_handle() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("workspace.json");
    let mut service = svc::InProcessWorkspaceService::new();
    let created = service
        .create_workspace(svc::WorkspaceCreateRequest {
            mode: svc::WorkspaceCreateMode::InMemory,
            workspace: None,
            format: svc::DurabilityFormat::Json,
            format_version: 0,
        })
        .unwrap();

    service
        .execute_runtime(svc::WorkspaceRuntimeRequest {
            handle: created.handle.clone(),
            request: svc::ServiceRequest::DefineNode(svc::DefineNodeRequest {
                name: "User".into(),
                id_field: "userId".into(),
                fields: vec![svc::FieldSpec {
                    name: "email".into(),
                    value_type: svc::FieldValueType::String,
                    required: false,
                }],
            }),
            idempotency_key: None,
        })
        .await
        .unwrap();
    service
        .execute_runtime(svc::WorkspaceRuntimeRequest {
            handle: created.handle.clone(),
            request: create_user_request("Ada"),
            idempotency_key: None,
        })
        .await
        .unwrap();
    let snapshot = service
        .save_workspace_to_local_snapshot(
            &created.handle,
            svc::LocalWorkspaceSnapshotRequest {
                format: svc::DurabilityFormat::Json,
                path: path.clone(),
            },
        )
        .unwrap();
    let closed = service
        .close_workspace(
            proto::WorkspaceCloseRequest {
                handle: Some(created.handle.clone().into()),
            }
            .try_into()
            .unwrap(),
        )
        .unwrap();
    let generated_closed: proto::WorkspaceCloseResponse = closed.into();
    assert_eq!(generated_closed.handle.unwrap().id, created.handle.id);

    let opened = service
        .open_workspace(
            proto::WorkspaceOpenRequest {
                snapshot: Some(snapshot.into()),
                workspace: None,
                format: proto::DurabilityFormat::Json as i32,
            }
            .try_into()
            .unwrap(),
        )
        .unwrap();
    let generated_opened: proto::WorkspaceOpenResponse = opened.clone().into();
    assert_eq!(generated_opened.handle.unwrap().id, opened.handle.id);
    assert_ne!(opened.handle, created.handle);

    let reopened = service.workspace(&opened.handle).unwrap();
    let model = reopened.state().model("User").unwrap();
    assert_eq!(model.origin, grm_rs::RuntimeSchemaOrigin::Declared);
    assert!(model.field("email").is_some());
    assert_workspace_users(reopened, ["Ada"]).await;

    service
        .execute_runtime(svc::WorkspaceRuntimeRequest {
            handle: opened.handle.clone(),
            request: create_user_request("Grace"),
            idempotency_key: None,
        })
        .await
        .unwrap();
    let snapshot = service
        .save_workspace_to_local_snapshot(
            &opened.handle,
            svc::LocalWorkspaceSnapshotRequest {
                format: svc::DurabilityFormat::Json,
                path,
            },
        )
        .unwrap();
    service
        .close_workspace(svc::WorkspaceCloseRequest {
            handle: opened.handle.clone(),
        })
        .unwrap();

    let reopened_again = service
        .open_workspace(svc::WorkspaceOpenRequest {
            snapshot: Some(snapshot),
            workspace: None,
            format: svc::DurabilityFormat::Json,
        })
        .unwrap();
    assert_ne!(reopened_again.handle, opened.handle);

    let reopened_again = service.workspace(&reopened_again.handle).unwrap();
    let model = reopened_again.state().model("User").unwrap();
    assert_eq!(model.origin, grm_rs::RuntimeSchemaOrigin::Declared);
    assert!(model.field("email").is_some());
    assert_workspace_users(reopened_again, ["Ada", "Grace"]).await;
}

#[tokio::test]
async fn in_process_workspace_service_returns_structured_errors() {
    let mut service = svc::InProcessWorkspaceService::new();
    let unknown = svc::WorkspaceHandle {
        id: "missing-workspace".into(),
    };

    let err = service
        .execute_runtime(svc::WorkspaceRuntimeRequest {
            handle: unknown.clone(),
            request: svc::ServiceRequest::SchemaList(svc::SchemaListRequest {}),
            idempotency_key: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        svc::WorkspaceServiceError::UnknownWorkspaceHandle { handle }
            if handle == unknown
    ));

    let err = service
        .unsupported_workspace_operation(svc::WorkspaceUnsupportedRequest {
            operation: svc::WorkspaceUnsupportedOperation::OpenLoopExternalInference,
        })
        .unwrap_err();
    assert!(matches!(
        err,
        svc::WorkspaceServiceError::UnsupportedWorkspaceOperation("open-loop external inference")
    ));
}

#[tokio::test]
async fn generated_grpc_client_executes_workspace_requests_over_local_transport() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service =
        svc::GrpcWorkspaceService::new(svc::ServiceSecurityConfig::anonymous_local()).into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let mut client = proto::grm_service_client::GrmServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();

    let created = client
        .create_workspace(proto::WorkspaceCreateRequest {
            mode: proto::WorkspaceCreateMode::InMemory as i32,
            workspace: None,
            format: proto::DurabilityFormat::Json as i32,
            format_version: 0,
        })
        .await
        .unwrap()
        .into_inner();
    let handle = created.handle.clone().unwrap();
    assert!(!handle.id.is_empty());

    let schema = client
        .execute_workspace(proto::WorkspaceRuntimeRequest {
            handle: Some(handle.clone()),
            request: Some(proto::RuntimeRequest {
                request: Some(proto::runtime_request::Request::DefineNode(
                    proto::DefineNodeRequest {
                        name: "User".into(),
                        id_field: "userId".into(),
                        fields: vec![proto::FieldSpec {
                            name: "name".into(),
                            value_type: proto::FieldValueType::String as i32,
                            required: true,
                        }],
                    },
                )),
            }),
            idempotency_key: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    assert!(matches!(
        schema.response.and_then(|response| response.response),
        Some(proto::runtime_response::Response::DefineNode(response))
            if response.model.as_ref().unwrap().name == "User"
    ));

    let batch = client
        .execute_workspace(proto::WorkspaceRuntimeRequest {
            handle: Some(handle.clone()),
            request: Some(proto::RuntimeRequest {
                request: Some(proto::runtime_request::Request::ApplyBatch(
                    proto::BatchRequest {
                        atomic: true,
                        allow_deletes: false,
                        response_mode: proto::BatchResponseMode::Detailed as i32,
                        ops: vec![proto::BatchOperation {
                            op: Some(proto::batch_operation::Op::NodeCreate(
                                proto::BatchNodeCreate {
                                    model: "User".into(),
                                    props: Some(proto_property_map([(
                                        "name",
                                        proto::property_value::Kind::StringValue("Ada".into()),
                                    )])),
                                    local_ref: Some("ada".into()),
                                },
                            )),
                        }],
                    },
                )),
            }),
            idempotency_key: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    assert!(matches!(
        batch.response.and_then(|response| response.response),
        Some(proto::runtime_response::Response::ApplyBatch(response))
            if response.applied && response.ids[0].local_ref.as_deref() == Some("ada")
    ));

    let missing = client
        .execute_workspace(proto::WorkspaceRuntimeRequest {
            handle: Some(proto::WorkspaceHandle {
                id: "missing-workspace".into(),
            }),
            request: Some(proto::RuntimeRequest {
                request: Some(proto::runtime_request::Request::SchemaList(
                    proto::SchemaListRequest {},
                )),
            }),
            idempotency_key: String::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(missing.code(), tonic::Code::NotFound);
    assert!(missing.message().contains("unknown workspace handle"));

    let unsupported = client
        .schema_list(proto::SchemaListRequest {})
        .await
        .unwrap_err();
    assert_eq!(unsupported.code(), tonic::Code::Unimplemented);
    assert!(unsupported.message().contains("ExecuteWorkspace"));

    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn workspace_client_executes_through_workspace_scope() {
    let temp = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = svc::GrpcWorkspaceService::with_local_workspace_root(
        temp.path(),
        svc::ServiceSecurityConfig::anonymous_local(),
    )
    .into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let workspace_ref = "workspace-client-smoke";
    let mut client = svc::GrpcWorkspaceClient::connect(
        format!("http://{addr}"),
        workspace_ref,
        svc::GrpcWorkspaceMode::Create,
    )
    .await
    .unwrap();
    assert_eq!(client.workspace_ref().id, workspace_ref);

    let defined = client
        .execute_proto(proto::runtime_request::Request::DefineNode(
            proto::DefineNodeRequest {
                name: "ClientUser".into(),
                id_field: "userId".into(),
                fields: vec![
                    proto::FieldSpec {
                        name: "name".into(),
                        value_type: proto::FieldValueType::String as i32,
                        required: true,
                    },
                    proto::FieldSpec {
                        name: "event_id".into(),
                        value_type: proto::FieldValueType::Uuid as i32,
                        required: true,
                    },
                ],
            },
        ))
        .await
        .unwrap();
    assert!(matches!(
        defined.response.and_then(|response| response.response),
        Some(proto::runtime_response::Response::DefineNode(response))
            if response.model.as_ref().unwrap().name == "ClientUser"
    ));

    let created = client
        .execute_proto(proto::runtime_request::Request::CreateNode(
            node_create_proto(
                "ClientUser",
                [
                    (
                        "name",
                        proto::property_value::Kind::StringValue("Ada".into()),
                    ),
                    (
                        "event_id",
                        proto::property_value::Kind::UuidValue(
                            "123e4567-e89b-12d3-a456-426614174000".into(),
                        ),
                    ),
                ],
            ),
        ))
        .await
        .unwrap();
    let node_id = created_node_id(created);
    assert!(temp.path().join(format!("{workspace_ref}.bin")).exists());
    assert!(!temp.path().join(format!("{workspace_ref}.json")).exists());
    client.close().await.unwrap();

    let mut reopened = svc::GrpcWorkspaceClient::connect(
        format!("http://{addr}"),
        workspace_ref,
        svc::GrpcWorkspaceMode::Open,
    )
    .await
    .unwrap();
    let found = reopened
        .execute_proto(proto::runtime_request::Request::FindNodes(
            find_nodes_by_id_proto("ClientUser", node_id),
        ))
        .await
        .unwrap();
    assert_eq!(node_string_props(found, "name"), vec!["Ada"]);

    let found = reopened
        .execute_proto(proto::runtime_request::Request::FindNodes(
            find_nodes_by_id_proto("ClientUser", node_id),
        ))
        .await
        .unwrap();
    assert_eq!(
        node_uuid_props(found, "event_id"),
        vec!["123e4567-e89b-12d3-a456-426614174000"]
    );

    reopened.close().await.unwrap();
    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn generated_grpc_create_rejects_existing_workspace_without_replacing_it() {
    let temp = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = svc::GrpcWorkspaceService::with_local_workspace_root(
        temp.path(),
        svc::ServiceSecurityConfig::anonymous_local(),
    )
    .into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let workspace = proto::WorkspaceRef {
        id: "existing-workspace".into(),
    };
    let mut client = proto::grm_service_client::GrmServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();
    let created = client
        .create_workspace(proto::WorkspaceCreateRequest {
            mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
            workspace: Some(workspace.clone()),
            format: proto::DurabilityFormat::Binary as i32,
            format_version: 0,
        })
        .await
        .unwrap()
        .into_inner();
    let handle = created.handle.unwrap();

    execute_workspace_proto(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(define_node_proto(
            "User",
            "userId",
            [("name", proto::FieldValueType::String, true)],
        )),
    )
    .await;
    execute_workspace_proto(
        &mut client,
        &handle,
        proto::runtime_request::Request::CreateNode(node_create_proto(
            "User",
            [(
                "name",
                proto::property_value::Kind::StringValue("Ada".into()),
            )],
        )),
    )
    .await;
    client
        .close_workspace(proto::WorkspaceCloseRequest {
            handle: Some(handle),
        })
        .await
        .unwrap();

    let error = client
        .create_workspace(proto::WorkspaceCreateRequest {
            mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
            workspace: Some(workspace.clone()),
            format: proto::DurabilityFormat::Json as i32,
            format_version: 0,
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), tonic::Code::AlreadyExists);
    assert_eq!(
        error.message(),
        "workspace 'existing-workspace' already exists; use open mode"
    );
    assert!(!error.message().contains(&temp.path().display().to_string()));
    assert!(temp.path().join("existing-workspace.bin").exists());
    assert!(!temp.path().join("existing-workspace.json").exists());

    let opened = client
        .open_workspace(proto::WorkspaceOpenRequest {
            workspace: Some(workspace),
            snapshot: None,
            format: proto::DurabilityFormat::Binary as i32,
        })
        .await
        .unwrap()
        .into_inner();
    let found = execute_workspace_proto(
        &mut client,
        &opened.handle.unwrap(),
        proto::runtime_request::Request::FindNodes(find_all_nodes_proto("User")),
    )
    .await;
    assert_eq!(node_string_props(found, "name"), vec!["Ada"]);

    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn ergonomic_workspace_client_routes_supported_operations_through_execute_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = svc::GrpcWorkspaceService::with_local_workspace_root(
        temp.path(),
        svc::ServiceSecurityConfig::anonymous_local(),
    )
    .into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let mut client = svc::GrpcWorkspaceClient::connect(
        format!("http://{addr}"),
        "ergonomic-client-smoke",
        svc::GrpcWorkspaceMode::Create,
    )
    .await
    .unwrap();
    client
        .define_node(grm_rs::DefineNodeRequest {
            name: "User".into(),
            id_field: "userId".into(),
            fields: vec![grm_rs::FieldSpec {
                name: "name".into(),
                value_type: grm_rs::FieldValueType::String,
                required: true,
            }],
        })
        .await
        .unwrap();
    client
        .define_node(grm_rs::DefineNodeRequest {
            name: "Post".into(),
            id_field: "postId".into(),
            fields: vec![grm_rs::FieldSpec {
                name: "title".into(),
                value_type: grm_rs::FieldValueType::String,
                required: true,
            }],
        })
        .await
        .unwrap();
    client
        .define_edge(grm_rs::DefineEdgeRequest {
            name: "Authored".into(),
            from_model: "User".into(),
            to_model: "Post".into(),
            id_field: "authoredId".into(),
            fields: vec![grm_rs::FieldSpec {
                name: "year".into(),
                value_type: grm_rs::FieldValueType::Int,
                required: true,
            }],
        })
        .await
        .unwrap();
    let created = client
        .create_node(grm_rs::NodeCreateRequest {
            model: "User".into(),
            props: [("name".into(), json!("Ada"))].into_iter().collect(),
        })
        .await
        .unwrap();
    let post = client
        .create_node(grm_rs::NodeCreateRequest {
            model: "Post".into(),
            props: [("title".into(), json!("Traversal"))].into_iter().collect(),
        })
        .await
        .unwrap();
    client
        .create_edge(grm_rs::EdgeCreateRequest {
            model: "Authored".into(),
            from: created.id,
            to: post.id,
            props: [("year".into(), json!(2026))].into_iter().collect(),
        })
        .await
        .unwrap();
    let found = client
        .find_nodes(grm_rs::NodeFindRequest {
            model: "User".into(),
            id: Some(created.id),
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(found.nodes.len(), 1);
    assert_eq!(found.nodes[0].props["name"], json!("Ada"));

    let traversed = client
        .find_nodes(grm_rs::NodeFindRequest {
            model: "User".into(),
            predicates: vec![grm_rs::PropertyPredicate {
                field: "name".into(),
                op: grm_rs::PredicateOp::Eq,
                value: json!("Ada"),
            }],
            traversals: vec![grm_rs::TraversalStepRequest {
                direction: grm_rs::TraversalDirection::Out,
                edge_model: Some("Authored".into()),
                end_model: "Post".into(),
            }],
            end_predicates: vec![grm_rs::PropertyPredicate {
                field: "title".into(),
                op: grm_rs::PredicateOp::Eq,
                value: json!("Traversal"),
            }],
            edge_predicates: vec![grm_rs::PropertyPredicate {
                field: "year".into(),
                op: grm_rs::PredicateOp::Eq,
                value: json!(2026),
            }],
            order: vec![grm_rs::OrderSpec {
                field: "title".into(),
                direction: grm_rs::OrderDirection::Asc,
            }],
            limit: Some(1),
            offset: Some(0),
            return_mode: Some(grm_rs::TraversalReturn::End),
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(traversed.nodes.len(), 1);
    assert_eq!(traversed.nodes[0].id, post.id);
    assert_eq!(traversed.nodes[0].props["title"], json!("Traversal"));

    let traversal_request = grm_rs::NodeFindRequest {
        model: "User".into(),
        predicates: vec![grm_rs::PropertyPredicate {
            field: "name".into(),
            op: grm_rs::PredicateOp::Eq,
            value: json!("Ada"),
        }],
        traversals: vec![grm_rs::TraversalStepRequest {
            direction: grm_rs::TraversalDirection::Out,
            edge_model: Some("Authored".into()),
            end_model: "Post".into(),
        }],
        end_predicates: vec![grm_rs::PropertyPredicate {
            field: "title".into(),
            op: grm_rs::PredicateOp::Eq,
            value: json!("Traversal"),
        }],
        return_mode: Some(grm_rs::TraversalReturn::End),
        ..Default::default()
    };
    let explain = client
        .explain(grm_rs::ExplainRequest {
            query: grm_rs::QueryRequest::NodeFind(traversal_request.clone()),
        })
        .await
        .unwrap();
    assert_eq!(explain.plan_kind, "node.find");
    assert!(explain.steps.iter().any(|step| step.contains("ExpandOut")));
    assert!(
        explain
            .indexes
            .iter()
            .any(|index| index == "system.edge.outgoing_adjacency")
    );

    let profile = client
        .profile(grm_rs::ProfileRequest {
            query: grm_rs::QueryRequest::NodeFind(traversal_request),
        })
        .await
        .unwrap();
    assert_eq!(profile.plan.as_ref().unwrap().plan_kind, "node.find");
    assert_eq!(profile.row_count, 1);
    assert!(profile.elapsed_micros > 0);

    let edge_explain = client
        .explain(grm_rs::ExplainRequest {
            query: grm_rs::QueryRequest::EdgeFind(grm_rs::EdgeFindRequest {
                model: "Authored".into(),
                from: Some(created.id),
                ..Default::default()
            }),
        })
        .await
        .unwrap();
    assert_eq!(edge_explain.plan_kind, "edge.find");
    assert!(
        edge_explain
            .steps
            .iter()
            .any(|step| step.contains("RelationshipEndpointSeek"))
    );

    let edge_return = client
        .find_node_results(grm_rs::NodeFindRequest {
            model: "User".into(),
            traversals: vec![grm_rs::TraversalStepRequest {
                direction: grm_rs::TraversalDirection::Out,
                edge_model: Some("Authored".into()),
                end_model: "Post".into(),
            }],
            return_mode: Some(grm_rs::TraversalReturn::Edge),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(edge_return.nodes.is_empty());
    assert_eq!(edge_return.edges.len(), 1);
    assert_eq!(edge_return.edges[0].rel_type, "Authored");
    assert_eq!(edge_return.edges[0].from, created.id);
    assert_eq!(edge_return.edges[0].to, post.id);
    assert_eq!(edge_return.edges[0].props["year"], json!(2026));

    let node_only_edge_return = client
        .find_nodes(grm_rs::NodeFindRequest {
            model: "User".into(),
            traversals: vec![grm_rs::TraversalStepRequest {
                direction: grm_rs::TraversalDirection::Out,
                edge_model: Some("Authored".into()),
                end_model: "Post".into(),
            }],
            return_mode: Some(grm_rs::TraversalReturn::Edge),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(node_only_edge_return.to_string().contains("find_nodes"));

    let summary = client.summary().await.unwrap();
    assert_eq!(summary.node_count, 2);
    assert_eq!(summary.edge_count, 1);
    assert_eq!(summary.node_model_count, 2);
    assert_eq!(summary.edge_model_count, 1);
    assert_eq!(
        summary
            .node_counts
            .iter()
            .map(|count| (count.model.as_str(), count.count))
            .collect::<Vec<_>>(),
        vec![("Post", 1), ("User", 1)]
    );
    assert_eq!(
        summary
            .edge_counts
            .iter()
            .map(|count| (count.model.as_str(), count.count))
            .collect::<Vec<_>>(),
        vec![("Authored", 1)]
    );
    assert!(temp.path().join("ergonomic-client-smoke.bin").exists());

    client.close().await.unwrap();
    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn workspace_client_accepts_explicit_json_workspace_format() {
    let temp = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = svc::GrpcWorkspaceService::with_local_workspace_root(
        temp.path(),
        svc::ServiceSecurityConfig::anonymous_local(),
    )
    .into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let workspace_ref = "workspace-client-json-smoke";
    let client = svc::GrpcWorkspaceClient::connect_with_format(
        format!("http://{addr}"),
        workspace_ref,
        svc::GrpcWorkspaceMode::Create,
        svc::DurabilityFormat::Json,
    )
    .await
    .unwrap();
    let mut client = client;
    client
        .execute_proto(proto::runtime_request::Request::DefineNode(
            proto::DefineNodeRequest {
                name: "JsonClientUser".into(),
                id_field: "userId".into(),
                fields: Vec::new(),
            },
        ))
        .await
        .unwrap();
    client.close().await.unwrap();

    assert!(temp.path().join(format!("{workspace_ref}.json")).exists());
    assert!(!temp.path().join(format!("{workspace_ref}.bin")).exists());

    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn generated_grpc_client_reopens_binary_autocommitted_workspace_without_manual_save() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = proto::WorkspaceRef {
        id: "grpc_parity_workspace".into(),
    };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = svc::GrpcWorkspaceService::with_local_workspace_root(
        temp.path(),
        svc::ServiceSecurityConfig::anonymous_local(),
    )
    .into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let mut client = proto::grm_service_client::GrmServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();

    let direct = client
        .define_node(proto::DefineNodeRequest {
            name: "DirectOnly".into(),
            id_field: "directOnlyId".into(),
            fields: Vec::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(direct.code(), tonic::Code::Unimplemented);
    assert!(direct.message().contains("ExecuteWorkspace"));

    let direct = client
        .create_node(proto::NodeCreateRequest {
            model: "DirectOnly".into(),
            props: None,
        })
        .await
        .unwrap_err();
    assert_eq!(direct.code(), tonic::Code::Unimplemented);
    assert!(direct.message().contains("ExecuteWorkspace"));

    let direct = client
        .apply_batch(proto::BatchRequest {
            atomic: true,
            allow_deletes: false,
            response_mode: proto::BatchResponseMode::Detailed as i32,
            ops: Vec::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(direct.code(), tonic::Code::Unimplemented);
    assert!(direct.message().contains("ExecuteWorkspace"));

    let direct = client.summary(proto::SummaryRequest {}).await.unwrap_err();
    assert_eq!(direct.code(), tonic::Code::Unimplemented);
    assert!(direct.message().contains("ExecuteWorkspace"));

    let created = client
        .create_workspace(proto::WorkspaceCreateRequest {
            mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
            workspace: Some(workspace.clone()),
            format: proto::DurabilityFormat::Binary as i32,
            format_version: 0,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(created.workspace.as_ref(), Some(&workspace));
    let opened_handle = created.handle.unwrap();
    assert!(!opened_handle.id.is_empty());
    assert!(temp.path().join("grpc_parity_workspace.bin").exists());
    assert!(!temp.path().join("grpc_parity_workspace.json").exists());

    execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::DefineNode(define_node_proto(
            "User",
            "userId",
            [("name", proto::FieldValueType::String, true)],
        )),
    )
    .await;
    execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::DefineNode(define_node_proto(
            "Post",
            "postId",
            [("title", proto::FieldValueType::String, true)],
        )),
    )
    .await;
    execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::DefineEdge(define_edge_proto(
            "Authored",
            "User",
            "Post",
            "authoredId",
            [("year", proto::FieldValueType::Int, false)],
        )),
    )
    .await;

    let ada = created_node_id(
        execute_workspace_proto(
            &mut client,
            &opened_handle,
            proto::runtime_request::Request::CreateNode(node_create_proto(
                "User",
                [(
                    "name",
                    proto::property_value::Kind::StringValue("Ada".into()),
                )],
            )),
        )
        .await,
    );
    let post = created_node_id(
        execute_workspace_proto(
            &mut client,
            &opened_handle,
            proto::runtime_request::Request::CreateNode(node_create_proto(
                "Post",
                [(
                    "title",
                    proto::property_value::Kind::StringValue("Parity notes".into()),
                )],
            )),
        )
        .await,
    );
    execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::UpdateNode(node_update_proto(
            "User",
            ada,
            [(
                "name",
                proto::property_value::Kind::StringValue("Ada Lovelace".into()),
            )],
        )),
    )
    .await;
    let found = execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::FindNodes(find_nodes_by_id_proto("User", ada)),
    )
    .await;
    assert_eq!(node_string_props(found, "name"), vec!["Ada Lovelace"]);

    let authored = created_edge_id(
        execute_workspace_proto(
            &mut client,
            &opened_handle,
            proto::runtime_request::Request::CreateEdge(edge_create_proto(
                "Authored",
                ada,
                post,
                [("year", proto::property_value::Kind::IntValue(2026))],
            )),
        )
        .await,
    );
    execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::UpdateEdge(edge_update_proto(
            "Authored",
            authored,
            [("year", proto::property_value::Kind::IntValue(2027))],
        )),
    )
    .await;
    let found = execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::FindEdges(find_edges_by_id_proto("Authored", authored)),
    )
    .await;
    assert_eq!(edge_int_props(found, "year"), vec![2027]);

    let traversal_shape = proto::NodeFindShape {
        model: "User".into(),
        predicates: vec![proto_predicate(
            "name",
            proto::property_value::Kind::StringValue("Ada Lovelace".into()),
        )],
        end_predicates: vec![proto_predicate(
            "title",
            proto::property_value::Kind::StringValue("Parity notes".into()),
        )],
        edge_predicates: vec![proto_predicate(
            "year",
            proto::property_value::Kind::IntValue(2027),
        )],
        traversals: vec![proto::TraversalStep {
            direction: proto::TraversalDirection::Out as i32,
            edge_model: Some("Authored".into()),
            end_model: "Post".into(),
        }],
        order: Vec::new(),
        limit: None,
        offset: None,
        id: None,
        return_mode: Some(proto::TraversalReturn::End as i32),
    };
    let explain = execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::Explain(proto::ExplainRequest {
            query: Some(proto::QueryRequest {
                query: Some(proto::query_request::Query::NodeFind(
                    traversal_shape.clone(),
                )),
            }),
        }),
    )
    .await;
    let Some(proto::runtime_response::Response::Explain(explain)) =
        explain.response.and_then(|response| response.response)
    else {
        panic!("expected workspace explain response");
    };
    assert_eq!(explain.plan_kind, "node.find");
    assert!(explain.steps.iter().any(|step| step.contains("ExpandOut")));

    let profile = execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::Profile(proto::ProfileRequest {
            query: Some(proto::QueryRequest {
                query: Some(proto::query_request::Query::NodeFind(traversal_shape)),
            }),
        }),
    )
    .await;
    let Some(proto::runtime_response::Response::Profile(profile)) =
        profile.response.and_then(|response| response.response)
    else {
        panic!("expected workspace profile response");
    };
    assert_eq!(profile.plan.as_ref().unwrap().plan_kind, "node.find");
    assert_eq!(profile.row_count, 1);

    let temporary_user = created_node_id(
        execute_workspace_proto(
            &mut client,
            &opened_handle,
            proto::runtime_request::Request::CreateNode(node_create_proto(
                "User",
                [(
                    "name",
                    proto::property_value::Kind::StringValue("Temporary User".into()),
                )],
            )),
        )
        .await,
    );
    let temporary_post = created_node_id(
        execute_workspace_proto(
            &mut client,
            &opened_handle,
            proto::runtime_request::Request::CreateNode(node_create_proto(
                "Post",
                [(
                    "title",
                    proto::property_value::Kind::StringValue("Temporary Post".into()),
                )],
            )),
        )
        .await,
    );
    let temporary_edge = created_edge_id(
        execute_workspace_proto(
            &mut client,
            &opened_handle,
            proto::runtime_request::Request::CreateEdge(edge_create_proto(
                "Authored",
                temporary_user,
                temporary_post,
                [("year", proto::property_value::Kind::IntValue(2026))],
            )),
        )
        .await,
    );
    execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::DeleteEdge(proto::EdgeDeleteRequest {
            model: "Authored".into(),
            id: temporary_edge,
        }),
    )
    .await;
    execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::DeleteNode(proto::NodeDeleteRequest {
            model: "User".into(),
            id: temporary_user,
        }),
    )
    .await;
    execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::DeleteNode(proto::NodeDeleteRequest {
            model: "Post".into(),
            id: temporary_post,
        }),
    )
    .await;
    let found = execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::FindEdges(find_edges_by_id_proto(
            "Authored",
            temporary_edge,
        )),
    )
    .await;
    assert!(edge_int_props(found, "year").is_empty());

    let batch = execute_workspace_proto(
        &mut client,
        &opened_handle,
        proto::runtime_request::Request::ApplyBatch(proto::BatchRequest {
            atomic: true,
            allow_deletes: false,
            response_mode: proto::BatchResponseMode::Detailed as i32,
            ops: vec![
                proto::BatchOperation {
                    op: Some(proto::batch_operation::Op::SchemaDefineNode(
                        define_node_proto(
                            "Tag",
                            "tagId",
                            [("label", proto::FieldValueType::String, true)],
                        ),
                    )),
                },
                proto::BatchOperation {
                    op: Some(proto::batch_operation::Op::SchemaDefineEdge(
                        define_edge_proto("Tagged", "User", "Tag", "taggedId", []),
                    )),
                },
                proto::BatchOperation {
                    op: Some(proto::batch_operation::Op::NodeCreate(
                        proto::BatchNodeCreate {
                            model: "Tag".into(),
                            props: Some(proto_property_map([(
                                "label",
                                proto::property_value::Kind::StringValue("service".into()),
                            )])),
                            local_ref: Some("service-tag".into()),
                        },
                    )),
                },
                proto::BatchOperation {
                    op: Some(proto::batch_operation::Op::EdgeCreate(
                        proto::BatchEdgeCreate {
                            model: "Tagged".into(),
                            from: Some(proto::BatchEndpoint {
                                endpoint: Some(proto::batch_endpoint::Endpoint::Id(ada)),
                            }),
                            to: Some(proto::BatchEndpoint {
                                endpoint: Some(proto::batch_endpoint::Endpoint::LocalRef(
                                    "service-tag".into(),
                                )),
                            }),
                            props: None,
                        },
                    )),
                },
            ],
        }),
    )
    .await;
    assert!(matches!(
        batch.response.and_then(|response| response.response),
        Some(proto::runtime_response::Response::ApplyBatch(response))
            if response.applied
                && response.ids.iter().any(|id| id.local_ref.as_deref() == Some("service-tag"))
                && response.durability.as_ref().unwrap().has_durable_mutation
    ));

    client
        .close_workspace(proto::WorkspaceCloseRequest {
            handle: Some(opened_handle),
        })
        .await
        .unwrap();

    let reopened = client
        .open_workspace(proto::WorkspaceOpenRequest {
            snapshot: None,
            workspace: Some(workspace.clone()),
            format: proto::DurabilityFormat::Binary as i32,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(reopened.workspace.as_ref(), Some(&workspace));
    let reopened_handle = reopened.handle.unwrap();

    let grace = created_node_id(
        execute_workspace_proto(
            &mut client,
            &reopened_handle,
            proto::runtime_request::Request::CreateNode(node_create_proto(
                "User",
                [(
                    "name",
                    proto::property_value::Kind::StringValue("Grace Hopper".into()),
                )],
            )),
        )
        .await,
    );
    assert_ne!(grace, ada);

    let users = execute_workspace_proto(
        &mut client,
        &reopened_handle,
        proto::runtime_request::Request::FindNodes(find_all_nodes_proto("User")),
    )
    .await;
    assert_eq!(
        sorted(node_string_props(users, "name")),
        vec!["Ada Lovelace", "Grace Hopper"]
    );
    let posts = execute_workspace_proto(
        &mut client,
        &reopened_handle,
        proto::runtime_request::Request::FindNodes(find_all_nodes_proto("Post")),
    )
    .await;
    assert_eq!(node_string_props(posts, "title"), vec!["Parity notes"]);
    let edges = execute_workspace_proto(
        &mut client,
        &reopened_handle,
        proto::runtime_request::Request::FindEdges(find_edges_by_id_proto("Authored", authored)),
    )
    .await;
    assert_eq!(edge_int_props(edges, "year"), vec![2027]);
    let tags = execute_workspace_proto(
        &mut client,
        &reopened_handle,
        proto::runtime_request::Request::FindNodes(find_all_nodes_proto("Tag")),
    )
    .await;
    assert_eq!(node_string_props(tags, "label"), vec!["service"]);

    let schema = execute_workspace_proto(
        &mut client,
        &reopened_handle,
        proto::runtime_request::Request::SchemaList(proto::SchemaListRequest {}),
    )
    .await;
    let Some(proto::runtime_response::Response::SchemaList(schema)) =
        schema.response.and_then(|response| response.response)
    else {
        panic!("expected generated SchemaList response");
    };
    let node_models = schema
        .node_models
        .iter()
        .map(|model| model.name.as_str())
        .collect::<Vec<_>>();
    assert!(node_models.contains(&"User"));
    assert!(node_models.contains(&"Post"));
    assert!(node_models.contains(&"Tag"));
    let edge_models = schema
        .edge_models
        .iter()
        .map(|model| model.name.as_str())
        .collect::<Vec<_>>();
    assert!(edge_models.contains(&"Authored"));
    assert!(edge_models.contains(&"Tagged"));

    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

fn read_proto(relative: &str) -> String {
    fs::read_to_string(proto_root().join(relative))
        .unwrap_or_else(|err| panic!("failed to read {relative}: {err}"))
}

fn all_proto_text() -> String {
    proto_files()
        .map(|file| fs::read_to_string(file).expect("proto file should be readable"))
        .collect::<Vec<_>>()
        .join("\n")
}

async fn execute_workspace_proto(
    client: &mut proto::grm_service_client::GrmServiceClient<tonic::transport::Channel>,
    handle: &proto::WorkspaceHandle,
    request: proto::runtime_request::Request,
) -> proto::WorkspaceRuntimeResponse {
    client
        .execute_workspace(proto::WorkspaceRuntimeRequest {
            handle: Some(handle.clone()),
            request: Some(proto::RuntimeRequest {
                request: Some(request),
            }),
            idempotency_key: String::new(),
        })
        .await
        .unwrap()
        .into_inner()
}

fn define_node_proto<const N: usize>(
    name: &str,
    id_field: &str,
    fields: [(&str, proto::FieldValueType, bool); N],
) -> proto::DefineNodeRequest {
    proto::DefineNodeRequest {
        name: name.into(),
        id_field: id_field.into(),
        fields: fields
            .into_iter()
            .map(|(name, value_type, required)| proto::FieldSpec {
                name: name.into(),
                value_type: value_type as i32,
                required,
            })
            .collect(),
    }
}

fn define_edge_proto<const N: usize>(
    name: &str,
    from_model: &str,
    to_model: &str,
    id_field: &str,
    fields: [(&str, proto::FieldValueType, bool); N],
) -> proto::DefineEdgeRequest {
    proto::DefineEdgeRequest {
        name: name.into(),
        from_model: from_model.into(),
        to_model: to_model.into(),
        id_field: id_field.into(),
        fields: fields
            .into_iter()
            .map(|(name, value_type, required)| proto::FieldSpec {
                name: name.into(),
                value_type: value_type as i32,
                required,
            })
            .collect(),
    }
}

fn node_create_proto<const N: usize>(
    model: &str,
    props: [(&str, proto::property_value::Kind); N],
) -> proto::NodeCreateRequest {
    proto::NodeCreateRequest {
        model: model.into(),
        props: Some(proto_property_map(props)),
    }
}

fn node_update_proto<const N: usize>(
    model: &str,
    id: i64,
    props: [(&str, proto::property_value::Kind); N],
) -> proto::NodeUpdateRequest {
    proto::NodeUpdateRequest {
        model: model.into(),
        id,
        props: Some(proto_property_map(props)),
    }
}

fn edge_create_proto<const N: usize>(
    model: &str,
    from: i64,
    to: i64,
    props: [(&str, proto::property_value::Kind); N],
) -> proto::EdgeCreateRequest {
    proto::EdgeCreateRequest {
        model: model.into(),
        from,
        to,
        props: Some(proto_property_map(props)),
    }
}

fn edge_update_proto<const N: usize>(
    model: &str,
    id: i64,
    props: [(&str, proto::property_value::Kind); N],
) -> proto::EdgeUpdateRequest {
    proto::EdgeUpdateRequest {
        model: model.into(),
        id,
        props: Some(proto_property_map(props)),
    }
}

fn find_all_nodes_proto(model: &str) -> proto::NodeFindRequest {
    proto::NodeFindRequest {
        model: model.into(),
        predicates: Vec::new(),
        end_predicates: Vec::new(),
        edge_predicates: Vec::new(),
        traversals: Vec::new(),
        order: Vec::new(),
        limit: None,
        offset: None,
        id: None,
        return_mode: None,
    }
}

fn find_nodes_by_id_proto(model: &str, id: i64) -> proto::NodeFindRequest {
    proto::NodeFindRequest {
        id: Some(id),
        ..find_all_nodes_proto(model)
    }
}

fn find_edges_by_id_proto(model: &str, id: i64) -> proto::EdgeFindRequest {
    proto::EdgeFindRequest {
        model: model.into(),
        predicates: Vec::new(),
        order: Vec::new(),
        limit: None,
        offset: None,
        id: Some(id),
        from: None,
        to: None,
    }
}

fn proto_predicate(field: &str, value: proto::property_value::Kind) -> proto::PropertyPredicate {
    proto::PropertyPredicate {
        field: field.into(),
        op: proto::PredicateOp::Eq as i32,
        value: Some(proto::PropertyValue { kind: Some(value) }),
    }
}

fn created_node_id(response: proto::WorkspaceRuntimeResponse) -> i64 {
    match response.response.and_then(|response| response.response) {
        Some(proto::runtime_response::Response::CreateNode(response)) => response.node.unwrap().id,
        other => panic!("expected generated NodeCreate response, got {other:?}"),
    }
}

fn created_edge_id(response: proto::WorkspaceRuntimeResponse) -> i64 {
    match response.response.and_then(|response| response.response) {
        Some(proto::runtime_response::Response::CreateEdge(response)) => response.edge.unwrap().id,
        other => panic!("expected generated EdgeCreate response, got {other:?}"),
    }
}

fn node_string_props(response: proto::WorkspaceRuntimeResponse, field: &str) -> Vec<String> {
    let Some(proto::runtime_response::Response::FindNodes(response)) =
        response.response.and_then(|response| response.response)
    else {
        panic!("expected generated NodeFind response");
    };

    response
        .nodes
        .into_iter()
        .filter_map(|node| proto_string_prop(node.props, field))
        .collect()
}

fn node_uuid_props(response: proto::WorkspaceRuntimeResponse, field: &str) -> Vec<String> {
    let Some(proto::runtime_response::Response::FindNodes(response)) =
        response.response.and_then(|response| response.response)
    else {
        panic!("expected generated NodeFind response");
    };

    response
        .nodes
        .into_iter()
        .filter_map(|node| {
            node.props?
                .properties
                .into_iter()
                .find(|property| property.name == field)?
                .value?
                .kind
                .and_then(|kind| match kind {
                    proto::property_value::Kind::UuidValue(value) => Some(value),
                    _ => None,
                })
        })
        .collect()
}

fn edge_int_props(response: proto::WorkspaceRuntimeResponse, field: &str) -> Vec<i64> {
    let Some(proto::runtime_response::Response::FindEdges(response)) =
        response.response.and_then(|response| response.response)
    else {
        panic!("expected generated EdgeFind response");
    };

    response
        .edges
        .into_iter()
        .filter_map(|edge| proto_int_prop(edge.props, field))
        .collect()
}

fn proto_string_prop(props: Option<proto::PropertyMap>, field: &str) -> Option<String> {
    props?
        .properties
        .into_iter()
        .find(|property| property.name == field)
        .and_then(|property| property.value)
        .and_then(|value| match value.kind {
            Some(proto::property_value::Kind::StringValue(value)) => Some(value),
            _ => None,
        })
}

fn proto_int_prop(props: Option<proto::PropertyMap>, field: &str) -> Option<i64> {
    props?
        .properties
        .into_iter()
        .find(|property| property.name == field)
        .and_then(|property| property.value)
        .and_then(|value| match value.kind {
            Some(proto::property_value::Kind::IntValue(value)) => Some(value),
            _ => None,
        })
}

fn sorted(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values
}

fn message_body<'a>(proto: &'a str, message: &str) -> &'a str {
    let marker = format!("message {message} {{");
    let start = proto
        .find(&marker)
        .unwrap_or_else(|| panic!("missing message {message}"))
        + marker.len();
    let rest = &proto[start..];
    let end = rest
        .find("\n}")
        .unwrap_or_else(|| panic!("missing end for message {message}"));
    &rest[..end]
}

async fn define_user_post_schema(state: &mut SessionState) {
    for request in [
        svc::ServiceRequest::DefineNode(svc::DefineNodeRequest {
            name: "User".into(),
            id_field: "userId".into(),
            fields: vec![svc::FieldSpec {
                name: "name".into(),
                value_type: svc::FieldValueType::String,
                required: true,
            }],
        }),
        svc::ServiceRequest::DefineNode(svc::DefineNodeRequest {
            name: "Post".into(),
            id_field: "postId".into(),
            fields: Vec::new(),
        }),
        svc::ServiceRequest::DefineEdge(svc::DefineEdgeRequest {
            name: "Authored".into(),
            from_model: "User".into(),
            to_model: "Post".into(),
            id_field: "authoredId".into(),
            fields: vec![svc::FieldSpec {
                name: "year".into(),
                value_type: svc::FieldValueType::Int,
                required: true,
            }],
        }),
    ] {
        request.execute(state).await.unwrap();
    }
}

fn create_user_request(name: &str) -> svc::ServiceRequest {
    svc::ServiceRequest::CreateNode(svc::NodeCreateRequest {
        model: "User".into(),
        props: property_map([(
            "email",
            svc::PropertyValue::String(format!("{name}@example.test")),
        )]),
    })
}

async fn assert_workspace_users<const N: usize>(
    workspace: &grm_rs::Workspace,
    expected: [&str; N],
) {
    let users = workspace
        .state()
        .node_find_response(grm_rs::NodeFindRequest {
            model: "User".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut emails = users
        .nodes
        .iter()
        .map(|node| node.props["email"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    emails.sort();

    let mut expected = expected
        .into_iter()
        .map(|name| format!("{name}@example.test"))
        .collect::<Vec<_>>();
    expected.sort();
    assert_eq!(emails, expected);
}

fn property_map<const N: usize>(properties: [(&str, svc::PropertyValue); N]) -> svc::PropertyMap {
    svc::PropertyMap {
        properties: properties
            .into_iter()
            .map(|(name, value)| svc::Property {
                name: name.to_string(),
                value,
            })
            .collect(),
    }
}

fn proto_property_map<const N: usize>(
    properties: [(&str, proto::property_value::Kind); N],
) -> proto::PropertyMap {
    proto::PropertyMap {
        properties: properties
            .into_iter()
            .map(|(name, kind)| proto::Property {
                name: name.to_string(),
                value: Some(proto::PropertyValue { kind: Some(kind) }),
            })
            .collect(),
    }
}

fn local_create(id: &str, format_version: u32) -> proto::WorkspaceCreateRequest {
    proto::WorkspaceCreateRequest {
        mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
        workspace: Some(proto::WorkspaceRef { id: id.into() }),
        format: proto::DurabilityFormat::Binary as i32,
        format_version,
    }
}

fn migration_records(path: &std::path::Path) -> Vec<serde_json::Value> {
    let mut log = path.as_os_str().to_owned();
    log.push(".migrations.jsonl");
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn generated_grpc_create_chooses_the_storage_format_version() {
    let temp = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = svc::GrpcWorkspaceService::with_local_workspace_root(
        temp.path(),
        svc::ServiceSecurityConfig::anonymous_local(),
    )
    .into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });
    let mut client = proto::grm_service_client::GrmServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();

    // Version 0, the proto3 default: today's format, no migration.
    client
        .create_workspace(local_create("plain", 0))
        .await
        .unwrap();
    let plain = temp.path().join("plain.bin");
    assert_eq!(
        grm_rs::Workspace::load(grm_rs::DurabilityFormat::Binary, &plain)
            .unwrap()
            .storage_format(),
        &grm_rs::StorageFormat::V0
    );
    assert!(!temp.path().join("plain.bin.migrations.jsonl").exists());
    assert!(!temp.path().join("plain.bin.format-backups").exists());

    // Version 1: created at version 0, migrated in-process before it is served.
    let handle = client
        .create_workspace(local_create("versioned", 1))
        .await
        .unwrap()
        .into_inner()
        .handle
        .unwrap();
    let versioned = temp.path().join("versioned.bin");
    let records = migration_records(&versioned);
    assert_eq!(records.len(), 2);
    assert_eq!(records[1]["status"], "verified");
    assert_eq!(records[1]["name"], "storage-format-0-to-1");
    assert_eq!(records[1]["operatorSource"], "unauthenticated");
    let migration = records[1]["migrationId"].as_str().unwrap().to_string();
    let expected = grm_rs::StorageFormat::V1 {
        migration: Some(migration.clone()),
    };
    assert_eq!(
        grm_rs::Workspace::load(grm_rs::DurabilityFormat::Binary, &versioned)
            .unwrap()
            .storage_format(),
        &expected
    );
    assert!(
        temp.path()
            .join("versioned.bin.format-backups")
            .join(&migration)
            .join("versioned.bin")
            .exists()
    );
    // It serves writes, which stay version 1.
    execute_workspace_proto(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(define_node_proto(
            "User",
            "userId",
            [("name", proto::FieldValueType::String, true)],
        )),
    )
    .await;
    client
        .close_workspace(proto::WorkspaceCloseRequest {
            handle: Some(handle),
        })
        .await
        .unwrap();
    let reopened = client
        .open_workspace(proto::WorkspaceOpenRequest {
            workspace: Some(proto::WorkspaceRef {
                id: "versioned".into(),
            }),
            snapshot: None,
            format: proto::DurabilityFormat::Binary as i32,
        })
        .await
        .unwrap()
        .into_inner()
        .handle
        .unwrap();
    client
        .close_workspace(proto::WorkspaceCloseRequest {
            handle: Some(reopened),
        })
        .await
        .unwrap();
    let loaded = grm_rs::Workspace::load(grm_rs::DurabilityFormat::Binary, &versioned).unwrap();
    assert_eq!(loaded.storage_format(), &expected);
    assert_eq!(loaded.state().model_list().len(), 1);

    // The migration log alone is enough for create to refuse the name.
    for leftover in ["versioned.bin", "versioned.bin.bak", "versioned.bin.log"] {
        let _ = fs::remove_file(temp.path().join(leftover));
    }
    let error = client
        .create_workspace(local_create("versioned", 0))
        .await
        .unwrap_err();
    assert_eq!(error.code(), tonic::Code::AlreadyExists);

    // Version 2 does not exist.
    let error = client
        .create_workspace(local_create("future", 2))
        .await
        .unwrap_err();
    assert_eq!(error.code(), tonic::Code::InvalidArgument);
    assert!(
        error.message().contains("storage format version 2"),
        "{}",
        error.message()
    );
    assert!(!temp.path().join("future.bin").exists());

    // An in-memory workspace has no storage format.
    for format_version in [1, 2] {
        let error = client
            .create_workspace(proto::WorkspaceCreateRequest {
                mode: proto::WorkspaceCreateMode::InMemory as i32,
                workspace: None,
                format: proto::DurabilityFormat::Binary as i32,
                format_version,
            })
            .await
            .unwrap_err();
        assert_eq!(error.code(), tonic::Code::InvalidArgument);
    }
    client
        .create_workspace(proto::WorkspaceCreateRequest {
            mode: proto::WorkspaceCreateMode::InMemory as i32,
            workspace: None,
            format: proto::DurabilityFormat::Binary as i32,
            format_version: 0,
        })
        .await
        .unwrap();

    // A client-asserted actor is recorded as claimed, not verified.
    let mut request = tonic::Request::new(local_create("asserted", 1));
    request
        .metadata_mut()
        .insert(svc::GRM_ACTOR_ID_METADATA, "agent-7".parse().unwrap());
    client.create_workspace(request).await.unwrap();
    let records = migration_records(&temp.path().join("asserted.bin"));
    assert_eq!(records[1]["operator"], "agent-7");
    assert_eq!(records[1]["operatorSource"], "claimed");

    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

/// The lines of a message body that declare a field or a oneof arm.
fn declared_fields(body: &str) -> Vec<&str> {
    body.lines()
        .map(str::trim)
        .filter(|line| line.contains(" = ") && !line.starts_with("//"))
        .collect()
}

#[test]
fn select_is_an_additive_typed_arm_of_the_workspace_execute_path() {
    let workspace = read_proto("grm/service/v1/workspace.proto");

    // Every arm that existed before select keeps its name and number, and
    // select takes a number none of them had.
    let request = declared_fields(message_body(&workspace, "RuntimeRequest"));
    assert_eq!(
        request,
        [
            "DefineNodeRequest define_node = 1;",
            "DefineEdgeRequest define_edge = 2;",
            "SchemaListRequest schema_list = 3;",
            "NodeCreateRequest create_node = 4;",
            "NodeUpdateRequest update_node = 5;",
            "NodeDeleteRequest delete_node = 6;",
            "NodeFindRequest find_nodes = 7;",
            "EdgeCreateRequest create_edge = 8;",
            "EdgeUpdateRequest update_edge = 9;",
            "EdgeDeleteRequest delete_edge = 10;",
            "EdgeFindRequest find_edges = 11;",
            "QueryRequest query = 12;",
            "ExplainRequest explain = 13;",
            "ProfileRequest profile = 14;",
            "BatchRequest apply_batch = 15;",
            "IndexListRequest index_list = 16;",
            "SummaryRequest summary = 17;",
            "SaveRequest save = 18;",
            "LoadRequest load = 19;",
            "ExportRequest export = 20;",
            "ImportRequest import = 21;",
            "SelectRequest select = 22;",
        ]
    );
    let response = declared_fields(message_body(&workspace, "RuntimeResponse"));
    assert_eq!(
        response,
        [
            "DefineNodeResponse define_node = 1;",
            "DefineEdgeResponse define_edge = 2;",
            "SchemaListResponse schema_list = 3;",
            "NodeCreateResponse create_node = 4;",
            "NodeUpdateResponse update_node = 5;",
            "NodeDeleteResponse delete_node = 6;",
            "NodeFindResponse find_nodes = 7;",
            "EdgeCreateResponse create_edge = 8;",
            "EdgeUpdateResponse update_edge = 9;",
            "EdgeDeleteResponse delete_edge = 10;",
            "EdgeFindResponse find_edges = 11;",
            "QueryResponse query = 12;",
            "ExplainResponse explain = 13;",
            "ProfileResponse profile = 14;",
            "BatchResponse apply_batch = 15;",
            "IndexListResponse index_list = 16;",
            "SummaryResponse summary = 17;",
            "SelectResponse select = 22;",
        ]
    );

    // The find's request and response are as they were.
    let query = read_proto("grm/service/v1/query.proto");
    assert_eq!(
        declared_fields(message_body(&query, "NodeFindShape")),
        [
            "string model = 1;",
            "repeated PropertyPredicate predicates = 2;",
            "repeated PropertyPredicate end_predicates = 3;",
            "repeated PropertyPredicate edge_predicates = 4;",
            "repeated TraversalStep traversals = 5;",
            "repeated OrderSpec order = 6;",
            "optional uint64 limit = 7;",
            "optional uint64 offset = 8;",
            "optional int64 id = 9;",
            "optional TraversalReturn return_mode = 10;",
        ]
    );
    assert_eq!(
        declared_fields(message_body(&query, "QueryResponse")),
        ["NodeSet nodes = 1;", "EdgeSet edges = 2;"]
    );

    // A select is data: names of models, positions, fields and columns, and
    // typed filter values. It has nowhere to put query text.
    assert_eq!(
        declared_fields(message_body(&query, "SelectRequest")),
        [
            "string model = 1;",
            "optional string alias = 2;",
            "optional int64 id = 3;",
            "repeated PropertyPredicate predicates = 4;",
            "repeated SelectStep steps = 5;",
            "repeated SelectColumn columns = 6;",
            "repeated SelectOrder order = 7;",
            "bool distinct = 8;",
            "optional uint64 limit = 9;",
            "optional uint64 offset = 10;",
            // Aggregation (ADR 0017, step 2) added this field and changed
            // none of the ten before it.
            "repeated SelectAggregate aggregates = 11;",
        ]
    );
    // An aggregate is data too: a function from a closed list and names.
    assert_eq!(
        declared_fields(message_body(&query, "SelectAggregate")),
        [
            "SelectAggregateFunction function = 1;",
            "optional string var = 2;",
            "optional string field = 3;",
            "optional string name = 4;",
        ]
    );
    let functions = query
        .split("enum SelectAggregateFunction {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect("the enum is declared")
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("SELECT_AGGREGATE_FUNCTION_"))
        .collect::<Vec<_>>();
    assert_eq!(
        functions,
        [
            "SELECT_AGGREGATE_FUNCTION_UNSPECIFIED = 0;",
            "SELECT_AGGREGATE_FUNCTION_COUNT = 1;",
            "SELECT_AGGREGATE_FUNCTION_COUNT_DISTINCT = 2;",
            "SELECT_AGGREGATE_FUNCTION_SUM = 3;",
            "SELECT_AGGREGATE_FUNCTION_MIN = 4;",
            "SELECT_AGGREGATE_FUNCTION_MAX = 5;",
            "SELECT_AGGREGATE_FUNCTION_AVG = 6;",
        ]
    );
    // The response is unchanged: an aggregate's value is a value cell.
    assert_eq!(
        declared_fields(message_body(&query, "SelectResponse")),
        [
            "repeated SelectColumnInfo columns = 1;",
            "repeated SelectRow rows = 2;",
        ]
    );
    assert_eq!(
        declared_fields(message_body(&query, "SelectStep")),
        [
            "TraversalDirection direction = 1;",
            "optional string edge_model = 2;",
            "string end_model = 3;",
            "optional string edge_alias = 4;",
            "optional string end_alias = 5;",
            "repeated PropertyPredicate edge_predicates = 6;",
            "repeated PropertyPredicate end_predicates = 7;",
        ]
    );
    assert_eq!(
        declared_fields(message_body(&query, "SelectColumn")),
        [
            "string var = 1;",
            "optional string field = 2;",
            "optional string name = 3;",
        ]
    );
    assert_eq!(
        declared_fields(message_body(&query, "SelectCell")),
        [
            "StoredNode node = 1;",
            "StoredEdge edge = 2;",
            "PropertyValue value = 3;",
            "SelectNull null = 4;",
        ]
    );
    // Select has no RPC of its own: it travels inside ExecuteWorkspace.
    assert!(!read_proto("grm/service/v1/service.proto").contains("Select"));
}

#[tokio::test]
async fn service_shaped_select_executes_through_runtime_dispatcher() {
    let mut state = SessionState::new();
    define_user_post_schema(&mut state).await;
    svc::ServiceRequest::CreateNode(svc::NodeCreateRequest {
        model: "User".into(),
        props: property_map([("name", svc::PropertyValue::String("Ada".into()))]),
    })
    .execute(&mut state)
    .await
    .unwrap();

    let request: ServiceRequest = proto::RuntimeRequest {
        request: Some(proto::runtime_request::Request::Select(
            proto::SelectRequest {
                model: "User".into(),
                columns: vec![proto::SelectColumn {
                    var: "root".into(),
                    field: Some("name".into()),
                    name: None,
                }],
                ..Default::default()
            },
        )),
    }
    .try_into()
    .unwrap();
    assert!(matches!(request, ServiceRequest::Select(_)));

    let outcome = request.execute(&mut state).await.unwrap();
    assert!(outcome.durable_ops.is_empty(), "a select writes nothing");
    let RuntimeResponse::Select(selected) = outcome.response else {
        panic!("expected a select response");
    };
    assert_eq!(selected.columns[0].name, "root.name");
    assert_eq!(
        selected.rows,
        vec![vec![grm_rs::SelectCell::Value(json!("Ada"))]]
    );
}

#[test]
fn workspace_create_format_version_is_an_additive_proto3_field() {
    let workspace = read_proto("grm/service/v1/workspace.proto");
    let body = message_body(&workspace, "WorkspaceCreateRequest");
    assert!(body.contains("uint32 format_version = 4;"), "{body}");
    // The default decodes to version 0, as old clients send it.
    let decoded: svc::WorkspaceCreateRequest = proto::WorkspaceCreateRequest {
        mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
        workspace: None,
        format: proto::DurabilityFormat::Binary as i32,
        ..Default::default()
    }
    .try_into()
    .unwrap();
    assert_eq!(decoded.format_version, 0);
}

#[tokio::test]
async fn generated_grpc_open_refuses_a_workspace_another_session_holds() {
    let temp = tempfile::tempdir().unwrap();
    // Another session, here in this test process, has the workspace open.
    let path = temp.path().join("held.bin");
    let mut held = grm_rs::Workspace::new();
    held.enable_autocommit(grm_rs::DurabilityFormat::Binary, &path)
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = svc::GrpcWorkspaceService::with_local_workspace_root(
        temp.path(),
        svc::ServiceSecurityConfig::anonymous_local(),
    )
    .into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });
    let mut client = proto::grm_service_client::GrmServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();
    let open = || proto::WorkspaceOpenRequest {
        snapshot: None,
        workspace: Some(proto::WorkspaceRef { id: "held".into() }),
        format: proto::DurabilityFormat::Binary as i32,
    };

    let error = client.open_workspace(open()).await.unwrap_err();
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    assert!(
        error.message().contains("workspace in use"),
        "{}",
        error.message()
    );
    assert!(
        !error.message().contains(&temp.path().display().to_string()),
        "no server path: {}",
        error.message()
    );

    drop(held);
    client.open_workspace(open()).await.unwrap();

    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

/// Issue #190: an end or edge filter picks the paths that match, and the
/// returned nodes or edges come from those paths. Session `a` links to grm-rs
/// (45 minutes) and then sygnal (15); session `b` links to grm-rs (60).
#[tokio::test]
async fn workspace_traversal_filters_pick_matching_paths() {
    let temp = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = svc::GrpcWorkspaceService::with_local_workspace_root(
        temp.path(),
        svc::ServiceSecurityConfig::anonymous_local(),
    )
    .into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let mut client = svc::GrpcWorkspaceClient::connect(
        format!("http://{addr}"),
        "traversal-filter-paths",
        svc::GrpcWorkspaceMode::Create,
    )
    .await
    .unwrap();

    let field = |name: &str, value_type| grm_rs::FieldSpec {
        name: name.into(),
        value_type,
        required: true,
    };
    client
        .define_node(grm_rs::DefineNodeRequest {
            name: "WorkSession".into(),
            id_field: "sessionId".into(),
            fields: vec![field("label", grm_rs::FieldValueType::String)],
        })
        .await
        .unwrap();
    client
        .define_node(grm_rs::DefineNodeRequest {
            name: "Project".into(),
            id_field: "projectId".into(),
            fields: vec![field("name", grm_rs::FieldValueType::String)],
        })
        .await
        .unwrap();
    client
        .define_edge(grm_rs::DefineEdgeRequest {
            name: "WORKED_ON".into(),
            from_model: "WorkSession".into(),
            to_model: "Project".into(),
            id_field: "workedOnId".into(),
            fields: vec![field("minutes", grm_rs::FieldValueType::Int)],
        })
        .await
        .unwrap();

    let mut node_ids = [0; 4];
    for (slot, (model, key, value)) in [
        ("WorkSession", "label", "a"),
        ("WorkSession", "label", "b"),
        ("Project", "name", "grm-rs"),
        ("Project", "name", "sygnal"),
    ]
    .into_iter()
    .enumerate()
    {
        node_ids[slot] = client
            .create_node(grm_rs::NodeCreateRequest {
                model: model.into(),
                props: [(key.to_string(), json!(value))].into_iter().collect(),
            })
            .await
            .unwrap()
            .id;
    }
    let [a, b, grm_rs_project, sygnal] = node_ids;
    for (from, to, minutes) in [
        (a, grm_rs_project, 45),
        (a, sygnal, 15),
        (b, grm_rs_project, 60),
    ] {
        client
            .create_edge(grm_rs::EdgeCreateRequest {
                model: "WORKED_ON".into(),
                from,
                to,
                props: [("minutes".to_string(), json!(minutes))]
                    .into_iter()
                    .collect(),
            })
            .await
            .unwrap();
    }

    let worked_on = |return_mode| grm_rs::NodeFindRequest {
        model: "WorkSession".into(),
        traversals: vec![grm_rs::TraversalStepRequest {
            direction: grm_rs::TraversalDirection::Out,
            edge_model: Some("WORKED_ON".into()),
            end_model: "Project".into(),
        }],
        return_mode: Some(return_mode),
        ..Default::default()
    };
    let predicate = |field: &str, op, value| grm_rs::PropertyPredicate {
        field: field.into(),
        op,
        value,
    };
    let ids = |nodes: Vec<grm_rs::StoredNode>| nodes.into_iter().map(|n| n.id).collect::<Vec<_>>();

    // `a` reaches sygnal on its second link.
    let mut root_by_end = worked_on(grm_rs::TraversalReturn::Root);
    root_by_end.end_predicates = vec![predicate("name", grm_rs::PredicateOp::Eq, json!("sygnal"))];
    let found = client.find_nodes(root_by_end).await.unwrap();
    assert_eq!(ids(found.nodes), [a]);

    // grm-rs is first reached by the 45 minute link, then by the 60 one.
    let mut end_by_edge = worked_on(grm_rs::TraversalReturn::End);
    end_by_edge.edge_predicates = vec![predicate("minutes", grm_rs::PredicateOp::Ge, json!(60))];
    let found = client.find_nodes(end_by_edge).await.unwrap();
    assert_eq!(ids(found.nodes), [grm_rs_project]);

    let mut root_by_edge = worked_on(grm_rs::TraversalReturn::Root);
    root_by_edge.edge_predicates = vec![predicate("minutes", grm_rs::PredicateOp::Le, json!(15))];
    let found = client.find_nodes(root_by_edge).await.unwrap();
    assert_eq!(ids(found.nodes), [a]);

    let mut edge_by_end = worked_on(grm_rs::TraversalReturn::Edge);
    edge_by_end.end_predicates = vec![predicate("name", grm_rs::PredicateOp::Eq, json!("sygnal"))];
    let found = client.find_node_results(edge_by_end).await.unwrap();
    assert!(found.nodes.is_empty());
    assert_eq!(found.edges.len(), 1);
    assert_eq!((found.edges[0].from, found.edges[0].to), (a, sygnal));

    // Paging counts the roots that passed the filter.
    let mut paged = worked_on(grm_rs::TraversalReturn::Root);
    paged.edge_predicates = vec![predicate("minutes", grm_rs::PredicateOp::Ge, json!(45))];
    paged.order = vec![grm_rs::OrderSpec {
        field: "label".into(),
        direction: grm_rs::OrderDirection::Desc,
    }];
    let found = client.find_nodes(paged.clone()).await.unwrap();
    assert_eq!(ids(found.nodes), [b, a]);
    paged.offset = Some(1);
    paged.limit = Some(1);
    let found = client.find_nodes(paged).await.unwrap();
    assert_eq!(ids(found.nodes), [a]);

    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

/// Issue #199: a filter on the starting model selects the same nodes with or
/// without a traversal, for every value kind. Three events are low, mid and
/// high in every field. Event 1 links to both targets, event 2 to the first
/// and event 3 to the second.
#[tokio::test]
async fn workspace_traversal_root_filters_match_the_flat_find() {
    let temp = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = svc::GrpcWorkspaceService::with_local_workspace_root(
        temp.path(),
        svc::ServiceSecurityConfig::anonymous_local(),
    )
    .into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let mut client = svc::GrpcWorkspaceClient::connect(
        format!("http://{addr}"),
        "traversal-root-filters",
        svc::GrpcWorkspaceMode::Create,
    )
    .await
    .unwrap();

    let field = |name: &str, value_type| grm_rs::FieldSpec {
        name: name.into(),
        value_type,
        required: true,
    };
    let tagged = |kind: &str, value: &str| json!({ "$grm_type": kind, "value": value });
    client
        .define_node(grm_rs::DefineNodeRequest {
            name: "Ev".into(),
            id_field: "evId".into(),
            fields: vec![
                field("label", grm_rs::FieldValueType::String),
                field("n", grm_rs::FieldValueType::Int),
                field("f", grm_rs::FieldValueType::Float),
                field("ok", grm_rs::FieldValueType::Bool),
                field("raw", grm_rs::FieldValueType::Bytes),
                field("amt", grm_rs::FieldValueType::Decimal),
                field("day", grm_rs::FieldValueType::Date),
                field("at", grm_rs::FieldValueType::DateTime),
                field("dur", grm_rs::FieldValueType::Duration),
                field("uid", grm_rs::FieldValueType::Uuid),
            ],
        })
        .await
        .unwrap();
    client
        .define_node(grm_rs::DefineNodeRequest {
            name: "T".into(),
            id_field: "tId".into(),
            fields: vec![field("name", grm_rs::FieldValueType::String)],
        })
        .await
        .unwrap();
    client
        .define_edge(grm_rs::DefineEdgeRequest {
            name: "HAS".into(),
            from_model: "Ev".into(),
            to_model: "T".into(),
            id_field: "hasId".into(),
            fields: vec![],
        })
        .await
        .unwrap();

    let events = [
        json!({
            "label": "apple", "n": 1, "f": 1.5, "ok": false,
            "raw": tagged("bytes", "AQ=="),
            "amt": tagged("decimal", "1.5"),
            "day": tagged("date", "2026-01-10"),
            "at": tagged("datetime", "2026-01-10T08:00:00Z"),
            "dur": tagged("duration", "PT30S"),
            "uid": tagged("uuid", "11111111-1111-4111-8111-111111111111"),
        }),
        json!({
            "label": "banana", "n": 5, "f": 2.5, "ok": true,
            "raw": tagged("bytes", "Ag=="),
            "amt": tagged("decimal", "2.25"),
            "day": tagged("date", "2026-06-15"),
            "at": tagged("datetime", "2026-06-15T10:00:00Z"),
            "dur": tagged("duration", "PT60S"),
            "uid": tagged("uuid", "22222222-2222-4222-8222-222222222222"),
        }),
        json!({
            "label": "cherry", "n": 9, "f": 10.5, "ok": true,
            "raw": tagged("bytes", "Aw=="),
            "amt": tagged("decimal", "10"),
            "day": tagged("date", "2026-12-25"),
            "at": tagged("datetime", "2026-12-25T23:59:59Z"),
            "dur": tagged("duration", "PT600S"),
            "uid": tagged("uuid", "33333333-3333-4333-8333-333333333333"),
        }),
    ];
    let mut node_ids = [0; 5];
    for (slot, props) in events.into_iter().enumerate() {
        node_ids[slot] = client
            .create_node(grm_rs::NodeCreateRequest {
                model: "Ev".into(),
                props: serde_json::from_value(props).unwrap(),
            })
            .await
            .unwrap()
            .id;
    }
    for (slot, name) in ["t1", "t2"].into_iter().enumerate() {
        node_ids[3 + slot] = client
            .create_node(grm_rs::NodeCreateRequest {
                model: "T".into(),
                props: [("name".to_string(), json!(name))].into_iter().collect(),
            })
            .await
            .unwrap()
            .id;
    }
    let [e1, e2, e3, t1, t2] = node_ids;
    for (from, to) in [(e1, t1), (e1, t2), (e2, t1), (e3, t2)] {
        client
            .create_edge(grm_rs::EdgeCreateRequest {
                model: "HAS".into(),
                from,
                to,
                props: Default::default(),
            })
            .await
            .unwrap();
    }

    let flat = |field: &str, op, value: &serde_json::Value| grm_rs::NodeFindRequest {
        model: "Ev".into(),
        predicates: vec![grm_rs::PropertyPredicate {
            field: field.into(),
            op,
            value: value.clone(),
        }],
        ..Default::default()
    };
    let traversed = |mut request: grm_rs::NodeFindRequest, return_mode| {
        request.traversals = vec![grm_rs::TraversalStepRequest {
            direction: grm_rs::TraversalDirection::Out,
            edge_model: Some("HAS".into()),
            end_model: "T".into(),
        }];
        request.return_mode = Some(return_mode);
        request
    };
    let ids = |nodes: Vec<grm_rs::StoredNode>| nodes.into_iter().map(|n| n.id).collect::<Vec<_>>();

    // The mid event's value of every ordered field.
    let pivots = [
        ("label", json!("banana")),
        ("n", json!(5)),
        ("f", json!(2.5)),
        ("raw", tagged("bytes", "Ag==")),
        ("amt", tagged("decimal", "2.25")),
        ("day", tagged("date", "2026-06-15")),
        ("at", tagged("datetime", "2026-06-15T10:00:00Z")),
        ("dur", tagged("duration", "PT60S")),
        (
            "uid",
            tagged("uuid", "22222222-2222-4222-8222-222222222222"),
        ),
    ];
    let cases = [
        (grm_rs::PredicateOp::Eq, vec![e2]),
        (grm_rs::PredicateOp::Ne, vec![e1, e3]),
        (grm_rs::PredicateOp::Gt, vec![e3]),
        (grm_rs::PredicateOp::Ge, vec![e2, e3]),
        (grm_rs::PredicateOp::Lt, vec![e1]),
        (grm_rs::PredicateOp::Le, vec![e1, e2]),
    ];
    for (field, pivot) in &pivots {
        for (op, expected) in &cases {
            let request = flat(field, *op, pivot);
            let found = ids(client.find_nodes(request.clone()).await.unwrap().nodes);
            assert_eq!(&found, expected, "flat {field} {op:?}");
            let request = traversed(request, grm_rs::TraversalReturn::Root);
            let found = ids(client.find_nodes(request).await.unwrap().nodes);
            assert_eq!(&found, expected, "traversed {field} {op:?}");
        }
    }
    // Bool: event 1 is false, the others true.
    for (op, expected) in [
        (grm_rs::PredicateOp::Ge, vec![e2, e3]),
        (grm_rs::PredicateOp::Lt, vec![e1]),
    ] {
        let request = flat("ok", op, &json!(true));
        let found = ids(client.find_nodes(request.clone()).await.unwrap().nodes);
        assert_eq!(found, expected, "flat ok {op:?}");
        let request = traversed(request, grm_rs::TraversalReturn::Root);
        let found = ids(client.find_nodes(request).await.unwrap().nodes);
        assert_eq!(found, expected, "traversed ok {op:?}");
    }

    // Only event 3 is after June. It reaches t2, which is first reached from
    // event 1.
    let late = flat(
        "day",
        grm_rs::PredicateOp::Gt,
        &tagged("date", "2026-06-15"),
    );
    let found = client
        .find_nodes(traversed(late.clone(), grm_rs::TraversalReturn::End))
        .await
        .unwrap();
    assert_eq!(ids(found.nodes), [t2]);
    let found = client
        .find_node_results(traversed(late, grm_rs::TraversalReturn::Edge))
        .await
        .unwrap();
    assert_eq!(found.edges.len(), 1);
    assert_eq!((found.edges[0].from, found.edges[0].to), (e3, t2));

    // Event 2 is the only one from June on that reaches t1.
    let mut both = traversed(
        flat(
            "day",
            grm_rs::PredicateOp::Ge,
            &tagged("date", "2026-06-15"),
        ),
        grm_rs::TraversalReturn::Root,
    );
    both.end_predicates = vec![grm_rs::PropertyPredicate {
        field: "name".into(),
        op: grm_rs::PredicateOp::Eq,
        value: json!("t1"),
    }];
    let found = client.find_nodes(both).await.unwrap();
    assert_eq!(ids(found.nodes), [e2]);

    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

/// Starts a workspace service over a local socket with `root` as its
/// workspace directory.
async fn serve_local_workspaces(
    root: &std::path::Path,
) -> (
    std::net::SocketAddr,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = svc::GrpcWorkspaceService::with_local_workspace_root(
        root,
        svc::ServiceSecurityConfig::anonymous_local(),
    )
    .into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });
    (addr, shutdown_tx, server)
}

fn directory_entries(root: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn opening_a_missing_workspace_answers_not_found_and_writes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let (addr, shutdown_tx, server) = serve_local_workspaces(temp.path()).await;
    let mut client = proto::grm_service_client::GrmServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();

    for format in [
        proto::DurabilityFormat::Binary,
        proto::DurabilityFormat::Json,
    ] {
        let error = client
            .open_workspace(proto::WorkspaceOpenRequest {
                snapshot: None,
                workspace: Some(proto::WorkspaceRef {
                    id: "never-created".into(),
                }),
                format: format as i32,
            })
            .await
            .unwrap_err();
        assert_eq!(error.code(), tonic::Code::NotFound);
        assert_eq!(
            error.message(),
            "workspace 'never-created' does not exist; use create mode"
        );
        assert!(!error.message().contains(&temp.path().display().to_string()));
    }
    assert_eq!(directory_entries(temp.path()), Vec::<String>::new());

    // A workspace file that is there but cannot be read is not "not found".
    fs::write(temp.path().join("damaged.bin"), b"not a workspace").unwrap();
    let error = client
        .open_workspace(proto::WorkspaceOpenRequest {
            snapshot: None,
            workspace: Some(proto::WorkspaceRef {
                id: "damaged".into(),
            }),
            format: proto::DurabilityFormat::Binary as i32,
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), tonic::Code::InvalidArgument);

    let Err(error) = svc::GrpcWorkspaceClient::connect(
        format!("http://{addr}"),
        "never-created",
        svc::GrpcWorkspaceMode::Open,
    )
    .await
    else {
        panic!("opening a missing workspace must fail");
    };
    assert!(
        error
            .to_string()
            .contains("workspace 'never-created' does not exist; use create mode"),
        "{error}"
    );

    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn workspace_client_create_or_open_writes_what_create_then_open_writes() {
    let temp = tempfile::tempdir().unwrap();
    let (addr, shutdown_tx, server) = serve_local_workspaces(temp.path()).await;
    let endpoint = format!("http://{addr}");
    let define = || {
        proto::runtime_request::Request::DefineNode(proto::DefineNodeRequest {
            name: "User".into(),
            id_field: "userId".into(),
            fields: Vec::new(),
        })
    };
    let create_node =
        || proto::runtime_request::Request::CreateNode(node_create_proto::<0>("User", []));

    // Today's way: create, then open.
    let mut created = svc::GrpcWorkspaceClient::connect(
        endpoint.clone(),
        "ws-two-steps",
        svc::GrpcWorkspaceMode::Create,
    )
    .await
    .unwrap();
    created.execute_proto(define()).await.unwrap();
    created.close().await.unwrap();
    let mut opened = svc::GrpcWorkspaceClient::connect(
        endpoint.clone(),
        "ws-two-steps",
        svc::GrpcWorkspaceMode::Open,
    )
    .await
    .unwrap();
    opened.execute_proto(create_node()).await.unwrap();
    opened.close().await.unwrap();

    // The same through create-or-open, twice.
    let mut first = svc::GrpcWorkspaceClient::connect_create_or_open_with_format_and_tls(
        endpoint.clone(),
        "ws-one-step",
        svc::DurabilityFormat::Binary,
        None,
    )
    .await
    .unwrap();
    first.execute_proto(define()).await.unwrap();
    first.close().await.unwrap();
    let mut second = svc::GrpcWorkspaceClient::connect_create_or_open_with_format_and_tls(
        endpoint.clone(),
        "ws-one-step",
        svc::DurabilityFormat::Binary,
        None,
    )
    .await
    .unwrap();
    // The second connect opened the workspace the first one created.
    second.execute_proto(create_node()).await.unwrap();
    let found = second
        .execute_proto(proto::runtime_request::Request::FindNodes(
            find_all_nodes_proto("User"),
        ))
        .await
        .unwrap();
    let Some(proto::runtime_response::Response::FindNodes(found)) =
        found.response.and_then(|response| response.response)
    else {
        panic!("expected a FindNodes response");
    };
    assert_eq!(found.nodes.len(), 1);
    second.close().await.unwrap();

    shutdown_tx.send(()).unwrap();
    server.await.unwrap().unwrap();

    let two_steps: Vec<String> = directory_entries(temp.path())
        .into_iter()
        .filter(|name| name.starts_with("ws-two-steps"))
        .collect();
    let one_step: Vec<String> = directory_entries(temp.path())
        .into_iter()
        .filter(|name| name.starts_with("ws-one-step"))
        .collect();
    assert!(!two_steps.is_empty());
    assert_eq!(
        two_steps
            .iter()
            .map(|name| name.replace("ws-two-steps", "ws"))
            .collect::<Vec<_>>(),
        one_step
            .iter()
            .map(|name| name.replace("ws-one-step", "ws"))
            .collect::<Vec<_>>(),
    );
    for (two, one) in two_steps.iter().zip(&one_step) {
        assert_eq!(
            fs::read(temp.path().join(two)).unwrap(),
            fs::read(temp.path().join(one)).unwrap(),
            "{two} and {one} differ"
        );
    }
}
