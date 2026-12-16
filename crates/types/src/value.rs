//! Core values (ADR-004) and their JSON encoding (ADR-015).
//!
//! [`Value`] is read from JSON text with [`str::parse`], which enforces every rule of ADR-015,
//! lexical ones included, and written back with [`Value::to_canonical`], which produces the one
//! RFC 8785 text each value has. Reading and writing walk the value with an explicit work stack,
//! so nesting depth never depends on the thread's stack size.

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

use serde_json::Value as Json;

use crate::json::{parse, parse_at_depth};

/// Largest magnitude every binary64 JSON reader holds exactly: 2^53 - 1.
pub(crate) const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

/// Standalone value nesting this reader accepts. ADR-015 requires at least 1024 levels.
pub const MAX_DEPTH: usize = 1024;

/// A value of the core model with its optional native note.
#[derive(Debug, Clone)]
pub struct Value {
    /// The value itself.
    pub data: Data,
    /// The source language's own type name (ADR-004); ignored by default comparison.
    pub native: Option<String>,
}

/// The eight core types, plus extension values.
#[derive(Debug, Clone)]
pub enum Data {
    /// No value.
    Null,
    /// True or false.
    Bool(bool),
    /// An integer of any size.
    Int(Int),
    /// An IEEE 754 binary64 number, including NaN, the infinities and negative zero.
    Float(f64),
    /// A sequence of Unicode scalar values.
    String(String),
    /// Raw bytes.
    Bytes(Vec<u8>),
    /// An ordered sequence.
    List(Vec<Value>),
    /// Entries in the order the source observed; no two keys are equal.
    Map(Vec<(Value, Value)>),
    /// A `$x-<name>` value, opaque to the kernel.
    Extension {
        /// The tag, `$x-` included.
        tag: String,
        /// The payload as canonical (RFC 8785) JSON text.
        payload: String,
    },
}

/// An integer of unbounded size, held as its canonical decimal text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Int(String);

impl Int {
    /// Construct from a signed 64-bit integer.
    pub fn from_i64(value: i64) -> Self {
        Self(value.to_string())
    }

    /// Canonical decimal text of the integer.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the integer may be written as a plain JSON number.
    fn is_safe(&self) -> bool {
        let digits = self.0.trim_start_matches('-');
        digits.len() <= 16 && digits.parse::<u64>().is_ok_and(|n| n <= MAX_SAFE_INT)
    }
}

impl fmt::Display for Int {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why a text is not a valid encoded value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    /// Where in the text, as a JSON path (`$` is the root).
    pub path: String,
    /// What is wrong there.
    pub reason: String,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.reason)
    }
}

impl std::error::Error for DecodeError {}

pub(crate) fn error(path: &str, reason: impl Into<String>) -> DecodeError {
    DecodeError {
        path: path.to_string(),
        reason: reason.into(),
    }
}

impl FromStr for Value {
    type Err = DecodeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::from_json(&parse_at_depth(text, MAX_DEPTH)?)
    }
}

