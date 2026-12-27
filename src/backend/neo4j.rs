use std::collections::BTreeMap;

use async_trait::async_trait;
use neo4rs::{BoltMap, BoltString, BoltType, Graph, Node, Query, Relation, Row, Txn, query};
use serde_json::Value;

use crate::backend::{
    BackendCapabilities, BackendIdType, BackendIdentity, GraphBackend, GraphTx,
    ROW_RESULTS_NOT_SUPPORTED, StoredNode, StoredRel,
};
use crate::dsl::{GraphQuery, KernelValue, NodeValue, QueryResult, RelValue, Return, VarId};
use crate::error::{GrmError, Result};
use crate::{QueryRow, graph_query_to_cypher};

#[derive(Debug, Clone)]
pub struct Neo4jConfig {
    pub uri: String,
    pub user: String,
    pub password: String,
}

#[derive(Clone)]
pub struct Neo4jBackend {
    graph: Graph,
}

pub struct Neo4jTx {
    tx: Txn,
}

impl Neo4jBackend {
    pub async fn connect(config: Neo4jConfig) -> Result<Self> {
        // The driver opens connections on first use, not here.
        let graph = Graph::new(config.uri, config.user, config.password).map_err(neo4j_err)?;
        Ok(Self { graph })
    }

    pub fn from_graph(graph: Graph) -> Self {
        Self { graph }
    }

    pub async fn count_nodes_with_label(&self, label: &str) -> Result<usize> {
        let text = format!("MATCH (n:{}) RETURN count(n) AS count", cypher_name(label));
        let mut rows = self.graph.execute(query(&text)).await.map_err(neo4j_err)?;
        let row =
            rows.next().await.map_err(neo4j_err)?.ok_or_else(|| {
                GrmError::Constraint("Neo4j node count query returned no row".into())
            })?;
        let count: i64 = row.get("count").map_err(neo4j_value_err)?;
        Ok(count.max(0) as usize)
    }

    pub async fn count_relationships_with_type(&self, rel_type: &str) -> Result<usize> {
        let text = format!(
            "MATCH ()-[r:{}]->() RETURN count(r) AS count",
            cypher_name(rel_type)
        );
        let mut rows = self.graph.execute(query(&text)).await.map_err(neo4j_err)?;
        let row = rows.next().await.map_err(neo4j_err)?.ok_or_else(|| {
            GrmError::Constraint("Neo4j relationship count query returned no row".into())
        })?;
        let count: i64 = row.get("count").map_err(neo4j_value_err)?;
        Ok(count.max(0) as usize)
    }
}

#[async_trait]
impl GraphBackend for Neo4jBackend {
    type Tx = Neo4jTx;

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            graph_query: true,
            string_query: true,
            transactions: true,
            read_your_writes: true,
            rollback: true,
        }
    }

    async fn execute_query(&self, query_text: &str, params: Value) -> Result<QueryResult> {
        let mut tx = self.begin_tx().await?;
        let rows = tx.execute_query(query_text, params).await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn begin_tx(&self) -> Result<Self::Tx> {
        let tx = self.graph.start_txn().await.map_err(neo4j_err)?;
        Ok(Neo4jTx { tx })
    }
}

impl BackendIdentity for Neo4jBackend {
    fn node_id_type(&self) -> BackendIdType {
        BackendIdType::Int64
    }
}

#[async_trait]
impl GraphTx for Neo4jTx {
    async fn execute_query(&mut self, query_text: &str, params: Value) -> Result<QueryResult> {
        let mut rows = self
            .tx
            .execute(apply_json_params(query(query_text), params)?)
            .await
            .map_err(neo4j_err)?;

        let mut result_rows = Vec::new();
        while let Some(row) = rows.next(self.tx.handle()).await.map_err(neo4j_err)? {
            result_rows.push(single_value_row(row)?);
        }
        Ok(QueryResult { rows: result_rows })
    }

    async fn execute_graph(&mut self, q: &GraphQuery) -> Result<QueryResult> {
        // Row results are not translated to Cypher yet (ADR 0017, step 1).
        if q.row_columns().is_some() {
            return Err(GrmError::NotSupported(ROW_RESULTS_NOT_SUPPORTED));
        }
        let cypher = graph_query_to_cypher(q)?;
        let mut rows = self
            .tx
            .execute(apply_params(query(&cypher.text), &cypher.params)?)
            .await
            .map_err(neo4j_err)?;

        let mut result_rows = Vec::new();
        while let Some(row) = rows.next(self.tx.handle()).await.map_err(neo4j_err)? {
            result_rows.push(graph_query_row(q, row)?);
        }
        Ok(QueryResult { rows: result_rows })
    }

    async fn create_node(
        &mut self,
        labels: Vec<String>,
        props: BTreeMap<String, Value>,
    ) -> Result<StoredNode> {
        let label_clause = labels
            .iter()
            .map(|label| format!(":{}", cypher_name(label)))
            .collect::<String>();
        let text = format!("CREATE (n{label_clause}) SET n += $props RETURN n");
        let mut rows = self
            .tx
            .execute(query(&text).param("props", props_to_bolt_map(&props)?))
            .await
            .map_err(neo4j_err)?;
        let row = self.one_row(&mut rows).await?;
        let node: Node = row.get("n").map_err(neo4j_value_err)?;
        Ok(stored_node(node)?)
    }

