//! Query conformance kit for GRM. Dev-only; see the README.
//!
//! - [`graph`]: the fixed reference graph.
//! - [`evaluator`]: the independent reference evaluator.
//! - [`corpus`]: the generated query corpus.
//! - [`compare`]: how an engine's rows are judged against the evaluator.
//! - [`answers`]: the checked-in expected answers, for tests outside Rust.
//! - [`known`]: the checked-in list of known failures.
//! - [`inexpressible`]: the checked-in list of queries a surface cannot write.
//! - [`engine`]: the in-memory engine, through structured `node.find`.
//! - [`surface`]: the corpus written for the other surfaces, and the
//!   bookkeeping of a suite that runs it there.
//! - [`service`]: a throwaway workspace service holding the reference graph.
//! - [`select`]: the same kit for `select`, the typed request that returns
//!   rows of several columns.

pub mod answers;
pub mod compare;
pub mod corpus;
pub mod engine;
pub mod evaluator;
pub mod graph;
pub mod inexpressible;
pub mod known;
pub mod query;
pub mod select;
pub mod service;
pub mod surface;
pub mod value;

use std::path::PathBuf;

/// A path inside this crate's directory.
pub fn crate_path(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative)
}

/// Set this to `1` to rewrite the files under `expected/` instead of
/// failing when they are stale.
pub const UPDATE_ENV: &str = "GRM_CONFORMANCE_UPDATE";

/// Compare `current` with the checked-in file, or rewrite the file when
/// [`UPDATE_ENV`] is set. `Err` says how to refresh it.
pub fn check_or_update(relative: &str, current: &str) -> Result<(), String> {
    let path = crate_path(relative);
    if std::env::var(UPDATE_ENV).is_ok_and(|value| value == "1") {
        return std::fs::write(&path, current).map_err(|err| format!("write {relative}: {err}"));
    }
    let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
    if on_disk == current {
        return Ok(());
    }
    Err(format!(
        "grm-query-conformance/{relative} is stale. Run the test again with {UPDATE_ENV}=1, \
         then review the diff before committing it."
    ))
}
