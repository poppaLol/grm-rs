//! The query conformance corpus through the MCP server, in local mode and in
//! gRPC mode: every query is given to `grm_node_find` as structured
//! arguments, and to `grm_explain` and `grm_profile` as command text, and the
//! answers are compared with the reference evaluator's. See
//! `grm-query-conformance`.

use std::collections::BTreeMap;

use grm_query_conformance::compare::judge;
use grm_query_conformance::corpus::corpus;
use grm_query_conformance::engine::engine_value;
use grm_query_conformance::evaluator::evaluate;
use grm_query_conformance::graph::{Field, Graph, reference_graph};
use grm_query_conformance::service::{ServiceHarness, WORKSPACE};
use grm_query_conformance::surface::{
    SurfaceRun, command_line, finish, judge_explain, judge_profile, keys_from_json, mcp_arguments,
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

/// Load the reference graph through the MCP tools. A local-mode server has
/// no other way in.
async fn load(client: &Client, graph: &Graph) {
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
    }
    for edge in &graph.edges {
        let arguments = json!({
            "model": edge.model,
            "from": node_ids[edge.from],
            "to": node_ids[edge.to],
            "props": props(&edge.props),
        });
        must(
            format!("create edge {}", edge.key),
            call(client, "grm_edge_create", &arguments).await,
        );
    }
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
        match command_line(query) {
            Ok(line) => {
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
            Err(why) => {
                explain.not_expressible(&case.id, &case.description, why);
                profile.not_expressible(&case.id, &case.description, why);
            }
        }
    }
    [find, explain, profile]
}

#[tokio::test]
async fn local_mode_mcp_matches_the_reference_evaluator() {
    let graph = reference_graph();
    let client = server(None).await;
    load(&client, &graph).await;
    let runs = run_corpus(
        &client,
        &graph,
        ["mcp-local", "mcp-local-explain", "mcp-local-profile"],
    )
    .await;
    client.cancel().await.expect("stop grm-mcp");
    finish(runs);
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
    client.cancel().await.expect("stop grm-mcp");
    service.stop().await;
    finish(runs);
}