/// Deepest nesting of arrays and objects in `text`, strings skipped.
pub(crate) fn nesting_depth(text: &str) -> usize {
    let (mut depth, mut max, mut in_string, mut escaped) = (0usize, 0usize, false, false);
    for b in text.bytes() {
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'[' | b'{' => {
                depth += 1;
                max = max.max(depth);
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}

/// One step of [`decode`]: read a node, or assemble a container from the values its children
/// left on the result stack.
enum Step<'a> {
    Read(&'a Json, String),
    List {
        len: usize,
        native: Option<String>,
    },
    Map {
        len: usize,
        native: Option<String>,
        path: String,
    },
}

fn decode(root: &Json) -> Result<Value, DecodeError> {
    let mut steps = vec![Step::Read(root, "$".to_string())];
    let mut done: Vec<Value> = Vec::new();
    while let Some(step) = steps.pop() {
        match step {
            Step::Read(json, path) => match json {
                Json::Null => done.push(plain(Data::Null)),
                Json::Bool(b) => done.push(plain(Data::Bool(*b))),
                Json::Number(n) => done.push(plain(Data::Int(plain_int(&n.to_string(), &path)?))),
                Json::String(s) => done.push(plain(Data::String(s.clone()))),
                Json::Array(items) => {
                    steps.push(Step::List {
                        len: items.len(),
                        native: None,
                    });
                    push_children(&mut steps, items, &path);
                }
                Json::Object(members) => read_tagged(members, path, &mut steps, &mut done)?,
            },
            Step::List { len, native } => {
                let items = done.split_off(done.len() - len);
                done.push(Value {
                    data: Data::List(items),
                    native,
                });
            }
            Step::Map { len, native, path } => {
                let flat = done.split_off(done.len() - 2 * len);
                let mut seen = HashSet::new();
                let mut entries = Vec::with_capacity(len);
                let mut flat = flat.into_iter();
                while let (Some(key), Some(value)) = (flat.next(), flat.next()) {
                    let key_text = key.to_canonical();
                    if !seen.insert(key_text.clone()) {
                        let at = format!("{path}[{}]", entries.len());
                        return Err(error(&at, format!("duplicate key {key_text}")));
                    }
                    entries.push((key, value));
                }
                done.push(Value {
                    data: Data::Map(entries),
                    native,
                });
            }
        }
    }
    Ok(done.pop().expect("the root leaves exactly one value"))
}

fn plain(data: Data) -> Value {
    Value { data, native: None }
}

/// Queues `items` so that the first one is read first.
fn push_children<'a>(steps: &mut Vec<Step<'a>>, items: &'a [Json], path: &str) {
    for (i, item) in items.iter().enumerate().rev() {
        steps.push(Step::Read(item, format!("{path}[{i}]")));
    }
}

fn plain_int(token: &str, path: &str) -> Result<Int, DecodeError> {
    if token.contains(['.', 'e', 'E']) {
        return Err(error(
            path,
            format!("`{token}` is not an integer token; floats are tagged `$float`"),
        ));
    }
    if token == "-0" {
        return Err(error(
            path,
            "`-0` is not an integer; negative zero is `{\"$float\": \"-0\"}`",
        ));
    }
    let int = Int(token.to_string());
    if !int.is_safe() {
        return Err(error(
            path,
            format!("{token} is beyond 2^53 - 1; tag it `$int`"),
        ));
    }
    Ok(int)
}

fn read_tagged<'a>(
    members: &'a serde_json::Map<String, Json>,
    path: String,
    steps: &mut Vec<Step<'a>>,
    done: &mut Vec<Value>,
) -> Result<(), DecodeError> {
    let mut tag = None;
    let mut native = None;
    for (name, value) in members {
        if name == "native" {
            let Json::String(note) = value else {
                return Err(error(&path, "`native` must be a string"));
            };
            native = Some(note.clone());
        } else if !name.starts_with('$') {
            return Err(error(
                &path,
                format!("member `{name}`: a plain object is never data; maps are `$map`"),
            ));
        } else if tag.replace((name, value)).is_some() {
            return Err(error(&path, "more than one tag"));
        }
    }
    let Some((tag, payload)) = tag else {
        return Err(error(&path, "an object needs exactly one `$` tag"));
    };
    let at = format!("{path}.{tag}");
    let data = match (tag.as_str(), payload) {
        ("$null", Json::Null) => Data::Null,
        ("$bool", Json::Bool(b)) => Data::Bool(*b),
        ("$int", Json::String(s)) => Data::Int(tagged_int(s, &at)?),
        ("$float", payload) => Data::Float(tagged_float(payload, &at)?),
        ("$string", Json::String(s)) => Data::String(s.clone()),
        ("$bytes", Json::String(s)) => Data::Bytes(
            BASE64
                .decode(s)
                .map_err(|e| error(&at, format!("not canonical padded base64: {e}")))?,
        ),
        ("$list", Json::Array(items)) => {
            steps.push(Step::List {
                len: items.len(),
                native,
            });
            push_children(steps, items, &at);
            return Ok(());
        }
        ("$map", Json::Array(entries)) => {
            steps.push(Step::Map {
                len: entries.len(),
                native,
                path: at.clone(),
            });
            for (i, entry) in entries.iter().enumerate().rev() {
                let entry_at = format!("{at}[{i}]");
                let Some([key, value]) = entry.as_array().map(Vec::as_slice) else {
                    return Err(error(&entry_at, "a map entry is a [key, value] pair"));
                };
                steps.push(Step::Read(value, format!("{entry_at}[1]")));
                steps.push(Step::Read(key, format!("{entry_at}[0]")));
            }
            return Ok(());
        }
        (tag, payload) if tag.starts_with("$x-") => {
            if !is_extension_name(&tag[3..]) {
                return Err(error(
                    &path,
                    format!("`{tag}`: extension names match [a-z0-9][a-z0-9._/-]*"),
                ));
            }
            let payload =
                canonical_document(payload, &Shape::Plain).map_err(|reason| error(&at, reason))?;
            Data::Extension {
                tag: tag.to_string(),
                payload,
            }
        }
        ("$null" | "$bool" | "$int" | "$string" | "$bytes" | "$list" | "$map", _) => {
            return Err(error(&at, "payload has the wrong JSON type"));
        }
        (tag, _) => return Err(error(&path, format!("unknown tag `{tag}`"))),
    };
    done.push(Value { data, native });
    Ok(())
}

