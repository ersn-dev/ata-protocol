//! Traces (ADR-016): one baseline recording per unit.

use std::collections::{BTreeMap, HashSet};
use std::str::FromStr;

use serde_json::{Map, Value as Json, json};

use crate::json::{self, array, fields, is_extension, object, string, string_value};
use crate::value::{Data, DecodeError, Value, error, is_extension_name};

/// Schema id in a trace header.
pub const SCHEMA: &str = "urn:ata-protocol:schema:trace:0";

/// Whether a name is a core observation or a well-formed extension observation.
pub fn is_observation_name(name: &str) -> bool {
    matches!(name, "args_after" | "stdout")
        || name.strip_prefix("x-").is_some_and(is_extension_name)
}

/// A whole trace: header plus at least one case.
#[derive(Debug, Clone)]
pub struct Trace {
    /// The first line.
    pub header: Header,
    /// The recorded calls, in recorded order.
    pub cases: Vec<Case>,
}

/// The first line of a trace.
#[derive(Debug, Clone)]
pub struct Header {
    /// IDL unit id.
    pub unit: String,
    /// Source language name; informational.
    pub lang: String,
    /// The source role's opaque revision of everything the recording depends on.
    pub revision: String,
    /// Comparison settings fixed at recording time.
    pub compare: CompareSettings,
    /// What besides the result each case holds: `args_after`, `stdout`, or `x-<name>`.
    pub observes: Vec<String>,
    /// Canonical `x-` metadata; nested `source` and `compare` entries hold metadata-only objects.
    pub extensions: BTreeMap<String, String>,
}

/// Comparison settings of a trace (ADR-020).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompareSettings {
    /// Compare maps as entry sequences instead of key to value.
    pub key_order: bool,
    /// Compare error messages.
    pub messages: bool,
}

/// One recorded call.
#[derive(Debug, Clone)]
pub struct Case {
    /// Positional arguments.
    pub args: Vec<Value>,
    /// What the call produced.
    pub observation: Observation,
    /// Canonical `x-` metadata; nested standard entries hold metadata-only objects.
    pub extensions: BTreeMap<String, String>,
}

/// One observation returned by the target runner, identified by its case id.
#[derive(Debug, Clone)]
pub struct Observed {
    /// The case id supplied by the runner.
    pub case_id: String,
    /// What the target call produced.
    pub observation: Observation,
}

/// What a call produced: from the original (recorded) or the port (observed).
#[derive(Debug, Clone)]
pub struct Observation {
    /// Return value or error.
    pub result: Outcome,
    /// Arguments after the call; present iff the trace observes `args_after`.
    pub after_args: Option<Vec<Value>>,
    /// Observed channels by name (`stdout` holds a bytes value).
    pub channels: BTreeMap<String, Value>,
}

/// How a call ended.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// Returned a value.
    Ok(Value),
    /// Raised or returned an error.
    Error(ErrorInfo),
}

/// A neutral error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorInfo {
    /// `error` or `x-<name>`.
    pub kind: String,
    /// The message, if the source captured one; absent is not equal to empty.
    pub message: Option<String>,
    /// The language's own error name; ignored by comparison.
    pub native: Option<String>,
}

impl FromStr for Trace {
    type Err = DecodeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if !text.ends_with('\n') {
            return Err(error("$", "every trace line must be LF-terminated"));
        }
        let mut lines = text.split_terminator('\n');
        let header = read_line(
            lines.next().expect("the trace ends in LF"),
            1,
            Header::from_json,
        )?;
        let mut cases = Vec::new();
        let mut seen = HashSet::new();
        for (index, line) in lines.enumerate() {
            let case = read_line(line, index + 2, |json| {
                Case::from_json(json, &header.observes)
            })?;
            if !seen.insert(case.case_id()) {
                return Err(error(
                    "$",
                    format!("trace line {} repeats a case id", index + 2),
                ));
            }
            cases.push(case);
        }
        if cases.is_empty() {
            return Err(error("$", "a trace must contain at least one case"));
        }
        Ok(Self { header, cases })
    }
}

fn read_line<T>(
    line: &str,
    number: usize,
    decode: impl FnOnce(Json) -> Result<T, DecodeError>,
) -> Result<T, DecodeError> {
    json::parse_strict(line)
        .and_then(decode)
        .map_err(|err| error(&err.path, format!("trace line {number}: {}", err.reason)))
}

/// Only standard trace envelope objects can themselves contain extension members. In
/// particular, do not descend into ADR-015 values or interpret opaque extension payloads.
fn extension_members(value: Json) -> Map<String, Json> {
    let Json::Object(members) = value else {
        return Map::new();
    };
    members
        .into_iter()
        .filter_map(|(name, value)| {
            if is_extension(&name) {
                Some((name, value))
            } else if matches!(
                name.as_str(),
                "source" | "compare" | "result" | "error" | "after" | "channels"
            ) {
                let nested = extension_members(value);
                (!nested.is_empty()).then_some((name, Json::Object(nested)))
            } else {
                None
            }
        })
        .collect()
}

