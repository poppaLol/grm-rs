//! The query conformance corpus through the service-mode CLI: every query is
//! typed as command text into one `grm session` that talks to a throwaway
//! workspace service, and what it prints is compared with the reference
//! evaluator's answer. The select corpus goes the same way, as `select`
//! command text. See `grm-query-conformance`.

use std::io::Write;
use std::process::{Command, Stdio};

use grm_query_conformance::compare::judge;
use grm_query_conformance::corpus::corpus;
use grm_query_conformance::engine::returned_json_objects;
use grm_query_conformance::evaluator::evaluate;
use grm_query_conformance::graph::reference_graph;
use grm_query_conformance::select::compare::judge_select;
use grm_query_conformance::select::corpus::select_corpus;
use grm_query_conformance::select::evaluator::evaluate_select;
use grm_query_conformance::service::{ServiceHarness, WORKSPACE};
use grm_query_conformance::surface::{
    NotExpressible, SurfaceRun, command_line, finish, judge_explain, judge_profile, keys_from_json,
    select_cases_for_surface, select_command_line, select_retypes_a_string,
};
use serde_json::{Value, json};

const PROMPT: &str = "grm(service)> ";

/// Runs every line in one service-mode `grm session` and returns what it
/// printed after each. Standard input is written from another thread, so the
/// session cannot stall on a full pipe while its output is unread.
fn run_session(endpoint: &str, lines: Vec<String>) -> Vec<String> {
    let count = lines.len();
    let mut child = Command::new(env!("CARGO_BIN_EXE_grm"))
        .arg("session")
        .env("GRM_BACKEND", "grpc")
        .env("GRM_SERVICE_ENDPOINT", endpoint)
        .env("GRM_WORKSPACE_REF", WORKSPACE)
        .env("GRM_SERVICE_WORKSPACE_MODE", "open")
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start grm session");
    let mut stdin = child.stdin.take().expect("piped stdin");
    let writer = std::thread::spawn(move || {
        for line in lines {
            writeln!(stdin, "{line}").expect("write a command");
        }
        writeln!(stdin, "session.exit").expect("write session.exit");
    });
    let output = child.wait_with_output().expect("grm session ends");
    writer.join().expect("the commands were written");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 output");
    assert!(
        output.status.success(),
        "grm session failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // One section follows each prompt; the last prompt read `session.exit`.
    let mut sections = stdout
        .split(PROMPT)
        .skip(1)
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert_eq!(sections.len(), count + 1, "one prompt for each command");
    sections.pop();
    sections
}

/// The rows of a `format=jsonl` find, or the error the session printed.
fn found_rows(section: &str) -> Result<Value, String> {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for line in section.lines().filter(|line| !line.trim().is_empty()) {
        let row = serde_json::from_str::<Value>(line).map_err(|_| section.trim().to_string())?;
        match row.get("kind").and_then(Value::as_str) {
            Some("node") => nodes.push(row),
            Some("edge") => edges.push(row),
            _ => return Err(section.trim().to_string()),
        }
    }
    Ok(json!({"nodes": nodes, "edges": edges}))
}

fn explained(section: &str) -> Result<(), String> {
    if section.starts_with("Current logical plan for ") {
        Ok(())
    } else {
        Err(section.trim().to_string())
    }
}

fn profiled_rows(section: &str) -> Result<u64, String> {
    if !section.starts_with("Profile for ") {
        return Err(section.trim().to_string());
    }
    section
        .lines()
        .find_map(|line| line.strip_prefix("Result rows: "))
        .and_then(|rows| rows.trim().parse().ok())
        .ok_or_else(|| format!("no result rows in: {section}"))
}

#[tokio::test]
async fn service_mode_cli_matches_the_reference_evaluator() {
    let graph = reference_graph();
    let service = ServiceHarness::start(&graph).await;

    let mut find = SurfaceRun::new("cli-service");
    let mut explain = SurfaceRun::new("cli-service-explain");
    let mut profile = SurfaceRun::new("cli-service-profile");
    let mut written = Vec::new();
    let mut lines = Vec::new();
    for case in corpus(&graph) {
        let line = command_line(&case.query);
        lines.push(format!("{line} format=jsonl"));
        lines.push(format!("session.explain {line}"));
        lines.push(format!("session.profile {line}"));
        written.push(case);
    }

    let endpoint = service.endpoint.clone();
    let commands = lines.clone();
    let sections = tokio::task::spawn_blocking(move || run_session(&endpoint, commands))
        .await
        .expect("the session ran");
    service.stop().await;

    for (case, (lines, sections)) in written.iter().zip(lines.chunks(3).zip(sections.chunks(3))) {
        let query = &case.query;
        let expected = evaluate(&graph, query);
        let found = found_rows(&sections[0]).and_then(|rows| keys_from_json(query, &rows));
        find.record(&case.id, &lines[0], judge(query, &expected, &found));
        explain.record(
            &case.id,
            &lines[1],
            judge_explain(&expected, &explained(&sections[1])),
        );
        profile.record(
            &case.id,
            &lines[2],
            judge_profile(&expected, &profiled_rows(&sections[2])),
        );
    }
    finish([find, explain, profile]);
}

/// The rows of a `format=jsonl` select, one JSON object a line, or the error
/// the session printed.
fn selected_rows(section: &str) -> Result<Vec<Value>, String> {
    section
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .filter(Value::is_object)
                .ok_or_else(|| section.trim().to_string())
        })
        .collect()
}

/// Every case of the select corpus as `select` command text in one
/// service-mode session. The CLI reads the text into the typed request and
/// types its filter values from the schema; the service is sent the typed
/// request.
#[tokio::test]
async fn service_mode_cli_select_matches_the_reference_evaluator() {
    let graph = reference_graph();
    let service = ServiceHarness::start(&graph).await;

    let cases = select_cases_for_surface(&graph, "cli-service");
    assert_eq!(
        cases.len(),
        select_corpus(&graph).len(),
        "the CLI runs the whole select corpus"
    );
    let mut select = SurfaceRun::new("cli-service-select");
    let mut written = Vec::new();
    let mut lines = Vec::new();
    for case in cases {
        let line = if select_retypes_a_string(&graph, &case.query) {
            Err(NotExpressible::StringTypedFromSchema)
        } else {
            select_command_line(&case.query)
        };
        match line {
            Ok(line) => {
                lines.push(format!("{line} format=jsonl"));
                written.push(case);
            }
            Err(why) => select.not_expressible(&case.id, &case.description, why),
        }
    }

    let endpoint = service.endpoint.clone();
    let commands = lines.clone();
    let sections = tokio::task::spawn_blocking(move || run_session(&endpoint, commands))
        .await
        .expect("the session ran");

    for (case, (line, section)) in written.iter().zip(lines.iter().zip(&sections)) {
        let query = &case.query;
        let expected = evaluate_select(&graph, query);
        let returned = selected_rows(section).and_then(|rows| {
            returned_json_objects(&graph, query, &rows, &service.node_keys, &service.edge_keys)
        });
        select.record(&case.id, line, judge_select(query, &expected, &returned));
    }
    service.stop().await;
    finish([select]);
}
