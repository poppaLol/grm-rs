use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use grm_service_api::{
    ApplicationAuthenticator, AuditStoreFailurePoint, AuditStoreInstrumentation,
    AuthenticationError, AuthorizationDecision, AuthorizationPolicy, AuthorizationReason,
    BoundedSecurityAuditSink, DurableSecurityAuditStore, GrpcWorkspaceService, Permission,
    PermissionAssignment, PermissionRole, PermissionScope, PermissionTableConfig,
    PermissionTablePolicy, PolicyEvaluationError, Principal, ResourceSelector,
    RolePermissionAssignment, RolePermissionTableConfig, SecurityAction, SecurityAuditDecision,
    SecurityAuditDeliveryOutcome, SecurityAuditDurabilityOutcome, SecurityAuditEvent,
    SecurityAuditMode, SecurityAuditReason, SecurityAuditRuntimeOutcome, SecurityAuditSink,
    SecurityAuditSinkError, SecurityAuditSinkHealth, SecurityAuditStage, SecurityRequestContext,
    SecurityResourceKind, ServiceSecurityConfig, TransportPeer, proto,
};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::metadata::MetadataMap;
use tonic::transport::{Channel, Server};
use tonic::{Code, Request};

struct FixedAuthenticator;

impl ApplicationAuthenticator for FixedAuthenticator {
    fn authenticate(
        &self,
        _transport_peer: &TransportPeer,
        _metadata: &MetadataMap,
    ) -> Result<Option<Principal>, AuthenticationError> {
        Ok(Some(Principal {
            issuer: "test-service".into(),
            subject: "test-principal".into(),
            authentication_method: "server-test-fixture".into(),
        }))
    }
}

struct PrincipalAuthenticator(Principal);

impl ApplicationAuthenticator for PrincipalAuthenticator {
    fn authenticate(
        &self,
        _transport_peer: &TransportPeer,
        _metadata: &MetadataMap,
    ) -> Result<Option<Principal>, AuthenticationError> {
        Ok(Some(self.0.clone()))
    }
}

struct AllowPolicy;

impl AuthorizationPolicy for AllowPolicy {
    fn evaluate(
        &self,
        _context: &SecurityRequestContext,
    ) -> Result<AuthorizationDecision, PolicyEvaluationError> {
        Ok(AuthorizationDecision::Allow {
            reason: AuthorizationReason::ExplicitPolicyAllow,
        })
    }
}

struct DenyActionPolicy(SecurityAction);

impl AuthorizationPolicy for DenyActionPolicy {
    fn evaluate(
        &self,
        context: &SecurityRequestContext,
    ) -> Result<AuthorizationDecision, PolicyEvaluationError> {
        if context
            .operations
            .iter()
            .any(|operation| operation.action == self.0)
        {
            Ok(AuthorizationDecision::Deny {
                reason: AuthorizationReason::NoMatchingPermission,
            })
        } else {
            Ok(AuthorizationDecision::Allow {
                reason: AuthorizationReason::ExplicitPolicyAllow,
            })
        }
    }
}

struct ErrorActionPolicy(SecurityAction);

impl AuthorizationPolicy for ErrorActionPolicy {
    fn evaluate(
        &self,
        context: &SecurityRequestContext,
    ) -> Result<AuthorizationDecision, PolicyEvaluationError> {
        if context
            .operations
            .iter()
            .any(|operation| operation.action == self.0)
        {
            Err(PolicyEvaluationError)
        } else {
            Ok(AuthorizationDecision::Allow {
                reason: AuthorizationReason::ExplicitPolicyAllow,
            })
        }
    }
}

struct DenyResourcePolicy {
    action: SecurityAction,
    kind: SecurityResourceKind,
    model: &'static str,
}

impl AuthorizationPolicy for DenyResourcePolicy {
    fn evaluate(
        &self,
        context: &SecurityRequestContext,
    ) -> Result<AuthorizationDecision, PolicyEvaluationError> {
        if context.operations.iter().any(|operation| {
            operation.action == self.action
                && operation.resource.kind == self.kind
                && operation.resource.model.as_deref() == Some(self.model)
        }) {
            Ok(AuthorizationDecision::Deny {
                reason: AuthorizationReason::NoMatchingPermission,
            })
        } else {
            Ok(AuthorizationDecision::Allow {
                reason: AuthorizationReason::ExplicitPolicyAllow,
            })
        }
    }
}

struct PolicyVersionAssertingPolicy {
    expected: &'static str,
}

impl AuthorizationPolicy for PolicyVersionAssertingPolicy {
    fn policy_version(&self) -> Option<&str> {
        Some(self.expected)
    }

    fn evaluate(
        &self,
        context: &SecurityRequestContext,
    ) -> Result<AuthorizationDecision, PolicyEvaluationError> {
        assert_eq!(context.policy_version.as_deref(), Some(self.expected));
        Ok(AuthorizationDecision::Allow {
            reason: AuthorizationReason::ExplicitPolicyAllow,
        })
    }
}

struct VersionedDenyPolicy {
    version: &'static str,
}

impl AuthorizationPolicy for VersionedDenyPolicy {
    fn policy_version(&self) -> Option<&str> {
        Some(self.version)
    }

    fn evaluate(
        &self,
        _context: &SecurityRequestContext,
    ) -> Result<AuthorizationDecision, PolicyEvaluationError> {
        Ok(AuthorizationDecision::Deny {
            reason: AuthorizationReason::NoMatchingPermission,
        })
    }
}

