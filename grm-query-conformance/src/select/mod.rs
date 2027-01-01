//! `select`: a traversal that returns rows of several columns (ADR 0017
//! step 1).
//!
//! A select has its own neutral query form, its own reference evaluator and
//! its own corpus, beside those of `node.find`. The evaluator shares the
//! value comparison and the filter rules with the find evaluator of this
//! crate, and no code with the engine.
//!
//! - [`query`]: a select in a neutral structured form.
//! - [`evaluator`]: the independent reference evaluator.
//! - [`corpus`]: the generated select corpus.
//! - [`aggregate_corpus`]: the generated corpus of aggregated selects (ADR
//!   0017 step 2), with its own answers file,
//!   `expected/select_aggregate_answers.json`.
//! - [`compare`]: how returned rows are judged against the evaluator.
//! - [`answers`]: the checked-in expected answers,
//!   `expected/select_answers.json`.
//!
//! The engine is reached through [`crate::engine::Engine::select`], and the
//! gRPC workspace service through its Rust client. Which of the other
//! surfaces run select cases is decided in one place:
//! [`crate::surface::SELECT_SURFACES`].

pub mod aggregate_corpus;
pub mod answers;
pub mod compare;
pub mod corpus;
pub mod evaluator;
pub mod query;
