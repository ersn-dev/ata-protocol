//! Project state (ADR-019). Owned by the state slice.

use std::collections::BTreeSet;
use std::str::FromStr;

use hmac::{Hmac, KeyInit as _, Mac};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::Sha256;

use crate::api::{ApiError, ErrorCode};
use crate::json::{canonical_json, digest, is_digest, parse_strict, prefixed_hex};
use crate::scenario::is_name;
use crate::value::MAX_SAFE_INT;

mod event;
mod log;
mod proposal;
mod session;
mod store;

pub use event::*;
pub use log::*;
pub use proposal::*;
pub use session::*;
pub use store::*;

/// A private project-local HMAC key, intentionally not printable.
pub struct SigningKey([u8; 32]);

impl SigningKey {
    /// Wrap 32 octets of private key material.
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    fn mac(&self, text: &str) -> Hmac<Sha256> {
        let mut mac = Hmac::new_from_slice(&self.0).expect("HMAC accepts keys of any length");
        mac.update(text.as_bytes());
        mac
    }

    fn sign(&self, text: &str) -> String {
        prefixed_hex("hmac-sha256:", &self.mac(text).finalize().into_bytes())
    }

    fn verifies(&self, text: &str, signature: &str) -> bool {
        let Some(hex_value) = signature.strip_prefix("hmac-sha256:") else {
            return false;
        };
        if !hex(hex_value, 64) {
            return false;
        }
        let mut tag = [0; 32];
        for (i, byte) in tag.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex_value[2 * i..2 * i + 2], 16).expect("validated hex");
        }
        self.mac(text).verify_slice(&tag).is_ok()
    }
}

fn read<T: DeserializeOwned>(text: &str) -> Result<T, ApiError> {
    let mut value = parse_strict(text).map_err(|err| invalid(err.to_string()))?;
    let mut pending = vec![&mut value];
    while let Some(value) = pending.pop() {
        match value {
            serde_json::Value::Number(_) => {
                // All numeric members of the state formats are unsigned integers.
                if let Some(n) = crate::value::safe_uint(value) {
                    *value = n.into();
                } else {
                    return Err(invalid("expected a nonnegative safe integer".into()));
                }
            }
            serde_json::Value::Array(items) => pending.extend(items),
            serde_json::Value::Object(members) => pending.extend(members.values_mut()),
            _ => {}
        }
    }
    T::deserialize(value).map_err(|err| invalid(err.to_string()))
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

fn canonical(value: &impl Serialize) -> String {
    let json = serde_json::to_value(value).expect("state events serialize");
    canonical_json(&json).expect("state events contain finite JSON numbers")
}

fn unsigned(event: &impl Serialize) -> String {
    let mut json = serde_json::to_value(event).expect("state events serialize");
    json.as_object_mut()
        .expect("event is an object")
        .remove("sig");
    canonical_json(&json).expect("state events contain finite JSON numbers")
}

fn invalid(message: String) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidStateFile,
        message,
    }
}

fn require(condition: bool, message: &str) -> Result<(), ApiError> {
    if condition {
        Ok(())
    } else {
        Err(invalid(message.into()))
    }
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn proposal_id(s: &str) -> bool {
    s.strip_prefix("p-").is_some_and(|n| {
        !n.starts_with('0') && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
    })
}

fn utc(s: &str) -> bool {
    let b = s.as_bytes();
    let numeric = |start: usize, len: usize| {
        b.get(start..start + len)?.iter().try_fold(0u32, |n, &b| {
            b.is_ascii_digit().then(|| n * 10 + u32::from(b - b'0'))
        })
    };
    let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) = (
        numeric(0, 4),
        numeric(5, 2),
        numeric(8, 2),
        numeric(11, 2),
        numeric(14, 2),
        numeric(17, 2),
    ) else {
        return false;
    };
    let days = match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    if b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
        || !(1..=days).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
        || second == 60 && (hour != 23 || minute != 59 || day != days)
    {
        return false;
    }
    let suffix = &s[19..];
    let suffix = if let Some(fraction) = suffix.strip_prefix('.') {
        let end = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if end == 0 {
            return false;
        }
        &fraction[end..]
    } else {
        suffix
    };
    matches!(suffix, "Z" | "z" | "+00:00")
}

#[cfg(test)]
mod tests;
