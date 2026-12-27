//! `Return::Row` in the kernel graph query and the in-memory executor
//! (ADR 0017 step 1, issue #153).

use std::collections::BTreeMap;

use grm_rs::dsl::{
    ColumnValue, Direction, GraphQuery, HopMatch, MatchClause, NodeMatch, Return, ReturnColumn,
    RowCell, VarId,
};
use grm_rs::{
    GraphBackend, GraphTx, GrmError, InMemoryBackend, Result, ReturnKind, graph_query_to_cypher,
};
use serde_json::{Value, json};

const USER: VarId = VarId(0);
const WROTE: VarId = VarId(1);
const POST: VarId = VarId(2);

fn props(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.clone()))
        .collect()
}

/// Two users and three posts. Ann wrote p1 (2020) and p2 (no year); Bob wrote
/// p2 (2021). p3 has no author. p2 has no title.
async fn backend() -> Result<InMemoryBackend> {
    let backend = InMemoryBackend::new();
    let mut tx = backend.begin_tx().await?;
    let ann = tx
        .create_node(vec!["User".into()], props(&[("name", json!("Ann"))]))
        .await?;
    let bob = tx
        .create_node(vec!["User".into()], props(&[("name", json!("Bob"))]))
        .await?;
    let p1 = tx
        .create_node(vec!["Post".into()], props(&[("title", json!("One"))]))
        .await?;
    let p2 = tx.create_node(vec!["Post".into()], props(&[])).await?;
    tx.create_node(vec!["Post".into()], props(&[("title", json!("Three"))]))
        .await?;
    tx.create_relationship(ann.id, p1.id, "WROTE", props(&[("year", json!(2020))]))
        .await?;
    tx.create_relationship(ann.id, p2.id, "WROTE", props(&[]))
        .await?;
    tx.create_relationship(bob.id, p2.id, "WROTE", props(&[("year", json!(2021))]))
        .await?;
    tx.commit().await?;
    Ok(backend)
}

fn wrote(columns: Vec<ReturnColumn>) -> GraphQuery {
    GraphQuery {
        matches: vec![
            MatchClause::Node(NodeMatch {
                var: USER,
                labels: &["User"],
                id_filter: None,
                property_filters: vec![],
            }),
            MatchClause::Hop(HopMatch {
                start: USER,
                rel_type: Some("WROTE"),
                rel_var: WROTE,
                dir: Direction::Out,
                end: POST,
                end_labels: &["Post"],
            }),
            MatchClause::Node(NodeMatch {
                var: POST,
                labels: &["Post"],
                id_filter: None,
                property_filters: vec![],
            }),
        ],
        where_: vec![],
        ret: Return::Row(columns),
        limit: None,
        offset: None,
    }
}

