//! Strict JSON parsing, canonical JSON and digest helpers for wire formats.

pub use crate::value::{canonical_json, validate_plain};
pub use serde_json;

use std::fmt;

use serde_json::{Map, Number, Value as Json};
use sha2::{Digest as _, Sha256};

/// Standalone value nesting this reader accepts. ADR-015 requires at least 1024 levels.
pub const MAX_DEPTH: usize = 1024;

/// Why a text is not valid strict JSON or not a valid encoded value.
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

/// Deepest nesting of arrays and objects in `text`, strings skipped.
fn nesting_depth(text: &str) -> usize {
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

/// The raw 32-byte SHA-256 digest of `bytes`.
pub fn digest_bytes(bytes: impl AsRef<[u8]>) -> [u8; 32] {
    Sha256::digest(bytes.as_ref()).into()
}

/// The SHA-256 digest of `bytes`, prefixed by `sha256:`.
pub fn digest(bytes: impl AsRef<[u8]>) -> String {
    prefixed_hex("sha256:", &digest_bytes(bytes))
}

/// The SHA-256 digest of everything `reader` yields, prefixed by `sha256:`, without buffering
/// it whole (for large files such as executables).
pub fn reader_digest(mut reader: impl std::io::Read) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = [0; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => hasher.update(&buffer[..read]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(prefixed_hex("sha256:", &hasher.finalize()))
}

/// `prefix` followed by `bytes` as lowercase hex.
pub(crate) fn prefixed_hex(prefix: &str, bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(prefix.len() + 2 * bytes.len());
    text.push_str(prefix);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 0xf)]));
    }
    text
}

/// Whether `text` is formatted as `sha256:` followed by 64 lowercase hex digits.
pub fn is_digest(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Wire envelopes allow at least this many JSON levels beyond the ADR-015 value floor.
pub const ENVELOPE_HEADROOM: usize = 32;

/// Parses JSON without accepting duplicate members or changing the spelling of number tokens.
/// Accepts the ADR-015 nesting floor plus room for a wire envelope.
pub fn parse_strict(text: &str) -> Result<Json, DecodeError> {
    parse_at_depth(text, MAX_DEPTH + ENVELOPE_HEADROOM)
}

pub(crate) fn parse_at_depth(text: &str, limit: usize) -> Result<Json, DecodeError> {
    let depth = nesting_depth(text);
    if depth > limit {
        return Err(error(
            "$",
            format!("nested {depth} levels deep; at most {limit}"),
        ));
    }
    parse(text)
}

/// Reads canonical output as JSON without imposing the input nesting limit on writers.
pub(crate) fn parse(text: &str) -> Result<Json, DecodeError> {
    Parser { rest: text }.parse()
}

/// Read one strict JSON value followed by non-JSON syntax, such as a map selector's `}`.
pub(crate) fn parse_prefix(text: &str) -> Result<(Json, &str), DecodeError> {
    let mut parser = Parser { rest: text };
    let value = parser.value(MAX_DEPTH + ENVELOPE_HEADROOM)?;
    Ok((value, parser.rest))
}

/// An open container. An object frame also holds the name of the next member's value.
enum Frame {
    Array(Vec<Json>),
    Object(Map<String, Json>, String),
}

struct Parser<'a> {
    rest: &'a str,
}