fn tagged_int(s: &str, path: &str) -> Result<Int, DecodeError> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    let canonical = s == "0"
        || (!digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && !digits.starts_with('0'));
    if canonical {
        Ok(Int(s.to_string()))
    } else {
        Err(error(path, format!("`{s}` is not a canonical decimal")))
    }
}

fn tagged_float(payload: &Json, path: &str) -> Result<f64, DecodeError> {
    match payload {
        Json::Number(n) => {
            let token = n.to_string();
            let f = finite_number(&token).map_err(|reason| error(path, reason))?;
            if f == 0.0 && token.starts_with('-') {
                Err(error(path, "negative zero is written \"-0\""))
            } else {
                Ok(f)
            }
        }
        Json::String(s) => match s.as_str() {
            "NaN" => Ok(f64::NAN),
            "inf" => Ok(f64::INFINITY),
            "-inf" => Ok(f64::NEG_INFINITY),
            "-0" => Ok(-0.0),
            _ => Err(error(
                path,
                format!("`{s}` is not one of \"NaN\", \"inf\", \"-inf\", \"-0\""),
            )),
        },
        _ => Err(error(path, "payload has the wrong JSON type")),
    }
}

/// The binary64 nearest a JSON number token, refused when it overflows.
fn finite_number(token: &str) -> Result<f64, String> {
    let f: f64 = token
        .parse()
        .map_err(|_| format!("`{token}` is not a number"))?;
    if f.is_finite() {
        Ok(f)
    } else {
        Err(format!(
            "`{token}` overflows binary64; use \"inf\" or \"-inf\""
        ))
    }
}

pub(crate) fn is_extension_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-_/".contains(&b))
}

/// A piece of canonical output: text to append, or a node still to be written.
enum Out<N> {
    Node(N),
    Text(&'static str),
    Owned(String),
}

impl Value {
    /// Decodes an ADR-015 value from strict JSON without changing number tokens.
    pub fn from_json(json: &Json) -> Result<Self, DecodeError> {
        decode(json)
    }

    /// Encodes this value in its canonical ADR-015 JSON representation.
    pub fn to_json(&self) -> Json {
        parse(&self.to_canonical()).expect("a value always writes valid JSON")
    }

    /// The value's one canonical text: short forms where allowed, RFC 8785 serialization.
    pub fn to_canonical(&self) -> String {
        self.canonical(true)
    }

    /// Canonical text with all native notes removed, including from nested values.
    /// Opaque extension payloads are untouched.
    pub fn to_canonical_without_native(&self) -> String {
        self.canonical(false)
    }

    fn canonical(&self, include_native: bool) -> String {
        let mut out = String::new();
        self.write_canonical(&mut out, include_native);
        out
    }

    pub(crate) fn write_canonical(&self, out: &mut String, include_native: bool) {
        let mut pending = vec![Out::Node(self)];
        while let Some(piece) = pending.pop() {
            match piece {
                Out::Text(t) => out.push_str(t),
                Out::Owned(s) => out.push_str(&s),
                Out::Node(value) => value.write_shallow(out, &mut pending, include_native),
            }
        }
    }

