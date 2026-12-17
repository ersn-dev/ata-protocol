//! The RFC 8785 canonical JSON writer: plain JSON, ADR-015 value positions and number text.

use serde_json::Value as Json;

use crate::value::{MAX_SAFE_INT, Value, finite_number};

/// A piece of canonical output: text to append, or a node still to be written.
pub(crate) enum Out<N> {
    Node(N),
    Text(&'static str),
    Owned(String),
}

/// Queues `items` comma-separated so that the first one is written first.
pub(crate) fn queue_separated<N>(
    pending: &mut Vec<Out<N>>,
    items: impl DoubleEndedIterator<Item = Out<N>>,
) {
    let mut first = true;
    for item in items.rev() {
        if !first {
            pending.push(Out::Text(","));
        }
        pending.push(item);
        first = false;
    }
}

pub(crate) fn float_text(f: f64) -> String {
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
pub(crate) fn json_string(s: &str) -> String {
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

pub(crate) fn plain_number(token: &str) -> Result<f64, String> {
    let number = finite_number(token)?;
    if number.abs() > MAX_SAFE_INT as f64 {
        return Err(format!(
            "`{token}` exceeds the plain JSON safe number range"
        ));
    }
    Ok(number)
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
