//! Typed values in a backend-neutral form.
//!
//! This is only a representation. Comparison lives in the evaluator, which
//! must not share code with the engine.

use serde::{Deserialize, Serialize};

/// The value kinds the engine supports (`RuntimeValueType` in `grm-rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    String,
    Int,
    Float,
    Bool,
    Bytes,
    Decimal,
    Date,
    DateTime,
    Duration,
    Uuid,
}

impl Kind {
    pub const ALL: [Kind; 10] = [
        Kind::String,
        Kind::Int,
        Kind::Float,
        Kind::Bool,
        Kind::Bytes,
        Kind::Decimal,
        Kind::Date,
        Kind::DateTime,
        Kind::Duration,
        Kind::Uuid,
    ];

    pub fn keyword(self) -> &'static str {
        match self {
            Kind::String => "string",
            Kind::Int => "int",
            Kind::Float => "float",
            Kind::Bool => "bool",
            Kind::Bytes => "bytes",
            Kind::Decimal => "decimal",
            Kind::Date => "date",
            Kind::DateTime => "datetime",
            Kind::Duration => "duration",
            Kind::Uuid => "uuid",
        }
    }
}

/// One typed value. `Bytes` holds standard base64 text; the other tagged
/// kinds hold the engine's canonical text form (`YYYY-MM-DD`, RFC 3339 in
/// UTC, `PT1.5S`, plain decimal digits, lower-case hyphenated uuid).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
pub enum Val {
    String(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Bytes(String),
    Decimal(String),
    Date(String),
    DateTime(String),
    Duration(String),
    Uuid(String),
}

impl Val {
    pub fn kind(&self) -> Kind {
        match self {
            Val::String(_) => Kind::String,
            Val::Int(_) => Kind::Int,
            Val::Float(_) => Kind::Float,
            Val::Bool(_) => Kind::Bool,
            Val::Bytes(_) => Kind::Bytes,
            Val::Decimal(_) => Kind::Decimal,
            Val::Date(_) => Kind::Date,
            Val::DateTime(_) => Kind::DateTime,
            Val::Duration(_) => Kind::Duration,
            Val::Uuid(_) => Kind::Uuid,
        }
    }

    /// The value as it is written in a CLI-style query term. Strings are
    /// quoted when they are empty or hold a space or a quote.
    pub fn display(&self) -> String {
        match self {
            Val::String(text) => {
                if text.is_empty() || text.contains([' ', '"', '\'']) {
                    format!("{text:?}")
                } else {
                    text.clone()
                }
            }
            Val::Int(int) => int.to_string(),
            Val::Float(float) => format!("{float:?}"),
            Val::Bool(flag) => flag.to_string(),
            Val::Bytes(text)
            | Val::Decimal(text)
            | Val::Date(text)
            | Val::DateTime(text)
            | Val::Duration(text)
            | Val::Uuid(text) => text.clone(),
        }
    }
}
