//! Split-ready service API contract artifacts for GRM.
//!
//! This crate intentionally contains the protobuf source contract rather than a
//! daemon or hosted transport policy. It is client-facing and can be split from
//! the monorepo later without depending on private daemon internals. The local
//! gRPC shell is a transport proof over the in-process workspace service.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Error;
use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use ring::digest;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::Mutex;
use tonic::metadata::MetadataMap;
use tonic::transport::{
    Certificate, Channel, ClientTlsConfig, Endpoint, Identity, ServerTlsConfig,
};
use tonic::{Request, Response, Status};

mod audit_store;
pub use audit_store::{
    AuditStoreFailurePoint, AuditStoreInstrumentation, AuditStoreIoStats,
    DurableSecurityAuditStore, SecurityAuditRetention, SecurityAuditStoreOpenError,
    SecurityAuditStoreOpenState, SecurityAuditStoreRecovery,
};

mod select;
pub use select::{
    SelectColumn, SelectOrder, SelectOrderBy, SelectRequest, SelectStep, select_response_from_proto,
};

#[allow(warnings)]
pub mod proto {
    include!(concat!(env!("OUT_DIR"), "/grm.service.v1.rs"));
}

pub use proto::grm_service_server::GrmServiceServer;

pub const PROTO_PACKAGE: &str = "grm.service.v1";
pub const PROTO_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/proto");

pub const PROTO_FILES: &[&str] = &[
    "grm/service/v1/common.proto",
    "grm/service/v1/schema.proto",
    "grm/service/v1/node.proto",
    "grm/service/v1/edge.proto",
    "grm/service/v1/query.proto",
    "grm/service/v1/batch.proto",
    "grm/service/v1/admin.proto",
    "grm/service/v1/workspace.proto",
    "grm/service/v1/service.proto",
];

pub const GRM_SERVICE_TLS_CA_CERT_ENV: &str = "GRM_SERVICE_TLS_CA_CERT";
pub const GRM_SERVICE_TLS_DOMAIN_NAME_ENV: &str = "GRM_SERVICE_TLS_DOMAIN_NAME";
pub const GRM_SERVICE_TLS_CLIENT_CERT_ENV: &str = "GRM_SERVICE_TLS_CLIENT_CERT";
pub const GRM_SERVICE_TLS_CLIENT_KEY_ENV: &str = "GRM_SERVICE_TLS_CLIENT_KEY";
pub const GRM_SERVICE_TLS_SERVER_CERT_ENV: &str = "GRM_SERVICE_TLS_SERVER_CERT";
pub const GRM_SERVICE_TLS_SERVER_KEY_ENV: &str = "GRM_SERVICE_TLS_SERVER_KEY";
pub const GRM_SERVICE_TLS_CLIENT_CA_CERT_ENV: &str = "GRM_SERVICE_TLS_CLIENT_CA_CERT";
pub const GRM_ACTOR_ID_METADATA: &str = "x-grm-actor-id";

#[derive(Debug)]
pub enum GrpcTlsConfigError {
    MissingPair {
        cert_env: &'static str,
        key_env: &'static str,
    },
    MissingRequired {
        env: &'static str,
        required_by: &'static str,
    },
    ReadFile {
        path: PathBuf,
        source: std::io::Error,
    },
    Transport(tonic::transport::Error),
}

impl fmt::Display for GrpcTlsConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingPair { cert_env, key_env } => write!(
                f,
                "{cert_env} and {key_env} must both be set when either is configured"
            ),
            Self::MissingRequired { env, required_by } => {
                write!(f, "{env} is required when {required_by} is configured")
            }
            Self::ReadFile { path, source } => {
                write!(f, "failed to read TLS file '{}': {source}", path.display())
            }
            Self::Transport(error) => write!(f, "invalid gRPC TLS configuration: {error}"),
        }
    }
}

impl Error for GrpcTlsConfigError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::ReadFile { source, .. } => Some(source),
            Self::Transport(error) => Some(error),
            Self::MissingPair { .. } | Self::MissingRequired { .. } => None,
        }
    }
}

impl From<GrpcTlsConfigError> for grm_rs::GrmError {
    fn from(error: GrpcTlsConfigError) -> Self {
        Self::Backend(error.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcClientTlsOptions {
    pub ca_certificate_path: PathBuf,
    pub domain_name: String,
    pub identity_certificate_path: Option<PathBuf>,
    pub identity_private_key_path: Option<PathBuf>,
}

impl GrpcClientTlsOptions {
    pub fn new(ca_certificate_path: impl Into<PathBuf>) -> Self {
        Self {
            ca_certificate_path: ca_certificate_path.into(),
            domain_name: "localhost".into(),
            identity_certificate_path: None,
            identity_private_key_path: None,
        }
    }

    pub fn with_domain_name(mut self, domain_name: impl Into<String>) -> Self {
        self.domain_name = domain_name.into();
        self
    }

    pub fn with_identity(
        mut self,
        certificate_path: impl Into<PathBuf>,
        private_key_path: impl Into<PathBuf>,
    ) -> Self {
        self.identity_certificate_path = Some(certificate_path.into());
        self.identity_private_key_path = Some(private_key_path.into());
        self
    }

    pub fn has_identity(&self) -> bool {
        self.identity_certificate_path.is_some()
    }

    pub fn from_env() -> Result<Option<Self>, GrpcTlsConfigError> {
        let ca_certificate_path = std::env::var_os(GRM_SERVICE_TLS_CA_CERT_ENV);
        let identity = optional_path_pair(
            GRM_SERVICE_TLS_CLIENT_CERT_ENV,
            GRM_SERVICE_TLS_CLIENT_KEY_ENV,
        )?;
        let Some(ca_certificate_path) = ca_certificate_path else {
            if identity.is_some() {
                return Err(GrpcTlsConfigError::MissingRequired {
                    env: GRM_SERVICE_TLS_CA_CERT_ENV,
                    required_by: GRM_SERVICE_TLS_CLIENT_CERT_ENV,
                });
            }
            return Ok(None);
        };
        let domain_name =
            std::env::var(GRM_SERVICE_TLS_DOMAIN_NAME_ENV).unwrap_or_else(|_| "localhost".into());
        let (identity_certificate_path, identity_private_key_path) = identity
            .map(|(cert, key)| (Some(cert), Some(key)))
            .unwrap_or((None, None));
        Ok(Some(Self {
            ca_certificate_path: PathBuf::from(ca_certificate_path),
            domain_name,
            identity_certificate_path,
            identity_private_key_path,
        }))
    }

    fn client_tls_config(&self) -> Result<ClientTlsConfig, GrpcTlsConfigError> {
        let ca = read_tls_file(&self.ca_certificate_path)?;
        let mut config = ClientTlsConfig::new()
            .ca_certificate(Certificate::from_pem(ca))
            .domain_name(self.domain_name.clone());
        match (
            &self.identity_certificate_path,
            &self.identity_private_key_path,
        ) {
            (Some(cert), Some(key)) => {
                config = config.identity(Identity::from_pem(
                    read_tls_file(cert)?,
                    read_tls_file(key)?,
                ));
            }
            (None, None) => {}
            _ => {
                return Err(GrpcTlsConfigError::MissingPair {
                    cert_env: GRM_SERVICE_TLS_CLIENT_CERT_ENV,
                    key_env: GRM_SERVICE_TLS_CLIENT_KEY_ENV,
                });
            }
        }
        Ok(config)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcServerTlsOptions {
    pub certificate_path: PathBuf,
    pub private_key_path: PathBuf,
    pub client_ca_certificate_path: Option<PathBuf>,
}

impl GrpcServerTlsOptions {
    pub fn new(certificate_path: impl Into<PathBuf>, private_key_path: impl Into<PathBuf>) -> Self {
        Self {
            certificate_path: certificate_path.into(),
            private_key_path: private_key_path.into(),
            client_ca_certificate_path: None,
        }
    }

    pub fn with_client_ca(mut self, client_ca_certificate_path: impl Into<PathBuf>) -> Self {
        self.client_ca_certificate_path = Some(client_ca_certificate_path.into());
        self
    }

    pub fn requires_client_authentication(&self) -> bool {
        self.client_ca_certificate_path.is_some()
    }

    pub fn from_env() -> Result<Option<Self>, GrpcTlsConfigError> {
        let cert = std::env::var_os(GRM_SERVICE_TLS_SERVER_CERT_ENV);
        let key = std::env::var_os(GRM_SERVICE_TLS_SERVER_KEY_ENV);
        let client_ca = std::env::var_os(GRM_SERVICE_TLS_CLIENT_CA_CERT_ENV);
        match (cert, key) {
            (None, None) if client_ca.is_none() => Ok(None),
            (None, None) => Err(GrpcTlsConfigError::MissingRequired {
                env: GRM_SERVICE_TLS_SERVER_CERT_ENV,
                required_by: GRM_SERVICE_TLS_CLIENT_CA_CERT_ENV,
            }),
            (Some(certificate_path), Some(private_key_path)) => Ok(Some(Self {
                certificate_path: PathBuf::from(certificate_path),
                private_key_path: PathBuf::from(private_key_path),
                client_ca_certificate_path: client_ca.map(PathBuf::from),
            })),
            _ => Err(GrpcTlsConfigError::MissingPair {
                cert_env: GRM_SERVICE_TLS_SERVER_CERT_ENV,
                key_env: GRM_SERVICE_TLS_SERVER_KEY_ENV,
            }),
        }
    }

    pub fn server_tls_config(&self) -> Result<ServerTlsConfig, GrpcTlsConfigError> {
        let cert = read_tls_file(&self.certificate_path)?;
        let key = read_tls_file(&self.private_key_path)?;
        let mut config = ServerTlsConfig::new().identity(Identity::from_pem(cert, key));
        if let Some(client_ca) = &self.client_ca_certificate_path {
            config = config.client_ca_root(Certificate::from_pem(read_tls_file(client_ca)?));
        }
        Ok(config)
    }
}

pub async fn grpc_channel(
    endpoint: impl Into<String>,
    tls: Option<&GrpcClientTlsOptions>,
) -> GrpcWorkspaceClientResult<Channel> {
    let endpoint = endpoint.into();
    let mut builder =
        Endpoint::from_shared(endpoint).map_err(GrpcWorkspaceClientError::Transport)?;
    if let Some(tls) = tls {
        builder = builder
            .tls_config(
                tls.client_tls_config()
                    .map_err(GrpcWorkspaceClientError::TlsConfig)?,
            )
            .map_err(GrpcWorkspaceClientError::Transport)?;
    }
    builder
        .connect()
        .await
        .map_err(GrpcWorkspaceClientError::Transport)
}

pub async fn grpc_security_status(
    endpoint: impl Into<String>,
    tls: Option<GrpcClientTlsOptions>,
) -> GrpcWorkspaceClientResult<proto::SecurityStatusResponse> {
    let channel = grpc_channel(endpoint, tls.as_ref()).await?;
    proto::grm_service_client::GrmServiceClient::new(channel)
        .security_status(proto::SecurityStatusRequest {})
        .await
        .map(|response| response.into_inner())
        .map_err(GrpcWorkspaceClientError::from)
}

pub async fn grpc_security_audit_status(
    endpoint: impl Into<String>,
    tls: Option<GrpcClientTlsOptions>,
) -> GrpcWorkspaceClientResult<proto::SecurityAuditStatusResponse> {
    let channel = grpc_channel(endpoint, tls.as_ref()).await?;
    proto::grm_service_client::GrmServiceClient::new(channel)
        .security_audit_status(proto::SecurityAuditStatusRequest {})
        .await
        .map(|response| response.into_inner())
        .map_err(GrpcWorkspaceClientError::from)
}

fn read_tls_file(path: &Path) -> Result<Vec<u8>, GrpcTlsConfigError> {
    fs::read(path).map_err(|source| GrpcTlsConfigError::ReadFile {
        path: path.to_path_buf(),
        source,
    })
}

fn optional_path_pair(
    cert_env: &'static str,
    key_env: &'static str,
) -> Result<Option<(PathBuf, PathBuf)>, GrpcTlsConfigError> {
    match (std::env::var_os(cert_env), std::env::var_os(key_env)) {
        (None, None) => Ok(None),
        (Some(cert), Some(key)) => Ok(Some((PathBuf::from(cert), PathBuf::from(key)))),
        _ => Err(GrpcTlsConfigError::MissingPair { cert_env, key_env }),
    }
}

#[derive(Debug)]
pub enum WorkspaceServiceError {
    Runtime(grm_rs::GrmError),
    WorkspaceAlreadyExists {
        workspace: WorkspaceRef,
    },
    /// Open named a workspace that has no files in the workspace directory.
    WorkspaceNotFound {
        workspace: WorkspaceRef,
    },
    UnknownWorkspaceHandle {
        handle: WorkspaceHandle,
    },
    UnknownSnapshotHandle {
        snapshot: SnapshotHandle,
    },
    UnsupportedWorkspaceOperation(&'static str),
    /// Saving failed after the change was applied in memory. Whether it reached
    /// disk is unknown until the workspace is reloaded.
    WorkspaceSaveFailed(grm_rs::GrmError),
    /// An earlier save failed and the workspace could not be reloaded yet. The
    /// request was not applied.
    WorkspaceReloadFailed(grm_rs::GrmError),
}

impl fmt::Display for WorkspaceServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Runtime(error) => write!(f, "{error}"),
            Self::WorkspaceAlreadyExists { workspace } => {
                write!(
                    f,
                    "workspace '{}' already exists; use open mode",
                    workspace.id
                )
            }
            Self::WorkspaceNotFound { workspace } => {
                write!(
                    f,
                    "workspace '{}' does not exist; use create mode",
                    workspace.id
                )
            }
            Self::UnknownWorkspaceHandle { handle } => {
                write!(f, "unknown workspace handle '{}'", handle.id)
            }
            Self::UnknownSnapshotHandle { snapshot } => {
                write!(f, "unknown workspace snapshot handle '{}'", snapshot.id)
            }
            Self::UnsupportedWorkspaceOperation(operation) => {
                write!(f, "workspace operation is not supported: {operation}")
            }
            // The underlying errors name server-local paths, so clients get only
            // the outcome; the service logs the detail.
            Self::WorkspaceSaveFailed(_) => f.write_str(
                "the workspace could not be saved, so this change may or may not have been kept; \
                 check whether it exists before retrying",
            ),
            Self::WorkspaceReloadFailed(_) => f.write_str(
                "the workspace is unavailable: an earlier save failed and it could not be \
                 reloaded from disk; this request was not applied and can be retried",
            ),
        }
    }
}

impl Error for WorkspaceServiceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Runtime(error)
            | Self::WorkspaceSaveFailed(error)
            | Self::WorkspaceReloadFailed(error) => Some(error),
            Self::WorkspaceAlreadyExists { .. }
            | Self::WorkspaceNotFound { .. }
            | Self::UnknownWorkspaceHandle { .. }
            | Self::UnknownSnapshotHandle { .. }
            | Self::UnsupportedWorkspaceOperation(_) => None,
        }
    }
}

impl From<grm_rs::GrmError> for WorkspaceServiceError {
    fn from(error: grm_rs::GrmError) -> Self {
        Self::Runtime(error)
    }
}

pub type WorkspaceServiceResult<T> = std::result::Result<T, WorkspaceServiceError>;

#[derive(Debug)]
pub enum GrpcWorkspaceClientError {
    Transport(tonic::transport::Error),
    TlsConfig(GrpcTlsConfigError),
    Status(Box<tonic::Status>),
    MissingField(&'static str),
    Runtime(grm_rs::GrmError),
    UnexpectedResponse(&'static str),
}

impl fmt::Display for GrpcWorkspaceClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => write!(f, "gRPC transport error: {error}"),
            Self::TlsConfig(error) => write!(f, "{error}"),
            Self::Status(status) => write!(f, "gRPC service error: {status}"),
            Self::MissingField(field) => write!(f, "gRPC response missing required field {field}"),
            Self::Runtime(error) => write!(f, "{error}"),
            Self::UnexpectedResponse(expected) => {
                write!(f, "gRPC response was not the expected {expected}")
            }
        }
    }
}

impl Error for GrpcWorkspaceClientError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            Self::TlsConfig(error) => Some(error),
            Self::Status(status) => Some(status),
            Self::Runtime(error) => Some(error),
            Self::MissingField(_) => None,
            Self::UnexpectedResponse(_) => None,
        }
    }
}

impl From<tonic::transport::Error> for GrpcWorkspaceClientError {
    fn from(error: tonic::transport::Error) -> Self {
        Self::Transport(error)
    }
}

impl From<tonic::Status> for GrpcWorkspaceClientError {
    fn from(status: tonic::Status) -> Self {
        Self::Status(Box::new(status))
    }
}

impl From<grm_rs::GrmError> for GrpcWorkspaceClientError {
    fn from(error: grm_rs::GrmError) -> Self {
        Self::Runtime(error)
    }
}

pub type GrpcWorkspaceClientResult<T> = std::result::Result<T, GrpcWorkspaceClientError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrpcWorkspaceMode {
    Create,
    Open,
}

#[derive(Clone)]
pub struct GrpcWorkspaceClient {
    endpoint: String,
    workspace: proto::WorkspaceRef,
    handle: proto::WorkspaceHandle,
    client: proto::grm_service_client::GrmServiceClient<Channel>,
}

impl GrpcWorkspaceClient {
    pub async fn connect(
        endpoint: impl Into<String>,
        workspace_id: impl Into<String>,
        mode: GrpcWorkspaceMode,
    ) -> GrpcWorkspaceClientResult<Self> {
        Self::connect_with_format(endpoint, workspace_id, mode, DurabilityFormat::Binary).await
    }

    pub async fn connect_with_format(
        endpoint: impl Into<String>,
        workspace_id: impl Into<String>,
        mode: GrpcWorkspaceMode,
        format: DurabilityFormat,
    ) -> GrpcWorkspaceClientResult<Self> {
        Self::connect_with_format_and_tls(endpoint, workspace_id, mode, format, None).await
    }

    pub async fn connect_with_format_and_tls(
        endpoint: impl Into<String>,
        workspace_id: impl Into<String>,
        mode: GrpcWorkspaceMode,
        format: DurabilityFormat,
        tls: Option<GrpcClientTlsOptions>,
    ) -> GrpcWorkspaceClientResult<Self> {
        Self::connect_with_format_version_and_tls(endpoint, workspace_id, mode, format, 0, tls)
            .await
    }

    /// Connect, creating the workspace in storage format version
    /// `format_version` (0 or 1) in create mode. Open mode accepts only 0: opening
    /// never changes a workspace's format.
    pub async fn connect_with_format_version_and_tls(
        endpoint: impl Into<String>,
        workspace_id: impl Into<String>,
        mode: GrpcWorkspaceMode,
        format: DurabilityFormat,
        format_version: u32,
        tls: Option<GrpcClientTlsOptions>,
    ) -> GrpcWorkspaceClientResult<Self> {
        if mode == GrpcWorkspaceMode::Open && format_version != 0 {
            return Err(GrpcWorkspaceClientError::Runtime(
                grm_rs::GrmError::Constraint(
                    "a storage format version can only be chosen when creating a workspace; \
                     opening never changes a workspace's format"
                        .into(),
                ),
            ));
        }
        let endpoint = endpoint.into();
        let workspace = proto::WorkspaceRef {
            id: workspace_id.into(),
        };
        let channel = grpc_channel(endpoint.clone(), tls.as_ref()).await?;
        let mut client = proto::grm_service_client::GrmServiceClient::new(channel);
        let format = proto_durability_format_code(format);
        let handle = match mode {
            GrpcWorkspaceMode::Create => {
                Self::create_handle(&mut client, &workspace, format, format_version).await?
            }
            GrpcWorkspaceMode::Open => Self::open_handle(&mut client, &workspace, format).await?,
        };

        Ok(Self {
            endpoint,
            workspace,
            handle,
            client,
        })
    }

    /// Connect to the workspace, creating it if it does not exist yet.
    ///
    /// This is a create request followed, only when the service answers that
    /// the workspace already exists, by an open request: the same two requests
    /// a caller would send by hand, each checked by the service as usual. Any
    /// other answer to the create, a refusal of permission included, is
    /// returned as it is. A workspace is created at storage format version 0.
    pub async fn connect_create_or_open_with_format_and_tls(
        endpoint: impl Into<String>,
        workspace_id: impl Into<String>,
        format: DurabilityFormat,
        tls: Option<GrpcClientTlsOptions>,
    ) -> GrpcWorkspaceClientResult<Self> {
        let endpoint = endpoint.into();
        let workspace = proto::WorkspaceRef {
            id: workspace_id.into(),
        };
        let channel = grpc_channel(endpoint.clone(), tls.as_ref()).await?;
        let mut client = proto::grm_service_client::GrmServiceClient::new(channel);
        let format = proto_durability_format_code(format);
        let handle = match Self::create_handle(&mut client, &workspace, format, 0).await {
            Err(GrpcWorkspaceClientError::Status(status))
                if status.code() == tonic::Code::AlreadyExists =>
            {
                Self::open_handle(&mut client, &workspace, format).await?
            }
            created => created?,
        };

        Ok(Self {
            endpoint,
            workspace,
            handle,
            client,
        })
    }

    async fn create_handle(
        client: &mut proto::grm_service_client::GrmServiceClient<Channel>,
        workspace: &proto::WorkspaceRef,
        format: i32,
        format_version: u32,
    ) -> GrpcWorkspaceClientResult<proto::WorkspaceHandle> {
        client
            .create_workspace(proto::WorkspaceCreateRequest {
                mode: proto::WorkspaceCreateMode::LocalAutocommit as i32,
                workspace: Some(workspace.clone()),
                format,
                format_version,
            })
            .await?
            .into_inner()
            .handle
            .ok_or(GrpcWorkspaceClientError::MissingField(
                "WorkspaceCreateResponse.handle",
            ))
    }

