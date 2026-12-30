//! The corpus on a surface other than the engine: how a neutral query is
//! written for the surface, and how one suite's results are held to account.
//!
//! A surface takes its own input (command text, tool arguments, a typed
//! request) and translates it into the engine's request. Nothing here decides
//! an answer: a renderer writes the query the way a user of the surface
//! would, and [`SurfaceRun`] reconciles what came back with
//! `known_failures.json` and `not_expressible.json`.
//!
//! A query a surface cannot write at all is neither a pass nor a failure. The
//! renderer says so with a [`NotExpressible`] reason, and the checked-in list
//! must name exactly those queries.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::engine::engine_value;
use crate::evaluator::Outcome;
use crate::graph::Graph;
use crate::query::{Filter, Op, Query, Ret};
use crate::select::corpus::{SelectCase, select_corpus};
use crate::value::Val;
use crate::{inexpressible, known};

/// SELECT ON THE OTHER SURFACES: THE ONE LIST.
///
/// The surfaces that can send a `select`, by the names [`known::SUITES`]
/// gives them. The gRPC workspace service takes one as a typed protobuf
/// request, sent here through the Rust client (ADR 0017 step 1). The CLI,
/// the gateway, MCP and Python have no way to send one yet, so their suites
/// must not run select cases, and must not list each one as a known failure
/// either.
///
/// When a surface gains `select`, add it here and have its suite run
/// [`select_cases_for_surface`]. Nothing else skips select cases: they live
/// in their own corpus ([`crate::select::corpus::select_corpus`]) and their
/// own answers file (`expected/select_answers.json`).
pub const SELECT_SURFACES: [&str; 1] = ["grpc-service"];

/// Whether `surface` can send a select. See [`SELECT_SURFACES`].
pub fn select_on_surface(surface: &str) -> bool {
    assert!(
        surface != known::ENGINE && known::SUITES.iter().any(|(_, known)| *known == surface),
        "'{surface}' is not a surface"
    );
    SELECT_SURFACES.contains(&surface)
}

/// The select cases a suite of `surface` runs: the whole select corpus when
/// the surface is in [`SELECT_SURFACES`], none otherwise. A surface suite
/// takes its select cases from here and from nowhere else.
pub fn select_cases_for_surface(graph: &Graph, surface: &str) -> Vec<SelectCase> {
    if select_on_surface(surface) {
        select_corpus(graph)
    } else {
        Vec::new()
    }
}

/// Why a surface cannot write a query. The text is the `reason` of a group
/// in `not_expressible.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NotExpressible {
    /// Command text has no way to write an empty filter value: quotes are
    /// removed before a term is split, and a term with nothing after its
    /// operator is refused.
    EmptyValue,
    /// Command text splits a term at the first operator found in it, in a
    /// fixed order of preference. A value that holds an operator preferred
    /// over the term's own, or that makes a longer operator with it, moves
    /// the split, and quoting does not protect it.
    OperatorInValue,
    /// A filter map has one value for each `field<operator>` key.
    DuplicateFilterKey,
    /// The Flight Deck gateway refuses `return=edge` on purpose.
    GatewayReturnEdge,
}

impl NotExpressible {
    pub fn reason(self) -> &'static str {
        match self {
            NotExpressible::EmptyValue => "empty-value-in-command-text",
            NotExpressible::OperatorInValue => "operator-in-value-in-command-text",
            NotExpressible::DuplicateFilterKey => "duplicate-filter-key",
            NotExpressible::GatewayReturnEdge => "gateway-defers-return-edge",
        }
    }
}

/// The value as command text, before any quoting.
fn value_text(value: &Val) -> String {
    match value {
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
    }
}

/// The operators of a command term, in the order the command grammar looks
/// for them.
const TERM_OPERATORS: [&str; 7] = ["!=", ">=", "<=", ">", "<", "~", "="];

