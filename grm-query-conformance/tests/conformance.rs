//! Step 1: every corpus query, in-memory engine against the reference
//! evaluator.

use std::collections::{BTreeMap, BTreeSet};

use grm_query_conformance::answers::{ANSWERS_FILE, render};
use grm_query_conformance::compare::judge;
use grm_query_conformance::corpus::{corpus, undecided};
use grm_query_conformance::engine::Engine;
use grm_query_conformance::evaluator::{Outcome, evaluate};
use grm_query_conformance::graph::reference_graph;
use grm_query_conformance::value::Kind;
use grm_query_conformance::{check_or_update, known};

#[tokio::test]
async fn engine_matches_the_reference_evaluator() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;

    let mut ran = BTreeMap::new();
    let mut failed = BTreeMap::new();
    for case in corpus(&graph) {
        let id = format!("conformance/{}", case.id);
        let expected = evaluate(&graph, &case.query);
        let actual = engine.keys(&case.query).await;
        if let Err(what) = judge(&case.query, &expected, &actual) {
            failed.insert(id.clone(), what);
        }
        ran.insert(id, case.description);
    }

    if let Err(report) = known::reconcile("conformance", &ran, &failed) {
        panic!("{report}");
    }
}

#[test]
fn expected_answers_file_is_current() {
    let graph = reference_graph();
    let text = render(&graph, &corpus(&graph));
    if let Err(message) = check_or_update(ANSWERS_FILE, &text) {
        panic!("{message}");
    }
}

/// Not a verdict: this only records what the engine does today for queries
/// the project has not decided, so a change in behaviour is seen.
#[tokio::test]
async fn undecided_record_is_current() {
    let graph = reference_graph();
    let engine = Engine::load(&graph).await;
    let json = |text: &str| serde_json::to_string(text).unwrap();

    let mut records = Vec::new();
    for (case, why) in undecided() {
        let observed = match engine.keys(&case.query).await {
            Ok(keys) => format!(
                r#"{{"outcome":"rows","keys":{}}}"#,
                serde_json::to_string(&keys).unwrap()
            ),
            Err(message) => format!(r#"{{"outcome":"error","message":{}}}"#, json(&message)),
        };
        records.push(format!(
            r#"{{"id":{},"description":{},"undecided":{},"query":{},"engine_today":{observed}}}"#,
            json(&case.id),
            json(&case.description),
            json(why),
            serde_json::to_string(&case.query).unwrap()
        ));
    }
    let text = format!("[\n{}\n]\n", records.join(",\n"));
    if let Err(message) = check_or_update("expected/undecided.json", &text) {
        panic!("{message}");
    }
}

#[test]
fn corpus_is_deterministic_with_unique_ids_and_decided_answers() {
    let graph = reference_graph();
    let first = corpus(&graph);
    let second = corpus(&graph);
    assert_eq!(first.len(), second.len());
    let mut ids = BTreeSet::new();
    for (left, right) in first.iter().zip(&second) {
        assert_eq!(left.id, right.id);
        assert_eq!(left.query, right.query);
        assert!(ids.insert(left.id.clone()), "duplicate id {}", left.id);
        assert!(
            !matches!(evaluate(&graph, &left.query), Outcome::Undecided(_)),
            "{} is undecided: {}",
            left.id,
            left.description
        );
    }
    assert!(first.len() >= 300, "corpus has only {} cases", first.len());

    for (case, why) in undecided() {
        assert!(
            !ids.contains(&case.id),
            "undecided query in the corpus: {why}"
        );
    }
}

#[test]
fn reference_graph_has_the_awkward_shapes() {
    let graph = reference_graph();
    assert_eq!(graph.nodes.len(), 25);
    assert_eq!(graph.edges.len(), 42);

    let mut keys = BTreeSet::new();
    for key in graph
        .nodes
        .iter()
        .map(|node| node.key)
        .chain(graph.edges.iter().map(|edge| edge.key))
    {
        assert!(keys.insert(key), "duplicate key {key}");
    }

    // Every value kind is held by some field, and by some row.
    let fields = graph
        .node_models
        .iter()
        .flat_map(|model| &model.fields)
        .chain(graph.edge_models.iter().flat_map(|model| &model.fields));
    let declared = fields.map(|field| field.kind).collect::<BTreeSet<_>>();
    let stored = graph
        .nodes
        .iter()
        .flat_map(|node| node.props.values())
        .map(|value| value.kind())
        .collect::<BTreeSet<_>>();
    for kind in Kind::ALL {
        assert!(declared.contains(&kind), "no {} field", kind.keyword());
        assert!(stored.contains(&kind), "no {} value", kind.keyword());
    }

    // Optional fields are missing on about a third of the Item rows.
    let items = graph
        .nodes
        .iter()
        .filter(|node| node.model == "Item")
        .collect::<Vec<_>>();
    let item_model = graph.node_model("Item").unwrap();
    let optional = item_model.fields.len() - 1;
    let present: usize = items.iter().map(|item| item.props.len() - 1).sum();
    let missing = items.len() * optional - present;
    assert!(
        missing * 4 >= items.len() * optional && missing * 2 <= items.len() * optional,
        "{missing} of {} optional Item values are missing",
        items.len() * optional
    );

    let edge = |key: &str| graph.edges.iter().find(|edge| edge.key == key).unwrap();
    let ends = |key: &str| (edge(key).from, edge(key).to);
    assert_eq!(ends("l15"), ("i10", "i10"), "self-loop");
    assert_eq!(ends("l07"), ends("l08"), "parallel edges");
    assert_eq!((ends("l09"), ends("l10")), (("i05", "i06"), ("i06", "i05")));
    assert_eq!(
        [ends("l11"), ends("l12"), ends("l13")],
        [("i07", "i08"), ("i08", "i09"), ("i09", "i07")],
        "3-cycle"
    );
    let touches = |key: &str| {
        graph
            .edges
            .iter()
            .filter(|edge| edge.from == key || edge.to == key)
            .count()
    };
    assert_eq!(touches("i12"), 0, "isolated node");
    assert!(!graph.nodes.iter().any(|node| node.model == "Ghost"));
    assert!(!graph.edges.iter().any(|edge| edge.model == "GHOSTED"));
}

/// A listed check with a misspelt suite would never be reconciled.
#[test]
fn every_known_failure_names_a_suite_and_a_status() {
    const SUITES: [&str; 8] = [
        "conformance",
        "pages",
        "limit-prefix",
        "filter-narrows",
        "root-of-edge",
        "mirror",
        "partition",
        "profile-rows",
    ];
    let mut ids = BTreeSet::new();
    for group in known::load().groups {
        assert!(
            ["engine-bug", "open-question"].contains(&group.status.as_str()),
            "unknown status '{}' for '{}'",
            group.status,
            group.cause
        );
        assert!(!group.checks.is_empty(), "'{}' lists no check", group.cause);
        for check in group.checks {
            let suite = check.id.split('/').next().unwrap_or_default();
            assert!(SUITES.contains(&suite), "unknown suite in {}", check.id);
            assert!(!check.repro.is_empty(), "{} has no reproduction", check.id);
            assert!(ids.insert(check.id.clone()), "{} is listed twice", check.id);
        }
    }
}