#[tokio::test]
async fn explicit_anonymous_local_profile_executes_workspace_operations() {
    let (mut client, shutdown, server) =
        start_service(ServiceSecurityConfig::anonymous_local()).await;
    let handle = create_workspace(&mut client).await;

    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(user_model()),
    )
    .await
    .unwrap();

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn anonymous_local_security_status_is_explicit() {
    let (mut client, shutdown, server) =
        start_service(ServiceSecurityConfig::anonymous_local()).await;

    let status = client
        .security_status(proto::SecurityStatusRequest {})
        .await
        .unwrap()
        .into_inner();

    assert_eq!(
        status.security_profile,
        proto::SecurityProfile::AnonymousLocal as i32
    );
    assert_eq!(
        status.identity_status,
        proto::SecurityIdentityStatus::AnonymousLocal as i32
    );
    assert!(status.principal.is_none());
    assert!(status.authentication_method.is_empty());
    assert!(status.policy_version.is_empty());

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn docker_local_insecure_security_status_is_distinct_from_anonymous_local() {
    let (mut client, shutdown, server) =
        start_service(ServiceSecurityConfig::docker_local_insecure()).await;

    let status = client
        .security_status(proto::SecurityStatusRequest {})
        .await
        .unwrap()
        .into_inner();

    assert_eq!(
        status.security_profile,
        proto::SecurityProfile::DockerLocalInsecure as i32
    );
    assert_eq!(
        status.identity_status,
        proto::SecurityIdentityStatus::DockerLocalInsecure as i32
    );
    assert!(status.principal.is_none());
    assert!(status.authentication_method.is_empty());

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_security_status_reports_authenticated_principal_without_authorizing_work() {
    let security = ServiceSecurityConfig::secured()
        .with_authenticator(Arc::new(FixedAuthenticator))
        .with_policy(Arc::new(VersionedDenyPolicy {
            version: "status-policy-v1",
        }));
    let (mut client, shutdown, server) = start_service(security).await;

    let status = client
        .security_status(proto::SecurityStatusRequest {})
        .await
        .unwrap()
        .into_inner();

    assert_eq!(
        status.security_profile,
        proto::SecurityProfile::Secured as i32
    );
    assert_eq!(
        status.identity_status,
        proto::SecurityIdentityStatus::AuthenticatedPrincipal as i32
    );
    assert_eq!(status.authentication_method, "server-test-fixture");
    assert_eq!(status.policy_version, "status-policy-v1");
    let principal = status.principal.expect("principal should be present");
    assert_eq!(principal.issuer, "test-service");
    assert_eq!(principal.subject, "test-principal");

    let denied = client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_security_status_bounds_configured_identity_fields() {
    let principal = Principal {
        issuer: "issuer".repeat(80),
        subject: "subject".repeat(80),
        authentication_method: "method".repeat(80),
    };
    let security = ServiceSecurityConfig::secured()
        .with_authenticator(Arc::new(PrincipalAuthenticator(principal)));
    let (mut client, shutdown, server) = start_service(security).await;

    let status = client
        .security_status(proto::SecurityStatusRequest {})
        .await
        .unwrap()
        .into_inner();

    assert_eq!(
        status
            .principal
            .expect("principal should be present")
            .issuer,
        "<redacted:too-long>"
    );
    assert_eq!(status.authentication_method, "<redacted:too-long>");

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn anonymous_local_security_audit_status_reports_best_effort_observability() {
    let (mut client, shutdown, server) =
        start_service(ServiceSecurityConfig::anonymous_local()).await;

    let status = client
        .security_audit_status(proto::SecurityAuditStatusRequest {})
        .await
        .unwrap()
        .into_inner();

    assert_eq!(
        status.security_profile,
        proto::SecurityProfile::AnonymousLocal as i32
    );
    assert_eq!(
        status.audit_mode,
        proto::SecurityAuditMode::BestEffort as i32
    );
    assert_eq!(
        status.sink_health,
        proto::SecurityAuditSinkHealth::Healthy as i32
    );
    assert!(!status.mandatory_audit_available);
    assert!(status.retained_event_count >= 4);
    assert!(status.recent_event_count >= 4);
    assert!(status.recent_events.iter().any(|event| event.stage
        == proto::SecurityAuditStage::Authorization as i32
        && event.decision == proto::SecurityAuditDecision::Allow as i32
        && event.operation_family == "audit.inspect"));

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_security_audit_status_requires_audit_inspect_permission() {
    let security =
        ServiceSecurityConfig::secured().with_authenticator(Arc::new(FixedAuthenticator));
    let (mut client, shutdown, server) = start_service(security).await;

    let denied = client
        .security_audit_status(proto::SecurityAuditStatusRequest {})
        .await
        .unwrap_err();

    assert_eq!(denied.code(), Code::PermissionDenied);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_security_audit_status_reports_mandatory_authorized_evidence() {
    let principal = principal("audit-reader");
    let security = secured_with_table(
        principal.clone(),
        vec![assignment(
            principal.clone(),
            PermissionScope::Service,
            vec![permission(
                SecurityAction::AuditInspect,
                ResourceSelector::Service,
            )],
        )],
    );
    let (mut client, shutdown, server) = start_service(security).await;

    let status = client
        .security_audit_status(proto::SecurityAuditStatusRequest {})
        .await
        .unwrap()
        .into_inner();

    assert_eq!(
        status.security_profile,
        proto::SecurityProfile::Secured as i32
    );
    assert_eq!(
        status.audit_mode,
        proto::SecurityAuditMode::Mandatory as i32
    );
    assert!(status.mandatory_audit_available);
    assert_eq!(
        status.sink_health,
        proto::SecurityAuditSinkHealth::Healthy as i32
    );
    assert!(status.retention_max_events > 0);
    assert!(status.retention_max_bytes > 0);
    assert!(status.recent_events.iter().any(|event| {
        event.operation_family == "audit.inspect"
            && event.principal.as_ref().is_some_and(|observed| {
                observed.issuer == principal.issuer && observed.subject == principal.subject
            })
            && event.policy_version == "test-policy-v1"
    }));

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[test]
fn anonymous_local_profile_refuses_public_bind_addresses() {
    let public: SocketAddr = "0.0.0.0:50051".parse().unwrap();
    let loopback: SocketAddr = "127.0.0.1:50051".parse().unwrap();

    assert!(
        ServiceSecurityConfig::anonymous_local()
            .validate_bind_addr(public)
            .is_err()
    );
    assert!(
        ServiceSecurityConfig::anonymous_local()
            .validate_bind_addr(loopback)
            .is_ok()
    );
    assert!(
        ServiceSecurityConfig::docker_local_insecure()
            .validate_bind_addr(public)
            .is_ok()
    );
    assert!(
        ServiceSecurityConfig::secured()
            .validate_bind_addr(public)
            .is_ok()
    );
}

#[tokio::test]
async fn authorization_context_carries_policy_version() {
    let security = secured_with_policy(Arc::new(PolicyVersionAssertingPolicy {
        expected: "asserted-policy-v1",
    }));
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::SchemaList(proto::SchemaListRequest {}),
    )
    .await
    .unwrap();
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_profile_rejects_anonymous_actor_assertion() {
    let (mut client, shutdown, server) = start_service(ServiceSecurityConfig::secured()).await;
    let mut request = Request::new(in_memory_workspace_create_request());
    request
        .metadata_mut()
        .insert("x-grm-actor-id", "claimed-admin".parse().unwrap());

    let denied = client.create_workspace(request).await.unwrap_err();
    assert_eq!(denied.code(), Code::Unauthenticated);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn local_workspace_refs_reject_path_like_ids() {
    let rejected = [
        "",
        "../escape",
        "/absolute",
        r"nested\path",
        ".",
        "name.json",
    ];

    for workspace_id in rejected {
        let temp = tempfile::tempdir().unwrap();
        let (mut client, shutdown, server) =
            start_local_service(temp.path(), ServiceSecurityConfig::anonymous_local()).await;

        let err = client
            .create_workspace(proto::WorkspaceCreateRequest {
                mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
                workspace: Some(proto::WorkspaceRef {
                    id: workspace_id.into(),
                }),
                format: proto::DurabilityFormat::Binary as i32,
                format_version: 0,
            })
            .await
            .unwrap_err();
        assert_eq!(err.code(), Code::InvalidArgument, "{workspace_id:?}");

        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn secured_default_policy_denies_authenticated_principal() {
    let security =
        ServiceSecurityConfig::secured().with_authenticator(Arc::new(FixedAuthenticator));
    let (mut client, shutdown, server) = start_service(security).await;
    let denied = client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn permission_table_gives_workload_service_and_user_principals_same_semantics() {
    for kind in ["workload", "service", "user"] {
        let principal = principal(kind);
        let security = secured_with_table(
            principal.clone(),
            vec![
                assignment(
                    principal.clone(),
                    PermissionScope::Service,
                    vec![permission(
                        SecurityAction::WorkspaceCreate,
                        ResourceSelector::Service,
                    )],
                ),
                assignment(
                    principal,
                    PermissionScope::DeploymentLocalAllWorkspaces,
                    vec![permission(
                        SecurityAction::SchemaInspect,
                        ResourceSelector::Workspace,
                    )],
                ),
            ],
        );
        let (mut client, shutdown, server) = start_service(security).await;
        let handle = create_workspace(&mut client).await;
        execute(
            &mut client,
            &handle,
            proto::runtime_request::Request::SchemaList(proto::SchemaListRequest {}),
        )
        .await
        .unwrap();
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn permission_table_denies_wrong_principal_and_wrong_workspace() {
    let allowed = principal("allowed");
    let wrong = principal("wrong");
    let security = secured_with_table(
        wrong,
        vec![assignment(
            allowed.clone(),
            PermissionScope::Service,
            vec![permission(
                SecurityAction::WorkspaceCreate,
                ResourceSelector::Service,
            )],
        )],
    );
    let (mut client, shutdown, server) = start_service(security).await;
    let denied = client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();

    let security = secured_with_table(
        allowed.clone(),
        vec![
            assignment(
                allowed.clone(),
                PermissionScope::Service,
                vec![permission(
                    SecurityAction::WorkspaceCreate,
                    ResourceSelector::Service,
                )],
            ),
            assignment(
                allowed,
                PermissionScope::Workspace("other-workspace".into()),
                vec![permission(
                    SecurityAction::SchemaInspect,
                    ResourceSelector::Workspace,
                )],
            ),
        ],
    );
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;
    let denied = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::SchemaList(proto::SchemaListRequest {}),
    )
    .await
    .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn permission_table_create_uses_service_scope_before_allocation() {
    let temp = tempfile::tempdir().unwrap();
    let principal = principal("creator");
    let security = secured_with_table(
        principal.clone(),
        vec![assignment(
            principal,
            PermissionScope::DeploymentLocalAllWorkspaces,
            vec![permission(
                SecurityAction::WorkspaceCreate,
                ResourceSelector::Workspace,
            )],
        )],
    );
    let (mut client, shutdown, server) = start_local_service(temp.path(), security).await;
    let denied = client
        .create_workspace(proto::WorkspaceCreateRequest {
            mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
            workspace: Some(proto::WorkspaceRef {
                id: "requested-id".into(),
            }),
            format: proto::DurabilityFormat::Binary as i32,
            format_version: 0,
        })
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);
    assert!(!temp.path().join("requested-id.json").exists());
    assert!(!temp.path().join("requested-id.bin").exists());
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn permission_table_open_masks_missing_and_inaccessible_workspaces() {
    let principal = principal("opener");
    let security = secured_with_table(
        principal.clone(),
        vec![assignment(
            principal,
            PermissionScope::Workspace("allowed-workspace".into()),
            vec![permission(
                SecurityAction::WorkspaceOpen,
                ResourceSelector::Workspace,
            )],
        )],
    );
    let (mut client, shutdown, server) = start_service(security).await;
    let inaccessible = client
        .open_workspace(proto::WorkspaceOpenRequest {
            snapshot: None,
            workspace: Some(proto::WorkspaceRef {
                id: "denied-workspace".into(),
            }),
            format: proto::DurabilityFormat::Binary as i32,
        })
        .await
        .unwrap_err();
    assert_eq!(inaccessible.code(), Code::PermissionDenied);
    let missing_allowed = client
        .open_workspace(proto::WorkspaceOpenRequest {
            snapshot: None,
            workspace: Some(proto::WorkspaceRef {
                id: "allowed-workspace".into(),
            }),
            format: proto::DurabilityFormat::Binary as i32,
        })
        .await
        .unwrap_err();
    assert_eq!(missing_allowed.code(), Code::InvalidArgument);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_profile_rejects_anonymous_workspace_lifecycle_requests() {
    let (mut client, shutdown, server) = start_service(ServiceSecurityConfig::secured()).await;

    let create = client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(create.code(), Code::Unauthenticated);

    let open = client
        .open_workspace(proto::WorkspaceOpenRequest {
            snapshot: None,
            workspace: Some(proto::WorkspaceRef {
                id: "claimed-workspace".into(),
            }),
            format: proto::DurabilityFormat::Binary as i32,
        })
        .await
        .unwrap_err();
    assert_eq!(open.code(), Code::Unauthenticated);

    let close = client
        .close_workspace(proto::WorkspaceCloseRequest {
            handle: Some(proto::WorkspaceHandle {
                id: "claimed-handle".into(),
            }),
        })
        .await
        .unwrap_err();
    assert_eq!(close.code(), Code::Unauthenticated);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn permission_table_uses_exact_node_and_edge_model_selectors() {
    let principal = principal("models");
    let security = secured_with_table(
        principal.clone(),
        vec![
            service_create_assignment(principal.clone()),
            assignment(
                principal,
                PermissionScope::DeploymentLocalAllWorkspaces,
                vec![
                    permission(SecurityAction::SchemaDefine, ResourceSelector::AnyNodeModel),
                    permission(SecurityAction::SchemaDefine, ResourceSelector::AnyEdgeModel),
                    permission(
                        SecurityAction::NodeCreate,
                        ResourceSelector::NodeModel("User".into()),
                    ),
                    permission(
                        SecurityAction::EdgeCreate,
                        ResourceSelector::EdgeModel("Authored".into()),
                    ),
                ],
            ),
        ],
    );
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(user_model()),
    )
    .await
    .unwrap();
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(post_model()),
    )
    .await
    .unwrap();

    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::CreateNode(user_create("Ada")),
    )
    .await
    .unwrap();
    let denied_node = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::CreateNode(proto::NodeCreateRequest {
            model: "Post".into(),
            props: Some(properties("title", "Denied")),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(denied_node.code(), Code::PermissionDenied);
    let denied_edge = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::CreateEdge(proto::EdgeCreateRequest {
            model: "Liked".into(),
            from: 1,
            to: 1,
            props: None,
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(denied_edge.code(), Code::PermissionDenied);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn permission_table_requires_batch_wrapper_and_contained_permissions() {
    let principal = principal("batch");
    let batch_request = proto::runtime_request::Request::ApplyBatch(proto::BatchRequest {
        atomic: true,
        allow_deletes: false,
        response_mode: proto::BatchResponseMode::Detailed as i32,
        ops: vec![proto::BatchOperation {
            op: Some(proto::batch_operation::Op::NodeCreate(
                proto::BatchNodeCreate {
                    model: "User".into(),
                    props: Some(properties("name", "Ada")),
                    local_ref: None,
                },
            )),
        }],
    });

    let missing_wrapper = secured_with_table(
        principal.clone(),
        vec![
            service_create_assignment(principal.clone()),
            assignment(
                principal.clone(),
                PermissionScope::DeploymentLocalAllWorkspaces,
                vec![permission(
                    SecurityAction::NodeCreate,
                    ResourceSelector::NodeModel("User".into()),
                )],
            ),
        ],
    );
    let (mut client, shutdown, server) = start_service(missing_wrapper).await;
    let handle = create_workspace(&mut client).await;
    let denied = execute(&mut client, &handle, batch_request.clone())
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();

    let missing_contained = secured_with_table(
        principal.clone(),
        vec![
            service_create_assignment(principal.clone()),
            assignment(
                principal,
                PermissionScope::DeploymentLocalAllWorkspaces,
                vec![permission(
                    SecurityAction::BatchApply,
                    ResourceSelector::OperationFamily,
                )],
            ),
        ],
    );
    let (mut client, shutdown, server) = start_service(missing_contained).await;
    let handle = create_workspace(&mut client).await;
    let denied = execute(&mut client, &handle, batch_request)
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn permission_table_requires_query_explain_profile_wrappers_and_underlying_resources() {
    for wrapper_action in [
        SecurityAction::Query,
        SecurityAction::Explain,
        SecurityAction::Profile,
    ] {
        let principal = principal("query");
        let request = wrapper_request(wrapper_action, node_find_query("User"));
        let missing_wrapper = secured_with_table(
            principal.clone(),
            vec![
                service_create_assignment(principal.clone()),
                assignment(
                    principal.clone(),
                    PermissionScope::DeploymentLocalAllWorkspaces,
                    vec![permission(
                        SecurityAction::NodeRead,
                        ResourceSelector::NodeModel("User".into()),
                    )],
                ),
            ],
        );
        let (mut client, shutdown, server) = start_service(missing_wrapper).await;
        let handle = create_workspace(&mut client).await;
        let denied = execute(&mut client, &handle, request.clone())
            .await
            .unwrap_err();
        assert_eq!(denied.code(), Code::PermissionDenied);
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();

        let missing_underlying = secured_with_table(
            principal.clone(),
            vec![
                service_create_assignment(principal.clone()),
                assignment(
                    principal,
                    PermissionScope::DeploymentLocalAllWorkspaces,
                    vec![permission(
                        wrapper_action,
                        ResourceSelector::OperationFamily,
                    )],
                ),
            ],
        );
        let (mut client, shutdown, server) = start_service(missing_underlying).await;
        let handle = create_workspace(&mut client).await;
        let denied = execute(&mut client, &handle, request).await.unwrap_err();
        assert_eq!(denied.code(), Code::PermissionDenied);
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn permission_table_save_load_export_import_use_distinct_permissions() {
    for (allowed_action, request) in [
        (
            SecurityAction::WorkspaceSave,
            proto::runtime_request::Request::Save(proto::SaveRequest {
                format: proto::DurabilityFormat::Json as i32,
                requested_snapshot_id: None,
            }),
        ),
        (
            SecurityAction::WorkspaceLoad,
            proto::runtime_request::Request::Load(proto::LoadRequest {
                format: proto::DurabilityFormat::Json as i32,
                snapshot: Some(snapshot("snap")),
            }),
        ),
        (
            SecurityAction::WorkspaceExport,
            proto::runtime_request::Request::Export(proto::ExportRequest {
                snapshot: Some(snapshot("snap")),
            }),
        ),
        (
            SecurityAction::WorkspaceImport,
            proto::runtime_request::Request::Import(proto::ImportRequest {
                document: b"{}".to_vec(),
                format: proto::DurabilityFormat::Json as i32,
            }),
        ),
    ] {
        let principal = principal("durability");
        let denied_security = secured_with_table(
            principal.clone(),
            vec![
                service_create_assignment(principal.clone()),
                assignment(
                    principal.clone(),
                    PermissionScope::DeploymentLocalAllWorkspaces,
                    vec![permission(
                        SecurityAction::WorkspaceInspect,
                        ResourceSelector::Workspace,
                    )],
                ),
            ],
        );
        let (mut client, shutdown, server) = start_service(denied_security).await;
        let handle = create_workspace(&mut client).await;
        let denied = execute(&mut client, &handle, request.clone())
            .await
            .unwrap_err();
        assert_eq!(denied.code(), Code::PermissionDenied);
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();

        let allowed_security = secured_with_table(
            principal.clone(),
            vec![
                service_create_assignment(principal.clone()),
                assignment(
                    principal,
                    PermissionScope::DeploymentLocalAllWorkspaces,
                    vec![permission(
                        allowed_action,
                        ResourceSelector::WorkspaceArtifact,
                    )],
                ),
            ],
        );
        let (mut client, shutdown, server) = start_service(allowed_security).await;
        let handle = create_workspace(&mut client).await;
        let unsupported = execute(&mut client, &handle, request).await.unwrap_err();
        assert_eq!(unsupported.code(), Code::Unimplemented);
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn permission_table_summary_uses_workspace_inspect_permission() {
    let principal = principal("summary");
    let denied_security = secured_with_table(
        principal.clone(),
        vec![service_create_assignment(principal.clone())],
    );
    let (mut client, shutdown, server) = start_service(denied_security).await;
    let handle = create_workspace(&mut client).await;
    let denied = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::Summary(proto::SummaryRequest {}),
    )
    .await
    .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();

    let allowed_security = secured_with_table(
        principal.clone(),
        vec![
            service_create_assignment(principal.clone()),
            assignment(
                principal,
                PermissionScope::DeploymentLocalAllWorkspaces,
                vec![permission(
                    SecurityAction::WorkspaceInspect,
                    ResourceSelector::Workspace,
                )],
            ),
        ],
    );
    let (mut client, shutdown, server) = start_service(allowed_security).await;
    let handle = create_workspace(&mut client).await;
    let allowed = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::Summary(proto::SummaryRequest {}),
    )
    .await
    .unwrap();
    assert!(matches!(
        allowed.response.and_then(|response| response.response),
        Some(proto::runtime_response::Response::Summary(response))
            if response.node_count == 0 && response.edge_count == 0
    ));
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn permission_table_load_failure_and_evaluation_failure_fail_closed_before_effects() {
    let security = ServiceSecurityConfig::secured()
        .with_authenticator(Arc::new(FixedAuthenticator))
        .with_policy_load_failure();
    let (mut client, shutdown, server) = start_service(security).await;
    let failed = client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(failed.code(), Code::Unavailable);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();

    let security =
        secured_with_policy(Arc::new(ErrorActionPolicy(SecurityAction::WorkspaceCreate)));
    let (mut client, shutdown, server) = start_service(security).await;
    let failed = client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(failed.code(), Code::Unavailable);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn permission_table_does_not_grant_authority_from_authentication_method() {
    let allowed = Principal {
        issuer: "issuer".into(),
        subject: "allowed".into(),
        authentication_method: "password".into(),
    };
    let wrong_same_method = Principal {
        issuer: "issuer".into(),
        subject: "wrong".into(),
        authentication_method: "password".into(),
    };
    let security = secured_with_table(
        wrong_same_method,
        vec![service_create_assignment(allowed.clone())],
    );
    let (mut client, shutdown, server) = start_service(security).await;
    let denied = client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();

    let authenticated_with_different_method = Principal {
        authentication_method: "mtls-certificate".into(),
        ..allowed.clone()
    };
    let security = secured_with_table(
        authenticated_with_different_method,
        vec![service_create_assignment(allowed)],
    );
    let (mut client, shutdown, server) = start_service(security).await;
    create_workspace(&mut client).await;
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn permission_table_expands_deployment_local_roles_to_exact_permissions() {
    let principal = principal("role");
    let policy = PermissionTablePolicy::from_role_config(RolePermissionTableConfig {
        version: "role-policy-v1".into(),
        roles: vec![PermissionRole {
            name: "schema-reader".into(),
            permissions: vec![permission(
                SecurityAction::SchemaInspect,
                ResourceSelector::Workspace,
            )],
        }],
        assignments: vec![
            RolePermissionAssignment {
                principal: principal.clone(),
                scope: PermissionScope::Service,
                permissions: vec![permission(
                    SecurityAction::WorkspaceCreate,
                    ResourceSelector::Service,
                )],
                roles: vec![],
            },
            RolePermissionAssignment {
                principal: principal.clone(),
                scope: PermissionScope::DeploymentLocalAllWorkspaces,
                permissions: vec![],
                roles: vec!["schema-reader".into()],
            },
        ],
    })
    .unwrap();
    let security = ServiceSecurityConfig::secured()
        .with_authenticator(Arc::new(PrincipalAuthenticator(principal)))
        .with_policy(Arc::new(policy));
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::SchemaList(proto::SchemaListRequest {}),
    )
    .await
    .unwrap();
    let denied = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::CreateNode(user_create("Ada")),
    )
    .await
    .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn denied_workspace_close_keeps_handle_active() {
    let security = secured_with_policy(Arc::new(DenyActionPolicy(SecurityAction::WorkspaceClose)));
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;

    let denied = client
        .close_workspace(proto::WorkspaceCloseRequest {
            handle: Some(handle.clone()),
        })
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);

    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::SchemaList(proto::SchemaListRequest {}),
    )
    .await
    .unwrap();

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_denial_does_not_disclose_workspace_handle_existence() {
    let execute_security =
        secured_with_policy(Arc::new(DenyActionPolicy(SecurityAction::SchemaInspect)));
    let (mut execute_client, execute_shutdown, execute_server) =
        start_service(execute_security).await;
    let existing = create_workspace(&mut execute_client).await;
    let missing = proto::WorkspaceHandle {
        id: "missing-workspace".into(),
    };

    for handle in [&existing, &missing] {
        let denied = execute(
            &mut execute_client,
            handle,
            proto::runtime_request::Request::SchemaList(proto::SchemaListRequest {}),
        )
        .await
        .unwrap_err();
        assert_eq!(denied.code(), Code::PermissionDenied);
        assert_eq!(denied.message(), "authorization denied");
    }
    execute_shutdown.send(()).unwrap();
    execute_server.await.unwrap().unwrap();

    let close_security =
        secured_with_policy(Arc::new(DenyActionPolicy(SecurityAction::WorkspaceClose)));
    let (mut close_client, close_shutdown, close_server) = start_service(close_security).await;
    let existing = create_workspace(&mut close_client).await;
    for handle in [
        existing,
        proto::WorkspaceHandle {
            id: "missing-workspace".into(),
        },
    ] {
        let denied = close_client
            .close_workspace(proto::WorkspaceCloseRequest {
                handle: Some(handle),
            })
            .await
            .unwrap_err();
        assert_eq!(denied.code(), Code::PermissionDenied);
        assert_eq!(denied.message(), "authorization denied");
    }

    close_shutdown.send(()).unwrap();
    close_server.await.unwrap().unwrap();
}

#[tokio::test]
async fn authorized_unknown_handle_returns_not_found_after_policy_allows() {
    let security = secured_with_policy(Arc::new(AllowPolicy));
    let (mut client, shutdown, server) = start_service(security).await;
    let missing = proto::WorkspaceHandle {
        id: "missing-workspace".into(),
    };

    let execute_error = execute(
        &mut client,
        &missing,
        proto::runtime_request::Request::SchemaList(proto::SchemaListRequest {}),
    )
    .await
    .unwrap_err();
    assert_eq!(execute_error.code(), Code::NotFound);

    let close_error = client
        .close_workspace(proto::WorkspaceCloseRequest {
            handle: Some(missing),
        })
        .await
        .unwrap_err();
    assert_eq!(close_error.code(), Code::NotFound);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

/// Permissions a typical agent has on one workspace, and nothing else.
fn one_workspace_table(principal: Principal, workspace: &str) -> ServiceSecurityConfig {
    secured_with_table(
        principal.clone(),
        vec![
            service_create_assignment(principal.clone()),
            assignment(
                principal,
                PermissionScope::Workspace(workspace.into()),
                vec![
                    permission(SecurityAction::WorkspaceOpen, ResourceSelector::Workspace),
                    permission(SecurityAction::WorkspaceClose, ResourceSelector::Workspace),
                    permission(
                        SecurityAction::WorkspaceInspect,
                        ResourceSelector::Workspace,
                    ),
                ],
            ),
        ],
    )
}

fn local_workspace_create_request(id: &str) -> proto::WorkspaceCreateRequest {
    proto::WorkspaceCreateRequest {
        mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
        workspace: Some(proto::WorkspaceRef { id: id.into() }),
        format: proto::DurabilityFormat::Binary as i32,
        format_version: 0,
    }
}

fn local_workspace_open_request(id: &str) -> proto::WorkspaceOpenRequest {
    proto::WorkspaceOpenRequest {
        snapshot: None,
        workspace: Some(proto::WorkspaceRef { id: id.into() }),
        format: proto::DurabilityFormat::Binary as i32,
    }
}

#[tokio::test]
async fn secured_handle_from_before_a_restart_is_reported_as_unknown() {
    let root = tempfile::tempdir().unwrap();
    let agent = principal("agent");
    let (mut client, shutdown, server) = start_local_service(
        root.path(),
        one_workspace_table(agent.clone(), "restart-memory"),
    )
    .await;
    let before = client
        .create_workspace(local_workspace_create_request("restart-memory"))
        .await
        .unwrap()
        .into_inner()
        .handle
        .unwrap();
    summary(&mut client, &before).await.unwrap();
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();

    let audit = BoundedSecurityAuditSink::default_local();
    let (mut client, shutdown, server) = start_local_service(
        root.path(),
        one_workspace_table(agent, "restart-memory").with_audit_sink(Arc::new(audit.clone())),
    )
    .await;
    // The answer is the same before and after this run has issued a handle of its
    // own. The last id has the form used before handles named their run.
    let mut current = None;
    for _ in 0..2 {
        for id in [
            before.id.as_str(),
            "workspace-00112233445566778899aabbccddeeff",
        ] {
            let stale = proto::WorkspaceHandle { id: id.into() };
            let execute_error = summary(&mut client, &stale).await.unwrap_err();
            let close_error = client
                .close_workspace(proto::WorkspaceCloseRequest {
                    handle: Some(stale),
                })
                .await
                .unwrap_err();
            for error in [execute_error, close_error] {
                assert_eq!(error.code(), Code::NotFound);
                // grm-mcp matches this message exactly before it reopens.
                assert_eq!(error.message(), format!("unknown workspace handle '{id}'"));
            }
        }
        current =
            Some(opened_handle(&mut client, &local_workspace_open_request("restart-memory")).await);
    }
    summary(&mut client, &current.unwrap()).await.unwrap();

    let events = audit.retained_events();
    let rejected = events
        .iter()
        .filter(|event| event.reason == SecurityAuditReason::ScopeRejected)
        .collect::<Vec<_>>();
    assert_eq!(rejected.len(), 8);
    for event in rejected {
        assert_eq!(event.stage, SecurityAuditStage::Admission);
        assert_eq!(event.decision, SecurityAuditDecision::Error);
        assert_eq!(
            event.authenticated_principal.as_ref().unwrap().issuer,
            "test-agent"
        );
        assert_eq!(
            event.runtime_outcome,
            SecurityAuditRuntimeOutcome::NotReached
        );
    }
    assert!(
        events
            .iter()
            .all(|event| event.decision != SecurityAuditDecision::Deny),
        "a stale handle is not a denial of access: {events:#?}"
    );

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_denial_hides_whether_a_current_handle_exists() {
    // The caller can use its own workspace but has no rights on "other-memory".
    let root = tempfile::tempdir().unwrap();
    let agent = principal("agent");
    let (mut client, shutdown, server) =
        start_local_service(root.path(), one_workspace_table(agent, "own-memory")).await;
    let mut created = Vec::new();
    for id in ["own-memory", "other-memory"] {
        created.push(
            client
                .create_workspace(local_workspace_create_request(id))
                .await
                .unwrap()
                .into_inner()
                .handle
                .unwrap(),
        );
    }
    let [own, inaccessible] = created.try_into().unwrap();
    // Same form and same run as a real handle, but never issued.
    let mut guessed = inaccessible.clone();
    let last = guessed.id.pop().unwrap();
    guessed.id.push(if last == '0' { '1' } else { '0' });

    for handle in [inaccessible, guessed] {
        let execute_error = summary(&mut client, &handle).await.unwrap_err();
        let close_error = client
            .close_workspace(proto::WorkspaceCloseRequest {
                handle: Some(handle),
            })
            .await
            .unwrap_err();
        for error in [execute_error, close_error] {
            assert_eq!(error.code(), Code::PermissionDenied);
            assert_eq!(error.message(), "authorization denied");
        }
    }
    summary(&mut client, &own).await.unwrap();

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn unauthenticated_caller_learns_nothing_from_a_handle_of_another_run() {
    let (mut client, shutdown, server) = start_service(ServiceSecurityConfig::secured()).await;
    let error = summary(
        &mut client,
        &proto::WorkspaceHandle {
            id: "workspace-00112233445566778899aabbccddeeff".into(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), Code::Unauthenticated);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn denied_request_does_not_execute_or_mutate_graph_state() {
    let security = secured_with_policy(Arc::new(DenyActionPolicy(SecurityAction::NodeCreate)));
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(user_model()),
    )
    .await
    .unwrap();

    let denied = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::CreateNode(user_create("Ada")),
    )
    .await
    .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);

    let found = find_users(&mut client, &handle, None).await;
    assert!(found.nodes.is_empty());

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn policy_evaluation_error_fails_closed_before_execution() {
    let security = secured_with_policy(Arc::new(ErrorActionPolicy(SecurityAction::NodeCreate)));
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(user_model()),
    )
    .await
    .unwrap();

    let failed = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::CreateNode(user_create("Ada")),
    )
    .await
    .unwrap_err();
    assert_eq!(failed.code(), Code::Unavailable);
    assert!(
        find_users(&mut client, &handle, None)
            .await
            .nodes
            .is_empty()
    );

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn batch_authorization_uses_contained_operations_not_client_delete_label() {
    let security = secured_with_policy(Arc::new(DenyActionPolicy(SecurityAction::NodeDelete)));
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(user_model()),
    )
    .await
    .unwrap();
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::CreateNode(user_create("Ada")),
    )
    .await
    .unwrap();

    let denied = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::ApplyBatch(proto::BatchRequest {
            atomic: true,
            allow_deletes: true,
            response_mode: proto::BatchResponseMode::Detailed as i32,
            ops: vec![
                proto::BatchOperation {
                    op: Some(proto::batch_operation::Op::NodeCreate(
                        proto::BatchNodeCreate {
                            model: "User".into(),
                            props: Some(properties("name", "Grace")),
                            local_ref: None,
                        },
                    )),
                },
                proto::BatchOperation {
                    op: Some(proto::batch_operation::Op::NodeDelete(
                        proto::NodeDeleteRequest {
                            model: "User".into(),
                            id: 1,
                        },
                    )),
                },
            ],
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);
    assert_eq!(
        find_users(&mut client, &handle, Some(1)).await.nodes.len(),
        1
    );
    assert!(
        find_users(&mut client, &handle, Some(2))
            .await
            .nodes
            .is_empty()
    );

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_connections_share_live_workspace_and_preserve_all_writes() {
    for format in [
        proto::DurabilityFormat::Json,
        proto::DurabilityFormat::Binary,
    ] {
        let root = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let service = GrpcWorkspaceService::with_local_workspace_root(
            root.path(),
            secured_with_policy(Arc::new(AllowPolicy)),
        )
        .into_server();
        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    let _ = shutdown_rx.await;
                })
                .await
        });
        let mut first = proto::grm_service_client::GrmServiceClient::connect(endpoint.clone())
            .await
            .unwrap();
        let mut second = proto::grm_service_client::GrmServiceClient::connect(endpoint)
            .await
            .unwrap();
        let workspace = proto::WorkspaceRef {
            id: "shared-workspace".into(),
        };
        let first_handle = first
            .create_workspace(proto::WorkspaceCreateRequest {
                mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
                workspace: Some(workspace.clone()),
                format: format as i32,
                format_version: 0,
            })
            .await
            .unwrap()
            .into_inner()
            .handle
            .unwrap();
        let open = proto::WorkspaceOpenRequest {
            workspace: Some(workspace.clone()),
            snapshot: None,
            format: format as i32,
        };
        let second_handle = second
            .open_workspace(open.clone())
            .await
            .unwrap()
            .into_inner()
            .handle
            .unwrap();
        assert_ne!(first_handle.id, second_handle.id);
        // Schema changes after both handles open must also be visible.
        execute(
            &mut first,
            &first_handle,
            proto::runtime_request::Request::DefineNode(user_model()),
        )
        .await
        .unwrap();
        let create_a = execute(
            &mut first,
            &first_handle,
            proto::runtime_request::Request::CreateNode(user_create("A")),
        );
        let create_b = execute(
            &mut second,
            &second_handle,
            proto::runtime_request::Request::CreateNode(user_create("B")),
        );
        let (a, b) = tokio::join!(create_a, create_b);
        let node_id = |response: proto::WorkspaceRuntimeResponse| {
            let proto::runtime_response::Response::CreateNode(node) =
                response.response.unwrap().response.unwrap()
            else {
                panic!("expected created node")
            };
            node.node.unwrap().id
        };
        let a_id = node_id(a.unwrap());
        let b_id = node_id(b.unwrap());
        assert_ne!(a_id, b_id);
        for (client, handle) in [(&mut first, &first_handle), (&mut second, &second_handle)] {
            assert_eq!(find_users(client, handle, None).await.nodes.len(), 2);
        }
        // A long-open handle can update a node created by the other handle.
        execute(
            &mut first,
            &first_handle,
            proto::runtime_request::Request::ApplyBatch(proto::BatchRequest {
                atomic: true,
                allow_deletes: false,
                response_mode: proto::BatchResponseMode::Detailed as i32,
                ops: vec![proto::BatchOperation {
                    op: Some(proto::batch_operation::Op::NodeUpdate(
                        proto::NodeUpdateRequest {
                            model: "User".into(),
                            id: b_id,
                            props: Some(properties("name", "B updated")),
                        },
                    )),
                }],
            }),
        )
        .await
        .unwrap();
        first
            .close_workspace(proto::WorkspaceCloseRequest {
                handle: Some(first_handle.clone()),
            })
            .await
            .unwrap();
        assert_eq!(
            find_users(&mut second, &second_handle, None)
                .await
                .nodes
                .len(),
            2
        );
        execute(
            &mut second,
            &second_handle,
            proto::runtime_request::Request::CreateNode(user_create("C")),
        )
        .await
        .unwrap();
        let stale = execute(
            &mut first,
            &first_handle,
            proto::runtime_request::Request::FindNodes(node_find_with_traversal(
                "User", "Authored", "Post",
            )),
        )
        .await
        .unwrap_err();
        assert_eq!(stale.code(), Code::NotFound);
        second
            .close_workspace(proto::WorkspaceCloseRequest {
                handle: Some(second_handle),
            })
            .await
            .unwrap();
        // After the final close the next handle must recover every write from disk.
        let third_handle = first
            .open_workspace(open.clone())
            .await
            .unwrap()
            .into_inner()
            .handle
            .unwrap();
        assert_eq!(
            find_users(&mut first, &third_handle, None)
                .await
                .nodes
                .len(),
            3
        );
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();
        let (mut restarted, shutdown, server) =
            start_local_service(root.path(), secured_with_policy(Arc::new(AllowPolicy))).await;
        let recovered = restarted
            .open_workspace(open)
            .await
            .unwrap()
            .into_inner()
            .handle
            .unwrap();
        let users = find_users(&mut restarted, &recovered, None).await.nodes;
        assert_eq!(users.len(), 3);
        assert_eq!(
            users.iter().find(|node| node.id == b_id).unwrap().props,
            Some(properties("name", "B updated")),
        );
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn failed_save_is_never_visible_to_other_connections_and_recovers() {
    for (format, extension) in [
        (proto::DurabilityFormat::Json, "json"),
        (proto::DurabilityFormat::Binary, "bin"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join(format!("shared.{extension}.log"));
        let audit = BoundedSecurityAuditSink::default_local();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let service = GrpcWorkspaceService::with_local_workspace_root(
            root.path(),
            secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(Arc::new(audit.clone())),
        )
        .into_server();
        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    let _ = shutdown_rx.await;
                })
                .await
        });
        let connect = || proto::grm_service_client::GrmServiceClient::connect(endpoint.clone());
        let mut first = connect().await.unwrap();
        let mut second = connect().await.unwrap();
        let workspace = proto::WorkspaceRef {
            id: "shared".into(),
        };
        let open = proto::WorkspaceOpenRequest {
            workspace: Some(workspace.clone()),
            snapshot: None,
            format: format as i32,
        };
        let setup = first
            .create_workspace(proto::WorkspaceCreateRequest {
                mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
                workspace: Some(workspace),
                format: format as i32,
                format_version: 0,
            })
            .await
            .unwrap()
            .into_inner()
            .handle
            .unwrap();
        for request in [
            proto::runtime_request::Request::DefineNode(user_model()),
            proto::runtime_request::Request::DefineEdge(knows_model()),
        ] {
            execute(&mut first, &setup, request).await.unwrap();
        }
        let alice = created_node_id(&mut first, &setup, "Alice").await;
        // Reopening checkpoints, so no append log exists when the failures start.
        first
            .close_workspace(proto::WorkspaceCloseRequest {
                handle: Some(setup),
            })
            .await
            .unwrap();
        let first_handle = opened_handle(&mut first, &open).await;
        let second_handle = opened_handle(&mut second, &open).await;
        let before = summary(&mut second, &second_handle).await.unwrap();
        assert_eq!((before.node_count, before.edge_count), (1, 0));

        for unsaved in [
            proto::runtime_request::Request::CreateNode(user_create("Ghost")),
            proto::runtime_request::Request::CreateEdge(knows_create(alice, alice)),
            proto::runtime_request::Request::DefineNode(post_model()),
        ] {
            // A directory where the append log belongs makes the save fail.
            std::fs::create_dir(&log).unwrap();
            let failed = execute(&mut first, &first_handle, unsaved)
                .await
                .unwrap_err();
            assert_eq!(failed.code(), Code::Internal);
            assert!(failed.message().contains("may or may not have been kept"));
            let events = audit.retained_events();
            let runtime = events
                .iter()
                .rev()
                .find(|event| event.stage == SecurityAuditStage::Runtime)
                .unwrap();
            assert_eq!(
                runtime.durability_outcome,
                SecurityAuditDurabilityOutcome::Unknown
            );

            // Refused, not served from memory, for as long as the reload fails.
            let refused = summary(&mut second, &second_handle).await.unwrap_err();
            assert_eq!(refused.code(), Code::Unavailable);
            for status in [&failed, &refused] {
                assert!(
                    !status.message().contains(root.path().to_str().unwrap()),
                    "server paths must not reach clients: {status}"
                );
            }

            std::fs::remove_dir(&log).unwrap();
            assert_eq!(
                summary(&mut second, &second_handle).await.unwrap(),
                before,
                "the unsaved change must not be visible after recovery"
            );
        }

        // Both existing handles keep working, and what they write replays.
        let bob = created_node_id(&mut first, &first_handle, "Bob").await;
        execute(
            &mut second,
            &second_handle,
            proto::runtime_request::Request::CreateEdge(knows_create(alice, bob)),
        )
        .await
        .unwrap();
        assert!(std::fs::metadata(&log).unwrap().len() > 0);
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();

        let (mut restarted, shutdown, server) =
            start_local_service(root.path(), secured_with_policy(Arc::new(AllowPolicy))).await;
        let recovered = opened_handle(&mut restarted, &open).await;
        let after = summary(&mut restarted, &recovered).await.unwrap();
        assert_eq!((after.node_count, after.edge_count), (2, 1));
        assert_eq!(after.node_model_count, before.node_model_count);
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn failed_checkpoint_keeps_workspace_available_and_reports_saved_writes_as_committed() {
    for (format, extension) in [
        (proto::DurabilityFormat::Json, "json"),
        (proto::DurabilityFormat::Binary, "bin"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let backup = root.path().join(format!("shared.{extension}.bak"));
        let audit = BoundedSecurityAuditSink::default_local();
        let (mut client, shutdown, server) = start_local_service(
            root.path(),
            secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(Arc::new(audit.clone())),
        )
        .await;
        let workspace = proto::WorkspaceRef {
            id: "shared".into(),
        };
        let open = proto::WorkspaceOpenRequest {
            workspace: Some(workspace.clone()),
            snapshot: None,
            format: format as i32,
        };
        let writer = client
            .create_workspace(proto::WorkspaceCreateRequest {
                mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
                workspace: Some(workspace),
                format: format as i32,
                format_version: 0,
            })
            .await
            .unwrap()
            .into_inner()
            .handle
            .unwrap();
        let reader = opened_handle(&mut client, &open).await;
        execute(
            &mut client,
            &writer,
            proto::runtime_request::Request::DefineNode(user_model()),
        )
        .await
        .unwrap();

        // As on a nearly full disk: log records are saved, checkpoints are not.
        std::fs::remove_file(&backup).unwrap();
        std::fs::create_dir(&backup).unwrap();
        for index in 1..=10 {
            created_node_id(&mut client, &writer, &format!("User {index}")).await;
            let events = audit.retained_events();
            let durability = events
                .iter()
                .rev()
                .find(|event| event.stage == SecurityAuditStage::Durability)
                .unwrap();
            assert_eq!(
                durability.durability_outcome,
                SecurityAuditDurabilityOutcome::Committed
            );
            let read = summary(&mut client, &reader).await.unwrap();
            assert_eq!(read.node_count, index);
        }
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();

        std::fs::remove_dir(&backup).unwrap();
        let (mut restarted, shutdown, server) =
            start_local_service(root.path(), secured_with_policy(Arc::new(AllowPolicy))).await;
        let recovered = opened_handle(&mut restarted, &open).await;
        let after = summary(&mut restarted, &recovered).await.unwrap();
        assert_eq!(after.node_count, 10);
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn resent_keyed_write_returns_the_original_response_without_writing_again() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("shared.json.log");
    let audit = BoundedSecurityAuditSink::default_local();
    let (mut client, shutdown, server) = start_local_service(
        root.path(),
        secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(Arc::new(audit.clone())),
    )
    .await;
    let workspace = proto::WorkspaceRef {
        id: "shared".into(),
    };
    let open = proto::WorkspaceOpenRequest {
        workspace: Some(workspace.clone()),
        snapshot: None,
        format: proto::DurabilityFormat::Json as i32,
    };
    let first = client
        .create_workspace(proto::WorkspaceCreateRequest {
            mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
            workspace: Some(workspace),
            format: proto::DurabilityFormat::Json as i32,
            format_version: 0,
        })
        .await
        .unwrap()
        .into_inner()
        .handle
        .unwrap();
    let second = opened_handle(&mut client, &open).await;
    let keyed = |handle: &proto::WorkspaceHandle, request, key: &str| {
        let mut request = workspace_request(handle, request).into_inner();
        request.idempotency_key = key.into();
        request
    };

    // A failed save is not remembered, so the same key works once saving does.
    let define = proto::runtime_request::Request::DefineNode(user_model());
    std::fs::create_dir(&log).unwrap();
    let failed = client
        .execute_workspace(keyed(&first, define.clone(), "define"))
        .await
        .unwrap_err();
    assert_eq!(failed.code(), Code::Internal);
    std::fs::remove_dir(&log).unwrap();
    let defined = client
        .execute_workspace(keyed(&first, define, "define"))
        .await
        .unwrap()
        .into_inner();
    assert!(!defined.replayed);

    let batch = |name: &str| {
        proto::runtime_request::Request::ApplyBatch(proto::BatchRequest {
            atomic: true,
            allow_deletes: false,
            response_mode: proto::BatchResponseMode::Detailed as i32,
            ops: vec![proto::BatchOperation {
                op: Some(proto::batch_operation::Op::SchemaDefineNode(
                    proto::DefineNodeRequest {
                        name: name.into(),
                        ..post_model()
                    },
                )),
            }],
        })
    };
    let create = || proto::runtime_request::Request::CreateNode(user_create("Alice"));
    for (key, request) in [("create", create()), ("batch", batch("Post"))] {
        // The copies overlap and arrive on different handles.
        let mut other = client.clone();
        let (a, b) = tokio::join!(
            client.execute_workspace(keyed(&first, request.clone(), key)),
            other.execute_workspace(keyed(&second, request.clone(), key)),
        );
        let (a, b) = (a.unwrap().into_inner(), b.unwrap().into_inner());
        assert_ne!(a.replayed, b.replayed, "exactly one copy should write");
        assert_eq!(a.response, b.response);
        let outcomes: Vec<_> = audit
            .retained_events()
            .iter()
            .filter(|event| event.stage == SecurityAuditStage::Durability)
            .map(|event| event.durability_outcome)
            .collect();
        let [.., x, y] = outcomes.as_slice() else {
            panic!("expected two durability events");
        };
        assert!(
            [*x, *y].contains(&SecurityAuditDurabilityOutcome::Committed)
                && [*x, *y].contains(&SecurityAuditDurabilityOutcome::NotApplicable),
            "a replay must not be audited as another commit: {outcomes:?}"
        );
    }
    let counts = summary(&mut client, &first).await.unwrap();
    assert_eq!((counts.node_count, counts.node_model_count), (1, 2));

    let reused = client
        .execute_workspace(keyed(
            &first,
            proto::runtime_request::Request::CreateNode(user_create("Bob")),
            "create",
        ))
        .await
        .unwrap_err();
    assert_eq!(reused.code(), Code::InvalidArgument);
    assert!(reused.message().contains("different request"), "{reused}");
    let oversized = client
        .execute_workspace(keyed(&first, create(), &"k".repeat(129)))
        .await
        .unwrap_err();
    assert_eq!(oversized.code(), Code::InvalidArgument);
    assert_eq!(summary(&mut client, &first).await.unwrap(), counts);

    // A new key, or none, is a new write.
    for key in ["create-again", "", ""] {
        let written = client
            .execute_workspace(keyed(&first, create(), key))
            .await
            .unwrap()
            .into_inner();
        assert!(!written.replayed);
    }
    let after = summary(&mut client, &first).await.unwrap();
    assert_eq!(after.node_count, 4);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_large_batch_audits_distinct_permissions_and_preserves_denials() {
    for deny_edges in [false, true] {
        let audit_root = tempfile::tempdir().unwrap();
        let audit = Arc::new(DurableSecurityAuditStore::open_default(audit_root.path()).unwrap());
        let policy: Arc<dyn AuthorizationPolicy> = if deny_edges {
            Arc::new(DenyActionPolicy(SecurityAction::EdgeCreate))
        } else {
            Arc::new(AllowPolicy)
        };
        let (mut client, shutdown, server) = start_service(
            secured_with_policy(policy)
                .with_max_batch_operations(200)
                .with_audit_sink(audit.clone()),
        )
        .await;
        let handle = create_workspace(&mut client).await;
        for request in [
            proto::runtime_request::Request::DefineNode(user_model()),
            proto::runtime_request::Request::DefineNode(post_model()),
            proto::runtime_request::Request::DefineEdge(proto::DefineEdgeRequest {
                name: "Authored".into(),
                from_model: "User".into(),
                to_model: "Post".into(),
                id_field: "authoredId".into(),
                fields: vec![],
            }),
        ] {
            execute(&mut client, &handle, request).await.unwrap();
        }
        let mut ops = Vec::new();
        for index in 0..100 {
            let (model, field) = if index % 2 == 0 {
                ("User", "name")
            } else {
                ("Post", "title")
            };
            ops.push(proto::BatchOperation {
                op: Some(proto::batch_operation::Op::NodeCreate(
                    proto::BatchNodeCreate {
                        model: model.into(),
                        props: Some(properties(field, &format!("item-{index}"))),
                        local_ref: Some(format!("item-{index}")),
                    },
                )),
            });
        }
        for _ in 0..100 {
            ops.push(proto::BatchOperation {
                op: Some(proto::batch_operation::Op::EdgeCreate(
                    proto::BatchEdgeCreate {
                        model: "Authored".into(),
                        from: Some(proto::BatchEndpoint {
                            endpoint: Some(proto::batch_endpoint::Endpoint::LocalRef(
                                "item-0".into(),
                            )),
                        }),
                        to: Some(proto::BatchEndpoint {
                            endpoint: Some(proto::batch_endpoint::Endpoint::LocalRef(
                                "item-1".into(),
                            )),
                        }),
                        props: None,
                    },
                )),
            });
        }
        let result = execute(
            &mut client,
            &handle,
            proto::runtime_request::Request::ApplyBatch(proto::BatchRequest {
                atomic: true,
                allow_deletes: false,
                response_mode: proto::BatchResponseMode::Detailed as i32,
                ops,
            }),
        )
        .await;
        if deny_edges {
            assert_eq!(result.unwrap_err().code(), Code::PermissionDenied);
        } else {
            let response = result.unwrap().response.unwrap().response.unwrap();
            let proto::runtime_response::Response::ApplyBatch(batch) = response else {
                panic!("expected batch response")
            };
            assert!(batch.applied);
            assert!(batch.errors.is_empty());
            assert_eq!(batch.operation_count, 200);
            assert_eq!(batch.ids.len(), 200);
        }
        let batch_events: Vec<_> = audit
            .retained_events()
            .into_iter()
            .filter(|event| {
                event
                    .operations
                    .iter()
                    .any(|operation| operation.action == SecurityAction::BatchApply)
            })
            .collect();
        assert!(!batch_events.is_empty());
        for event in &batch_events {
            assert_eq!(event.operations.len(), 4);
            assert_eq!(
                event
                    .operations
                    .iter()
                    .filter(|operation| operation.action == SecurityAction::NodeCreate)
                    .count(),
                2
            );
        }
        assert_eq!(
            find_users(&mut client, &handle, None).await.nodes.len(),
            if deny_edges { 0 } else { 50 }
        );
        assert_eq!(audit.health(), SecurityAuditSinkHealth::Healthy);
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn secured_oversized_batch_audit_reports_limits_before_writes() {
    let audit_root = tempfile::tempdir().unwrap();
    let audit = Arc::new(DurableSecurityAuditStore::open_default(audit_root.path()).unwrap());
    let (mut client, shutdown, server) =
        start_service(secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(audit.clone()))
            .await;
    let handle = create_workspace(&mut client).await;
    // Forty distinct model grants exceed the serialized event byte budget;
    // sixty-five exceed the classification count budget as well.
    for (count, expected_code, expected_detail) in [
        (40, Code::ResourceExhausted, "event exceeds byte limit"),
        (
            65,
            Code::InvalidArgument,
            "classification exceeds bounded limits",
        ),
    ] {
        let ops = (0..count)
            .map(|index| proto::BatchOperation {
                op: Some(proto::batch_operation::Op::SchemaDefineNode(
                    proto::DefineNodeRequest {
                        name: format!("DistinctModel{index}"),
                        id_field: "id".into(),
                        fields: vec![],
                    },
                )),
            })
            .collect();
        let error = execute(
            &mut client,
            &handle,
            proto::runtime_request::Request::ApplyBatch(proto::BatchRequest {
                atomic: true,
                allow_deletes: false,
                response_mode: proto::BatchResponseMode::Detailed as i32,
                ops,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), expected_code);
        assert!(
            error
                .message()
                .contains("request is too large for the security audit record")
        );
        assert!(error.message().contains(expected_detail));
        let response = execute(
            &mut client,
            &handle,
            proto::runtime_request::Request::SchemaList(proto::SchemaListRequest {}),
        )
        .await
        .unwrap()
        .response
        .unwrap()
        .response
        .unwrap();
        let proto::runtime_response::Response::SchemaList(schema) = response else {
            panic!("expected schema response")
        };
        assert!(schema.node_models.is_empty());
        assert_eq!(audit.health(), SecurityAuditSinkHealth::Healthy);
    }
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(user_model()),
    )
    .await
    .unwrap();
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_batch_limit_returns_resource_exhausted_before_runtime() {
    let security = secured_with_policy(Arc::new(AllowPolicy)).with_max_batch_operations(1);
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;

    let over_limit = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::ApplyBatch(proto::BatchRequest {
            atomic: true,
            allow_deletes: false,
            response_mode: proto::BatchResponseMode::Detailed as i32,
            ops: vec![
                proto::BatchOperation {
                    op: Some(proto::batch_operation::Op::SchemaDefineNode(user_model())),
                },
                proto::BatchOperation {
                    op: Some(proto::batch_operation::Op::SchemaDefineNode(
                        proto::DefineNodeRequest {
                            name: "Post".into(),
                            id_field: "postId".into(),
                            fields: vec![],
                        },
                    )),
                },
            ],
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(over_limit.code(), Code::ResourceExhausted);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn authorized_request_still_runs_runtime_validation() {
    let security = secured_with_policy(Arc::new(AllowPolicy));
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(user_model()),
    )
    .await
    .unwrap();

    let invalid = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::CreateNode(proto::NodeCreateRequest {
            model: "User".into(),
            props: Some(proto::PropertyMap { properties: vec![] }),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(invalid.code(), Code::InvalidArgument);
    assert!(
        find_users(&mut client, &handle, None)
            .await
            .nodes
            .is_empty()
    );

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn query_wrappers_include_underlying_node_read_authorization() {
    let security = secured_with_policy(Arc::new(DenyActionPolicy(SecurityAction::NodeRead)));
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(user_model()),
    )
    .await
    .unwrap();

    let query = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::Query(node_find_query("User")),
    )
    .await
    .unwrap_err();
    assert_eq!(query.code(), Code::PermissionDenied);

    let profile = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::Profile(proto::ProfileRequest {
            query: Some(node_find_query("User")),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(profile.code(), Code::PermissionDenied);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn query_wrappers_include_underlying_edge_and_traversal_authorization() {
    let edge_security = secured_with_policy(Arc::new(DenyActionPolicy(SecurityAction::EdgeRead)));
    let (mut edge_client, edge_shutdown, edge_server) = start_service(edge_security).await;
    let edge_handle = create_workspace(&mut edge_client).await;
    let edge = execute(
        &mut edge_client,
        &edge_handle,
        proto::runtime_request::Request::Query(edge_find_query("Authored")),
    )
    .await
    .unwrap_err();
    assert_eq!(edge.code(), Code::PermissionDenied);
    edge_shutdown.send(()).unwrap();
    edge_server.await.unwrap().unwrap();

    let traversal_security = secured_with_policy(Arc::new(DenyResourcePolicy {
        action: SecurityAction::EdgeRead,
        kind: SecurityResourceKind::EdgeModel,
        model: "Authored",
    }));
    let (mut traversal_client, traversal_shutdown, traversal_server) =
        start_service(traversal_security).await;
    let traversal_handle = create_workspace(&mut traversal_client).await;
    let traversal = execute(
        &mut traversal_client,
        &traversal_handle,
        proto::runtime_request::Request::Explain(proto::ExplainRequest {
            query: Some(traversal_query("User", "Authored", "Post")),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(traversal.code(), Code::PermissionDenied);
    traversal_shutdown.send(()).unwrap();
    traversal_server.await.unwrap().unwrap();
}

#[tokio::test]
async fn shipped_read_templates_allow_traversal_only_with_traverse_permission() {
    let templates: serde_json::Value = serde_json::from_str(include_str!(
        "../../examples/secured-local/templates/access-levels.json"
    ))
    .unwrap();

    for template_id in ["owner-bootstrap-admin", "graph-reader"] {
        let template = templates["templates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|template| template["id"] == template_id)
            .unwrap();
        // Use the shipped read/traverse grants; setup and wrapper grants below
        // let the same fixture exercise every traversal entry point.
        let read_permissions: Vec<_> = template["assignments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|assignment| assignment["permissions"].as_array().unwrap())
            .filter_map(|grant| {
                let (action, resource) = match grant["action"].as_str().unwrap() {
                    "node.read" => (SecurityAction::NodeRead, ResourceSelector::AnyNodeModel),
                    "edge.read" => (SecurityAction::EdgeRead, ResourceSelector::AnyEdgeModel),
                    "traverse" => (SecurityAction::Traverse, ResourceSelector::OperationFamily),
                    _ => return None,
                };
                let expected_kind = match resource {
                    ResourceSelector::AnyNodeModel => "any_node_model",
                    ResourceSelector::AnyEdgeModel => "any_edge_model",
                    ResourceSelector::OperationFamily => "operation_family",
                    _ => unreachable!(),
                };
                assert_eq!(grant["resource"]["kind"], expected_kind);
                Some(permission(action, resource))
            })
            .collect();
        assert_eq!(read_permissions.len(), 3);

        for allow_traverse in [true, false] {
            let principal = principal(template_id);
            let mut permissions = read_permissions.clone();
            if !allow_traverse {
                permissions.retain(|grant| grant.action != SecurityAction::Traverse);
            }
            permissions.extend([
                permission(SecurityAction::SchemaDefine, ResourceSelector::AnyNodeModel),
                permission(SecurityAction::SchemaDefine, ResourceSelector::AnyEdgeModel),
                permission(SecurityAction::Query, ResourceSelector::OperationFamily),
                permission(SecurityAction::Explain, ResourceSelector::OperationFamily),
                permission(SecurityAction::Profile, ResourceSelector::OperationFamily),
            ]);
            let security = secured_with_table(
                principal.clone(),
                vec![
                    service_create_assignment(principal.clone()),
                    assignment(
                        principal,
                        PermissionScope::DeploymentLocalAllWorkspaces,
                        permissions,
                    ),
                ],
            );
            let (mut client, shutdown, server) = start_service(security).await;
            let handle = create_workspace(&mut client).await;
            for request in [
                proto::runtime_request::Request::DefineNode(user_model()),
                proto::runtime_request::Request::DefineNode(post_model()),
                proto::runtime_request::Request::DefineEdge(proto::DefineEdgeRequest {
                    name: "Authored".into(),
                    from_model: "User".into(),
                    to_model: "Post".into(),
                    id_field: "authoredId".into(),
                    fields: vec![],
                }),
            ] {
                execute(&mut client, &handle, request).await.unwrap();
            }
            // Ordinary reads must still work without the traversal permission.
            find_users(&mut client, &handle, None).await;
            let mut requests = vec![proto::runtime_request::Request::FindNodes(
                node_find_with_traversal("User", "Authored", "Post"),
            )];
            for action in [
                SecurityAction::Query,
                SecurityAction::Explain,
                SecurityAction::Profile,
            ] {
                requests.push(wrapper_request(
                    action,
                    proto::QueryRequest {
                        query: Some(proto::query_request::Query::NodeFind(
                            node_find_shape_with_traversal("User", "Authored", "Post"),
                        )),
                    },
                ));
            }
            for request in requests {
                let result = execute(&mut client, &handle, request).await;
                if allow_traverse {
                    result.unwrap();
                } else {
                    assert_eq!(result.unwrap_err().code(), Code::PermissionDenied);
                }
            }
            shutdown.send(()).unwrap();
            server.await.unwrap().unwrap();
        }
    }
}

#[tokio::test]
async fn traversal_classifies_destination_models_for_query_and_direct_find() {
    let destination_policy = || {
        Arc::new(DenyResourcePolicy {
            action: SecurityAction::NodeRead,
            kind: SecurityResourceKind::NodeModel,
            model: "Post",
        })
    };

    let (mut query_client, query_shutdown, query_server) =
        start_service(secured_with_policy(destination_policy())).await;
    let query_handle = create_workspace(&mut query_client).await;
    let query = execute(
        &mut query_client,
        &query_handle,
        proto::runtime_request::Request::Query(traversal_query("User", "Authored", "Post")),
    )
    .await
    .unwrap_err();
    assert_eq!(query.code(), Code::PermissionDenied);
    query_shutdown.send(()).unwrap();
    query_server.await.unwrap().unwrap();

    let (mut direct_client, direct_shutdown, direct_server) =
        start_service(secured_with_policy(destination_policy())).await;
    let direct_handle = create_workspace(&mut direct_client).await;
    let direct = execute(
        &mut direct_client,
        &direct_handle,
        proto::runtime_request::Request::FindNodes(node_find_with_traversal(
            "User", "Authored", "Post",
        )),
    )
    .await
    .unwrap_err();
    assert_eq!(direct.code(), Code::PermissionDenied);
    direct_shutdown.send(()).unwrap();
    direct_server.await.unwrap().unwrap();
}

#[tokio::test]
async fn direct_find_traversal_classifies_edge_models() {
    let security = secured_with_policy(Arc::new(DenyResourcePolicy {
        action: SecurityAction::EdgeRead,
        kind: SecurityResourceKind::EdgeModel,
        model: "Authored",
    }));
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;

    let denied = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::FindNodes(node_find_with_traversal(
            "User", "Authored", "Post",
        )),
    )
    .await
    .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_profile_rejects_implicit_edge_traversal_before_authorization() {
    let security = secured_with_policy(Arc::new(AllowPolicy));
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;

    let query = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::Query(implicit_edge_traversal_query("User", "Post")),
    )
    .await
    .unwrap_err();
    assert_eq!(query.code(), Code::InvalidArgument);
    assert_eq!(query.message(), "secured traversal requires edge_model");

    let node_query = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::Query(implicit_edge_node_find_query("User", "Post")),
    )
    .await
    .unwrap_err();
    assert_eq!(node_query.code(), Code::InvalidArgument);
    assert_eq!(
        node_query.message(),
        "secured traversal requires edge_model"
    );

    let direct = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::FindNodes(implicit_edge_node_find("User", "Post")),
    )
    .await
    .unwrap_err();
    assert_eq!(direct.code(), Code::InvalidArgument);
    assert_eq!(direct.message(), "secured traversal requires edge_model");

    let explain = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::Explain(proto::ExplainRequest {
            query: Some(implicit_edge_traversal_query("User", "Post")),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(explain.code(), Code::InvalidArgument);
    assert_eq!(explain.message(), "secured traversal requires edge_model");

    let profile = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::Profile(proto::ProfileRequest {
            query: Some(implicit_edge_traversal_query("User", "Post")),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(profile.code(), Code::InvalidArgument);
    assert_eq!(profile.message(), "secured traversal requires edge_model");

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn security_audit_records_allowed_request_stages_and_service_authored_fields() {
    let audit = BoundedSecurityAuditSink::default_local();
    let security = secured_with_policy(Arc::new(PolicyVersionAssertingPolicy {
        expected: "audit-policy-v1",
    }))
    .with_audit_sink(Arc::new(audit.clone()));
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;

    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::SchemaList(proto::SchemaListRequest {}),
    )
    .await
    .unwrap();

    let events = audit.retained_events();
    let request_id = events.iter().map(|event| event.request_id).max().unwrap();
    let request_events: Vec<_> = events
        .iter()
        .filter(|event| event.request_id == request_id)
        .collect();
    assert_eq!(
        stages(&request_events),
        vec![
            SecurityAuditStage::Attempt,
            SecurityAuditStage::Authentication,
            SecurityAuditStage::Authorization,
            SecurityAuditStage::Admission,
            SecurityAuditStage::Runtime,
            SecurityAuditStage::Durability,
            SecurityAuditStage::Delivery,
        ]
    );
    assert!(request_events.windows(2).all(|pair| {
        pair[0].service_sequence < pair[1].service_sequence
            && pair[0].request_id == pair[1].request_id
    }));

    let authorization = event(&request_events, SecurityAuditStage::Authorization);
    assert_eq!(
        authorization.policy_version.as_deref(),
        Some("audit-policy-v1")
    );
    assert_eq!(authorization.decision, SecurityAuditDecision::Allow);
    assert_eq!(
        authorization.operations[0].action,
        SecurityAction::SchemaInspect
    );
    assert_eq!(
        authorization.operations[0].resource_kind,
        SecurityResourceKind::Workspace
    );
    let principal = authorization.authenticated_principal.as_ref().unwrap();
    assert_eq!(principal.issuer, "test-service");
    assert_eq!(principal.subject, "test-principal");
    assert_eq!(principal.authentication_method, "server-test-fixture");

    let runtime = event(&request_events, SecurityAuditStage::Runtime);
    assert_eq!(
        runtime.runtime_outcome,
        SecurityAuditRuntimeOutcome::Succeeded
    );
    let durability = event(&request_events, SecurityAuditStage::Durability);
    assert_eq!(
        durability.durability_outcome,
        SecurityAuditDurabilityOutcome::NotApplicable
    );
    let delivery = event(&request_events, SecurityAuditStage::Delivery);
    assert_eq!(
        delivery.delivery_outcome,
        SecurityAuditDeliveryOutcome::HandedOff
    );

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn security_audit_records_bounded_identity_overflow_without_retaining_oversized_fields() {
    let actor_audit = BoundedSecurityAuditSink::default_local();
    let actor_security =
        secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(Arc::new(actor_audit.clone()));
    let (mut actor_client, actor_shutdown, actor_server) = start_service(actor_security).await;
    let oversized_actor = "actor".repeat(40);
    let mut actor_request = Request::new(in_memory_workspace_create_request());
    actor_request
        .metadata_mut()
        .insert("x-grm-actor-id", oversized_actor.parse().unwrap());
    let actor_error = actor_client
        .create_workspace(actor_request)
        .await
        .unwrap_err();
    assert_eq!(actor_error.code(), Code::InvalidArgument);
    let actor_events = actor_audit.retained_events();
    let actor_overflow = actor_events
        .iter()
        .find(|event| {
            event.stage == SecurityAuditStage::Authentication
                && event.reason == SecurityAuditReason::ClassificationOverflow
        })
        .unwrap();
    assert!(actor_overflow.asserted_actor.is_none());
    assert!(!format!("{actor_events:?}").contains("actoractoractor"));
    actor_shutdown.send(()).unwrap();
    actor_server.await.unwrap().unwrap();

    let principal_audit = BoundedSecurityAuditSink::default_local();
    let oversized_principal = Principal {
        issuer: "issuer".repeat(40),
        subject: "principal".into(),
        authentication_method: "server-test-fixture".into(),
    };
    let principal_security = secured_with_policy(Arc::new(AllowPolicy))
        .with_authenticator(Arc::new(PrincipalAuthenticator(oversized_principal)))
        .with_audit_sink(Arc::new(principal_audit.clone()));
    let (mut principal_client, principal_shutdown, principal_server) =
        start_service(principal_security).await;
    let principal_error = principal_client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(principal_error.code(), Code::InvalidArgument);
    let principal_events = principal_audit.retained_events();
    let principal_overflow = principal_events
        .iter()
        .find(|event| {
            event.stage == SecurityAuditStage::Authentication
                && event.reason == SecurityAuditReason::ClassificationOverflow
        })
        .unwrap();
    assert!(principal_overflow.authenticated_principal.is_none());
    assert!(!format!("{principal_events:?}").contains("issuerissuerissuer"));
    principal_shutdown.send(()).unwrap();
    principal_server.await.unwrap().unwrap();
}

#[tokio::test]
async fn security_audit_lifecycle_durability_reports_only_supported_evidence() {
    let memory_audit = BoundedSecurityAuditSink::default_local();
    let memory_security =
        secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(Arc::new(memory_audit.clone()));
    let (mut memory_client, memory_shutdown, memory_server) = start_service(memory_security).await;
    let memory_handle = create_workspace(&mut memory_client).await;
    memory_client
        .close_workspace(proto::WorkspaceCloseRequest {
            handle: Some(memory_handle),
        })
        .await
        .unwrap();
    let memory_events = memory_audit.retained_events();
    let create_id = memory_events
        .iter()
        .find(|event| {
            event.stage == SecurityAuditStage::Authorization
                && event
                    .operations
                    .iter()
                    .any(|operation| operation.action == SecurityAction::WorkspaceCreate)
        })
        .unwrap()
        .request_id;
    let close_id = memory_events
        .iter()
        .find(|event| {
            event.stage == SecurityAuditStage::Authorization
                && event
                    .operations
                    .iter()
                    .any(|operation| operation.action == SecurityAction::WorkspaceClose)
        })
        .unwrap()
        .request_id;
    assert_eq!(
        durability_for_request(&memory_events, create_id),
        SecurityAuditDurabilityOutcome::NotApplicable
    );
    assert_eq!(
        durability_for_request(&memory_events, close_id),
        SecurityAuditDurabilityOutcome::NotApplicable
    );
    memory_shutdown.send(()).unwrap();
    memory_server.await.unwrap().unwrap();

    let local_audit = BoundedSecurityAuditSink::default_local();
    let temp = tempfile::tempdir().unwrap();
    let (mut local_client, local_shutdown, local_server) = start_local_service(
        temp.path(),
        secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(Arc::new(local_audit.clone())),
    )
    .await;
    local_client
        .create_workspace(proto::WorkspaceCreateRequest {
            mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
            workspace: Some(proto::WorkspaceRef {
                id: "durable-audit".into(),
            }),
            format: proto::DurabilityFormat::Json as i32,
            format_version: 0,
        })
        .await
        .unwrap();
    let local_events = local_audit.retained_events();
    let local_create_id = local_events
        .iter()
        .find(|event| {
            event.stage == SecurityAuditStage::Authorization
                && event
                    .operations
                    .iter()
                    .any(|operation| operation.action == SecurityAction::WorkspaceCreate)
        })
        .unwrap()
        .request_id;
    assert_eq!(
        durability_for_request(&local_events, local_create_id),
        SecurityAuditDurabilityOutcome::Committed
    );
    local_shutdown.send(()).unwrap();
    local_server.await.unwrap().unwrap();
}

#[tokio::test]
async fn security_audit_keeps_asserted_actor_separate_from_authenticated_principal() {
    let audit = BoundedSecurityAuditSink::default_local();
    let security =
        secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(Arc::new(audit.clone()));
    let (mut client, shutdown, server) = start_service(security).await;
    let mut request = Request::new(in_memory_workspace_create_request());
    request
        .metadata_mut()
        .insert("x-grm-actor-id", "claimed-admin".parse().unwrap());

    client.create_workspace(request).await.unwrap();

    let events = audit.retained_events();
    let authorization = events
        .iter()
        .find(|event| event.stage == SecurityAuditStage::Authorization)
        .unwrap();
    let principal = authorization.authenticated_principal.as_ref().unwrap();
    let asserted = authorization.asserted_actor.as_ref().unwrap();
    assert_eq!(principal.subject, "test-principal");
    assert_eq!(asserted.actor_id, "claimed-admin");
    assert!(!asserted.authenticated);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn security_audit_records_denied_unauthenticated_policy_error_and_malformed_paths() {
    let unauth_audit = BoundedSecurityAuditSink::default_local();
    let (mut unauth_client, unauth_shutdown, unauth_server) = start_service(
        ServiceSecurityConfig::secured().with_audit_sink(Arc::new(unauth_audit.clone())),
    )
    .await;
    let unauth = unauth_client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(unauth.code(), Code::Unauthenticated);
    assert_audit_reason(
        &unauth_audit.retained_events(),
        SecurityAuditStage::Authentication,
        SecurityAuditReason::MissingPrincipal,
    );
    unauth_shutdown.send(()).unwrap();
    unauth_server.await.unwrap().unwrap();

    let denied_audit = BoundedSecurityAuditSink::default_local();
    let (mut denied_client, denied_shutdown, denied_server) = start_service(
        ServiceSecurityConfig::secured()
            .with_authenticator(Arc::new(FixedAuthenticator))
            .with_audit_sink(Arc::new(denied_audit.clone())),
    )
    .await;
    let denied = denied_client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);
    assert_audit_reason(
        &denied_audit.retained_events(),
        SecurityAuditStage::Authorization,
        SecurityAuditReason::NoMatchingPermission,
    );
    denied_shutdown.send(()).unwrap();
    denied_server.await.unwrap().unwrap();

    let policy_error_audit = BoundedSecurityAuditSink::default_local();
    let (mut policy_client, policy_shutdown, policy_server) = start_service(
        secured_with_policy(Arc::new(ErrorActionPolicy(SecurityAction::WorkspaceCreate)))
            .with_audit_sink(Arc::new(policy_error_audit.clone())),
    )
    .await;
    let policy_error = policy_client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(policy_error.code(), Code::Unavailable);
    assert_audit_reason(
        &policy_error_audit.retained_events(),
        SecurityAuditStage::Authorization,
        SecurityAuditReason::PolicyEvaluationFailed,
    );
    policy_shutdown.send(()).unwrap();
    policy_server.await.unwrap().unwrap();

    let malformed_audit = BoundedSecurityAuditSink::default_local();
    let (mut malformed_client, malformed_shutdown, malformed_server) = start_service(
        secured_with_policy(Arc::new(AllowPolicy))
            .with_audit_sink(Arc::new(malformed_audit.clone())),
    )
    .await;
    let malformed = malformed_client
        .execute_workspace(proto::WorkspaceRuntimeRequest {
            handle: None,
            request: None,
            idempotency_key: String::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(malformed.code(), Code::InvalidArgument);
    assert_audit_reason(
        &malformed_audit.retained_events(),
        SecurityAuditStage::Admission,
        SecurityAuditReason::MalformedRequest,
    );
    malformed_shutdown.send(()).unwrap();
    malformed_server.await.unwrap().unwrap();
}

#[tokio::test]
async fn security_audit_records_limit_and_runtime_failures() {
    let limit_audit = BoundedSecurityAuditSink::default_local();
    let limit_security = secured_with_policy(Arc::new(AllowPolicy))
        .with_max_batch_operations(0)
        .with_audit_sink(Arc::new(limit_audit.clone()));
    let (mut limit_client, limit_shutdown, limit_server) = start_service(limit_security).await;
    let limit_handle = create_workspace(&mut limit_client).await;
    let over_limit = execute(
        &mut limit_client,
        &limit_handle,
        proto::runtime_request::Request::ApplyBatch(proto::BatchRequest {
            atomic: true,
            allow_deletes: false,
            response_mode: proto::BatchResponseMode::Summary as i32,
            ops: vec![proto::BatchOperation {
                op: Some(proto::batch_operation::Op::SchemaDefineNode(user_model())),
            }],
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(over_limit.code(), Code::ResourceExhausted);
    assert_audit_reason(
        &limit_audit.retained_events(),
        SecurityAuditStage::Admission,
        SecurityAuditReason::LimitExceeded,
    );
    limit_shutdown.send(()).unwrap();
    limit_server.await.unwrap().unwrap();

    let runtime_audit = BoundedSecurityAuditSink::default_local();
    let (mut runtime_client, runtime_shutdown, runtime_server) = start_service(
        secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(Arc::new(runtime_audit.clone())),
    )
    .await;
    let runtime_handle = create_workspace(&mut runtime_client).await;
    let runtime_failure = execute(
        &mut runtime_client,
        &runtime_handle,
        proto::runtime_request::Request::CreateNode(user_create("value-before-schema")),
    )
    .await
    .unwrap_err();
    assert_eq!(runtime_failure.code(), Code::InvalidArgument);
    let events = runtime_audit.retained_events();
    let runtime = events
        .iter()
        .rev()
        .find(|event| event.stage == SecurityAuditStage::Runtime)
        .unwrap();
    assert_eq!(runtime.reason, SecurityAuditReason::RuntimeFailed);
    assert_eq!(runtime.runtime_outcome, SecurityAuditRuntimeOutcome::Failed);
    assert_eq!(
        runtime.durability_outcome,
        SecurityAuditDurabilityOutcome::NotCommitted
    );
    runtime_shutdown.send(()).unwrap();
    runtime_server.await.unwrap().unwrap();
}

#[tokio::test]
async fn security_audit_redacts_values_and_enforces_bounds_and_retention() {
    let audit = BoundedSecurityAuditSink::new(3, 100_000, Duration::from_secs(60));
    let security =
        secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(Arc::new(audit.clone()));
    let (mut client, shutdown, server) = start_service(security).await;
    let handle = create_workspace(&mut client).await;
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(user_model()),
    )
    .await
    .unwrap();
    execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::CreateNode(user_create("SUPERSECRET")),
    )
    .await
    .unwrap();

    let retained = audit.retained_events();
    assert!(retained.len() <= 3);
    assert!(audit.retained_bytes() <= 100_000);
    let rendered = format!("{retained:?}");
    assert!(!rendered.contains("SUPERSECRET"));
    assert!(!rendered.contains("BEGIN CERTIFICATE"));
    assert!(!rendered.contains("/tmp/"));

    let overflow = execute(
        &mut client,
        &handle,
        proto::runtime_request::Request::DefineNode(proto::DefineNodeRequest {
            name: "X".repeat(129),
            id_field: "id".into(),
            fields: vec![],
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(overflow.code(), Code::InvalidArgument);
    assert_audit_reason(
        &audit.retained_events(),
        SecurityAuditStage::Admission,
        SecurityAuditReason::ClassificationOverflow,
    );

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_profile_audit_backpressure_denies_before_effect_but_anonymous_is_best_effort() {
    let failing = Arc::new(FailingAuditSink::always());
    let (mut secured_client, secured_shutdown, secured_server) =
        start_service(secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(failing.clone()))
            .await;
    let denied = secured_client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Code::Unavailable);
    assert_eq!(failing.attempts(), 1);
    secured_shutdown.send(()).unwrap();
    secured_server.await.unwrap().unwrap();

    let best_effort = Arc::new(FailingAuditSink::always());
    let (mut anonymous_client, anonymous_shutdown, anonymous_server) = start_service(
        ServiceSecurityConfig::anonymous_local().with_audit_sink(best_effort.clone()),
    )
    .await;
    anonymous_client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap();
    assert!(best_effort.attempts() >= 1);
    anonymous_shutdown.send(()).unwrap();
    anonymous_server.await.unwrap().unwrap();

    let visible = BoundedSecurityAuditSink::default_local();
    let (mut visible_client, visible_shutdown, visible_server) = start_service(
        ServiceSecurityConfig::anonymous_local().with_audit_sink(Arc::new(visible.clone())),
    )
    .await;
    visible_client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap();
    assert!(
        visible
            .retained_events()
            .iter()
            .all(|event| event.mode == SecurityAuditMode::BestEffort)
    );
    visible_shutdown.send(()).unwrap();
    visible_server.await.unwrap().unwrap();
}

#[tokio::test]
async fn audit_identity_allocation_failure_is_best_effort_only_for_weaker_profiles() {
    for sink in [
        Arc::new(AllocationFailAuditSink::request()),
        Arc::new(AllocationFailAuditSink::event()),
    ] {
        let (mut client, shutdown, server) =
            start_service(ServiceSecurityConfig::anonymous_local().with_audit_sink(sink.clone()))
                .await;
        client
            .create_workspace(in_memory_workspace_create_request())
            .await
            .unwrap();
        assert!(sink.accepted.lock().unwrap().is_empty());
        assert!(sink.event_allocations.load(Ordering::SeqCst) <= 1);
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();
    }

    for sink in [
        Arc::new(AllocationFailAuditSink::request()),
        Arc::new(AllocationFailAuditSink::event()),
    ] {
        let (mut client, shutdown, server) =
            start_service(secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(sink.clone()))
                .await;
        let denied = client
            .create_workspace(in_memory_workspace_create_request())
            .await
            .unwrap_err();
        assert_eq!(denied.code(), Code::Unavailable);
        assert!(sink.accepted.lock().unwrap().is_empty());
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn durable_sink_failures_preserve_profile_specific_enforcement() {
    let secured_temp = tempfile::tempdir().unwrap();
    let secured_hooks = AuditStoreInstrumentation::default();
    let secured_store = Arc::new(
        DurableSecurityAuditStore::open_with_instrumentation(
            secured_temp.path(),
            32,
            64 * 1024,
            Duration::from_secs(3600),
            secured_hooks.clone(),
        )
        .unwrap(),
    );
    secured_hooks.fail_next(AuditStoreFailurePoint::MetadataTempWrite);
    let (mut secured_client, secured_shutdown, secured_server) = start_service(
        secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(secured_store.clone()),
    )
    .await;
    assert_eq!(
        secured_client
            .create_workspace(in_memory_workspace_create_request())
            .await
            .unwrap_err()
            .code(),
        Code::Unavailable
    );
    assert!(secured_store.retained_events().is_empty());
    secured_shutdown.send(()).unwrap();
    secured_server.await.unwrap().unwrap();

    let best_effort_temp = tempfile::tempdir().unwrap();
    let best_effort_hooks = AuditStoreInstrumentation::default();
    let best_effort_store = Arc::new(
        DurableSecurityAuditStore::open_with_instrumentation(
            best_effort_temp.path(),
            32,
            64 * 1024,
            Duration::from_secs(3600),
            best_effort_hooks.clone(),
        )
        .unwrap(),
    );
    best_effort_hooks.fail_next(AuditStoreFailurePoint::MetadataTempWrite);
    let (mut best_effort_client, best_effort_shutdown, best_effort_server) = start_service(
        ServiceSecurityConfig::anonymous_local().with_audit_sink(best_effort_store.clone()),
    )
    .await;
    best_effort_client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap();
    assert!(best_effort_store.retained_events().is_empty());
    best_effort_shutdown.send(()).unwrap();
    best_effort_server.await.unwrap().unwrap();

    let post_effect_temp = tempfile::tempdir().unwrap();
    let post_effect_hooks = AuditStoreInstrumentation::default();
    let post_effect_store = DurableSecurityAuditStore::open_with_instrumentation(
        post_effect_temp.path(),
        32,
        64 * 1024,
        Duration::from_secs(3600),
        post_effect_hooks.clone(),
    )
    .unwrap();
    let failing = Arc::new(FailDurableAfter {
        store: post_effect_store,
        hooks: post_effect_hooks.clone(),
        fail_after: 4,
        appends: AtomicUsize::new(0),
        failed_once: AtomicBool::new(false),
    });
    let (mut client, shutdown, server) =
        start_service(secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(failing)).await;
    assert!(
        client
            .create_workspace(in_memory_workspace_create_request())
            .await
            .unwrap()
            .into_inner()
            .handle
            .is_some()
    );
    assert!(
        client
            .create_workspace(in_memory_workspace_create_request())
            .await
            .unwrap()
            .into_inner()
            .handle
            .is_some()
    );
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

fn instrumented_audit_store(
    root: &std::path::Path,
    max_events: usize,
) -> (Arc<DurableSecurityAuditStore>, AuditStoreInstrumentation) {
    let hooks = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        root,
        max_events,
        1024 * 1024,
        Duration::from_secs(3600),
        hooks.clone(),
    )
    .unwrap();
    (Arc::new(store), hooks)
}

#[tokio::test]
async fn secured_request_waits_for_the_audit_disk_at_most_twice_even_when_the_log_is_full() {
    const MAX_EVENTS: usize = 80;
    const REQUESTS: u64 = 100;
    let temp = tempfile::tempdir().unwrap();
    let (store, hooks) = instrumented_audit_store(temp.path(), MAX_EVENTS);
    let (mut client, shutdown, server) =
        start_service(secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(store)).await;
    let handle = create_workspace(&mut client).await;
    let before = hooks.stats();
    for _ in 0..REQUESTS {
        summary(&mut client, &handle).await.unwrap();
    }
    let after = hooks.stats();
    let records = after.audit_log_writes - before.audit_log_writes;
    assert_eq!(records, REQUESTS * 7);
    assert!(after.audit_log_syncs - before.audit_log_syncs <= REQUESTS * 2);
    // Trimming and reserving identifiers are shared by many requests.
    assert!(after.compactions > before.compactions, "the log was full");
    assert!(after.compactions - before.compactions <= records / (MAX_EVENTS as u64 / 4));
    assert!(
        after.metadata_replacements - before.metadata_replacements
            <= records.div_ceil(64) + REQUESTS.div_ceil(64)
    );
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_request_that_ends_early_still_leaves_its_audit_records_on_disk() {
    let temp = tempfile::tempdir().unwrap();
    let (store, hooks) = instrumented_audit_store(temp.path(), 1000);
    let (mut client, shutdown, server) =
        start_service(secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(store.clone()))
            .await;
    // Allowed by policy but unknown, so the request ends right after authorization.
    let missing = proto::WorkspaceHandle {
        id: "missing-workspace".into(),
    };
    let error = summary(&mut client, &missing).await.unwrap_err();
    assert_eq!(error.code(), Code::NotFound);
    let events = store.retained_events();
    assert_eq!(
        stages(&events.iter().collect::<Vec<_>>()),
        [
            SecurityAuditStage::Attempt,
            SecurityAuditStage::Authentication,
            SecurityAuditStage::Authorization,
        ]
    );
    let synced = hooks.stats().audit_log_syncs;
    assert_eq!(synced, 1);
    store.sync().unwrap();
    assert_eq!(hooks.stats().audit_log_syncs, synced, "nothing was left");
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_effect_does_not_run_when_its_audit_records_cannot_reach_the_disk() {
    let temp = tempfile::tempdir().unwrap();
    let (store, hooks) = instrumented_audit_store(temp.path(), 1000);
    let (mut client, shutdown, server) =
        start_service(secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(store.clone()))
            .await;
    let handle = create_workspace(&mut client).await;
    let define = || {
        proto::runtime_request::Request::DefineNode(proto::DefineNodeRequest {
            name: "Audited".into(),
            id_field: "auditedId".into(),
            fields: vec![],
        })
    };

    // The first sync of a request is the one before its effect.
    hooks.fail_next(AuditStoreFailurePoint::AuditLogSync);
    let error = execute(&mut client, &handle, define()).await.unwrap_err();
    assert_eq!(error.code(), Code::Unavailable);
    let failed = store.retained_events().last().unwrap().request_id;

    // The next request repairs the store and defines the model.
    execute(&mut client, &handle, define()).await.unwrap();
    assert_eq!(store.health(), SecurityAuditSinkHealth::Healthy);
    let events = store.retained_events();
    let failed = events
        .iter()
        .filter(|event| event.request_id == failed)
        .collect::<Vec<_>>();
    assert!(!failed.is_empty());
    assert!(!stages(&failed).contains(&SecurityAuditStage::Runtime));
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_transient_audit_failure_after_an_effect_is_itself_recorded() {
    let temp = tempfile::tempdir().unwrap();
    let (store, hooks) = instrumented_audit_store(temp.path(), 1000);
    let failing = Arc::new(FailDurableAfter {
        store: store.as_ref().clone(),
        hooks,
        fail_after: 4,
        appends: AtomicUsize::new(0),
        failed_once: AtomicBool::new(false),
    });
    let (mut client, shutdown, server) =
        start_service(secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(failing)).await;
    create_workspace(&mut client).await;
    assert!(
        store
            .retained_events()
            .iter()
            .any(|event| event.reason == SecurityAuditReason::SinkUnavailable)
    );
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn persistent_durable_recovery_failure_keeps_secured_effects_blocked() {
    let temp = tempfile::tempdir().unwrap();
    let hooks = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        32,
        64 * 1024,
        Duration::from_secs(3600),
        hooks.clone(),
    )
    .unwrap();
    let failing = Arc::new(FailDurableAfter {
        store,
        hooks: hooks.clone(),
        fail_after: 4,
        appends: AtomicUsize::new(0),
        failed_once: AtomicBool::new(false),
    });
    let (mut client, shutdown, server) =
        start_service(secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(failing)).await;
    client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap();
    hooks.fail_next(AuditStoreFailurePoint::RecoveryDirectorySync);
    assert_eq!(
        client
            .create_workspace(in_memory_workspace_create_request())
            .await
            .unwrap_err()
            .code(),
        Code::Unavailable
    );
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn degraded_mandatory_audit_status_remains_observable_without_event_details() {
    let temp = tempfile::tempdir().unwrap();
    let hooks = AuditStoreInstrumentation::default();
    let store = DurableSecurityAuditStore::open_with_instrumentation(
        temp.path(),
        32,
        64 * 1024,
        Duration::from_secs(3600),
        hooks.clone(),
    )
    .unwrap();
    let failing = Arc::new(FailDurableAfter {
        store,
        hooks: hooks.clone(),
        fail_after: 4,
        appends: AtomicUsize::new(0),
        failed_once: AtomicBool::new(false),
    });
    let (mut client, shutdown, server) =
        start_service(secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(failing)).await;
    client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap();
    hooks.fail_next(AuditStoreFailurePoint::RecoveryDirectorySync);

    let status = client
        .security_audit_status(proto::SecurityAuditStatusRequest {})
        .await
        .unwrap()
        .into_inner();

    assert_eq!(
        status.security_profile,
        proto::SecurityProfile::Secured as i32
    );
    assert_eq!(
        status.audit_mode,
        proto::SecurityAuditMode::Mandatory as i32
    );
    assert_eq!(
        status.sink_health,
        proto::SecurityAuditSinkHealth::Degraded as i32
    );
    assert!(!status.mandatory_audit_available);
    assert_eq!(status.last_recovery_status_code, "degraded");
    assert!(status.recent_events.is_empty());

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn secured_profile_post_effect_audit_failure_degrades_and_blocks_later_effects() {
    let audit = Arc::new(FailAfterAuditSink::new(4));
    let (mut client, shutdown, server) =
        start_service(secured_with_policy(Arc::new(AllowPolicy)).with_audit_sink(audit.clone()))
            .await;

    let first = client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap()
        .into_inner();
    assert!(first.handle.is_some());
    let accepted = audit.accepted_events();
    let accepted_refs: Vec<_> = accepted.iter().collect();
    assert_eq!(
        stages(&accepted_refs),
        vec![
            SecurityAuditStage::Attempt,
            SecurityAuditStage::Authentication,
            SecurityAuditStage::Authorization,
            SecurityAuditStage::Admission,
        ]
    );
    assert!(audit.attempts() > 4);

    let blocked = client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap_err();
    assert_eq!(blocked.code(), Code::Unavailable);
    assert_eq!(
        blocked.message(),
        "authoritative security audit sink unavailable"
    );

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn mcp_proxy_identity_is_audit_principal_and_caller_is_only_asserted_context() {
    let audit = BoundedSecurityAuditSink::default_local();
    let backend_principal = Principal {
        issuer: "local-mcp-adapter".into(),
        subject: "configured-mtls-client".into(),
        authentication_method: "mtls-certificate".into(),
    };
    let security = secured_with_policy(Arc::new(AllowPolicy))
        .with_authenticator(Arc::new(PrincipalAuthenticator(backend_principal)))
        .with_audit_sink(Arc::new(audit.clone()));
    let (mut client, shutdown, server) = start_service(security).await;
    let mut request = Request::new(in_memory_workspace_create_request());
    request
        .metadata_mut()
        .insert("x-grm-actor-id", "mcp-caller@example.test".parse().unwrap());

    client.create_workspace(request).await.unwrap();

    let events = audit.retained_events();
    let authz = events
        .iter()
        .find(|event| event.stage == SecurityAuditStage::Authorization)
        .unwrap();
    assert_eq!(
        authz.authenticated_principal.as_ref().unwrap().issuer,
        "local-mcp-adapter"
    );
    assert_eq!(
        authz.authenticated_principal.as_ref().unwrap().subject,
        "configured-mtls-client"
    );
    assert_eq!(
        authz.asserted_actor.as_ref().unwrap().actor_id,
        "mcp-caller@example.test"
    );
    assert!(!authz.asserted_actor.as_ref().unwrap().authenticated);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

fn secured_with_policy(policy: Arc<dyn AuthorizationPolicy>) -> ServiceSecurityConfig {
    ServiceSecurityConfig::secured()
        .with_authenticator(Arc::new(FixedAuthenticator))
        .with_policy(policy)
}

fn stages(events: &[&SecurityAuditEvent]) -> Vec<SecurityAuditStage> {
    events.iter().map(|event| event.stage).collect()
}

fn event<'a>(
    events: &'a [&SecurityAuditEvent],
    stage: SecurityAuditStage,
) -> &'a SecurityAuditEvent {
    events.iter().find(|event| event.stage == stage).unwrap()
}

fn assert_audit_reason(
    events: &[SecurityAuditEvent],
    stage: SecurityAuditStage,
    reason: SecurityAuditReason,
) {
    assert!(
        events
            .iter()
            .any(|event| event.stage == stage && event.reason == reason),
        "missing {stage:?}/{reason:?} in {events:#?}"
    );
}

fn durability_for_request(
    events: &[SecurityAuditEvent],
    request_id: u64,
) -> SecurityAuditDurabilityOutcome {
    events
        .iter()
        .find(|event| {
            event.request_id == request_id && event.stage == SecurityAuditStage::Durability
        })
        .unwrap()
        .durability_outcome
}

#[derive(Debug)]
struct FailingAuditSink {
    attempts: AtomicUsize,
}

impl FailingAuditSink {
    fn always() -> Self {
        Self {
            attempts: AtomicUsize::new(0),
        }
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }
}

impl SecurityAuditSink for FailingAuditSink {
    fn append(&self, _event: SecurityAuditEvent) -> Result<(), SecurityAuditSinkError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        Err(SecurityAuditSinkError::Backpressure)
    }

    fn health(&self) -> SecurityAuditSinkHealth {
        SecurityAuditSinkHealth::Degraded
    }
}

#[derive(Debug)]
struct FailAfterAuditSink {
    attempts: AtomicUsize,
    fail_after: usize,
    accepted: Mutex<Vec<SecurityAuditEvent>>,
}

impl FailAfterAuditSink {
    fn new(fail_after: usize) -> Self {
        Self {
            attempts: AtomicUsize::new(0),
            fail_after,
            accepted: Mutex::new(Vec::new()),
        }
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }

    fn accepted_events(&self) -> Vec<SecurityAuditEvent> {
        self.accepted.lock().unwrap().clone()
    }
}

impl SecurityAuditSink for FailAfterAuditSink {
    fn append(&self, event: SecurityAuditEvent) -> Result<(), SecurityAuditSinkError> {
        let attempt = self.attempts.fetch_add(1, Ordering::SeqCst) + 1;
        if attempt > self.fail_after {
            return Err(SecurityAuditSinkError::Backpressure);
        }
        self.accepted.lock().unwrap().push(event);
        Ok(())
    }

    fn health(&self) -> SecurityAuditSinkHealth {
        if self.attempts() > self.fail_after {
            SecurityAuditSinkHealth::Degraded
        } else {
            SecurityAuditSinkHealth::Healthy
        }
    }
}

#[derive(Debug)]
struct AllocationFailAuditSink {
    fail_request: bool,
    fail_event: bool,
    event_allocations: AtomicUsize,
    accepted: Mutex<Vec<SecurityAuditEvent>>,
}

impl AllocationFailAuditSink {
    fn request() -> Self {
        Self {
            fail_request: true,
            fail_event: false,
            event_allocations: AtomicUsize::new(0),
            accepted: Mutex::new(Vec::new()),
        }
    }

    fn event() -> Self {
        Self {
            fail_request: false,
            fail_event: true,
            event_allocations: AtomicUsize::new(0),
            accepted: Mutex::new(Vec::new()),
        }
    }
}

impl SecurityAuditSink for AllocationFailAuditSink {
    fn allocate_request_id(&self) -> Result<u64, SecurityAuditSinkError> {
        if self.fail_request {
            Err(SecurityAuditSinkError::Unavailable)
        } else {
            Ok(100)
        }
    }

    fn allocate_event_identity(&self) -> Result<(u64, u64), SecurityAuditSinkError> {
        self.event_allocations.fetch_add(1, Ordering::SeqCst);
        if self.fail_event {
            Err(SecurityAuditSinkError::Unavailable)
        } else {
            Ok((100, 100))
        }
    }

    fn append(&self, event: SecurityAuditEvent) -> Result<(), SecurityAuditSinkError> {
        self.accepted.lock().unwrap().push(event);
        Ok(())
    }
}

#[derive(Debug)]
struct FailDurableAfter {
    store: DurableSecurityAuditStore,
    hooks: AuditStoreInstrumentation,
    fail_after: usize,
    appends: AtomicUsize,
    failed_once: AtomicBool,
}

impl SecurityAuditSink for FailDurableAfter {
    fn allocate_request_id(&self) -> Result<u64, SecurityAuditSinkError> {
        self.store.allocate_request_id()
    }

    fn allocate_event_identity(&self) -> Result<(u64, u64), SecurityAuditSinkError> {
        self.store.allocate_event_identity()
    }

    fn append(&self, event: SecurityAuditEvent) -> Result<(), SecurityAuditSinkError> {
        let append = self.appends.fetch_add(1, Ordering::SeqCst) + 1;
        if append > self.fail_after && !self.failed_once.swap(true, Ordering::SeqCst) {
            self.hooks.fail_next(AuditStoreFailurePoint::AuditLogWrite);
        }
        self.store.append(event)
    }

    fn health(&self) -> SecurityAuditSinkHealth {
        self.store.health()
    }

    fn try_recover(&self) -> Result<SecurityAuditSinkHealth, SecurityAuditSinkError> {
        self.store.try_recover()
    }

    fn retained_events(&self) -> Vec<SecurityAuditEvent> {
        self.store.retained_events()
    }

    fn retained_bytes(&self) -> usize {
        self.store.retained_bytes()
    }

    fn retention_limits(&self) -> (usize, usize, Duration) {
        self.store.retention_limits()
    }

    fn future_dated_records(&self) -> usize {
        self.store.future_dated_records()
    }
}

fn secured_with_table(
    authenticated_principal: Principal,
    assignments: Vec<PermissionAssignment>,
) -> ServiceSecurityConfig {
    let policy = PermissionTablePolicy::new(PermissionTableConfig {
        version: "test-policy-v1".into(),
        assignments,
    })
    .unwrap();
    ServiceSecurityConfig::secured()
        .with_authenticator(Arc::new(PrincipalAuthenticator(authenticated_principal)))
        .with_policy(Arc::new(policy))
}

fn assignment(
    principal: Principal,
    scope: PermissionScope,
    permissions: Vec<Permission>,
) -> PermissionAssignment {
    PermissionAssignment {
        principal,
        scope,
        permissions,
    }
}

fn service_create_assignment(principal: Principal) -> PermissionAssignment {
    assignment(
        principal,
        PermissionScope::Service,
        vec![permission(
            SecurityAction::WorkspaceCreate,
            ResourceSelector::Service,
        )],
    )
}

fn permission(action: SecurityAction, resource: ResourceSelector) -> Permission {
    Permission { action, resource }
}

fn principal(kind: &str) -> Principal {
    Principal {
        issuer: format!("test-{kind}"),
        subject: "principal".into(),
        authentication_method: format!("{kind}-test-fixture"),
    }
}

fn wrapper_request(
    action: SecurityAction,
    query: proto::QueryRequest,
) -> proto::runtime_request::Request {
    match action {
        SecurityAction::Query => proto::runtime_request::Request::Query(query),
        SecurityAction::Explain => {
            proto::runtime_request::Request::Explain(proto::ExplainRequest { query: Some(query) })
        }
        SecurityAction::Profile => {
            proto::runtime_request::Request::Profile(proto::ProfileRequest { query: Some(query) })
        }
        other => panic!("unsupported wrapper action in test: {other:?}"),
    }
}

fn snapshot(id: &str) -> proto::SnapshotHandle {
    proto::SnapshotHandle {
        id: id.into(),
        etag: "etag".into(),
    }
}

async fn start_service(
    security: ServiceSecurityConfig,
) -> (
    proto::grm_service_client::GrmServiceClient<Channel>,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = GrpcWorkspaceService::new(security).into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });
    let client = proto::grm_service_client::GrmServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();
    (client, shutdown_tx, server)
}

async fn start_local_service(
    root: &std::path::Path,
    security: ServiceSecurityConfig,
) -> (
    proto::grm_service_client::GrmServiceClient<Channel>,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = GrpcWorkspaceService::with_local_workspace_root(root, security).into_server();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
            .await
    });
    let client = proto::grm_service_client::GrmServiceClient::connect(format!("http://{addr}"))
        .await
        .unwrap();
    (client, shutdown_tx, server)
}

async fn create_workspace(
    client: &mut proto::grm_service_client::GrmServiceClient<Channel>,
) -> proto::WorkspaceHandle {
    client
        .create_workspace(in_memory_workspace_create_request())
        .await
        .unwrap()
        .into_inner()
        .handle
        .unwrap()
}

fn in_memory_workspace_create_request() -> proto::WorkspaceCreateRequest {
    proto::WorkspaceCreateRequest {
        mode: proto::WorkspaceCreateMode::InMemory as i32,
        workspace: None,
        format: proto::DurabilityFormat::Json as i32,
        format_version: 0,
    }
}

async fn execute(
    client: &mut proto::grm_service_client::GrmServiceClient<Channel>,
    handle: &proto::WorkspaceHandle,
    request: proto::runtime_request::Request,
) -> Result<proto::WorkspaceRuntimeResponse, tonic::Status> {
    client
        .execute_workspace(workspace_request(handle, request))
        .await
        .map(|response| response.into_inner())
}

fn workspace_request(
    handle: &proto::WorkspaceHandle,
    request: proto::runtime_request::Request,
) -> Request<proto::WorkspaceRuntimeRequest> {
    Request::new(proto::WorkspaceRuntimeRequest {
        handle: Some(handle.clone()),
        request: Some(proto::RuntimeRequest {
            request: Some(request),
        }),
        idempotency_key: String::new(),
    })
}

async fn opened_handle(
    client: &mut proto::grm_service_client::GrmServiceClient<Channel>,
    open: &proto::WorkspaceOpenRequest,
) -> proto::WorkspaceHandle {
    client
        .open_workspace(open.clone())
        .await
        .unwrap()
        .into_inner()
        .handle
        .unwrap()
}

async fn summary(
    client: &mut proto::grm_service_client::GrmServiceClient<Channel>,
    handle: &proto::WorkspaceHandle,
) -> Result<proto::SummaryResponse, tonic::Status> {
    let request = proto::runtime_request::Request::Summary(proto::SummaryRequest {});
    let response = execute(client, handle, request).await?;
    match response.response.unwrap().response.unwrap() {
        proto::runtime_response::Response::Summary(response) => Ok(response),
        other => panic!("expected Summary response, got {other:?}"),
    }
}

async fn created_node_id(
    client: &mut proto::grm_service_client::GrmServiceClient<Channel>,
    handle: &proto::WorkspaceHandle,
    name: &str,
) -> i64 {
    let request = proto::runtime_request::Request::CreateNode(user_create(name));
    let response = execute(client, handle, request).await.unwrap();
    match response.response.unwrap().response.unwrap() {
        proto::runtime_response::Response::CreateNode(response) => response.node.unwrap().id,
        other => panic!("expected CreateNode response, got {other:?}"),
    }
}

fn knows_model() -> proto::DefineEdgeRequest {
    proto::DefineEdgeRequest {
        name: "Knows".into(),
        from_model: "User".into(),
        to_model: "User".into(),
        id_field: "knowsId".into(),
        fields: vec![],
    }
}

fn knows_create(from: i64, to: i64) -> proto::EdgeCreateRequest {
    proto::EdgeCreateRequest {
        model: "Knows".into(),
        from,
        to,
        props: None,
    }
}

async fn find_users(
    client: &mut proto::grm_service_client::GrmServiceClient<Channel>,
    handle: &proto::WorkspaceHandle,
    id: Option<i64>,
) -> proto::NodeFindResponse {
    let response = execute(
        client,
        handle,
        proto::runtime_request::Request::FindNodes(proto::NodeFindRequest {
            model: "User".into(),
            predicates: vec![],
            end_predicates: vec![],
            edge_predicates: vec![],
            traversals: vec![],
            order: vec![],
            limit: None,
            offset: None,
            id,
            return_mode: None,
        }),
    )
    .await
    .unwrap();
    match response.response.unwrap().response.unwrap() {
        proto::runtime_response::Response::FindNodes(response) => response,
        other => panic!("expected FindNodes response, got {other:?}"),
    }
}

fn user_model() -> proto::DefineNodeRequest {
    proto::DefineNodeRequest {
        name: "User".into(),
        id_field: "userId".into(),
        fields: vec![proto::FieldSpec {
            name: "name".into(),
            value_type: proto::FieldValueType::String as i32,
            required: true,
        }],
    }
}

fn post_model() -> proto::DefineNodeRequest {
    proto::DefineNodeRequest {
        name: "Post".into(),
        id_field: "postId".into(),
        fields: vec![proto::FieldSpec {
            name: "title".into(),
            value_type: proto::FieldValueType::String as i32,
            required: true,
        }],
    }
}

fn user_create(name: &str) -> proto::NodeCreateRequest {
    proto::NodeCreateRequest {
        model: "User".into(),
        props: Some(properties("name", name)),
    }
}

fn node_find_query(model: &str) -> proto::QueryRequest {
    proto::QueryRequest {
        query: Some(proto::query_request::Query::NodeFind(node_find_shape(
            model,
        ))),
    }
}

fn edge_find_query(model: &str) -> proto::QueryRequest {
    proto::QueryRequest {
        query: Some(proto::query_request::Query::EdgeFind(
            proto::EdgeFindShape {
                model: model.into(),
                predicates: vec![],
                order: vec![],
                limit: None,
                offset: None,
                id: None,
                from: None,
                to: None,
            },
        )),
    }
}

fn traversal_query(root_model: &str, edge_model: &str, end_model: &str) -> proto::QueryRequest {
    proto::QueryRequest {
        query: Some(proto::query_request::Query::Traversal(
            proto::TraversalRequest {
                root: Some(node_find_shape_with_traversal(
                    root_model, edge_model, end_model,
                )),
            },
        )),
    }
}

fn implicit_edge_traversal_query(root_model: &str, end_model: &str) -> proto::QueryRequest {
    proto::QueryRequest {
        query: Some(proto::query_request::Query::Traversal(
            proto::TraversalRequest {
                root: Some(node_find_shape_with_steps(
                    root_model,
                    vec![implicit_edge_traversal_step(end_model)],
                )),
            },
        )),
    }
}

fn implicit_edge_node_find_query(root_model: &str, end_model: &str) -> proto::QueryRequest {
    proto::QueryRequest {
        query: Some(proto::query_request::Query::NodeFind(
            node_find_shape_with_steps(root_model, vec![implicit_edge_traversal_step(end_model)]),
        )),
    }
}

fn implicit_edge_node_find(root_model: &str, end_model: &str) -> proto::NodeFindRequest {
    proto::NodeFindRequest {
        model: root_model.into(),
        predicates: vec![],
        end_predicates: vec![],
        edge_predicates: vec![],
        traversals: vec![implicit_edge_traversal_step(end_model)],
        order: vec![],
        limit: None,
        offset: None,
        id: None,
        return_mode: None,
    }
}

fn node_find_with_traversal(
    root_model: &str,
    edge_model: &str,
    end_model: &str,
) -> proto::NodeFindRequest {
    proto::NodeFindRequest {
        model: root_model.into(),
        predicates: vec![],
        end_predicates: vec![],
        edge_predicates: vec![],
        traversals: vec![traversal_step(edge_model, end_model)],
        order: vec![],
        limit: None,
        offset: None,
        id: None,
        return_mode: None,
    }
}

fn node_find_shape_with_traversal(
    root_model: &str,
    edge_model: &str,
    end_model: &str,
) -> proto::NodeFindShape {
    node_find_shape_with_steps(root_model, vec![traversal_step(edge_model, end_model)])
}

fn node_find_shape_with_steps(
    root_model: &str,
    traversals: Vec<proto::TraversalStep>,
) -> proto::NodeFindShape {
    let mut shape = node_find_shape(root_model);
    shape.traversals = traversals;
    shape
}

fn traversal_step(edge_model: &str, end_model: &str) -> proto::TraversalStep {
    proto::TraversalStep {
        direction: proto::TraversalDirection::Out as i32,
        edge_model: Some(edge_model.into()),
        end_model: end_model.into(),
    }
}

fn implicit_edge_traversal_step(end_model: &str) -> proto::TraversalStep {
    proto::TraversalStep {
        direction: proto::TraversalDirection::Out as i32,
        edge_model: None,
        end_model: end_model.into(),
    }
}

fn node_find_shape(model: &str) -> proto::NodeFindShape {
    proto::NodeFindShape {
        model: model.into(),
        predicates: vec![],
        end_predicates: vec![],
        edge_predicates: vec![],
        traversals: vec![],
        order: vec![],
        limit: None,
        offset: None,
        id: None,
        return_mode: None,
    }
}

fn properties(name: &str, value: &str) -> proto::PropertyMap {
    proto::PropertyMap {
        properties: vec![proto::Property {
            name: name.into(),
            value: Some(proto::PropertyValue {
                kind: Some(proto::property_value::Kind::StringValue(value.into())),
            }),
        }],
    }
}

#[tokio::test]
async fn secured_create_at_format_version_1_records_the_authenticated_principal() {
    let root = tempfile::tempdir().unwrap();
    let agent = Principal {
        issuer: "grm-test-ca".into(),
        subject: "agent-7".into(),
        authentication_method: grm_service_api::MTLS_CERTIFICATE_AUTHENTICATION_METHOD.into(),
    };
    // Create permission alone is enough.
    let (mut client, shutdown, server) = start_local_service(
        root.path(),
        secured_with_table(agent.clone(), vec![service_create_assignment(agent)]),
    )
    .await;
    // An asserted actor does not replace the authenticated principal.
    let mut request = Request::new(proto::WorkspaceCreateRequest {
        format_version: 1,
        ..local_workspace_create_request("versioned-memory")
    });
    request.metadata_mut().insert(
        grm_service_api::GRM_ACTOR_ID_METADATA,
        "someone-else".parse().unwrap(),
    );
    client.create_workspace(request).await.unwrap();

    let log = root.path().join("versioned-memory.bin.migrations.jsonl");
    let records: Vec<serde_json::Value> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 2);
    for record in &records {
        assert_eq!(record["operator"], "agent-7");
        assert_eq!(record["operatorIssuer"], "grm-test-ca");
        assert_eq!(record["operatorSource"], "mtls-certificate");
    }
    assert_eq!(records[1]["status"], "verified");

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}