impl Parser<'_> {
    fn parse(mut self) -> Result<Json, DecodeError> {
        let value = self.value(usize::MAX)?;
        self.space();
        if self.rest.is_empty() {
            Ok(value)
        } else {
            Err(error("$", "extra text after JSON value"))
        }
    }

    fn value(&mut self, limit: usize) -> Result<Json, DecodeError> {
        // Parse scalars with serde_json, but walk containers ourselves: duplicate keys are
        // visible, and no recursion or serde_json's pseudo-map for numbers is involved.
        let mut stack = Vec::new();
        'next: loop {
            let mut value = self.start_value(&mut stack, limit)?;
            while let Some(frame) = stack.last_mut() {
                match frame {
                    Frame::Array(items) => {
                        items.push(value);
                        if self.eat(']') {
                            value = Json::Array(std::mem::take(items));
                        } else {
                            self.require(',')?;
                            continue 'next;
                        }
                    }
                    Frame::Object(members, name) => {
                        match members.entry(std::mem::take(name)) {
                            serde_json::map::Entry::Occupied(entry) => {
                                return Err(error(
                                    "$",
                                    format!("duplicate JSON member {:?}", entry.key()),
                                ));
                            }
                            serde_json::map::Entry::Vacant(entry) => {
                                entry.insert(value);
                            }
                        }
                        if self.eat('}') {
                            value = Json::Object(std::mem::take(members));
                        } else {
                            self.require(',')?;
                            *name = self.member_name()?;
                            continue 'next;
                        }
                    }
                }
                stack.pop();
            }
            return Ok(value);
        }
    }

    fn start_value(&mut self, stack: &mut Vec<Frame>, limit: usize) -> Result<Json, DecodeError> {
        loop {
            if self.eat('[') {
                if self.eat(']') {
                    return Ok(Json::Array(Vec::new()));
                }
                stack.push(Frame::Array(Vec::new()));
            } else if self.eat('{') {
                if self.eat('}') {
                    return Ok(Json::Object(Map::new()));
                }
                stack.push(Frame::Object(Map::new(), self.member_name()?));
            } else if self.rest.starts_with('"') {
                return self.string().map(Json::String);
            } else {
                let end = self
                    .rest
                    .find([',', ']', '}', ' ', '\t', '\r', '\n'])
                    .unwrap_or(self.rest.len());
                let (token, rest) = self.rest.split_at(end);
                self.rest = rest;
                return match token {
                    "null" => Ok(Json::Null),
                    "true" => Ok(Json::Bool(true)),
                    "false" => Ok(Json::Bool(false)),
                    _ => {
                        let number: Number = serde_json::from_str(token)
                            .map_err(|e| error("$", format!("not JSON: {e}")))?;
                        Ok(Json::Number(number))
                    }
                };
            }
            if stack.len() > limit {
                return Err(error("$", format!("nested deeper than {limit} levels")));
            }
        }
    }

    fn string(&mut self) -> Result<String, DecodeError> {
        let mut strings = serde_json::Deserializer::from_str(self.rest).into_iter::<String>();
        let value = strings
            .next()
            .expect("the opening quote is present")
            .map_err(|e| error("$", format!("not JSON: {e}")))?;
        self.rest = &self.rest[strings.byte_offset()..];
        Ok(value)
    }

    fn member_name(&mut self) -> Result<String, DecodeError> {
        self.space();
        if !self.rest.starts_with('"') {
            return Err(error("$", "expected a JSON object member name"));
        }
        let name = self.string()?;
        self.require(':')?;
        Ok(name)
    }

    fn space(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\r', '\n']);
    }

    fn eat(&mut self, token: char) -> bool {
        self.space();
        if let Some(rest) = self.rest.strip_prefix(token) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn require(&mut self, token: char) -> Result<(), DecodeError> {
        if self.eat(token) {
            Ok(())
        } else {
            Err(error("$", format!("expected {token:?} in JSON")))
        }
    }
}

pub(crate) fn object(value: &Json) -> Result<&Map<String, Json>, DecodeError> {
    value
        .as_object()
        .ok_or_else(|| error("$", "expected an object"))
}

pub(crate) fn string<'a>(
    object: &'a Map<String, Json>,
    name: &str,
) -> Result<&'a str, DecodeError> {
    object
        .get(name)
        .and_then(Json::as_str)
        .ok_or_else(|| error("$", format!("{name} must be a string")))
}

pub(crate) fn string_value<'a>(value: &'a Json, name: &str) -> Result<&'a str, DecodeError> {
    value
        .as_str()
        .ok_or_else(|| error("$", format!("{name} must be a string")))
}

pub(crate) fn array(value: &Json) -> Result<&[Json], DecodeError> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| error("$", "expected an array"))
}
