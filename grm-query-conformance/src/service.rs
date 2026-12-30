//! A throwaway workspace service that holds the reference graph.
//!
//! The service runs in this process on a port the operating system picks on
//! the loopback interface, and keeps its workspaces in a fresh temporary
//! directory. Both go away when the harness is stopped or dropped. The graph
//! is loaded through the typed client, which is the strict contract.

use std::collections::BTreeMap;

use grm_rs::{DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, NodeCreateRequest};
use grm_service_api::{
    GrpcWorkspaceClient, GrpcWorkspaceMode, GrpcWorkspaceService, ServiceSecurityConfig,
};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;

use crate::engine::{engine_props, field_specs};
use crate::graph::Graph;

/// The workspace the reference graph is loaded into.
pub const WORKSPACE: &str = "conformance";

pub struct ServiceHarness {
    /// `http://127.0.0.1:<port>`.
    pub endpoint: String,
    /// The `key` of each node of the reference graph, by the id the service
    /// gave it.
    pub node_keys: BTreeMap<i64, String>,
    /// The same for edges.
    pub edge_keys: BTreeMap<i64, String>,
    _root: tempfile::TempDir,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    server: Option<tokio::task::JoinHandle<()>>,
}

impl ServiceHarness {
    /// Start the service and load `graph` into the workspace [`WORKSPACE`].
    pub async fn start(graph: &Graph) -> Self {
        let root = tempfile::tempdir().expect("a temporary workspace root");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback port");
        let endpoint = format!("http://{}", listener.local_addr().expect("a local address"));
        let service = GrpcWorkspaceService::with_local_workspace_root(
            root.path(),
            ServiceSecurityConfig::anonymous_local(),
        )
        .into_server();
        let (shutdown, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    let _ = stopped.await;
                })
                .await
                .expect("serve the workspace service");
        });
        let mut harness = Self {
            endpoint,
            node_keys: BTreeMap::new(),
            edge_keys: BTreeMap::new(),
            _root: root,
            shutdown: Some(shutdown),
            server: Some(server),
        };
        harness.load(graph).await;
        harness
    }

    async fn load(&mut self, graph: &Graph) {
        let mut client =
            GrpcWorkspaceClient::connect(&self.endpoint, WORKSPACE, GrpcWorkspaceMode::Create)
                .await
                .expect("create the workspace");
        for model in &graph.node_models {
            client
                .define_node(DefineNodeRequest {
                    name: model.name.to_string(),
                    id_field: model.id_field.to_string(),
                    fields: field_specs(&model.fields),
                })
                .await
                .unwrap_or_else(|err| panic!("define {}: {err}", model.name));
        }
        for model in &graph.edge_models {
            client
                .define_edge(DefineEdgeRequest {
                    name: model.name.to_string(),
                    from_model: model.from.to_string(),
                    to_model: model.to.to_string(),
                    id_field: model.id_field.to_string(),
                    fields: field_specs(&model.fields),
                })
                .await
                .unwrap_or_else(|err| panic!("define {}: {err}", model.name));
        }
        let mut node_ids = BTreeMap::new();
        for node in &graph.nodes {
            let created = client
                .create_node(NodeCreateRequest {
                    model: node.model.to_string(),
                    props: engine_props(&node.props),
                })
                .await
                .unwrap_or_else(|err| panic!("create node {}: {err}", node.key));
            node_ids.insert(node.key, created.id);
            self.node_keys.insert(created.id, node.key.to_string());
        }
        for edge in &graph.edges {
            let created = client
                .create_edge(EdgeCreateRequest {
                    model: edge.model.to_string(),
                    from: node_ids[edge.from],
                    to: node_ids[edge.to],
                    props: engine_props(&edge.props),
                })
                .await
                .unwrap_or_else(|err| panic!("create edge {}: {err}", edge.key));
            self.edge_keys.insert(created.id, edge.key.to_string());
        }
        client.close().await.expect("close the loading client");
    }

    /// A typed client on the loaded workspace.
    pub async fn client(&self) -> GrpcWorkspaceClient {
        GrpcWorkspaceClient::connect(&self.endpoint, WORKSPACE, GrpcWorkspaceMode::Open)
            .await
            .expect("open the workspace")
    }

    /// Stop the service and wait for it to end.
    pub async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(server) = self.server.take() {
            server.await.expect("the workspace service ends cleanly");
        }
    }
}

impl Drop for ServiceHarness {
    fn drop(&mut self) {
        // A test that panicked did not call `stop`.
        if let Some(server) = self.server.take() {
            server.abort();
        }
    }
}
