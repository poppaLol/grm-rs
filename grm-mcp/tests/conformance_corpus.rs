//! The query conformance corpus through the MCP server, in local mode and in
//! gRPC mode: every query is given to `grm_node_find` as structured
//! arguments, and to `grm_explain` and `grm_profile` as command text, and the
//! answers are compared with the reference evaluator's. The select corpus
//! is given to `grm_select` as structured arguments. See
//! `grm-query-conformance`.

use std::collections::BTreeMap;

use grm_query_conformance::compare::judge;
use grm_query_conformance::corpus::corpus;
use grm_query_conformance::engine::{engine_value, returned_plain_json};
use grm_query_conformance::evaluator::evaluate;
use grm_query_conformance::graph::{Field, Graph, reference_graph};
use grm_query_conformance::select::compare::judge_select;
use grm_query_conformance::select::corpus::select_corpus;
use grm_query_conformance::select::evaluator::evaluate_select;
use grm_query_conformance::service::{ServiceHarness, WORKSPACE};
use grm_query_conformance::surface::{
    NotExpressible, SurfaceRun, command_line, finish, judge_explain, judge_profile, keys_from_json,
    mcp_arguments, select_arguments, select_cases_for_surface, select_retypes_a_string,
};
use grm_query_conformance::value::Val;
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, JsonObject};
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use serde_json::{Value, json};
use tokio::process::Command;

type Client = rmcp::service::RunningService<rmcp::RoleClient, ()>;

/// The settings that choose a backend or a service. A local-mode server is
/// started with none of them, whatever the environment of the test holds.
const BACKEND_SETTINGS: [&str; 6] = [
    "GRM_BACKEND",
    "GRM_SERVICE_ENDPOINT",
    "GRM_WORKSPACE_REF",
    "GRM_SERVICE_WORKSPACE_MODE",
    "GRM_SERVICE_WORKSPACE_FORMAT",
    "GRM_SCHEMA_TEMPLATE",
];

/// A `grm-mcp` child on stdio, in local mode or against `endpoint`.
async fn server(endpoint: Option<&str>) -> Client {
    let command = Command::new(env!("CARGO_BIN_EXE_grm-mcp"));
    ().serve(
        TokioChildProcess::new(command.configure(|cmd| {
            cmd.kill_on_drop(true);
            for name in BACKEND_SETTINGS {
                cmd.env_remove(name);
            }
            if let Some(endpoint) = endpoint {
                cmd.env("GRM_BACKEND", "grpc")
                    .env("GRM_SERVICE_ENDPOINT", endpoint)
                    .env("GRM_WORKSPACE_REF", WORKSPACE)
                    .env("GRM_SERVICE_WORKSPACE_MODE", "open");
            }
        }))
        .expect("spawn grm-mcp"),
    )
    .await
    .expect("connect to grm-mcp")
}

/// A tool's structured answer, or the error it gave.
async fn call(client: &Client, name: &str, arguments: &Value) -> Result<Value, String> {
    let arguments: JsonObject = arguments.as_object().cloned().unwrap_or_default();
    let result = client
        .call_tool(CallToolRequestParams::new(name.to_string()).with_arguments(arguments))
        .await
        .map_err(|err| err.to_string())?;
    if result.is_error == Some(true) {
        return Err(format!("{:?}", result.content));
    }
    result
        .structured_content
        .ok_or_else(|| "the tool gave no structured content".to_string())
}

fn fields(fields: &[Field]) -> Value {
    fields
        .iter()
        .map(|field| {
            json!({
                "name": field.name,
                "type": field.kind.keyword(),
                "required": field.required,
            })
        })
        .collect()
}

