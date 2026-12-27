use std::collections::BTreeMap;

use super::plan::BackendCapabilities;
use crate::{
    GraphQuery, GrmError, StoredNode, StoredRel,
    dsl::{QueryResult, RowSet},
    error::Result,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackendIdType {
    Int64,
    Uuid,
}

impl BackendIdType {
    pub fn keyword(&self) -> &'static str {
        match self {
            Self::Int64 => "int",
            Self::Uuid => "uuid",
        }
    }
}

/// What a backend without row results says when it is asked for them.
pub const ROW_RESULTS_NOT_SUPPORTED: &str =
    "row results (select) are not supported by this backend";

#[async_trait]
pub trait GraphTx {
    /// Execute a backend-native textual query, when supported.
    ///
    /// Backends that do not support native strings should return
    /// `GrmError::NotSupported` or a practical `GrmError::Backend` describing
    /// the unsupported path. Returned rows follow the same `QueryResult`
    /// contract as `execute_graph` where variables are available.
    async fn execute_query(&mut self, _query: &str, _params: Value) -> Result<QueryResult> {
        Err(GrmError::NotSupported("execute_query"))
    }

    /// Execute GRM's kernel graph query.
    ///
    /// Row contract:
    /// - each row is keyed by kernel `VarId`
    /// - each row contains every variable returned by `GraphQuery::bound_vars()`
    /// - each row contains `GraphQuery::return_var()`
    /// - the returned value variant matches `GraphQuery::return_kind()`
    ///
    /// Transaction contract:
    /// - reads inside a transaction observe that transaction's writes
    /// - committed writes become visible to later transactions
    /// - rolled-back writes are discarded
    /// - behavior after a consumed/closed transaction is exposed by the
    ///   `client::Transaction` wrapper as `GrmError::TransactionClosed`
    async fn execute_graph(&mut self, _q: &GraphQuery) -> Result<QueryResult>;

    /// Execute a kernel graph query that returns a row of columns
    /// ([`Return::Row`](crate::dsl::Return::Row)).
    ///
    /// Result contract:
    /// - one row per matched path, in match order; rows are not made distinct
    /// - one cell per column, in column order
    /// - a cell is a node, a relationship, a stored value, or null when the
    ///   property is absent
    /// - the query's `offset` and `limit` count rows
    ///
    /// A backend that has not implemented row results returns
    /// `GrmError::NotSupported`, which is the default.
    async fn execute_graph_rows(&mut self, _q: &GraphQuery) -> Result<RowSet> {
        Err(GrmError::NotSupported(ROW_RESULTS_NOT_SUPPORTED))
    }

    async fn create_node(
        &mut self,
        _labels: Vec<String>,
        _props: BTreeMap<String, Value>,
    ) -> Result<StoredNode> {
        Err(GrmError::NotSupported("create_node"))
    }

    async fn create_nodes(
        &mut self,
        inserts: Vec<(Vec<String>, BTreeMap<String, Value>)>,
    ) -> Result<Vec<StoredNode>> {
        let mut nodes = Vec::with_capacity(inserts.len());
        for (labels, props) in inserts {
            nodes.push(self.create_node(labels, props).await?);
        }
        Ok(nodes)
    }

    async fn update_node(
        &mut self,
        _id: i64,
        _props: BTreeMap<String, Value>,
    ) -> Result<Option<StoredNode>> {
        Err(GrmError::NotSupported("update_node"))
    }

    async fn delete_node(&mut self, _id: i64) -> Result<()> {
        Err(GrmError::NotSupported("delete_node"))
    }

    async fn find_node_by_id(&mut self, _id: i64) -> Result<Option<StoredNode>> {
        Err(GrmError::NotSupported("find_node_by_id"))
    }

    async fn find_nodes_by_property(
        &mut self,
        _key: &str,
        _value: &Value,
    ) -> Result<Vec<StoredNode>> {
        Err(GrmError::NotSupported("find_nodes_by_property"))
    }

    async fn create_relationship(
        &mut self,
        _from: i64,
        _to: i64,
        _rel_type: &str,
        _props: BTreeMap<String, Value>,
    ) -> Result<StoredRel> {
        Err(GrmError::NotSupported("create_relationship"))
    }

    async fn update_relationship(
        &mut self,
        _id: i64,
        _props: BTreeMap<String, Value>,
    ) -> Result<Option<StoredRel>> {
        Err(GrmError::NotSupported("update_relationship"))
    }

    async fn delete_relationship(&mut self, _id: i64) -> Result<()> {
        Err(GrmError::NotSupported("delete_relationship"))
    }

    async fn outgoing(
        &mut self,
        _from: i64,
        _rel_type: Option<&str>,
    ) -> Result<Vec<(StoredRel, StoredNode)>> {
        Err(GrmError::NotSupported("outgoing"))
    }

    async fn incoming(
        &mut self,
        _to: i64,
        _rel_type: Option<&str>,
    ) -> Result<Vec<(StoredRel, StoredNode)>> {
        Err(GrmError::NotSupported("incoming"))
    }

    async fn both(
        &mut self,
        _node: i64,
        _rel_type: Option<&str>,
    ) -> Result<Vec<(StoredRel, StoredNode)>> {
        Err(GrmError::NotSupported("both"))
    }

    async fn commit(self) -> Result<()>;
    async fn rollback(self) -> Result<()>;
}

#[async_trait]
pub trait GraphBackend: Send + Sync + Clone {
    type Tx: GraphTx + Send;

    /// Lightweight capability hints for planning, tests, and documentation.
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::default()
    }

    async fn execute_query(&self, query: &str, params: Value) -> Result<QueryResult>;
    async fn begin_tx(&self) -> Result<Self::Tx>;

    async fn execute_graph(&self, q: &GraphQuery) -> Result<QueryResult> {
        let mut tx = self.begin_tx().await?;
        let out = tx.execute_graph(q).await?;
        tx.commit().await?;
        Ok(out)
    }

    /// Execute a row query in its own transaction. See
    /// [`GraphTx::execute_graph_rows`].
    async fn execute_graph_rows(&self, q: &GraphQuery) -> Result<RowSet> {
        let mut tx = self.begin_tx().await?;
        let out = tx.execute_graph_rows(q).await?;
        tx.commit().await?;
        Ok(out)
    }
}

pub trait BackendIdentity: GraphBackend {
    fn node_id_type(&self) -> BackendIdType;

    fn rel_id_type(&self) -> BackendIdType {
        self.node_id_type()
    }
}
