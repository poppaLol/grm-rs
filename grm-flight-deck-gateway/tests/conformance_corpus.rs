//! The query conformance corpus through the gateway's query endpoint, the
//! one behind the Flight Deck query bar: every query is posted as command
//! text to a gateway in front of a throwaway workspace service, and the rows
//! it returns are compared with the reference evaluator's answer. See
//! `grm-query-conformance`.

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use grm_query_conformance::compare::judge;
use grm_query_conformance::corpus::corpus;
use grm_query_conformance::evaluator::evaluate;
use grm_query_conformance::graph::reference_graph;
use grm_query_conformance::query::Ret;
use grm_query_conformance::service::{ServiceHarness, WORKSPACE};
use grm_query_conformance::surface::{
    NotExpressible, SurfaceRun, command_line, finish, judge_explain, judge_profile, keys_from_json,
};
use serde_json::{Value, json};

/// A gateway process that is stopped when the test ends, however it ends.
struct Gateway {
    process: Child,
    client: reqwest::Client,
    url: String,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Gateway {
    async fn start(endpoint: &str) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let process = Command::new(env!("CARGO_BIN_EXE_grm-flight-deck-gateway"))
            .env_clear()
            .env("GRM_SERVICE_ENDPOINT", endpoint)
            .env("GRM_FLIGHT_DECK_GATEWAY_BIND", address.to_string())
            .stdout(Stdio::null())
            // The gateway logs one line for each upstream failure.
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let gateway = Self {
            process,
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
            url: format!("http://{address}/api/workspaces/{WORKSPACE}"),
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let ready = gateway
                    .client
                    .get(format!("{}/snapshot", gateway.url))
                    .send()
                    .await;
                if ready.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("gateway did not start");
        gateway
    }

    /// The gateway's answer to one command, or its status and message.
    async fn query(&self, command: &str) -> Result<Value, String> {
        let response = self
            .client
            .post(format!("{}/query", self.url))
            .json(&json!({"command": command}))
            .send()
            .await
            .map_err(|err| err.to_string())?;
        let status = response.status();
        if status.is_success() {
            response.json().await.map_err(|err| err.to_string())
        } else {
            let message = response.text().await.unwrap_or_default();
            Err(format!("{status}: {message}"))
        }
    }
}

/// What the gateway said to a query, to its explain and to its profile.
type Answers = (
    Result<Value, String>,
    Result<Value, String>,
    Result<Value, String>,
);

/// How many queries are with the gateway at once. Each one costs the gateway
/// a connection and an opened workspace, so one at a time is slow.
const AT_ONCE: usize = 8;

#[tokio::test(flavor = "multi_thread")]
async fn gateway_query_endpoint_matches_the_reference_evaluator() {
    let graph = reference_graph();
    let service = ServiceHarness::start(&graph).await;
    let gateway = Arc::new(Gateway::start(&service.endpoint).await);

    let mut find = SurfaceRun::new("gateway");
    let mut explain = SurfaceRun::new("gateway-explain");
    let mut profile = SurfaceRun::new("gateway-profile");
    let mut written = Vec::new();
    for case in corpus(&graph) {
        let query = &case.query;
        // What command text cannot hold comes first, so those lists are the
        // same for every surface that takes command text.
        let line = command_line(query).and_then(|line| {
            if !query.via.is_empty() && query.ret == Ret::Edge {
                Err(NotExpressible::GatewayReturnEdge)
            } else {
                Ok(line)
            }
        });
        match line {
            Ok(line) => written.push((case, line)),
            Err(why) => {
                for run in [&mut find, &mut explain, &mut profile] {
                    run.not_expressible(&case.id, &case.description, why);
                }
            }
        }
    }

    let mut answers: Vec<Option<Answers>> = vec![None; written.len()];
    for (batch, cases) in written.chunks(AT_ONCE).enumerate() {
        let mut asked = tokio::task::JoinSet::new();
        for (offset, (_, line)) in cases.iter().enumerate() {
            let gateway = Arc::clone(&gateway);
            let line = line.clone();
            asked.spawn(async move {
                let found = gateway.query(&line).await;
                let explained = gateway.query(&format!("session.explain {line}")).await;
                let profiled = gateway.query(&format!("session.profile {line}")).await;
                (batch * AT_ONCE + offset, (found, explained, profiled))
            });
        }
        while let Some(answer) = asked.join_next().await {
            let (index, answer) = answer.expect("the queries were asked");
            answers[index] = Some(answer);
        }
    }

    for ((case, line), answer) in written.iter().zip(answers) {
        let query = &case.query;
        let expected = evaluate(&graph, query);
        let (found, explained, profiled) = answer.expect("every query was asked");

        let found = found.and_then(|response| keys_from_json(query, &response["result"]));
        find.record(&case.id, line, judge(query, &expected, &found));

        explain.record(
            &case.id,
            format!("session.explain {line}"),
            judge_explain(&expected, &explained.map(|_| ())),
        );

        let profiled = profiled.and_then(|response| {
            response["evidence"]["rowCount"]
                .as_u64()
                .ok_or_else(|| format!("no row count in: {}", response["evidence"]))
        });
        profile.record(
            &case.id,
            format!("session.profile {line}"),
            judge_profile(&expected, &profiled),
        );
    }

    drop(gateway);
    service.stop().await;
    finish([find, explain, profile]);
}