    async fn open_handle(
        client: &mut proto::grm_service_client::GrmServiceClient<Channel>,
        workspace: &proto::WorkspaceRef,
        format: i32,
    ) -> GrpcWorkspaceClientResult<proto::WorkspaceHandle> {
        client
            .open_workspace(proto::WorkspaceOpenRequest {
                snapshot: None,
                workspace: Some(workspace.clone()),
                format,
            })
            .await?
            .into_inner()
            .handle
            .ok_or(GrpcWorkspaceClientError::MissingField(
                "WorkspaceOpenResponse.handle",
            ))
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn workspace_ref(&self) -> &proto::WorkspaceRef {
        &self.workspace
    }

    pub fn handle(&self) -> &proto::WorkspaceHandle {
        &self.handle
    }

    pub async fn execute_proto(
        &mut self,
        request: proto::runtime_request::Request,
    ) -> GrpcWorkspaceClientResult<proto::WorkspaceRuntimeResponse> {
        self.client
            .execute_workspace(proto::WorkspaceRuntimeRequest {
                handle: Some(self.handle.clone()),
                request: Some(proto::RuntimeRequest {
                    request: Some(request),
                }),
                idempotency_key: String::new(),
            })
            .await
            .map(|response| response.into_inner())
            .map_err(GrpcWorkspaceClientError::from)
    }

    pub async fn execute_service_request(
        &mut self,
        request: ServiceRequest,
    ) -> GrpcWorkspaceClientResult<proto::RuntimeResponse> {
        let response = self
            .execute_proto(proto_runtime_request_from_service_request(request)?)
            .await?;
        response
            .response
            .ok_or(GrpcWorkspaceClientError::MissingField(
                "WorkspaceRuntimeResponse.response",
            ))
    }

    pub async fn define_node(
        &mut self,
        request: grm_rs::DefineNodeRequest,
    ) -> GrpcWorkspaceClientResult<grm_rs::RuntimeNodeModel> {
        let response = self
            .execute_service_request(ServiceRequest::DefineNode(request.into()))
            .await?;
        let Some(proto::runtime_response::Response::DefineNode(response)) = response.response
        else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("DefineNode"));
        };
        runtime_node_model_from_proto(required_client(response.model, "DefineNodeResponse.model")?)
    }

    pub async fn define_edge(
        &mut self,
        request: grm_rs::DefineEdgeRequest,
    ) -> GrpcWorkspaceClientResult<grm_rs::RuntimeRelModel> {
        let response = self
            .execute_service_request(ServiceRequest::DefineEdge(request.into()))
            .await?;
        let Some(proto::runtime_response::Response::DefineEdge(response)) = response.response
        else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("DefineEdge"));
        };
        runtime_edge_model_from_proto(required_client(response.model, "DefineEdgeResponse.model")?)
    }

    pub async fn schema_list(
        &mut self,
    ) -> GrpcWorkspaceClientResult<grm_rs::RuntimeSchemaListResponse> {
        let response = self
            .execute_service_request(ServiceRequest::SchemaList(SchemaListRequest {}))
            .await?;
        let Some(proto::runtime_response::Response::SchemaList(response)) = response.response
        else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("SchemaList"));
        };
        runtime_schema_list_from_proto(response)
    }

    pub async fn create_node(
        &mut self,
        request: grm_rs::NodeCreateRequest,
    ) -> GrpcWorkspaceClientResult<grm_rs::StoredNode> {
        let response = self
            .execute_service_request(ServiceRequest::CreateNode(request.try_into()?))
            .await?;
        let Some(proto::runtime_response::Response::CreateNode(response)) = response.response
        else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("CreateNode"));
        };
        stored_node_from_proto(required_client(response.node, "NodeCreateResponse.node")?)
    }

    pub async fn update_node(
        &mut self,
        request: grm_rs::NodeUpdateRequest,
    ) -> GrpcWorkspaceClientResult<grm_rs::StoredNode> {
        let response = self
            .execute_service_request(ServiceRequest::UpdateNode(request.try_into()?))
            .await?;
        let Some(proto::runtime_response::Response::UpdateNode(response)) = response.response
        else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("UpdateNode"));
        };
        stored_node_from_proto(required_client(response.node, "NodeUpdateResponse.node")?)
    }

    pub async fn delete_node(
        &mut self,
        request: grm_rs::NodeDeleteRequest,
    ) -> GrpcWorkspaceClientResult<grm_rs::RuntimeDelete> {
        let response = self
            .execute_service_request(ServiceRequest::DeleteNode(request.into()))
            .await?;
        let Some(proto::runtime_response::Response::DeleteNode(response)) = response.response
        else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("DeleteNode"));
        };
        runtime_delete_from_proto(required_client(
            response.deleted,
            "NodeDeleteResponse.deleted",
        )?)
    }

    pub async fn find_nodes(
        &mut self,
        request: grm_rs::NodeFindRequest,
    ) -> GrpcWorkspaceClientResult<grm_rs::RuntimeNodeFindResponse> {
        reject_node_find_edge_return(&request)?;
        let response = self
            .execute_service_request(ServiceRequest::FindNodes(request.try_into()?))
            .await?;
        let Some(proto::runtime_response::Response::FindNodes(response)) = response.response else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("FindNodes"));
        };
        runtime_node_find_from_proto(response)
    }

    pub async fn find_node_results(
        &mut self,
        request: grm_rs::NodeFindRequest,
    ) -> GrpcWorkspaceClientResult<grm_rs::RuntimeNodeFindResultResponse> {
        let response = self
            .execute_service_request(ServiceRequest::FindNodes(request.try_into()?))
            .await?;
        let Some(proto::runtime_response::Response::FindNodes(response)) = response.response else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("FindNodes"));
        };
        runtime_node_find_result_from_proto(response)
    }

    pub async fn create_edge(
        &mut self,
        request: grm_rs::EdgeCreateRequest,
    ) -> GrpcWorkspaceClientResult<grm_rs::StoredRel> {
        let response = self
            .execute_service_request(ServiceRequest::CreateEdge(request.try_into()?))
            .await?;
        let Some(proto::runtime_response::Response::CreateEdge(response)) = response.response
        else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("CreateEdge"));
        };
        stored_edge_from_proto(required_client(response.edge, "EdgeCreateResponse.edge")?)
    }

    pub async fn update_edge(
        &mut self,
        request: grm_rs::EdgeUpdateRequest,
    ) -> GrpcWorkspaceClientResult<grm_rs::StoredRel> {
        let response = self
            .execute_service_request(ServiceRequest::UpdateEdge(request.try_into()?))
            .await?;
        let Some(proto::runtime_response::Response::UpdateEdge(response)) = response.response
        else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("UpdateEdge"));
        };
        stored_edge_from_proto(required_client(response.edge, "EdgeUpdateResponse.edge")?)
    }

    pub async fn delete_edge(
        &mut self,
        request: grm_rs::EdgeDeleteRequest,
    ) -> GrpcWorkspaceClientResult<grm_rs::RuntimeDelete> {
        let response = self
            .execute_service_request(ServiceRequest::DeleteEdge(request.into()))
            .await?;
        let Some(proto::runtime_response::Response::DeleteEdge(response)) = response.response
        else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("DeleteEdge"));
        };
        runtime_delete_from_proto(required_client(
            response.deleted,
            "EdgeDeleteResponse.deleted",
        )?)
    }

    pub async fn find_edges(
        &mut self,
        request: grm_rs::EdgeFindRequest,
    ) -> GrpcWorkspaceClientResult<grm_rs::RuntimeEdgeFindResponse> {
        let response = self
            .execute_service_request(ServiceRequest::FindEdges(request.try_into()?))
            .await?;
        let Some(proto::runtime_response::Response::FindEdges(response)) = response.response else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("FindEdges"));
        };
        runtime_edge_find_from_proto(response)
    }

    /// Run a typed select and return its rows.
    ///
    /// `grm_rs::SelectRequest` documents what a select means. The request is
    /// sent as a typed protobuf message; the service is given no query text.
    /// A select needs the read access a find over the same root and steps
    /// needs.
    ///
    /// Against a service that predates select the call fails with
    /// `GrmError::NotSupported`. So does an aggregated select against a
    /// service that predates aggregation: such a service would answer the
    /// plain select, and its rows are never returned as the totals that were
    /// asked for.
    pub async fn select(
        &mut self,
        request: grm_rs::SelectRequest,
    ) -> GrpcWorkspaceClientResult<grm_rs::SelectResponse> {
        let aggregated =
            (!request.aggregates.is_empty()).then(|| select::aggregated_column_names(&request));
        let aggregates_not_supported = || {
            GrpcWorkspaceClientError::Runtime(grm_rs::GrmError::NotSupported(
                select::AGGREGATES_UNKNOWN_TO_SERVICE,
            ))
        };
        let response = match self
            .execute_service_request(ServiceRequest::Select(request.try_into()?))
            .await
        {
            Err(GrpcWorkspaceClientError::Status(status))
                if select::select_unknown_to_service(&status) =>
            {
                return Err(GrpcWorkspaceClientError::Runtime(
                    grm_rs::GrmError::NotSupported(select::SELECT_UNKNOWN_TO_SERVICE),
                ));
            }
            Err(GrpcWorkspaceClientError::Status(status))
                if aggregated.is_some() && select::aggregates_unknown_to_service(&status) =>
            {
                return Err(aggregates_not_supported());
            }
            response => response?,
        };
        let Some(proto::runtime_response::Response::Select(response)) = response.response else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("Select"));
        };
        if let Some(expected) = &aggregated
            && !select::answers_the_aggregates(&response, expected)
        {
            return Err(aggregates_not_supported());
        }
        select_response_from_proto(response)
    }

    pub async fn explain(
        &mut self,
        request: grm_rs::ExplainRequest,
    ) -> GrpcWorkspaceClientResult<proto::ExplainResponse> {
        let response = self
            .execute_service_request(ServiceRequest::Explain(request.try_into()?))
            .await?;
        let Some(proto::runtime_response::Response::Explain(response)) = response.response else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("Explain"));
        };
        Ok(response)
    }

    pub async fn profile(
        &mut self,
        request: grm_rs::ProfileRequest,
    ) -> GrpcWorkspaceClientResult<proto::ProfileResponse> {
        let response = self
            .execute_service_request(ServiceRequest::Profile(request.try_into()?))
            .await?;
        let Some(proto::runtime_response::Response::Profile(response)) = response.response else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("Profile"));
        };
        Ok(response)
    }

    pub async fn summary(&mut self) -> GrpcWorkspaceClientResult<grm_rs::RuntimeSummaryResponse> {
        let response = self
            .execute_service_request(ServiceRequest::Summary(SummaryRequest {}))
            .await?;
        let Some(proto::runtime_response::Response::Summary(response)) = response.response else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("Summary"));
        };
        runtime_summary_from_proto(response)
    }

    pub async fn apply_batch(
        &mut self,
        request: grm_rs::SessionBatchParams,
    ) -> GrpcWorkspaceClientResult<grm_rs::RuntimeBatchResponse> {
        let response = self
            .execute_service_request(ServiceRequest::ApplyBatch(request.try_into()?))
            .await?;
        let Some(proto::runtime_response::Response::ApplyBatch(response)) = response.response
        else {
            return Err(GrpcWorkspaceClientError::UnexpectedResponse("ApplyBatch"));
        };
        runtime_batch_response_from_proto(response)
    }

    pub async fn close(mut self) -> GrpcWorkspaceClientResult<proto::WorkspaceCloseResponse> {
        self.client
            .close_workspace(proto::WorkspaceCloseRequest {
                handle: Some(self.handle.clone()),
            })
            .await
            .map(|response| response.into_inner())
            .map_err(GrpcWorkspaceClientError::from)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorkspaceHandle {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorkspaceRef {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceCreateRequest {
    pub mode: WorkspaceCreateMode,
    pub workspace: Option<WorkspaceRef>,
    pub format: DurabilityFormat,
    /// Storage format version of the new workspace: 0 (the default) or 1. See
    /// [`InProcessWorkspaceService::create_workspace_as`].
    pub format_version: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceCreateMode {
    InMemory,
    LocalAutocommit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceCreateResponse {
    pub handle: WorkspaceHandle,
    pub workspace: Option<WorkspaceRef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceOpenRequest {
    pub snapshot: Option<SnapshotHandle>,
    pub workspace: Option<WorkspaceRef>,
    pub format: DurabilityFormat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceOpenResponse {
    pub handle: WorkspaceHandle,
    pub workspace: Option<WorkspaceRef>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceRuntimeRequest {
    pub handle: WorkspaceHandle,
    pub request: ServiceRequest,
    /// See `WorkspaceRuntimeRequest.idempotency_key` in the service contract.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceRuntimeResponse {
    pub handle: WorkspaceHandle,
    pub response: grm_rs::RuntimeResponse,
    pub durable_operations: Vec<grm_rs::DurableOperation>,
    /// The original response to an earlier request with the same idempotency key.
    /// This request wrote nothing.
    pub replayed: bool,
}

/// Keyed writes remembered per loaded workspace.
const MAX_KEYED_WRITES: usize = 128;
const MAX_IDEMPOTENCY_KEY_BYTES: usize = 128;

/// A saved write that can be answered again without being applied again.
struct KeyedWrite {
    key: String,
    request: ServiceRequest,
    response: grm_rs::RuntimeResponse,
    durable_operations: Vec<grm_rs::DurableOperation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceCloseRequest {
    pub handle: WorkspaceHandle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceCloseResponse {
    pub handle: WorkspaceHandle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceUnsupportedRequest {
    pub operation: WorkspaceUnsupportedOperation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceUnsupportedOperation {
    OpenLoopExternalInference,
    HostedDurability,
    DaemonLifecycle,
}

impl WorkspaceUnsupportedOperation {
    fn name(self) -> &'static str {
        match self {
            Self::OpenLoopExternalInference => "open-loop external inference",
            Self::HostedDurability => "hosted durability",
            Self::DaemonLifecycle => "daemon lifecycle",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalWorkspaceSnapshotRequest {
    pub format: DurabilityFormat,
    pub path: PathBuf,
}

const WORKSPACE_HANDLE_PREFIX: &str = "workspace-";

fn random_hex<const BYTES: usize>() -> WorkspaceServiceResult<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; BYTES];
    SystemRandom::new().fill(&mut bytes).map_err(|_| {
        WorkspaceServiceError::Runtime(grm_rs::GrmError::Backend(
            "could not allocate workspace handle".into(),
        ))
    })?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[derive(Default)]
pub struct InProcessWorkspaceService {
    next_workspace_ref_id: u64,
    next_snapshot_id: u64,
    workspaces: BTreeMap<String, grm_rs::Workspace>,
    // Independent client handles resolve to one service-owned workspace.
    // A live named workspace stays loaded until its final handle closes.
    workspace_handles: BTreeMap<String, String>,
    live_workspace_paths: BTreeMap<PathBuf, String>,
    workspace_refs: BTreeMap<String, Option<WorkspaceRef>>,
    // Keyed by workspace, not handle: a resent request can arrive on a new handle.
    keyed_writes: BTreeMap<String, VecDeque<KeyedWrite>>,
    local_snapshots: BTreeMap<String, LocalWorkspaceSnapshot>,
    local_workspace_root: Option<PathBuf>,
    // Starts every handle this service run issues. Chosen with the first handle.
    handle_run_id: Option<String>,
    // The most paths a select may match, applied to every request. `None`
    // leaves each workspace session at the runtime's default.
    max_select_paths: Option<usize>,
}

#[derive(Debug, Clone)]
struct LocalWorkspaceSnapshot {
    format: DurabilityFormat,
    path: PathBuf,
}

impl InProcessWorkspaceService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_local_workspace_root(root: impl Into<PathBuf>) -> Self {
        Self {
            local_workspace_root: Some(root.into()),
            ..Self::default()
        }
    }

    /// Set the most paths a select may match in any workspace of this
    /// service. Until this is called a select is bounded by
    /// [`grm_rs::DEFAULT_MAX_SELECT_PATHS`].
    pub fn set_max_select_paths(&mut self, max_select_paths: usize) {
        self.max_select_paths = Some(max_select_paths);
    }

    pub fn set_local_workspace_root(&mut self, root: impl Into<PathBuf>) {
        self.local_workspace_root = Some(root.into());
    }

    /// Create a workspace for an in-process caller. A storage format version 1
    /// workspace records its operator as unauthenticated; see
    /// [`Self::create_workspace_as`].
    pub fn create_workspace(
        &mut self,
        request: WorkspaceCreateRequest,
    ) -> WorkspaceServiceResult<WorkspaceCreateResponse> {
        self.create_workspace_as(request, grm_rs::MigrationOperator::unauthenticated())
    }

    /// Create a workspace on behalf of `operator`.
    ///
    /// A local autocommit workspace is created at storage format version 0, or
    /// at version 1 when `request.format_version` is 1. For version 1 the
    /// runtime runs the recorded 0-to-1 format migration in-process, with its
    /// backup and migration record naming `operator`, before the workspace is
    /// registered and served. In-memory workspaces have no storage format and
    /// accept only version 0.
    pub fn create_workspace_as(
        &mut self,
        request: WorkspaceCreateRequest,
        operator: grm_rs::MigrationOperator,
    ) -> WorkspaceServiceResult<WorkspaceCreateResponse> {
        if request.format_version > 1 {
            return Err(WorkspaceServiceError::Runtime(
                grm_rs::GrmError::Constraint(format!(
                    "storage format version {} is not supported; workspaces are created at \
                     storage format version 0 or 1",
                    request.format_version
                )),
            ));
        }
        match request.mode {
            WorkspaceCreateMode::InMemory if request.format_version != 0 => Err(
                WorkspaceServiceError::Runtime(grm_rs::GrmError::Constraint(
                    "an in-memory workspace has no storage format; format_version must be 0".into(),
                )),
            ),
            WorkspaceCreateMode::InMemory => {
                let handle = self.next_workspace_handle()?;
                self.workspaces
                    .insert(handle.id.clone(), grm_rs::Workspace::new());
                self.workspace_handles
                    .insert(handle.id.clone(), handle.id.clone());
                self.workspace_refs.insert(handle.id.clone(), None);
                Ok(WorkspaceCreateResponse {
                    handle,
                    workspace: None,
                })
            }
            WorkspaceCreateMode::LocalAutocommit => {
                let workspace_ref = match request.workspace {
                    Some(workspace) => {
                        validate_workspace_ref(&workspace)?;
                        if self.local_workspace_exists(&workspace)? {
                            return Err(WorkspaceServiceError::WorkspaceAlreadyExists {
                                workspace,
                            });
                        }
                        workspace
                    }
                    None => self.next_available_workspace_ref()?,
                };
                let path = self.local_workspace_path(&workspace_ref, request.format)?;
                let options = grm_rs::WorkspaceCreateOptions {
                    format_version: request.format_version,
                    operator: Some(operator),
                };
                let workspace =
                    grm_rs::Workspace::create_local(&path, request.format.into(), options)?;
                if let Some(warning) = workspace.unlocked_warning() {
                    eprintln!("workspace '{}': {warning}", workspace_ref.id);
                }
                let handle = self.next_workspace_handle()?;
                self.workspaces.insert(handle.id.clone(), workspace);
                self.workspace_handles
                    .insert(handle.id.clone(), handle.id.clone());
                self.live_workspace_paths.insert(path, handle.id.clone());
                self.workspace_refs
                    .insert(handle.id.clone(), Some(workspace_ref.clone()));
                Ok(WorkspaceCreateResponse {
                    handle,
                    workspace: Some(workspace_ref),
                })
            }
        }
    }

    pub fn open_workspace(
        &mut self,
        request: WorkspaceOpenRequest,
    ) -> WorkspaceServiceResult<WorkspaceOpenResponse> {
        let (workspace, workspace_ref) = match (request.workspace, request.snapshot) {
            (Some(_), Some(_)) => {
                return Err(WorkspaceServiceError::Runtime(
                    grm_rs::GrmError::Constraint(
                        "workspace open accepts either a workspace ref or snapshot handle, not both"
                            .into(),
                    ),
                ));
            }
            (Some(workspace_ref), None) => {
                let path = self.local_workspace_path(&workspace_ref, request.format)?;
                if let Some(workspace_id) = self.live_workspace_paths.get(&path).cloned() {
                    let handle = self.next_workspace_handle()?;
                    self.workspace_handles
                        .insert(handle.id.clone(), workspace_id);
                    self.workspace_refs
                        .insert(handle.id.clone(), Some(workspace_ref.clone()));
                    return Ok(WorkspaceOpenResponse {
                        handle,
                        workspace: Some(workspace_ref),
                    });
                }
                // Nothing of this workspace is on disk, in either format: it
                // was never created. A workspace whose files are there but
                // cannot be read is left to fail as it always has.
                if !self.local_workspace_exists(&workspace_ref)? {
                    return Err(WorkspaceServiceError::WorkspaceNotFound {
                        workspace: workspace_ref,
                    });
                }
                let workspace = grm_rs::Workspace::open_autocommit(request.format.into(), path)?;
                if let Some(warning) = workspace.unlocked_warning() {
                    eprintln!("workspace '{}': {warning}", workspace_ref.id);
                }
                (workspace, Some(workspace_ref))
            }
            (None, Some(snapshot_handle)) => {
                let snapshot = self
                    .local_snapshots
                    .get(&snapshot_handle.id)
                    .ok_or_else(|| WorkspaceServiceError::UnknownSnapshotHandle {
                        snapshot: snapshot_handle.clone(),
                    })?;
                if snapshot.format != request.format {
                    return Err(WorkspaceServiceError::Runtime(
                        grm_rs::GrmError::Constraint(
                            "workspace open format does not match registered snapshot".into(),
                        ),
                    ));
                }

                (
                    grm_rs::Workspace::open(request.format.into(), &snapshot.path)?,
                    None,
                )
            }
            (None, None) => {
                return Err(WorkspaceServiceError::Runtime(
                    grm_rs::GrmError::Constraint(
                        "workspace open requires a workspace ref or snapshot handle".into(),
                    ),
                ));
            }
        };
        let handle = self.next_workspace_handle()?;
        if let Some(workspace_ref) = &workspace_ref {
            let path = self.local_workspace_path(workspace_ref, request.format)?;
            self.live_workspace_paths.insert(path, handle.id.clone());
        }
        self.workspaces.insert(handle.id.clone(), workspace);
        self.workspace_handles
            .insert(handle.id.clone(), handle.id.clone());
        self.workspace_refs
            .insert(handle.id.clone(), workspace_ref.clone());
        Ok(WorkspaceOpenResponse {
            handle,
            workspace: workspace_ref,
        })
    }

    pub async fn execute_runtime(
        &mut self,
        request: WorkspaceRuntimeRequest,
    ) -> WorkspaceServiceResult<WorkspaceRuntimeResponse> {
        let handle = request.handle;
        let log_name = self.workspace_log_name(&handle);
        let workspace_id = self.workspace_handles.get(&handle.id).cloned();
        let workspace = self.workspace_mut(&handle)?;
        let keyed_request = match request.idempotency_key {
            Some(key) if key.len() > MAX_IDEMPOTENCY_KEY_BYTES => {
                return Err(WorkspaceServiceError::Runtime(
                    grm_rs::GrmError::Constraint(format!(
                        "idempotency key must be at most {MAX_IDEMPOTENCY_KEY_BYTES} bytes"
                    )),
                ));
            }
            Some(key) => Some((key, request.request.clone())),
            None => None,
        };
        let runtime_request = request.request.into_runtime_request()?;
        if workspace
            .recover_failed_save()
            .map_err(WorkspaceServiceError::WorkspaceReloadFailed)?
        {
            eprintln!("workspace '{log_name}': reloaded from disk after a failed save");
        }
        if let Some((key, request)) = &keyed_request
            && let Some(earlier) = workspace_id
                .as_ref()
                .and_then(|id| self.keyed_writes.get(id))
                .and_then(|writes| writes.iter().find(|write| &write.key == key))
        {
            if &earlier.request != request {
                return Err(WorkspaceServiceError::Runtime(
                    grm_rs::GrmError::Constraint(
                        "idempotency key was already used for a different request; \
                         use a new key for each intended write"
                            .into(),
                    ),
                ));
            }
            return Ok(WorkspaceRuntimeResponse {
                handle,
                response: earlier.response.clone(),
                durable_operations: earlier.durable_operations.clone(),
                replayed: true,
            });
        }
        let max_select_paths = self.max_select_paths;
        let workspace = self.workspace_mut(&handle)?;
        // Set on every request: a workspace's session is replaced when it is
        // reloaded, and the service's value may have changed since it opened.
        if let Some(max_select_paths) = max_select_paths {
            workspace.state_mut().set_max_select_paths(max_select_paths);
        }
        let outcome = match workspace.execute_runtime(runtime_request).await {
            Ok(outcome) => outcome,
            Err(error) if workspace.has_failed_save() => {
                return Err(WorkspaceServiceError::WorkspaceSaveFailed(error));
            }
            Err(error) => return Err(error.into()),
        };
        if !outcome.durable_ops.is_empty()
            && let Some(error) = workspace.checkpoint_error()
        {
            eprintln!(
                "workspace '{log_name}': checkpoint failed and will be retried on the next \
                 write; changes are saved in the append log: {error}"
            );
        }
        // Only saved writes are remembered, so a request that failed can be sent
        // again with the same key.
        if let (Some((key, request)), Some(id)) = (keyed_request, workspace_id)
            && !outcome.durable_ops.is_empty()
        {
            let writes = self.keyed_writes.entry(id).or_default();
            if writes.len() == MAX_KEYED_WRITES {
                writes.pop_front();
            }
            writes.push_back(KeyedWrite {
                key,
                request,
                response: outcome.response.clone(),
                durable_operations: outcome.durable_ops.clone(),
            });
        }
        Ok(WorkspaceRuntimeResponse {
            handle,
            response: outcome.response,
            durable_operations: outcome.durable_ops,
            replayed: false,
        })
    }

    pub fn close_workspace(
        &mut self,
        request: WorkspaceCloseRequest,
    ) -> WorkspaceServiceResult<WorkspaceCloseResponse> {
        let workspace_id = self
            .workspace_handles
            .remove(&request.handle.id)
            .ok_or_else(|| WorkspaceServiceError::UnknownWorkspaceHandle {
                handle: request.handle.clone(),
            })?;
        self.workspace_refs.remove(&request.handle.id);
        if !self
            .workspace_handles
            .values()
            .any(|id| id == &workspace_id)
        {
            self.workspaces.remove(&workspace_id);
            self.keyed_writes.remove(&workspace_id);
            self.live_workspace_paths
                .retain(|_, id| id != &workspace_id);
        }
        Ok(WorkspaceCloseResponse {
            handle: request.handle,
        })
    }

    pub fn unsupported_workspace_operation(
        &self,
        request: WorkspaceUnsupportedRequest,
    ) -> WorkspaceServiceResult<()> {
        Err(WorkspaceServiceError::UnsupportedWorkspaceOperation(
            request.operation.name(),
        ))
    }

    /// Local adapter hook for tests and transitional single-process tools.
    ///
    /// The public workspace open request consumes only the returned snapshot
    /// handle; server-local paths intentionally do not appear in the service
    /// contract proto.
    pub fn register_local_workspace_snapshot(
        &mut self,
        request: LocalWorkspaceSnapshotRequest,
    ) -> SnapshotHandle {
        let snapshot = self.next_snapshot_handle();
        self.local_snapshots.insert(
            snapshot.id.clone(),
            LocalWorkspaceSnapshot {
                format: request.format,
                path: request.path,
            },
        );
        snapshot
    }

    /// Local adapter hook for tests and transitional single-process tools.
    pub fn save_workspace_to_local_snapshot(
        &mut self,
        handle: &WorkspaceHandle,
        request: LocalWorkspaceSnapshotRequest,
    ) -> WorkspaceServiceResult<SnapshotHandle> {
        self.workspace(handle)?
            .save(request.format.into(), &request.path)
            .map_err(WorkspaceServiceError::Runtime)?;
        Ok(self.register_local_workspace_snapshot(request))
    }

    pub fn workspace(
        &self,
        handle: &WorkspaceHandle,
    ) -> WorkspaceServiceResult<&grm_rs::Workspace> {
        self.workspace_handles
            .get(&handle.id)
            .and_then(|id| self.workspaces.get(id))
            .ok_or_else(|| WorkspaceServiceError::UnknownWorkspaceHandle {
                handle: handle.clone(),
            })
    }

    pub fn workspace_mut(
        &mut self,
        handle: &WorkspaceHandle,
    ) -> WorkspaceServiceResult<&mut grm_rs::Workspace> {
        self.workspace_handles
            .get(&handle.id)
            .and_then(|id| self.workspaces.get_mut(id))
            .ok_or_else(|| WorkspaceServiceError::UnknownWorkspaceHandle {
                handle: handle.clone(),
            })
    }

    fn workspace_log_name(&self, handle: &WorkspaceHandle) -> String {
        self.workspace_refs
            .get(&handle.id)
            .and_then(Option::as_ref)
            .map(|workspace| workspace.id.clone())
            .unwrap_or_else(|| handle.id.clone())
    }

    fn next_workspace_handle(&mut self) -> WorkspaceServiceResult<WorkspaceHandle> {
        let run_id = match &self.handle_run_id {
            Some(run_id) => run_id.clone(),
            None => self.handle_run_id.insert(random_hex::<8>()?).clone(),
        };
        Ok(WorkspaceHandle {
            id: format!("{WORKSPACE_HANDLE_PREFIX}{run_id}{}", random_hex::<16>()?),
        })
    }

    /// Whether a well-formed handle was issued by another run of the service,
    /// usually the one before a restart.
    ///
    /// This looks only at the handle's own text, never at the handles in use. So
    /// the answer can be given before authorization without revealing whether a
    /// handle of this run exists.
    fn is_handle_from_another_run(&self, handle: &WorkspaceHandle) -> bool {
        handle
            .id
            .strip_prefix(WORKSPACE_HANDLE_PREFIX)
            .is_some_and(|id| {
                !id.is_empty()
                    && id.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && !self
                        .handle_run_id
                        .as_ref()
                        .is_some_and(|run_id| id.starts_with(run_id))
            })
    }

    fn next_workspace_ref(&mut self) -> WorkspaceRef {
        self.next_workspace_ref_id += 1;
        WorkspaceRef {
            id: format!("workspace-{}", self.next_workspace_ref_id),
        }
    }

    fn next_snapshot_handle(&mut self) -> SnapshotHandle {
        self.next_snapshot_id += 1;
        let id = format!("local-snapshot-{}", self.next_snapshot_id);
        SnapshotHandle {
            id,
            etag: String::new(),
        }
    }

    fn next_available_workspace_ref(&mut self) -> WorkspaceServiceResult<WorkspaceRef> {
        loop {
            let workspace = self.next_workspace_ref();
            if !self.local_workspace_exists(&workspace)? {
                return Ok(workspace);
            }
        }
    }

    fn local_workspace_exists(&self, workspace: &WorkspaceRef) -> WorkspaceServiceResult<bool> {
        for format in [DurabilityFormat::Binary, DurabilityFormat::Json] {
            let path = self.local_workspace_path(workspace, format)?;
            for artifact in [
                path.clone(),
                durability_companion_path(&path, "log"),
                durability_companion_path(&path, "bak"),
                durability_companion_path(&path, "migrations.jsonl"),
            ] {
                if artifact.try_exists().map_err(|error| {
                    WorkspaceServiceError::Runtime(grm_rs::GrmError::Backend(format!(
                        "failed to inspect local workspace '{}': {error}",
                        workspace.id
                    )))
                })? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn local_workspace_path(
        &self,
        workspace: &WorkspaceRef,
        format: DurabilityFormat,
    ) -> WorkspaceServiceResult<PathBuf> {
        validate_workspace_ref(workspace)?;
        let root = self.local_workspace_root.as_ref().ok_or_else(|| {
            WorkspaceServiceError::Runtime(grm_rs::GrmError::Constraint(
                "local autocommit workspaces require a configured local workspace root".into(),
            ))
        })?;
        let extension = match format {
            DurabilityFormat::Json => "json",
            DurabilityFormat::Binary => "bin",
        };
        Ok(root.join(format!("{}.{}", workspace.id, extension)))
    }
}

fn durability_companion_path(path: &Path, suffix: &str) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("grm-data");
    path.parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("{file_name}.{suffix}"))
}

fn validate_workspace_ref(workspace: &WorkspaceRef) -> WorkspaceServiceResult<()> {
    if workspace.id.is_empty() {
        return Err(WorkspaceServiceError::Runtime(
            grm_rs::GrmError::Constraint("workspace ref id must not be empty".into()),
        ));
    }
    if !workspace
        .id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(WorkspaceServiceError::Runtime(
            grm_rs::GrmError::Constraint(
                "workspace ref id may contain only ASCII letters, digits, '-' and '_'".into(),
            ),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceSecurityProfile {
    AnonymousLocal,
    DockerLocalInsecure,
    Secured,
}

#[derive(Clone, PartialEq, Eq)]
pub struct TransportPeer {
    pub remote_address: Option<String>,
    pub client_certificate_present: bool,
    pub client_certificate_leaf_der: Option<Vec<u8>>,
}

impl fmt::Debug for TransportPeer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TransportPeer")
            .field("remote_address", &self.remote_address)
            .field(
                "client_certificate_present",
                &self.client_certificate_present,
            )
            .field(
                "client_certificate_leaf_der",
                &self
                    .client_certificate_leaf_der
                    .as_ref()
                    .map(|certificate| RedactedBytes(certificate.len())),
            )
            .finish()
    }
}

#[derive(Clone, Copy)]
struct RedactedBytes(usize);

impl fmt::Debug for RedactedBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "<redacted {} bytes>", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    pub issuer: String,
    pub subject: String,
    pub authentication_method: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorAssertion {
    pub actor_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegatedActor {
    pub actor_id: String,
    pub delegation_id: String,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum SecurityAction {
    WorkspaceCreate,
    WorkspaceOpen,
    WorkspaceClose,
    WorkspaceInspect,
    WorkspaceSave,
    WorkspaceLoad,
    WorkspaceExport,
    WorkspaceImport,
    SchemaDefine,
    SchemaInspect,
    NodeCreate,
    NodeRead,
    NodeUpdate,
    NodeDelete,
    EdgeCreate,
    EdgeRead,
    EdgeUpdate,
    EdgeDelete,
    Query,
    Traverse,
    Explain,
    Profile,
    BatchApply,
    IndexInspect,
    AuditInspect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SecurityResourceKind {
    Service,
    Workspace,
    NodeModel,
    EdgeModel,
    OperationFamily,
    IndexCatalog,
    WorkspaceArtifact,
    ReservedAdmin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityResource {
    pub workspace: String,
    pub kind: SecurityResourceKind,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityOperation {
    pub action: SecurityAction,
    pub resource: SecurityResource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityRequestContext {
    pub transport_peer: TransportPeer,
    pub authenticated_principal: Option<Principal>,
    pub asserted_actor: Option<ActorAssertion>,
    pub delegated_actor: Option<DelegatedActor>,
    pub workspace: String,
    pub operations: Vec<SecurityOperation>,
    pub policy_version: Option<String>,
}

pub const SECURITY_AUDIT_SCHEMA_VERSION: u16 = 1;
pub const DEFAULT_SECURITY_AUDIT_MAX_EVENTS: usize = 256;
pub const DEFAULT_SECURITY_AUDIT_MAX_BYTES: usize = 256 * 1024;
pub const DEFAULT_SECURITY_AUDIT_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const SECURITY_STATUS_MAX_FIELD_BYTES: usize = 256;
const SECURITY_AUDIT_MAX_FIELD_BYTES: usize = 128;
const SECURITY_AUDIT_MAX_OPERATIONS: usize = 64;
const SECURITY_AUDIT_MAX_EVENT_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SecurityAuditMode {
    BestEffort,
    Mandatory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SecurityAuditStage {
    Attempt,
    Authentication,
    Authorization,
    Admission,
    Runtime,
    Durability,
    Delivery,
    /// Operator-triggered reload of certificate mappings and permissions.
    PolicyReload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SecurityAuditDecision {
    NotApplicable,
    Allow,
    Deny,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SecurityAuditReason {
    RequestReceived,
    AnonymousLocalProfile,
    ExplicitPolicyAllow,
    NoMatchingPermission,
    InvalidActorAssertion,
    AuthenticationFailed,
    MissingPrincipal,
    PolicyEvaluationFailed,
    MalformedRequest,
    ScopeRejected,
    LimitExceeded,
    ClassificationOverflow,
    RuntimeSucceeded,
    RuntimeFailed,
    Committed,
    NotCommitted,
    UnknownDurability,
    NotApplicable,
    ResponseHandedOff,
    UnknownDelivery,
    SinkUnavailable,
    PolicyReloaded,
    PolicyReloadRejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SecurityAuditRuntimeOutcome {
    NotReached,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SecurityAuditDurabilityOutcome {
    NotApplicable,
    Committed,
    NotCommitted,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SecurityAuditDeliveryOutcome {
    NotReached,
    HandedOff,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SecurityAuditPrincipal {
    pub issuer: String,
    pub subject: String,
    pub authentication_provider: String,
    pub authentication_method: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SecurityAuditActorAssertion {
    pub actor_id: String,
    pub authenticated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SecurityAuditTransportPeer {
    pub remote_address_present: bool,
    pub client_certificate_present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SecurityAuditOperation {
    pub action: SecurityAction,
    pub resource_kind: SecurityResourceKind,
    pub workspace: String,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SecurityAuditEvent {
    pub schema_version: u16,
    pub event_id: u64,
    pub request_id: u64,
    pub service_sequence: u64,
    pub timestamp: SystemTime,
    pub service_identity: String,
    pub mode: SecurityAuditMode,
    pub stage: SecurityAuditStage,
    pub transport_peer: SecurityAuditTransportPeer,
    pub authenticated_principal: Option<SecurityAuditPrincipal>,
    pub asserted_actor: Option<SecurityAuditActorAssertion>,
    pub workspace: Option<String>,
    pub operations: Vec<SecurityAuditOperation>,
    pub policy_version: Option<String>,
    pub decision: SecurityAuditDecision,
    pub reason: SecurityAuditReason,
    pub runtime_outcome: SecurityAuditRuntimeOutcome,
    pub durability_outcome: SecurityAuditDurabilityOutcome,
    pub delivery_outcome: SecurityAuditDeliveryOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityAuditSinkError {
    Unavailable,
    Backpressure,
    EventTooLarge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityAuditSinkHealth {
    Healthy,
    Degraded,
}

pub trait SecurityAuditSink: Send + Sync {
    /// Accept one record. A durable sink returns only once this record, and every
    /// record it accepted before it, is on disk.
    fn append(&self, event: SecurityAuditEvent) -> Result<(), SecurityAuditSinkError>;

    /// Accept one record that a later `append` or `sync` makes durable. Records of one
    /// request that are only needed together can then share one wait for the disk.
    fn append_unsynced(&self, event: SecurityAuditEvent) -> Result<(), SecurityAuditSinkError> {
        self.append(event)
    }

    /// Make every record accepted so far durable.
    fn sync(&self) -> Result<(), SecurityAuditSinkError> {
        Ok(())
    }

    fn allocate_request_id(&self) -> Result<u64, SecurityAuditSinkError> {
        Ok(0)
    }

    fn allocate_event_identity(&self) -> Result<(u64, u64), SecurityAuditSinkError> {
        Ok((0, 0))
    }

    /// Give `event` the next event id and service sequence and accept it, through
    /// `append` when `durable` and `append_unsynced` otherwise. A durable sink does
    /// both under one lock, so its log holds records in event id order even when
    /// requests write at once; taking an identity and appending as two calls lets
    /// another request's record land in between. A sink that issues no identities
    /// (zeros) keeps the ids already in `event`.
    fn append_with_next_identity(
        &self,
        mut event: SecurityAuditEvent,
        durable: bool,
    ) -> Result<(), SecurityAuditSinkError> {
        let (event_id, service_sequence) = self.allocate_event_identity()?;
        if event_id != 0 {
            event.event_id = event_id;
        }
        if service_sequence != 0 {
            event.service_sequence = service_sequence;
        }
        if durable {
            self.append(event)
        } else {
            self.append_unsynced(event)
        }
    }

    fn health(&self) -> SecurityAuditSinkHealth {
        SecurityAuditSinkHealth::Healthy
    }

    fn try_recover(&self) -> Result<SecurityAuditSinkHealth, SecurityAuditSinkError> {
        Ok(self.health())
    }

    fn retained_events(&self) -> Vec<SecurityAuditEvent> {
        Vec::new()
    }

    fn retained_event_count(&self) -> usize {
        self.retained_events().len()
    }

    /// The newest `limit` records, oldest first.
    fn recent_events(&self, limit: usize) -> Vec<SecurityAuditEvent> {
        let mut events = self.retained_events();
        events.drain(..events.len().saturating_sub(limit));
        events
    }

    fn retained_bytes(&self) -> usize {
        0
    }

    fn retention_limits(&self) -> (usize, usize, Duration) {
        (0, 0, Duration::ZERO)
    }

    fn future_dated_records(&self) -> usize {
        0
    }
}

#[derive(Debug, Clone)]
pub struct BoundedSecurityAuditSink {
    inner: Arc<std::sync::Mutex<BoundedSecurityAuditState>>,
    max_events: usize,
    max_bytes: usize,
    max_age: Duration,
}

#[derive(Debug)]
struct BoundedSecurityAuditState {
    events: VecDeque<SecurityAuditEvent>,
    retained_bytes: usize,
    degraded: bool,
    next_request_id: u64,
    next_event_id: u64,
    next_sequence: u64,
}

impl BoundedSecurityAuditSink {
    pub fn new(max_events: usize, max_bytes: usize, max_age: Duration) -> Self {
        Self {
            inner: Arc::new(std::sync::Mutex::new(BoundedSecurityAuditState {
                events: VecDeque::new(),
                retained_bytes: 0,
                degraded: false,
                next_request_id: 1,
                next_event_id: 1,
                next_sequence: 1,
            })),
            max_events,
            max_bytes,
            max_age,
        }
    }

    pub fn default_local() -> Self {
        Self::new(
            DEFAULT_SECURITY_AUDIT_MAX_EVENTS,
            DEFAULT_SECURITY_AUDIT_MAX_BYTES,
            DEFAULT_SECURITY_AUDIT_MAX_AGE,
        )
    }

    pub fn retained_events(&self) -> Vec<SecurityAuditEvent> {
        <Self as SecurityAuditSink>::retained_events(self)
    }

    pub fn retained_bytes(&self) -> usize {
        <Self as SecurityAuditSink>::retained_bytes(self)
    }

    pub fn retention_limits(&self) -> (usize, usize, Duration) {
        <Self as SecurityAuditSink>::retention_limits(self)
    }
}

impl Default for BoundedSecurityAuditSink {
    fn default() -> Self {
        Self::default_local()
    }
}

impl SecurityAuditSink for BoundedSecurityAuditSink {
    fn allocate_request_id(&self) -> Result<u64, SecurityAuditSinkError> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| SecurityAuditSinkError::Unavailable)?;
        let id = state.next_request_id;
        state.next_request_id = id
            .checked_add(1)
            .ok_or(SecurityAuditSinkError::Unavailable)?;
        Ok(id)
    }

    fn allocate_event_identity(&self) -> Result<(u64, u64), SecurityAuditSinkError> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| SecurityAuditSinkError::Unavailable)?;
        let event_id = state.next_event_id;
        let sequence = state.next_sequence;
        state.next_event_id = event_id
            .checked_add(1)
            .ok_or(SecurityAuditSinkError::Unavailable)?;
        state.next_sequence = sequence
            .checked_add(1)
            .ok_or(SecurityAuditSinkError::Unavailable)?;
        Ok((event_id, sequence))
    }

    fn append(&self, event: SecurityAuditEvent) -> Result<(), SecurityAuditSinkError> {
        let event_size = security_audit_event_size(&event);
        if event_size > SECURITY_AUDIT_MAX_EVENT_BYTES || event_size > self.max_bytes {
            return Err(SecurityAuditSinkError::EventTooLarge);
        }
        let mut state = self
            .inner
            .lock()
            .map_err(|_| SecurityAuditSinkError::Unavailable)?;
        let cutoff = event.timestamp.checked_sub(self.max_age);
        while state.events.len() >= self.max_events
            || state.retained_bytes + event_size > self.max_bytes
            || cutoff.is_some_and(|cutoff| {
                state
                    .events
                    .front()
                    .is_some_and(|retained| retained.timestamp < cutoff)
            })
        {
            let Some(expired) = state.events.pop_front() else {
                break;
            };
            state.retained_bytes = state
                .retained_bytes
                .saturating_sub(security_audit_event_size(&expired));
        }
        if state.retained_bytes + event_size > self.max_bytes
            || state.events.len() >= self.max_events
        {
            state.degraded = true;
            return Err(SecurityAuditSinkError::Backpressure);
        }
        state.retained_bytes += event_size;
        state.events.push_back(event);
        state.degraded = false;
        Ok(())
    }

    fn health(&self) -> SecurityAuditSinkHealth {
        self.inner
            .lock()
            .map(|state| {
                if state.degraded {
                    SecurityAuditSinkHealth::Degraded
                } else {
                    SecurityAuditSinkHealth::Healthy
                }
            })
            .unwrap_or(SecurityAuditSinkHealth::Degraded)
    }

    fn retained_events(&self) -> Vec<SecurityAuditEvent> {
        self.inner
            .lock()
            .map(|state| state.events.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn retained_bytes(&self) -> usize {
        self.inner
            .lock()
            .map(|state| state.retained_bytes)
            .unwrap_or_default()
    }

    fn retention_limits(&self) -> (usize, usize, Duration) {
        (self.max_events, self.max_bytes, self.max_age)
    }
}

fn security_audit_event_size(event: &SecurityAuditEvent) -> usize {
    let mut size = std::mem::size_of::<SecurityAuditEvent>() + event.service_identity.len();
    if let Some(principal) = &event.authenticated_principal {
        size += principal.issuer.len()
            + principal.subject.len()
            + principal.authentication_provider.len()
            + principal.authentication_method.len();
    }
    if let Some(actor) = &event.asserted_actor {
        size += actor.actor_id.len();
    }
    if let Some(workspace) = &event.workspace {
        size += workspace.len();
    }
    if let Some(policy_version) = &event.policy_version {
        size += policy_version.len();
    }
    for operation in &event.operations {
        size += operation.workspace.len();
        if let Some(model) = &operation.model {
            size += model.len();
        }
    }
    size
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationReason {
    AnonymousLocalProfile,
    ExplicitPolicyAllow,
    NoMatchingPermission,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationDecision {
    Allow { reason: AuthorizationReason },
    Deny { reason: AuthorizationReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthenticationError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyEvaluationError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionTableConfig {
    pub version: String,
    pub assignments: Vec<PermissionAssignment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolePermissionTableConfig {
    pub version: String,
    pub roles: Vec<PermissionRole>,
    pub assignments: Vec<RolePermissionAssignment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRole {
    pub name: String,
    pub permissions: Vec<Permission>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolePermissionAssignment {
    pub principal: Principal,
    pub scope: PermissionScope,
    pub permissions: Vec<Permission>,
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionAssignment {
    pub principal: Principal,
    pub scope: PermissionScope,
    pub permissions: Vec<Permission>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permission {
    pub action: SecurityAction,
    pub resource: ResourceSelector,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionScope {
    Service,
    Workspace(String),
    DeploymentLocalAllWorkspaces,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceSelector {
    Service,
    Workspace,
    NodeModel(String),
    AnyNodeModel,
    EdgeModel(String),
    AnyEdgeModel,
    OperationFamily,
    IndexCatalog,
    WorkspaceArtifact,
    ReservedAdmin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionTableConfigError {
    MissingPolicyVersion,
    DuplicatePrincipalScope,
    EmptyPermissionSet,
    EmptyPrincipal,
    EmptyScope,
    EmptyResourceSelector,
    EmptyRoleName,
    DuplicateRole,
    UnknownRole,
}

impl fmt::Display for PermissionTableConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::MissingPolicyVersion => "permission table policy version is required",
            Self::DuplicatePrincipalScope => {
                "permission table contains duplicate principal/scope assignment"
            }
            Self::EmptyPermissionSet => "permission table assignment has no permissions",
            Self::EmptyPrincipal => "permission table principal issuer and subject are required",
            Self::EmptyScope => "permission table workspace scope is empty",
            Self::EmptyResourceSelector => "permission table resource selector is empty",
            Self::EmptyRoleName => "permission table role name is empty",
            Self::DuplicateRole => "permission table contains a duplicate role name",
            Self::UnknownRole => "permission table assignment references an unknown role",
        })
    }
}

impl Error for PermissionTableConfigError {}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PrincipalKey {
    issuer: String,
    subject: String,
}

impl From<&Principal> for PrincipalKey {
    fn from(principal: &Principal) -> Self {
        Self {
            issuer: principal.issuer.clone(),
            subject: principal.subject.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PermissionTablePolicy {
    version: String,
    assignments: BTreeMap<(PrincipalKey, PermissionScopeKey), BTreeSet<PermissionKey>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PermissionScopeKey {
    Service,
    Workspace(String),
    DeploymentLocalAllWorkspaces,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PermissionKey {
    action: SecurityAction,
    resource: ResourceSelectorKey,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ResourceSelectorKey {
    Service,
    Workspace,
    NodeModel(String),
    AnyNodeModel,
    EdgeModel(String),
    AnyEdgeModel,
    OperationFamily,
    IndexCatalog,
    WorkspaceArtifact,
    ReservedAdmin,
}

impl PermissionTablePolicy {
    pub fn new(config: PermissionTableConfig) -> Result<Self, PermissionTableConfigError> {
        if config.version.trim().is_empty() {
            return Err(PermissionTableConfigError::MissingPolicyVersion);
        }
        let mut assignments = BTreeMap::new();
        for assignment in config.assignments {
            if assignment.principal.issuer.is_empty() || assignment.principal.subject.is_empty() {
                return Err(PermissionTableConfigError::EmptyPrincipal);
            }
            if assignment.permissions.is_empty() {
                return Err(PermissionTableConfigError::EmptyPermissionSet);
            }
            let scope = PermissionScopeKey::try_from(assignment.scope)?;
            let principal = PrincipalKey::from(&assignment.principal);
            let key = (principal, scope);
            let mut permissions = BTreeSet::new();
            for permission in assignment.permissions {
                permissions.insert(PermissionKey::try_from(permission)?);
            }
            if assignments.insert(key, permissions).is_some() {
                return Err(PermissionTableConfigError::DuplicatePrincipalScope);
            }
        }
        Ok(Self {
            version: config.version,
            assignments,
        })
    }

    pub fn from_role_config(
        config: RolePermissionTableConfig,
    ) -> Result<Self, PermissionTableConfigError> {
        let mut roles = BTreeMap::new();
        for role in config.roles {
            if role.name.is_empty() {
                return Err(PermissionTableConfigError::EmptyRoleName);
            }
            if role.permissions.is_empty() {
                return Err(PermissionTableConfigError::EmptyPermissionSet);
            }
            if roles.insert(role.name, role.permissions).is_some() {
                return Err(PermissionTableConfigError::DuplicateRole);
            }
        }
        let mut assignments = Vec::with_capacity(config.assignments.len());
        for assignment in config.assignments {
            let mut permissions = assignment.permissions;
            for role_name in assignment.roles {
                let role_permissions = roles
                    .get(&role_name)
                    .ok_or(PermissionTableConfigError::UnknownRole)?;
                permissions.extend(role_permissions.clone());
            }
            assignments.push(PermissionAssignment {
                principal: assignment.principal,
                scope: assignment.scope,
                permissions,
            });
        }
        Self::new(PermissionTableConfig {
            version: config.version,
            assignments,
        })
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    fn has_permission(
        &self,
        principal: &PrincipalKey,
        operation: &SecurityOperation,
        permission: &PermissionKey,
    ) -> bool {
        let mut keys = vec![(
            principal.clone(),
            match operation.resource.kind {
                SecurityResourceKind::Service => PermissionScopeKey::Service,
                _ => PermissionScopeKey::Workspace(operation.resource.workspace.clone()),
            },
        )];
        if operation.resource.kind != SecurityResourceKind::Service {
            keys.push((
                principal.clone(),
                PermissionScopeKey::DeploymentLocalAllWorkspaces,
            ));
        }
        keys.into_iter().any(|key| {
            self.assignments.get(&key).is_some_and(|permissions| {
                permissions
                    .iter()
                    .any(|candidate| candidate.matches(permission))
            })
        })
    }
}

impl AuthorizationPolicy for PermissionTablePolicy {
    fn policy_version(&self) -> Option<&str> {
        Some(&self.version)
    }

    fn evaluate(
        &self,
        context: &SecurityRequestContext,
    ) -> Result<AuthorizationDecision, PolicyEvaluationError> {
        let Some(principal) = context.authenticated_principal.as_ref() else {
            return Ok(AuthorizationDecision::Deny {
                reason: AuthorizationReason::NoMatchingPermission,
            });
        };
        let principal = PrincipalKey::from(principal);
        for operation in &context.operations {
            let Some(permission) = PermissionKey::from_operation(operation) else {
                return Ok(AuthorizationDecision::Deny {
                    reason: AuthorizationReason::NoMatchingPermission,
                });
            };
            if !self.has_permission(&principal, operation, &permission) {
                return Ok(AuthorizationDecision::Deny {
                    reason: AuthorizationReason::NoMatchingPermission,
                });
            }
        }
        Ok(AuthorizationDecision::Allow {
            reason: AuthorizationReason::ExplicitPolicyAllow,
        })
    }
}

impl TryFrom<PermissionScope> for PermissionScopeKey {
    type Error = PermissionTableConfigError;

    fn try_from(scope: PermissionScope) -> Result<Self, Self::Error> {
        Ok(match scope {
            PermissionScope::Service => Self::Service,
            PermissionScope::Workspace(workspace) => {
                if workspace.is_empty() {
                    return Err(PermissionTableConfigError::EmptyScope);
                }
                Self::Workspace(workspace)
            }
            PermissionScope::DeploymentLocalAllWorkspaces => Self::DeploymentLocalAllWorkspaces,
        })
    }
}

impl TryFrom<Permission> for PermissionKey {
    type Error = PermissionTableConfigError;

    fn try_from(permission: Permission) -> Result<Self, Self::Error> {
        Ok(Self {
            action: permission.action,
            resource: ResourceSelectorKey::try_from(permission.resource)?,
        })
    }
}

impl PermissionKey {
    fn from_operation(operation: &SecurityOperation) -> Option<Self> {
        let resource = match operation.resource.kind {
            SecurityResourceKind::Service => ResourceSelectorKey::Service,
            SecurityResourceKind::Workspace => ResourceSelectorKey::Workspace,
            SecurityResourceKind::NodeModel => {
                ResourceSelectorKey::NodeModel(operation.resource.model.clone()?)
            }
            SecurityResourceKind::EdgeModel => {
                ResourceSelectorKey::EdgeModel(operation.resource.model.clone()?)
            }
            SecurityResourceKind::OperationFamily => ResourceSelectorKey::OperationFamily,
            SecurityResourceKind::IndexCatalog => ResourceSelectorKey::IndexCatalog,
            SecurityResourceKind::WorkspaceArtifact => ResourceSelectorKey::WorkspaceArtifact,
            SecurityResourceKind::ReservedAdmin => ResourceSelectorKey::ReservedAdmin,
        };
        Some(Self {
            action: operation.action,
            resource,
        })
    }

    fn matches(&self, required: &Self) -> bool {
        self.action == required.action && self.resource.matches(&required.resource)
    }
}

impl ResourceSelectorKey {
    fn matches(&self, required: &Self) -> bool {
        match (self, required) {
            (Self::AnyNodeModel, Self::NodeModel(_)) => true,
            (Self::AnyEdgeModel, Self::EdgeModel(_)) => true,
            _ => self == required,
        }
    }
}

impl TryFrom<ResourceSelector> for ResourceSelectorKey {
    type Error = PermissionTableConfigError;

    fn try_from(selector: ResourceSelector) -> Result<Self, Self::Error> {
        Ok(match selector {
            ResourceSelector::Service => Self::Service,
            ResourceSelector::Workspace => Self::Workspace,
            ResourceSelector::NodeModel(model) => {
                if model.is_empty() {
                    return Err(PermissionTableConfigError::EmptyResourceSelector);
                }
                Self::NodeModel(model)
            }
            ResourceSelector::AnyNodeModel => Self::AnyNodeModel,
            ResourceSelector::EdgeModel(model) => {
                if model.is_empty() {
                    return Err(PermissionTableConfigError::EmptyResourceSelector);
                }
                Self::EdgeModel(model)
            }
            ResourceSelector::AnyEdgeModel => Self::AnyEdgeModel,
            ResourceSelector::OperationFamily => Self::OperationFamily,
            ResourceSelector::IndexCatalog => Self::IndexCatalog,
            ResourceSelector::WorkspaceArtifact => Self::WorkspaceArtifact,
            ResourceSelector::ReservedAdmin => Self::ReservedAdmin,
        })
    }
}

pub const MTLS_CERTIFICATE_AUTHENTICATION_METHOD: &str = "mtls-certificate";

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CertificateFingerprint([u8; 32]);

impl CertificateFingerprint {
    pub fn sha256_der(der: &[u8]) -> Self {
        let digest = digest::digest(&digest::SHA256, der);
        let mut bytes = [0; 32];
        bytes.copy_from_slice(digest.as_ref());
        Self(bytes)
    }

    pub fn from_hex(input: &str) -> Result<Self, CertificatePrincipalMappingConfigError> {
        let input = input.trim();
        if input.len() != 64 {
            return Err(CertificatePrincipalMappingConfigError);
        }
        let mut bytes = [0; 32];
        for (index, chunk) in input.as_bytes().chunks_exact(2).enumerate() {
            let high = hex_nibble(chunk[0]).ok_or(CertificatePrincipalMappingConfigError)?;
            let low = hex_nibble(chunk[1]).ok_or(CertificatePrincipalMappingConfigError)?;
            bytes[index] = (high << 4) | low;
        }
        Ok(Self(bytes))
    }

    pub fn as_hex(&self) -> String {
        let mut output = String::with_capacity(64);
        for byte in self.0 {
            write!(&mut output, "{byte:02x}").expect("writing to String cannot fail");
        }
        output
    }
}

pub fn certificate_fingerprint_from_pem_or_der(
    input: &[u8],
) -> Result<CertificateFingerprint, CertificatePrincipalMappingConfigError> {
    if input.starts_with(b"-----BEGIN CERTIFICATE-----") {
        let pem = std::str::from_utf8(input).map_err(|_| CertificatePrincipalMappingConfigError)?;
        let mut in_body = false;
        let mut body = String::new();
        for line in pem.lines() {
            let trimmed = line.trim();
            if trimmed == "-----BEGIN CERTIFICATE-----" {
                in_body = true;
                continue;
            }
            if trimmed == "-----END CERTIFICATE-----" {
                let der = base64::engine::general_purpose::STANDARD
                    .decode(body.as_bytes())
                    .map_err(|_| CertificatePrincipalMappingConfigError)?;
                return Ok(CertificateFingerprint::sha256_der(&der));
            }
            if in_body {
                body.push_str(trimmed);
            }
        }
        return Err(CertificatePrincipalMappingConfigError);
    }
    Ok(CertificateFingerprint::sha256_der(input))
}

impl fmt::Debug for CertificateFingerprint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CertificateFingerprint(<redacted>)")
    }
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct CertificatePrincipalMapping {
    pub fingerprint: CertificateFingerprint,
    pub principal: Principal,
}

impl fmt::Debug for CertificatePrincipalMapping {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CertificatePrincipalMapping(<redacted>)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CertificatePrincipalMappingConfigError;

impl fmt::Display for CertificatePrincipalMappingConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invalid certificate principal mapping configuration")
    }
}

impl Error for CertificatePrincipalMappingConfigError {}

#[derive(Clone)]
pub struct CertificatePrincipalAuthenticator {
    mappings: Arc<RwLock<Arc<BTreeMap<CertificateFingerprint, Principal>>>>,
}

impl CertificatePrincipalAuthenticator {
    pub fn new(
        mappings: impl IntoIterator<Item = CertificatePrincipalMapping>,
    ) -> Result<Self, CertificatePrincipalMappingConfigError> {
        Ok(Self {
            mappings: Arc::new(RwLock::new(Arc::new(validated_certificate_mappings(
                mappings,
            )?))),
        })
    }

    pub fn replace_mappings(
        &self,
        mappings: impl IntoIterator<Item = CertificatePrincipalMapping>,
    ) -> Result<(), CertificatePrincipalMappingConfigError> {
        let mappings = Arc::new(validated_certificate_mappings(mappings)?);
        let mut active = self
            .mappings
            .write()
            .map_err(|_| CertificatePrincipalMappingConfigError)?;
        *active = mappings;
        Ok(())
    }
}

impl fmt::Debug for CertificatePrincipalAuthenticator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CertificatePrincipalAuthenticator(<redacted mappings>)")
    }
}

impl ApplicationAuthenticator for CertificatePrincipalAuthenticator {
    fn authenticate(
        &self,
        transport_peer: &TransportPeer,
        _metadata: &MetadataMap,
    ) -> Result<Option<Principal>, AuthenticationError> {
        let leaf_der = transport_peer
            .client_certificate_leaf_der
            .as_deref()
            .ok_or(AuthenticationError)?;
        let fingerprint = CertificateFingerprint::sha256_der(leaf_der);
        let mappings = self
            .mappings
            .read()
            .map_err(|_| AuthenticationError)?
            .clone();
        let mut principal = mappings
            .get(&fingerprint)
            .cloned()
            .ok_or(AuthenticationError)?;
        principal.authentication_method = MTLS_CERTIFICATE_AUTHENTICATION_METHOD.into();
        Ok(Some(principal))
    }
}

fn validated_certificate_mappings(
    mappings: impl IntoIterator<Item = CertificatePrincipalMapping>,
) -> Result<BTreeMap<CertificateFingerprint, Principal>, CertificatePrincipalMappingConfigError> {
    let mut validated = BTreeMap::new();
    for mapping in mappings {
        if mapping.principal.issuer.is_empty()
            || mapping.principal.subject.is_empty()
            || validated
                .insert(mapping.fingerprint, mapping.principal)
                .is_some()
        {
            return Err(CertificatePrincipalMappingConfigError);
        }
    }
    Ok(validated)
}

#[derive(Debug)]
pub enum ServiceSecurityConfigFileError {
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    CertificateMapping(CertificatePrincipalMappingConfigError),
    PermissionTable(PermissionTableConfigError),
    UnknownAction(String),
    UnknownScope(String),
    UnknownResource(String),
    MissingWorkspaceScopeValue,
    MissingModelResourceValue,
}

impl fmt::Display for ServiceSecurityConfigFileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, source } => write!(
                formatter,
                "failed to read service security config '{}': {source}",
                path.display()
            ),
            Self::Json { path, source } => write!(
                formatter,
                "failed to parse service security config '{}': {source}",
                path.display()
            ),
            Self::CertificateMapping(error) => write!(formatter, "{error}"),
            Self::PermissionTable(error) => write!(formatter, "{error}"),
            Self::UnknownAction(action) => write!(
                formatter,
                "service security config contains unknown permission action '{action}'"
            ),
            Self::UnknownScope(scope) => write!(
                formatter,
                "service security config contains unknown permission scope '{scope}'"
            ),
            Self::UnknownResource(resource) => write!(
                formatter,
                "service security config contains unknown permission resource '{resource}'"
            ),
            Self::MissingWorkspaceScopeValue => formatter
                .write_str("service security config workspace scope requires a workspace value"),
            Self::MissingModelResourceValue => {
                formatter.write_str("service security config model resource requires a model value")
            }
        }
    }
}

impl Error for ServiceSecurityConfigFileError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Json { source, .. } => Some(source),
            Self::CertificateMapping(error) => Some(error),
            Self::PermissionTable(error) => Some(error),
            Self::UnknownAction(_)
            | Self::UnknownScope(_)
            | Self::UnknownResource(_)
            | Self::MissingWorkspaceScopeValue
            | Self::MissingModelResourceValue => None,
        }
    }
}

impl From<CertificatePrincipalMappingConfigError> for ServiceSecurityConfigFileError {
    fn from(error: CertificatePrincipalMappingConfigError) -> Self {
        Self::CertificateMapping(error)
    }
}

impl From<PermissionTableConfigError> for ServiceSecurityConfigFileError {
    fn from(error: PermissionTableConfigError) -> Self {
        Self::PermissionTable(error)
    }
}

#[derive(Debug, Deserialize)]
struct ServiceSecurityConfigFile {
    certificate_mappings: Vec<CertificatePrincipalMappingFile>,
    permission_table: PermissionTableFile,
}

#[derive(Debug, Deserialize)]
struct CertificatePrincipalMappingFile {
    fingerprint_sha256: String,
    principal: PrincipalFile,
}

#[derive(Debug, Deserialize)]
struct PrincipalFile {
    issuer: String,
    subject: String,
}

#[derive(Debug, Deserialize)]
struct PermissionTableFile {
    version: String,
    assignments: Vec<PermissionAssignmentFile>,
}

#[derive(Debug, Deserialize)]
struct PermissionAssignmentFile {
    principal: PrincipalFile,
    scope: ScopeFile,
    permissions: Vec<PermissionFile>,
}

#[derive(Debug, Deserialize)]
struct PermissionFile {
    action: String,
    resource: ResourceFile,
}

#[derive(Debug, Deserialize)]
struct ScopeFile {
    kind: String,
    workspace: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResourceFile {
    kind: String,
    model: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceSecurityConfigError {
    profile: ServiceSecurityProfile,
    bind_addr: SocketAddr,
}

impl fmt::Display for ServiceSecurityConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{:?} service security profile may only bind to loopback addresses; refused {}",
            self.profile, self.bind_addr
        )
    }
}

impl Error for ServiceSecurityConfigError {}

pub trait ApplicationAuthenticator: Send + Sync {
    fn authenticate(
        &self,
        transport_peer: &TransportPeer,
        metadata: &MetadataMap,
    ) -> Result<Option<Principal>, AuthenticationError>;
}

pub trait AuthorizationPolicy: Send + Sync {
    fn policy_version(&self) -> Option<&str> {
        None
    }

    fn evaluate(
        &self,
        context: &SecurityRequestContext,
    ) -> Result<AuthorizationDecision, PolicyEvaluationError>;
}

struct NoApplicationAuthenticator;

impl ApplicationAuthenticator for NoApplicationAuthenticator {
    fn authenticate(
        &self,
        _transport_peer: &TransportPeer,
        _metadata: &MetadataMap,
    ) -> Result<Option<Principal>, AuthenticationError> {
        Ok(None)
    }
}

struct AnonymousLocalPolicy;

impl AuthorizationPolicy for AnonymousLocalPolicy {
    fn evaluate(
        &self,
        _context: &SecurityRequestContext,
    ) -> Result<AuthorizationDecision, PolicyEvaluationError> {
        Ok(AuthorizationDecision::Allow {
            reason: AuthorizationReason::AnonymousLocalProfile,
        })
    }
}

struct DefaultDenyPolicy;

impl AuthorizationPolicy for DefaultDenyPolicy {
    fn evaluate(
        &self,
        _context: &SecurityRequestContext,
    ) -> Result<AuthorizationDecision, PolicyEvaluationError> {
        Ok(AuthorizationDecision::Deny {
            reason: AuthorizationReason::NoMatchingPermission,
        })
    }
}

struct PolicyLoadFailurePolicy;

impl AuthorizationPolicy for PolicyLoadFailurePolicy {
    fn evaluate(
        &self,
        _context: &SecurityRequestContext,
    ) -> Result<AuthorizationDecision, PolicyEvaluationError> {
        Err(PolicyEvaluationError)
    }
}

/// One authentication/authorization policy generation.
///
/// Requests take a single snapshot and use it for authentication,
/// authorization and the recorded policy version, so a reload can never mix
/// certificate mappings from one generation with permissions from another.
struct SecurityPolicyState {
    authenticator: Arc<dyn ApplicationAuthenticator>,
    policy: Arc<dyn AuthorizationPolicy>,
}

type SharedSecurityPolicyState = Arc<RwLock<Arc<SecurityPolicyState>>>;

fn shared_security_policy_state(
    authenticator: Arc<dyn ApplicationAuthenticator>,
    policy: Arc<dyn AuthorizationPolicy>,
) -> SharedSecurityPolicyState {
    Arc::new(RwLock::new(Arc::new(SecurityPolicyState {
        authenticator,
        policy,
    })))
}

#[derive(Clone)]
pub struct ServiceSecurityConfig {
    profile: ServiceSecurityProfile,
    policy_state: SharedSecurityPolicyState,
    reload_source: Option<PathBuf>,
    max_batch_operations: usize,
    max_select_paths: usize,
    audit_sink: Arc<dyn SecurityAuditSink>,
}

impl ServiceSecurityConfig {
    /// Local developer/test profile with no application principal.
    ///
    /// This profile is intentionally limited to loopback transport. Use
    /// [`ServiceSecurityConfig::validate_bind_addr`] before starting a socket
    /// listener, and the gRPC service also rejects non-loopback peers at
    /// request time as defense in depth.
    pub fn anonymous_local() -> Self {
        Self {
            profile: ServiceSecurityProfile::AnonymousLocal,
            policy_state: shared_security_policy_state(
                Arc::new(NoApplicationAuthenticator),
                Arc::new(AnonymousLocalPolicy),
            ),
            reload_source: None,
            max_batch_operations: usize::MAX,
            max_select_paths: grm_rs::DEFAULT_MAX_SELECT_PATHS,
            audit_sink: Arc::new(BoundedSecurityAuditSink::default_local()),
        }
    }

    /// Docker-hosted local demo profile with no application principal.
    ///
    /// This profile is intentionally weaker than [`ServiceSecurityProfile::Secured`]
    /// and exists so a container can bind to `0.0.0.0` while callers publish
    /// the host port on loopback only, for example `127.0.0.1:50051:50051`.
    /// It must not be used for production or untrusted networks.
    pub fn docker_local_insecure() -> Self {
        Self {
            profile: ServiceSecurityProfile::DockerLocalInsecure,
            policy_state: shared_security_policy_state(
                Arc::new(NoApplicationAuthenticator),
                Arc::new(AnonymousLocalPolicy),
            ),
            reload_source: None,
            max_batch_operations: usize::MAX,
            max_select_paths: grm_rs::DEFAULT_MAX_SELECT_PATHS,
            audit_sink: Arc::new(BoundedSecurityAuditSink::default_local()),
        }
    }

    pub fn secured() -> Self {
        Self {
            profile: ServiceSecurityProfile::Secured,
            policy_state: shared_security_policy_state(
                Arc::new(NoApplicationAuthenticator),
                Arc::new(DefaultDenyPolicy),
            ),
            reload_source: None,
            max_batch_operations: 128,
            max_select_paths: grm_rs::DEFAULT_MAX_SELECT_PATHS,
            audit_sink: Arc::new(BoundedSecurityAuditSink::default_local()),
        }
    }

    pub fn secured_from_config_file(
        path: impl AsRef<Path>,
    ) -> Result<Self, ServiceSecurityConfigFileError> {
        let path = path.as_ref();
        let state = build_security_policy_state_from_file(path)?;
        let mut config = Self::secured();
        config.policy_state = Arc::new(RwLock::new(Arc::new(state)));
        config.reload_source = Some(path.to_path_buf());
        Ok(config)
    }

    /// Replace the authenticator for this configuration value.
    ///
    /// Builders produce an independent policy generation, so other clones of
    /// the configuration are unaffected. A configuration whose authenticator
    /// or policy is replaced this way no longer reloads from a config file.
    pub fn with_authenticator(mut self, authenticator: Arc<dyn ApplicationAuthenticator>) -> Self {
        let policy = self.policy_snapshot().policy.clone();
        self.policy_state = shared_security_policy_state(authenticator, policy);
        self.reload_source = None;
        self
    }

    pub fn with_policy(mut self, policy: Arc<dyn AuthorizationPolicy>) -> Self {
        let authenticator = self.policy_snapshot().authenticator.clone();
        self.policy_state = shared_security_policy_state(authenticator, policy);
        self.reload_source = None;
        self
    }

    pub fn with_policy_load_failure(self) -> Self {
        self.with_policy(Arc::new(PolicyLoadFailurePolicy))
    }

    pub fn with_max_batch_operations(mut self, max_batch_operations: usize) -> Self {
        self.max_batch_operations = max_batch_operations;
        self
    }

    /// Set the most paths one select may match. Every profile starts with
    /// [`grm_rs::DEFAULT_MAX_SELECT_PATHS`]. A select that goes over it is
    /// answered `RESOURCE_EXHAUSTED` and returns no rows. Finds are not
    /// bounded by it.
    pub fn with_max_select_paths(mut self, max_select_paths: usize) -> Self {
        self.max_select_paths = max_select_paths;
        self
    }

    /// The most paths one select may match.
    pub fn max_select_paths(&self) -> usize {
        self.max_select_paths
    }

    pub fn with_audit_sink(mut self, audit_sink: Arc<dyn SecurityAuditSink>) -> Self {
        self.audit_sink = audit_sink;
        self
    }

    pub fn profile(&self) -> ServiceSecurityProfile {
        self.profile
    }

    /// The policy version of the currently active policy generation.
    pub fn policy_version(&self) -> Option<String> {
        self.policy_snapshot()
            .policy
            .policy_version()
            .map(str::to_owned)
    }

    /// An operator handle that reloads certificate mappings and the permission
    /// table from the config file this configuration was built from.
    ///
    /// Returns `None` unless the configuration came from
    /// [`ServiceSecurityConfig::secured_from_config_file`]. Obtain the handle
    /// after selecting the final audit sink so reloads are audited there.
    pub fn policy_reloader(&self) -> Option<SecurityPolicyReloader> {
        let source = self.reload_source.clone()?;
        Some(SecurityPolicyReloader {
            source,
            policy_state: self.policy_state.clone(),
            audit_sink: self.audit_sink.clone(),
            audit_mode: security_audit_mode_for_profile(self.profile),
        })
    }

    fn policy_snapshot(&self) -> Arc<SecurityPolicyState> {
        // A poisoned lock still holds a fully built generation: swaps replace
        // the Arc in one assignment, so readers never observe a partial state.
        match self.policy_state.read() {
            Ok(state) => state.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Select the service-owned durable local audit store under `service_root/audit`.
    pub fn with_durable_audit_store(
        self,
        service_root: impl AsRef<Path>,
    ) -> Result<Self, SecurityAuditStoreOpenError> {
        self.with_durable_audit_retention(service_root, SecurityAuditRetention::default())
    }

    /// Like [`Self::with_durable_audit_store`], keeping the given amount of history.
    pub fn with_durable_audit_retention(
        self,
        service_root: impl AsRef<Path>,
        retention: SecurityAuditRetention,
    ) -> Result<Self, SecurityAuditStoreOpenError> {
        Ok(
            self.with_audit_sink(Arc::new(DurableSecurityAuditStore::open_with_retention(
                service_root,
                retention,
            )?)),
        )
    }

    pub fn validate_bind_addr(
        &self,
        bind_addr: SocketAddr,
    ) -> Result<(), ServiceSecurityConfigError> {
        if self.profile == ServiceSecurityProfile::AnonymousLocal && !bind_addr.ip().is_loopback() {
            return Err(ServiceSecurityConfigError {
                profile: self.profile,
                bind_addr,
            });
        }
        Ok(())
    }

    fn allows_transport_peer(&self, peer: &TransportPeer) -> bool {
        self.profile != ServiceSecurityProfile::AnonymousLocal || transport_peer_is_loopback(peer)
    }
}

fn build_security_policy_state_from_file(
    path: &Path,
) -> Result<SecurityPolicyState, ServiceSecurityConfigFileError> {
    let config = load_service_security_config_file(path)?;
    Ok(SecurityPolicyState {
        authenticator: Arc::new(CertificatePrincipalAuthenticator::new(
            config.certificate_mappings,
        )?),
        policy: Arc::new(PermissionTablePolicy::new(config.permission_table)?),
    })
}

fn security_audit_mode_for_profile(profile: ServiceSecurityProfile) -> SecurityAuditMode {
    match profile {
        ServiceSecurityProfile::Secured => SecurityAuditMode::Mandatory,
        ServiceSecurityProfile::AnonymousLocal | ServiceSecurityProfile::DockerLocalInsecure => {
            SecurityAuditMode::BestEffort
        }
    }
}

/// Outcome of a successful operator-triggered policy reload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityPolicyReloadOutcome {
    pub previous_policy_version: Option<String>,
    pub policy_version: Option<String>,
}

#[derive(Debug)]
pub enum SecurityPolicyReloadError {
    /// The config file could not be read, parsed or validated. The previously
    /// active policy generation keeps serving.
    InvalidConfig(ServiceSecurityConfigFileError),
    /// The reload could not be recorded in the mandatory security audit, so
    /// the previously active policy generation keeps serving.
    AuditUnavailable,
    /// The policy state lock was poisoned; nothing was swapped.
    StateUnavailable,
}

impl fmt::Display for SecurityPolicyReloadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(error) => {
                write!(formatter, "security policy reload rejected: {error}")
            }
            Self::AuditUnavailable => formatter.write_str(
                "security policy reload not applied: the security audit sink is unavailable",
            ),
            Self::StateUnavailable => formatter
                .write_str("security policy reload not applied: policy state is unavailable"),
        }
    }
}

impl Error for SecurityPolicyReloadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidConfig(error) => Some(error),
            Self::AuditUnavailable | Self::StateUnavailable => None,
        }
    }
}

/// Operator handle that atomically replaces the certificate mappings and the
/// permission table of a running service from its security config file.
///
/// The whole file is validated before anything changes; an invalid file is
/// rejected and the active generation keeps serving. Every attempt is recorded
/// in the security audit at stage `PolicyReload`. In the secured profile the
/// new generation is only activated after its audit record is accepted.
#[derive(Clone)]
pub struct SecurityPolicyReloader {
    source: PathBuf,
    policy_state: SharedSecurityPolicyState,
    audit_sink: Arc<dyn SecurityAuditSink>,
    audit_mode: SecurityAuditMode,
}

impl fmt::Debug for SecurityPolicyReloader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SecurityPolicyReloader")
            .field("source", &self.source)
            .field("audit_mode", &self.audit_mode)
            .finish_non_exhaustive()
    }
}

impl SecurityPolicyReloader {
    pub fn source(&self) -> &Path {
        &self.source
    }

    pub fn reload(&self) -> Result<SecurityPolicyReloadOutcome, SecurityPolicyReloadError> {
        // Read and validate under the write lock so concurrent reloads are
        // serialized and a slower, older read can never replace a newer one.
        // Requests wait only for the duration of one small file read.
        let mut active = self
            .policy_state
            .write()
            .map_err(|_| SecurityPolicyReloadError::StateUnavailable)?;
        let candidate = build_security_policy_state_from_file(&self.source);
        let previous_policy_version = active.policy.policy_version().map(str::to_owned);
        match candidate {
            Ok(candidate) => {
                let policy_version = candidate.policy.policy_version().map(str::to_owned);
                self.record(
                    SecurityAuditDecision::Allow,
                    SecurityAuditReason::PolicyReloaded,
                    policy_version.clone(),
                )?;
                *active = Arc::new(candidate);
                Ok(SecurityPolicyReloadOutcome {
                    previous_policy_version,
                    policy_version,
                })
            }
            Err(error) => {
                // Best effort: the rejection is reported to the operator even
                // when it cannot be recorded, and nothing changes either way.
                let _ = self.record(
                    SecurityAuditDecision::Error,
                    SecurityAuditReason::PolicyReloadRejected,
                    previous_policy_version,
                );
                Err(SecurityPolicyReloadError::InvalidConfig(error))
            }
        }
    }

    fn record(
        &self,
        decision: SecurityAuditDecision,
        reason: SecurityAuditReason,
        policy_version: Option<String>,
    ) -> Result<(), SecurityPolicyReloadError> {
        let result = (|| {
            let request_id = self.audit_sink.allocate_request_id()?;
            let event = SecurityAuditEvent {
                schema_version: SECURITY_AUDIT_SCHEMA_VERSION,
                event_id: 0,
                request_id,
                service_sequence: 0,
                timestamp: SystemTime::now(),
                service_identity: "grm-local-workspace-service".into(),
                mode: self.audit_mode,
                stage: SecurityAuditStage::PolicyReload,
                transport_peer: SecurityAuditTransportPeer {
                    remote_address_present: false,
                    client_certificate_present: false,
                },
                authenticated_principal: None,
                asserted_actor: None,
                workspace: None,
                operations: Vec::new(),
                policy_version,
                decision,
                reason,
                runtime_outcome: SecurityAuditRuntimeOutcome::NotReached,
                durability_outcome: SecurityAuditDurabilityOutcome::NotApplicable,
                delivery_outcome: SecurityAuditDeliveryOutcome::NotReached,
            };
            self.audit_sink.append_with_next_identity(event, true)
        })();
        match result {
            Ok(()) => Ok(()),
            Err(_) if self.audit_mode == SecurityAuditMode::BestEffort => Ok(()),
            Err(_) => Err(SecurityPolicyReloadError::AuditUnavailable),
        }
    }
}

struct LoadedServiceSecurityConfig {
    certificate_mappings: Vec<CertificatePrincipalMapping>,
    permission_table: PermissionTableConfig,
}

fn load_service_security_config_file(
    path: &Path,
) -> Result<LoadedServiceSecurityConfig, ServiceSecurityConfigFileError> {
    let bytes = fs::read(path).map_err(|source| ServiceSecurityConfigFileError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    let file: ServiceSecurityConfigFile =
        serde_json::from_slice(&bytes).map_err(|source| ServiceSecurityConfigFileError::Json {
            path: path.to_path_buf(),
            source,
        })?;
    let certificate_mappings = file
        .certificate_mappings
        .into_iter()
        .map(|mapping| {
            Ok(CertificatePrincipalMapping {
                fingerprint: CertificateFingerprint::from_hex(&mapping.fingerprint_sha256)
                    .map_err(ServiceSecurityConfigFileError::CertificateMapping)?,
                principal: Principal {
                    issuer: mapping.principal.issuer,
                    subject: mapping.principal.subject,
                    authentication_method: MTLS_CERTIFICATE_AUTHENTICATION_METHOD.into(),
                },
            })
        })
        .collect::<Result<Vec<_>, ServiceSecurityConfigFileError>>()?;
    let assignments = file
        .permission_table
        .assignments
        .into_iter()
        .map(permission_assignment_from_file)
        .collect::<Result<Vec<_>, ServiceSecurityConfigFileError>>()?;
    Ok(LoadedServiceSecurityConfig {
        certificate_mappings,
        permission_table: PermissionTableConfig {
            version: file.permission_table.version,
            assignments,
        },
    })
}

fn permission_assignment_from_file(
    assignment: PermissionAssignmentFile,
) -> Result<PermissionAssignment, ServiceSecurityConfigFileError> {
    Ok(PermissionAssignment {
        principal: Principal {
            issuer: assignment.principal.issuer,
            subject: assignment.principal.subject,
            authentication_method: MTLS_CERTIFICATE_AUTHENTICATION_METHOD.into(),
        },
        scope: permission_scope_from_file(assignment.scope)?,
        permissions: assignment
            .permissions
            .into_iter()
            .map(permission_from_file)
            .collect::<Result<Vec<_>, ServiceSecurityConfigFileError>>()?,
    })
}

fn permission_scope_from_file(
    scope: ScopeFile,
) -> Result<PermissionScope, ServiceSecurityConfigFileError> {
    match scope.kind.as_str() {
        "service" => Ok(PermissionScope::Service),
        "workspace" => {
            Ok(PermissionScope::Workspace(scope.workspace.ok_or(
                ServiceSecurityConfigFileError::MissingWorkspaceScopeValue,
            )?))
        }
        "deployment_local_all_workspaces" => Ok(PermissionScope::DeploymentLocalAllWorkspaces),
        other => Err(ServiceSecurityConfigFileError::UnknownScope(other.into())),
    }
}

fn permission_from_file(
    permission: PermissionFile,
) -> Result<Permission, ServiceSecurityConfigFileError> {
    Ok(Permission {
        action: security_action_from_str(&permission.action)?,
        resource: resource_selector_from_file(permission.resource)?,
    })
}

fn security_action_from_str(
    action: &str,
) -> Result<SecurityAction, ServiceSecurityConfigFileError> {
    Ok(match action {
        "workspace.create" => SecurityAction::WorkspaceCreate,
        "workspace.open" => SecurityAction::WorkspaceOpen,
        "workspace.close" => SecurityAction::WorkspaceClose,
        "workspace.inspect" => SecurityAction::WorkspaceInspect,
        "workspace.save" => SecurityAction::WorkspaceSave,
        "workspace.load" => SecurityAction::WorkspaceLoad,
        "workspace.export" => SecurityAction::WorkspaceExport,
        "workspace.import" => SecurityAction::WorkspaceImport,
        "schema.define" => SecurityAction::SchemaDefine,
        "schema.inspect" => SecurityAction::SchemaInspect,
        "node.create" => SecurityAction::NodeCreate,
        "node.read" => SecurityAction::NodeRead,
        "node.update" => SecurityAction::NodeUpdate,
        "node.delete" => SecurityAction::NodeDelete,
        "edge.create" => SecurityAction::EdgeCreate,
        "edge.read" => SecurityAction::EdgeRead,
        "edge.update" => SecurityAction::EdgeUpdate,
        "edge.delete" => SecurityAction::EdgeDelete,
        "query" => SecurityAction::Query,
        "traverse" => SecurityAction::Traverse,
        "explain" => SecurityAction::Explain,
        "profile" => SecurityAction::Profile,
        "batch.apply" => SecurityAction::BatchApply,
        "index.inspect" => SecurityAction::IndexInspect,
        "audit.inspect" => SecurityAction::AuditInspect,
        other => return Err(ServiceSecurityConfigFileError::UnknownAction(other.into())),
    })
}

fn resource_selector_from_file(
    resource: ResourceFile,
) -> Result<ResourceSelector, ServiceSecurityConfigFileError> {
    match resource.kind.as_str() {
        "service" => Ok(ResourceSelector::Service),
        "workspace" => Ok(ResourceSelector::Workspace),
        "node_model" => {
            Ok(ResourceSelector::NodeModel(resource.model.ok_or(
                ServiceSecurityConfigFileError::MissingModelResourceValue,
            )?))
        }
        "any_node_model" => Ok(ResourceSelector::AnyNodeModel),
        "edge_model" => {
            Ok(ResourceSelector::EdgeModel(resource.model.ok_or(
                ServiceSecurityConfigFileError::MissingModelResourceValue,
            )?))
        }
        "any_edge_model" => Ok(ResourceSelector::AnyEdgeModel),
        "operation_family" => Ok(ResourceSelector::OperationFamily),
        "index_catalog" => Ok(ResourceSelector::IndexCatalog),
        "workspace_artifact" => Ok(ResourceSelector::WorkspaceArtifact),
        "reserved_admin" => Ok(ResourceSelector::ReservedAdmin),
        other => Err(ServiceSecurityConfigFileError::UnknownResource(
            other.into(),
        )),
    }
}

fn transport_peer_is_loopback(peer: &TransportPeer) -> bool {
    match peer.remote_address.as_deref() {
        None => true,
        Some(address) => address
            .parse::<SocketAddr>()
            .map(|address| address.ip())
            .or_else(|_| address.parse().map(|address: std::net::IpAddr| address))
            .ok()
            .is_some_and(|address| address.is_loopback()),
    }
}

#[derive(Clone)]
pub struct GrpcWorkspaceService {
    inner: Arc<Mutex<InProcessWorkspaceService>>,
    security: ServiceSecurityConfig,
    fallback_audit_request_id: Arc<AtomicU64>,
    fallback_audit_event_id: Arc<AtomicU64>,
    fallback_audit_sequence: Arc<AtomicU64>,
    best_effort_audit_failures: Arc<AtomicU64>,
    audit_degraded: Arc<AtomicBool>,
}

impl GrpcWorkspaceService {
    pub fn new(security: ServiceSecurityConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new(InProcessWorkspaceService::new())),
            security,
            fallback_audit_request_id: Arc::new(AtomicU64::new(1)),
            fallback_audit_event_id: Arc::new(AtomicU64::new(1)),
            fallback_audit_sequence: Arc::new(AtomicU64::new(1)),
            best_effort_audit_failures: Arc::new(AtomicU64::new(0)),
            audit_degraded: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_local_workspace_root(
        root: impl Into<PathBuf>,
        security: ServiceSecurityConfig,
    ) -> Self {
        Self::from_in_process(
            InProcessWorkspaceService::with_local_workspace_root(root),
            security,
        )
    }

    pub fn from_in_process(
        service: InProcessWorkspaceService,
        security: ServiceSecurityConfig,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(service)),
            security,
            fallback_audit_request_id: Arc::new(AtomicU64::new(1)),
            fallback_audit_event_id: Arc::new(AtomicU64::new(1)),
            fallback_audit_sequence: Arc::new(AtomicU64::new(1)),
            best_effort_audit_failures: Arc::new(AtomicU64::new(0)),
            audit_degraded: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn into_server(self) -> GrmServiceServer<Self> {
        GrmServiceServer::new(self)
    }

    pub fn best_effort_audit_failure_count(&self) -> u64 {
        self.best_effort_audit_failures.load(Ordering::Acquire)
    }

    fn record_best_effort_audit_failure(&self) {
        let _ = self.best_effort_audit_failures.fetch_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |value| Some(value.saturating_add(1)),
        );
    }

    fn request_security_inputs<T>(
        &self,
        request: &Request<T>,
        policy: &SecurityPolicyState,
    ) -> Result<(TransportPeer, Option<Principal>, Option<ActorAssertion>), SecurityEnforcementError>
    {
        let peer_certs = request.peer_certs();
        let client_certificate_leaf_der = peer_certs
            .as_ref()
            .and_then(|certificates| certificates.first())
            .map(|certificate| certificate.as_ref().to_vec());
        let transport_peer = TransportPeer {
            remote_address: request.remote_addr().map(|address| address.to_string()),
            client_certificate_present: client_certificate_leaf_der.is_some(),
            client_certificate_leaf_der,
        };
        if !self.security.allows_transport_peer(&transport_peer) {
            return Err(SecurityEnforcementError::AnonymousLocalRemotePeer);
        }
        let asserted_actor = actor_assertion(request.metadata())
            .map_err(|_| SecurityEnforcementError::InvalidActorAssertion)?;
        let authenticated_principal = policy
            .authenticator
            .authenticate(&transport_peer, request.metadata())
            .map_err(|_| SecurityEnforcementError::AuthenticationFailed)?;
        if self.security.profile == ServiceSecurityProfile::Secured
            && authenticated_principal.is_none()
        {
            return Err(SecurityEnforcementError::MissingPrincipal);
        }
        Ok((transport_peer, authenticated_principal, asserted_actor))
    }

    fn audit_mode(&self) -> SecurityAuditMode {
        security_audit_mode_for_profile(self.security.profile)
    }

    fn ensure_mandatory_audit_available(&self) -> Result<(), SecurityEnforcementError> {
        if self.security.profile != ServiceSecurityProfile::Secured {
            return Ok(());
        }
        if !self.audit_degraded.load(Ordering::Acquire) {
            return Ok(());
        }
        if let Ok(SecurityAuditSinkHealth::Healthy) = self.security.audit_sink.try_recover() {
            self.audit_degraded.store(false, Ordering::Release);
            return Ok(());
        }
        Err(SecurityEnforcementError::AuditSinkUnavailable)
    }

    fn security_status_response(
        &self,
        policy: &SecurityPolicyState,
        authenticated_principal: Option<Principal>,
    ) -> proto::SecurityStatusResponse {
        let principal = authenticated_principal
            .as_ref()
            .map(security_status_principal);
        let authentication_method = authenticated_principal
            .as_ref()
            .map(|principal| bounded_security_status_field(&principal.authentication_method))
            .unwrap_or_default();
        proto::SecurityStatusResponse {
            security_profile: security_profile_code(self.security.profile),
            identity_status: security_identity_status_code(
                self.security.profile,
                authenticated_principal.as_ref(),
            ),
            principal,
            authentication_method,
            policy_version: policy
                .policy
                .policy_version()
                .map(bounded_security_status_field)
                .unwrap_or_default(),
        }
    }

    fn security_audit_status_response(
        &self,
        include_recent_events: bool,
    ) -> proto::SecurityAuditStatusResponse {
        let recent_events = if include_recent_events {
            self.security
                .audit_sink
                .recent_events(25)
                .iter()
                .map(security_audit_event_summary)
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let (retention_max_events, retention_max_bytes, retention_max_age) =
            self.security.audit_sink.retention_limits();
        let sink_health = self.security.audit_sink.health();
        proto::SecurityAuditStatusResponse {
            security_profile: security_profile_code(self.security.profile),
            audit_mode: security_audit_mode_code(self.audit_mode()),
            sink_health: security_audit_sink_health_code(sink_health),
            mandatory_audit_available: self.security.profile == ServiceSecurityProfile::Secured
                && sink_health == SecurityAuditSinkHealth::Healthy
                && !self.audit_degraded.load(Ordering::Acquire),
            retained_event_count: self.security.audit_sink.retained_event_count() as u64,
            recent_event_count: recent_events.len() as u64,
            retention_max_events: retention_max_events as u64,
            retention_max_bytes: retention_max_bytes as u64,
            retention_max_age_seconds: retention_max_age.as_secs(),
            future_dated_record_count: self.security.audit_sink.future_dated_records() as u64,
            last_recovery_status_code: if self.audit_degraded.load(Ordering::Acquire) {
                "degraded".into()
            } else {
                "ok".into()
            },
            recent_events,
        }
    }

    fn start_audit_request(
        &self,
        policy: &SecurityPolicyState,
    ) -> Result<SecurityAuditRequest, SecurityEnforcementError> {
        let mode = self.audit_mode();
        let (request_id, authoritative_persistence) =
            match self.security.audit_sink.allocate_request_id() {
                Ok(0) => (
                    self.fallback_audit_request_id
                        .fetch_add(1, Ordering::Relaxed),
                    true,
                ),
                Ok(id) => (id, true),
                Err(_) if mode == SecurityAuditMode::BestEffort => (
                    {
                        self.record_best_effort_audit_failure();
                        self.fallback_audit_request_id
                            .fetch_add(1, Ordering::Relaxed)
                    },
                    false,
                ),
                Err(_) => return Err(SecurityEnforcementError::AuditSinkUnavailable),
            };
        Ok(SecurityAuditRequest {
            request_id,
            service_identity: "grm-local-workspace-service".into(),
            mode,
            authoritative_persistence: Arc::new(AtomicBool::new(authoritative_persistence)),
            unsynced: UnsyncedAudit {
                pending: AtomicBool::new(false),
                sink: self.security.audit_sink.clone(),
                degraded: (mode == SecurityAuditMode::Mandatory)
                    .then(|| self.audit_degraded.clone()),
            },
            transport_peer: SecurityAuditTransportPeer {
                remote_address_present: false,
                client_certificate_present: false,
            },
            authenticated_principal: None,
            asserted_actor: None,
            workspace: None,
            operations: Vec::new(),
            policy_version: policy.policy.policy_version().map(str::to_owned),
        })
    }

    /// Record an event and wait until it, and everything this request recorded before
    /// it, is durable. Needed before an effect and before a response.
    fn audit_append(
        &self,
        request: &SecurityAuditRequest,
        event: SecurityAuditEvent,
    ) -> Result<(), SecurityEnforcementError> {
        self.audit_record(request, event, true)
    }

    /// Record an event that a later `audit_append` of the same request makes durable.
    /// If the request ends first, dropping it does.
    fn audit_append_unsynced(
        &self,
        request: &SecurityAuditRequest,
        event: SecurityAuditEvent,
    ) -> Result<(), SecurityEnforcementError> {
        self.audit_record(request, event, false)
    }

    fn audit_record(
        &self,
        request: &SecurityAuditRequest,
        mut event: SecurityAuditEvent,
        durable: bool,
    ) -> Result<(), SecurityEnforcementError> {
        if !request.authoritative_persistence.load(Ordering::Acquire) {
            return Ok(());
        }
        // Used only by a sink that issues no identities of its own.
        event.event_id = self.fallback_audit_event_id.fetch_add(1, Ordering::Relaxed);
        event.service_sequence = self.fallback_audit_sequence.fetch_add(1, Ordering::Relaxed);
        // The sink takes the identity and writes the record in one step, so records
        // reach the log in event id order when requests run at once.
        let recorded = self
            .security
            .audit_sink
            .append_with_next_identity(event, durable);
        match recorded {
            Ok(()) => {
                request.unsynced.pending.store(!durable, Ordering::Release);
                Ok(())
            }
            Err(_) if request.mode == SecurityAuditMode::BestEffort => {
                self.record_best_effort_audit_failure();
                request
                    .authoritative_persistence
                    .store(false, Ordering::Release);
                Ok(())
            }
            Err(SecurityAuditSinkError::EventTooLarge) => {
                Err(SecurityEnforcementError::AuditEventTooLarge)
            }
            Err(_) => Err(SecurityEnforcementError::AuditSinkUnavailable),
        }
    }

    fn audit_append_post_effect(&self, request: &SecurityAuditRequest, event: SecurityAuditEvent) {
        let recorded = self.audit_append(request, event);
        self.audit_check_post_effect(request, recorded);
    }

    fn audit_check_post_effect(
        &self,
        request: &SecurityAuditRequest,
        recorded: Result<(), SecurityEnforcementError>,
    ) {
        if recorded.is_err() && request.mode == SecurityAuditMode::Mandatory {
            self.audit_degraded.store(true, Ordering::Release);
            // The sink may accept nothing more until it has recovered. The service stays
            // degraded either way, so the next request checks again.
            let _ = self.security.audit_sink.try_recover();
            let emergency = self.audit_event(
                request,
                SecurityAuditStage::Delivery,
                SecurityAuditDecision::Error,
                SecurityAuditReason::SinkUnavailable,
            );
            let _ = self.audit_append(request, emergency);
        }
    }

    fn audit_event(
        &self,
        request: &SecurityAuditRequest,
        stage: SecurityAuditStage,
        decision: SecurityAuditDecision,
        reason: SecurityAuditReason,
    ) -> SecurityAuditEvent {
        SecurityAuditEvent {
            schema_version: SECURITY_AUDIT_SCHEMA_VERSION,
            event_id: 0,
            request_id: request.request_id,
            service_sequence: 0,
            timestamp: SystemTime::now(),
            service_identity: request.service_identity.clone(),
            mode: request.mode,
            stage,
            transport_peer: request.transport_peer.clone(),
            authenticated_principal: request.authenticated_principal.clone(),
            asserted_actor: request.asserted_actor.clone(),
            workspace: request.workspace.clone(),
            operations: request.operations.clone(),
            policy_version: request.policy_version.clone(),
            decision,
            reason,
            runtime_outcome: SecurityAuditRuntimeOutcome::NotReached,
            durability_outcome: SecurityAuditDurabilityOutcome::NotApplicable,
            delivery_outcome: SecurityAuditDeliveryOutcome::NotReached,
        }
    }

    fn authorize(
        &self,
        policy: &SecurityPolicyState,
        transport_peer: TransportPeer,
        authenticated_principal: Option<Principal>,
        asserted_actor: Option<ActorAssertion>,
        workspace: String,
        operations: Vec<SecurityOperation>,
    ) -> Result<AuthorizationDecision, SecurityEnforcementError> {
        let context = SecurityRequestContext {
            transport_peer,
            authenticated_principal,
            asserted_actor,
            delegated_actor: None,
            workspace,
            operations,
            policy_version: policy.policy.policy_version().map(str::to_owned),
        };
        policy
            .policy
            .evaluate(&context)
            .map_err(|_| SecurityEnforcementError::PolicyEvaluationFailed)
    }
}

/// Makes a request's remaining audit records durable when the request ends early, for
/// example because the client went away.
struct UnsyncedAudit {
    pending: AtomicBool,
    sink: Arc<dyn SecurityAuditSink>,
    /// Set when the records could not be saved and the profile requires them.
    degraded: Option<Arc<AtomicBool>>,
}

impl Drop for UnsyncedAudit {
    fn drop(&mut self) {
        if *self.pending.get_mut()
            && self.sink.sync().is_err()
            && let Some(degraded) = &self.degraded
        {
            degraded.store(true, Ordering::Release);
        }
    }
}

struct SecurityAuditRequest {
    request_id: u64,
    service_identity: String,
    mode: SecurityAuditMode,
    authoritative_persistence: Arc<AtomicBool>,
    unsynced: UnsyncedAudit,
    transport_peer: SecurityAuditTransportPeer,
    authenticated_principal: Option<SecurityAuditPrincipal>,
    asserted_actor: Option<SecurityAuditActorAssertion>,
    workspace: Option<String>,
    operations: Vec<SecurityAuditOperation>,
    policy_version: Option<String>,
}

fn audit_transport_peer(peer: &TransportPeer) -> SecurityAuditTransportPeer {
    SecurityAuditTransportPeer {
        remote_address_present: peer.remote_address.is_some(),
        client_certificate_present: peer.client_certificate_present,
    }
}

fn audit_principal(
    principal: Option<&Principal>,
) -> Result<Option<SecurityAuditPrincipal>, SecurityEnforcementError> {
    principal
        .map(|principal| {
            Ok(SecurityAuditPrincipal {
                issuer: bounded_audit_field(&principal.issuer)?,
                subject: bounded_audit_field(&principal.subject)?,
                authentication_provider: bounded_audit_field(&principal.authentication_method)?,
                authentication_method: bounded_audit_field(&principal.authentication_method)?,
            })
        })
        .transpose()
}

fn audit_actor(
    actor: Option<&ActorAssertion>,
) -> Result<Option<SecurityAuditActorAssertion>, SecurityEnforcementError> {
    actor
        .map(|actor| {
            Ok(SecurityAuditActorAssertion {
                actor_id: bounded_audit_field(&actor.actor_id)?,
                authenticated: false,
            })
        })
        .transpose()
}

fn populate_audit_identity(
    audit: &mut SecurityAuditRequest,
    principal: Option<&Principal>,
    actor: Option<&ActorAssertion>,
) -> Result<(), SecurityEnforcementError> {
    audit.authenticated_principal = audit_principal(principal)?;
    audit.asserted_actor = audit_actor(actor)?;
    Ok(())
}

fn audit_operations(
    operations: &[SecurityOperation],
) -> Result<Vec<SecurityAuditOperation>, SecurityEnforcementError> {
    if operations.len() > SECURITY_AUDIT_MAX_OPERATIONS {
        return Err(SecurityEnforcementError::AuditClassificationOverflow);
    }
    operations
        .iter()
        .map(|operation| {
            Ok(SecurityAuditOperation {
                action: operation.action,
                resource_kind: operation.resource.kind,
                workspace: bounded_audit_field(&operation.resource.workspace)?,
                model: operation
                    .resource
                    .model
                    .as_ref()
                    .map(|model| bounded_audit_field(model))
                    .transpose()?,
            })
        })
        .collect()
}

fn bounded_audit_field(value: &str) -> Result<String, SecurityEnforcementError> {
    if value.len() > SECURITY_AUDIT_MAX_FIELD_BYTES {
        return Err(SecurityEnforcementError::AuditClassificationOverflow);
    }
    Ok(value.to_owned())
}

fn audit_reason_from_authorization(reason: AuthorizationReason) -> SecurityAuditReason {
    match reason {
        AuthorizationReason::AnonymousLocalProfile => SecurityAuditReason::AnonymousLocalProfile,
        AuthorizationReason::ExplicitPolicyAllow => SecurityAuditReason::ExplicitPolicyAllow,
        AuthorizationReason::NoMatchingPermission => SecurityAuditReason::NoMatchingPermission,
    }
}

fn transport_peer_from_request<T>(request: &Request<T>) -> TransportPeer {
    let peer_certs = request.peer_certs();
    let client_certificate_leaf_der = peer_certs
        .as_ref()
        .and_then(|certificates| certificates.first())
        .map(|certificate| certificate.as_ref().to_vec());
    TransportPeer {
        remote_address: request.remote_addr().map(|address| address.to_string()),
        client_certificate_present: client_certificate_leaf_der.is_some(),
        client_certificate_leaf_der,
    }
}

fn audit_security_error(
    service: &GrpcWorkspaceService,
    request: &SecurityAuditRequest,
    stage: SecurityAuditStage,
    error: SecurityEnforcementError,
) -> Status {
    let reason = match error {
        SecurityEnforcementError::AnonymousLocalRemotePeer | SecurityEnforcementError::Denied => {
            SecurityAuditReason::NoMatchingPermission
        }
        SecurityEnforcementError::InvalidActorAssertion => {
            SecurityAuditReason::InvalidActorAssertion
        }
        SecurityEnforcementError::AuthenticationFailed => SecurityAuditReason::AuthenticationFailed,
        SecurityEnforcementError::MissingPrincipal => SecurityAuditReason::MissingPrincipal,
        SecurityEnforcementError::PolicyEvaluationFailed => {
            SecurityAuditReason::PolicyEvaluationFailed
        }
        SecurityEnforcementError::AuditClassificationOverflow
        | SecurityEnforcementError::AuditEventTooLarge => {
            SecurityAuditReason::ClassificationOverflow
        }
        SecurityEnforcementError::AuditSinkUnavailable => SecurityAuditReason::SinkUnavailable,
    };
    let decision = match error {
        SecurityEnforcementError::AuthenticationFailed
        | SecurityEnforcementError::MissingPrincipal => SecurityAuditDecision::Deny,
        SecurityEnforcementError::PolicyEvaluationFailed
        | SecurityEnforcementError::AuditSinkUnavailable => SecurityAuditDecision::Error,
        _ => SecurityAuditDecision::Deny,
    };
    if let Err(audit_error) = service.audit_append(
        request,
        service.audit_event(request, stage, decision, reason),
    ) {
        return security_status(audit_error);
    }
    security_status(error)
}

fn audit_status_error(
    service: &GrpcWorkspaceService,
    request: &SecurityAuditRequest,
    stage: SecurityAuditStage,
    decision: SecurityAuditDecision,
    reason: SecurityAuditReason,
    status: Status,
) -> Status {
    if let Err(audit_error) = service.audit_append(
        request,
        service.audit_event(request, stage, decision, reason),
    ) {
        return security_status(audit_error);
    }
    status
}

/// Tells an authenticated caller that a handle from before a restart is unknown, so
/// its client can reopen the workspace, which is authorized as usual. Such a handle
/// has no workspace to authorize against, so workspace-scoped permissions would
/// otherwise deny it even to callers with access.
fn reject_handle_from_another_run(
    service: &GrpcWorkspaceService,
    audit: &SecurityAuditRequest,
    handle: WorkspaceHandle,
) -> Status {
    audit_status_error(
        service,
        audit,
        SecurityAuditStage::Admission,
        SecurityAuditDecision::Error,
        SecurityAuditReason::ScopeRejected,
        workspace_status(WorkspaceServiceError::UnknownWorkspaceHandle { handle }),
    )
}

fn audit_authorization_decision(
    service: &GrpcWorkspaceService,
    request: &SecurityAuditRequest,
    decision: AuthorizationDecision,
) -> Result<(), SecurityEnforcementError> {
    match decision {
        AuthorizationDecision::Allow { reason } => service.audit_append_unsynced(
            request,
            service.audit_event(
                request,
                SecurityAuditStage::Authorization,
                SecurityAuditDecision::Allow,
                audit_reason_from_authorization(reason),
            ),
        ),
        AuthorizationDecision::Deny { reason } => {
            service.audit_append(
                request,
                service.audit_event(
                    request,
                    SecurityAuditStage::Authorization,
                    SecurityAuditDecision::Deny,
                    audit_reason_from_authorization(reason),
                ),
            )?;
            Err(SecurityEnforcementError::Denied)
        }
    }
}

fn audit_admission_allow(
    service: &GrpcWorkspaceService,
    request: &SecurityAuditRequest,
) -> Result<(), SecurityEnforcementError> {
    service.audit_append(
        request,
        service.audit_event(
            request,
            SecurityAuditStage::Admission,
            SecurityAuditDecision::Allow,
            SecurityAuditReason::ExplicitPolicyAllow,
        ),
    )
}

fn audit_runtime_success(service: &GrpcWorkspaceService, request: &SecurityAuditRequest) {
    let mut event = service.audit_event(
        request,
        SecurityAuditStage::Runtime,
        SecurityAuditDecision::Allow,
        SecurityAuditReason::RuntimeSucceeded,
    );
    event.runtime_outcome = SecurityAuditRuntimeOutcome::Succeeded;
    let recorded = service.audit_append_unsynced(request, event);
    service.audit_check_post_effect(request, recorded);
}

fn audit_runtime_failure(
    service: &GrpcWorkspaceService,
    request: &SecurityAuditRequest,
    reason: SecurityAuditReason,
    durability: SecurityAuditDurabilityOutcome,
) {
    let mut event = service.audit_event(
        request,
        SecurityAuditStage::Runtime,
        SecurityAuditDecision::Error,
        reason,
    );
    event.runtime_outcome = SecurityAuditRuntimeOutcome::Failed;
    event.durability_outcome = durability;
    service.audit_append_post_effect(request, event);
}

fn audit_durability(
    service: &GrpcWorkspaceService,
    request: &SecurityAuditRequest,
    durability: SecurityAuditDurabilityOutcome,
) {
    let reason = match durability {
        SecurityAuditDurabilityOutcome::NotApplicable => SecurityAuditReason::NotApplicable,
        SecurityAuditDurabilityOutcome::Committed => SecurityAuditReason::Committed,
        SecurityAuditDurabilityOutcome::NotCommitted => SecurityAuditReason::NotCommitted,
        SecurityAuditDurabilityOutcome::Unknown => SecurityAuditReason::UnknownDurability,
    };
    let mut event = service.audit_event(
        request,
        SecurityAuditStage::Durability,
        SecurityAuditDecision::NotApplicable,
        reason,
    );
    event.durability_outcome = durability;
    let recorded = service.audit_append_unsynced(request, event);
    service.audit_check_post_effect(request, recorded);
}

fn audit_delivery_handoff(service: &GrpcWorkspaceService, request: &SecurityAuditRequest) {
    let mut event = service.audit_event(
        request,
        SecurityAuditStage::Delivery,
        SecurityAuditDecision::NotApplicable,
        SecurityAuditReason::ResponseHandedOff,
    );
    event.delivery_outcome = SecurityAuditDeliveryOutcome::HandedOff;
    service.audit_append_post_effect(request, event);
}

/// Who a format migration run by a service request is recorded as: the
/// authenticated mTLS principal, or else a claimed actor the client asserted, or
/// else no one. Only a certificate-authenticated principal is recorded as
/// verified.
fn migration_operator(
    principal: Option<&Principal>,
    asserted_actor: Option<&ActorAssertion>,
) -> grm_rs::MigrationOperator {
    match (principal, asserted_actor) {
        (Some(principal), _)
            if principal.authentication_method == MTLS_CERTIFICATE_AUTHENTICATION_METHOD =>
        {
            grm_rs::MigrationOperator::mtls_certificate(&principal.issuer, &principal.subject)
        }
        (Some(principal), _) => grm_rs::MigrationOperator::claimed(&principal.subject),
        (None, Some(actor)) => grm_rs::MigrationOperator::claimed(&actor.actor_id),
        (None, None) => grm_rs::MigrationOperator::unauthenticated(),
    }
}

fn workspace_create_durability(request: &WorkspaceCreateRequest) -> SecurityAuditDurabilityOutcome {
    match request.mode {
        WorkspaceCreateMode::InMemory => SecurityAuditDurabilityOutcome::NotApplicable,
        WorkspaceCreateMode::LocalAutocommit => SecurityAuditDurabilityOutcome::Committed,
    }
}

#[tonic::async_trait]
impl proto::grm_service_server::GrmService for GrpcWorkspaceService {
    async fn security_status(
        &self,
        request: Request<proto::SecurityStatusRequest>,
    ) -> Result<Response<proto::SecurityStatusResponse>, Status> {
        let policy = self.security.policy_snapshot();
        self.ensure_mandatory_audit_available()
            .map_err(security_status)?;
        let (_transport_peer, authenticated_principal, _asserted_actor) = self
            .request_security_inputs(&request, &policy)
            .map_err(security_status)?;
        Ok(Response::new(self.security_status_response(
            &policy,
            authenticated_principal,
        )))
    }

    async fn security_audit_status(
        &self,
        request: Request<proto::SecurityAuditStatusRequest>,
    ) -> Result<Response<proto::SecurityAuditStatusResponse>, Status> {
        let policy = self.security.policy_snapshot();
        if self.security.profile == ServiceSecurityProfile::Secured
            && self.audit_degraded.load(Ordering::Acquire)
        {
            if let Ok(SecurityAuditSinkHealth::Healthy) = self.security.audit_sink.try_recover() {
                self.audit_degraded.store(false, Ordering::Release);
            } else {
                let (transport_peer, authenticated_principal, asserted_actor) = self
                    .request_security_inputs(&request, &policy)
                    .map_err(security_status)?;
                let operations = vec![service_security_operation(SecurityAction::AuditInspect)];
                let decision = self
                    .authorize(
                        &policy,
                        transport_peer,
                        authenticated_principal,
                        asserted_actor,
                        "service".into(),
                        operations,
                    )
                    .map_err(security_status)?;
                if let AuthorizationDecision::Deny { .. } = decision {
                    return Err(security_status(SecurityEnforcementError::Denied));
                }
                return Ok(Response::new(self.security_audit_status_response(false)));
            }
        }
        let mut audit = self.start_audit_request(&policy).map_err(security_status)?;
        audit.transport_peer = audit_transport_peer(&transport_peer_from_request(&request));
        self.ensure_mandatory_audit_available()
            .map_err(security_status)?;
        self.audit_append_unsynced(
            &audit,
            self.audit_event(
                &audit,
                SecurityAuditStage::Attempt,
                SecurityAuditDecision::NotApplicable,
                SecurityAuditReason::RequestReceived,
            ),
        )
        .map_err(security_status)?;
        let (transport_peer, authenticated_principal, asserted_actor) = self
            .request_security_inputs(&request, &policy)
            .map_err(|error| {
                audit_security_error(self, &audit, SecurityAuditStage::Authentication, error)
            })?;
        audit.transport_peer = audit_transport_peer(&transport_peer);
        populate_audit_identity(
            &mut audit,
            authenticated_principal.as_ref(),
            asserted_actor.as_ref(),
        )
        .map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Authentication, error)
        })?;
        self.audit_append_unsynced(
            &audit,
            self.audit_event(
                &audit,
                SecurityAuditStage::Authentication,
                SecurityAuditDecision::Allow,
                SecurityAuditReason::ExplicitPolicyAllow,
            ),
        )
        .map_err(security_status)?;
        let operations = vec![service_security_operation(SecurityAction::AuditInspect)];
        audit.workspace = Some("service".into());
        audit.operations = audit_operations(&operations).map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Admission, error)
        })?;
        let decision = self
            .authorize(
                &policy,
                transport_peer,
                authenticated_principal,
                asserted_actor,
                "service".into(),
                operations,
            )
            .map_err(|error| {
                audit_security_error(self, &audit, SecurityAuditStage::Authorization, error)
            })?;
        audit_authorization_decision(self, &audit, decision).map_err(security_status)?;
        audit_admission_allow(self, &audit).map_err(security_status)?;
        let response = self.security_audit_status_response(true);
        audit_delivery_handoff(self, &audit);
        Ok(Response::new(response))
    }

    async fn create_workspace(
        &self,
        request: Request<proto::WorkspaceCreateRequest>,
    ) -> Result<Response<proto::WorkspaceCreateResponse>, Status> {
        let policy = self.security.policy_snapshot();
        let mut audit = self.start_audit_request(&policy).map_err(security_status)?;
        audit.transport_peer = audit_transport_peer(&transport_peer_from_request(&request));
        self.ensure_mandatory_audit_available()
            .map_err(security_status)?;
        self.audit_append_unsynced(
            &audit,
            self.audit_event(
                &audit,
                SecurityAuditStage::Attempt,
                SecurityAuditDecision::NotApplicable,
                SecurityAuditReason::RequestReceived,
            ),
        )
        .map_err(security_status)?;
        let (transport_peer, authenticated_principal, asserted_actor) = self
            .request_security_inputs(&request, &policy)
            .map_err(|error| {
                audit_security_error(self, &audit, SecurityAuditStage::Authentication, error)
            })?;
        audit.transport_peer = audit_transport_peer(&transport_peer);
        populate_audit_identity(
            &mut audit,
            authenticated_principal.as_ref(),
            asserted_actor.as_ref(),
        )
        .map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Authentication, error)
        })?;
        self.audit_append_unsynced(
            &audit,
            self.audit_event(
                &audit,
                SecurityAuditStage::Authentication,
                SecurityAuditDecision::Allow,
                SecurityAuditReason::ExplicitPolicyAllow,
            ),
        )
        .map_err(security_status)?;
        let request: WorkspaceCreateRequest = request.into_inner().try_into().map_err(|error| {
            audit_status_error(
                self,
                &audit,
                SecurityAuditStage::Admission,
                SecurityAuditDecision::Error,
                SecurityAuditReason::MalformedRequest,
                proto_status(error),
            )
        })?;
        let durability = workspace_create_durability(&request);
        let operator =
            migration_operator(authenticated_principal.as_ref(), asserted_actor.as_ref());
        let operations = vec![service_security_operation(SecurityAction::WorkspaceCreate)];
        audit.workspace = Some("service".into());
        audit.operations = audit_operations(&operations).map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Admission, error)
        })?;
        let decision = self
            .authorize(
                &policy,
                transport_peer,
                authenticated_principal,
                asserted_actor,
                "service".into(),
                operations,
            )
            .map_err(|error| {
                audit_security_error(self, &audit, SecurityAuditStage::Authorization, error)
            })?;
        audit_authorization_decision(self, &audit, decision).map_err(security_status)?;
        audit_admission_allow(self, &audit).map_err(security_status)?;
        let response = match self
            .inner
            .lock()
            .await
            .create_workspace_as(request, operator)
        {
            Ok(response) => response,
            Err(error) => {
                let mut event = self.audit_event(
                    &audit,
                    SecurityAuditStage::Runtime,
                    SecurityAuditDecision::Error,
                    SecurityAuditReason::RuntimeFailed,
                );
                event.runtime_outcome = SecurityAuditRuntimeOutcome::Failed;
                event.durability_outcome = SecurityAuditDurabilityOutcome::NotCommitted;
                self.audit_append_post_effect(&audit, event);
                return Err(workspace_status(error));
            }
        };
        audit_runtime_success(self, &audit);
        audit_durability(self, &audit, durability);
        log_workspace_lifecycle(
            response
                .workspace
                .as_ref()
                .map(|workspace| workspace.id.as_str())
                .unwrap_or(response.handle.id.as_str()),
            "workspace.create",
        );
        audit_delivery_handoff(self, &audit);
        Ok(Response::new(response.into()))
    }

    async fn open_workspace(
        &self,
        request: Request<proto::WorkspaceOpenRequest>,
    ) -> Result<Response<proto::WorkspaceOpenResponse>, Status> {
        let policy = self.security.policy_snapshot();
        let mut audit = self.start_audit_request(&policy).map_err(security_status)?;
        audit.transport_peer = audit_transport_peer(&transport_peer_from_request(&request));
        self.ensure_mandatory_audit_available()
            .map_err(security_status)?;
        self.audit_append_unsynced(
            &audit,
            self.audit_event(
                &audit,
                SecurityAuditStage::Attempt,
                SecurityAuditDecision::NotApplicable,
                SecurityAuditReason::RequestReceived,
            ),
        )
        .map_err(security_status)?;
        let (transport_peer, authenticated_principal, asserted_actor) = self
            .request_security_inputs(&request, &policy)
            .map_err(|error| {
                audit_security_error(self, &audit, SecurityAuditStage::Authentication, error)
            })?;
        audit.transport_peer = audit_transport_peer(&transport_peer);
        populate_audit_identity(
            &mut audit,
            authenticated_principal.as_ref(),
            asserted_actor.as_ref(),
        )
        .map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Authentication, error)
        })?;
        self.audit_append_unsynced(
            &audit,
            self.audit_event(
                &audit,
                SecurityAuditStage::Authentication,
                SecurityAuditDecision::Allow,
                SecurityAuditReason::ExplicitPolicyAllow,
            ),
        )
        .map_err(security_status)?;
        let request: WorkspaceOpenRequest = request.into_inner().try_into().map_err(|error| {
            audit_status_error(
                self,
                &audit,
                SecurityAuditStage::Admission,
                SecurityAuditDecision::Error,
                SecurityAuditReason::MalformedRequest,
                proto_status(error),
            )
        })?;
        let workspace = request
            .workspace
            .as_ref()
            .map(|workspace| workspace.id.clone())
            .or_else(|| {
                request
                    .snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.id.clone())
            })
            .unwrap_or_else(|| "unknown-workspace".into());
        let operations = vec![workspace_security_operation(
            SecurityAction::WorkspaceOpen,
            &workspace,
        )];
        audit.workspace = Some(bounded_audit_field(&workspace).map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Admission, error)
        })?);
        audit.operations = audit_operations(&operations).map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Admission, error)
        })?;
        let decision = self
            .authorize(
                &policy,
                transport_peer,
                authenticated_principal,
                asserted_actor,
                workspace.clone(),
                operations,
            )
            .map_err(|error| {
                audit_security_error(self, &audit, SecurityAuditStage::Authorization, error)
            })?;
        audit_authorization_decision(self, &audit, decision).map_err(security_status)?;
        audit_admission_allow(self, &audit).map_err(security_status)?;
        let response = match self.inner.lock().await.open_workspace(request) {
            Ok(response) => response,
            Err(error) => {
                audit_runtime_failure(
                    self,
                    &audit,
                    SecurityAuditReason::RuntimeFailed,
                    SecurityAuditDurabilityOutcome::NotCommitted,
                );
                return Err(workspace_status(error));
            }
        };
        audit_runtime_success(self, &audit);
        audit_durability(self, &audit, SecurityAuditDurabilityOutcome::NotApplicable);
        log_workspace_lifecycle(
            response
                .workspace
                .as_ref()
                .map(|workspace| workspace.id.as_str())
                .unwrap_or(response.handle.id.as_str()),
            "workspace.open",
        );
        audit_delivery_handoff(self, &audit);
        Ok(Response::new(response.into()))
    }

    async fn execute_workspace(
        &self,
        request: Request<proto::WorkspaceRuntimeRequest>,
    ) -> Result<Response<proto::WorkspaceRuntimeResponse>, Status> {
        let policy = self.security.policy_snapshot();
        let mut audit = self.start_audit_request(&policy).map_err(security_status)?;
        audit.transport_peer = audit_transport_peer(&transport_peer_from_request(&request));
        self.ensure_mandatory_audit_available()
            .map_err(security_status)?;
        self.audit_append_unsynced(
            &audit,
            self.audit_event(
                &audit,
                SecurityAuditStage::Attempt,
                SecurityAuditDecision::NotApplicable,
                SecurityAuditReason::RequestReceived,
            ),
        )
        .map_err(security_status)?;
        let (transport_peer, authenticated_principal, asserted_actor) = self
            .request_security_inputs(&request, &policy)
            .map_err(|error| {
                audit_security_error(self, &audit, SecurityAuditStage::Authentication, error)
            })?;
        audit.transport_peer = audit_transport_peer(&transport_peer);
        populate_audit_identity(
            &mut audit,
            authenticated_principal.as_ref(),
            asserted_actor.as_ref(),
        )
        .map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Authentication, error)
        })?;
        self.audit_append_unsynced(
            &audit,
            self.audit_event(
                &audit,
                SecurityAuditStage::Authentication,
                SecurityAuditDecision::Allow,
                SecurityAuditReason::ExplicitPolicyAllow,
            ),
        )
        .map_err(security_status)?;
        let request: WorkspaceRuntimeRequest =
            request.into_inner().try_into().map_err(|error| {
                audit_status_error(
                    self,
                    &audit,
                    SecurityAuditStage::Admission,
                    SecurityAuditDecision::Error,
                    SecurityAuditReason::MalformedRequest,
                    proto_status(error),
                )
            })?;
        let mut service = self.inner.lock().await;
        let workspace = service.workspace_log_name(&request.handle);
        if self.security.profile == ServiceSecurityProfile::Secured {
            validate_secured_operation_scope(&request.request).map_err(|_| {
                audit_status_error(
                    self,
                    &audit,
                    SecurityAuditStage::Admission,
                    SecurityAuditDecision::Deny,
                    SecurityAuditReason::ScopeRejected,
                    Status::invalid_argument("secured traversal requires edge_model"),
                )
            })?;
        }
        let operations = security_operations(&request.request, &workspace);
        audit.workspace = Some(bounded_audit_field(&workspace).map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Admission, error)
        })?);
        audit.operations = audit_operations(&operations).map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Admission, error)
        })?;
        if service.is_handle_from_another_run(&request.handle) {
            return Err(reject_handle_from_another_run(self, &audit, request.handle));
        }
        let decision = self
            .authorize(
                &policy,
                transport_peer,
                authenticated_principal,
                asserted_actor,
                workspace.clone(),
                operations,
            )
            .map_err(|error| {
                audit_security_error(self, &audit, SecurityAuditStage::Authorization, error)
            })?;
        audit_authorization_decision(self, &audit, decision).map_err(security_status)?;
        service
            .workspace(&request.handle)
            .map_err(workspace_status)?;
        enforce_security_limits(&request.request, self.security.max_batch_operations).map_err(
            |_| {
                audit_status_error(
                    self,
                    &audit,
                    SecurityAuditStage::Admission,
                    SecurityAuditDecision::Deny,
                    SecurityAuditReason::LimitExceeded,
                    Status::resource_exhausted("batch operation limit exceeded"),
                )
            },
        )?;
        audit_admission_allow(self, &audit).map_err(security_status)?;
        service.set_max_select_paths(self.security.max_select_paths);
        let response = match service.execute_runtime(request).await {
            Ok(response) => response,
            Err(error) => {
                let durability = match &error {
                    WorkspaceServiceError::WorkspaceSaveFailed(_) => {
                        SecurityAuditDurabilityOutcome::Unknown
                    }
                    _ => SecurityAuditDurabilityOutcome::NotCommitted,
                };
                if let WorkspaceServiceError::WorkspaceSaveFailed(detail)
                | WorkspaceServiceError::WorkspaceReloadFailed(detail) = &error
                {
                    eprintln!("workspace '{workspace}': {detail}");
                }
                // A request refused for the work it would take is recorded
                // as that, not as a failure of the runtime.
                let reason = match &error {
                    WorkspaceServiceError::Runtime(grm_rs::GrmError::LimitExceeded(_)) => {
                        SecurityAuditReason::LimitExceeded
                    }
                    _ => SecurityAuditReason::RuntimeFailed,
                };
                audit_runtime_failure(self, &audit, reason, durability);
                return Err(workspace_status(error));
            }
        };
        let outcome = if response.replayed {
            format!(
                "workspace_operation replayed workspace={workspace}: \
                 idempotency key already used, nothing written"
            )
        } else {
            WorkspaceOperationSummary::from_response(&response.response).render(&workspace)
        };
        let durability = if response.durable_operations.is_empty() || response.replayed {
            SecurityAuditDurabilityOutcome::NotApplicable
        } else {
            SecurityAuditDurabilityOutcome::Committed
        };
        drop(service);
        let response = response.try_into().map_err(proto_status)?;
        audit_runtime_success(self, &audit);
        audit_durability(self, &audit, durability);
        println!("{outcome}");
        audit_delivery_handoff(self, &audit);
        Ok(Response::new(response))
    }

    async fn close_workspace(
        &self,
        request: Request<proto::WorkspaceCloseRequest>,
    ) -> Result<Response<proto::WorkspaceCloseResponse>, Status> {
        let policy = self.security.policy_snapshot();
        let mut audit = self.start_audit_request(&policy).map_err(security_status)?;
        audit.transport_peer = audit_transport_peer(&transport_peer_from_request(&request));
        self.ensure_mandatory_audit_available()
            .map_err(security_status)?;
        self.audit_append_unsynced(
            &audit,
            self.audit_event(
                &audit,
                SecurityAuditStage::Attempt,
                SecurityAuditDecision::NotApplicable,
                SecurityAuditReason::RequestReceived,
            ),
        )
        .map_err(security_status)?;
        let (transport_peer, authenticated_principal, asserted_actor) = self
            .request_security_inputs(&request, &policy)
            .map_err(|error| {
                audit_security_error(self, &audit, SecurityAuditStage::Authentication, error)
            })?;
        audit.transport_peer = audit_transport_peer(&transport_peer);
        populate_audit_identity(
            &mut audit,
            authenticated_principal.as_ref(),
            asserted_actor.as_ref(),
        )
        .map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Authentication, error)
        })?;
        self.audit_append_unsynced(
            &audit,
            self.audit_event(
                &audit,
                SecurityAuditStage::Authentication,
                SecurityAuditDecision::Allow,
                SecurityAuditReason::ExplicitPolicyAllow,
            ),
        )
        .map_err(security_status)?;
        let request: WorkspaceCloseRequest = request.into_inner().try_into().map_err(|error| {
            audit_status_error(
                self,
                &audit,
                SecurityAuditStage::Admission,
                SecurityAuditDecision::Error,
                SecurityAuditReason::MalformedRequest,
                proto_status(error),
            )
        })?;
        let mut service = self.inner.lock().await;
        let workspace = service.workspace_log_name(&request.handle);
        let operations = vec![workspace_security_operation(
            SecurityAction::WorkspaceClose,
            &workspace,
        )];
        audit.workspace = Some(bounded_audit_field(&workspace).map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Admission, error)
        })?);
        audit.operations = audit_operations(&operations).map_err(|error| {
            audit_security_error(self, &audit, SecurityAuditStage::Admission, error)
        })?;
        if service.is_handle_from_another_run(&request.handle) {
            return Err(reject_handle_from_another_run(self, &audit, request.handle));
        }
        let decision = self
            .authorize(
                &policy,
                transport_peer,
                authenticated_principal,
                asserted_actor,
                workspace.clone(),
                operations,
            )
            .map_err(|error| {
                audit_security_error(self, &audit, SecurityAuditStage::Authorization, error)
            })?;
        audit_authorization_decision(self, &audit, decision).map_err(security_status)?;
        service
            .workspace(&request.handle)
            .map_err(workspace_status)?;
        audit_admission_allow(self, &audit).map_err(security_status)?;
        let response = match service.close_workspace(request) {
            Ok(response) => response,
            Err(error) => {
                audit_runtime_failure(
                    self,
                    &audit,
                    SecurityAuditReason::RuntimeFailed,
                    SecurityAuditDurabilityOutcome::NotCommitted,
                );
                return Err(workspace_status(error));
            }
        };
        drop(service);
        audit_runtime_success(self, &audit);
        audit_durability(self, &audit, SecurityAuditDurabilityOutcome::NotApplicable);
        log_workspace_lifecycle(&workspace, "workspace.close");
        audit_delivery_handoff(self, &audit);
        Ok(Response::new(response.into()))
    }

    async fn define_node(
        &self,
        _request: Request<proto::DefineNodeRequest>,
    ) -> Result<Response<proto::DefineNodeResponse>, Status> {
        Err(unsupported_rpc("DefineNode"))
    }

    async fn define_edge(
        &self,
        _request: Request<proto::DefineEdgeRequest>,
    ) -> Result<Response<proto::DefineEdgeResponse>, Status> {
        Err(unsupported_rpc("DefineEdge"))
    }

    async fn schema_list(
        &self,
        _request: Request<proto::SchemaListRequest>,
    ) -> Result<Response<proto::SchemaListResponse>, Status> {
        Err(unsupported_rpc("SchemaList"))
    }

    async fn create_node(
        &self,
        _request: Request<proto::NodeCreateRequest>,
    ) -> Result<Response<proto::NodeCreateResponse>, Status> {
        Err(unsupported_rpc("CreateNode"))
    }

    async fn update_node(
        &self,
        _request: Request<proto::NodeUpdateRequest>,
    ) -> Result<Response<proto::NodeUpdateResponse>, Status> {
        Err(unsupported_rpc("UpdateNode"))
    }

    async fn delete_node(
        &self,
        _request: Request<proto::NodeDeleteRequest>,
    ) -> Result<Response<proto::NodeDeleteResponse>, Status> {
        Err(unsupported_rpc("DeleteNode"))
    }

    async fn find_nodes(
        &self,
        _request: Request<proto::NodeFindRequest>,
    ) -> Result<Response<proto::NodeFindResponse>, Status> {
        Err(unsupported_rpc("FindNodes"))
    }

    async fn create_edge(
        &self,
        _request: Request<proto::EdgeCreateRequest>,
    ) -> Result<Response<proto::EdgeCreateResponse>, Status> {
        Err(unsupported_rpc("CreateEdge"))
    }

    async fn update_edge(
        &self,
        _request: Request<proto::EdgeUpdateRequest>,
    ) -> Result<Response<proto::EdgeUpdateResponse>, Status> {
        Err(unsupported_rpc("UpdateEdge"))
    }

    async fn delete_edge(
        &self,
        _request: Request<proto::EdgeDeleteRequest>,
    ) -> Result<Response<proto::EdgeDeleteResponse>, Status> {
        Err(unsupported_rpc("DeleteEdge"))
    }

    async fn find_edges(
        &self,
        _request: Request<proto::EdgeFindRequest>,
    ) -> Result<Response<proto::EdgeFindResponse>, Status> {
        Err(unsupported_rpc("FindEdges"))
    }

    async fn query(
        &self,
        _request: Request<proto::QueryRequest>,
    ) -> Result<Response<proto::QueryResponse>, Status> {
        Err(unsupported_rpc("Query"))
    }

    async fn explain(
        &self,
        _request: Request<proto::ExplainRequest>,
    ) -> Result<Response<proto::ExplainResponse>, Status> {
        Err(unsupported_rpc("Explain"))
    }

    async fn profile(
        &self,
        _request: Request<proto::ProfileRequest>,
    ) -> Result<Response<proto::ProfileResponse>, Status> {
        Err(unsupported_rpc("Profile"))
    }

    async fn apply_batch(
        &self,
        _request: Request<proto::BatchRequest>,
    ) -> Result<Response<proto::BatchResponse>, Status> {
        Err(unsupported_rpc("ApplyBatch"))
    }

    async fn save(
        &self,
        _request: Request<proto::SaveRequest>,
    ) -> Result<Response<proto::SaveResponse>, Status> {
        Err(unsupported_rpc("Save"))
    }

    async fn load(
        &self,
        _request: Request<proto::LoadRequest>,
    ) -> Result<Response<proto::LoadResponse>, Status> {
        Err(unsupported_rpc("Load"))
    }

    async fn export(
        &self,
        _request: Request<proto::ExportRequest>,
    ) -> Result<Response<proto::ExportResponse>, Status> {
        Err(unsupported_rpc("Export"))
    }

    async fn import(
        &self,
        _request: Request<proto::ImportRequest>,
    ) -> Result<Response<proto::ImportResponse>, Status> {
        Err(unsupported_rpc("Import"))
    }

    async fn index_list(
        &self,
        _request: Request<proto::IndexListRequest>,
    ) -> Result<Response<proto::IndexListResponse>, Status> {
        Err(unsupported_rpc("IndexList"))
    }

    async fn summary(
        &self,
        _request: Request<proto::SummaryRequest>,
    ) -> Result<Response<proto::SummaryResponse>, Status> {
        Err(unsupported_rpc("Summary"))
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct WorkspaceOperationSummary {
    operation: &'static str,
    models_defined: usize,
    models_read: usize,
    links_defined: usize,
    links_read: usize,
    nodes_created: usize,
    nodes_read: usize,
    nodes_updated: usize,
    nodes_deleted: usize,
    edges_created: usize,
    edges_read: usize,
    edges_updated: usize,
    edges_deleted: usize,
    rows_read: usize,
}

impl WorkspaceOperationSummary {
    fn from_response(response: &grm_rs::RuntimeResponse) -> Self {
        match response {
            grm_rs::RuntimeResponse::Schema(grm_rs::SchemaResponse::DefineNode(_)) => Self {
                operation: "schema.define",
                models_defined: 1,
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Schema(grm_rs::SchemaResponse::DefineEdge(_)) => Self {
                operation: "schema.define",
                links_defined: 1,
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Schema(grm_rs::SchemaResponse::List(schema)) => Self {
                operation: "schema.list",
                models_read: schema.node_models.len(),
                links_read: schema.edge_models.len(),
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Node(grm_rs::NodeResponse::Create(_)) => Self {
                operation: "node.create",
                nodes_created: 1,
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Node(grm_rs::NodeResponse::Update(_)) => Self {
                operation: "node.update",
                nodes_updated: 1,
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Node(grm_rs::NodeResponse::Delete(_)) => Self {
                operation: "node.delete",
                nodes_deleted: 1,
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Node(grm_rs::NodeResponse::Find(found)) => Self {
                operation: "node.find",
                nodes_read: found.nodes.len(),
                edges_read: found.edges.len(),
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Edge(grm_rs::EdgeResponse::Create(_)) => Self {
                operation: "edge.create",
                edges_created: 1,
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Edge(grm_rs::EdgeResponse::Update(_)) => Self {
                operation: "edge.update",
                edges_updated: 1,
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Edge(grm_rs::EdgeResponse::Delete(_)) => Self {
                operation: "edge.delete",
                edges_deleted: 1,
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Edge(grm_rs::EdgeResponse::Find(found)) => Self {
                operation: "edge.find",
                edges_read: found.edges.len(),
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Explain(_) => Self {
                operation: "explain",
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Profile(_) => Self {
                operation: "profile",
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Batch(batch) => Self {
                operation: "batch",
                models_defined: batch_operation_count(&batch.value, "schema_define_node"),
                links_defined: batch_operation_count(&batch.value, "schema_define_edge"),
                nodes_created: batch_operation_count(&batch.value, "node_create"),
                nodes_updated: batch_operation_count(&batch.value, "node_update"),
                nodes_deleted: batch_operation_count(&batch.value, "node_delete"),
                edges_created: batch_operation_count(&batch.value, "edge_create"),
                edges_updated: batch_operation_count(&batch.value, "edge_update"),
                edges_deleted: batch_operation_count(&batch.value, "edge_delete"),
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Summary(summary) => Self {
                operation: "summary",
                models_read: summary.node_model_count as usize,
                links_read: summary.edge_model_count as usize,
                nodes_read: summary.node_count as usize,
                edges_read: summary.edge_count as usize,
                ..Self::default()
            },
            grm_rs::RuntimeResponse::Select(selected) => Self {
                operation: "select",
                rows_read: selected.rows.len(),
                ..Self::default()
            },
        }
    }

    fn render(&self, workspace: &str) -> String {
        let mut log = format!(
            "workspace_operation completed workspace={workspace} operation={}",
            self.operation
        );
        for (name, count) in [
            ("models_defined", self.models_defined),
            ("models_read", self.models_read),
            ("links_defined", self.links_defined),
            ("links_read", self.links_read),
            ("nodes_created", self.nodes_created),
            ("nodes_read", self.nodes_read),
            ("nodes_updated", self.nodes_updated),
            ("nodes_deleted", self.nodes_deleted),
            ("edges_created", self.edges_created),
            ("edges_read", self.edges_read),
            ("edges_updated", self.edges_updated),
            ("edges_deleted", self.edges_deleted),
            ("rows_read", self.rows_read),
        ] {
            if count > 0 {
                write!(log, " {name}={count}").expect("writing to a string cannot fail");
            }
        }
        log
    }
}

fn batch_operation_count(value: &Value, operation: &str) -> usize {
    let Some(counts) = value.get("counts").and_then(Value::as_object) else {
        return 0;
    };
    counts
        .get(operation)
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|models| models.values())
        .filter_map(Value::as_u64)
        .map(|count| count as usize)
        .sum()
}

fn log_workspace_lifecycle(workspace: &str, operation: &'static str) {
    println!(
        "{}",
        WorkspaceOperationSummary {
            operation,
            ..WorkspaceOperationSummary::default()
        }
        .render(workspace)
    );
}

fn security_profile_code(profile: ServiceSecurityProfile) -> i32 {
    match profile {
        ServiceSecurityProfile::AnonymousLocal => proto::SecurityProfile::AnonymousLocal as i32,
        ServiceSecurityProfile::DockerLocalInsecure => {
            proto::SecurityProfile::DockerLocalInsecure as i32
        }
        ServiceSecurityProfile::Secured => proto::SecurityProfile::Secured as i32,
    }
}

fn security_identity_status_code(
    profile: ServiceSecurityProfile,
    principal: Option<&Principal>,
) -> i32 {
    match (profile, principal) {
        (_, Some(_)) => proto::SecurityIdentityStatus::AuthenticatedPrincipal as i32,
        (ServiceSecurityProfile::AnonymousLocal, None) => {
            proto::SecurityIdentityStatus::AnonymousLocal as i32
        }
        (ServiceSecurityProfile::DockerLocalInsecure, None) => {
            proto::SecurityIdentityStatus::DockerLocalInsecure as i32
        }
        (ServiceSecurityProfile::Secured, None) => {
            proto::SecurityIdentityStatus::Unspecified as i32
        }
    }
}

fn security_audit_mode_code(mode: SecurityAuditMode) -> i32 {
    match mode {
        SecurityAuditMode::BestEffort => proto::SecurityAuditMode::BestEffort as i32,
        SecurityAuditMode::Mandatory => proto::SecurityAuditMode::Mandatory as i32,
    }
}

fn security_audit_sink_health_code(health: SecurityAuditSinkHealth) -> i32 {
    match health {
        SecurityAuditSinkHealth::Healthy => proto::SecurityAuditSinkHealth::Healthy as i32,
        SecurityAuditSinkHealth::Degraded => proto::SecurityAuditSinkHealth::Degraded as i32,
    }
}

fn security_audit_stage_code(stage: SecurityAuditStage) -> i32 {
    match stage {
        SecurityAuditStage::Attempt => proto::SecurityAuditStage::Attempt as i32,
        SecurityAuditStage::Authentication => proto::SecurityAuditStage::Authentication as i32,
        SecurityAuditStage::Authorization => proto::SecurityAuditStage::Authorization as i32,
        SecurityAuditStage::Admission => proto::SecurityAuditStage::Admission as i32,
        SecurityAuditStage::Runtime => proto::SecurityAuditStage::Runtime as i32,
        SecurityAuditStage::Durability => proto::SecurityAuditStage::Durability as i32,
        SecurityAuditStage::Delivery => proto::SecurityAuditStage::Delivery as i32,
        SecurityAuditStage::PolicyReload => proto::SecurityAuditStage::PolicyReload as i32,
    }
}

fn security_audit_decision_code(decision: SecurityAuditDecision) -> i32 {
    match decision {
        SecurityAuditDecision::NotApplicable => proto::SecurityAuditDecision::NotApplicable as i32,
        SecurityAuditDecision::Allow => proto::SecurityAuditDecision::Allow as i32,
        SecurityAuditDecision::Deny => proto::SecurityAuditDecision::Deny as i32,
        SecurityAuditDecision::Error => proto::SecurityAuditDecision::Error as i32,
    }
}

fn security_audit_runtime_outcome_code(outcome: SecurityAuditRuntimeOutcome) -> i32 {
    match outcome {
        SecurityAuditRuntimeOutcome::NotReached => {
            proto::SecurityAuditRuntimeOutcome::NotReached as i32
        }
        SecurityAuditRuntimeOutcome::Succeeded => {
            proto::SecurityAuditRuntimeOutcome::Succeeded as i32
        }
        SecurityAuditRuntimeOutcome::Failed => proto::SecurityAuditRuntimeOutcome::Failed as i32,
    }
}

fn security_audit_durability_outcome_code(outcome: SecurityAuditDurabilityOutcome) -> i32 {
    match outcome {
        SecurityAuditDurabilityOutcome::NotApplicable => {
            proto::SecurityAuditDurabilityOutcome::NotApplicable as i32
        }
        SecurityAuditDurabilityOutcome::Committed => {
            proto::SecurityAuditDurabilityOutcome::Committed as i32
        }
        SecurityAuditDurabilityOutcome::NotCommitted => {
            proto::SecurityAuditDurabilityOutcome::NotCommitted as i32
        }
        SecurityAuditDurabilityOutcome::Unknown => {
            proto::SecurityAuditDurabilityOutcome::Unknown as i32
        }
    }
}

fn security_audit_delivery_outcome_code(outcome: SecurityAuditDeliveryOutcome) -> i32 {
    match outcome {
        SecurityAuditDeliveryOutcome::NotReached => {
            proto::SecurityAuditDeliveryOutcome::NotReached as i32
        }
        SecurityAuditDeliveryOutcome::HandedOff => {
            proto::SecurityAuditDeliveryOutcome::HandedOff as i32
        }
        SecurityAuditDeliveryOutcome::Unknown => {
            proto::SecurityAuditDeliveryOutcome::Unknown as i32
        }
    }
}

fn security_audit_event_summary(event: &SecurityAuditEvent) -> proto::SecurityAuditEventSummary {
    proto::SecurityAuditEventSummary {
        timestamp: system_time_rfc3339ish(event.timestamp),
        request_id: event.request_id,
        service_sequence: event.service_sequence,
        stage: security_audit_stage_code(event.stage),
        decision: security_audit_decision_code(event.decision),
        reason_code: security_audit_reason_label(event.reason).into(),
        principal: event.authenticated_principal.as_ref().map(|principal| {
            proto::SecurityAuditPrincipal {
                issuer: bounded_security_status_field(&principal.issuer),
                subject: bounded_security_status_field(&principal.subject),
                authentication_method: bounded_security_status_field(
                    &principal.authentication_method,
                ),
            }
        }),
        policy_version: event
            .policy_version
            .as_deref()
            .map(bounded_security_status_field)
            .unwrap_or_default(),
        operation_family: audit_operation_family(&event.operations),
        workspace: event
            .workspace
            .as_deref()
            .map(bounded_security_status_field)
            .unwrap_or_default(),
        runtime_outcome: security_audit_runtime_outcome_code(event.runtime_outcome),
        durability_outcome: security_audit_durability_outcome_code(event.durability_outcome),
        delivery_outcome: security_audit_delivery_outcome_code(event.delivery_outcome),
    }
}

fn system_time_rfc3339ish(time: SystemTime) -> String {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => format!("{}.{:03}Z", duration.as_secs(), duration.subsec_millis()),
        Err(_) => "before_unix_epoch".into(),
    }
}

fn audit_operation_family(operations: &[SecurityAuditOperation]) -> String {
    operations
        .first()
        .map(|operation| security_action_label(operation.action).to_owned())
        .unwrap_or_default()
}

fn security_action_label(action: SecurityAction) -> &'static str {
    match action {
        SecurityAction::WorkspaceCreate => "workspace.create",
        SecurityAction::WorkspaceOpen => "workspace.open",
        SecurityAction::WorkspaceClose => "workspace.close",
        SecurityAction::WorkspaceInspect => "workspace.inspect",
        SecurityAction::WorkspaceSave => "workspace.save",
        SecurityAction::WorkspaceLoad => "workspace.load",
        SecurityAction::WorkspaceExport => "workspace.export",
        SecurityAction::WorkspaceImport => "workspace.import",
        SecurityAction::SchemaDefine => "schema.define",
        SecurityAction::SchemaInspect => "schema.inspect",
        SecurityAction::NodeCreate => "node.create",
        SecurityAction::NodeRead => "node.read",
        SecurityAction::NodeUpdate => "node.update",
        SecurityAction::NodeDelete => "node.delete",
        SecurityAction::EdgeCreate => "edge.create",
        SecurityAction::EdgeRead => "edge.read",
        SecurityAction::EdgeUpdate => "edge.update",
        SecurityAction::EdgeDelete => "edge.delete",
        SecurityAction::Query => "query",
        SecurityAction::Traverse => "traverse",
        SecurityAction::Explain => "explain",
        SecurityAction::Profile => "profile",
        SecurityAction::BatchApply => "batch.apply",
        SecurityAction::IndexInspect => "index.inspect",
        SecurityAction::AuditInspect => "audit.inspect",
    }
}

fn security_audit_reason_label(reason: SecurityAuditReason) -> &'static str {
    match reason {
        SecurityAuditReason::RequestReceived => "request_received",
        SecurityAuditReason::AnonymousLocalProfile => "anonymous_local_profile",
        SecurityAuditReason::ExplicitPolicyAllow => "explicit_policy_allow",
        SecurityAuditReason::NoMatchingPermission => "no_matching_permission",
        SecurityAuditReason::InvalidActorAssertion => "invalid_actor_assertion",
        SecurityAuditReason::AuthenticationFailed => "authentication_failed",
        SecurityAuditReason::MissingPrincipal => "missing_principal",
        SecurityAuditReason::PolicyEvaluationFailed => "policy_evaluation_failed",
        SecurityAuditReason::MalformedRequest => "malformed_request",
        SecurityAuditReason::ScopeRejected => "scope_rejected",
        SecurityAuditReason::LimitExceeded => "limit_exceeded",
        SecurityAuditReason::ClassificationOverflow => "classification_overflow",
        SecurityAuditReason::RuntimeSucceeded => "runtime_succeeded",
        SecurityAuditReason::RuntimeFailed => "runtime_failed",
        SecurityAuditReason::Committed => "committed",
        SecurityAuditReason::NotCommitted => "not_committed",
        SecurityAuditReason::UnknownDurability => "unknown_durability",
        SecurityAuditReason::NotApplicable => "not_applicable",
        SecurityAuditReason::ResponseHandedOff => "response_handed_off",
        SecurityAuditReason::UnknownDelivery => "unknown_delivery",
        SecurityAuditReason::SinkUnavailable => "sink_unavailable",
        SecurityAuditReason::PolicyReloaded => "policy_reloaded",
        SecurityAuditReason::PolicyReloadRejected => "policy_reload_rejected",
    }
}

fn security_status_principal(principal: &Principal) -> proto::SecurityPrincipal {
    proto::SecurityPrincipal {
        issuer: bounded_security_status_field(&principal.issuer),
        subject: bounded_security_status_field(&principal.subject),
    }
}

fn bounded_security_status_field(value: &str) -> String {
    if value.len() <= SECURITY_STATUS_MAX_FIELD_BYTES {
        value.to_owned()
    } else {
        "<redacted:too-long>".into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SecurityEnforcementError {
    AnonymousLocalRemotePeer,
    InvalidActorAssertion,
    AuthenticationFailed,
    MissingPrincipal,
    PolicyEvaluationFailed,
    Denied,
    AuditClassificationOverflow,
    AuditEventTooLarge,
    AuditSinkUnavailable,
}

fn security_status(error: SecurityEnforcementError) -> Status {
    match error {
        SecurityEnforcementError::AnonymousLocalRemotePeer => {
            Status::permission_denied("anonymous local profile requires a loopback peer")
        }
        SecurityEnforcementError::InvalidActorAssertion => {
            Status::invalid_argument("actor assertion metadata is not valid ASCII")
        }
        SecurityEnforcementError::AuthenticationFailed => {
            Status::unauthenticated("application authentication failed")
        }
        SecurityEnforcementError::MissingPrincipal => {
            Status::unauthenticated("authenticated application principal required")
        }
        SecurityEnforcementError::PolicyEvaluationFailed => {
            Status::unavailable("authorization policy evaluation failed")
        }
        SecurityEnforcementError::Denied => Status::permission_denied("authorization denied"),
        SecurityEnforcementError::AuditClassificationOverflow => Status::invalid_argument(
            "request is too large for the security audit record: classification exceeds bounded limits",
        ),
        SecurityEnforcementError::AuditEventTooLarge => Status::resource_exhausted(
            "request is too large for the security audit record: event exceeds byte limit",
        ),
        SecurityEnforcementError::AuditSinkUnavailable => {
            Status::unavailable("authoritative security audit sink unavailable")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActorAssertionError {
    InvalidAscii,
}

fn actor_assertion(metadata: &MetadataMap) -> Result<Option<ActorAssertion>, ActorAssertionError> {
    metadata
        .get(GRM_ACTOR_ID_METADATA)
        .map(|value| {
            value
                .to_str()
                .map(|actor_id| ActorAssertion {
                    actor_id: actor_id.to_owned(),
                })
                .map_err(|_| ActorAssertionError::InvalidAscii)
        })
        .transpose()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SecurityLimitError {
    BatchOperationCount,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SecurityScopeError {
    ImplicitTraversalEdge,
}

fn validate_secured_operation_scope(request: &ServiceRequest) -> Result<(), SecurityScopeError> {
    let traversals = match request {
        ServiceRequest::FindNodes(request) => Some(request.traversals.as_slice()),
        ServiceRequest::Query(request) => query_traversals(&request.query),
        ServiceRequest::Explain(request) => query_traversals(&request.query.query),
        ServiceRequest::Profile(request) => query_traversals(&request.query.query),
        _ => None,
    };
    // A select's steps are held to the rule a find's are.
    let select_steps = match request {
        ServiceRequest::Select(request) => request.steps.as_slice(),
        _ => &[],
    };
    if traversals.is_some_and(|steps| steps.iter().any(|step| step.edge_model.is_none()))
        || select_steps.iter().any(|step| step.edge_model.is_none())
    {
        return Err(SecurityScopeError::ImplicitTraversalEdge);
    }
    Ok(())
}

fn query_traversals(query: &Query) -> Option<&[TraversalStep]> {
    match query {
        Query::NodeFind(request) => Some(&request.traversals),
        Query::Traversal(request) => Some(&request.root.traversals),
        Query::EdgeFind(_) => None,
    }
}

fn enforce_security_limits(
    request: &ServiceRequest,
    max_batch_operations: usize,
) -> Result<(), SecurityLimitError> {
    if let ServiceRequest::ApplyBatch(batch) = request
        && batch.ops.len() > max_batch_operations
    {
        return Err(SecurityLimitError::BatchOperationCount);
    }
    Ok(())
}

fn security_operations(request: &ServiceRequest, workspace: &str) -> Vec<SecurityOperation> {
    let operation = |action, kind, model: Option<&str>| SecurityOperation {
        action,
        resource: SecurityResource {
            workspace: workspace.to_owned(),
            kind,
            model: model.map(str::to_owned),
        },
    };

    match request {
        ServiceRequest::DefineNode(request) => vec![operation(
            SecurityAction::SchemaDefine,
            SecurityResourceKind::NodeModel,
            Some(&request.name),
        )],
        ServiceRequest::DefineEdge(request) => vec![operation(
            SecurityAction::SchemaDefine,
            SecurityResourceKind::EdgeModel,
            Some(&request.name),
        )],
        ServiceRequest::SchemaList(_) => vec![operation(
            SecurityAction::SchemaInspect,
            SecurityResourceKind::Workspace,
            None,
        )],
        ServiceRequest::CreateNode(request) => vec![operation(
            SecurityAction::NodeCreate,
            SecurityResourceKind::NodeModel,
            Some(&request.model),
        )],
        ServiceRequest::UpdateNode(request) => vec![operation(
            SecurityAction::NodeUpdate,
            SecurityResourceKind::NodeModel,
            Some(&request.model),
        )],
        ServiceRequest::DeleteNode(request) => vec![operation(
            SecurityAction::NodeDelete,
            SecurityResourceKind::NodeModel,
            Some(&request.model),
        )],
        ServiceRequest::FindNodes(request) => {
            node_find_security_operations(&request.model, &request.traversals, workspace, false)
        }
        ServiceRequest::CreateEdge(request) => vec![operation(
            SecurityAction::EdgeCreate,
            SecurityResourceKind::EdgeModel,
            Some(&request.model),
        )],
        ServiceRequest::UpdateEdge(request) => vec![operation(
            SecurityAction::EdgeUpdate,
            SecurityResourceKind::EdgeModel,
            Some(&request.model),
        )],
        ServiceRequest::DeleteEdge(request) => vec![operation(
            SecurityAction::EdgeDelete,
            SecurityResourceKind::EdgeModel,
            Some(&request.model),
        )],
        ServiceRequest::FindEdges(request) => vec![operation(
            SecurityAction::EdgeRead,
            SecurityResourceKind::EdgeModel,
            Some(&request.model),
        )],
        ServiceRequest::Query(request) => {
            query_security_operations(&request.query, workspace, SecurityAction::Query)
        }
        ServiceRequest::Explain(request) => {
            query_security_operations(&request.query.query, workspace, SecurityAction::Explain)
        }
        ServiceRequest::Profile(request) => {
            query_security_operations(&request.query.query, workspace, SecurityAction::Profile)
        }
        ServiceRequest::ApplyBatch(batch) => {
            let mut operations = vec![operation(
                SecurityAction::BatchApply,
                SecurityResourceKind::OperationFamily,
                None,
            )];
            // Authorization requires each distinct action/resource, not one
            // repeated check and audit entry for every mutation of that model.
            // Preserve first-seen order and include the full resource identity.
            for batch_operation in &batch.ops {
                let operation = batch_security_operation(batch_operation, workspace);
                if !operations.contains(&operation) {
                    operations.push(operation);
                    // Audit admission rejects this request before authorization.
                    // Bound deduplication even for oversized raw batches.
                    if operations.len() > SECURITY_AUDIT_MAX_OPERATIONS {
                        break;
                    }
                }
            }
            operations
        }
        ServiceRequest::IndexList(_) => vec![operation(
            SecurityAction::IndexInspect,
            SecurityResourceKind::IndexCatalog,
            None,
        )],
        ServiceRequest::Summary(_) => vec![operation(
            SecurityAction::WorkspaceInspect,
            SecurityResourceKind::Workspace,
            None,
        )],
        ServiceRequest::Save(_) => vec![operation(
            SecurityAction::WorkspaceSave,
            SecurityResourceKind::WorkspaceArtifact,
            None,
        )],
        ServiceRequest::Load(_) => vec![operation(
            SecurityAction::WorkspaceLoad,
            SecurityResourceKind::WorkspaceArtifact,
            None,
        )],
        ServiceRequest::Export(_) => vec![operation(
            SecurityAction::WorkspaceExport,
            SecurityResourceKind::WorkspaceArtifact,
            None,
        )],
        ServiceRequest::Import(_) => vec![operation(
            SecurityAction::WorkspaceImport,
            SecurityResourceKind::WorkspaceArtifact,
            None,
        )],
        ServiceRequest::Select(request) => select_security_operations(request, workspace),
    }
}

fn service_security_operation(action: SecurityAction) -> SecurityOperation {
    SecurityOperation {
        action,
        resource: SecurityResource {
            workspace: "service".to_owned(),
            kind: SecurityResourceKind::Service,
            model: None,
        },
    }
}

fn workspace_security_operation(action: SecurityAction, workspace: &str) -> SecurityOperation {
    SecurityOperation {
        action,
        resource: SecurityResource {
            workspace: workspace.to_owned(),
            kind: SecurityResourceKind::Workspace,
            model: None,
        },
    }
}

fn query_security_operations(
    query: &Query,
    workspace: &str,
    wrapper_action: SecurityAction,
) -> Vec<SecurityOperation> {
    let wrapper = SecurityOperation {
        action: wrapper_action,
        resource: SecurityResource {
            workspace: workspace.to_owned(),
            kind: SecurityResourceKind::OperationFamily,
            model: None,
        },
    };
    let mut operations = vec![wrapper];
    match query {
        Query::NodeFind(request) => operations.extend(node_find_security_operations(
            &request.model,
            &request.traversals,
            workspace,
            false,
        )),
        Query::EdgeFind(request) => operations.push(SecurityOperation {
            action: SecurityAction::EdgeRead,
            resource: SecurityResource {
                workspace: workspace.to_owned(),
                kind: SecurityResourceKind::EdgeModel,
                model: Some(request.model.clone()),
            },
        }),
        Query::Traversal(request) => operations.extend(node_find_security_operations(
            &request.root.model,
            &request.root.traversals,
            workspace,
            true,
        )),
    }
    operations
}

fn node_find_security_operations(
    root_model: &str,
    traversals: &[TraversalStep],
    workspace: &str,
    force_traverse: bool,
) -> Vec<SecurityOperation> {
    traversal_read_security_operations(
        root_model,
        traversals
            .iter()
            .map(|step| (step.edge_model.as_deref(), step.end_model.as_str())),
        workspace,
        force_traverse,
    )
}

/// What a select must be allowed to do: exactly what a find over the same
/// root and the same steps must be.
///
/// A select reads the root model and, for each step, the step's link and the
/// model at its end. Those are the only models a select can name. A column,
/// an order term and a filter each name a position of that traversal (by its
/// default name or its alias) and never a model, so the models they read are
/// the ones classified here, and a name that matches no position is refused
/// by the runtime before anything is read.
fn select_security_operations(request: &SelectRequest, workspace: &str) -> Vec<SecurityOperation> {
    traversal_read_security_operations(
        &request.model,
        request
            .steps
            .iter()
            .map(|step| (step.edge_model.as_deref(), step.end_model.as_str())),
        workspace,
        false,
    )
}

/// The read permissions of a traversal: the root model, then for each step
/// (its link, the model at its end) the link and that model. A find and a
/// select are both classified here, so neither can read what the other could
/// not.
fn traversal_read_security_operations<'a>(
    root_model: &str,
    steps: impl IntoIterator<Item = (Option<&'a str>, &'a str)>,
    workspace: &str,
    force_traverse: bool,
) -> Vec<SecurityOperation> {
    let steps = steps.into_iter().collect::<Vec<_>>();
    let resource = |kind, model: Option<&str>| SecurityResource {
        workspace: workspace.to_owned(),
        kind,
        model: model.map(str::to_owned),
    };
    let mut operations = vec![SecurityOperation {
        action: SecurityAction::NodeRead,
        resource: resource(SecurityResourceKind::NodeModel, Some(root_model)),
    }];
    if force_traverse || !steps.is_empty() {
        operations.push(SecurityOperation {
            action: SecurityAction::Traverse,
            resource: resource(SecurityResourceKind::OperationFamily, None),
        });
    }
    for (edge_model, end_model) in steps {
        operations.push(SecurityOperation {
            action: SecurityAction::EdgeRead,
            resource: resource(SecurityResourceKind::EdgeModel, edge_model),
        });
        operations.push(SecurityOperation {
            action: SecurityAction::NodeRead,
            resource: resource(SecurityResourceKind::NodeModel, Some(end_model)),
        });
    }
    operations
}

fn batch_security_operation(operation: &BatchOperation, workspace: &str) -> SecurityOperation {
    let (action, kind, model) = match operation {
        BatchOperation::SchemaDefineNode(request) => (
            SecurityAction::SchemaDefine,
            SecurityResourceKind::NodeModel,
            request.name.as_str(),
        ),
        BatchOperation::SchemaDefineEdge(request) => (
            SecurityAction::SchemaDefine,
            SecurityResourceKind::EdgeModel,
            request.name.as_str(),
        ),
        BatchOperation::NodeCreate(request) => (
            SecurityAction::NodeCreate,
            SecurityResourceKind::NodeModel,
            request.model.as_str(),
        ),
        BatchOperation::NodeUpdate(request) => (
            SecurityAction::NodeUpdate,
            SecurityResourceKind::NodeModel,
            request.model.as_str(),
        ),
        BatchOperation::NodeDelete(request) => (
            SecurityAction::NodeDelete,
            SecurityResourceKind::NodeModel,
            request.model.as_str(),
        ),
        BatchOperation::EdgeCreate(request) => (
            SecurityAction::EdgeCreate,
            SecurityResourceKind::EdgeModel,
            request.model.as_str(),
        ),
        BatchOperation::EdgeUpdate(request) => (
            SecurityAction::EdgeUpdate,
            SecurityResourceKind::EdgeModel,
            request.model.as_str(),
        ),
        BatchOperation::EdgeDelete(request) => (
            SecurityAction::EdgeDelete,
            SecurityResourceKind::EdgeModel,
            request.model.as_str(),
        ),
    };
    SecurityOperation {
        action,
        resource: SecurityResource {
            workspace: workspace.to_owned(),
            kind,
            model: Some(model.to_owned()),
        },
    }
}

fn workspace_status(error: WorkspaceServiceError) -> Status {
    match error {
        WorkspaceServiceError::WorkspaceAlreadyExists { .. } => {
            Status::already_exists(error.to_string())
        }
        WorkspaceServiceError::WorkspaceNotFound { .. }
        | WorkspaceServiceError::UnknownWorkspaceHandle { .. }
        | WorkspaceServiceError::UnknownSnapshotHandle { .. } => {
            Status::not_found(error.to_string())
        }
        WorkspaceServiceError::UnsupportedWorkspaceOperation(_) => {
            Status::unimplemented(error.to_string())
        }
        WorkspaceServiceError::WorkspaceSaveFailed(_) => Status::internal(error.to_string()),
        WorkspaceServiceError::WorkspaceReloadFailed(_) => Status::unavailable(error.to_string()),
        WorkspaceServiceError::Runtime(error) => proto_status(error),
    }
}

fn proto_status(error: grm_rs::GrmError) -> Status {
    match error {
        grm_rs::GrmError::NotSupported(message) => Status::unimplemented(message),
        // The code the batch operation limit answers with.
        error @ grm_rs::GrmError::LimitExceeded(_) => Status::resource_exhausted(error.to_string()),
        // The runtime's messages name server file paths, which the public
        // contract does not expose; the service log keeps the detail.
        error @ grm_rs::GrmError::WorkspaceInUse(_) => {
            eprintln!("{error}");
            Status::failed_precondition(
                "workspace in use: another autocommit session or format migration has it open",
            )
        }
        error @ grm_rs::GrmError::FormatMigration(_) => {
            eprintln!("{error}");
            Status::internal(
                "storage format migration failed; the service log has the details and the \
                 backup location",
            )
        }
        other => Status::invalid_argument(other.to_string()),
    }
}

fn unsupported_rpc(name: &'static str) -> Status {
    Status::unimplemented(format!(
        "{name} is not exposed by this local gRPC workspace shell; use ExecuteWorkspace for workspace-scoped runtime requests"
    ))
}

impl TryFrom<proto::WorkspaceCreateRequest> for WorkspaceCreateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::WorkspaceCreateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            mode: proto_workspace_create_mode(request.mode)?,
            workspace: request.workspace.map(Into::into),
            format: proto_durability_format(request.format)?,
            format_version: request.format_version,
        })
    }
}

impl From<WorkspaceCreateResponse> for proto::WorkspaceCreateResponse {
    fn from(response: WorkspaceCreateResponse) -> Self {
        Self {
            handle: Some(response.handle.into()),
            workspace: response.workspace.map(Into::into),
        }
    }
}

impl TryFrom<proto::WorkspaceOpenRequest> for WorkspaceOpenRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::WorkspaceOpenRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            snapshot: request.snapshot.map(Into::into),
            workspace: request.workspace.map(Into::into),
            format: proto_durability_format(request.format)?,
        })
    }
}

impl From<WorkspaceOpenResponse> for proto::WorkspaceOpenResponse {
    fn from(response: WorkspaceOpenResponse) -> Self {
        Self {
            handle: Some(response.handle.into()),
            workspace: response.workspace.map(Into::into),
        }
    }
}

impl TryFrom<proto::WorkspaceRuntimeRequest> for WorkspaceRuntimeRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::WorkspaceRuntimeRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            handle: request
                .handle
                .ok_or_else(|| missing_proto_field("WorkspaceRuntimeRequest.handle"))?
                .into(),
            request: request
                .request
                .ok_or_else(|| missing_proto_field("WorkspaceRuntimeRequest.request"))?
                .try_into()?,
            idempotency_key: Some(request.idempotency_key).filter(|key| !key.is_empty()),
        })
    }
}

impl TryFrom<WorkspaceRuntimeResponse> for proto::WorkspaceRuntimeResponse {
    type Error = grm_rs::GrmError;

    fn try_from(response: WorkspaceRuntimeResponse) -> grm_rs::Result<Self> {
        let runtime_response =
            proto_runtime_response(response.response, response.durable_operations.as_slice())?;
        Ok(Self {
            handle: Some(response.handle.into()),
            response: Some(runtime_response),
            replayed: response.replayed,
            durable_operations: response
                .durable_operations
                .into_iter()
                .map(proto_durable_operation)
                .collect::<grm_rs::Result<Vec<_>>>()?,
        })
    }
}

impl TryFrom<proto::WorkspaceCloseRequest> for WorkspaceCloseRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::WorkspaceCloseRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            handle: request
                .handle
                .ok_or_else(|| missing_proto_field("WorkspaceCloseRequest.handle"))?
                .into(),
        })
    }
}

impl From<WorkspaceCloseResponse> for proto::WorkspaceCloseResponse {
    fn from(response: WorkspaceCloseResponse) -> Self {
        Self {
            handle: Some(response.handle.into()),
        }
    }
}

impl From<proto::WorkspaceHandle> for WorkspaceHandle {
    fn from(handle: proto::WorkspaceHandle) -> Self {
        Self { id: handle.id }
    }
}

impl From<WorkspaceHandle> for proto::WorkspaceHandle {
    fn from(handle: WorkspaceHandle) -> Self {
        Self { id: handle.id }
    }
}

impl From<proto::WorkspaceRef> for WorkspaceRef {
    fn from(workspace: proto::WorkspaceRef) -> Self {
        Self { id: workspace.id }
    }
}

impl From<WorkspaceRef> for proto::WorkspaceRef {
    fn from(workspace: WorkspaceRef) -> Self {
        Self { id: workspace.id }
    }
}

impl TryFrom<proto::RuntimeRequest> for ServiceRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::RuntimeRequest) -> grm_rs::Result<Self> {
        use proto::runtime_request::Request as ProtoRequest;

