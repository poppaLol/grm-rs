//! The checked-in list of known failures, `known_failures.json`.
//!
//! A check that is listed must fail, and a check that fails must be listed.
//! That keeps the suite green while the engine bugs are open, makes a new
//! disagreement fail the suite, and stops the list rotting: when a bug is
//! fixed the suite fails until its entries are removed.
//!
//! Every suite belongs to one surface: the engine itself, or one of the layers
//! that translate their own input into the typed request. A group names the
//! surface it applies to, and every check in it must come from a suite of
//! that surface.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct KnownFailures {
    pub groups: Vec<Group>,
}

/// The surface of the in-memory engine, and of a group that names none.
pub const ENGINE: &str = "engine";

/// Every suite, with the surface it runs against.
pub const SUITES: [(&str, &str); 42] = [
    ("conformance", ENGINE),
    ("select", ENGINE),
    ("select-pages", ENGINE),
    ("select-find", ENGINE),
    ("select-aggregate", ENGINE),
    ("select-aggregate-rows", ENGINE),
    ("pages", ENGINE),
    ("limit-prefix", ENGINE),
    ("filter-narrows", ENGINE),
    ("root-of-edge", ENGINE),
    ("mirror", ENGINE),
    ("partition", ENGINE),
    ("profile-rows", ENGINE),
    ("grpc", "grpc-service"),
    ("grpc-explain", "grpc-service"),
    ("grpc-profile", "grpc-service"),
    ("grpc-select", "grpc-service"),
    ("grpc-select-aggregate", "grpc-service"),
    ("cli-service", "cli-service"),
    ("cli-service-explain", "cli-service"),
    ("cli-service-profile", "cli-service"),
    ("cli-service-select", "cli-service"),
    ("gateway", "flight-deck-gateway"),
    ("gateway-explain", "flight-deck-gateway"),
    ("gateway-profile", "flight-deck-gateway"),
    ("gateway-select", "flight-deck-gateway"),
    ("mcp-local", "mcp-local"),
    ("mcp-local-explain", "mcp-local"),
    ("mcp-local-profile", "mcp-local"),
    ("mcp-local-select", "mcp-local"),
    ("mcp-grpc", "mcp-grpc"),
    ("mcp-grpc-explain", "mcp-grpc"),
    ("mcp-grpc-profile", "mcp-grpc"),
    ("mcp-grpc-select", "mcp-grpc"),
    ("python-embedded", "python-embedded"),
    ("python-embedded-explain", "python-embedded"),
    ("python-embedded-profile", "python-embedded"),
    ("python-embedded-select", "python-embedded"),
    ("python-service", "python-service"),
    ("python-service-explain", "python-service"),
    ("python-service-profile", "python-service"),
    ("python-service-select", "python-service"),
];

/// The surface a suite runs against, or `None` for an unknown suite.
pub fn surface_of(suite: &str) -> Option<&'static str> {
    SUITES
        .iter()
        .find(|(name, _)| *name == suite)
        .map(|(_, surface)| *surface)
}

/// What stands in the `issue` field until an issue is filed.
pub const UNFILED: &str = "UNFILED";

fn engine() -> String {
    ENGINE.to_string()
}

/// Failures with one apparent cause. Ten cases with one cause are one finding.
#[derive(Debug, Deserialize)]
pub struct Group {
    pub cause: String,
    /// The surface the failures are seen on: `engine`, or one of the surfaces
    /// in [`SUITES`]. A group with no surface is an engine group.
    #[serde(default = "engine")]
    pub surface: String,
    /// `engine-bug`, `surface-bug` when the engine is right and the surface's
    /// translation is wrong, or `open-question` when no stated rule decides
    /// it.
    pub status: String,
    /// One line: what the engine does wrong.
    pub wrong_behaviour: String,
    /// The rule that decides it.
    pub rule: String,
    /// How sure we are that the engine is the wrong side, and why.
    pub confidence: String,
    /// A link to the issue, or `UNFILED` until one is filed.
    pub issue: String,
    pub checks: Vec<Check>,
}

#[derive(Debug, Deserialize)]
pub struct Check {
    /// `<suite>/<case id>`, for example `conformance/q-0123456789`.
    pub id: String,
    /// The query as the surface takes it: a CLI-style line, or the
    /// surface's own call.
    pub repro: String,
}

pub fn load() -> KnownFailures {
    let text = std::fs::read_to_string(crate::crate_path("known_failures.json"))
        .expect("known_failures.json is readable");
    serde_json::from_str(&text).expect("known_failures.json is valid")
}

/// Reconcile one suite's failures with the list.
///
/// `ran` maps the id of every check the suite ran to its reproduction line
/// and `failed` maps each failing id to what went wrong. Ids carry the
/// suite's name as a prefix. `Err` lists new failures, listed checks that now
/// pass, and listed checks that no longer exist.
pub fn reconcile(
    suite: &str,
    ran: &BTreeMap<String, String>,
    failed: &BTreeMap<String, String>,
) -> Result<(), String> {
    let prefix = format!("{suite}/");
    let known = load();
    let listed = known
        .groups
        .iter()
        .flat_map(|group| &group.checks)
        .filter(|check| check.id.starts_with(&prefix))
        .map(|check| check.id.clone())
        .collect::<BTreeSet<_>>();

    let mut problems = Vec::new();
    for (id, what) in failed {
        if !listed.contains(id) {
            problems.push(format!(
                "NEW FAILURE {id}\n  {}\n  {what}",
                ran.get(id).map_or("", String::as_str)
            ));
        }
    }
    for id in &listed {
        if !ran.contains_key(id) {
            problems.push(format!(
                "LISTED BUT GONE {id}: a known failure must stay in the corpus"
            ));
        } else if !failed.contains_key(id) {
            problems.push(format!(
                "LISTED BUT PASSING {id}: remove it from known_failures.json\n  {}",
                ran[id]
            ));
        }
    }
    if problems.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} problem(s) in suite '{suite}' ({} checks ran, {} failed, {} listed):\n{}",
        problems.len(),
        ran.len(),
        failed.len(),
        listed.len(),
        problems.join("\n")
    ))
}