    async fn update_node(
        &mut self,
        id: i64,
        props: BTreeMap<String, Value>,
    ) -> Result<Option<StoredNode>> {
        let mut rows = self
            .tx
            .execute(
                query("MATCH (n) WHERE id(n) = $id SET n += $props RETURN n")
                    .param("id", id)
                    .param("props", props_to_bolt_map(&props)?),
            )
            .await
            .map_err(neo4j_err)?;
        let row = self.optional_row(&mut rows).await?;
        row.map(|row| {
            let node: Node = row.get("n").map_err(neo4j_value_err)?;
            stored_node(node)
        })
        .transpose()
    }

    async fn delete_node(&mut self, id: i64) -> Result<()> {
        self.tx
            .run(query("MATCH (n) WHERE id(n) = $id DETACH DELETE n").param("id", id))
            .await
            .map_err(neo4j_err)
    }

    async fn find_node_by_id(&mut self, id: i64) -> Result<Option<StoredNode>> {
        let mut rows = self
            .tx
            .execute(query("MATCH (n) WHERE id(n) = $id RETURN n").param("id", id))
            .await
            .map_err(neo4j_err)?;
        let row = self.optional_row(&mut rows).await?;
        row.map(|row| {
            let node: Node = row.get("n").map_err(neo4j_value_err)?;
            stored_node(node)
        })
        .transpose()
    }

    async fn find_nodes_by_property(
        &mut self,
        key: &str,
        value: &Value,
    ) -> Result<Vec<StoredNode>> {
        let text = format!("MATCH (n) WHERE n.{} = $value RETURN n", cypher_name(key));
        let mut rows = self
            .tx
            .execute(query(&text).param("value", json_to_bolt(value)?))
            .await
            .map_err(neo4j_err)?;
        let mut nodes = Vec::new();
        while let Some(row) = rows.next(self.tx.handle()).await.map_err(neo4j_err)? {
            let node: Node = row.get("n").map_err(neo4j_value_err)?;
            nodes.push(stored_node(node)?);
        }
        Ok(nodes)
    }

    async fn create_relationship(
        &mut self,
        from: i64,
        to: i64,
        rel_type: &str,
        props: BTreeMap<String, Value>,
    ) -> Result<StoredRel> {
        let text = format!(
            "MATCH (a), (b) WHERE id(a) = $from AND id(b) = $to CREATE (a)-[r:{}]->(b) SET r += $props RETURN r",
            cypher_name(rel_type)
        );
        let mut rows = self
            .tx
            .execute(
                query(&text)
                    .param("from", from)
                    .param("to", to)
                    .param("props", props_to_bolt_map(&props)?),
            )
            .await
            .map_err(neo4j_err)?;
        let row = self.one_row(&mut rows).await?;
        let rel: Relation = row.get("r").map_err(neo4j_value_err)?;
        Ok(stored_rel(rel)?)
    }

    async fn update_relationship(
        &mut self,
        id: i64,
        props: BTreeMap<String, Value>,
    ) -> Result<Option<StoredRel>> {
        let mut rows = self
            .tx
            .execute(
                query("MATCH ()-[r]-() WHERE id(r) = $id SET r += $props RETURN r")
                    .param("id", id)
                    .param("props", props_to_bolt_map(&props)?),
            )
            .await
            .map_err(neo4j_err)?;
        let row = self.optional_row(&mut rows).await?;
        row.map(|row| {
            let rel: Relation = row.get("r").map_err(neo4j_value_err)?;
            stored_rel(rel)
        })
        .transpose()
    }

    async fn delete_relationship(&mut self, id: i64) -> Result<()> {
        self.tx
            .run(query("MATCH ()-[r]-() WHERE id(r) = $id DELETE r").param("id", id))
            .await
            .map_err(neo4j_err)
    }

    async fn outgoing(
        &mut self,
        from: i64,
        rel_type: Option<&str>,
    ) -> Result<Vec<(StoredRel, StoredNode)>> {
        self.neighbor_pairs(
            "MATCH (a)-[r{ty}]->(n) WHERE id(a) = $id RETURN r, n",
            from,
            rel_type,
        )
        .await
    }

    async fn incoming(
        &mut self,
        to: i64,
        rel_type: Option<&str>,
    ) -> Result<Vec<(StoredRel, StoredNode)>> {
        self.neighbor_pairs(
            "MATCH (n)-[r{ty}]->(a) WHERE id(a) = $id RETURN r, n",
            to,
            rel_type,
        )
        .await
    }

    async fn both(
        &mut self,
        node: i64,
        rel_type: Option<&str>,
    ) -> Result<Vec<(StoredRel, StoredNode)>> {
        self.neighbor_pairs(
            "MATCH (a)-[r{ty}]-(n) WHERE id(a) = $id RETURN r, n",
            node,
            rel_type,
        )
        .await
    }

    async fn commit(self) -> Result<()> {
        self.tx.commit().await.map_err(neo4j_err)
    }

    async fn rollback(self) -> Result<()> {
        self.tx.rollback().await.map_err(neo4j_err)
    }
}

impl Neo4jTx {
    async fn one_row(&mut self, rows: &mut neo4rs::RowStream) -> Result<Row> {
        rows.next(self.tx.handle())
            .await
            .map_err(neo4j_err)?
            .ok_or_else(|| GrmError::Constraint("Neo4j query did not return a row".into()))
    }