        match request
            .request
            .ok_or_else(|| missing_proto_field("RuntimeRequest.request"))?
        {
            ProtoRequest::DefineNode(request) => Ok(Self::DefineNode(request.try_into()?)),
            ProtoRequest::DefineEdge(request) => Ok(Self::DefineEdge(request.try_into()?)),
            ProtoRequest::SchemaList(request) => Ok(Self::SchemaList(request.into())),
            ProtoRequest::CreateNode(request) => Ok(Self::CreateNode(request.try_into()?)),
            ProtoRequest::UpdateNode(request) => Ok(Self::UpdateNode(request.try_into()?)),
            ProtoRequest::DeleteNode(request) => Ok(Self::DeleteNode(request.into())),
            ProtoRequest::FindNodes(request) => Ok(Self::FindNodes(request.try_into()?)),
            ProtoRequest::CreateEdge(request) => Ok(Self::CreateEdge(request.try_into()?)),
            ProtoRequest::UpdateEdge(request) => Ok(Self::UpdateEdge(request.try_into()?)),
            ProtoRequest::DeleteEdge(request) => Ok(Self::DeleteEdge(request.into())),
            ProtoRequest::FindEdges(request) => Ok(Self::FindEdges(request.try_into()?)),
            ProtoRequest::Query(request) => Ok(Self::Query(request.try_into()?)),
            ProtoRequest::Explain(request) => Ok(Self::Explain(request.try_into()?)),
            ProtoRequest::Profile(request) => Ok(Self::Profile(request.try_into()?)),
            ProtoRequest::ApplyBatch(request) => Ok(Self::ApplyBatch(request.try_into()?)),
            ProtoRequest::IndexList(request) => Ok(Self::IndexList(request.into())),
            ProtoRequest::Summary(request) => Ok(Self::Summary(request.into())),
            ProtoRequest::Save(request) => Ok(Self::Save(request.try_into()?)),
            ProtoRequest::Load(request) => Ok(Self::Load(request.try_into()?)),
            ProtoRequest::Export(request) => Ok(Self::Export(request.try_into()?)),
            ProtoRequest::Import(request) => Ok(Self::Import(request.try_into()?)),
            ProtoRequest::Select(request) => Ok(Self::Select(request.try_into()?)),
        }
    }
}

