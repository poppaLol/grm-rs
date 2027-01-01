use std::cmp::Ordering;

use base64::Engine as _;
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use serde_json::{Map, Value, json};

use crate::{CompareOp, GrmError, Result};

const TYPE_FIELD: &str = "$grm_type";
const VALUE_FIELD: &str = "value";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimitiveKind {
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

impl PrimitiveKind {
    pub fn parse_keyword(input: &str) -> Option<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "string" => Some(Self::String),
            "int" => Some(Self::Int),
            "float" => Some(Self::Float),
            "bool" => Some(Self::Bool),
            "bytes" => Some(Self::Bytes),
            "decimal" => Some(Self::Decimal),
            "date" => Some(Self::Date),
            "datetime" => Some(Self::DateTime),
            "duration" => Some(Self::Duration),
            "uuid" => Some(Self::Uuid),
            _ => None,
        }
    }

    pub fn keyword(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Int => "int",
            Self::Float => "float",
            Self::Bool => "bool",
            Self::Bytes => "bytes",
            Self::Decimal => "decimal",
            Self::Date => "date",
            Self::DateTime => "datetime",
            Self::Duration => "duration",
            Self::Uuid => "uuid",
        }
    }
}

pub fn parse_typed_value(kind: PrimitiveKind, input: &str) -> Result<Value> {
    match kind {
        PrimitiveKind::String => Ok(Value::String(input.to_string())),
        PrimitiveKind::Int => input
            .trim()
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| GrmError::Constraint("expected int value".into())),
        PrimitiveKind::Float => {
            let value = input
                .trim()
                .parse::<f64>()
                .map_err(|_| GrmError::Constraint("expected finite float value".into()))?;
            finite_float_value(value)
        }
        PrimitiveKind::Bool => input
            .trim()
            .to_ascii_lowercase()
            .parse::<bool>()
            .map(Value::from)
            .map_err(|_| GrmError::Constraint("expected bool value (true/false)".into())),
        PrimitiveKind::Bytes => canonical_bytes_value(input),
        PrimitiveKind::Decimal => canonical_decimal_value(input),
        PrimitiveKind::Date => canonical_date_value(input),
        PrimitiveKind::DateTime => canonical_datetime_value(input),
        PrimitiveKind::Duration => canonical_duration_value(input),
        PrimitiveKind::Uuid => canonical_uuid_value(input),
    }
}

pub fn validate_value_for_kind(kind: PrimitiveKind, value: &Value) -> bool {
    match kind {
        PrimitiveKind::String => value.is_string(),
        PrimitiveKind::Int => value.as_i64().is_some(),
        PrimitiveKind::Float => value
            .as_number()
            .filter(|number| number.is_f64())
            .and_then(serde_json::Number::as_f64)
            .is_some_and(f64::is_finite),
        PrimitiveKind::Bool => value.is_boolean(),
        PrimitiveKind::Bytes
        | PrimitiveKind::Decimal
        | PrimitiveKind::Date
        | PrimitiveKind::DateTime
        | PrimitiveKind::Duration
        | PrimitiveKind::Uuid => typed_value_parts(value).is_some_and(|(actual, raw)| {
            actual == kind.keyword() && parse_typed_value(kind, raw).ok().as_ref() == Some(value)
        }),
    }
}

/// What a refused value had to be, for an error message: `must be <type>`
/// and, for a tagged value, the reason it is not one.
///
/// A tagged value is checked and never rewritten, so a value that is valid
/// but not in canonical form is refused; the message then shows the form that
/// would have been accepted. Call this only for a value
/// [`validate_value_for_kind`] has refused.
///
/// - tagged as another type: `must be datetime, got date`
/// - does not parse: `must be decimal: <why>, got '7.50'`
/// - parses to another spelling:
///   `must be a canonical datetime: got "...+01:00", expected "...Z"`
/// - anything else: `must be datetime`
pub fn value_kind_requirement(kind: PrimitiveKind, value: &Value) -> String {
    let keyword = kind.keyword();
    let Some((actual, raw)) = typed_value_parts(value) else {
        return format!("must be {keyword}");
    };
    if actual != keyword {
        return format!("must be {keyword}, got {actual}");
    }
    match parse_typed_value(kind, raw) {
        Ok(canonical) => match typed_value_payload(&canonical) {
            Some(expected) if expected != raw => {
                format!("must be a canonical {keyword}: got \"{raw}\", expected \"{expected}\"")
            }
            _ => format!("must be {keyword}"),
        },
        Err(GrmError::Constraint(detail)) => format!("must be {keyword}: {detail}, got '{raw}'"),
        Err(other) => format!("must be {keyword}: {other}, got '{raw}'"),
    }
}