    async fn optional_row(&mut self, rows: &mut neo4rs::RowStream) -> Result<Option<Row>> {
        rows.next(self.tx.handle()).await.map_err(neo4j_err)
    }

    async fn neighbor_pairs(
        &mut self,
        template: &str,
        id: i64,
        rel_type: Option<&str>,
    ) -> Result<Vec<(StoredRel, StoredNode)>> {
        let ty = rel_type
            .map(|rel_type| format!(":{}", cypher_name(rel_type)))
            .unwrap_or_default();
        let text = template.replace("{ty}", &ty);
        let mut rows = self
            .tx
            .execute(query(&text).param("id", id))
            .await
            .map_err(neo4j_err)?;

        let mut pairs = Vec::new();
        while let Some(row) = rows.next(self.tx.handle()).await.map_err(neo4j_err)? {
            let rel: Relation = row.get("r").map_err(neo4j_value_err)?;
            let node: Node = row.get("n").map_err(neo4j_value_err)?;
            pairs.push((stored_rel(rel)?, stored_node(node)?));
        }
        Ok(pairs)
    }
}

fn graph_query_row(q: &GraphQuery, row: Row) -> Result<QueryRow> {
    let rel_vars = q
        .matches
        .iter()
        .filter_map(|clause| match clause {
            crate::dsl::MatchClause::Hop(hop) => Some(hop.rel_var),
            crate::dsl::MatchClause::Node(_) => None,
        })
        .collect::<std::collections::BTreeSet<_>>();

    let mut values = BTreeMap::new();
    for var in q.bound_vars() {
        let name = var_name(var);
        let value = if rel_vars.contains(&var) {
            let rel: Relation = row.get(&name).map_err(neo4j_value_err)?;
            KernelValue::Rel(rel_value(rel)?)
        } else {
            let node: Node = row.get(&name).map_err(neo4j_value_err)?;
            KernelValue::Node(node_value(node)?)
        };
        values.insert(var, value);
    }

    match &q.ret {
        Return::Node(var) => {
            if !matches!(values.get(var), Some(KernelValue::Node(_))) {
                return Err(GrmError::Mapping(format!(
                    "Neo4j GraphQuery row return var {var:?} was not a node"
                )));
            }
        }
        Return::Rel(var) => {
            if !matches!(values.get(var), Some(KernelValue::Rel(_))) {
                return Err(GrmError::Mapping(format!(
                    "Neo4j GraphQuery row return var {var:?} was not a relationship"
                )));
            }
        }
        Return::Row(_) => return Err(GrmError::NotSupported(ROW_RESULTS_NOT_SUPPORTED)),
    }

    Ok(QueryRow { values })
}

/// Map one row of a native string query to a `QueryRow`.
///
/// A column named `n` holding a node, or failing that a column named `r`
/// holding a relationship, is the row's value, whatever else is returned.
/// Otherwise a row with exactly one column carries that column: a node, a
/// relationship, or any other value as `KernelValue::Scalar` (for example
/// `RETURN count(n)`). The value is keyed by `VarId(0)`. A scalar is decoded
/// the way node and relationship properties are; a value the driver cannot
/// decode that way is a mapping error, not an empty row.
///
/// `QueryRow` is keyed by `VarId`, not by column name, and the driver does not
/// keep column order, so a row with several columns and no `n`/`r` has no
/// defined mapping and still comes back with no values.
fn single_value_row(row: Row) -> Result<QueryRow> {
    if let Ok(node) = row.get::<Node>("n") {
        return Ok(single_value(KernelValue::Node(node_value(node)?)));
    }
    if let Ok(rel) = row.get::<Relation>("r") {
        return Ok(single_value(KernelValue::Rel(rel_value(rel)?)));
    }

    // The driver exposes neither the column names nor their order directly.
    let columns = row
        .to_strict::<BTreeMap<String, serde::de::IgnoredAny>>()
        .map_err(neo4j_value_err)?;
    let mut names = columns.into_keys();
    let (Some(name), None) = (names.next(), names.next()) else {
        return Ok(QueryRow {
            values: BTreeMap::new(),
        });
    };
    let value = if let Ok(node) = row.get::<Node>(&name) {
        KernelValue::Node(node_value(node)?)
    } else if let Ok(rel) = row.get::<Relation>(&name) {
        KernelValue::Rel(rel_value(rel)?)
    } else {
        let value = decode_bolt(row.get(&name));
        KernelValue::Scalar(value.map_err(|err| {
            GrmError::Mapping(format!(
                "Neo4j result column '{name}' could not be mapped to a scalar: {err}"
            ))
        })?)
    };
    Ok(single_value(value))
}

fn single_value(value: KernelValue) -> QueryRow {
    QueryRow {
        values: BTreeMap::from([(VarId(0), value)]),
    }
}

fn stored_node(node: Node) -> Result<StoredNode> {
    Ok(StoredNode {
        id: node.id(),
        labels: node.labels().into_iter().map(str::to_string).collect(),
        props: node_props(&node)?,
    })
}

fn node_value(node: Node) -> Result<NodeValue> {
    Ok(NodeValue {
        id: node.id(),
        labels: node.labels().into_iter().map(str::to_string).collect(),
        props: node_props(&node)?,
    })
}