pub fn proto_root() -> &'static Path {
    Path::new(PROTO_ROOT)
}

pub fn proto_files() -> impl Iterator<Item = PathBuf> {
    PROTO_FILES.iter().map(|file| proto_root().join(file))
}

#[derive(Debug, Clone, PartialEq)]
pub enum ServiceRequest {
    DefineNode(DefineNodeRequest),
    DefineEdge(DefineEdgeRequest),
    SchemaList(SchemaListRequest),
    CreateNode(NodeCreateRequest),
    UpdateNode(NodeUpdateRequest),
    DeleteNode(NodeDeleteRequest),
    FindNodes(NodeFindRequest),
    CreateEdge(EdgeCreateRequest),
    UpdateEdge(EdgeUpdateRequest),
    DeleteEdge(EdgeDeleteRequest),
    FindEdges(EdgeFindRequest),
    Query(QueryRequest),
    Explain(ExplainRequest),
    Profile(ProfileRequest),
    ApplyBatch(BatchRequest),
    Save(SaveRequest),
    Load(LoadRequest),
    Export(ExportRequest),
    Import(ImportRequest),
    IndexList(IndexListRequest),
    Summary(SummaryRequest),
    Select(SelectRequest),
}

impl ServiceRequest {
    pub fn into_runtime_request(self) -> grm_rs::Result<grm_rs::RuntimeRequest> {
        self.try_into()
    }

