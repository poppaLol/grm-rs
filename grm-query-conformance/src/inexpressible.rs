//! The checked-in list of queries a surface cannot write,
//! `not_expressible.json`.
//!
//! Such a query is neither a pass nor a failure on that surface. The list is
//! held to account like the known failures: a query a renderer cannot write
//! must be listed for the suite with the renderer's reason, and a listed
//! query must still be one the renderer cannot write.

use std::collections::BTreeMap;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct NotExpressibleList {
    pub groups: Vec<Group>,
}

/// Queries that the listed suites cannot write, for one reason.
#[derive(Debug, Deserialize)]
pub struct Group {
    /// The reason, as [`crate::surface::NotExpressible::reason`] gives it.
    pub reason: String,
    /// What about the surface makes the query impossible to write.
    pub explanation: String,
    /// The suites the group applies to.
    pub suites: Vec<String>,
    pub cases: Vec<Case>,
}

#[derive(Debug, Deserialize)]
pub struct Case {
    /// The case id, for example `q-0123456789`.
    pub id: String,
    /// The query, as a CLI-style line.
    pub repro: String,
}

pub const FILE: &str = "not_expressible.json";

pub fn load() -> NotExpressibleList {
    let text =
        std::fs::read_to_string(crate::crate_path(FILE)).expect("not_expressible.json is readable");
    serde_json::from_str(&text).expect("not_expressible.json is valid")
}

/// Reconcile the queries one suite could not write with the list.
///
/// `skipped` maps `<suite>/<case id>` to the query's description and the
/// renderer's reason. `Err` lists unlisted queries, queries listed for
/// another reason, and listed queries the suite could write after all.
pub fn reconcile(
    suite: &str,
    skipped: &BTreeMap<String, (String, &'static str)>,
) -> Result<(), String> {
    let mut listed = BTreeMap::new();
    for group in load().groups {
        if !group.suites.iter().any(|name| name == suite) {
            continue;
        }
        for case in group.cases {
            listed.insert(format!("{suite}/{}", case.id), group.reason.clone());
        }
    }

    let mut problems = Vec::new();
    for (id, (repro, reason)) in skipped {
        match listed.get(id) {
            None => problems.push(format!("NOT LISTED {id} ({reason})\n  {repro}")),
            Some(listed_reason) if listed_reason != reason => problems.push(format!(
                "LISTED FOR ANOTHER REASON {id}: listed as {listed_reason}, found {reason}\n  {repro}"
            )),
            Some(_) => {}
        }
    }
    for id in listed.keys() {
        if !skipped.contains_key(id) {
            problems.push(format!(
                "LISTED BUT EXPRESSIBLE {id}: remove it from {FILE}, or the case is gone"
            ));
        }
    }
    if problems.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} problem(s) with {FILE} in suite '{suite}' ({} not expressible, {} listed):\n{}",
        problems.len(),
        skipped.len(),
        listed.len(),
        problems.join("\n")
    ))
}
