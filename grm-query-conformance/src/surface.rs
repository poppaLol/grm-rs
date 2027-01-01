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
use crate::select::aggregate_corpus::aggregate_corpus;
use crate::select::corpus::{SelectCase, select_corpus};
use crate::select::query::{Column, OrderBy, SelectQuery};
use crate::value::{Kind, Val};
use crate::{inexpressible, known};

/// SELECT ON THE OTHER SURFACES: THE ONE LIST.
///
/// The surfaces that can send a `select`, by the names [`known::SUITES`]
/// gives them: every one of them. The gRPC workspace service takes a select
/// as a typed protobuf request, sent here through the Rust client (ADR 0017
/// step 1). The CLI takes one as command text ([`select_command_line`]), and
/// MCP, Python and the gateway as structured arguments ([`select_arguments`];
/// the Python suite is a script and writes its own). Each turns what it was
/// given into the typed request before it runs or sends it.
///
/// A surface that is not listed would have no way to send a select, so its
/// suites must not run select cases, and must not list each one as a known
/// failure either. A suite of a listed surface runs
/// [`select_cases_for_surface`]. Nothing else skips select cases: they live
/// in their own corpus ([`crate::select::corpus::select_corpus`]) and their
/// own answers file (`expected/select_answers.json`).
pub const SELECT_SURFACES: [&str; 7] = [
    "grpc-service",
    "cli-service",
    "flight-deck-gateway",
    "mcp-local",
    "mcp-grpc",
    "python-embedded",
    "python-service",
];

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

/// AGGREGATED SELECTS ON THE OTHER SURFACES: THE ONE LIST.
///
/// The surfaces that can send a select with aggregates (ADR 0017 step 2).
/// It is a list of its own because a surface may be able to send a plain
/// select before it can send an aggregate. The gRPC workspace service takes
/// both. A surface listed here must also be in [`SELECT_SURFACES`].
///
/// When a surface gains aggregates, add it here and have its suite run
/// [`aggregate_cases_for_surface`]. Aggregated selects live in their own
/// corpus ([`crate::select::aggregate_corpus::aggregate_corpus`]) and their
/// own answers file (`expected/select_aggregate_answers.json`), so a surface
/// that is not listed needs no known-failure or not-expressible entries.
pub const AGGREGATE_SURFACES: [&str; 1] = ["grpc-service"];

/// The aggregated select cases a suite of `surface` runs: the whole
/// aggregate corpus when the surface is in [`AGGREGATE_SURFACES`], none
/// otherwise.
pub fn aggregate_cases_for_surface(graph: &Graph, surface: &str) -> Vec<SelectCase> {
    if select_on_surface(surface) && AGGREGATE_SURFACES.contains(&surface) {
        aggregate_corpus(graph)
    } else {
        Vec::new()
    }
}

/// Why a surface cannot write a query. The text is the `reason` of a group
/// in `not_expressible.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NotExpressible {
    /// A filter map has one value for each `field<operator>` key.
    DuplicateFilterKey,
    /// The Flight Deck gateway refuses `return=edge` on purpose.
    GatewayReturnEdge,
    /// A filter value given as a plain string is the text of the value, and
    /// the surface types it from the declared type of its field. So the
    /// string `"1"` cannot be compared with an `int` field: it is read as
    /// the int 1.
    StringTypedFromSchema,
    /// Select command text splits a `return=` list at `,` and `=`, an
    /// `order=` list at `,` and `:`, and a `via=` at `:` and `=`, so a column
    /// name, an order term or an alias that holds one of those cannot be
    /// written.
    SelectTextSeparator,
    /// In select command text an order term that is the name of a column
    /// orders by that column, and any other term with a `.` in it is a field
    /// of a position. So a field term spelt like another column's name, and
    /// a column term with a `.` that names no column, cannot be written.
    SelectTextOrderTerm,
}