    pub async fn execute(
        self,
        state: &mut grm_rs::SessionState,
    ) -> grm_rs::Result<grm_rs::RuntimeDispatchOutcome> {
        state.execute_runtime(self.into_runtime_request()?).await
    }
}

impl TryFrom<ServiceRequest> for grm_rs::RuntimeRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: ServiceRequest) -> grm_rs::Result<Self> {
        Ok(match request {
            ServiceRequest::DefineNode(request) => {
                Self::Schema(grm_rs::SchemaRequest::DefineNode(request.try_into()?))
            }
            ServiceRequest::DefineEdge(request) => {
                Self::Schema(grm_rs::SchemaRequest::DefineEdge(request.try_into()?))
            }
            ServiceRequest::SchemaList(_) => Self::Schema(grm_rs::SchemaRequest::List),
            ServiceRequest::CreateNode(request) => {
                Self::Node(grm_rs::NodeRequest::Create(request.try_into()?))
            }
            ServiceRequest::UpdateNode(request) => {
                Self::Node(grm_rs::NodeRequest::Update(request.try_into()?))
            }
            ServiceRequest::DeleteNode(request) => {
                Self::Node(grm_rs::NodeRequest::Delete(request.into()))
            }
            ServiceRequest::FindNodes(request) => {
                Self::Node(grm_rs::NodeRequest::Find(request.try_into()?))
            }
            ServiceRequest::CreateEdge(request) => {
                Self::Edge(grm_rs::EdgeRequest::Create(request.try_into()?))
            }
            ServiceRequest::UpdateEdge(request) => {
                Self::Edge(grm_rs::EdgeRequest::Update(request.try_into()?))
            }
            ServiceRequest::DeleteEdge(request) => {
                Self::Edge(grm_rs::EdgeRequest::Delete(request.into()))
            }
            ServiceRequest::FindEdges(request) => {
                Self::Edge(grm_rs::EdgeRequest::Find(request.try_into()?))
            }
            ServiceRequest::Query(request) => Self::Query(request.try_into()?),
            ServiceRequest::Explain(request) => Self::Explain(request.try_into()?),
            ServiceRequest::Profile(request) => Self::Profile(request.try_into()?),
            ServiceRequest::ApplyBatch(request) => Self::Batch(request.try_into()?),
            ServiceRequest::IndexList(_) => Self::Admin(grm_rs::AdminRequest::IndexList),
            ServiceRequest::Summary(_) => Self::Admin(grm_rs::AdminRequest::Summary),
            ServiceRequest::Select(request) => Self::Select(request.try_into()?),
            ServiceRequest::Save(_)
            | ServiceRequest::Load(_)
            | ServiceRequest::Export(_)
            | ServiceRequest::Import(_) => {
                return Err(grm_rs::GrmError::NotSupported(
                    "service snapshot handle and document admin requests are not mapped to local runtime file operations",
                ));
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DefineNodeRequest {
    pub name: String,
    pub id_field: String,
    pub fields: Vec<FieldSpec>,
}

impl TryFrom<DefineNodeRequest> for grm_rs::DefineNodeRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: DefineNodeRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            name: request.name,
            id_field: request.id_field,
            fields: convert_fields(request.fields)?,
        })
    }
}