    /// Writes this value's own text and queues its children, last first.
    fn write_shallow<'a>(
        &'a self,
        out: &mut String,
        pending: &mut Vec<Out<&'a Value>>,
        include_native: bool,
    ) {
        let native = if include_native {
            self.native.as_deref()
        } else {
            None
        };
        let short = native.is_none();
        match &self.data {
            Data::Null if short => out.push_str("null"),
            Data::Bool(b) if short => out.push_str(if *b { "true" } else { "false" }),
            Data::Int(i) if short && i.is_safe() => out.push_str(&i.0),
            Data::String(s) if short => write_string(out, s),
            Data::List(items) if short => {
                out.push('[');
                pending.push(Out::Text("]"));
                queue_separated(pending, items.iter().map(Out::Node));
            }
            Data::List(items) => {
                self.open_tag(out, "$list");
                out.push('[');
                pending.push(Self::close_tag(native));
                pending.push(Out::Text("]"));
                queue_separated(pending, items.iter().map(Out::Node));
            }
            Data::Map(entries) => {
                self.open_tag(out, "$map");
                out.push('[');
                pending.push(Self::close_tag(native));
                pending.push(Out::Text("]"));
                let pairs = entries.iter().map(|(key, value)| {
                    [
                        Out::Text("["),
                        Out::Node(key),
                        Out::Text(","),
                        Out::Node(value),
                        Out::Text("]"),
                    ]
                });
                let mut pairs: Vec<_> = pairs.collect();
                while let Some(pair) = pairs.pop() {
                    pending.extend(pair.into_iter().rev());
                    if !pairs.is_empty() {
                        pending.push(Out::Text(","));
                    }
                }
            }
            data => {
                let (tag, payload) = match data {
                    Data::Null => ("$null", "null".to_string()),
                    Data::Bool(b) => ("$bool", b.to_string()),
                    Data::Int(i) => ("$int", json_string(&i.0)),
                    Data::Float(f) => ("$float", float_text(*f)),
                    Data::String(s) => ("$string", json_string(s)),
                    Data::Bytes(b) => ("$bytes", json_string(&BASE64.encode(b))),
                    Data::Extension { tag, payload } => (tag.as_str(), payload.clone()),
                    Data::List(_) | Data::Map(_) => unreachable!("containers are handled above"),
                };
                self.open_tag(out, tag);
                out.push_str(&payload);
                if let Out::Owned(close) = Self::close_tag(native) {
                    out.push_str(&close);
                }
            }
        }
    }

    /// `{"<tag>":` — every tag starts with `$`, which sorts before `native`.
    fn open_tag(&self, out: &mut String, tag: &str) {
        out.push('{');
        write_string(out, tag);
        out.push(':');
    }

    /// `,"native":"…"}`, or `}` without a note.
    fn close_tag(native: Option<&str>) -> Out<&'static Value> {
        Out::Owned(match native {
            Some(note) => format!(",\"native\":{}}}", json_string(note)),
            None => "}".to_string(),
        })
    }
}

/// Queues `items` comma-separated so that the first one is written first.
fn queue_separated<N>(pending: &mut Vec<Out<N>>, items: impl DoubleEndedIterator<Item = Out<N>>) {
    let mut first = true;
    for item in items.rev() {
        if !first {
            pending.push(Out::Text(","));
        }
        pending.push(item);
        first = false;
    }
}

fn float_text(f: f64) -> String {
    if f.is_nan() {
        "\"NaN\"".to_string()
    } else if f.is_infinite() {
        if f > 0.0 { "\"inf\"" } else { "\"-inf\"" }.to_string()
    } else if f == 0.0 && f.is_sign_negative() {
        "\"-0\"".to_string()
    } else {
        ecmascript_number(f)
    }
}

/// serde_json escapes exactly what RFC 8785 requires: `"`, `\` and control characters, with
/// the short escapes where they exist and lower-case `\u00xx` otherwise.
fn json_string(s: &str) -> String {
    serde_json::to_string(s).expect("a string always serializes")
}

pub(crate) fn write_string(out: &mut String, s: &str) {
    out.push_str(&json_string(s));
}

/// ECMAScript `Number.prototype.toString` for a finite number, as RFC 8785 requires.
/// Negative zero prints as `0`.
fn ecmascript_number(f: f64) -> String {
    if f == 0.0 {
        return "0".to_string();
    }
    // serde_json uses shortest round-tripping digits with ties to even; Rust's
    // standard formatter can choose the other decimal on a halfway case.
    let decimal = serde_json::to_string(&f).expect("a finite number serializes");
    let (mantissa, exponent) = decimal.split_once('e').map_or_else(
        || (decimal.as_str(), 0),
        |(mantissa, exponent)| (mantissa, exponent.parse().expect("decimal exponent")),
    );
    let (sign, mantissa) = mantissa
        .strip_prefix('-')
        .map_or(("", mantissa), |m| ("-", m));
    let point = mantissa.find('.').unwrap_or(mantissa.len());
    let digits: String = mantissa.chars().filter(|&c| c != '.').collect();
    let trimmed = digits.trim_start_matches('0');
    let leading = digits.len() - trimmed.len();
    let digits = trimmed.trim_end_matches('0');
    let k = digits.len();
    let n = point as i32 - leading as i32 + exponent;
    let body = match usize::try_from(n) {
        Ok(n) if k <= n && n <= 21 => format!("{digits}{}", "0".repeat(n - k)),
        Ok(n) if 0 < n && n <= 21 => format!("{}.{}", &digits[..n], &digits[n..]),
        _ if -6 < n && n <= 0 => format!("0.{}{digits}", "0".repeat(n.unsigned_abs() as usize)),
        _ => {
            let fraction = if k > 1 {
                format!(".{}", &digits[1..])
            } else {
                String::new()
            };
            let e = n - 1;
            format!(
                "{}{fraction}e{}{}",
                &digits[..1],
                if e >= 0 { "+" } else { "-" },
                e.unsigned_abs()
            )
        }
    };
    format!("{sign}{body}")
}