/// Whether the command grammar reads `key`, `symbol`, `value` back from the
/// term they make. The grammar removes quotes first, then splits the term at
/// the first occurrence of the first operator of [`TERM_OPERATORS`] that the
/// term holds anywhere, and refuses `>>` and `<<`.
fn term_reads_back(key: &str, symbol: &str, value: &str) -> Result<(), NotExpressible> {
    if value.is_empty() {
        return Err(NotExpressible::EmptyValue);
    }
    let term = format!("{key}{symbol}{value}");
    if term.contains(">>") || term.contains("<<") {
        return Err(NotExpressible::OperatorInValue);
    }
    let found = TERM_OPERATORS
        .iter()
        .find_map(|operator| term.find(operator).map(|at| (*operator, at)));
    if found == Some((symbol, key.len())) {
        Ok(())
    } else {
        Err(NotExpressible::OperatorInValue)
    }
}

/// One filter as a command token: `prefix`, field, operator and value, with
/// the value in double quotes when the tokenizer would otherwise break it.
fn filter_token(prefix: &str, filter: &Filter) -> Result<String, NotExpressible> {
    let key = format!("{prefix}{}", filter.field);
    let symbol = filter.op.symbol();
    let value = value_text(&filter.value);
    term_reads_back(&key, symbol, &value)?;
    let quoted = if value.contains(|ch: char| ch.is_whitespace() || "\"'\\".contains(ch)) {
        let mut quoted = String::from("\"");
        for ch in value.chars() {
            match ch {
                '"' => quoted.push_str("\\\""),
                '\\' => quoted.push_str("\\\\"),
                '\n' => quoted.push_str("\\n"),
                '\t' => quoted.push_str("\\t"),
                other => quoted.push(other),
            }
        }
        quoted.push('"');
        quoted
    } else {
        value
    };
    Ok(format!("{key}{symbol}{quoted}"))
}

fn order_text(query: &Query) -> Option<String> {
    if query.order.is_empty() {
        return None;
    }
    Some(
        query
            .order
            .iter()
            .map(|order| {
                let direction = if order.desc { "desc" } else { "asc" };
                format!("{}:{direction}", order.field)
            })
            .collect::<Vec<_>>()
            .join(","),
    )
}

fn via_texts(query: &Query) -> Vec<String> {
    query
        .via
        .iter()
        .map(|step| {
            format!(
                "{}:{}:{}",
                step.dir.keyword(),
                step.link.as_deref().unwrap_or("*"),
                step.end
            )
        })
        .collect()
}

/// The query as a `node.find` command line, for every surface that takes
/// command text: the CLI, the gateway's query bar and MCP explain/profile.
pub fn command_line(query: &Query) -> Result<String, NotExpressible> {
    let mut parts = vec![format!("node.find {}", query.root)];
    for filter in &query.root_filters {
        parts.push(filter_token("", filter)?);
    }
    parts.extend(via_texts(query).into_iter().map(|via| format!("via={via}")));
    for filter in &query.end_filters {
        parts.push(filter_token("end.", filter)?);
    }
    for filter in &query.edge_filters {
        parts.push(filter_token("edge.", filter)?);
    }
    if !query.via.is_empty() {
        parts.push(format!("return={}", query.ret.keyword()));
    }
    if let Some(order) = order_text(query) {
        parts.push(format!("order={order}"));
    }
    if let Some(limit) = query.limit {
        parts.push(format!("limit={limit}"));
    }
    if let Some(offset) = query.offset {
        parts.push(format!("offset={offset}"));
    }
    Ok(parts.join(" "))
}

/// The key of a filter in a filter map: the field and its operator suffix.
pub fn filter_key(filter: &Filter) -> String {
    let suffix = match filter.op {
        Op::Eq => "",
        Op::Ne => "!",
        Op::Gt => ">",
        Op::Ge => ">=",
        Op::Lt => "<",
        Op::Le => "<=",
        Op::Contains => "~",
    };
    format!("{}{suffix}", filter.field)
}

