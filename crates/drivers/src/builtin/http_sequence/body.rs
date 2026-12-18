//! Response bodies of the `http-sequence` driver: content-type based decoding, an
//! order-preserving JSON parser, binding lookups and conversion to ADR-015 values.

use std::collections::BTreeSet;

use ata_types::json::serde_json::{Value as Json, json};

use super::step::BindSegment;
use crate::rpc::MAX_SAFE_INT;

const MAX_JSON_DEPTH: usize = 1024;

#[derive(Debug)]
pub(super) enum BodyValue {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    String(String),
    Array(Vec<BodyValue>),
    Object(Vec<(String, BodyValue)>),
}

impl BodyValue {
    pub(super) fn lookup(&self, path: &[BindSegment]) -> Option<&BodyValue> {
        let mut current = self;
        for segment in path {
            match (segment, current) {
                (BindSegment::Key(key), BodyValue::Object(pairs)) => {
                    current = pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)?;
                }
                (BindSegment::Index(idx), BodyValue::Array(items)) => {
                    let idx = usize::try_from(*idx).ok()?;
                    current = items.get(idx)?;
                }
                _ => return None,
            }
        }
        Some(current)
    }

    pub(super) fn to_adr015_json(&self) -> Json {
        match self {
            BodyValue::Null => Json::Null,
            BodyValue::Bool(b) => Json::Bool(*b),
            BodyValue::Int(s) => {
                if let Ok(n) = s.parse::<i64>()
                    && (-MAX_SAFE_INT..=MAX_SAFE_INT).contains(&n)
                {
                    json!(n)
                } else {
                    json!({"$int": s})
                }
            }
            BodyValue::Float(x) => {
                if x.is_infinite() {
                    json!({"$float": if x.is_sign_positive() { "inf" } else { "-inf" }})
                } else if *x == 0.0 && x.is_sign_negative() {
                    json!({"$float": "-0"})
                } else {
                    json!({"$float": x})
                }
            }
            BodyValue::String(s) => Json::String(s.clone()),
            BodyValue::Array(items) => {
                Json::Array(items.iter().map(Self::to_adr015_json).collect())
            }
            BodyValue::Object(pairs) => {
                let entries: Vec<Json> = pairs
                    .iter()
                    .map(|(k, v)| json!([k, v.to_adr015_json()]))
                    .collect();
                json!({"$map": entries})
            }
        }
    }
}

pub(super) fn decode_body(headers: &[(String, String)], raw: &[u8]) -> Option<BodyValue> {
    let media = headers
        .iter()
        .find(|(k, _)| k == "content-type")
        .map(|(_, v)| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    if !(media == "application/json" || media.ends_with("+json")) {
        return None;
    }
    let text = std::str::from_utf8(raw).ok()?;
    parse_body_json(text).ok()
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

fn parse_body_json(text: &str) -> Result<BodyValue, ()> {
    let mut parser = JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
        depth: 0,
    };
    parser.skip_ws();
    let val = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(());
    }
    Ok(val)
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<BodyValue, ()> {
        self.skip_ws();
        match self.peek().ok_or(())? {
            b'n' => {
                self.expect_bytes(b"null")?;
                Ok(BodyValue::Null)
            }
            b't' => {
                self.expect_bytes(b"true")?;
                Ok(BodyValue::Bool(true))
            }
            b'f' => {
                self.expect_bytes(b"false")?;
                Ok(BodyValue::Bool(false))
            }
            b'"' => self.parse_string().map(BodyValue::String),
            b'[' => self.parse_array(),
            b'{' => self.parse_object(),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(()),
        }
    }

    fn expect_bytes(&mut self, expected: &[u8]) -> Result<(), ()> {
        if self.bytes.get(self.pos..self.pos + expected.len()) == Some(expected) {
            self.pos += expected.len();
            Ok(())
        } else {
            Err(())
        }
    }

    fn parse_array(&mut self) -> Result<BodyValue, ()> {
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err(());
        }
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(BodyValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(BodyValue::Array(items));
                }
                _ => return Err(()),
            }
        }
    }

    fn parse_object(&mut self) -> Result<BodyValue, ()> {
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err(());
        }
        self.pos += 1; // '{'
        self.skip_ws();
        let mut pairs = Vec::new();
        let mut seen = BTreeSet::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(BodyValue::Object(pairs));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(());
            }
            let key = self.parse_string()?;
            if !seen.insert(key.clone()) {
                return Err(());
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(());
            }
            self.pos += 1;
            let val = self.parse_value()?;
            pairs.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(BodyValue::Object(pairs));
                }
                _ => return Err(()),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, ()> {
        self.pos += 1; // '"'
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b < 0x20 {
                return Err(());
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos).ok_or(())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            // High surrogate must be followed by `\u` + low surrogate.
                            if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                return Err(());
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(());
                            }
                            let scalar = 0x10000
                                + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                            let ch = char::from_u32(scalar).ok_or(())?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            // Lone low surrogate.
                            return Err(());
                        } else {
                            let ch = char::from_u32(u32::from(code)).ok_or(())?;
                            out.push(ch);
                        }
                    }
                    _ => return Err(()),
                }
            } else {
                // Safe because `self.bytes` came from a valid UTF-8 `&str`.
                let rest = std::str::from_utf8(&self.bytes[self.pos..]).map_err(|_| ())?;
                let ch = rest.chars().next().ok_or(())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(())
    }

    fn parse_hex4(&mut self) -> Result<u16, ()> {
        let slice = self.bytes.get(self.pos..self.pos + 4).ok_or(())?;
        let text = std::str::from_utf8(slice).map_err(|_| ())?;
        let val = u16::from_str_radix(text, 16).map_err(|_| ())?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<BodyValue, ()> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(()),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let token = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| ())?;
        if token == "-0" {
            return Ok(BodyValue::Float(-0.0));
        }
        if is_float {
            let x: f64 = token.parse().map_err(|_| ())?;
            Ok(BodyValue::Float(x))
        } else {
            Ok(BodyValue::Int(token.to_owned()))
        }
    }
}
