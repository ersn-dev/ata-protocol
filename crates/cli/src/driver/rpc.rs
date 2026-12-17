//! The driver-protocol server side shared by the shipped drivers: JSON-RPC error codes, the
//! error reply type, and request-id and member validators.

use ata_types::{json::serde_json::Value as Json, scenario::is_name};

pub(super) const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;

pub(super) const PARSE_ERROR: i64 = -32700;
pub(super) const INVALID_REQUEST: i64 = -32600;
pub(super) const METHOD_NOT_FOUND: i64 = -32601;
pub(super) const INVALID_PARAMS: i64 = -32602;
pub(super) const SESSION_STATE: i64 = -32000;
pub(super) const INFRASTRUCTURE: i64 = -32001;

/// A JSON-RPC error reply.
#[derive(Debug)]
pub(super) struct Rpc {
    pub(super) code: i64,
    pub(super) message: String,
}

impl Rpc {
    pub(super) fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub(super) fn params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }
}

pub(super) fn is_extension(key: &str) -> bool {
    key.strip_prefix("x-").is_some_and(is_name)
}

pub(super) fn is_digest(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

pub(super) fn echoable(id: &Json) -> bool {
    match id {
        Json::Null | Json::String(_) => true,
        Json::Number(number) => number
            .as_i64()
            .is_some_and(|n| (-MAX_SAFE_INT..=MAX_SAFE_INT).contains(&n)),
        _ => false,
    }
}