fn props(props: &BTreeMap<&'static str, Val>) -> Value {
    props
        .iter()
        .map(|(name, value)| (name.to_string(), engine_value(value)))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// The `key` of each record of the reference graph by the id a backend gave
/// it: nodes, then edges.
type Keys = (BTreeMap<i64, String>, BTreeMap<i64, String>);

/// Load the reference graph through the MCP tools. A local-mode server has
/// no other way in. Returns the keys of what it created, by id.
async fn load(client: &Client, graph: &Graph) -> Keys {
    let must = |what: String, result: Result<Value, String>| {
        result.unwrap_or_else(|err| panic!("{what}: {err}"))
    };
    for model in &graph.node_models {
        let arguments = json!({
            "name": model.name,
            "id_field": model.id_field,
            "fields": fields(&model.fields),
        });
        must(
            format!("define {}", model.name),
            call(client, "grm_schema_define_node", &arguments).await,
        );
    }
    for model in &graph.edge_models {
        let arguments = json!({
            "name": model.name,
            "from_model": model.from,
            "to_model": model.to,
            "id_field": model.id_field,
            "fields": fields(&model.fields),
        });
        must(
            format!("define {}", model.name),
            call(client, "grm_schema_define_edge", &arguments).await,
        );
    }
    let mut node_ids = BTreeMap::new();
    let mut node_keys = BTreeMap::new();
    let mut edge_keys = BTreeMap::new();
    for node in &graph.nodes {
        let arguments = json!({"model": node.model, "props": props(&node.props)});
        let created = must(
            format!("create node {}", node.key),
            call(client, "grm_node_create", &arguments).await,
        );
        let id = created["id"]
            .as_i64()
            .unwrap_or_else(|| panic!("node {} has no id: {created}", node.key));
        node_ids.insert(node.key, id);
        node_keys.insert(id, node.key.to_string());
    }
    for edge in &graph.edges {
        let arguments = json!({
            "model": edge.model,
            "from": node_ids[edge.from],
            "to": node_ids[edge.to],
            "props": props(&edge.props),
        });
        let created = must(
            format!("create edge {}", edge.key),
            call(client, "grm_edge_create", &arguments).await,
        );
        let id = created["id"]
            .as_i64()
            .unwrap_or_else(|| panic!("edge {} has no id: {created}", edge.key));
        edge_keys.insert(id, edge.key.to_string());
    }
    (node_keys, edge_keys)
}

/// Every case of the select corpus through one server's `grm_select`.
async fn run_select_corpus(
    client: &Client,
    graph: &Graph,
    surface: &str,
    suite: &'static str,
    (node_keys, edge_keys): &Keys,
) -> SurfaceRun {
    let cases = select_cases_for_surface(graph, surface);
    assert_eq!(
        cases.len(),
        select_corpus(graph).len(),
        "MCP runs the whole select corpus"
    );
    let mut select = SurfaceRun::new(suite);
    for case in cases {
        let query = &case.query;
        let arguments = if select_retypes_a_string(graph, query) {
            Err(NotExpressible::StringTypedFromSchema)
        } else {
            select_arguments(query)
        };
        match arguments {
            Ok(arguments) => {
                let returned = call(client, "grm_select", &arguments)
                    .await
                    .and_then(|result| {
                        returned_plain_json(graph, query, &result, node_keys, edge_keys)
                    });
                select.record(
                    &case.id,
                    format!("grm_select {arguments}"),
                    judge_select(query, &evaluate_select(graph, query), &returned),
                );
            }
            Err(why) => select.not_expressible(&case.id, &case.description, why),
        }
    }
    select
}

/// Every corpus query through one server. `suites` names the find, explain
/// and profile suites.
async fn run_corpus(client: &Client, graph: &Graph, suites: [&'static str; 3]) -> [SurfaceRun; 3] {
    let [mut find, mut explain, mut profile] = suites.map(SurfaceRun::new);
    for case in corpus(graph) {
        let query = &case.query;
        let expected = evaluate(graph, query);

        match mcp_arguments(query) {
            Ok(arguments) => {
                let found = call(client, "grm_node_find", &arguments)
                    .await
                    .and_then(|result| keys_from_json(query, &result));
                find.record(
                    &case.id,
                    format!("grm_node_find {arguments}"),
                    judge(query, &expected, &found),
                );
            }
            Err(why) => find.not_expressible(&case.id, &case.description, why),
        }

        // Explain and profile take a command line, not structured arguments.
        let line = command_line(query);
        let arguments = json!({"command": line});
        let explained = call(client, "grm_explain", &arguments).await.map(|_| ());
        explain.record(
            &case.id,
            format!("grm_explain {arguments}"),
            judge_explain(&expected, &explained),
        );
        let profiled = call(client, "grm_profile", &arguments)
            .await
            .and_then(|profile| {
                profile["result_rows"]
                    .as_u64()
                    .ok_or_else(|| format!("no result_rows in: {profile}"))
            });
        profile.record(
            &case.id,
            format!("grm_profile {arguments}"),
            judge_profile(&expected, &profiled),
        );
    }
    [find, explain, profile]
}

#[tokio::test]
async fn local_mode_mcp_matches_the_reference_evaluator() {
    let graph = reference_graph();
    let client = server(None).await;
    let keys = load(&client, &graph).await;
    let runs = run_corpus(
        &client,
        &graph,
        ["mcp-local", "mcp-local-explain", "mcp-local-profile"],
    )
    .await;
    let select = run_select_corpus(&client, &graph, "mcp-local", "mcp-local-select", &keys).await;
    client.cancel().await.expect("stop grm-mcp");
    finish(runs.into_iter().chain([select]));
}

#[tokio::test]
async fn grpc_mode_mcp_matches_the_reference_evaluator() {
    let graph = reference_graph();
    let service = ServiceHarness::start(&graph).await;
    let client = server(Some(&service.endpoint)).await;
    let runs = run_corpus(
        &client,
        &graph,
        ["mcp-grpc", "mcp-grpc-explain", "mcp-grpc-profile"],
    )
    .await;
    let keys = (service.node_keys.clone(), service.edge_keys.clone());
    let select = run_select_corpus(&client, &graph, "mcp-grpc", "mcp-grpc-select", &keys).await;
    client.cancel().await.expect("stop grm-mcp");
    service.stop().await;
    finish(runs.into_iter().chain([select]));
}
