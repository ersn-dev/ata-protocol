//! Step input of the `http-sequence` driver: decoding a `request` step, encoding its JSON
//! body, and substituting `{{...}}` placeholders from earlier response bindings.

use std::collections::BTreeMap;

use ata_types::{
    scenario::is_name,
    value::{Data, Value},
};

use super::{ScenarioFailure, is_header_name};

pub(super) enum BodyInput {
    Raw(Vec<u8>),
    Json(String),
}

#[derive(Debug, Clone)]
pub(super) enum BindSegment {
    Key(String),
    Index(i64),
}

pub(super) struct RequestInput {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) headers: BTreeMap<String, String>,
    pub(super) body: Option<BodyInput>,
    pub(super) bind: Vec<(String, Vec<BindSegment>)>,
}

impl RequestInput {
    pub(super) fn parse(value: Value) -> Result<Self, ScenarioFailure> {
        let Data::Map(entries) = value.data else {
            return Err(ScenarioFailure::new(
                "request input must be a map of method, path, headers, body, bind",
            ));
        };
        let mut method: Option<String> = None;
        let mut path: Option<String> = None;
        let mut headers = BTreeMap::new();
        let mut body: Option<BodyInput> = None;
        let mut bind = Vec::new();

        for (key, val) in entries {
            let Data::String(key) = key.data else {
                return Err(ScenarioFailure::new("request maps need string keys"));
            };
            match key.as_str() {
                "method" => match val.data {
                    Data::String(s)
                        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_uppercase()) =>
                    {
                        method = Some(s);
                    }
                    _ => {
                        return Err(ScenarioFailure::new("method must be an uppercase token"));
                    }
                },
                "path" => match val.data {
                    Data::String(s) if s.starts_with('/') && !s.contains(['\r', '\n']) => {
                        path = Some(s);
                    }
                    _ => {
                        return Err(ScenarioFailure::new("path must start with /"));
                    }
                },
                "headers" => {
                    let Data::Map(items) = val.data else {
                        return Err(ScenarioFailure::new(
                            "headers must map lowercase header names to strings",
                        ));
                    };
                    for (hk, hv) in items {
                        let (Data::String(hk), Data::String(hv)) = (hk.data, hv.data) else {
                            return Err(ScenarioFailure::new(
                                "headers must map lowercase header names to strings",
                            ));
                        };
                        if !is_header_name(&hk) || hv.contains(['\r', '\n']) {
                            return Err(ScenarioFailure::new(
                                "headers must map lowercase header names to strings",
                            ));
                        }
                        headers.insert(hk, hv);
                    }
                }
                "body" => match val.data {
                    Data::Null => body = None,
                    Data::Bytes(bytes) => body = Some(BodyInput::Raw(bytes)),
                    _ => body = Some(BodyInput::Json(encode_body_json(&val)?)),
                },
                "bind" => {
                    let Data::Map(items) = val.data else {
                        return Err(ScenarioFailure::new(
                            "bind must map variable names to body locations",
                        ));
                    };
                    for (bk, bv) in items {
                        let Data::String(name) = bk.data else {
                            return Err(ScenarioFailure::new(
                                "bind must map variable names to body locations",
                            ));
                        };
                        if !is_name(&name) {
                            return Err(ScenarioFailure::new(format!(
                                "bind {name:?} needs a list of map keys and list indexes"
                            )));
                        }
                        let Data::List(segments) = bv.data else {
                            return Err(ScenarioFailure::new(format!(
                                "bind {name:?} needs a list of map keys and list indexes"
                            )));
                        };
                        let mut parsed = Vec::with_capacity(segments.len());
                        for seg in segments {
                            match seg.data {
                                Data::String(s) => parsed.push(BindSegment::Key(s)),
                                Data::Int(s) => {
                                    let idx = s.as_str().parse::<i64>().map_err(|_| {
                                        ScenarioFailure::new(format!(
                                            "bind {name:?} index out of range"
                                        ))
                                    })?;
                                    parsed.push(BindSegment::Index(idx));
                                }
                                _ => {
                                    return Err(ScenarioFailure::new(format!(
                                        "bind {name:?} needs a list of map keys and list indexes"
                                    )));
                                }
                            }
                        }
                        bind.push((name, parsed));
                    }
                }
                _ => {
                    return Err(ScenarioFailure::new(
                        "request input must be a map of method, path, headers, body, bind",
                    ));
                }
            }
        }

        let method =
            method.ok_or_else(|| ScenarioFailure::new("method must be an uppercase token"))?;
        let path = path.ok_or_else(|| ScenarioFailure::new("path must start with /"))?;
        Ok(Self {
            method,
            path,
            headers,
            body,
            bind,
        })
    }
}

fn encode_body_json(value: &Value) -> Result<String, ScenarioFailure> {
    let mut out = String::new();
    write_body_json(value, &mut out)?;
    Ok(out)
}

fn write_body_json(value: &Value, out: &mut String) -> Result<(), ScenarioFailure> {
    match &value.data {
        Data::Null => out.push_str("null"),
        Data::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Data::Int(s) => out.push_str(s.as_str()),
        Data::Float(x) => {
            if !x.is_finite() {
                return Err(ScenarioFailure::new(
                    "invalid body: JSON has no NaN or infinity",
                ));
            }
            if *x == 0.0 && x.is_sign_negative() {
                out.push_str("-0.0");
            } else {
                let s = ata_types::json::serde_json::to_string(x)
                    .map_err(|err| ScenarioFailure::new(format!("invalid body float: {err}")))?;
                out.push_str(&s);
            }
        }
        Data::String(s) => {
            let encoded = ata_types::json::serde_json::to_string(s)
                .map_err(|err| ScenarioFailure::new(format!("invalid body string: {err}")))?;
            out.push_str(&encoded);
        }
        Data::List(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_body_json(item, out)?;
            }
            out.push(']');
        }
        Data::Map(entries) => {
            out.push('{');
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let Data::String(key) = &k.data else {
                    return Err(ScenarioFailure::new("request maps need string keys"));
                };
                let encoded = ata_types::json::serde_json::to_string(key)
                    .map_err(|err| ScenarioFailure::new(format!("invalid body key: {err}")))?;
                out.push_str(&encoded);
                out.push(':');
                write_body_json(v, out)?;
            }
            out.push('}');
        }
        Data::Bytes(_) => {
            return Err(ScenarioFailure::new(
                "invalid body: nested $bytes cannot be JSON-encoded",
            ));
        }
        Data::Extension { tag, .. } => {
            return Err(ScenarioFailure::new(format!(
                "unsupported {tag} value in request body"
            )));
        }
    }
    Ok(())
}

pub(super) fn substitute_placeholders(
    path: &str,
    variables: &BTreeMap<String, String>,
) -> Result<String, ScenarioFailure> {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            out.push_str(&rest[open..]);
            return Ok(out);
        };
        let inside = &after_open[..close];
        if inside.contains('{') {
            // Only replace innermost `{[^{}]*}`, matching Python's `\{([^{}]*)\}`.
            let next_open = inside.find('{').unwrap();
            out.push('{');
            out.push_str(&inside[..next_open]);
            rest = &after_open[next_open..];
            continue;
        }
        let value = variables.get(inside).ok_or_else(|| {
            ScenarioFailure::new(format!("path uses unbound variable {inside:?}"))
        })?;
        out.push_str(value);
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}