impl From<grm_rs::DefineNodeRequest> for DefineNodeRequest {
    fn from(request: grm_rs::DefineNodeRequest) -> Self {
        Self {
            name: request.name,
            id_field: request.id_field,
            fields: request.fields.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DefineEdgeRequest {
    pub name: String,
    pub from_model: String,
    pub to_model: String,
    pub id_field: String,
    pub fields: Vec<FieldSpec>,
}

impl TryFrom<DefineEdgeRequest> for grm_rs::DefineEdgeRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: DefineEdgeRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            name: request.name,
            from_model: request.from_model,
            to_model: request.to_model,
            id_field: request.id_field,
            fields: convert_fields(request.fields)?,
        })
    }
}

impl From<grm_rs::DefineEdgeRequest> for DefineEdgeRequest {
    fn from(request: grm_rs::DefineEdgeRequest) -> Self {
        Self {
            name: request.name,
            from_model: request.from_model,
            to_model: request.to_model,
            id_field: request.id_field,
            fields: request.fields.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaListRequest {}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldSpec {
    pub name: String,
    pub value_type: FieldValueType,
    pub required: bool,
}

impl TryFrom<FieldSpec> for grm_rs::FieldSpec {
    type Error = grm_rs::GrmError;

    fn try_from(field: FieldSpec) -> grm_rs::Result<Self> {
        Ok(Self {
            name: field.name,
            value_type: field.value_type.try_into()?,
            required: field.required,
        })
    }
}

impl From<grm_rs::FieldSpec> for FieldSpec {
    fn from(field: grm_rs::FieldSpec) -> Self {
        Self {
            name: field.name,
            value_type: field.value_type.into(),
            required: field.required,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldValueType {
    Unspecified,
    String,
    Int,
    Float,
    Bool,
    Bytes,
    Decimal,
    Date,
    DateTime,
    Duration,
    Uuid,
}

impl TryFrom<FieldValueType> for grm_rs::FieldValueType {
    type Error = grm_rs::GrmError;

    fn try_from(value_type: FieldValueType) -> grm_rs::Result<Self> {
        match value_type {
            FieldValueType::Unspecified => Err(grm_rs::GrmError::Constraint(
                "field value type must be specified".into(),
            )),
            FieldValueType::String => Ok(Self::String),
            FieldValueType::Int => Ok(Self::Int),
            FieldValueType::Float => Ok(Self::Float),
            FieldValueType::Bool => Ok(Self::Bool),
            FieldValueType::Bytes => Ok(Self::Bytes),
            FieldValueType::Decimal => Ok(Self::Decimal),
            FieldValueType::Date => Ok(Self::Date),
            FieldValueType::DateTime => Ok(Self::DateTime),
            FieldValueType::Duration => Ok(Self::Duration),
            FieldValueType::Uuid => Ok(Self::Uuid),
        }
    }
}

impl From<grm_rs::FieldValueType> for FieldValueType {
    fn from(value_type: grm_rs::FieldValueType) -> Self {
        match value_type {
            grm_rs::FieldValueType::String => Self::String,
            grm_rs::FieldValueType::Int => Self::Int,
            grm_rs::FieldValueType::Float => Self::Float,
            grm_rs::FieldValueType::Bool => Self::Bool,
            grm_rs::FieldValueType::Bytes => Self::Bytes,
            grm_rs::FieldValueType::Decimal => Self::Decimal,
            grm_rs::FieldValueType::Date => Self::Date,
            grm_rs::FieldValueType::DateTime => Self::DateTime,
            grm_rs::FieldValueType::Duration => Self::Duration,
            grm_rs::FieldValueType::Uuid => Self::Uuid,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeCreateRequest {
    pub model: String,
    pub props: PropertyMap,
}

impl TryFrom<NodeCreateRequest> for grm_rs::NodeCreateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: NodeCreateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            props: request.props.try_into()?,
        })
    }
}

impl TryFrom<grm_rs::NodeCreateRequest> for NodeCreateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: grm_rs::NodeCreateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            props: request.props.try_into()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeUpdateRequest {
    pub model: String,
    pub id: i64,
    pub props: PropertyMap,
}

impl TryFrom<NodeUpdateRequest> for grm_rs::NodeUpdateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: NodeUpdateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            id: request.id,
            props: request.props.try_into()?,
        })
    }
}

impl TryFrom<grm_rs::NodeUpdateRequest> for NodeUpdateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: grm_rs::NodeUpdateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            id: request.id,
            props: request.props.try_into()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeDeleteRequest {
    pub model: String,
    pub id: i64,
}

impl From<NodeDeleteRequest> for grm_rs::NodeDeleteRequest {
    fn from(request: NodeDeleteRequest) -> Self {
        Self {
            model: request.model,
            id: request.id,
        }
    }
}

impl From<grm_rs::NodeDeleteRequest> for NodeDeleteRequest {
    fn from(request: grm_rs::NodeDeleteRequest) -> Self {
        Self {
            model: request.model,
            id: request.id,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeFindRequest {
    pub model: String,
    pub predicates: Vec<PropertyPredicate>,
    pub end_predicates: Vec<PropertyPredicate>,
    pub edge_predicates: Vec<PropertyPredicate>,
    pub traversals: Vec<TraversalStep>,
    pub order: Vec<OrderSpec>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub id: Option<i64>,
    pub return_mode: Option<TraversalReturn>,
}

impl TryFrom<NodeFindRequest> for grm_rs::NodeFindRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: NodeFindRequest) -> grm_rs::Result<Self> {
        node_find_shape_to_runtime(NodeFindShape {
            model: request.model,
            predicates: request.predicates,
            end_predicates: request.end_predicates,
            edge_predicates: request.edge_predicates,
            traversals: request.traversals,
            order: request.order,
            limit: request.limit,
            offset: request.offset,
            id: request.id,
            return_mode: request.return_mode,
        })
    }
}

impl TryFrom<grm_rs::NodeFindRequest> for NodeFindRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: grm_rs::NodeFindRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            predicates: request
                .predicates
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
            end_predicates: request
                .end_predicates
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
            edge_predicates: request
                .edge_predicates
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
            traversals: request.traversals.into_iter().map(Into::into).collect(),
            order: request.order.into_iter().map(Into::into).collect(),
            limit: request.limit.map(usize_to_u64).transpose()?,
            offset: request.offset.map(usize_to_u64).transpose()?,
            id: request.id,
            return_mode: request.return_mode.map(Into::into),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EdgeCreateRequest {
    pub model: String,
    pub from: i64,
    pub to: i64,
    pub props: PropertyMap,
}

impl TryFrom<EdgeCreateRequest> for grm_rs::EdgeCreateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: EdgeCreateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            from: request.from,
            to: request.to,
            props: request.props.try_into()?,
        })
    }
}

impl TryFrom<grm_rs::EdgeCreateRequest> for EdgeCreateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: grm_rs::EdgeCreateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            from: request.from,
            to: request.to,
            props: request.props.try_into()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EdgeUpdateRequest {
    pub model: String,
    pub id: i64,
    pub props: PropertyMap,
}

impl TryFrom<EdgeUpdateRequest> for grm_rs::EdgeUpdateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: EdgeUpdateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            id: request.id,
            props: request.props.try_into()?,
        })
    }
}

impl TryFrom<grm_rs::EdgeUpdateRequest> for EdgeUpdateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: grm_rs::EdgeUpdateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            id: request.id,
            props: request.props.try_into()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EdgeDeleteRequest {
    pub model: String,
    pub id: i64,
}

impl From<EdgeDeleteRequest> for grm_rs::EdgeDeleteRequest {
    fn from(request: EdgeDeleteRequest) -> Self {
        Self {
            model: request.model,
            id: request.id,
        }
    }
}

impl From<grm_rs::EdgeDeleteRequest> for EdgeDeleteRequest {
    fn from(request: grm_rs::EdgeDeleteRequest) -> Self {
        Self {
            model: request.model,
            id: request.id,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EdgeFindRequest {
    pub model: String,
    pub predicates: Vec<PropertyPredicate>,
    pub order: Vec<OrderSpec>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub id: Option<i64>,
    pub from: Option<i64>,
    pub to: Option<i64>,
}

impl TryFrom<EdgeFindRequest> for grm_rs::EdgeFindRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: EdgeFindRequest) -> grm_rs::Result<Self> {
        edge_find_shape_to_runtime(EdgeFindShape {
            model: request.model,
            predicates: request.predicates,
            order: request.order,
            limit: request.limit,
            offset: request.offset,
            id: request.id,
            from: request.from,
            to: request.to,
        })
    }
}

impl TryFrom<grm_rs::EdgeFindRequest> for EdgeFindRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: grm_rs::EdgeFindRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            predicates: request
                .predicates
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
            order: request.order.into_iter().map(Into::into).collect(),
            limit: request.limit.map(usize_to_u64).transpose()?,
            offset: request.offset.map(usize_to_u64).transpose()?,
            id: request.id,
            from: request.from,
            to: request.to,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PropertyMap {
    pub properties: Vec<Property>,
}

impl TryFrom<PropertyMap> for std::collections::BTreeMap<String, Value> {
    type Error = grm_rs::GrmError;

    fn try_from(map: PropertyMap) -> grm_rs::Result<Self> {
        let mut props = Self::new();
        for property in map.properties {
            if props
                .insert(property.name.clone(), property.value.try_into()?)
                .is_some()
            {
                return Err(grm_rs::GrmError::Constraint(format!(
                    "duplicate property '{}'",
                    property.name
                )));
            }
        }
        Ok(props)
    }
}

impl TryFrom<std::collections::BTreeMap<String, Value>> for PropertyMap {
    type Error = grm_rs::GrmError;

    fn try_from(props: std::collections::BTreeMap<String, Value>) -> grm_rs::Result<Self> {
        Ok(Self {
            properties: props
                .into_iter()
                .map(|(name, value)| {
                    Ok(Property {
                        name,
                        value: value.try_into()?,
                    })
                })
                .collect::<grm_rs::Result<Vec<_>>>()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    pub name: String,
    pub value: PropertyValue,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    String(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Bytes(Vec<u8>),
    Decimal(String),
    Date(String),
    DateTime(String),
    Duration(String),
    Uuid(String),
}

impl TryFrom<PropertyValue> for Value {
    type Error = grm_rs::GrmError;

    fn try_from(value: PropertyValue) -> grm_rs::Result<Self> {
        Ok(match value {
            PropertyValue::String(value) => Self::String(value),
            PropertyValue::Int(value) => value.into(),
            PropertyValue::Float(value) => serde_json::Number::from_f64(value)
                .map(Self::Number)
                .ok_or_else(|| grm_rs::GrmError::Constraint("float value must be finite".into()))?,
            PropertyValue::Bool(value) => value.into(),
            PropertyValue::Bytes(value) => grm_rs::parse_typed_value(
                grm_rs::PrimitiveKind::Bytes,
                &base64::engine::general_purpose::STANDARD.encode(value),
            )?,
            PropertyValue::Decimal(value) => {
                grm_rs::parse_typed_value(grm_rs::PrimitiveKind::Decimal, &value)?
            }
            PropertyValue::Date(value) => {
                grm_rs::parse_typed_value(grm_rs::PrimitiveKind::Date, &value)?
            }
            PropertyValue::DateTime(value) => {
                grm_rs::parse_typed_value(grm_rs::PrimitiveKind::DateTime, &value)?
            }
            PropertyValue::Duration(value) => {
                grm_rs::parse_typed_value(grm_rs::PrimitiveKind::Duration, &value)?
            }
            PropertyValue::Uuid(value) => {
                grm_rs::parse_typed_value(grm_rs::PrimitiveKind::Uuid, &value)?
            }
        })
    }
}

impl TryFrom<Value> for PropertyValue {
    type Error = grm_rs::GrmError;

    fn try_from(value: Value) -> grm_rs::Result<Self> {
        Ok(match value {
            Value::String(value) => Self::String(value),
            Value::Bool(value) => Self::Bool(value),
            Value::Object(_) if grm_rs::typed_value_kind(&value) == Some("bytes") => {
                let raw = grm_rs::typed_value_payload(&value).ok_or_else(|| {
                    grm_rs::GrmError::Constraint("invalid typed bytes property value".into())
                })?;
                Self::Bytes(
                    base64::engine::general_purpose::STANDARD
                        .decode(raw)
                        .map_err(|_| {
                            grm_rs::GrmError::Constraint(
                                "invalid typed bytes property value".into(),
                            )
                        })?,
                )
            }
            Value::Object(_) if grm_rs::typed_value_kind(&value) == Some("decimal") => {
                Self::Decimal(
                    grm_rs::typed_value_payload(&value)
                        .unwrap_or_default()
                        .into(),
                )
            }
            Value::Object(_) if grm_rs::typed_value_kind(&value) == Some("date") => Self::Date(
                grm_rs::typed_value_payload(&value)
                    .unwrap_or_default()
                    .into(),
            ),
            Value::Object(_) if grm_rs::typed_value_kind(&value) == Some("datetime") => {
                Self::DateTime(
                    grm_rs::typed_value_payload(&value)
                        .unwrap_or_default()
                        .into(),
                )
            }
            Value::Object(_) if grm_rs::typed_value_kind(&value) == Some("duration") => {
                Self::Duration(
                    grm_rs::typed_value_payload(&value)
                        .unwrap_or_default()
                        .into(),
                )
            }
            Value::Object(_) if grm_rs::typed_value_kind(&value) == Some("uuid") => Self::Uuid(
                grm_rs::typed_value_payload(&value)
                    .unwrap_or_default()
                    .into(),
            ),
            Value::Number(value) => {
                if let Some(value) = value.as_i64() {
                    Self::Int(value)
                } else if let Some(value) = value.as_u64() {
                    Self::Int(value.try_into().map_err(|_| {
                        grm_rs::GrmError::Constraint(
                            "integer property value is too large for int64".into(),
                        )
                    })?)
                } else if let Some(value) = value.as_f64() {
                    Self::Float(value)
                } else {
                    return Err(grm_rs::GrmError::Constraint(
                        "numeric property value cannot be represented in service proto".into(),
                    ));
                }
            }
            Value::Null | Value::Array(_) | Value::Object(_) => {
                return Err(grm_rs::GrmError::Constraint(
                    "graph values must be strings, numbers, or booleans".into(),
                ));
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PropertyPredicate {
    pub field: String,
    pub op: PredicateOp,
    pub value: PropertyValue,
}

impl TryFrom<PropertyPredicate> for grm_rs::PropertyPredicate {
    type Error = grm_rs::GrmError;

    fn try_from(predicate: PropertyPredicate) -> grm_rs::Result<Self> {
        Ok(Self {
            field: predicate.field,
            op: predicate.op.into(),
            value: predicate.value.try_into()?,
        })
    }
}

impl TryFrom<grm_rs::PropertyPredicate> for PropertyPredicate {
    type Error = grm_rs::GrmError;

    fn try_from(predicate: grm_rs::PropertyPredicate) -> grm_rs::Result<Self> {
        Ok(Self {
            field: predicate.field,
            op: predicate.op.into(),
            value: predicate.value.try_into()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PredicateOp {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    Contains,
}

impl From<PredicateOp> for grm_rs::PredicateOp {
    fn from(op: PredicateOp) -> Self {
        match op {
            PredicateOp::Eq => Self::Eq,
            PredicateOp::Ne => Self::Ne,
            PredicateOp::Gt => Self::Gt,
            PredicateOp::Ge => Self::Ge,
            PredicateOp::Lt => Self::Lt,
            PredicateOp::Le => Self::Le,
            PredicateOp::Contains => Self::Contains,
        }
    }
}

impl From<grm_rs::PredicateOp> for PredicateOp {
    fn from(op: grm_rs::PredicateOp) -> Self {
        match op {
            grm_rs::PredicateOp::Eq => Self::Eq,
            grm_rs::PredicateOp::Ne => Self::Ne,
            grm_rs::PredicateOp::Gt => Self::Gt,
            grm_rs::PredicateOp::Ge => Self::Ge,
            grm_rs::PredicateOp::Lt => Self::Lt,
            grm_rs::PredicateOp::Le => Self::Le,
            grm_rs::PredicateOp::Contains => Self::Contains,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderSpec {
    pub field: String,
    pub direction: OrderDirection,
}

impl From<OrderSpec> for grm_rs::OrderSpec {
    fn from(order: OrderSpec) -> Self {
        Self {
            field: order.field,
            direction: order.direction.into(),
        }
    }
}

impl From<grm_rs::OrderSpec> for OrderSpec {
    fn from(order: grm_rs::OrderSpec) -> Self {
        Self {
            field: order.field,
            direction: order.direction.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderDirection {
    Asc,
    Desc,
}

impl From<OrderDirection> for grm_rs::OrderDirection {
    fn from(direction: OrderDirection) -> Self {
        match direction {
            OrderDirection::Asc => Self::Asc,
            OrderDirection::Desc => Self::Desc,
        }
    }
}

impl From<grm_rs::OrderDirection> for OrderDirection {
    fn from(direction: grm_rs::OrderDirection) -> Self {
        match direction {
            grm_rs::OrderDirection::Asc => Self::Asc,
            grm_rs::OrderDirection::Desc => Self::Desc,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraversalStep {
    pub direction: TraversalDirection,
    pub edge_model: Option<String>,
    pub end_model: String,
}

impl From<TraversalStep> for grm_rs::TraversalStepRequest {
    fn from(step: TraversalStep) -> Self {
        Self {
            direction: step.direction.into(),
            edge_model: step.edge_model,
            end_model: step.end_model,
        }
    }
}

impl From<grm_rs::TraversalStepRequest> for TraversalStep {
    fn from(step: grm_rs::TraversalStepRequest) -> Self {
        Self {
            direction: step.direction.into(),
            edge_model: step.edge_model,
            end_model: step.end_model,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraversalDirection {
    Out,
    In,
    Both,
}

impl From<TraversalDirection> for grm_rs::TraversalDirection {
    fn from(direction: TraversalDirection) -> Self {
        match direction {
            TraversalDirection::Out => Self::Out,
            TraversalDirection::In => Self::In,
            TraversalDirection::Both => Self::Both,
        }
    }
}

impl From<grm_rs::TraversalDirection> for TraversalDirection {
    fn from(direction: grm_rs::TraversalDirection) -> Self {
        match direction {
            grm_rs::TraversalDirection::Out => Self::Out,
            grm_rs::TraversalDirection::In => Self::In,
            grm_rs::TraversalDirection::Both => Self::Both,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraversalReturn {
    End,
    Root,
    Edge,
}

impl From<TraversalReturn> for grm_rs::TraversalReturn {
    fn from(return_mode: TraversalReturn) -> Self {
        match return_mode {
            TraversalReturn::End => Self::End,
            TraversalReturn::Root => Self::Root,
            TraversalReturn::Edge => Self::Edge,
        }
    }
}

impl From<grm_rs::TraversalReturn> for TraversalReturn {
    fn from(return_mode: grm_rs::TraversalReturn) -> Self {
        match return_mode {
            grm_rs::TraversalReturn::End => Self::End,
            grm_rs::TraversalReturn::Root => Self::Root,
            grm_rs::TraversalReturn::Edge => Self::Edge,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryRequest {
    pub query: Query,
}

impl TryFrom<QueryRequest> for grm_rs::QueryRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: QueryRequest) -> grm_rs::Result<Self> {
        match request.query {
            Query::NodeFind(shape) => Ok(Self::NodeFind(node_find_shape_to_runtime(shape)?)),
            Query::EdgeFind(shape) => Ok(Self::EdgeFind(edge_find_shape_to_runtime(shape)?)),
            Query::Traversal(request) => Ok(Self::Traversal(grm_rs::TraversalRequest {
                root: node_find_shape_to_runtime(request.root)?,
            })),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Query {
    NodeFind(NodeFindShape),
    EdgeFind(EdgeFindShape),
    Traversal(TraversalRequest),
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeFindShape {
    pub model: String,
    pub predicates: Vec<PropertyPredicate>,
    pub end_predicates: Vec<PropertyPredicate>,
    pub edge_predicates: Vec<PropertyPredicate>,
    pub traversals: Vec<TraversalStep>,
    pub order: Vec<OrderSpec>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub id: Option<i64>,
    pub return_mode: Option<TraversalReturn>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EdgeFindShape {
    pub model: String,
    pub predicates: Vec<PropertyPredicate>,
    pub order: Vec<OrderSpec>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub id: Option<i64>,
    pub from: Option<i64>,
    pub to: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraversalRequest {
    pub root: NodeFindShape,
}

impl TryFrom<grm_rs::QueryRequest> for QueryRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: grm_rs::QueryRequest) -> grm_rs::Result<Self> {
        let query = match request {
            grm_rs::QueryRequest::NodeFind(request) => {
                Query::NodeFind(node_find_shape_from_runtime(request)?)
            }
            grm_rs::QueryRequest::EdgeFind(request) => {
                Query::EdgeFind(edge_find_shape_from_runtime(request)?)
            }
            grm_rs::QueryRequest::Traversal(request) => Query::Traversal(TraversalRequest {
                root: node_find_shape_from_runtime(request.root)?,
            }),
        };
        Ok(Self { query })
    }
}

fn node_find_shape_from_runtime(request: grm_rs::NodeFindRequest) -> grm_rs::Result<NodeFindShape> {
    Ok(NodeFindShape {
        model: request.model,
        predicates: request
            .predicates
            .into_iter()
            .map(TryInto::try_into)
            .collect::<grm_rs::Result<Vec<_>>>()?,
        end_predicates: request
            .end_predicates
            .into_iter()
            .map(TryInto::try_into)
            .collect::<grm_rs::Result<Vec<_>>>()?,
        edge_predicates: request
            .edge_predicates
            .into_iter()
            .map(TryInto::try_into)
            .collect::<grm_rs::Result<Vec<_>>>()?,
        traversals: request.traversals.into_iter().map(Into::into).collect(),
        order: request.order.into_iter().map(Into::into).collect(),
        limit: request.limit.map(usize_to_u64).transpose()?,
        offset: request.offset.map(usize_to_u64).transpose()?,
        id: request.id,
        return_mode: request.return_mode.map(Into::into),
    })
}

fn edge_find_shape_from_runtime(request: grm_rs::EdgeFindRequest) -> grm_rs::Result<EdgeFindShape> {
    Ok(EdgeFindShape {
        model: request.model,
        predicates: request
            .predicates
            .into_iter()
            .map(TryInto::try_into)
            .collect::<grm_rs::Result<Vec<_>>>()?,
        order: request.order.into_iter().map(Into::into).collect(),
        limit: request.limit.map(usize_to_u64).transpose()?,
        offset: request.offset.map(usize_to_u64).transpose()?,
        id: request.id,
        from: request.from,
        to: request.to,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExplainRequest {
    pub query: QueryRequest,
}

impl TryFrom<ExplainRequest> for grm_rs::ExplainRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: ExplainRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            query: request.query.try_into()?,
        })
    }
}

impl TryFrom<grm_rs::ExplainRequest> for ExplainRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: grm_rs::ExplainRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            query: request.query.try_into()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProfileRequest {
    pub query: QueryRequest,
}

impl TryFrom<ProfileRequest> for grm_rs::ProfileRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: ProfileRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            query: request.query.try_into()?,
        })
    }
}

impl TryFrom<grm_rs::ProfileRequest> for ProfileRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: grm_rs::ProfileRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            query: request.query.try_into()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BatchRequest {
    pub atomic: bool,
    pub allow_deletes: bool,
    pub response_mode: BatchResponseMode,
    pub ops: Vec<BatchOperation>,
}

impl TryFrom<BatchRequest> for grm_rs::BatchRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: BatchRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            atomic: request.atomic,
            allow_deletes: request.allow_deletes,
            response: request.response_mode.into(),
            ops: request
                .ops
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
        })
    }
}

impl TryFrom<grm_rs::SessionBatchParams> for BatchRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: grm_rs::SessionBatchParams) -> grm_rs::Result<Self> {
        Ok(Self {
            atomic: request.atomic,
            allow_deletes: request.allow_deletes,
            response_mode: request.response.into(),
            ops: request
                .ops
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchResponseMode {
    Summary,
    Detailed,
}

impl From<BatchResponseMode> for grm_rs::SessionBatchResponse {
    fn from(mode: BatchResponseMode) -> Self {
        match mode {
            BatchResponseMode::Summary => Self::Summary,
            BatchResponseMode::Detailed => Self::Detailed,
        }
    }
}

impl From<grm_rs::SessionBatchResponse> for BatchResponseMode {
    fn from(mode: grm_rs::SessionBatchResponse) -> Self {
        match mode {
            grm_rs::SessionBatchResponse::Summary => Self::Summary,
            grm_rs::SessionBatchResponse::Detailed => Self::Detailed,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BatchOperation {
    SchemaDefineNode(DefineNodeRequest),
    SchemaDefineEdge(DefineEdgeRequest),
    NodeCreate(BatchNodeCreate),
    NodeUpdate(NodeUpdateRequest),
    NodeDelete(NodeDeleteRequest),
    EdgeCreate(BatchEdgeCreate),
    EdgeUpdate(EdgeUpdateRequest),
    EdgeDelete(EdgeDeleteRequest),
}

impl TryFrom<BatchOperation> for grm_rs::SessionBatchOp {
    type Error = grm_rs::GrmError;

    fn try_from(op: BatchOperation) -> grm_rs::Result<Self> {
        Ok(match op {
            BatchOperation::SchemaDefineNode(request) => {
                Self::SchemaDefineNode(grm_rs::SessionBatchDefineNodeParams {
                    name: request.name,
                    id_field: request.id_field,
                    fields: service_fields_to_batch_fields(request.fields)?,
                })
            }
            BatchOperation::SchemaDefineEdge(request) => {
                Self::SchemaDefineEdge(grm_rs::SessionBatchDefineEdgeParams {
                    name: request.name,
                    from_model: request.from_model,
                    to_model: request.to_model,
                    id_field: request.id_field,
                    fields: service_fields_to_batch_fields(request.fields)?,
                })
            }
            BatchOperation::NodeCreate(request) => {
                Self::NodeCreate(grm_rs::SessionBatchNodeCreateParams {
                    model: request.model,
                    props: request.props.try_into()?,
                    local_ref: request.local_ref,
                })
            }
            BatchOperation::NodeUpdate(request) => {
                Self::NodeUpdate(grm_rs::SessionBatchNodeUpdateParams {
                    model: request.model,
                    id: request.id,
                    props: request.props.try_into()?,
                })
            }
            BatchOperation::NodeDelete(request) => {
                Self::NodeDelete(grm_rs::SessionBatchNodeDeleteParams {
                    model: request.model,
                    id: request.id,
                })
            }
            BatchOperation::EdgeCreate(request) => {
                Self::EdgeCreate(grm_rs::SessionBatchEdgeCreateParams {
                    model: request.model,
                    from: request.from.into(),
                    to: request.to.into(),
                    props: request.props.try_into()?,
                })
            }
            BatchOperation::EdgeUpdate(request) => {
                Self::EdgeUpdate(grm_rs::SessionBatchEdgeUpdateParams {
                    model: request.model,
                    id: request.id,
                    props: request.props.try_into()?,
                })
            }
            BatchOperation::EdgeDelete(request) => {
                Self::EdgeDelete(grm_rs::SessionBatchEdgeDeleteParams {
                    model: request.model,
                    id: request.id,
                })
            }
        })
    }
}

impl TryFrom<grm_rs::SessionBatchOp> for BatchOperation {
    type Error = grm_rs::GrmError;

    fn try_from(op: grm_rs::SessionBatchOp) -> grm_rs::Result<Self> {
        Ok(match op {
            grm_rs::SessionBatchOp::SchemaDefineNode(request) => {
                Self::SchemaDefineNode(DefineNodeRequest {
                    name: request.name,
                    id_field: request.id_field,
                    fields: batch_fields_to_service_fields(request.fields)?,
                })
            }
            grm_rs::SessionBatchOp::SchemaDefineEdge(request) => {
                Self::SchemaDefineEdge(DefineEdgeRequest {
                    name: request.name,
                    from_model: request.from_model,
                    to_model: request.to_model,
                    id_field: request.id_field,
                    fields: batch_fields_to_service_fields(request.fields)?,
                })
            }
            grm_rs::SessionBatchOp::NodeCreate(request) => Self::NodeCreate(BatchNodeCreate {
                model: request.model,
                props: request.props.try_into()?,
                local_ref: request.local_ref,
            }),
            grm_rs::SessionBatchOp::NodeUpdate(request) => Self::NodeUpdate(NodeUpdateRequest {
                model: request.model,
                id: request.id,
                props: request.props.try_into()?,
            }),
            grm_rs::SessionBatchOp::NodeDelete(request) => Self::NodeDelete(NodeDeleteRequest {
                model: request.model,
                id: request.id,
            }),
            grm_rs::SessionBatchOp::EdgeCreate(request) => Self::EdgeCreate(BatchEdgeCreate {
                model: request.model,
                from: request.from.into(),
                to: request.to.into(),
                props: request.props.try_into()?,
            }),
            grm_rs::SessionBatchOp::EdgeUpdate(request) => Self::EdgeUpdate(EdgeUpdateRequest {
                model: request.model,
                id: request.id,
                props: request.props.try_into()?,
            }),
            grm_rs::SessionBatchOp::EdgeDelete(request) => Self::EdgeDelete(EdgeDeleteRequest {
                model: request.model,
                id: request.id,
            }),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BatchNodeCreate {
    pub model: String,
    pub props: PropertyMap,
    pub local_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BatchEdgeCreate {
    pub model: String,
    pub from: BatchEndpoint,
    pub to: BatchEndpoint,
    pub props: PropertyMap,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BatchEndpoint {
    Id(i64),
    LocalRef(String),
}

impl From<BatchEndpoint> for grm_rs::SessionBatchEndpoint {
    fn from(endpoint: BatchEndpoint) -> Self {
        match endpoint {
            BatchEndpoint::Id(id) => Self::Id(id),
            BatchEndpoint::LocalRef(local_ref) => Self::Ref(local_ref),
        }
    }
}

impl From<grm_rs::SessionBatchEndpoint> for BatchEndpoint {
    fn from(endpoint: grm_rs::SessionBatchEndpoint) -> Self {
        match endpoint {
            grm_rs::SessionBatchEndpoint::Id(id) => Self::Id(id),
            grm_rs::SessionBatchEndpoint::Ref(local_ref) => Self::LocalRef(local_ref),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SaveRequest {
    pub format: DurabilityFormat,
    pub requested_snapshot_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoadRequest {
    pub format: DurabilityFormat,
    pub snapshot: SnapshotHandle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportRequest {
    pub snapshot: SnapshotHandle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImportRequest {
    pub document: Vec<u8>,
    pub format: DurabilityFormat,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexListRequest {}

#[derive(Debug, Clone, PartialEq)]
pub struct SummaryRequest {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotHandle {
    pub id: String,
    pub etag: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurabilityFormat {
    Json,
    Binary,
}

impl From<DurabilityFormat> for grm_rs::DurabilityFormat {
    fn from(format: DurabilityFormat) -> Self {
        match format {
            DurabilityFormat::Json => Self::Json,
            DurabilityFormat::Binary => Self::Binary,
        }
    }
}

fn proto_durability_format_code(format: DurabilityFormat) -> i32 {
    match format {
        DurabilityFormat::Json => proto::DurabilityFormat::Json as i32,
        DurabilityFormat::Binary => proto::DurabilityFormat::Binary as i32,
    }
}

impl TryFrom<proto::DefineNodeRequest> for DefineNodeRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::DefineNodeRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            name: request.name,
            id_field: request.id_field,
            fields: request
                .fields
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
        })
    }
}

impl TryFrom<DefineNodeRequest> for proto::DefineNodeRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: DefineNodeRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            name: request.name,
            id_field: request.id_field,
            fields: request
                .fields
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
        })
    }
}

impl TryFrom<proto::DefineEdgeRequest> for DefineEdgeRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::DefineEdgeRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            name: request.name,
            from_model: request.from_model,
            to_model: request.to_model,
            id_field: request.id_field,
            fields: request
                .fields
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
        })
    }
}

impl TryFrom<DefineEdgeRequest> for proto::DefineEdgeRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: DefineEdgeRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            name: request.name,
            from_model: request.from_model,
            to_model: request.to_model,
            id_field: request.id_field,
            fields: request
                .fields
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
        })
    }
}

impl From<proto::SchemaListRequest> for SchemaListRequest {
    fn from(_: proto::SchemaListRequest) -> Self {
        Self {}
    }
}

impl TryFrom<proto::FieldSpec> for FieldSpec {
    type Error = grm_rs::GrmError;

    fn try_from(field: proto::FieldSpec) -> grm_rs::Result<Self> {
        Ok(Self {
            name: field.name,
            value_type: proto_field_value_type(field.value_type)?,
            required: field.required,
        })
    }
}

impl TryFrom<FieldSpec> for proto::FieldSpec {
    type Error = grm_rs::GrmError;

    fn try_from(field: FieldSpec) -> grm_rs::Result<Self> {
        Ok(Self {
            name: field.name,
            value_type: proto_field_value_type_from_service(field.value_type)?,
            required: field.required,
        })
    }
}

impl TryFrom<proto::NodeCreateRequest> for NodeCreateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::NodeCreateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            props: proto_property_map_or_empty(request.props)?,
        })
    }
}

impl TryFrom<NodeCreateRequest> for proto::NodeCreateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: NodeCreateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            props: Some(request.props.try_into()?),
        })
    }
}

impl TryFrom<proto::NodeUpdateRequest> for NodeUpdateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::NodeUpdateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            id: request.id,
            props: proto_property_map_or_empty(request.props)?,
        })
    }
}

impl TryFrom<NodeUpdateRequest> for proto::NodeUpdateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: NodeUpdateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            id: request.id,
            props: Some(request.props.try_into()?),
        })
    }
}

impl From<proto::NodeDeleteRequest> for NodeDeleteRequest {
    fn from(request: proto::NodeDeleteRequest) -> Self {
        Self {
            model: request.model,
            id: request.id,
        }
    }
}

impl From<NodeDeleteRequest> for proto::NodeDeleteRequest {
    fn from(request: NodeDeleteRequest) -> Self {
        Self {
            model: request.model,
            id: request.id,
        }
    }
}

impl TryFrom<proto::NodeFindRequest> for NodeFindRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::NodeFindRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            predicates: convert_proto_vec(request.predicates)?,
            end_predicates: convert_proto_vec(request.end_predicates)?,
            edge_predicates: convert_proto_vec(request.edge_predicates)?,
            traversals: convert_proto_vec(request.traversals)?,
            order: convert_proto_vec(request.order)?,
            limit: request.limit,
            offset: request.offset,
            id: request.id,
            return_mode: request
                .return_mode
                .map(proto_traversal_return)
                .transpose()?,
        })
    }
}

impl TryFrom<NodeFindRequest> for proto::NodeFindRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: NodeFindRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            predicates: request
                .predicates
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
            end_predicates: request
                .end_predicates
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
            edge_predicates: request
                .edge_predicates
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
            traversals: request.traversals.into_iter().map(Into::into).collect(),
            order: request.order.into_iter().map(Into::into).collect(),
            limit: request.limit,
            offset: request.offset,
            id: request.id,
            return_mode: request.return_mode.map(proto_traversal_return_from_service),
        })
    }
}

impl TryFrom<proto::EdgeCreateRequest> for EdgeCreateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::EdgeCreateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            from: request.from,
            to: request.to,
            props: proto_property_map_or_empty(request.props)?,
        })
    }
}

impl TryFrom<EdgeCreateRequest> for proto::EdgeCreateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: EdgeCreateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            from: request.from,
            to: request.to,
            props: Some(request.props.try_into()?),
        })
    }
}