/// Serializes JSON as RFC 8785 text, refusing numbers that overflow binary64.
/// This does not validate an ATA document or normalize ADR-015 values.
pub fn canonical_json(root: &Json) -> Result<String, String> {
    canonical_document(root, &Shape::Serialization)
}

/// Checks ADR-015 item 10 for a document or subtree with no ADR-015 value positions.
/// Rust strings already contain only Unicode scalar values.
pub fn validate_plain(root: &Json) -> Result<(), String> {
    let mut pending = vec![root];
    while let Some(json) = pending.pop() {
        match json {
            Json::Number(n) => {
                plain_number(n.as_str())?;
            }
            Json::Array(items) => pending.extend(items),
            Json::Object(members) => pending.extend(members.values()),
            _ => {}
        }
    }
    Ok(())
}

fn plain_number(token: &str) -> Result<f64, String> {
    let number = finite_number(token)?;
    if number.abs() > MAX_SAFE_INT as f64 {
        return Err(format!(
            "`{token}` exceeds the plain JSON safe number range"
        ));
    }
    Ok(number)
}

/// A nonnegative integer member, interpreted as binary64 rather than a lexical token.
pub(crate) fn safe_uint(json: &Json) -> Option<u64> {
    let n = plain_number(json.as_number()?.as_str()).ok()?;
    (n >= 0.0 && n.fract() == 0.0).then_some(n as u64)
}

/// Value positions in a known ATA document shape. Other positions are plain JSON.
pub(crate) enum Shape {
    Plain,
    Value,
    Object(&'static [(&'static str, Shape)], &'static Shape),
    Array(&'static Shape),
    Serialization,
}

pub(crate) fn canonical_document(root: &Json, shape: &Shape) -> Result<String, String> {
    let mut out = String::new();
    let mut pending = vec![Out::Node((root, shape))];
    while let Some(piece) = pending.pop() {
        let (json, shape) = match piece {
            Out::Text(t) => {
                out.push_str(t);
                continue;
            }
            Out::Owned(s) => {
                out.push_str(&s);
                continue;
            }
            Out::Node(node) => node,
        };
        match shape {
            Shape::Value => {
                Value::from_json(json)
                    .map_err(|err| err.to_string())?
                    .write_canonical(&mut out, true);
                continue;
            }
            Shape::Array(_) if !json.is_array() => return Err("expected an array".into()),
            Shape::Object(..) if !json.is_object() => return Err("expected an object".into()),
            _ => {}
        }
        match json {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Number(n) => {
                let number = if matches!(shape, Shape::Serialization) {
                    finite_number(n.as_str())?
                } else {
                    plain_number(n.as_str())?
                };
                out.push_str(&ecmascript_number(number));
            }
            Json::String(s) => write_string(&mut out, s),
            Json::Array(items) => {
                out.push('[');
                pending.push(Out::Text("]"));
                let item = match shape {
                    Shape::Array(item) => *item,
                    Shape::Serialization => shape,
                    _ => &Shape::Plain,
                };
                queue_separated(
                    &mut pending,
                    items.iter().map(|node| Out::Node((node, item))),
                );
            }
            Json::Object(members) => {
                let mut members: Vec<_> = members.iter().collect();
                members.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
                out.push('{');
                pending.push(Out::Text("}"));
                for (i, (name, value)) in members.into_iter().enumerate().rev() {
                    let member = match shape {
                        Shape::Object(fields, other) => fields
                            .iter()
                            .find_map(|(field, shape)| (*field == name).then_some(shape))
                            .unwrap_or(other),
                        Shape::Serialization => shape,
                        _ => &Shape::Plain,
                    };
                    pending.push(Out::Node((value, member)));
                    pending.push(Out::Owned(format!("{}:", json_string(name))));
                    if i > 0 {
                        pending.push(Out::Text(","));
                    }
                }
            }
        }
    }
    Ok(out)
}
