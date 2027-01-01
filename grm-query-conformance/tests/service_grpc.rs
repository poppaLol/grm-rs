//! Step 5a: every corpus query through the gRPC workspace service, as a
//! typed protobuf request, against the reference evaluator. Explain and
//! profile go the same way, and so does every case of the select corpus.

use grm_query_conformance::compare::judge;
use grm_query_conformance::corpus::corpus;
use grm_query_conformance::engine::{node_find_request, returned_rows, select_request};
use grm_query_conformance::evaluator::evaluate;
use grm_query_conformance::graph::{KEY, reference_graph};
use grm_query_conformance::query::Ret;
use grm_query_conformance::select::aggregate_corpus::aggregate_corpus;
use grm_query_conformance::select::compare::judge_select;
use grm_query_conformance::select::corpus::select_corpus;
use grm_query_conformance::select::evaluator::evaluate_select;
use grm_query_conformance::service::ServiceHarness;
use grm_query_conformance::surface::{
    SurfaceRun, aggregate_cases_for_surface, finish, judge_explain, judge_profile,
    select_cases_for_surface,
};
use grm_rs::{ExplainRequest, ProfileRequest, QueryRequest};
use serde_json::Value;

fn key(props: &std::collections::BTreeMap<String, Value>) -> Result<String, String> {
    props
        .get(KEY)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("a row has no key: {props:?}"))
}

#[tokio::test]
async fn grpc_service_matches_the_reference_evaluator() {
    let graph = reference_graph();
    let service = ServiceHarness::start(&graph).await;
    let mut client = service.client().await;

    let mut find = SurfaceRun::new("grpc");
    let mut explain = SurfaceRun::new("grpc-explain");
    let mut profile = SurfaceRun::new("grpc-profile");
    for case in corpus(&graph) {
        let query = &case.query;
        let expected = evaluate(&graph, query);
        let request = node_find_request(query);

        let found = match client.find_node_results(request.clone()).await {
            Ok(result) if !query.via.is_empty() && query.ret == Ret::Edge => {
                result.edges.iter().map(|edge| key(&edge.props)).collect()
            }
            Ok(result) => result.nodes.iter().map(|node| key(&node.props)).collect(),
            Err(err) => Err(err.to_string()),
        };
        find.record(&case.id, &case.description, judge(query, &expected, &found));

        let explained = client
            .explain(ExplainRequest {
                query: QueryRequest::NodeFind(request.clone()),
            })
            .await
            .map(|_| ())
            .map_err(|err| err.to_string());
        explain.record(
            &case.id,
            format!("session.explain {}", case.description),
            judge_explain(&expected, &explained),
        );

        let profiled = client
            .profile(ProfileRequest {
                query: QueryRequest::NodeFind(request),
            })
            .await
            .map(|profile| profile.row_count)
            .map_err(|err| err.to_string());
        profile.record(
            &case.id,
            format!("session.profile {}", case.description),
            judge_profile(&expected, &profiled),
        );
    }

    client.close().await.expect("close the client");
    service.stop().await;
    finish([find, explain, profile]);
}

/// Every case of the select corpus through the service: a typed protobuf
/// `SelectRequest` sent by the Rust client, and the typed rows it returns,
/// against the select evaluator.
#[tokio::test]
async fn grpc_service_select_matches_the_reference_evaluator() {
    let graph = reference_graph();
    let service = ServiceHarness::start(&graph).await;
    let mut client = service.client().await;

    let cases = select_cases_for_surface(&graph, "grpc-service");
    assert_eq!(
        cases.len(),
        select_corpus(&graph).len(),
        "the service runs the whole select corpus"
    );
    let mut select = SurfaceRun::new("grpc-select");
    for case in cases {
        let query = &case.query;
        let expected = evaluate_select(&graph, query);
        let returned = match client.select(select_request(query)).await {
            Ok(response) => returned_rows(
                &graph,
                query,
                response,
                &service.node_keys,
                &service.edge_keys,
            ),
            Err(err) => Err(err.to_string()),
        };
        select.record(
            &case.id,
            &case.description,
            judge_select(query, &expected, &returned),
        );
    }

    client.close().await.expect("close the client");
    service.stop().await;
    finish([select]);
}

/// Every case of the aggregate corpus through the service: the aggregates
/// travel as typed protobuf messages, and the totals come back as typed
/// value cells, judged against the select evaluator.
#[tokio::test]
async fn grpc_service_aggregated_select_matches_the_reference_evaluator() {
    let graph = reference_graph();
    let service = ServiceHarness::start(&graph).await;
    let mut client = service.client().await;

    let cases = aggregate_cases_for_surface(&graph, "grpc-service");
    assert_eq!(
        cases.len(),
        aggregate_corpus(&graph).len(),
        "the service runs the whole aggregate corpus"
    );
    let mut aggregate = SurfaceRun::new("grpc-select-aggregate");
    for case in cases {
        let query = &case.query;
        let expected = evaluate_select(&graph, query);
        let returned = match client.select(select_request(query)).await {
            Ok(response) => returned_rows(
                &graph,
                query,
                response,
                &service.node_keys,
                &service.edge_keys,
            ),
            Err(err) => Err(err.to_string()),
        };
        aggregate.record(
            &case.id,
            &case.description,
            judge_select(query, &expected, &returned),
        );
    }

    client.close().await.expect("close the client");
    service.stop().await;
    finish([aggregate]);
}