fn stored_rel(rel: Relation) -> Result<StoredRel> {
    Ok(StoredRel {
        id: rel.id(),
        rel_type: rel.typ().to_string(),
        from: rel.start_node_id(),
        to: rel.end_node_id(),
        props: rel_props(&rel)?,
    })
}

fn rel_value(rel: Relation) -> Result<RelValue> {
    Ok(RelValue {
        id: rel.id(),
        ty: rel.typ().to_string(),
        from: rel.start_node_id(),
        to: rel.end_node_id(),
        props: rel_props(&rel)?,
    })
}

fn node_props(node: &Node) -> Result<BTreeMap<String, Value>> {
    let mut props = BTreeMap::new();
    for key in node.keys() {
        let value = decode_bolt(node.get(key));
        props.insert(
            key.to_string(),
            value.map_err(|err| property_err(key, err))?,
        );
    }
    Ok(props)
}

fn rel_props(rel: &Relation) -> Result<BTreeMap<String, Value>> {
    let mut props = BTreeMap::new();
    for key in rel.keys() {
        let value = decode_bolt(rel.get(key));
        props.insert(
            key.to_string(),
            value.map_err(|err| property_err(key, err))?,
        );
    }
    Ok(props)
}

fn property_err(key: &str, err: String) -> GrmError {
    GrmError::Mapping(format!("Neo4j property '{key}' could not be mapped: {err}"))
}

/// Decode a value fetched from a row, node or relationship.
fn decode_bolt(
    value: std::result::Result<BoltType, neo4rs::DeError>,
) -> std::result::Result<Value, String> {
    bolt_to_json(&value.map_err(|err| err.to_string())?)
}

/// Map a Neo4j value to JSON without dropping what it carries.
///
/// This is the one decoder for query results and for stored properties, so a
/// value reads the same wherever it comes from:
///
/// - null, booleans, integers, floats, strings, lists and maps map directly;
/// - a date, local time, local datetime or datetime with an offset is its
///   ISO-8601 string;
/// - a time keeps its offset (`03:04:05+01:00`);
/// - a datetime in a named zone keeps the zone (`...+01:00[Europe/London]`);
/// - a node or relationship nested in a list or map is an object with its
///   identity as well as its properties (`id`, `labels`, `props`; `id`,
///   `type`, `from`, `to`, `props`);
/// - a path is `{nodes, relationships}` in traversal order, as Cypher's
///   `nodes(p)` and `relationships(p)` give them;
/// - a duration is its ISO-8601 string (`P1Y2M3DT4H5M6.5S`, `-PT1.5S`), see
///   [`duration_to_iso`];
/// - a point is `{srid, x, y}` or `{srid, x, y, z}`;
/// - bytes are a list of integers from 0 to 255;
/// - a float that is NaN or infinite is null, because JSON has no such number.
fn bolt_to_json(value: &BoltType) -> std::result::Result<Value, String> {
    match value {
        BoltType::Null(_) => Ok(Value::Null),
        BoltType::Boolean(value) => Ok(Value::Bool(value.value)),
        BoltType::Integer(value) => Ok(Value::from(value.value)),
        // JSON has no NaN or infinity; they read as null, as they always have.
        BoltType::Float(value) => Ok(serde_json::Number::from_f64(value.value)
            .map(Value::Number)
            .unwrap_or(Value::Null)),
        BoltType::String(value) => Ok(Value::String(value.value.clone())),
        BoltType::List(values) => values.iter().map(bolt_to_json).collect(),
        BoltType::Map(map) => bolt_map_to_json(map).map(Value::Object),
        BoltType::Bytes(bytes) => Ok(bytes.value.iter().copied().map(Value::from).collect()),
        BoltType::Node(node) => bolt_node_to_json(node),
        BoltType::Relation(rel) => Ok(rel_json(
            rel.id.value,
            &rel.typ.value,
            Some((rel.start_node_id.value, rel.end_node_id.value)),
            bolt_map_to_json(&rel.properties)?,
        )),
        BoltType::UnboundedRelation(rel) => Ok(rel_json(
            rel.id.value,
            &rel.typ.value,
            None,
            bolt_map_to_json(&rel.properties)?,
        )),
        BoltType::Path(path) => bolt_path_to_json(path),
        BoltType::Date(_)
        | BoltType::LocalTime(_)
        | BoltType::DateTime(_)
        | BoltType::LocalDateTime(_) => driver_value::<String>(value).map(Value::String),
        BoltType::Time(_) => {
            // The driver gives a zero offset as none.
            let (time, offset_seconds) = driver_value::<(String, Option<i64>)>(value)?;
            let offset_seconds = offset_seconds.unwrap_or(0);
            let offset = i32::try_from(offset_seconds)
                .ok()
                .and_then(chrono::FixedOffset::east_opt)
                .ok_or_else(|| format!("invalid time offset of {offset_seconds} seconds"))?;
            Ok(Value::String(format!("{time}{offset}")))
        }
        BoltType::DateTimeZoneId(datetime) => {
            let text = driver_value::<String>(value)?;
            Ok(Value::String(format!("{text}[{}]", datetime.tz_id())))
        }
        BoltType::Duration(_) => {
            // The driver keeps the four parts private and gives them up, in
            // Bolt order, only to a four-element tuple.
            let (months, days, seconds, nanoseconds) = driver_value::<(i64, i64, i64, i64)>(value)?;
            Ok(Value::String(duration_to_iso(
                months,
                days,
                seconds,
                nanoseconds,
            )))
        }
        BoltType::Point2D(point) => Ok(serde_json::json!({
            "srid": point.sr_id.value,
            "x": finite_float(point.x.value)?,
            "y": finite_float(point.y.value)?,
        })),
        BoltType::Point3D(point) => Ok(serde_json::json!({
            "srid": point.sr_id.value,
            "x": finite_float(point.x.value)?,
            "y": finite_float(point.y.value)?,
            "z": finite_float(point.z.value)?,
        })),
    }
}