impl TryFrom<proto::EdgeUpdateRequest> for EdgeUpdateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::EdgeUpdateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            id: request.id,
            props: proto_property_map_or_empty(request.props)?,
        })
    }
}

impl TryFrom<EdgeUpdateRequest> for proto::EdgeUpdateRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: EdgeUpdateRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            id: request.id,
            props: Some(request.props.try_into()?),
        })
    }
}

impl From<proto::EdgeDeleteRequest> for EdgeDeleteRequest {
    fn from(request: proto::EdgeDeleteRequest) -> Self {
        Self {
            model: request.model,
            id: request.id,
        }
    }
}

impl From<EdgeDeleteRequest> for proto::EdgeDeleteRequest {
    fn from(request: EdgeDeleteRequest) -> Self {
        Self {
            model: request.model,
            id: request.id,
        }
    }
}

impl TryFrom<proto::EdgeFindRequest> for EdgeFindRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::EdgeFindRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            predicates: convert_proto_vec(request.predicates)?,
            order: convert_proto_vec(request.order)?,
            limit: request.limit,
            offset: request.offset,
            id: request.id,
            from: request.from,
            to: request.to,
        })
    }
}

impl TryFrom<EdgeFindRequest> for proto::EdgeFindRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: EdgeFindRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            predicates: request
                .predicates
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
            order: request.order.into_iter().map(Into::into).collect(),
            limit: request.limit,
            offset: request.offset,
            id: request.id,
            from: request.from,
            to: request.to,
        })
    }
}

impl TryFrom<proto::PropertyMap> for PropertyMap {
    type Error = grm_rs::GrmError;

    fn try_from(map: proto::PropertyMap) -> grm_rs::Result<Self> {
        Ok(Self {
            properties: map
                .properties
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
        })
    }
}

impl TryFrom<PropertyMap> for proto::PropertyMap {
    type Error = grm_rs::GrmError;

    fn try_from(map: PropertyMap) -> grm_rs::Result<Self> {
        Ok(Self {
            properties: map
                .properties
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
        })
    }
}

impl TryFrom<proto::Property> for Property {
    type Error = grm_rs::GrmError;

    fn try_from(property: proto::Property) -> grm_rs::Result<Self> {
        Ok(Self {
            name: property.name,
            value: property
                .value
                .ok_or_else(|| missing_proto_field("Property.value"))?
                .try_into()?,
        })
    }
}

impl TryFrom<Property> for proto::Property {
    type Error = grm_rs::GrmError;

    fn try_from(property: Property) -> grm_rs::Result<Self> {
        Ok(Self {
            name: property.name,
            value: Some(property.value.into()),
        })
    }
}

impl TryFrom<proto::PropertyValue> for PropertyValue {
    type Error = grm_rs::GrmError;

    fn try_from(value: proto::PropertyValue) -> grm_rs::Result<Self> {
        use proto::property_value::Kind;

        match value
            .kind
            .ok_or_else(|| missing_proto_field("PropertyValue.kind"))?
        {
            Kind::StringValue(value) => Ok(Self::String(value)),
            Kind::IntValue(value) => Ok(Self::Int(value)),
            Kind::FloatValue(value) => Ok(Self::Float(value)),
            Kind::BoolValue(value) => Ok(Self::Bool(value)),
            Kind::BytesValue(value) => Ok(Self::Bytes(value)),
            Kind::DecimalValue(value) => Ok(Self::Decimal(value)),
            Kind::DateValue(value) => Ok(Self::Date(value)),
            Kind::DatetimeValue(value) => Ok(Self::DateTime(value)),
            Kind::DurationValue(value) => Ok(Self::Duration(value)),
            Kind::UuidValue(value) => Ok(Self::Uuid(value)),
        }
    }
}

impl From<PropertyValue> for proto::PropertyValue {
    fn from(value: PropertyValue) -> Self {
        use proto::property_value::Kind;

        let kind = match value {
            PropertyValue::String(value) => Kind::StringValue(value),
            PropertyValue::Int(value) => Kind::IntValue(value),
            PropertyValue::Float(value) => Kind::FloatValue(value),
            PropertyValue::Bool(value) => Kind::BoolValue(value),
            PropertyValue::Bytes(value) => Kind::BytesValue(value),
            PropertyValue::Decimal(value) => Kind::DecimalValue(value),
            PropertyValue::Date(value) => Kind::DateValue(value),
            PropertyValue::DateTime(value) => Kind::DatetimeValue(value),
            PropertyValue::Duration(value) => Kind::DurationValue(value),
            PropertyValue::Uuid(value) => Kind::UuidValue(value),
        };
        Self { kind: Some(kind) }
    }
}

impl TryFrom<proto::PropertyPredicate> for PropertyPredicate {
    type Error = grm_rs::GrmError;

    fn try_from(predicate: proto::PropertyPredicate) -> grm_rs::Result<Self> {
        Ok(Self {
            field: predicate.field,
            op: proto_predicate_op(predicate.op)?,
            value: predicate
                .value
                .ok_or_else(|| missing_proto_field("PropertyPredicate.value"))?
                .try_into()?,
        })
    }
}

impl TryFrom<PropertyPredicate> for proto::PropertyPredicate {
    type Error = grm_rs::GrmError;

    fn try_from(predicate: PropertyPredicate) -> grm_rs::Result<Self> {
        Ok(Self {
            field: predicate.field,
            op: proto_predicate_op_from_service(predicate.op),
            value: Some(predicate.value.into()),
        })
    }
}

impl TryFrom<proto::OrderSpec> for OrderSpec {
    type Error = grm_rs::GrmError;

    fn try_from(order: proto::OrderSpec) -> grm_rs::Result<Self> {
        Ok(Self {
            field: order.field,
            direction: proto_order_direction(order.direction)?,
        })
    }
}

impl From<OrderSpec> for proto::OrderSpec {
    fn from(order: OrderSpec) -> Self {
        Self {
            field: order.field,
            direction: proto_order_direction_from_service(order.direction),
        }
    }
}

impl TryFrom<proto::TraversalStep> for TraversalStep {
    type Error = grm_rs::GrmError;

    fn try_from(step: proto::TraversalStep) -> grm_rs::Result<Self> {
        Ok(Self {
            direction: proto_traversal_direction(step.direction)?,
            edge_model: step.edge_model,
            end_model: step.end_model,
        })
    }
}

impl From<TraversalStep> for proto::TraversalStep {
    fn from(step: TraversalStep) -> Self {
        Self {
            direction: proto_traversal_direction_from_service(step.direction),
            edge_model: step.edge_model,
            end_model: step.end_model,
        }
    }
}

impl TryFrom<proto::QueryRequest> for QueryRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::QueryRequest) -> grm_rs::Result<Self> {
        use proto::query_request::Query as ProtoQuery;

        let query = match request
            .query
            .ok_or_else(|| missing_proto_field("QueryRequest.query"))?
        {
            ProtoQuery::NodeFind(shape) => Query::NodeFind(shape.try_into()?),
            ProtoQuery::EdgeFind(shape) => Query::EdgeFind(shape.try_into()?),
            ProtoQuery::Traversal(request) => Query::Traversal(request.try_into()?),
        };
        Ok(Self { query })
    }
}

impl TryFrom<QueryRequest> for proto::QueryRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: QueryRequest) -> grm_rs::Result<Self> {
        use proto::query_request::Query as ProtoQuery;

        let query = match request.query {
            Query::NodeFind(shape) => ProtoQuery::NodeFind(shape.try_into()?),
            Query::EdgeFind(shape) => ProtoQuery::EdgeFind(shape.try_into()?),
            Query::Traversal(request) => ProtoQuery::Traversal(request.try_into()?),
        };
        Ok(Self { query: Some(query) })
    }
}

impl TryFrom<proto::NodeFindShape> for NodeFindShape {
    type Error = grm_rs::GrmError;

    fn try_from(shape: proto::NodeFindShape) -> grm_rs::Result<Self> {
        Ok(Self {
            model: shape.model,
            predicates: convert_proto_vec(shape.predicates)?,
            end_predicates: convert_proto_vec(shape.end_predicates)?,
            edge_predicates: convert_proto_vec(shape.edge_predicates)?,
            traversals: convert_proto_vec(shape.traversals)?,
            order: convert_proto_vec(shape.order)?,
            limit: shape.limit,
            offset: shape.offset,
            id: shape.id,
            return_mode: shape.return_mode.map(proto_traversal_return).transpose()?,
        })
    }
}

impl TryFrom<NodeFindShape> for proto::NodeFindShape {
    type Error = grm_rs::GrmError;

    fn try_from(shape: NodeFindShape) -> grm_rs::Result<Self> {
        Ok(Self {
            model: shape.model,
            predicates: shape
                .predicates
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
            end_predicates: shape
                .end_predicates
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
            edge_predicates: shape
                .edge_predicates
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
            traversals: shape.traversals.into_iter().map(Into::into).collect(),
            order: shape.order.into_iter().map(Into::into).collect(),
            limit: shape.limit,
            offset: shape.offset,
            id: shape.id,
            return_mode: shape.return_mode.map(proto_traversal_return_from_service),
        })
    }
}

impl TryFrom<proto::EdgeFindShape> for EdgeFindShape {
    type Error = grm_rs::GrmError;

    fn try_from(shape: proto::EdgeFindShape) -> grm_rs::Result<Self> {
        Ok(Self {
            model: shape.model,
            predicates: convert_proto_vec(shape.predicates)?,
            order: convert_proto_vec(shape.order)?,
            limit: shape.limit,
            offset: shape.offset,
            id: shape.id,
            from: shape.from,
            to: shape.to,
        })
    }
}

impl TryFrom<EdgeFindShape> for proto::EdgeFindShape {
    type Error = grm_rs::GrmError;

    fn try_from(shape: EdgeFindShape) -> grm_rs::Result<Self> {
        Ok(Self {
            model: shape.model,
            predicates: shape
                .predicates
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
            order: shape.order.into_iter().map(Into::into).collect(),
            limit: shape.limit,
            offset: shape.offset,
            id: shape.id,
            from: shape.from,
            to: shape.to,
        })
    }
}

impl TryFrom<proto::TraversalRequest> for TraversalRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::TraversalRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            root: request
                .root
                .ok_or_else(|| missing_proto_field("TraversalRequest.root"))?
                .try_into()?,
        })
    }
}

impl TryFrom<TraversalRequest> for proto::TraversalRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: TraversalRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            root: Some(request.root.try_into()?),
        })
    }
}

impl TryFrom<proto::ExplainRequest> for ExplainRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::ExplainRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            query: request
                .query
                .ok_or_else(|| missing_proto_field("ExplainRequest.query"))?
                .try_into()?,
        })
    }
}

impl TryFrom<ExplainRequest> for proto::ExplainRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: ExplainRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            query: Some(request.query.try_into()?),
        })
    }
}

impl TryFrom<proto::ProfileRequest> for ProfileRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::ProfileRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            query: request
                .query
                .ok_or_else(|| missing_proto_field("ProfileRequest.query"))?
                .try_into()?,
        })
    }
}

impl TryFrom<ProfileRequest> for proto::ProfileRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: ProfileRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            query: Some(request.query.try_into()?),
        })
    }
}

impl TryFrom<proto::BatchRequest> for BatchRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::BatchRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            atomic: request.atomic,
            allow_deletes: request.allow_deletes,
            response_mode: proto_batch_response_mode(request.response_mode)?,
            ops: convert_proto_vec(request.ops)?,
        })
    }
}

impl TryFrom<BatchRequest> for proto::BatchRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: BatchRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            atomic: request.atomic,
            allow_deletes: request.allow_deletes,
            response_mode: proto_batch_response_mode_from_service(request.response_mode),
            ops: request
                .ops
                .into_iter()
                .map(TryInto::try_into)
                .collect::<grm_rs::Result<Vec<_>>>()?,
        })
    }
}

impl TryFrom<proto::BatchOperation> for BatchOperation {
    type Error = grm_rs::GrmError;

    fn try_from(op: proto::BatchOperation) -> grm_rs::Result<Self> {
        use proto::batch_operation::Op as ProtoOp;

        match op
            .op
            .ok_or_else(|| missing_proto_field("BatchOperation.op"))?
        {
            ProtoOp::SchemaDefineNode(request) => Ok(Self::SchemaDefineNode(request.try_into()?)),
            ProtoOp::SchemaDefineEdge(request) => Ok(Self::SchemaDefineEdge(request.try_into()?)),
            ProtoOp::NodeCreate(request) => Ok(Self::NodeCreate(request.try_into()?)),
            ProtoOp::NodeUpdate(request) => Ok(Self::NodeUpdate(request.try_into()?)),
            ProtoOp::NodeDelete(request) => Ok(Self::NodeDelete(request.into())),
            ProtoOp::EdgeCreate(request) => Ok(Self::EdgeCreate(request.try_into()?)),
            ProtoOp::EdgeUpdate(request) => Ok(Self::EdgeUpdate(request.try_into()?)),
            ProtoOp::EdgeDelete(request) => Ok(Self::EdgeDelete(request.into())),
        }
    }
}

impl TryFrom<BatchOperation> for proto::BatchOperation {
    type Error = grm_rs::GrmError;

    fn try_from(op: BatchOperation) -> grm_rs::Result<Self> {
        use proto::batch_operation::Op;

        let op = match op {
            BatchOperation::SchemaDefineNode(request) => Op::SchemaDefineNode(request.try_into()?),
            BatchOperation::SchemaDefineEdge(request) => Op::SchemaDefineEdge(request.try_into()?),
            BatchOperation::NodeCreate(request) => Op::NodeCreate(request.try_into()?),
            BatchOperation::NodeUpdate(request) => Op::NodeUpdate(request.try_into()?),
            BatchOperation::NodeDelete(request) => Op::NodeDelete(request.into()),
            BatchOperation::EdgeCreate(request) => Op::EdgeCreate(request.try_into()?),
            BatchOperation::EdgeUpdate(request) => Op::EdgeUpdate(request.try_into()?),
            BatchOperation::EdgeDelete(request) => Op::EdgeDelete(request.into()),
        };
        Ok(Self { op: Some(op) })
    }
}

impl TryFrom<proto::BatchNodeCreate> for BatchNodeCreate {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::BatchNodeCreate) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            props: proto_property_map_or_empty(request.props)?,
            local_ref: request.local_ref,
        })
    }
}

impl TryFrom<BatchNodeCreate> for proto::BatchNodeCreate {
    type Error = grm_rs::GrmError;

    fn try_from(request: BatchNodeCreate) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            props: Some(request.props.try_into()?),
            local_ref: request.local_ref,
        })
    }
}

impl TryFrom<proto::BatchEdgeCreate> for BatchEdgeCreate {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::BatchEdgeCreate) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            from: request
                .from
                .ok_or_else(|| missing_proto_field("BatchEdgeCreate.from"))?
                .try_into()?,
            to: request
                .to
                .ok_or_else(|| missing_proto_field("BatchEdgeCreate.to"))?
                .try_into()?,
            props: proto_property_map_or_empty(request.props)?,
        })
    }
}

impl TryFrom<BatchEdgeCreate> for proto::BatchEdgeCreate {
    type Error = grm_rs::GrmError;

    fn try_from(request: BatchEdgeCreate) -> grm_rs::Result<Self> {
        Ok(Self {
            model: request.model,
            from: Some(request.from.into()),
            to: Some(request.to.into()),
            props: Some(request.props.try_into()?),
        })
    }
}

impl TryFrom<proto::BatchEndpoint> for BatchEndpoint {
    type Error = grm_rs::GrmError;

    fn try_from(endpoint: proto::BatchEndpoint) -> grm_rs::Result<Self> {
        use proto::batch_endpoint::Endpoint;

        match endpoint
            .endpoint
            .ok_or_else(|| missing_proto_field("BatchEndpoint.endpoint"))?
        {
            Endpoint::Id(id) => Ok(Self::Id(id)),
            Endpoint::LocalRef(local_ref) => Ok(Self::LocalRef(local_ref)),
        }
    }
}

impl From<BatchEndpoint> for proto::BatchEndpoint {
    fn from(endpoint: BatchEndpoint) -> Self {
        use proto::batch_endpoint::Endpoint;

        Self {
            endpoint: Some(match endpoint {
                BatchEndpoint::Id(id) => Endpoint::Id(id),
                BatchEndpoint::LocalRef(local_ref) => Endpoint::LocalRef(local_ref),
            }),
        }
    }
}

impl TryFrom<proto::SaveRequest> for SaveRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::SaveRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            format: proto_durability_format(request.format)?,
            requested_snapshot_id: request.requested_snapshot_id,
        })
    }
}

impl TryFrom<proto::LoadRequest> for LoadRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::LoadRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            format: proto_durability_format(request.format)?,
            snapshot: request
                .snapshot
                .ok_or_else(|| missing_proto_field("LoadRequest.snapshot"))?
                .into(),
        })
    }
}

impl From<proto::SnapshotHandle> for SnapshotHandle {
    fn from(snapshot: proto::SnapshotHandle) -> Self {
        Self {
            id: snapshot.id,
            etag: snapshot.etag,
        }
    }
}

impl From<SnapshotHandle> for proto::SnapshotHandle {
    fn from(snapshot: SnapshotHandle) -> Self {
        Self {
            id: snapshot.id,
            etag: snapshot.etag,
        }
    }
}

impl TryFrom<proto::ExportRequest> for ExportRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::ExportRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            snapshot: request
                .snapshot
                .ok_or_else(|| missing_proto_field("ExportRequest.snapshot"))?
                .into(),
        })
    }
}

impl TryFrom<proto::ImportRequest> for ImportRequest {
    type Error = grm_rs::GrmError;

    fn try_from(request: proto::ImportRequest) -> grm_rs::Result<Self> {
        Ok(Self {
            document: request.document,
            format: proto_durability_format(request.format)?,
        })
    }
}

impl From<proto::IndexListRequest> for IndexListRequest {
    fn from(_: proto::IndexListRequest) -> Self {
        Self {}
    }
}

impl From<proto::SummaryRequest> for SummaryRequest {
    fn from(_: proto::SummaryRequest) -> Self {
        Self {}
    }
}

fn convert_fields(fields: Vec<FieldSpec>) -> grm_rs::Result<Vec<grm_rs::FieldSpec>> {
    fields.into_iter().map(TryInto::try_into).collect()
}

fn convert_proto_vec<T, U>(values: Vec<T>) -> grm_rs::Result<Vec<U>>
where
    U: TryFrom<T, Error = grm_rs::GrmError>,
{
    values.into_iter().map(TryInto::try_into).collect()
}

fn proto_runtime_request_from_service_request(
    request: ServiceRequest,
) -> grm_rs::Result<proto::runtime_request::Request> {
    use proto::runtime_request::Request as ProtoRequest;

    Ok(match request {
        ServiceRequest::DefineNode(request) => ProtoRequest::DefineNode(request.try_into()?),
        ServiceRequest::DefineEdge(request) => ProtoRequest::DefineEdge(request.try_into()?),
        ServiceRequest::SchemaList(_) => ProtoRequest::SchemaList(proto::SchemaListRequest {}),
        ServiceRequest::CreateNode(request) => ProtoRequest::CreateNode(request.try_into()?),
        ServiceRequest::UpdateNode(request) => ProtoRequest::UpdateNode(request.try_into()?),
        ServiceRequest::DeleteNode(request) => ProtoRequest::DeleteNode(request.into()),
        ServiceRequest::FindNodes(request) => ProtoRequest::FindNodes(request.try_into()?),
        ServiceRequest::CreateEdge(request) => ProtoRequest::CreateEdge(request.try_into()?),
        ServiceRequest::UpdateEdge(request) => ProtoRequest::UpdateEdge(request.try_into()?),
        ServiceRequest::DeleteEdge(request) => ProtoRequest::DeleteEdge(request.into()),
        ServiceRequest::FindEdges(request) => ProtoRequest::FindEdges(request.try_into()?),
        ServiceRequest::Explain(request) => ProtoRequest::Explain(request.try_into()?),
        ServiceRequest::Profile(request) => ProtoRequest::Profile(request.try_into()?),
        ServiceRequest::ApplyBatch(request) => ProtoRequest::ApplyBatch(request.try_into()?),
        ServiceRequest::Summary(_) => ProtoRequest::Summary(proto::SummaryRequest {}),
        ServiceRequest::Select(request) => ProtoRequest::Select(request.try_into()?),
        ServiceRequest::Query(_)
        | ServiceRequest::Save(_)
        | ServiceRequest::Load(_)
        | ServiceRequest::Export(_)
        | ServiceRequest::Import(_)
        | ServiceRequest::IndexList(_) => {
            return Err(grm_rs::GrmError::NotSupported(
                "GrpcWorkspaceClient ergonomic helpers currently support schema/CRUD/find/select/explain/profile/batch/summary through ExecuteWorkspace",
            ));
        }
    })
}

fn proto_runtime_response(
    response: grm_rs::RuntimeResponse,
    durable_ops: &[grm_rs::DurableOperation],
) -> grm_rs::Result<proto::RuntimeResponse> {
    use proto::runtime_response::Response as ProtoResponse;

    let response = match response {
        grm_rs::RuntimeResponse::Schema(grm_rs::SchemaResponse::DefineNode(model)) => {
            ProtoResponse::DefineNode(proto::DefineNodeResponse {
                model: Some(proto_node_model(model)?),
                durability: Some(proto_durable_mutation_outcome(durable_ops)?),
            })
        }
        grm_rs::RuntimeResponse::Schema(grm_rs::SchemaResponse::DefineEdge(model)) => {
            ProtoResponse::DefineEdge(proto::DefineEdgeResponse {
                model: Some(proto_edge_model(model)?),
                durability: Some(proto_durable_mutation_outcome(durable_ops)?),
            })
        }
        grm_rs::RuntimeResponse::Schema(grm_rs::SchemaResponse::List(schema)) => {
            ProtoResponse::SchemaList(proto::SchemaListResponse {
                node_models: schema
                    .node_models
                    .into_iter()
                    .map(proto_node_model)
                    .collect::<grm_rs::Result<Vec<_>>>()?,
                edge_models: schema
                    .edge_models
                    .into_iter()
                    .map(proto_edge_model)
                    .collect::<grm_rs::Result<Vec<_>>>()?,
                backend_id_type: proto_id_type(schema.backend_id_type)?,
            })
        }
        grm_rs::RuntimeResponse::Node(grm_rs::NodeResponse::Create(node)) => {
            ProtoResponse::CreateNode(proto::NodeCreateResponse {
                node: Some(proto_stored_node(node)?),
                durability: Some(proto_durable_mutation_outcome(durable_ops)?),
            })
        }
        grm_rs::RuntimeResponse::Node(grm_rs::NodeResponse::Update(node)) => {
            ProtoResponse::UpdateNode(proto::NodeUpdateResponse {
                node: Some(proto_stored_node(node)?),
                durability: Some(proto_durable_mutation_outcome(durable_ops)?),
            })
        }
        grm_rs::RuntimeResponse::Node(grm_rs::NodeResponse::Delete(deleted)) => {
            ProtoResponse::DeleteNode(proto::NodeDeleteResponse {
                deleted: Some(proto_delete_result(deleted)),
                durability: Some(proto_durable_mutation_outcome(durable_ops)?),
            })
        }
        grm_rs::RuntimeResponse::Node(grm_rs::NodeResponse::Find(found)) => {
            ProtoResponse::FindNodes(proto::NodeFindResponse {
                model: found.model,
                nodes: found
                    .nodes
                    .into_iter()
                    .map(proto_stored_node)
                    .collect::<grm_rs::Result<Vec<_>>>()?,
                edges: found
                    .edges
                    .into_iter()
                    .map(proto_stored_edge)
                    .collect::<grm_rs::Result<Vec<_>>>()?,
            })
        }
        grm_rs::RuntimeResponse::Edge(grm_rs::EdgeResponse::Create(edge)) => {
            ProtoResponse::CreateEdge(proto::EdgeCreateResponse {
                edge: Some(proto_stored_edge(edge)?),
                durability: Some(proto_durable_mutation_outcome(durable_ops)?),
            })
        }
        grm_rs::RuntimeResponse::Edge(grm_rs::EdgeResponse::Update(edge)) => {
            ProtoResponse::UpdateEdge(proto::EdgeUpdateResponse {
                edge: Some(proto_stored_edge(edge)?),
                durability: Some(proto_durable_mutation_outcome(durable_ops)?),
            })
        }
        grm_rs::RuntimeResponse::Edge(grm_rs::EdgeResponse::Delete(deleted)) => {
            ProtoResponse::DeleteEdge(proto::EdgeDeleteResponse {
                deleted: Some(proto_delete_result(deleted)),
                durability: Some(proto_durable_mutation_outcome(durable_ops)?),
            })
        }
        grm_rs::RuntimeResponse::Edge(grm_rs::EdgeResponse::Find(found)) => {
            ProtoResponse::FindEdges(proto::EdgeFindResponse {
                model: found.model,
                edges: found
                    .edges
                    .into_iter()
                    .map(proto_stored_edge)
                    .collect::<grm_rs::Result<Vec<_>>>()?,
            })
        }
        grm_rs::RuntimeResponse::Explain(explain) => {
            ProtoResponse::Explain(proto_explain_response(&explain)?)
        }
        grm_rs::RuntimeResponse::Profile(profile) => {
            ProtoResponse::Profile(proto_profile_response(&profile)?)
        }
        grm_rs::RuntimeResponse::Batch(batch) => {
            ProtoResponse::ApplyBatch(proto_batch_response(batch, durable_ops)?)
        }
        grm_rs::RuntimeResponse::Summary(summary) => {
            ProtoResponse::Summary(proto_summary_response(summary)?)
        }
        grm_rs::RuntimeResponse::Select(selected) => {
            ProtoResponse::Select(select::proto_select_response(selected)?)
        }
    };

    Ok(proto::RuntimeResponse {
        response: Some(response),
    })
}

fn proto_node_model(model: grm_rs::RuntimeNodeModel) -> grm_rs::Result<proto::NodeModel> {
    Ok(proto::NodeModel {
        name: model.name,
        label: model.label,
        id_field_name: model.id_field_name,
        id_type: proto_id_type(model.id_type)?,
        fields: model
            .fields
            .into_iter()
            .map(proto_field_spec)
            .collect::<Vec<_>>(),
    })
}

fn proto_edge_model(model: grm_rs::RuntimeRelModel) -> grm_rs::Result<proto::EdgeModel> {
    Ok(proto::EdgeModel {
        name: model.name,
        rel_type: model.rel_type,
        from_model: model.from_model,
        to_model: model.to_model,
        id_field_name: model.id_field_name,
        id_type: proto_id_type(model.id_type)?,
        fields: model
            .fields
            .into_iter()
            .map(proto_field_spec)
            .collect::<Vec<_>>(),
    })
}

fn proto_field_spec(field: grm_rs::RuntimeField) -> proto::FieldSpec {
    proto::FieldSpec {
        name: field.name,
        value_type: proto_field_value_type_from_runtime(field.value_type),
        required: field.required,
    }
}

fn proto_stored_node(node: grm_rs::StoredNode) -> grm_rs::Result<proto::StoredNode> {
    Ok(proto::StoredNode {
        id: node.id,
        labels: node.labels,
        props: Some(proto_property_map(node.props)?),
    })
}

fn proto_stored_edge(edge: grm_rs::StoredRel) -> grm_rs::Result<proto::StoredEdge> {
    Ok(proto::StoredEdge {
        id: edge.id,
        rel_type: edge.rel_type,
        from: edge.from,
        to: edge.to,
        props: Some(proto_property_map(edge.props)?),
    })
}

fn proto_property_map(
    props: std::collections::BTreeMap<String, Value>,
) -> grm_rs::Result<proto::PropertyMap> {
    Ok(proto::PropertyMap {
        properties: props
            .into_iter()
            .map(|(name, value)| {
                Ok(proto::Property {
                    name,
                    value: Some(proto_property_value(value)?),
                })
            })
            .collect::<grm_rs::Result<Vec<_>>>()?,
    })
}

fn proto_property_value(value: Value) -> grm_rs::Result<proto::PropertyValue> {
    use proto::property_value::Kind;

    let kind = match value {
        Value::String(value) => Kind::StringValue(value),
        Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                Kind::IntValue(value)
            } else if let Some(value) = value.as_f64() {
                Kind::FloatValue(value)
            } else {
                return Err(grm_rs::GrmError::Constraint(
                    "numeric property value cannot be represented in service proto".into(),
                ));
            }
        }
        Value::Bool(value) => Kind::BoolValue(value),
        Value::Object(_) if grm_rs::typed_value_kind(&value) == Some("bytes") => {
            let raw = grm_rs::typed_value_payload(&value).ok_or_else(|| {
                grm_rs::GrmError::Constraint("invalid typed bytes property value".into())
            })?;
            Kind::BytesValue(
                base64::engine::general_purpose::STANDARD
                    .decode(raw)
                    .map_err(|_| {
                        grm_rs::GrmError::Constraint("invalid typed bytes property value".into())
                    })?,
            )
        }
        Value::Object(_) if grm_rs::typed_value_kind(&value) == Some("decimal") => {
            Kind::DecimalValue(
                grm_rs::typed_value_payload(&value)
                    .unwrap_or_default()
                    .into(),
            )
        }
        Value::Object(_) if grm_rs::typed_value_kind(&value) == Some("date") => Kind::DateValue(
            grm_rs::typed_value_payload(&value)
                .unwrap_or_default()
                .into(),
        ),
        Value::Object(_) if grm_rs::typed_value_kind(&value) == Some("datetime") => {
            Kind::DatetimeValue(
                grm_rs::typed_value_payload(&value)
                    .unwrap_or_default()
                    .into(),
            )
        }
        Value::Object(_) if grm_rs::typed_value_kind(&value) == Some("duration") => {
            Kind::DurationValue(
                grm_rs::typed_value_payload(&value)
                    .unwrap_or_default()
                    .into(),
            )
        }
        Value::Object(_) if grm_rs::typed_value_kind(&value) == Some("uuid") => Kind::UuidValue(
            grm_rs::typed_value_payload(&value)
                .unwrap_or_default()
                .into(),
        ),
        Value::Null | Value::Array(_) | Value::Object(_) => {
            return Err(grm_rs::GrmError::Constraint(
                "property value cannot be represented in service proto".into(),
            ));
        }
    };

    Ok(proto::PropertyValue { kind: Some(kind) })
}