pub fn compare_typed_values(left: &Value, op: CompareOp, right: &Value) -> bool {
    if !values_have_same_kind(left, right) {
        return false;
    }
    match op {
        CompareOp::Eq => left == right,
        CompareOp::Ne => left != right,
        CompareOp::Gt => {
            compare_typed_value_order(left, right).is_some_and(|ord| ord == Ordering::Greater)
        }
        CompareOp::Ge => {
            compare_typed_value_order(left, right).is_some_and(|ord| ord != Ordering::Less)
        }
        CompareOp::Lt => {
            compare_typed_value_order(left, right).is_some_and(|ord| ord == Ordering::Less)
        }
        CompareOp::Le => {
            compare_typed_value_order(left, right).is_some_and(|ord| ord != Ordering::Greater)
        }
        CompareOp::Contains => match (left.as_str(), right.as_str()) {
            (Some(lhs), Some(rhs)) => lhs.contains(rhs),
            _ => false,
        },
    }
}

pub fn typed_value_kind(value: &Value) -> Option<&str> {
    typed_value_parts(value).map(|(kind, _)| kind)
}

pub fn typed_value_payload(value: &Value) -> Option<&str> {
    typed_value_parts(value).map(|(_, raw)| raw)
}

fn tagged(kind: PrimitiveKind, value: String) -> Value {
    json!({ TYPE_FIELD: kind.keyword(), VALUE_FIELD: value })
}

fn typed_value_parts(value: &Value) -> Option<(&str, &str)> {
    let object = value.as_object()?;
    let kind = object.get(TYPE_FIELD)?.as_str()?;
    let raw = object.get(VALUE_FIELD)?.as_str()?;
    if object.len() == 2 {
        Some((kind, raw))
    } else {
        None
    }
}

fn finite_float_value(value: f64) -> Result<Value> {
    if !value.is_finite() {
        return Err(GrmError::Constraint("expected finite float value".into()));
    }
    serde_json::Number::from_f64(value)
        .map(Value::Number)
        .ok_or_else(|| GrmError::Constraint("expected finite float value".into()))
}

fn canonical_bytes_value(input: &str) -> Result<Value> {
    let trimmed = input.trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|_| GrmError::Constraint("expected canonical base64 bytes value".into()))?;
    let canonical = base64::engine::general_purpose::STANDARD.encode(bytes);
    if canonical != trimmed {
        return Err(GrmError::Constraint(
            "expected canonical base64 bytes value".into(),
        ));
    }
    Ok(tagged(PrimitiveKind::Bytes, canonical))
}

fn canonical_decimal_value(input: &str) -> Result<Value> {
    let canonical = canonical_decimal(input)?;
    Ok(tagged(PrimitiveKind::Decimal, canonical))
}

fn canonical_date_value(input: &str) -> Result<Value> {
    let raw = input.trim();
    let date = NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .map_err(|_| GrmError::Constraint("expected canonical date value YYYY-MM-DD".into()))?;
    let canonical = date.format("%Y-%m-%d").to_string();
    if canonical != raw {
        return Err(GrmError::Constraint(
            "expected canonical date value YYYY-MM-DD".into(),
        ));
    }
    Ok(tagged(PrimitiveKind::Date, canonical))
}

fn canonical_datetime_value(input: &str) -> Result<Value> {
    let raw = input.trim();
    let parsed = DateTime::parse_from_rfc3339(raw).map_err(|_| {
        GrmError::Constraint("expected RFC3339 datetime with explicit offset".into())
    })?;
    let utc = parsed.with_timezone(&Utc);
    let canonical = if utc.timestamp_subsec_nanos() == 0 {
        utc.to_rfc3339_opts(SecondsFormat::Secs, true)
    } else {
        let mut value = utc.to_rfc3339_opts(SecondsFormat::Nanos, true);
        value.pop();
        while value.ends_with('0') {
            value.pop();
        }
        value.push('Z');
        value
    };
    Ok(tagged(PrimitiveKind::DateTime, canonical))
}