/// A point's coordinate. Neo4j does not build a point from NaN or infinity.
fn finite_float(value: f64) -> std::result::Result<Value, String> {
    serde_json::Number::from_f64(value)
        .map(Value::Number)
        .ok_or_else(|| format!("Neo4j point coordinate {value} is not a finite number"))
}

/// Write a Neo4j duration as an ISO-8601 duration string.
///
/// Neo4j keeps months, days and seconds apart, because a month is not a fixed
/// number of days nor a day a fixed number of seconds, and each may have its
/// own sign. Months are written as years and months, seconds and nanoseconds
/// as hours, minutes and decimal seconds; days stay days. Parts that are zero
/// are left out, and a zero duration is `PT0S`.
///
/// When no part is positive and at least one is negative the whole string is
/// negated with a leading sign (`-P1DT2H`, `-PT1.5S`), the form GRM's own
/// `duration` values use. When signs are mixed each part carries its own, as
/// Neo4j writes them (`P1M-2DT3S`, `P1DT-1H-30M`). Neo4j's `duration()` reads
/// both forms back to the same value.
fn duration_to_iso(months: i64, days: i64, seconds: i64, nanoseconds: i64) -> String {
    const NANOS_PER_SECOND: i128 = 1_000_000_000;
    let time = i128::from(seconds) * NANOS_PER_SECOND + i128::from(nanoseconds);
    let (months, days) = (i128::from(months), i128::from(days));
    let parts = [months, days, time];
    let negate_all = parts.iter().all(|part| *part <= 0) && parts.iter().any(|part| *part < 0);
    // In the negated form every part is written as its magnitude.
    let sign = |part: i128| if part < 0 && !negate_all { "-" } else { "" };

    let mut text = String::from(if negate_all { "-P" } else { "P" });
    let push = |text: &mut String, part: i128, magnitude: i128, unit: &str| {
        if magnitude != 0 {
            text.push_str(&format!("{}{magnitude}{unit}", sign(part)));
        }
    };
    let whole_months = months.abs();
    push(&mut text, months, whole_months / 12, "Y");
    push(&mut text, months, whole_months % 12, "M");
    push(&mut text, days, days.abs(), "D");

    let whole_nanos = time.abs();
    let whole_seconds = whole_nanos / NANOS_PER_SECOND;
    let fraction = whole_nanos % NANOS_PER_SECOND;
    if time != 0 {
        text.push('T');
        push(&mut text, time, whole_seconds / 3600, "H");
        push(&mut text, time, whole_seconds % 3600 / 60, "M");
        let lone_seconds = whole_seconds % 60;
        if fraction != 0 {
            let digits = format!("{fraction:09}");
            text.push_str(&format!(
                "{}{lone_seconds}.{}S",
                sign(time),
                digits.trim_end_matches('0')
            ));
        } else {
            push(&mut text, time, lone_seconds, "S");
        }
    } else if months == 0 && days == 0 {
        text.push_str("T0S");
    }
    text
}

fn bolt_map_to_json(map: &BoltMap) -> std::result::Result<serde_json::Map<String, Value>, String> {
    map.value
        .iter()
        .map(|(key, value)| Ok((key.value.clone(), bolt_to_json(value)?)))
        .collect()
}

fn bolt_node_to_json(node: &neo4rs::BoltNode) -> std::result::Result<Value, String> {
    let labels = node
        .labels
        .iter()
        .map(bolt_to_json)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(serde_json::json!({
        "id": node.id.value,
        "labels": labels,
        "props": bolt_map_to_json(&node.properties)?,
    }))
}

fn rel_json(
    id: i64,
    ty: &str,
    ends: Option<(i64, i64)>,
    props: serde_json::Map<String, Value>,
) -> Value {
    let mut rel = serde_json::Map::new();
    rel.insert("id".into(), Value::from(id));
    rel.insert("type".into(), Value::from(ty));
    if let Some((from, to)) = ends {
        rel.insert("from".into(), Value::from(from));
        rel.insert("to".into(), Value::from(to));
    }
    rel.insert("props".into(), Value::Object(props));
    Value::Object(rel)
}