fn proto_delete_result(deleted: grm_rs::RuntimeDelete) -> proto::DeleteResult {
    proto::DeleteResult {
        model: deleted.model,
        id: deleted.id,
    }
}

fn proto_summary_response(
    summary: grm_rs::RuntimeSummaryResponse,
) -> grm_rs::Result<proto::SummaryResponse> {
    Ok(proto::SummaryResponse {
        node_count: summary.node_count,
        edge_count: summary.edge_count,
        node_model_count: summary.node_model_count,
        edge_model_count: summary.edge_model_count,
        backend: summary.backend,
        node_counts: summary
            .node_counts
            .into_iter()
            .map(proto_model_count)
            .collect(),
        edge_counts: summary
            .edge_counts
            .into_iter()
            .map(proto_model_count)
            .collect(),
    })
}

fn proto_model_count(count: grm_rs::RuntimeModelCount) -> proto::ModelCount {
    proto::ModelCount {
        model: count.model,
        count: count.count,
    }
}

fn proto_durable_mutation_outcome(
    durable_ops: &[grm_rs::DurableOperation],
) -> grm_rs::Result<proto::DurableMutationOutcome> {
    Ok(proto::DurableMutationOutcome {
        durable_ops: durable_ops
            .iter()
            .cloned()
            .map(proto_durable_operation)
            .collect::<grm_rs::Result<Vec<_>>>()?,
        durable_op_count: durable_ops.len().try_into().map_err(|_| {
            grm_rs::GrmError::Constraint("durable operation count is too large".into())
        })?,
        has_durable_mutation: !durable_ops.is_empty(),
    })
}

fn proto_durable_operation(
    op: grm_rs::DurableOperation,
) -> grm_rs::Result<proto::DurableOperation> {
    use proto::durable_operation::Operation;

    let operation = match op {
        grm_rs::DurableOperation::RegisterNodeModel { model } => {
            Operation::RegisterNodeModel(proto_node_model(model)?)
        }
        grm_rs::DurableOperation::RegisterRelModel { model } => {
            Operation::RegisterEdgeModel(proto_edge_model(model)?)
        }
        grm_rs::DurableOperation::UpsertNode { node } => {
            Operation::UpsertNode(proto_stored_node(node)?)
        }
        grm_rs::DurableOperation::DeleteNode { id } => Operation::DeleteNodeId(id),
        grm_rs::DurableOperation::UpsertRel { rel } => {
            Operation::UpsertEdge(proto_stored_edge(rel)?)
        }
        grm_rs::DurableOperation::DeleteRel { id } => Operation::DeleteEdgeId(id),
        grm_rs::DurableOperation::Batch { ops } => Operation::Batch(proto::DurableOperationBatch {
            ops: ops
                .into_iter()
                .map(proto_durable_operation)
                .collect::<grm_rs::Result<Vec<_>>>()?,
        }),
    };

    Ok(proto::DurableOperation {
        operation: Some(operation),
    })
}

fn proto_batch_response(
    batch: grm_rs::RuntimeBatchResponse,
    durable_ops: &[grm_rs::DurableOperation],
) -> grm_rs::Result<proto::BatchResponse> {
    Ok(proto::BatchResponse {
        applied: json_bool(&batch.value, "applied"),
        atomic: json_bool(&batch.value, "atomic"),
        operation_count: json_u32(&batch.value, "operation_count")?,
        counts: proto_batch_counts(&batch.value)?,
        errors: json_array(&batch.value, "errors")
            .iter()
            .map(proto_batch_error)
            .collect::<grm_rs::Result<Vec<_>>>()?,
        ids: json_array(&batch.value, "ids")
            .iter()
            .map(proto_batch_applied_id)
            .collect::<grm_rs::Result<Vec<_>>>()?,
        durability: Some(proto_durable_mutation_outcome(durable_ops)?),
    })
}

fn proto_batch_counts(value: &Value) -> grm_rs::Result<Vec<proto::BatchCount>> {
    let Some(counts) = value.get("counts") else {
        return Ok(Vec::new());
    };
    let Some(counts) = counts.as_object() else {
        return Err(grm_rs::GrmError::Constraint(
            "batch counts must be an object keyed by operation and model".into(),
        ));
    };

    let mut proto_counts = Vec::new();
    for (op, models) in counts {
        let Some(models) = models.as_object() else {
            return Err(grm_rs::GrmError::Constraint(format!(
                "batch counts for operation '{op}' must be an object keyed by model"
            )));
        };
        for (model, count) in models {
            let count = count.as_u64().ok_or_else(|| {
                grm_rs::GrmError::Constraint(format!(
                    "batch count for {op}/{model} must be an unsigned integer"
                ))
            })?;
            proto_counts.push(proto::BatchCount {
                op: op.clone(),
                model: model.clone(),
                count: count.try_into().map_err(|_| {
                    grm_rs::GrmError::Constraint(format!(
                        "batch count for {op}/{model} is too large"
                    ))
                })?,
            });
        }
    }
    Ok(proto_counts)
}

fn proto_batch_error(value: &Value) -> grm_rs::Result<proto::BatchError> {
    Ok(proto::BatchError {
        index: json_u32(value, "index")?,
        message: json_string(value, "message"),
        recovery_hint: value
            .get("recovery_hint")
            .or_else(|| value.get("recovery"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

fn proto_batch_applied_id(value: &Value) -> grm_rs::Result<proto::BatchAppliedId> {
    Ok(proto::BatchAppliedId {
        op: json_string(value, "op"),
        model: json_string(value, "model"),
        id: value.get("id").and_then(Value::as_i64).unwrap_or_default(),
        local_ref: value
            .get("ref")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
    })
}

fn json_array<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn json_bool(value: &Value, field: &str) -> bool {
    value
        .get(field)
        .and_then(Value::as_bool)
        .unwrap_or_default()
}

fn json_string(value: &Value, field: &str) -> String {
    value
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn json_u32(value: &Value, field: &str) -> grm_rs::Result<u32> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .unwrap_or_default()
        .try_into()
        .map_err(|_| grm_rs::GrmError::Constraint(format!("{field} is too large")))
}

fn proto_explain_response(value: &Value) -> grm_rs::Result<proto::ExplainResponse> {
    let plan = value
        .get("plan")
        .ok_or_else(|| grm_rs::GrmError::Constraint("explain response is missing plan".into()))?;
    Ok(proto::ExplainResponse {
        plan_kind: value
            .get("command")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| json_string(plan, "kind")),
        steps: json_string_array(plan, "steps")?,
        indexes: plan_indexes(plan)?,
    })
}

fn proto_profile_response(value: &Value) -> grm_rs::Result<proto::ProfileResponse> {
    Ok(proto::ProfileResponse {
        plan: Some(proto_explain_response(value)?),
        row_count: required_json_u64(value, "result_rows")?,
        elapsed_micros: required_json_u64(
            value.get("elapsed").ok_or_else(|| {
                grm_rs::GrmError::Constraint("profile response is missing elapsed".into())
            })?,
            "micros",
        )?,
    })
}

fn required_json_u64(value: &Value, field: &str) -> grm_rs::Result<u64> {
    value.get(field).and_then(Value::as_u64).ok_or_else(|| {
        grm_rs::GrmError::Constraint(format!(
            "profile response field '{field}' must be an unsigned integer"
        ))
    })
}

fn json_string_array(value: &Value, field: &str) -> grm_rs::Result<Vec<String>> {
    let Some(values) = value.get(field) else {
        return Ok(Vec::new());
    };
    let Some(values) = values.as_array() else {
        return Err(grm_rs::GrmError::Constraint(format!(
            "{field} must be an array"
        )));
    };
    values
        .iter()
        .map(|value| {
            value.as_str().map(ToOwned::to_owned).ok_or_else(|| {
                grm_rs::GrmError::Constraint(format!("{field} must contain only strings"))
            })
        })
        .collect()
}

fn plan_indexes(plan: &Value) -> grm_rs::Result<Vec<String>> {
    let mut indexes = Vec::new();
    for detail in json_array(plan, "details") {
        if let Some(index) = detail.get("index").and_then(Value::as_str) {
            push_unique(&mut indexes, index);
        }
        for index in json_string_array(detail, "indexes")? {
            push_unique(&mut indexes, &index);
        }
    }
    Ok(indexes)
}

fn push_unique(values: &mut Vec<String>, value: &str) {
    if !values.iter().any(|existing| existing == value) {
        values.push(value.to_string());
    }
}

fn proto_property_map_or_empty(map: Option<proto::PropertyMap>) -> grm_rs::Result<PropertyMap> {
    map.map(TryInto::try_into).transpose().map(|map| {
        map.unwrap_or(PropertyMap {
            properties: Vec::new(),
        })
    })
}

fn service_fields_to_batch_fields(
    fields: Vec<FieldSpec>,
) -> grm_rs::Result<Vec<grm_rs::SessionBatchFieldParam>> {
    fields
        .into_iter()
        .map(|field| {
            Ok(grm_rs::SessionBatchFieldParam {
                name: field.name,
                value_type: field_value_type_keyword(field.value_type)?.to_string(),
                required: field.required,
            })
        })
        .collect()
}

fn batch_fields_to_service_fields(
    fields: Vec<grm_rs::SessionBatchFieldParam>,
) -> grm_rs::Result<Vec<FieldSpec>> {
    fields
        .into_iter()
        .map(|field| {
            Ok(FieldSpec {
                name: field.name,
                value_type: match field.value_type.as_str() {
                    "string" => FieldValueType::String,
                    "int" => FieldValueType::Int,
                    "float" => FieldValueType::Float,
                    "bool" => FieldValueType::Bool,
                    "bytes" => FieldValueType::Bytes,
                    "decimal" => FieldValueType::Decimal,
                    "date" => FieldValueType::Date,
                    "datetime" => FieldValueType::DateTime,
                    "duration" => FieldValueType::Duration,
                    "uuid" => FieldValueType::Uuid,
                    other => {
                        return Err(grm_rs::GrmError::Constraint(format!(
                            "unsupported field type '{other}'; expected string, int, float, bool, bytes, decimal, date, datetime, duration, or uuid"
                        )));
                    }
                },
                required: field.required,
            })
        })
        .collect()
}

fn node_find_shape_to_runtime(shape: NodeFindShape) -> grm_rs::Result<grm_rs::NodeFindRequest> {
    Ok(grm_rs::NodeFindRequest {
        model: shape.model,
        predicates: shape
            .predicates
            .into_iter()
            .map(TryInto::try_into)
            .collect::<grm_rs::Result<Vec<_>>>()?,
        end_predicates: shape
            .end_predicates
            .into_iter()
            .map(TryInto::try_into)
            .collect::<grm_rs::Result<Vec<_>>>()?,
        edge_predicates: shape
            .edge_predicates
            .into_iter()
            .map(TryInto::try_into)
            .collect::<grm_rs::Result<Vec<_>>>()?,
        traversals: shape.traversals.into_iter().map(Into::into).collect(),
        order: shape.order.into_iter().map(Into::into).collect(),
        limit: convert_u64_option_to_usize(shape.limit, "limit")?,
        offset: convert_u64_option_to_usize(shape.offset, "offset")?,
        id: shape.id,
        return_mode: shape.return_mode.map(Into::into),
    })
}

fn edge_find_shape_to_runtime(shape: EdgeFindShape) -> grm_rs::Result<grm_rs::EdgeFindRequest> {
    Ok(grm_rs::EdgeFindRequest {
        model: shape.model,
        predicates: shape
            .predicates
            .into_iter()
            .map(TryInto::try_into)
            .collect::<grm_rs::Result<Vec<_>>>()?,
        order: shape.order.into_iter().map(Into::into).collect(),
        limit: convert_u64_option_to_usize(shape.limit, "limit")?,
        offset: convert_u64_option_to_usize(shape.offset, "offset")?,
        id: shape.id,
        from: shape.from,
        to: shape.to,
    })
}

fn convert_u64_option_to_usize(value: Option<u64>, field: &str) -> grm_rs::Result<Option<usize>> {
    value
        .map(|value| {
            usize::try_from(value)
                .map_err(|_| grm_rs::GrmError::Constraint(format!("{field} is too large")))
        })
        .transpose()
}

fn usize_to_u64(value: usize) -> grm_rs::Result<u64> {
    value
        .try_into()
        .map_err(|_| grm_rs::GrmError::Constraint("value is too large for u64".into()))
}

fn field_value_type_keyword(value_type: FieldValueType) -> grm_rs::Result<&'static str> {
    match value_type {
        FieldValueType::Unspecified => Err(grm_rs::GrmError::Constraint(
            "field value type must be specified".into(),
        )),
        FieldValueType::String => Ok("string"),
        FieldValueType::Int => Ok("int"),
        FieldValueType::Float => Ok("float"),
        FieldValueType::Bool => Ok("bool"),
        FieldValueType::Bytes => Ok("bytes"),
        FieldValueType::Decimal => Ok("decimal"),
        FieldValueType::Date => Ok("date"),
        FieldValueType::DateTime => Ok("datetime"),
        FieldValueType::Duration => Ok("duration"),
        FieldValueType::Uuid => Ok("uuid"),
    }
}

fn required_client<T>(value: Option<T>, field: &'static str) -> GrpcWorkspaceClientResult<T> {
    value.ok_or(GrpcWorkspaceClientError::MissingField(field))
}

/// The schema a service returned, as the runtime's own types. A client that
/// speaks the protocol directly uses it to type command text before sending a
/// request, as [`GrpcWorkspaceClient::schema_list`] callers do.
pub fn runtime_schema_list_from_proto(
    response: proto::SchemaListResponse,
) -> GrpcWorkspaceClientResult<grm_rs::RuntimeSchemaListResponse> {
    Ok(grm_rs::RuntimeSchemaListResponse {
        node_models: response
            .node_models
            .into_iter()
            .map(runtime_node_model_from_proto)
            .collect::<GrpcWorkspaceClientResult<Vec<_>>>()?,
        edge_models: response
            .edge_models
            .into_iter()
            .map(runtime_edge_model_from_proto)
            .collect::<GrpcWorkspaceClientResult<Vec<_>>>()?,
        backend_id_type: backend_id_type_from_proto(response.backend_id_type)?,
    })
}

fn runtime_node_model_from_proto(
    model: proto::NodeModel,
) -> GrpcWorkspaceClientResult<grm_rs::RuntimeNodeModel> {
    let fields = model
        .fields
        .into_iter()
        .map(runtime_field_from_proto)
        .collect::<GrpcWorkspaceClientResult<Vec<_>>>()?;
    grm_rs::RuntimeNodeModel::new(
        &model.name,
        &model.id_field_name,
        backend_id_type_from_proto(model.id_type)?,
        fields,
    )
    .map_err(GrpcWorkspaceClientError::Runtime)
}

fn runtime_edge_model_from_proto(
    model: proto::EdgeModel,
) -> GrpcWorkspaceClientResult<grm_rs::RuntimeRelModel> {
    let fields = model
        .fields
        .into_iter()
        .map(runtime_field_from_proto)
        .collect::<GrpcWorkspaceClientResult<Vec<_>>>()?;
    grm_rs::RuntimeRelModel::new(
        &model.name,
        &model.from_model,
        &model.to_model,
        &model.id_field_name,
        backend_id_type_from_proto(model.id_type)?,
        fields,
    )
    .map_err(GrpcWorkspaceClientError::Runtime)
}

fn runtime_field_from_proto(
    field: proto::FieldSpec,
) -> GrpcWorkspaceClientResult<grm_rs::RuntimeField> {
    Ok(grm_rs::RuntimeField {
        name: field.name,
        value_type: runtime_value_type_from_proto(field.value_type)?,
        required: field.required,
    })
}

fn runtime_summary_from_proto(
    response: proto::SummaryResponse,
) -> GrpcWorkspaceClientResult<grm_rs::RuntimeSummaryResponse> {
    if response.node_model_count != response.node_counts.len() as u64 {
        return Err(GrpcWorkspaceClientError::Runtime(
            grm_rs::GrmError::Constraint(
                "summary response omitted node model count metadata".into(),
            ),
        ));
    }
    if response.edge_model_count != response.edge_counts.len() as u64 {
        return Err(GrpcWorkspaceClientError::Runtime(
            grm_rs::GrmError::Constraint(
                "summary response omitted edge model count metadata".into(),
            ),
        ));
    }
    Ok(grm_rs::RuntimeSummaryResponse {
        node_count: response.node_count,
        edge_count: response.edge_count,
        node_model_count: response.node_model_count,
        edge_model_count: response.edge_model_count,
        backend: response.backend,
        node_counts: response
            .node_counts
            .into_iter()
            .map(runtime_model_count_from_proto)
            .collect(),
        edge_counts: response
            .edge_counts
            .into_iter()
            .map(runtime_model_count_from_proto)
            .collect(),
    })
}

fn runtime_model_count_from_proto(count: proto::ModelCount) -> grm_rs::RuntimeModelCount {
    grm_rs::RuntimeModelCount {
        model: count.model,
        count: count.count,
    }
}

fn backend_id_type_from_proto(value: i32) -> GrpcWorkspaceClientResult<grm_rs::BackendIdType> {
    match proto::IdType::try_from(value).ok() {
        Some(proto::IdType::Int64) => Ok(grm_rs::BackendIdType::Int64),
        _ => Err(GrpcWorkspaceClientError::Runtime(
            grm_rs::GrmError::Constraint(format!("unknown IdType enum value {value}")),
        )),
    }
}

fn runtime_value_type_from_proto(
    value: i32,
) -> GrpcWorkspaceClientResult<grm_rs::RuntimeValueType> {
    match proto::FieldValueType::try_from(value).ok() {
        Some(proto::FieldValueType::String) => Ok(grm_rs::RuntimeValueType::String),
        Some(proto::FieldValueType::Int) => Ok(grm_rs::RuntimeValueType::Int),
        Some(proto::FieldValueType::Float) => Ok(grm_rs::RuntimeValueType::Float),
        Some(proto::FieldValueType::Bool) => Ok(grm_rs::RuntimeValueType::Bool),
        Some(proto::FieldValueType::Bytes) => Ok(grm_rs::RuntimeValueType::Bytes),
        Some(proto::FieldValueType::Decimal) => Ok(grm_rs::RuntimeValueType::Decimal),
        Some(proto::FieldValueType::Date) => Ok(grm_rs::RuntimeValueType::Date),
        Some(proto::FieldValueType::Datetime) => Ok(grm_rs::RuntimeValueType::DateTime),
        Some(proto::FieldValueType::Duration) => Ok(grm_rs::RuntimeValueType::Duration),
        Some(proto::FieldValueType::Uuid) => Ok(grm_rs::RuntimeValueType::Uuid),
        _ => Err(GrpcWorkspaceClientError::Runtime(
            grm_rs::GrmError::Constraint(format!("unknown FieldValueType enum value {value}")),
        )),
    }
}

fn stored_node_from_proto(
    node: proto::StoredNode,
) -> GrpcWorkspaceClientResult<grm_rs::StoredNode> {
    Ok(grm_rs::StoredNode {
        id: node.id,
        labels: node.labels,
        props: proto_property_map_or_empty(node.props)?.try_into()?,
    })
}

fn stored_edge_from_proto(edge: proto::StoredEdge) -> GrpcWorkspaceClientResult<grm_rs::StoredRel> {
    Ok(grm_rs::StoredRel {
        id: edge.id,
        rel_type: edge.rel_type,
        from: edge.from,
        to: edge.to,
        props: proto_property_map_or_empty(edge.props)?.try_into()?,
    })
}

fn runtime_delete_from_proto(
    deleted: proto::DeleteResult,
) -> GrpcWorkspaceClientResult<grm_rs::RuntimeDelete> {
    Ok(grm_rs::RuntimeDelete {
        model: deleted.model,
        id: deleted.id,
    })
}

fn reject_node_find_edge_return(
    request: &grm_rs::NodeFindRequest,
) -> GrpcWorkspaceClientResult<()> {
    if request.return_mode == Some(grm_rs::TraversalReturn::Edge) {
        return Err(GrpcWorkspaceClientError::Runtime(
            grm_rs::GrmError::NotSupported(
                "node.find return=edge is not supported by GrpcWorkspaceClient::find_nodes yet",
            ),
        ));
    }
    Ok(())
}

fn runtime_node_find_from_proto(
    response: proto::NodeFindResponse,
) -> GrpcWorkspaceClientResult<grm_rs::RuntimeNodeFindResponse> {
    Ok(grm_rs::RuntimeNodeFindResponse {
        model: response.model,
        nodes: response
            .nodes
            .into_iter()
            .map(stored_node_from_proto)
            .collect::<GrpcWorkspaceClientResult<Vec<_>>>()?,
    })
}

fn runtime_node_find_result_from_proto(
    response: proto::NodeFindResponse,
) -> GrpcWorkspaceClientResult<grm_rs::RuntimeNodeFindResultResponse> {
    Ok(grm_rs::RuntimeNodeFindResultResponse {
        model: response.model,
        nodes: response
            .nodes
            .into_iter()
            .map(stored_node_from_proto)
            .collect::<GrpcWorkspaceClientResult<Vec<_>>>()?,
        edges: response
            .edges
            .into_iter()
            .map(stored_edge_from_proto)
            .collect::<GrpcWorkspaceClientResult<Vec<_>>>()?,
    })
}

fn runtime_edge_find_from_proto(
    response: proto::EdgeFindResponse,
) -> GrpcWorkspaceClientResult<grm_rs::RuntimeEdgeFindResponse> {
    Ok(grm_rs::RuntimeEdgeFindResponse {
        model: response.model,
        edges: response
            .edges
            .into_iter()
            .map(stored_edge_from_proto)
            .collect::<GrpcWorkspaceClientResult<Vec<_>>>()?,
    })
}

fn runtime_batch_response_from_proto(
    response: proto::BatchResponse,
) -> GrpcWorkspaceClientResult<grm_rs::RuntimeBatchResponse> {
    let mut counts = serde_json::Map::new();
    for count in response.counts {
        let entry = counts
            .entry(count.op)
            .or_insert_with(|| serde_json::json!({}));
        let Value::Object(map) = entry else {
            return Err(GrpcWorkspaceClientError::Runtime(
                grm_rs::GrmError::Constraint("invalid batch count accumulator".into()),
            ));
        };
        map.insert(count.model, serde_json::json!(count.count));
    }
    Ok(grm_rs::RuntimeBatchResponse {
        should_persist: response
            .durability
            .as_ref()
            .map(|durability| durability.has_durable_mutation)
            .unwrap_or(response.applied),
        value: serde_json::json!({
            "applied": response.applied,
            "atomic": response.atomic,
            "operation_count": response.operation_count,
            "counts": counts,
            "errors": response.errors.into_iter().map(|error| serde_json::json!({
                "index": error.index,
                "message": error.message,
                "recovery_hint": error.recovery_hint,
            })).collect::<Vec<_>>(),
            "ids": response.ids.into_iter().map(|id| serde_json::json!({
                "op": id.op,
                "model": id.model,
                "id": id.id,
                "ref": id.local_ref,
            })).collect::<Vec<_>>(),
        }),
    })
}

fn proto_field_value_type_from_service(value_type: FieldValueType) -> grm_rs::Result<i32> {
    Ok(match value_type {
        FieldValueType::Unspecified => {
            return Err(grm_rs::GrmError::Constraint(
                "field value type must be specified".into(),
            ));
        }
        FieldValueType::String => proto::FieldValueType::String as i32,
        FieldValueType::Int => proto::FieldValueType::Int as i32,
        FieldValueType::Float => proto::FieldValueType::Float as i32,
        FieldValueType::Bool => proto::FieldValueType::Bool as i32,
        FieldValueType::Bytes => proto::FieldValueType::Bytes as i32,
        FieldValueType::Decimal => proto::FieldValueType::Decimal as i32,
        FieldValueType::Date => proto::FieldValueType::Date as i32,
        FieldValueType::DateTime => proto::FieldValueType::Datetime as i32,
        FieldValueType::Duration => proto::FieldValueType::Duration as i32,
        FieldValueType::Uuid => proto::FieldValueType::Uuid as i32,
    })
}

fn proto_predicate_op_from_service(op: PredicateOp) -> i32 {
    match op {
        PredicateOp::Eq => proto::PredicateOp::Eq as i32,
        PredicateOp::Ne => proto::PredicateOp::Ne as i32,
        PredicateOp::Gt => proto::PredicateOp::Gt as i32,
        PredicateOp::Ge => proto::PredicateOp::Ge as i32,
        PredicateOp::Lt => proto::PredicateOp::Lt as i32,
        PredicateOp::Le => proto::PredicateOp::Le as i32,
        PredicateOp::Contains => proto::PredicateOp::Contains as i32,
    }
}

fn proto_order_direction_from_service(direction: OrderDirection) -> i32 {
    match direction {
        OrderDirection::Asc => proto::OrderDirection::Asc as i32,
        OrderDirection::Desc => proto::OrderDirection::Desc as i32,
    }
}

fn proto_traversal_direction_from_service(direction: TraversalDirection) -> i32 {
    match direction {
        TraversalDirection::Out => proto::TraversalDirection::Out as i32,
        TraversalDirection::In => proto::TraversalDirection::In as i32,
        TraversalDirection::Both => proto::TraversalDirection::Both as i32,
    }
}

fn proto_traversal_return_from_service(return_mode: TraversalReturn) -> i32 {
    match return_mode {
        TraversalReturn::End => proto::TraversalReturn::End as i32,
        TraversalReturn::Root => proto::TraversalReturn::Root as i32,
        TraversalReturn::Edge => proto::TraversalReturn::Edge as i32,
    }
}

fn proto_batch_response_mode_from_service(mode: BatchResponseMode) -> i32 {
    match mode {
        BatchResponseMode::Summary => proto::BatchResponseMode::Summary as i32,
        BatchResponseMode::Detailed => proto::BatchResponseMode::Detailed as i32,
    }
}

fn missing_proto_field(field: &'static str) -> grm_rs::GrmError {
    grm_rs::GrmError::Constraint(format!("missing required protobuf field '{field}'"))
}

fn unknown_proto_enum(enum_name: &'static str, value: i32) -> grm_rs::GrmError {
    grm_rs::GrmError::Constraint(format!("unknown {enum_name} enum value {value}"))
}

fn proto_field_value_type(value: i32) -> grm_rs::Result<FieldValueType> {
    match proto::FieldValueType::try_from(value)
        .map_err(|_| unknown_proto_enum("FieldValueType", value))?
    {
        proto::FieldValueType::Unspecified => Ok(FieldValueType::Unspecified),
        proto::FieldValueType::String => Ok(FieldValueType::String),
        proto::FieldValueType::Int => Ok(FieldValueType::Int),
        proto::FieldValueType::Float => Ok(FieldValueType::Float),
        proto::FieldValueType::Bool => Ok(FieldValueType::Bool),
        proto::FieldValueType::Bytes => Ok(FieldValueType::Bytes),
        proto::FieldValueType::Decimal => Ok(FieldValueType::Decimal),
        proto::FieldValueType::Date => Ok(FieldValueType::Date),
        proto::FieldValueType::Datetime => Ok(FieldValueType::DateTime),
        proto::FieldValueType::Duration => Ok(FieldValueType::Duration),
        proto::FieldValueType::Uuid => Ok(FieldValueType::Uuid),
    }
}

fn proto_predicate_op(value: i32) -> grm_rs::Result<PredicateOp> {
    match proto::PredicateOp::try_from(value)
        .map_err(|_| unknown_proto_enum("PredicateOp", value))?
    {
        proto::PredicateOp::Eq => Ok(PredicateOp::Eq),
        proto::PredicateOp::Ne => Ok(PredicateOp::Ne),
        proto::PredicateOp::Gt => Ok(PredicateOp::Gt),
        proto::PredicateOp::Ge => Ok(PredicateOp::Ge),
        proto::PredicateOp::Lt => Ok(PredicateOp::Lt),
        proto::PredicateOp::Le => Ok(PredicateOp::Le),
        proto::PredicateOp::Contains => Ok(PredicateOp::Contains),
    }
}

fn proto_order_direction(value: i32) -> grm_rs::Result<OrderDirection> {
    match proto::OrderDirection::try_from(value)
        .map_err(|_| unknown_proto_enum("OrderDirection", value))?
    {
        proto::OrderDirection::Asc => Ok(OrderDirection::Asc),
        proto::OrderDirection::Desc => Ok(OrderDirection::Desc),
    }
}

fn proto_traversal_direction(value: i32) -> grm_rs::Result<TraversalDirection> {
    match proto::TraversalDirection::try_from(value)
        .map_err(|_| unknown_proto_enum("TraversalDirection", value))?
    {
        proto::TraversalDirection::Out => Ok(TraversalDirection::Out),
        proto::TraversalDirection::In => Ok(TraversalDirection::In),
        proto::TraversalDirection::Both => Ok(TraversalDirection::Both),
    }
}

fn proto_traversal_return(value: i32) -> grm_rs::Result<TraversalReturn> {
    match proto::TraversalReturn::try_from(value)
        .map_err(|_| unknown_proto_enum("TraversalReturn", value))?
    {
        proto::TraversalReturn::End => Ok(TraversalReturn::End),
        proto::TraversalReturn::Root => Ok(TraversalReturn::Root),
        proto::TraversalReturn::Edge => Ok(TraversalReturn::Edge),
    }
}

fn proto_batch_response_mode(value: i32) -> grm_rs::Result<BatchResponseMode> {
    match proto::BatchResponseMode::try_from(value)
        .map_err(|_| unknown_proto_enum("BatchResponseMode", value))?
    {
        proto::BatchResponseMode::Summary => Ok(BatchResponseMode::Summary),
        proto::BatchResponseMode::Detailed => Ok(BatchResponseMode::Detailed),
    }
}

fn proto_workspace_create_mode(value: i32) -> grm_rs::Result<WorkspaceCreateMode> {
    match proto::WorkspaceCreateMode::try_from(value)
        .map_err(|_| unknown_proto_enum("WorkspaceCreateMode", value))?
    {
        proto::WorkspaceCreateMode::InMemory => Ok(WorkspaceCreateMode::InMemory),
        proto::WorkspaceCreateMode::LocalAutocommit => Ok(WorkspaceCreateMode::LocalAutocommit),
    }
}

fn proto_durability_format(value: i32) -> grm_rs::Result<DurabilityFormat> {
    match proto::DurabilityFormat::try_from(value)
        .map_err(|_| unknown_proto_enum("DurabilityFormat", value))?
    {
        proto::DurabilityFormat::Json => Ok(DurabilityFormat::Json),
        proto::DurabilityFormat::Binary => Ok(DurabilityFormat::Binary),
    }
}

fn proto_field_value_type_from_runtime(value_type: grm_rs::RuntimeValueType) -> i32 {
    match value_type {
        grm_rs::RuntimeValueType::String => proto::FieldValueType::String as i32,
        grm_rs::RuntimeValueType::Int => proto::FieldValueType::Int as i32,
        grm_rs::RuntimeValueType::Float => proto::FieldValueType::Float as i32,
        grm_rs::RuntimeValueType::Bool => proto::FieldValueType::Bool as i32,
        grm_rs::RuntimeValueType::Bytes => proto::FieldValueType::Bytes as i32,
        grm_rs::RuntimeValueType::Decimal => proto::FieldValueType::Decimal as i32,
        grm_rs::RuntimeValueType::Date => proto::FieldValueType::Date as i32,
        grm_rs::RuntimeValueType::DateTime => proto::FieldValueType::Datetime as i32,
        grm_rs::RuntimeValueType::Duration => proto::FieldValueType::Duration as i32,
        grm_rs::RuntimeValueType::Uuid => proto::FieldValueType::Uuid as i32,
    }
}

fn proto_id_type(id_type: grm_rs::BackendIdType) -> grm_rs::Result<i32> {
    match id_type {
        grm_rs::BackendIdType::Int64 => Ok(proto::IdType::Int64 as i32),
        grm_rs::BackendIdType::Uuid => Err(grm_rs::GrmError::NotSupported(
            "service proto id type mapping for UUID ids",
        )),
    }
}

#[cfg(test)]
mod workspace_operation_log_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn batch_classification_stops_at_audit_overflow() {
        let request = ServiceRequest::ApplyBatch(BatchRequest {
            atomic: true,
            allow_deletes: false,
            response_mode: BatchResponseMode::Detailed,
            ops: (0..60_000)
                .map(|index| {
                    BatchOperation::SchemaDefineNode(DefineNodeRequest {
                        name: format!("Model{index}"),
                        id_field: "id".into(),
                        fields: vec![],
                    })
                })
                .collect(),
        });
        let operations = security_operations(&request, "workspace");
        assert_eq!(operations.len(), SECURITY_AUDIT_MAX_OPERATIONS + 1);
        assert_eq!(operations[0].action, SecurityAction::BatchApply);
        assert_eq!(
            operations.last().unwrap().resource.model.as_deref(),
            Some("Model63")
        );
        assert!(matches!(
            audit_operations(&operations),
            Err(SecurityEnforcementError::AuditClassificationOverflow)
        ));
    }

    #[test]
    fn operation_log_separates_schema_node_and_edge_counts() {
        let response = grm_rs::RuntimeResponse::Batch(grm_rs::RuntimeBatchResponse {
            value: json!({
                "counts": {
                    "schema_define_node": { "SensitiveModel": 2 },
                    "schema_define_edge": { "SensitiveLink": 1 },
                    "node_create": { "SensitiveModel": 3 },
                    "node_update": { "SensitiveModel": 4 },
                    "node_delete": { "SensitiveModel": 5 },
                    "edge_create": { "SensitiveLink": 6 },
                    "edge_update": { "SensitiveLink": 7 },
                    "edge_delete": { "SensitiveLink": 8 }
                }
            }),
            should_persist: true,
        });

        let log = WorkspaceOperationSummary::from_response(&response).render("workspace-1");

        assert!(log.contains("models_defined=2"));
        assert!(log.contains("links_defined=1"));
        assert!(log.contains("nodes_created=3"));
        assert!(log.contains("nodes_updated=4"));
        assert!(log.contains("nodes_deleted=5"));
        assert!(log.contains("edges_created=6"));
        assert!(log.contains("edges_updated=7"));
        assert!(log.contains("edges_deleted=8"));
        assert!(!log.contains("models_read="));
        assert!(!log.contains("nodes_read="));
        assert!(!log.contains("edges_read="));
        assert!(!log.contains("SensitiveModel"));
        assert!(!log.contains("SensitiveLink"));
    }

    #[test]
    fn operation_log_does_not_render_record_content() {
        let response =
            grm_rs::RuntimeResponse::Node(grm_rs::NodeResponse::Create(grm_rs::StoredNode {
                id: 42,
                labels: vec!["SecretModel".into()],
                props: [("password".into(), json!("not-for-logs"))]
                    .into_iter()
                    .collect(),
            }));

        let log = WorkspaceOperationSummary::from_response(&response).render("safe-workspace");

        assert!(log.contains("operation=node.create"));
        assert!(log.contains("nodes_created=1"));
        assert!(!log.contains("=0"));
        for secret in ["42", "SecretModel", "password", "not-for-logs"] {
            assert!(!log.contains(secret));
        }
    }

    #[test]
    fn pem_certificate_fingerprint_matches_der_fingerprint() {
        let der = b"local test certificate der";
        let pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            base64::engine::general_purpose::STANDARD.encode(der)
        );

        assert_eq!(
            certificate_fingerprint_from_pem_or_der(pem.as_bytes()).unwrap(),
            CertificateFingerprint::sha256_der(der)
        );
    }

    #[test]
    fn service_security_config_file_rejects_unknown_permission_action() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("security.json");
        fs::write(
            &path,
            r#"{
              "certificate_mappings": [
                {
                  "fingerprint_sha256": "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                  "principal": { "issuer": "local-demo", "subject": "client" }
                }
              ],
              "permission_table": {
                "version": "test-policy-v1",
                "assignments": [
                  {
                    "principal": { "issuer": "local-demo", "subject": "client" },
                    "scope": { "kind": "service" },
                    "permissions": [
                      { "action": "admin.grant", "resource": { "kind": "service" } }
                    ]
                  }
                ]
              }
            }"#,
        )
        .unwrap();

        let Err(error) = ServiceSecurityConfig::secured_from_config_file(&path) else {
            panic!("invalid config should be rejected");
        };

        assert!(error.to_string().contains("unknown permission action"));
    }

    #[test]
    fn service_security_config_file_error_redacts_mapping_values() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("security.json");
        fs::write(
            &path,
            r#"{
              "certificate_mappings": [
                {
                  "fingerprint_sha256": "not-a-fingerprint-containing-secret",
                  "principal": { "issuer": "sensitive-issuer", "subject": "sensitive-subject" }
                }
              ],
              "permission_table": { "version": "test-policy-v1", "assignments": [] }
            }"#,
        )
        .unwrap();

        let Err(error) = ServiceSecurityConfig::secured_from_config_file(&path) else {
            panic!("invalid mapping should be rejected");
        };
        let error = error.to_string();

        assert_eq!(error, "invalid certificate principal mapping configuration");
        assert!(!error.contains("sensitive"));
        assert!(!error.contains("not-a-fingerprint"));
    }
}