fn filter_map(filters: &[Filter]) -> Result<Value, NotExpressible> {
    let mut map = Map::new();
    for filter in filters {
        if map
            .insert(filter_key(filter), engine_value(&filter.value))
            .is_some()
        {
            return Err(NotExpressible::DuplicateFilterKey);
        }
    }
    Ok(Value::Object(map))
}

/// The query as the arguments of the MCP tool `grm_node_find`. Values are
/// JSON scalars, or the tagged objects MCP documents for the other kinds.
pub fn mcp_arguments(query: &Query) -> Result<Value, NotExpressible> {
    let mut arguments = Map::new();
    arguments.insert("model".into(), json!(query.root));
    if !query.root_filters.is_empty() {
        arguments.insert("filters".into(), filter_map(&query.root_filters)?);
    }
    if !query.via.is_empty() {
        arguments.insert("via".into(), json!(via_texts(query)));
        arguments.insert("return".into(), json!(query.ret.keyword()));
    }
    if !query.end_filters.is_empty() {
        arguments.insert("end_filters".into(), filter_map(&query.end_filters)?);
    }
    if !query.edge_filters.is_empty() {
        arguments.insert("edge_filters".into(), filter_map(&query.edge_filters)?);
    }
    if let Some(order) = order_text(query) {
        arguments.insert("order".into(), json!(order));
    }
    if let Some(limit) = query.limit {
        arguments.insert("limit".into(), json!(limit));
    }
    if let Some(offset) = query.offset {
        arguments.insert("offset".into(), json!(offset));
    }
    Ok(Value::Object(arguments))
}

/// The keys of the rows in a JSON find result that lists `nodes` and
/// `edges`, each with `props`. A `return=edge` query is answered by the
/// edges, any other by the nodes.
pub fn keys_from_json(query: &Query, result: &Value) -> Result<Vec<String>, String> {
    let list = if !query.via.is_empty() && query.ret == Ret::Edge {
        "edges"
    } else {
        "nodes"
    };
    let Some(rows) = result.get(list) else {
        return Ok(Vec::new());
    };
    let rows = rows
        .as_array()
        .ok_or_else(|| format!("'{list}' is not a list: {result}"))?;
    rows.iter()
        .map(|row| {
            row.pointer("/props/key")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| format!("a row has no key: {row}"))
        })
        .collect()
}

/// Judge `explain` for one query. It must not fail for a query that has an
/// answer. A query whose answer is an error is not judged: explain does not
/// run the query.
pub fn judge_explain(expected: &Outcome, explained: &Result<(), String>) -> Result<(), String> {
    match (expected, explained) {
        (Outcome::Rows(_), Err(message)) => Err(format!("explain failed: {message}")),
        _ => Ok(()),
    }
}

/// Judge `profile` for one query. It runs the query, so it must report as
/// many rows as the query has, and fail when the query is an error.
pub fn judge_profile(expected: &Outcome, profiled: &Result<u64, String>) -> Result<(), String> {
    match (expected, profiled) {
        (Outcome::Undecided(why), _) => panic!("an undecided query must not be judged: {why}"),
        (Outcome::Rows(answer), Ok(rows)) if *rows == answer.keys.len() as u64 => Ok(()),
        (Outcome::Rows(answer), Ok(rows)) => Err(format!(
            "the query has {} rows, profile reports {rows}",
            answer.keys.len()
        )),
        (Outcome::Rows(answer), Err(message)) => Err(format!(
            "the query has {} rows, profile failed: {message}",
            answer.keys.len()
        )),
        (Outcome::TypeError(_), Err(_)) => Ok(()),
        (Outcome::TypeError(why), Ok(rows)) => Err(format!(
            "expected an error ({why}), profile reports {rows} rows"
        )),
    }
}

/// Set this to a directory to have every suite write what it found there, as
/// `<suite>.json`. It is a help for writing `known_failures.json`; nothing
/// reads the files back.
pub const DUMP_ENV: &str = "GRM_CONFORMANCE_DUMP";