fn canonical_duration_value(input: &str) -> Result<Value> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err(GrmError::Constraint(
            "expected canonical duration value like PT0S or -PT1.5S".into(),
        ));
    }
    let negative = raw.starts_with('-');
    let body = raw.strip_prefix('-').unwrap_or(raw);
    let seconds = body
        .strip_prefix("PT")
        .and_then(|value| value.strip_suffix('S'))
        .ok_or_else(|| {
            GrmError::Constraint("expected canonical duration value like PT0S or -PT1.5S".into())
        })?;
    let nanos = parse_decimal_seconds_to_nanos(seconds)?;
    let signed = if negative { -nanos } else { nanos };
    let canonical = format_duration_nanos(signed);
    if canonical != raw {
        return Err(GrmError::Constraint(
            "expected canonical duration value like PT0S or -PT1.5S".into(),
        ));
    }
    Ok(tagged(PrimitiveKind::Duration, canonical))
}

fn canonical_uuid_value(input: &str) -> Result<Value> {
    let raw = input.trim();
    let uuid = uuid::Uuid::parse_str(raw)
        .map_err(|_| GrmError::Constraint("expected canonical uuid value".into()))?;
    let canonical = uuid.hyphenated().to_string();
    if canonical != raw {
        return Err(GrmError::Constraint("expected canonical uuid value".into()));
    }
    Ok(tagged(PrimitiveKind::Uuid, canonical))
}

fn canonical_decimal(input: &str) -> Result<String> {
    let raw = input.trim();
    if raw.starts_with('+') {
        return Err(GrmError::Constraint(
            "expected canonical finite decimal value".into(),
        ));
    }
    let (negative, rest) = raw
        .strip_prefix('-')
        .map_or((false, raw), |rest| (true, rest));
    if rest.is_empty() || rest.contains('e') || rest.contains('E') {
        return Err(GrmError::Constraint(
            "expected canonical finite decimal value".into(),
        ));
    }
    let mut parts = rest.split('.');
    let int = parts.next().unwrap_or_default();
    let frac = parts.next();
    if parts.next().is_some()
        || int.is_empty()
        || !int.chars().all(|c| c.is_ascii_digit())
        || frac.is_some_and(|part| part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()))
    {
        return Err(GrmError::Constraint(
            "expected canonical finite decimal value".into(),
        ));
    }
    if int.len() > 1 && int.starts_with('0') {
        return Err(GrmError::Constraint(
            "expected canonical finite decimal value".into(),
        ));
    }
    let mut frac = frac.unwrap_or_default().trim_end_matches('0').to_string();
    let is_zero = int.chars().all(|c| c == '0') && frac.is_empty();
    if negative && is_zero {
        return Err(GrmError::Constraint(
            "expected canonical finite decimal value".into(),
        ));
    }
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    out.push_str(int);
    if !frac.is_empty() {
        out.push('.');
        out.push_str(&frac);
    }
    if out != raw {
        return Err(GrmError::Constraint(
            "expected canonical finite decimal value".into(),
        ));
    }
    frac.clear();
    Ok(out)
}

pub fn compare_typed_value_order(left: &Value, right: &Value) -> Option<Ordering> {
    if !values_have_same_kind(left, right) {
        return None;
    }
    if let (Some(l), Some(r)) = (left.as_i64(), right.as_i64()) {
        return Some(l.cmp(&r));
    }
    if left.as_number().is_some_and(serde_json::Number::is_f64)
        && right.as_number().is_some_and(serde_json::Number::is_f64)
        && let (Some(l), Some(r)) = (left.as_f64(), right.as_f64())
    {
        return l.partial_cmp(&r);
    }
    if let (Some(l), Some(r)) = (left.as_str(), right.as_str()) {
        return Some(l.cmp(r));
    }
    if let (Some(l), Some(r)) = (left.as_bool(), right.as_bool()) {
        return Some(l.cmp(&r));
    }
    let (left_kind, left_raw) = typed_value_parts(left)?;
    let (right_kind, right_raw) = typed_value_parts(right)?;
    if left_kind != right_kind {
        return None;
    }
    match left_kind {
        "bytes" => Some(compare_bytes_payloads(left_raw, right_raw)),
        "uuid" | "date" => Some(left_raw.cmp(right_raw)),
        "datetime" => Some(
            DateTime::parse_from_rfc3339(left_raw)
                .ok()?
                .with_timezone(&Utc)
                .cmp(
                    &DateTime::parse_from_rfc3339(right_raw)
                        .ok()?
                        .with_timezone(&Utc),
                ),
        ),
        "decimal" => compare_decimal(left_raw, right_raw),
        "duration" => Some(
            parse_duration_nanos(left_raw)
                .ok()?
                .cmp(&parse_duration_nanos(right_raw).ok()?),
        ),
        _ => None,
    }
}

