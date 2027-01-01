//! Step 1: every corpus query, in-memory engine against the reference
//! evaluator.

use std::collections::{BTreeMap, BTreeSet};

use grm_query_conformance::answers::{ANSWERS_FILE, GRAPH_FILE, render, render_graph};
use grm_query_conformance::compare::judge;
use grm_query_conformance::corpus::{corpus, undecided};
use grm_query_conformance::engine::Engine;
use grm_query_conformance::evaluator::{Outcome, evaluate};
use grm_query_conformance::graph::reference_graph;
use grm_query_conformance::select::corpus::select_corpus;
use grm_query_conformance::surface::{NotExpressible, command_line};
use grm_query_conformance::value::Kind;
use grm_query_conformance::value::Val;
use grm_query_conformance::{check_or_update, inexpressible, known};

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

#[test]
fn graph_file_is_current() {
    if let Err(message) = check_or_update(GRAPH_FILE, &render_graph(&reference_graph())) {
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

/// A listed check with a misspelt suite would never be reconciled, and one
/// listed under another surface would mislead.
#[test]
fn every_known_failure_names_a_suite_a_surface_and_a_status() {
    let mut ids = BTreeSet::new();
    for group in known::load().groups {
        assert!(
            ["engine-bug", "surface-bug", "open-question"].contains(&group.status.as_str()),
            "unknown status '{}' for '{}'",
            group.status,
            group.cause
        );
        assert!(
            known::SUITES
                .iter()
                .any(|(_, surface)| *surface == group.surface),
            "unknown surface '{}' for '{}'",
            group.surface,
            group.cause
        );
        assert_eq!(
            group.status == "engine-bug",
            group.surface == known::ENGINE && group.status != "open-question",
            "'{}': an engine group is an engine-bug, a surface group a surface-bug",
            group.cause
        );
        assert!(
            group.issue == known::UNFILED || group.issue.starts_with("https://"),
            "'{}': the issue is a link, or {} until one is filed",
            group.cause,
            known::UNFILED
        );
        assert!(!group.checks.is_empty(), "'{}' lists no check", group.cause);
        for check in group.checks {
            let suite = check.id.split('/').next().unwrap_or_default();
            assert_eq!(
                known::surface_of(suite),
                Some(group.surface.as_str()),
                "{} is not a check of the surface '{}'",
                check.id,
                group.surface
            );
            assert!(!check.repro.is_empty(), "{} has no reproduction", check.id);
            assert!(ids.insert(check.id.clone()), "{} is listed twice", check.id);
        }
    }
}

/// A group of the not-expressible list names suites that exist and a reason a
/// renderer gives.
#[test]
fn every_not_expressible_group_names_suites_and_a_reason() {
    let reasons = [
        NotExpressible::DuplicateFilterKey,
        NotExpressible::GatewayReturnEdge,
        NotExpressible::StringTypedFromSchema,
        NotExpressible::SelectTextSeparator,
        NotExpressible::SelectTextOrderTerm,
    ]
    .map(NotExpressible::reason);
    let graph = reference_graph();
    // A case of either corpus: find ids begin `q-` and select ids `s-`.
    let cases = corpus(&graph)
        .into_iter()
        .map(|case| (case.id, case.description))
        .chain(
            select_corpus(&graph)
                .into_iter()
                .map(|case| (case.id, case.description)),
        )
        .collect::<BTreeMap<_, _>>();
    for group in inexpressible::load().groups {
        assert!(
            reasons.contains(&group.reason.as_str()),
            "unknown reason '{}'",
            group.reason
        );
        assert!(
            !group.explanation.is_empty(),
            "'{}' is not explained",
            group.reason
        );
        assert!(
            !group.suites.is_empty(),
            "'{}' names no suite",
            group.reason
        );
        for suite in &group.suites {
            assert!(
                known::surface_of(suite).is_some_and(|surface| surface != known::ENGINE),
                "'{suite}' is not a surface suite"
            );
        }
        let mut ids = BTreeSet::new();
        for case in &group.cases {
            assert!(ids.insert(&case.id), "{} is listed twice", case.id);
            assert_eq!(
                cases.get(&case.id),
                Some(&case.repro),
                "{}: the reproduction is the case's description",
                case.id
            );
        }
    }
}

/// The renderer's reading of the command grammar, checked against the
/// grammar itself: every query of the corpus has a command line, and the line
/// parses back to the query's terms. That includes an empty value and a value
/// that holds an operator, which the renderer writes in quotes.
#[test]
fn command_lines_read_back_as_the_query() {
    use grm_query_conformance::query::Filter;
    use grm_rs::runtime::{SessionCommand, parse_command_line};

    let term = |prefix: &str, filter: &Filter| {
        let value = match &filter.value {
            Val::String(text)
            | Val::Bytes(text)
            | Val::Decimal(text)
            | Val::Date(text)
            | Val::DateTime(text)
            | Val::Duration(text)
            | Val::Uuid(text) => text.clone(),
            Val::Int(int) => int.to_string(),
            Val::Float(float) => format!("{float:?}"),
            Val::Bool(flag) => flag.to_string(),
        };
        // The grammar keeps `=` out of the key and every other operator in
        // it, with `!=` shortened to `!`.
        let symbol = match filter.op.symbol() {
            "=" => "",
            "!=" => "!",
            other => other,
        };
        (format!("{prefix}{}{symbol}", filter.field), value)
    };
    let graph = reference_graph();
    let mut empty_values = 0;
    let mut operator_values = 0;
    for case in corpus(&graph) {
        let query = &case.query;
        let mut wanted = Vec::new();
        wanted.extend(query.root_filters.iter().map(|filter| term("", filter)));
        wanted.extend(query.end_filters.iter().map(|filter| term("end.", filter)));
        wanted.extend(
            query
                .edge_filters
                .iter()
                .map(|filter| term("edge.", filter)),
        );
        let filters = |terms: &[grm_rs::QueryTerm]| {
            let mut found = terms
                .iter()
                .filter(|term| {
                    !["via", "return", "order", "limit", "offset"].contains(&term.key.as_str())
                })
                .map(|term| (term.key.clone(), term.value.clone()))
                .collect::<Vec<_>>();
            found.sort();
            found
        };
        wanted.sort();
        let line = command_line(query);
        let Ok(SessionCommand::NodeFind { model_name, terms }) = parse_command_line(&line) else {
            panic!("{}: `{line}` does not parse as node.find", case.id);
        };
        assert_eq!(model_name, query.root, "{}: `{line}`", case.id);
        assert_eq!(filters(&terms), wanted, "{}: `{line}`", case.id);
        // Written without quotes these would be refused or read as another
        // query, so the corpus does try the two rules quotes follow.
        empty_values += wanted.iter().filter(|(_, value)| value.is_empty()).count();
        operator_values += wanted
            .iter()
            .filter(|(_, value)| ["!=", ">=", "<=", ">", "<", "~", "="].contains(&value.as_str()))
            .count();
    }
    assert!(empty_values > 0, "the corpus has empty filter values");
    assert!(
        operator_values > 0,
        "the corpus has filter values that are an operator"
    );
}
