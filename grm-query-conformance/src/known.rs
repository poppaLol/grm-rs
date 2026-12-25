//! The checked-in list of known failures, `known_failures.json`.
//!
//! A check that is listed must fail, and a check that fails must be listed.
//! That keeps the suite green while the engine bugs are open, makes a new
//! disagreement fail the suite, and stops the list rotting: when a bug is
//! fixed the suite fails until its entries are removed.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct KnownFailures {
    pub groups: Vec<Group>,
}

/// Failures with one apparent cause. Ten cases with one cause are one finding.
#[derive(Debug, Deserialize)]
pub struct Group {
    pub cause: String,
    /// `engine-bug`, or `open-question` when no stated rule decides it.
    pub status: String,
    /// One line: what the engine does wrong.
    pub wrong_behaviour: String,
    /// The rule that decides it.
    pub rule: String,
    /// How sure we are that the engine is the wrong side, and why.
    pub confidence: String,
    /// A link to the issue, or `TODO` until one is filed.
    pub issue: String,
    pub checks: Vec<Check>,
}

#[derive(Debug, Deserialize)]
pub struct Check {
    /// `<suite>/<case id>`, for example `conformance/q-0123456789`.
    pub id: String,
    /// The query, as a CLI-style line.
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