/// Expand a Bolt path into its nodes and relationships in traversal order.
///
/// Bolt sends each distinct node and relationship once, then pairs of
/// (relationship index, node index) for the walk. The relationship index is
/// 1-based and negative when the relationship is walked against its
/// direction; relationships carry no end points of their own.
fn bolt_path_to_json(path: &neo4rs::BoltPath) -> std::result::Result<Value, String> {
    let malformed = || "malformed Neo4j path".to_string();
    let nodes = path.nodes();
    let rels = path.rels();
    let indices = path.indices();
    if indices.len() % 2 != 0 || path.indices.len() != indices.len() {
        return Err(malformed());
    }

    let mut previous = nodes.first().ok_or_else(malformed)?;
    let mut walked_nodes = vec![bolt_node_to_json(previous)?];
    let mut walked_rels = Vec::with_capacity(indices.len() / 2);
    for step in indices.chunks(2) {
        let rel_index = step[0].value;
        let rel = rel_index
            .unsigned_abs()
            .checked_sub(1)
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| rels.get(index))
            .ok_or_else(malformed)?;
        let next = usize::try_from(step[1].value)
            .ok()
            .and_then(|index| nodes.get(index))
            .ok_or_else(malformed)?;
        let ends = if rel_index > 0 {
            (previous.id.value, next.id.value)
        } else {
            (next.id.value, previous.id.value)
        };
        walked_rels.push(rel_json(
            rel.id.value,
            &rel.typ.value,
            Some(ends),
            bolt_map_to_json(&rel.properties)?,
        ));
        walked_nodes.push(bolt_node_to_json(next)?);
        previous = next;
    }
    Ok(serde_json::json!({ "nodes": walked_nodes, "relationships": walked_rels }))
}

/// Decode one value the way the driver does for a requested Rust type.
///
/// The temporal structs keep their fields private; the driver only gives them
/// up through its deserializer, which is reached through a map.
fn driver_value<T: serde::de::DeserializeOwned>(
    value: &BoltType,
) -> std::result::Result<T, String> {
    let mut holder = BoltMap::new();
    holder.put(BoltString::from("value"), value.clone());
    holder
        .get::<T>("value")
        .map_err(|err| format!("Neo4j value mapping error: {err}"))
}

fn apply_json_params(mut query: Query, params: Value) -> Result<Query> {
    let Value::Object(params) = params else {
        return Ok(query);
    };
    for (key, value) in params {
        query = query.param(&key, json_to_bolt(&value)?);
    }
    Ok(query)
}

fn apply_params(mut query: Query, params: &BTreeMap<String, Value>) -> Result<Query> {
    for (key, value) in params {
        query = query.param(key, json_to_bolt(value)?);
    }
    Ok(query)
}

fn props_to_bolt_map(props: &BTreeMap<String, Value>) -> Result<BoltType> {
    let mut map = BoltMap::new();
    for (key, value) in props {
        map.put(BoltString::from(key.clone()), json_to_bolt(value)?);
    }
    Ok(BoltType::Map(map))
}

fn json_to_bolt(value: &Value) -> Result<BoltType> {
    match value {
        Value::Bool(value) => Ok(BoltType::from(*value)),
        Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                Ok(BoltType::from(value))
            } else if let Some(value) = value.as_u64().and_then(|value| i64::try_from(value).ok()) {
                Ok(BoltType::from(value))
            } else if let Some(value) = value.as_f64() {
                Ok(BoltType::from(value))
            } else {
                Err(GrmError::Mapping(format!(
                    "unsupported Neo4j numeric value: {value}"
                )))
            }
        }
        Value::String(value) => Ok(BoltType::from(value.clone())),
        Value::Object(props) if props.contains_key("$grm_type") => Err(GrmError::Mapping(
            "Neo4j backend does not support portable SOML typed primitive property values yet"
                .into(),
        )),
        Value::Object(props) => {
            let mut map = BoltMap::new();
            for (key, value) in props {
                map.put(BoltString::from(key.clone()), json_to_bolt(value)?);
            }
            Ok(BoltType::Map(map))
        }
        Value::Null | Value::Array(_) => Err(GrmError::Mapping(format!(
            "unsupported Neo4j parameter value: {value}"
        ))),
    }
}