fn read_extensions(value: Json) -> Result<BTreeMap<String, String>, DecodeError> {
    extension_members(value)
        .into_iter()
        .map(|(name, value)| {
            let canonical = json::canonical_json(&value)
                .map_err(|reason| error(&format!("$.{name}"), reason))?;
            Ok((name, canonical))
        })
        .collect()
}

fn merge_extension(target: &mut Json, name: String, value: Json) {
    if is_extension(&name) {
        target[name] = value;
    } else if let Some(parent) = target.get_mut(&name)
        && let Json::Object(members) = value
    {
        for (name, value) in members {
            merge_extension(parent, name, value);
        }
    }
}

fn canonical_line(mut line: Json, extensions: &BTreeMap<String, String>) -> String {
    for (name, text) in extensions {
        let value = json::parse(text).expect("trace extensions contain canonical JSON");
        merge_extension(&mut line, name.clone(), value);
    }
    json::canonical_json(&line).expect("trace line is canonicalizable")
}

impl Trace {
    /// Canonical JSONL, with a final LF and cases in recorded order.
    pub fn to_canonical(&self) -> String {
        let mut out = canonical_line(self.header.to_json(), &self.header.extensions);
        out.push('\n');
        for case in &self.cases {
            let start = out.len();
            case.observation.write_canonical(&mut out, Some(&case.args));
            if !case.extensions.is_empty() {
                let line = json::parse(&out[start..]).expect("a case always writes valid JSON");
                out.truncate(start);
                out.push_str(&canonical_line(line, &case.extensions));
            }
            out.push('\n');
        }
        out
    }

    /// Digest of the canonical trace, including every LF.
    pub fn trace_hash(&self) -> String {
        json::digest(self.to_canonical())
    }
}

impl Header {
    fn from_json(json: Json) -> Result<Self, DecodeError> {
        fields(
            object(&json)?,
            &["schema", "unit", "source", "compare", "observes"],
            true,
        )?;
        if json["schema"].as_str() != Some(SCHEMA) {
            return Err(error("$.schema", "not an ADR-016 trace header"));
        }
        let source = object(&json["source"])?;
        fields(source, &["lang", "revision"], true)?;
        fields(object(&json["compare"])?, &["key_order", "messages"], true)?;
        let setting = |name| {
            json["compare"][name]
                .as_bool()
                .ok_or_else(|| error("$.compare", format!("{name} must be a boolean")))
        };
        let mut seen = HashSet::new();
        let mut observes = Vec::new();
        for entry in array(&json["observes"])? {
            let name = string_value(entry, "observation name")?;
            if !is_observation_name(name) {
                return Err(error("$.observes", format!("unknown observation {name:?}")));
            }
            if !seen.insert(name) {
                return Err(error(
                    "$.observes",
                    format!("duplicate observation {name:?}"),
                ));
            }
            observes.push(name.to_owned());
        }
        Ok(Self {
            unit: string_value(&json["unit"], "unit")?.to_owned(),
            lang: string(source, "lang")?.to_owned(),
            revision: string(source, "revision")?.to_owned(),
            compare: CompareSettings {
                key_order: setting("key_order")?,
                messages: setting("messages")?,
            },
            observes,
            extensions: read_extensions(json)?,
        })
    }

    fn to_json(&self) -> Json {
        json!({
            "schema": SCHEMA,
            "unit": self.unit,
            "source": {"lang": self.lang, "revision": self.revision},
            "compare": {"key_order": self.compare.key_order, "messages": self.compare.messages},
            "observes": self.observes,
        })
    }
}

fn read_args(json: &Json) -> Result<Vec<Value>, DecodeError> {
    array(json)?.iter().map(Value::from_json).collect()
}

fn write_args(out: &mut String, args: &[Value]) {
    out.push_str(r#""args":["#);
    for (index, arg) in args.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        arg.write_canonical(out, true);
    }
    out.push(']');
}

impl Case {
    fn from_json(json: Json, observes: &[String]) -> Result<Self, DecodeError> {
        fields(
            object(&json)?,
            &["args", "result", "after", "channels"],
            true,
        )?;
        let args = read_args(&json["args"])?;
        let observation = Observation::from_members(&json, observes)?;
        if let Some(after) = &observation.after_args
            && after.len() != args.len()
        {
            return Err(error(
                "$.after.args",
                "expected as many arguments as before the call",
            ));
        }
        let extensions = read_extensions(json)?;
        Ok(Self {
            args,
            observation,
            extensions,
        })
    }