fn values_have_same_kind(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null)
        | (Value::Bool(_), Value::Bool(_))
        | (Value::String(_), Value::String(_)) => true,
        (Value::Number(left), Value::Number(right)) => {
            (left.is_i64() && right.is_i64())
                || (left.is_u64() && right.is_u64())
                || (left.is_f64() && right.is_f64())
        }
        (Value::Object(_), Value::Object(_)) => {
            matches!((typed_value_parts(left), typed_value_parts(right)),
                (Some((left_kind, _)), Some((right_kind, _))) if left_kind == right_kind)
        }
        (Value::Array(_), Value::Array(_)) => true,
        _ => false,
    }
}

/// Orders two bytes payloads by the bytes they hold: unsigned, byte by byte,
/// with a prefix before anything longer.
///
/// The payload is base64 text, and its text order is not the byte order (0xfb
/// is `+w==` and sorts before `AQ==`, which is 0x01), so both sides are
/// decoded first. Every value accepted at input is canonical base64 and
/// decodes. A payload that does not decode can only come from outside the
/// input checks; it sorts after every payload that does, and two such payloads
/// sort by their text, so the order stays total and a sort cannot panic.
fn compare_bytes_payloads(left: &str, right: &str) -> Ordering {
    match (decode_bytes_payload(left), decode_bytes_payload(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => left.cmp(right),
    }
}

/// Decodes a bytes payload for comparison. Padding may be present or absent
/// and spare trailing bits are ignored, so two spellings of the same bytes
/// compare equal. Input accepts only the canonical spelling
/// (`canonical_bytes_value`); this is lenient so that a stored value is never
/// misordered for its spelling alone.
fn decode_bytes_payload(raw: &str) -> Option<Vec<u8>> {
    const LENIENT: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    LENIENT.decode(raw.trim()).ok()
}

fn compare_decimal(left: &str, right: &str) -> Option<Ordering> {
    let (left_neg, left_int, left_frac) = decimal_parts(left)?;
    let (right_neg, right_int, right_frac) = decimal_parts(right)?;
    if left_neg != right_neg {
        return Some(if left_neg {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }
    let int_ord = left_int
        .len()
        .cmp(&right_int.len())
        .then_with(|| left_int.cmp(right_int));
    let max_frac = left_frac.len().max(right_frac.len());
    let frac_ord = (0..max_frac)
        .map(|idx| {
            left_frac
                .as_bytes()
                .get(idx)
                .copied()
                .unwrap_or(b'0')
                .cmp(&right_frac.as_bytes().get(idx).copied().unwrap_or(b'0'))
        })
        .find(|ord| *ord != Ordering::Equal)
        .unwrap_or(Ordering::Equal);
    let ord = int_ord.then(frac_ord);
    Some(if left_neg { ord.reverse() } else { ord })
}

fn decimal_parts(raw: &str) -> Option<(bool, &str, &str)> {
    let (negative, rest) = raw
        .strip_prefix('-')
        .map_or((false, raw), |rest| (true, rest));
    let mut parts = rest.split('.');
    Some((negative, parts.next()?, parts.next().unwrap_or_default()))
}

fn parse_decimal_seconds_to_nanos(raw: &str) -> Result<i128> {
    if raw.is_empty() {
        return Err(GrmError::Constraint(
            "expected canonical duration value like PT0S or -PT1.5S".into(),
        ));
    }
    let mut parts = raw.split('.');
    let whole = parts.next().unwrap_or_default();
    let frac = parts.next();
    if parts.next().is_some()
        || whole.is_empty()
        || !whole.chars().all(|c| c.is_ascii_digit())
        || frac.is_some_and(|part| {
            part.is_empty() || part.len() > 9 || !part.chars().all(|c| c.is_ascii_digit())
        })
    {
        return Err(GrmError::Constraint(
            "expected canonical duration value like PT0S or -PT1.5S".into(),
        ));
    }
    let whole = whole
        .parse::<i128>()
        .map_err(|_| GrmError::Constraint("duration seconds are outside supported range".into()))?;
    let mut frac_digits = frac.unwrap_or_default().to_string();
    while frac_digits.len() < 9 {
        frac_digits.push('0');
    }
    let frac = if frac_digits.is_empty() {
        0
    } else {
        frac_digits.parse::<i128>().map_err(|_| {
            GrmError::Constraint("duration fraction is outside supported range".into())
        })?
    };
    whole
        .checked_mul(1_000_000_000)
        .and_then(|value| value.checked_add(frac))
        .ok_or_else(|| GrmError::Constraint("duration is outside supported range".into()))
}

fn parse_duration_nanos(raw: &str) -> Result<i128> {
    let negative = raw.starts_with('-');
    let body = raw.strip_prefix('-').unwrap_or(raw);
    let seconds = body
        .strip_prefix("PT")
        .and_then(|value| value.strip_suffix('S'))
        .ok_or_else(|| {
            GrmError::Constraint("expected canonical duration value like PT0S or -PT1.5S".into())
        })?;
    let nanos = parse_decimal_seconds_to_nanos(seconds)?;
    Ok(if negative { -nanos } else { nanos })
}

fn format_duration_nanos(nanos: i128) -> String {
    let negative = nanos < 0;
    let abs = nanos.abs();
    let whole = abs / 1_000_000_000;
    let frac = abs % 1_000_000_000;
    let mut out = String::new();
    if negative && abs != 0 {
        out.push('-');
    }
    out.push_str("PT");
    out.push_str(&whole.to_string());
    if frac != 0 {
        let mut frac = format!("{frac:09}");
        while frac.ends_with('0') {
            frac.pop();
        }
        out.push('.');
        out.push_str(&frac);
    }
    out.push('S');
    out
}

/// The nanoseconds of a canonical duration payload such as `PT1.5S`, or
/// `None` when it is not one.
pub(crate) fn duration_payload_nanos(raw: &str) -> Option<i128> {
    parse_duration_nanos(raw).ok()
}

/// The canonical duration value of a number of nanoseconds.
pub(crate) fn duration_value_from_nanos(nanos: i128) -> Value {
    tagged(PrimitiveKind::Duration, format_duration_nanos(nanos))
}

/// An exact running total of decimals, for a `decimal` sum.
///
/// A decimal has no fixed number of digits, so the total is kept as digits
/// and never as a float or a fixed-width integer: no value is rounded and
/// none can overflow. Positive and negative values are totalled apart and
/// the difference is taken at the end, so the result does not depend on the
/// order the values arrive in.
#[derive(Debug, Default)]
pub(crate) struct DecimalTotal {
    positive: DecimalMagnitude,
    negative: DecimalMagnitude,
}

/// A non-negative decimal: the digits of `value * 10^scale`, least
/// significant first.
#[derive(Debug, Default, Clone)]
struct DecimalMagnitude {
    digits: Vec<u8>,
    scale: usize,
}

impl DecimalMagnitude {
    /// Keep the value and write it with at least `scale` fraction digits.
    fn rescale(&mut self, scale: usize) {
        if scale > self.scale {
            let pad = scale - self.scale;
            self.digits.splice(0..0, std::iter::repeat_n(0, pad));
            self.scale = scale;
        }
    }

    fn add(&mut self, int: &str, frac: &str) {
        self.rescale(frac.len());
        let pad = self.scale - frac.len();
        let addend = std::iter::repeat_n(0u8, pad)
            .chain(frac.bytes().rev().map(|digit| digit - b'0'))
            .chain(int.bytes().rev().map(|digit| digit - b'0'));
        let mut carry = 0u8;
        let mut index = 0;
        for digit in addend {
            if index == self.digits.len() {
                self.digits.push(0);
            }
            let sum = self.digits[index] + digit + carry;
            self.digits[index] = sum % 10;
            carry = sum / 10;
            index += 1;
        }
        while carry > 0 {
            if index == self.digits.len() {
                self.digits.push(0);
            }
            let sum = self.digits[index] + carry;
            self.digits[index] = sum % 10;
            carry = sum / 10;
            index += 1;
        }
    }

    /// The digits without high zeros.
    fn significant(&self) -> &[u8] {
        let len = self
            .digits
            .iter()
            .rposition(|digit| *digit != 0)
            .map_or(0, |last| last + 1);
        &self.digits[..len]
    }

    /// Compare two magnitudes of the same scale.
    fn cmp_same_scale(&self, other: &Self) -> Ordering {
        let (left, right) = (self.significant(), other.significant());
        left.len()
            .cmp(&right.len())
            .then_with(|| left.iter().rev().cmp(right.iter().rev()))
    }

    /// `self - smaller`, for a `smaller` of the same scale that is no
    /// greater than `self`.
    fn minus(&self, smaller: &Self) -> Self {
        let mut digits = self.digits.clone();
        let mut borrow = 0u8;
        for (index, digit) in digits.iter_mut().enumerate() {
            let take = smaller.digits.get(index).copied().unwrap_or(0) + borrow;
            if *digit >= take {
                *digit -= take;
                borrow = 0;
            } else {
                *digit = *digit + 10 - take;
                borrow = 1;
            }
        }
        Self {
            digits,
            scale: self.scale,
        }
    }

    /// The canonical text: no leading zeros but one, and no trailing
    /// fraction zeros. Zero is `0`.
    fn text(&self) -> String {
        let digit_at =
            |index: usize| char::from(b'0' + self.digits.get(index).copied().unwrap_or(0));
        let top = self.significant().len().max(self.scale + 1);
        let int = (self.scale..top).rev().map(digit_at).collect::<String>();
        let frac = (0..self.scale).rev().map(digit_at).collect::<String>();
        let frac = frac.trim_end_matches('0');
        if frac.is_empty() {
            int
        } else {
            format!("{int}.{frac}")
        }
    }
}

impl DecimalTotal {
    /// Add a canonical decimal payload such as `-12.5`. `None` when `raw`
    /// is not a decimal, and the total is then unchanged.
    pub(crate) fn add(&mut self, raw: &str) -> Option<()> {
        let (negative, int, frac) = decimal_parts(raw)?;
        let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
        if int.is_empty() || !digits(int) || !digits(frac) || raw.matches('.').count() > 1 {
            return None;
        }
        if negative {
            self.negative.add(int, frac);
        } else {
            self.positive.add(int, frac);
        }
        Some(())
    }

    /// The total as a canonical decimal value. The total of nothing is `0`.
    pub(crate) fn value(&self) -> Value {
        let mut positive = self.positive.clone();
        let mut negative = self.negative.clone();
        positive.rescale(negative.scale);
        negative.rescale(positive.scale);
        let text = match positive.cmp_same_scale(&negative) {
            Ordering::Equal => "0".to_string(),
            Ordering::Greater => positive.minus(&negative).text(),
            Ordering::Less => format!("-{}", negative.minus(&positive).text()),
        };
        tagged(PrimitiveKind::Decimal, text)
    }
}

pub fn typed_json_object(kind: PrimitiveKind, value: impl Into<String>) -> Value {
    let mut object = Map::new();
    object.insert(TYPE_FIELD.into(), Value::String(kind.keyword().into()));
    object.insert(VALUE_FIELD.into(), Value::String(value.into()));
    Value::Object(object)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(payload: &str) -> Value {
        tagged(PrimitiveKind::Bytes, payload.to_string())
    }

    #[test]
    fn bytes_payloads_in_other_spellings_order_as_the_bytes_they_hold() {
        // 0x01 with and without padding, and with spare trailing bits set.
        for same in ["AQ", "AQ==", "AR=="] {
            assert_eq!(
                compare_typed_value_order(&bytes(same), &bytes("AQ==")),
                Some(Ordering::Equal),
                "{same}"
            );
        }
        // 0xfb unpadded is still above 0x01.
        assert_eq!(
            compare_typed_value_order(&bytes("+w"), &bytes("AQ==")),
            Some(Ordering::Greater)
        );
    }

    #[test]
    fn bytes_payloads_that_do_not_decode_sort_last_in_a_total_order() {
        let valid = bytes("/w==");
        let broken = bytes("!!");
        let other_broken = bytes("-_");
        assert_eq!(
            compare_typed_value_order(&valid, &broken),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare_typed_value_order(&broken, &valid),
            Some(Ordering::Greater)
        );
        assert_eq!(
            compare_typed_value_order(&broken, &other_broken),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare_typed_value_order(&broken, &broken),
            Some(Ordering::Equal)
        );
    }

    fn decimal_total(values: &[&str]) -> String {
        let mut total = DecimalTotal::default();
        for value in values {
            total.add(value).expect("a decimal");
        }
        let value = total.value();
        let text = typed_value_payload(&value).unwrap().to_string();
        // Whatever the total, it is a value the input checks would accept.
        assert!(
            validate_value_for_kind(PrimitiveKind::Decimal, &value),
            "{text}"
        );
        text
    }

    #[test]
    fn a_decimal_total_is_exact_and_canonical() {
        assert_eq!(decimal_total(&[]), "0");
        assert_eq!(decimal_total(&["0"]), "0");
        assert_eq!(decimal_total(&["0.1", "0.2"]), "0.3");
        assert_eq!(decimal_total(&["1.5", "1.5"]), "3");
        assert_eq!(decimal_total(&["0.75", "0.5", "1"]), "2.25");
        assert_eq!(decimal_total(&["999.999", "0.001"]), "1000");
        assert_eq!(decimal_total(&["1.5", "-1.5"]), "0");
        assert_eq!(decimal_total(&["-1.5", "1"]), "-0.5");
        assert_eq!(decimal_total(&["1", "-1.5"]), "-0.5");
        assert_eq!(decimal_total(&["-0.001", "-0.009"]), "-0.01");
        assert_eq!(decimal_total(&["100", "-0.01"]), "99.99");
        assert_eq!(decimal_total(&["0.001", "-100"]), "-99.999");
        // Far past what an i128 or a float holds, and to the last digit.
        assert_eq!(
            decimal_total(&[
                "123456789012345678901234567890123456789012345678901234567890.000000000000000000000000000001",
                "0.000000000000000000000000000009",
                "-23456789012345678901234567890123456789012345678901234567890",
            ]),
            "100000000000000000000000000000000000000000000000000000000000.00000000000000000000000000001"
        );
    }

    #[test]
    fn a_decimal_total_does_not_depend_on_the_order_of_its_values() {
        let values = [
            "12.345",
            "-0.005",
            "1000000",
            "-999999.99",
            "0.00001",
            "-12.34",
        ];
        let expected = decimal_total(&values);
        assert_eq!(expected, "0.01001");
        let mut rotated = values.to_vec();
        for _ in 0..values.len() {
            rotated.rotate_left(1);
            assert_eq!(decimal_total(&rotated), expected);
            let reversed = rotated.iter().rev().copied().collect::<Vec<_>>();
            assert_eq!(decimal_total(&reversed), expected);
        }
    }

    #[test]
    fn a_decimal_total_refuses_what_is_not_a_decimal_and_keeps_its_total() {
        let mut total = DecimalTotal::default();
        total.add("2.5").unwrap();
        for bad in ["", "-", "abc", "1e3", "1.2.3", ".5", "1,5", "٣"] {
            assert!(total.add(bad).is_none(), "{bad:?}");
        }
        assert_eq!(typed_value_payload(&total.value()), Some("2.5"));
    }

    #[test]
    fn durations_go_to_nanoseconds_and_back() {
        for text in ["PT0S", "PT1.5S", "-PT0.000000001S", "PT86400S"] {
            let nanos = duration_payload_nanos(text).unwrap();
            let value = duration_value_from_nanos(nanos);
            assert_eq!(typed_value_payload(&value), Some(text));
            assert!(validate_value_for_kind(PrimitiveKind::Duration, &value));
        }
        assert!(duration_payload_nanos("1.5").is_none());
    }
}