/// One suite's results on one surface.
pub struct SurfaceRun {
    suite: &'static str,
    ran: BTreeMap<String, String>,
    failed: BTreeMap<String, String>,
    skipped: BTreeMap<String, (String, &'static str)>,
}

impl SurfaceRun {
    pub fn new(suite: &'static str) -> Self {
        assert!(
            known::surface_of(suite).is_some_and(|surface| surface != known::ENGINE),
            "'{suite}' is not a surface suite"
        );
        Self {
            suite,
            ran: BTreeMap::new(),
            failed: BTreeMap::new(),
            skipped: BTreeMap::new(),
        }
    }

    fn id(&self, case_id: &str) -> String {
        format!("{}/{case_id}", self.suite)
    }

    /// Record a query the surface was given. `repro` is the query as the
    /// surface took it.
    pub fn record(&mut self, case_id: &str, repro: impl Into<String>, verdict: Result<(), String>) {
        let id = self.id(case_id);
        if let Err(what) = verdict {
            self.failed.insert(id.clone(), what);
        }
        self.ran.insert(id, repro.into());
    }

    /// Record a query the surface cannot write. `repro` is the neutral
    /// description of the query.
    pub fn not_expressible(&mut self, case_id: &str, repro: &str, why: NotExpressible) {
        self.skipped
            .insert(self.id(case_id), (repro.to_string(), why.reason()));
    }

    fn dump(&self) {
        let Ok(directory) = std::env::var(DUMP_ENV) else {
            return;
        };
        let failed = self
            .failed
            .iter()
            .map(|(id, what)| json!({"id": id, "repro": self.ran[id], "what": what}))
            .collect::<Vec<_>>();
        let skipped = self
            .skipped
            .iter()
            .map(|(id, (repro, reason))| json!({"id": id, "repro": repro, "reason": reason}))
            .collect::<Vec<_>>();
        let text = serde_json::to_string_pretty(&json!({
            "suite": self.suite,
            "ran": self.ran.len(),
            "failed": failed,
            "not_expressible": skipped,
        }))
        .expect("plain data");
        let path = std::path::Path::new(&directory).join(format!("{}.json", self.suite));
        std::fs::write(&path, text).unwrap_or_else(|err| panic!("write {}: {err}", path.display()));
    }

    /// Reconcile the suite with the two checked-in lists. Prints one line of
    /// counts. `Err` is the report of every difference.
    pub fn check(self) -> Result<(), String> {
        self.dump();
        if self.ran.is_empty() && self.skipped.is_empty() {
            return Err(format!("suite '{}' ran nothing", self.suite));
        }
        let both = self
            .ran
            .keys()
            .filter(|id| self.skipped.contains_key(*id))
            .collect::<BTreeSet<_>>();
        assert!(both.is_empty(), "both ran and not expressible: {both:?}");
        eprintln!(
            "suite '{}': {} agree, {} disagree, {} not expressible",
            self.suite,
            self.ran.len() - self.failed.len(),
            self.failed.len(),
            self.skipped.len()
        );
        let mut reports = Vec::new();
        if let Err(report) = known::reconcile(self.suite, &self.ran, &self.failed) {
            reports.push(report);
        }
        if let Err(report) = inexpressible::reconcile(self.suite, &self.skipped) {
            reports.push(report);
        }
        if reports.is_empty() {
            Ok(())
        } else {
            Err(reports.join("\n"))
        }
    }
}

/// Reconcile every suite of one test, and panic with all the reports when
/// any of them differs from the checked-in lists.
pub fn finish(runs: impl IntoIterator<Item = SurfaceRun>) {
    let reports = runs
        .into_iter()
        .filter_map(|run| run.check().err())
        .collect::<Vec<_>>();
    if !reports.is_empty() {
        panic!("{}", reports.join("\n"));
    }
}