    /// Digest of the canonical object containing only the positional arguments.
    pub fn case_id(&self) -> String {
        let mut out = String::from("{");
        write_args(&mut out, &self.args);
        out.push('}');
        json::digest(out)
    }
}

impl Observation {
    /// Decodes the result and all fields required by the observed capabilities.
    pub fn from_json(json: &Json, observes: &[String]) -> Result<Self, DecodeError> {
        fields(object(json)?, &["result", "after", "channels"], true)?;
        Self::from_members(json, observes)
    }

    fn from_members(json: &Json, observes: &[String]) -> Result<Self, DecodeError> {
        let has = |name: &str| observes.iter().any(|item| item == name);
        let optional = |field: &str, observed: &str| match (json.get(field), has(observed)) {
            (value @ Some(_), true) => Ok(value),
            (None, false) => Ok(None),
            (None, true) => Err(error(
                "$",
                format!("missing {field} for observed {observed}"),
            )),
            (Some(_), false) => Err(error(
                "$",
                format!("unexpected {field}; {observed} is not observed"),
            )),
        };
        let after_args = optional("after", "args_after")?
            .map(|after| {
                fields(object(after)?, &["args"], true)?;
                read_args(&after["args"])
            })
            .transpose()?;
        let mut channels = BTreeMap::new();
        if let Some(channel) = optional("channels", "stdout")? {
            fields(object(channel)?, &["stdout"], true)?;
            let value = Value::from_json(&channel["stdout"])?;
            if !matches!(value.data, Data::Bytes(_)) {
                return Err(error("$.channels.stdout", "stdout must be bytes"));
            }
            channels.insert("stdout".to_owned(), value);
        }
        Ok(Self {
            result: Outcome::from_json(&json["result"])?,
            after_args,
            channels,
        })
    }

    /// Encodes this observation as an object, without input arguments.
    pub fn to_json(&self) -> Json {
        let mut out = String::new();
        self.write_canonical(&mut out, None);
        json::parse(&out).expect("an observation always writes valid JSON")
    }

    /// Digest of the canonical observation, without input arguments or LF.
    pub fn digest(&self) -> String {
        let mut out = String::new();
        self.write_canonical(&mut out, None);
        json::digest(out)
    }

    fn write_canonical(&self, out: &mut String, args: Option<&[Value]>) {
        out.push('{');
        if let Some(after) = &self.after_args {
            out.push_str(r#""after":{"#);
            write_args(out, after);
            out.push_str("},");
        }
        if let Some(args) = args {
            write_args(out, args);
            out.push(',');
        }
        if !self.channels.is_empty() {
            out.push_str(r#""channels":{"#);
            let mut channels: Vec<_> = self.channels.iter().collect();
            channels.sort_unstable_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            for (i, (name, value)) in channels.into_iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                crate::value::write_string(out, name);
                out.push(':');
                value.write_canonical(out, true);
            }
            out.push_str("},");
        }
        out.push_str(r#""result":{"#);
        match &self.result {
            Outcome::Ok(value) => {
                out.push_str(r#""ok":"#);
                value.write_canonical(out, true);
            }
            Outcome::Error(info) => {
                out.push_str(r#""error":{"kind":"#);
                crate::value::write_string(out, &info.kind);
                if let Some(message) = &info.message {
                    out.push_str(r#","message":"#);
                    crate::value::write_string(out, message);
                }
                if let Some(native) = &info.native {
                    out.push_str(r#","native":"#);
                    crate::value::write_string(out, native);
                }
                out.push('}');
            }
        }
        out.push_str("}}");
    }
}

impl Outcome {
    fn from_json(json: &Json) -> Result<Self, DecodeError> {
        fields(object(json)?, &["ok", "error"], true)?;
        match (json.get("ok"), json.get("error")) {
            (Some(value), None) => Value::from_json(value).map(Self::Ok),
            (None, Some(info)) => ErrorInfo::from_json(object(info)?).map(Self::Error),
            _ => Err(error("$.result", "expected exactly one of ok or error")),
        }
    }
}

impl ErrorInfo {
    fn from_json(info: &Map<String, Json>) -> Result<Self, DecodeError> {
        fields(info, &["kind", "message", "native"], true)?;
        let kind = string(info, "kind")?;
        if kind != "error" && !is_extension(kind) {
            return Err(error("$.result.error.kind", "expected error or an x- kind"));
        }
        let optional = |name| {
            info.get(name)
                .map(|value| string_value(value, name).map(str::to_owned))
                .transpose()
        };
        Ok(Self {
            kind: kind.to_owned(),
            message: optional("message")?,
            native: optional("native")?,
        })
    }
}