fn cypher_name(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn var_name(var: VarId) -> String {
    format!("v{}", var.0)
}

fn neo4j_err(err: neo4rs::Error) -> GrmError {
    GrmError::Backend(format!("Neo4j error: {err}"))
}

fn neo4j_value_err(err: neo4rs::DeError) -> GrmError {
    GrmError::Mapping(format!("Neo4j value mapping error: {err}"))
}

#[cfg(test)]
mod value_mapping_tests {
    use chrono::{FixedOffset, NaiveDate, NaiveTime};
    use neo4rs::{
        BoltBytes, BoltDateTimeZoneId, BoltDuration, BoltFloat, BoltInteger, BoltList, BoltNode,
        BoltNull, BoltPath, BoltPoint2D, BoltPoint3D, BoltTime, BoltUnboundedRelation,
    };
    use serde_json::json;

    use super::*;

    fn int(value: i64) -> BoltType {
        BoltType::Integer(BoltInteger::new(value))
    }

    fn text(value: &str) -> BoltType {
        BoltType::String(BoltString::from(value))
    }

    fn list(values: Vec<BoltType>) -> BoltList {
        BoltList { value: values }
    }

    fn map<const N: usize>(entries: [(&str, BoltType); N]) -> BoltMap {
        let mut map = BoltMap::new();
        for (key, value) in entries {
            map.put(BoltString::from(key), value);
        }
        map
    }

    fn node(id: i64, name: &str) -> BoltType {
        BoltType::Node(BoltNode::new(
            BoltInteger::new(id),
            list(vec![text("Person")]),
            map([("name", text(name))]),
        ))
    }

    fn rel(id: i64, weight: i64) -> BoltType {
        BoltType::UnboundedRelation(BoltUnboundedRelation::new(
            BoltInteger::new(id),
            BoltString::from("KNOWS"),
            map([("weight", int(weight))]),
        ))
    }

    fn path(nodes: Vec<BoltType>, rels: Vec<BoltType>, indices: Vec<i64>) -> BoltType {
        BoltType::Path(BoltPath {
            nodes: list(nodes),
            rels: list(rels),
            indices: list(indices.into_iter().map(int).collect()),
        })
    }

    #[test]
    fn plain_values_map_directly() {
        let value = BoltType::List(list(vec![
            BoltType::Null(BoltNull),
            int(-17),
            BoltType::Float(BoltFloat::new(1.0)),
            text("a"),
            BoltType::Map(map([("nested", BoltType::List(list(vec![int(1)])))])),
        ]));
        assert_eq!(
            bolt_to_json(&value).unwrap(),
            json!([null, -17, 1.0, "a", { "nested": [1] }])
        );
        assert!(
            bolt_to_json(&BoltType::Float(BoltFloat::new(1.0)))
                .unwrap()
                .is_f64()
        );
    }

    #[test]
    fn time_keeps_its_offset() {
        let at = NaiveTime::from_hms_milli_opt(3, 4, 5, 123).unwrap();
        for (offset_seconds, expected) in [
            (0, "03:04:05.123+00:00"),
            (3600, "03:04:05.123+01:00"),
            (-30600, "03:04:05.123-08:30"),
        ] {
            let time = BoltTime::from((at, FixedOffset::east_opt(offset_seconds).unwrap()));
            assert_eq!(
                bolt_to_json(&BoltType::Time(time)).unwrap(),
                json!(expected)
            );
        }
    }

    #[test]
    fn zoned_datetime_keeps_its_zone_name() {
        let local = NaiveDate::from_ymd_opt(2024, 6, 1)
            .unwrap()
            .and_hms_opt(3, 4, 5)
            .unwrap();
        let zoned = BoltDateTimeZoneId::from((local, "Europe/London"));
        assert_eq!(
            bolt_to_json(&BoltType::DateTimeZoneId(zoned)).unwrap(),
            json!("2024-06-01T03:04:05+01:00[Europe/London]")
        );
    }

    #[test]
    fn nested_entities_keep_identity_and_properties() {
        let value = BoltType::List(list(vec![node(7, "Ada"), rel(9, 2)]));
        assert_eq!(
            bolt_to_json(&value).unwrap(),
            json!([
                { "id": 7, "labels": ["Person"], "props": { "name": "Ada" } },
                { "id": 9, "type": "KNOWS", "props": { "weight": 2 } },
            ])
        );
    }

    #[test]
    fn path_lists_its_walk_with_relationship_end_points() {
        // (1)-[10]->(2)<-[11]-(3), walked from 1 to 3.
        let walked = path(
            vec![node(1, "a"), node(2, "b"), node(3, "c")],
            vec![rel(10, 1), rel(11, 2)],
            vec![1, 1, -2, 2],
        );
        let expected = json!({
            "nodes": [
                { "id": 1, "labels": ["Person"], "props": { "name": "a" } },
                { "id": 2, "labels": ["Person"], "props": { "name": "b" } },
                { "id": 3, "labels": ["Person"], "props": { "name": "c" } },
            ],
            "relationships": [
                { "id": 10, "type": "KNOWS", "from": 1, "to": 2, "props": { "weight": 1 } },
                { "id": 11, "type": "KNOWS", "from": 3, "to": 2, "props": { "weight": 2 } },
            ],
        });
        assert_eq!(bolt_to_json(&walked).unwrap(), expected);
    }

    #[test]
    fn long_path_keeps_the_direction_of_every_step() {
        // 300 relationships, each walked against its direction: the indices
        // run from -1 to -300, through the values an older driver misread.
        let count = 300;
        let nodes = (0..=count).map(|id| node(id, "n")).collect();
        let rels = (1..=count).map(|index| rel(1000 + index, index)).collect();
        let indices = (1..=count).flat_map(|index| [-index, index]).collect();
        let value = bolt_to_json(&path(nodes, rels, indices)).unwrap();
        let walked = value["relationships"].as_array().unwrap();
        assert_eq!(walked.len(), 300);
        for (step, rel) in walked.iter().enumerate() {
            let step = step as i64;
            assert_eq!(rel["id"], json!(1001 + step));
            assert_eq!(rel["from"], json!(step + 1), "step {step}");
            assert_eq!(rel["to"], json!(step), "step {step}");
        }

        // The same walk along each relationship's direction.
        let nodes = (0..=count).map(|id| node(id, "n")).collect();
        let rels = (1..=count).map(|index| rel(1000 + index, index)).collect();
        let indices = (1..=count).flat_map(|index| [index, index]).collect();
        let value = bolt_to_json(&path(nodes, rels, indices)).unwrap();
        assert_eq!(value["relationships"][254]["from"], json!(254));
        assert_eq!(value["relationships"][254]["to"], json!(255));
    }

    #[test]
    fn path_repeats_what_it_walks_twice() {
        // (1)-[10]->(2), walked out and back.
        let walked = path(
            vec![node(1, "a"), node(2, "b")],
            vec![rel(10, 1)],
            vec![1, 1, -1, 0],
        );
        let value = bolt_to_json(&walked).unwrap();
        let ids = |key: &str| {
            value[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["id"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("nodes"), vec![json!(1), json!(2), json!(1)]);
        assert_eq!(ids("relationships"), vec![json!(10), json!(10)]);
        assert_eq!(value["relationships"][1]["from"], json!(1));
        assert_eq!(value["relationships"][1]["to"], json!(2));
    }

    #[test]
    fn single_node_path_has_no_relationships() {
        assert_eq!(
            bolt_to_json(&path(vec![node(1, "a")], vec![], vec![])).unwrap(),
            json!({
                "nodes": [{ "id": 1, "labels": ["Person"], "props": { "name": "a" } }],
                "relationships": [],
            })
        );
    }

    #[test]
    fn malformed_path_is_an_error() {
        for indices in [
            vec![1],
            vec![2, 1],
            vec![-2, 1],
            vec![0, 1],
            vec![1, 5],
            vec![1, -1],
            vec![255, 1],
            vec![i64::MIN, 1],
        ] {
            let broken = path(
                vec![node(1, "a"), node(2, "b")],
                vec![rel(10, 1)],
                indices.clone(),
            );
            assert!(bolt_to_json(&broken).is_err(), "{indices:?}");
        }
    }

    #[test]
    fn integers_keep_their_value() {
        for value in [
            i64::MIN,
            -129,
            -128,
            -17,
            -16,
            -1,
            0,
            127,
            128,
            240,
            255,
            i64::MAX,
        ] {
            assert_eq!(bolt_to_json(&int(value)).unwrap(), json!(value));
        }
    }

    #[test]
    fn point_lists_its_srid_and_coordinates() {
        let flat = BoltType::Point2D(BoltPoint2D {
            sr_id: BoltInteger::new(7203),
            x: BoltFloat::new(1.0),
            y: BoltFloat::new(-2.5),
        });
        assert_eq!(
            bolt_to_json(&flat).unwrap(),
            json!({ "srid": 7203, "x": 1.0, "y": -2.5 })
        );
        let solid = BoltType::Point3D(BoltPoint3D {
            sr_id: BoltInteger::new(4979),
            x: BoltFloat::new(1.0),
            y: BoltFloat::new(2.0),
            z: BoltFloat::new(3.0),
        });
        assert_eq!(
            bolt_to_json(&BoltType::List(list(vec![solid]))).unwrap(),
            json!([{ "srid": 4979, "x": 1.0, "y": 2.0, "z": 3.0 }])
        );
    }

    #[test]
    fn duration_is_an_iso_8601_string() {
        // (months, days, seconds, nanoseconds), as Bolt carries them.
        for ((months, days, seconds, nanoseconds), expected) in [
            ((0, 0, 0, 0), "PT0S"),
            ((0, 1, 7200, 0), "P1DT2H"),
            ((1, 2, 3, 4), "P1M2DT3.000000004S"),
            ((14, 0, 0, 0), "P1Y2M"),
            ((12, 0, 0, 0), "P1Y"),
            ((0, 400, 0, 0), "P400D"),
            ((0, 0, 3661, 500_000_000), "PT1H1M1.5S"),
            ((0, 0, 0, 1), "PT0.000000001S"),
            ((0, 0, 60, 0), "PT1M"),
            // Wholly negative. Neo4j keeps nanoseconds from 0 to 999999999,
            // so -1.5 seconds arrives as -2 seconds and 500000000 nanoseconds.
            ((0, 0, -2, 500_000_000), "-PT1.5S"),
            ((0, 0, -1, 999_999_999), "-PT0.000000001S"),
            ((0, -1, -7200, 0), "-P1DT2H"),
            ((-14, -3, -3661, 0), "-P1Y2M3DT1H1M1S"),
            ((-1, 0, 0, 0), "-P1M"),
            // Mixed signs: each part carries its own.
            ((1, -2, 3, 0), "P1M-2DT3S"),
            ((-1, 2, 0, 0), "P-1M2D"),
            ((0, 1, -5400, 0), "P1DT-1H-30M"),
            ((0, 1, -2, 500_000_000), "P1DT-1.5S"),
            ((-14, 0, 1, 0), "P-1Y-2MT1S"),
            (
                (i64::MIN, i64::MIN, i64::MIN, 0),
                "-P768614336404564650Y8M9223372036854775808DT2562047788015215H30M8S",
            ),
        ] {
            let duration = BoltDuration::new(
                months.into(),
                days.into(),
                seconds.into(),
                nanoseconds.into(),
            );
            assert_eq!(
                bolt_to_json(&BoltType::Duration(duration)).unwrap(),
                json!(expected),
                "{months} months, {days} days, {seconds} seconds, {nanoseconds} nanoseconds"
            );
        }
    }

    #[test]
    fn bytes_are_a_list_of_integers_and_non_finite_floats_are_null() {
        let bytes = BoltType::Bytes(BoltBytes::new(vec![0u8, 127, 128, 255].into()));
        assert_eq!(bolt_to_json(&bytes).unwrap(), json!([0, 127, 128, 255]));
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                bolt_to_json(&BoltType::Float(BoltFloat::new(value))).unwrap(),
                Value::Null
            );
        }
    }
}