impl NotExpressible {
    pub fn reason(self) -> &'static str {
        match self {
            NotExpressible::DuplicateFilterKey => "duplicate-filter-key",
            NotExpressible::GatewayReturnEdge => "gateway-defers-return-edge",
            NotExpressible::StringTypedFromSchema => "string-typed-from-schema",
            NotExpressible::SelectTextSeparator => "select-text-separator",
            NotExpressible::SelectTextOrderTerm => "select-text-order-term",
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
/// term they make when the value is written without quotes. The grammar
/// splits a term at the first occurrence, outside quotes, of the first
/// operator of [`TERM_OPERATORS`] that the term holds, refuses `>>` and `<<`
/// outside quotes, and refuses a term with nothing after its operator.
fn reads_back_unquoted(key: &str, symbol: &str, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let term = format!("{key}{symbol}{value}");
    if term.contains(">>") || term.contains("<<") {
        return false;
    }
    let found = TERM_OPERATORS
        .iter()
        .find_map(|operator| term.find(operator).map(|at| (*operator, at)));
    found == Some((symbol, key.len()))
}

/// One filter as a command token: `prefix`, field, operator and value. The
/// value is in double quotes when the tokenizer would otherwise break it, and
/// when the grammar would otherwise read the term another way: an empty
/// value, or one with an operator in it that moves the split. A quoted
/// character is never part of an operator, and a quoted string may be empty.
fn filter_token(prefix: &str, filter: &Filter) -> String {
    let key = format!("{prefix}{}", filter.field);
    let symbol = filter.op.symbol();
    let value = value_text(&filter.value);
    let needs_quotes = value.contains(|ch: char| ch.is_whitespace() || "\"'\\".contains(ch))
        || !reads_back_unquoted(&key, symbol, &value);
    let quoted = if needs_quotes {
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
    format!("{key}{symbol}{quoted}")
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
/// Command text can write every query of the corpus.
pub fn command_line(query: &Query) -> String {
    let mut parts = vec![format!("node.find {}", query.root)];
    for filter in &query.root_filters {
        parts.push(filter_token("", filter));
    }
    parts.extend(via_texts(query).into_iter().map(|via| format!("via={via}")));
    for filter in &query.end_filters {
        parts.push(filter_token("end.", filter));
    }
    for filter in &query.edge_filters {
        parts.push(filter_token("edge.", filter));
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
    parts.join(" ")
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

/// Whether a surface that types plain strings from the schema would read a
/// string filter value of this select as a value of another kind: the
/// filter's field is declared with a kind that is not `string`, and the
/// string is the text of a value of that kind. Such a select is one the
/// surface cannot write ([`NotExpressible::StringTypedFromSchema`]).
///
/// Only the strict typed request can compare the string `"1"` with an `int`
/// field and be refused. Command text has nothing but text, and the
/// structured surfaces read a plain string as text by the same rule.
pub fn select_retypes_a_string(graph: &Graph, query: &SelectQuery) -> bool {
    let retyped = |filters: &[Filter], fields: &[crate::graph::Field]| {
        filters.iter().any(|filter| {
            let Val::String(text) = &filter.value else {
                return false;
            };
            fields
                .iter()
                .find(|field| field.name == filter.field)
                .is_some_and(|field| {
                    field.kind != Kind::String
                        && grm_rs::PrimitiveKind::parse_keyword(field.kind.keyword())
                            .is_some_and(|kind| grm_rs::parse_typed_value(kind, text).is_ok())
                })
        })
    };
    let Some(root) = graph.node_model(&query.root) else {
        return false;
    };
    if retyped(&query.root_filters, &root.fields) {
        return true;
    }
    let mut current = root.name;
    for step in &query.steps {
        let Some(end) = graph.node_model(&step.end) else {
            return false;
        };
        let link = match &step.link {
            Some(name) => graph.edge_model(name),
            None => graph.edge_models.iter().find(|link| {
                (link.from == current && link.to == end.name)
                    || (link.to == current && link.from == end.name)
            }),
        };
        let Some(link) = link else {
            return false;
        };
        if retyped(&step.edge_filters, &link.fields) || retyped(&step.end_filters, &end.fields) {
            return true;
        }
        current = end.name;
    }
    false
}

/// `text` as one part of a command token, in double quotes when the
/// tokenizer would otherwise break it or drop it.
fn quoted_if_needed(text: &str) -> String {
    if !text.is_empty() && !text.contains(|ch: char| ch.is_whitespace() || "\"'\\".contains(ch)) {
        return text.to_string();
    }
    let mut quoted = String::from("\"");
    for ch in text.chars() {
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
}

fn select_alias(alias: &Option<String>, name: &str) -> Result<String, NotExpressible> {
    match alias {
        None => Ok(name.to_string()),
        Some(alias) if alias.contains([':', '=']) => Err(NotExpressible::SelectTextSeparator),
        Some(alias) => Ok(format!("{alias}={name}")),
    }
}

/// The select as a `select` command line, for the surface that takes
/// command text: the CLI. A filter is
/// written against the numbered name of its position (`edge1.`, `end1.`),
/// and a root filter with no position, as a person would write it.
pub fn select_command_line(query: &SelectQuery) -> Result<String, NotExpressible> {
    let mut parts = vec![
        "select".to_string(),
        quoted_if_needed(&select_alias(&query.root_alias, &query.root)?),
    ];
    for filter in &query.root_filters {
        parts.push(filter_token("", filter));
    }
    for (index, step) in query.steps.iter().enumerate() {
        let number = index + 1;
        let via = format!(
            "{}:{}:{}",
            step.dir.keyword(),
            select_alias(&step.edge_alias, step.link.as_deref().unwrap_or("*"))?,
            select_alias(&step.end_alias, &step.end)?,
        );
        parts.push(format!("via={}", quoted_if_needed(&via)));
        for filter in &step.edge_filters {
            parts.push(filter_token(&format!("edge{number}."), filter));
        }
        for filter in &step.end_filters {
            parts.push(filter_token(&format!("end{number}."), filter));
        }
    }

    let names = query
        .columns
        .iter()
        .map(Column::output_name)
        .collect::<Vec<_>>();
    if !query.columns.is_empty() {
        let mut columns = Vec::new();
        for column in &query.columns {
            let written = match &column.field {
                Some(field) => format!("{}.{field}", column.var),
                None => column.var.clone(),
            };
            columns.push(match &column.name {
                Some(name) if name.contains([',', '=']) => {
                    return Err(NotExpressible::SelectTextSeparator);
                }
                Some(name) => format!("{name}={written}"),
                None => written,
            });
        }
        parts.push(format!("return={}", quoted_if_needed(&columns.join(","))));
    }
    if query.distinct {
        parts.push("distinct=true".to_string());
    }
    if !query.order.is_empty() {
        let mut terms = Vec::new();
        for term in &query.order {
            let written = match &term.by {
                OrderBy::Column(name) => {
                    if !names.contains(name) && name.contains('.') {
                        return Err(NotExpressible::SelectTextOrderTerm);
                    }
                    name.clone()
                }
                OrderBy::Field { var, field } => {
                    let written = format!("{var}.{field}");
                    // The command text reads this as the column of that
                    // name, which is the same thing only when the column is
                    // this field of this position.
                    let same_thing = query.columns.iter().all(|column| {
                        column.output_name() != written
                            || (column.var == *var && column.field.as_ref() == Some(field))
                    });
                    if !same_thing {
                        return Err(NotExpressible::SelectTextOrderTerm);
                    }
                    written
                }
            };
            if written.contains([',', ':']) {
                return Err(NotExpressible::SelectTextSeparator);
            }
            let direction = if term.desc { "desc" } else { "asc" };
            terms.push(format!("{written}:{direction}"));
        }
        parts.push(format!("order={}", quoted_if_needed(&terms.join(","))));
    }
    if let Some(limit) = query.limit {
        parts.push(format!("limit={limit}"));
    }
    if let Some(offset) = query.offset {
        parts.push(format!("offset={offset}"));
    }
    Ok(parts.join(" "))
}

/// The select as structured arguments (`grm_rs::SelectArguments`), for the
/// surfaces that take them: the MCP tool `grm_select`, and the gateway's
/// select endpoint. Values are JSON scalars, or the tagged objects of the
/// other kinds.
pub fn select_arguments(query: &SelectQuery) -> Result<Value, NotExpressible> {
    let mut arguments = Map::new();
    arguments.insert("model".into(), json!(query.root));
    if let Some(alias) = &query.root_alias {
        arguments.insert("alias".into(), json!(alias));
    }
    if !query.root_filters.is_empty() {
        arguments.insert("filters".into(), filter_map(&query.root_filters)?);
    }
    let mut steps = Vec::new();
    for step in &query.steps {
        let mut written = Map::new();
        written.insert("dir".into(), json!(step.dir.keyword()));
        if let Some(link) = &step.link {
            written.insert("link".into(), json!(link));
        }
        written.insert("model".into(), json!(step.end));
        if let Some(alias) = &step.edge_alias {
            written.insert("edge_alias".into(), json!(alias));
        }
        if let Some(alias) = &step.end_alias {
            written.insert("end_alias".into(), json!(alias));
        }
        if !step.edge_filters.is_empty() {
            written.insert("edge_filters".into(), filter_map(&step.edge_filters)?);
        }
        if !step.end_filters.is_empty() {
            written.insert("end_filters".into(), filter_map(&step.end_filters)?);
        }
        steps.push(Value::Object(written));
    }
    if !steps.is_empty() {
        arguments.insert("steps".into(), Value::Array(steps));
    }
    let columns = query
        .columns
        .iter()
        .map(|column| {
            let mut written = Map::new();
            written.insert("var".into(), json!(column.var));
            if let Some(field) = &column.field {
                written.insert("field".into(), json!(field));
            }
            if let Some(name) = &column.name {
                written.insert("name".into(), json!(name));
            }
            Value::Object(written)
        })
        .collect::<Vec<_>>();
    arguments.insert("columns".into(), Value::Array(columns));
    if !query.order.is_empty() {
        let order = query
            .order
            .iter()
            .map(|term| {
                let direction = if term.desc { "desc" } else { "asc" };
                match &term.by {
                    OrderBy::Column(name) => json!({"column": name, "direction": direction}),
                    OrderBy::Field { var, field } => {
                        json!({"var": var, "field": field, "direction": direction})
                    }
                }
            })
            .collect::<Vec<_>>();
        arguments.insert("order".into(), Value::Array(order));
    }
    if query.distinct {
        arguments.insert("distinct".into(), json!(true));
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
