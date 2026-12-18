//! The runner–driver JSON-RPC 2.0 framing shared by the shipped drivers (tool protocol §4.2):
//! the NDJSON serve loop, request validation, reply and error text, and the request member
//! checks both drivers apply.

use std::io::{self, BufRead, Write};

use ata_types::{
    json::{
        canonical_json, parse_strict,
        serde_json::{Map, Value as Json, json},
        validate_plain,
    },
    scenario::is_name,
};

pub(crate) const PARSE_ERROR: i64 = -32700;
pub(crate) const INVALID_REQUEST: i64 = -32600;
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;
pub(crate) const INVALID_PARAMS: i64 = -32602;
/// A request out of order for the session state.
pub(crate) const SESSION_STATE: i64 = -32000;
/// A call-wide driver or infrastructure failure.
pub(crate) const INFRASTRUCTURE: i64 = -32001;
/// Largest portable integer magnitude, `2^53 - 1` (data-model §1.5).
pub(crate) const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;

/// A JSON-RPC error reply.
#[derive(Debug)]
pub(crate) struct Rpc {
    pub(crate) code: i64,
    pub(crate) message: String,
}

impl Rpc {
    pub(crate) fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub(crate) fn params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }
}

/// A driver's session state behind the framing.
pub(crate) trait Handler: Default {
    /// Answer one well-formed request whose `params` is an object.
    fn dispatch(&mut self, method: &str, params: &Map<String, Json>) -> Result<Json, Rpc>;

    /// Whether `shutdown` has been answered.
    fn finished(&self) -> bool;

    /// Release session resources once serving ends, by end of input or `shutdown`.
    fn close(&mut self) {}

    /// One request line to its reply text, or `None` for a notification.
    fn handle(&mut self, line: &[u8]) -> Option<String> {
        let message = match std::str::from_utf8(line)
            .map_err(|err| err.to_string())
            .and_then(|text| parse_strict(text).map_err(|err| err.to_string()))
        {
            Ok(message) => message,
            Err(err) => {
                return Some(error_reply(
                    &Json::Null,
                    PARSE_ERROR,
                    &format!("parse error: {err}"),
                ));
            }
        };
        let Some(request) = message.as_object() else {
            return Some(error_reply(
                &Json::Null,
                INVALID_REQUEST,
                "a request is one JSON object",
            ));
        };
        let id = request.get("id").cloned().unwrap_or(Json::Null);
        if !echoable(&id) {
            return Some(error_reply(
                &Json::Null,
                INVALID_REQUEST,
                "id must be a string, an integer within 2^53-1 or null",
            ));
        }
        let method = request.get("method").and_then(Json::as_str);
        let known = request
            .keys()
            .all(|key| matches!(key.as_str(), "jsonrpc" | "method" | "params" | "id"));
        let (Some(method), true) = (
            method,
            known && request.get("jsonrpc") == Some(&json!("2.0")),
        ) else {
            return Some(error_reply(
                &id,
                INVALID_REQUEST,
                "not a JSON-RPC 2.0 request",
            ));
        };
        if !request.contains_key("id") {
            return None;
        }
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
        let result = match params.as_object() {
            None => Err(Rpc::params("params must be an object")),
            Some(params) => self.dispatch(method, params),
        };
        Some(match result {
            Ok(result) => canonical(json!({"jsonrpc": "2.0", "id": id, "result": result})),
            Err(err) => error_reply(&id, err.code, &err.message),
        })
    }
}

/// Serve one driver session: one request per line in, one reply per line out. Returns whether
/// the session ended with `shutdown`.
pub(crate) fn serve<H: Handler>(
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<bool> {
    let mut handler = H::default();
    let mut line = Vec::new();
    let result = loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            break Ok(false);
        }
        let request = line.strip_suffix(b"\n").unwrap_or(&line);
        if let Some(reply) = handler.handle(request) {
            output.write_all(reply.as_bytes())?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
        if handler.finished() {
            break Ok(true);
        }
    };
    handler.close();
    result
}

/// `points` of a `step` request: point names to their declared component arrays.
pub(crate) fn read_points(points: Option<&Json>) -> Result<Vec<(String, Vec<String>)>, String> {
    const SHAPE: &str = "points must map point names to component arrays";
    let points = points.and_then(Json::as_object).ok_or(SHAPE)?;
    points
        .iter()
        .map(|(point, components)| {
            if !is_name(point) {
                return Err(SHAPE.to_owned());
            }
            let components = components
                .as_array()
                .filter(|c| !c.is_empty())
                .and_then(|c| {
                    c.iter()
                        .map(|item| item.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(|| format!("point {point:?} needs a non-empty components array"))?;
            Ok((point.clone(), components))
        })
        .collect()
}

/// Refuse a member of `object` that is neither `allowed` nor a plain `x-` extension.
pub(crate) fn check_members(
    object: &Map<String, Json>,
    allowed: &[&str],
    what: &str,
) -> Result<(), String> {
    for (key, value) in object {
        if !allowed.contains(&key.as_str()) && !plain_extension(key, value, what)? {
            return Err(format!("unknown {what} member {key:?}"));
        }
    }
    Ok(())
}

/// Whether `key` names an `x-` extension member; its `value` must be portable plain JSON
/// (data-model §1.5).
pub(crate) fn plain_extension(key: &str, value: &Json, what: &str) -> Result<bool, String> {
    if !key.strip_prefix("x-").is_some_and(is_name) {
        return Ok(false);
    }
    validate_plain(value).map_err(|err| format!("invalid {what} member {key:?}: {err}"))?;
    Ok(true)
}

/// Whether `text` is a `sha256:` digest in lowercase hex.
pub(crate) fn is_digest(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn echoable(id: &Json) -> bool {
    match id {
        Json::Null | Json::String(_) => true,
        Json::Number(number) => number
            .as_i64()
            .is_some_and(|n| (-MAX_SAFE_INT..=MAX_SAFE_INT).contains(&n)),
        _ => false,
    }
}

fn error_reply(id: &Json, code: i64, message: &str) -> String {
    canonical(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
}

fn canonical(payload: Json) -> String {
    canonical_json(&payload).unwrap_or_else(|_| payload.to_string())
}