fn scalars(rows: &[Vec<RowCell>]) -> Vec<Vec<Value>> {
    let mut plain = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| match cell {
                    RowCell::Scalar(value) => value.clone(),
                    RowCell::Null => Value::Null,
                    RowCell::Node(node) => json!(format!("node:{}", node.id)),
                    RowCell::Rel(rel) => json!(format!("rel:{}", rel.id)),
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    plain.sort_by_key(|row| serde_json::to_string(row).unwrap());
    plain
}

#[tokio::test]
async fn a_row_holds_properties_of_several_variables_and_null_when_absent() -> Result<()> {
    let backend = backend().await?;
    let query = wrote(vec![
        ReturnColumn::property(USER, "name").named("author"),
        ReturnColumn::property(POST, "title"),
        ReturnColumn::property(WROTE, "year").named("year"),
    ]);
    assert_eq!(query.return_kind(), ReturnKind::Row);

    let result = backend.execute_graph_rows(&query).await?;
    assert_eq!(result.columns, ["author", "v2.title", "year"]);
    assert_eq!(
        scalars(&result.rows),
        vec![
            vec![json!("Ann"), json!("One"), json!(2020)],
            // p2 has no title, and Ann's link to it has no year.
            vec![json!("Ann"), Value::Null, Value::Null],
            vec![json!("Bob"), Value::Null, json!(2021)],
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_row_holds_whole_nodes_relationships_and_ids() -> Result<()> {
    let backend = backend().await?;
    let query = wrote(vec![
        ReturnColumn::entity(USER),
        ReturnColumn::entity(WROTE),
        ReturnColumn::id(POST),
        ReturnColumn {
            var: WROTE,
            value: ColumnValue::StartId,
            name: None,
        },
        ReturnColumn {
            var: WROTE,
            value: ColumnValue::EndId,
            name: None,
        },
    ]);
    let result = backend.execute_graph_rows(&query).await?;
    assert_eq!(result.columns, ["v0", "v1", "v2.id", "v1.from", "v1.to"]);
    assert_eq!(result.rows.len(), 3);
    for row in &result.rows {
        let RowCell::Node(user) = &row[0] else {
            panic!("the first column is a node");
        };
        let RowCell::Rel(rel) = &row[1] else {
            panic!("the second column is a relationship");
        };
        assert_eq!(user.labels, ["User"]);
        assert_eq!(rel.ty, "WROTE");
        assert_eq!(rel.from, user.id);
        assert_eq!(row[2].as_scalar(), Some(&json!(rel.to)));
        assert_eq!(row[3].as_scalar(), Some(&json!(rel.from)));
        assert_eq!(row[4].as_scalar(), Some(&json!(rel.to)));
    }
    Ok(())
}

#[tokio::test]
async fn rows_are_one_per_path_and_paging_counts_rows() -> Result<()> {
    let backend = backend().await?;
    // p2 is reached by two paths, so it is in two rows: a row return does not
    // collapse to one row per returned entity as a node return does.
    let mut query = wrote(vec![ReturnColumn::id(POST)]);
    let all = backend.execute_graph_rows(&query).await?;
    assert_eq!(all.rows.len(), 3);

    let mut node_query = query.clone();
    node_query.ret = Return::Node(POST);
    assert_eq!(backend.execute_graph(&node_query).await?.rows.len(), 2);

    query.offset = Some(1);
    query.limit = Some(1);
    let page = backend.execute_graph_rows(&query).await?;
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0][0].as_scalar(), all.rows[1][0].as_scalar());

    // The bindings of a row query are per path as well.
    assert_eq!(backend.execute_graph(&query).await?.rows.len(), 1);
    query.limit = Some(0);
    assert!(backend.execute_graph_rows(&query).await?.rows.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_row_query_is_validated() -> Result<()> {
    let backend = backend().await?;
    let backend = &backend;
    let mapping_error = |query: GraphQuery| async move {
        match backend.execute_graph_rows(&query).await {
            Err(GrmError::Mapping(message)) => message,
            other => panic!("expected a mapping error, got {other:?}"),
        }
    };

    assert!(mapping_error(wrote(vec![])).await.contains("no columns"));
    assert!(
        mapping_error(wrote(vec![ReturnColumn::entity(VarId(9))]))
            .await
            .contains("does not bind")
    );
    assert!(
        mapping_error(wrote(vec![
            ReturnColumn::property(USER, "name").named("x"),
            ReturnColumn::property(POST, "title").named("x"),
        ]))
        .await
        .contains("duplicate row column name 'x'")
    );
    assert!(
        mapping_error(wrote(vec![ReturnColumn {
            var: USER,
            value: ColumnValue::StartId,
            name: None,
        }]))
        .await
        .contains("not a relationship")
    );

    let mut node_query = wrote(vec![]);
    node_query.ret = Return::Node(POST);
    assert!(
        mapping_error(node_query)
            .await
            .contains("needs a GraphQuery that returns a row")
    );
    Ok(())
}

/// Row results are not translated for Neo4j yet: the translation refuses
/// them rather than send a query that returns something else.
#[test]
fn the_cypher_translation_refuses_a_row_return() {
    let query = wrote(vec![ReturnColumn::property(POST, "title")]);
    assert!(matches!(
        graph_query_to_cypher(&query),
        Err(GrmError::NotSupported(message)) if message.contains("row results")
    ));

    // A node return over the same match still translates.
    let mut node_query = query;
    node_query.ret = Return::Node(POST);
    assert!(graph_query_to_cypher(&node_query).is_ok());
}
