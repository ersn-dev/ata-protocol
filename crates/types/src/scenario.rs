//! Scenarios, observation points and point observations (ADR-016).
//!
//! The kernel uses a scenario only through its identity and [`Scenario::points`]: point names
//! and their declared components. The step list is validated here as part of the record shape
//! but carries no meaning for verification; the runner and drivers interpret it.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value as Json, json};

use crate::canonical::{Shape, canonical_document};
use crate::json::{self, array, is_digest, object, string, string_value};
use crate::sides::is_extension_member;
use crate::value::{DecodeError, Value, error, safe_uint};

/// Schema id of scenario, pool entry and point observation records.
pub const SCHEMA: &str = "urn:ata-protocol:schema:scenario:0";

const BODY: Shape = Shape::Object(
    &[(
        "steps",
        Shape::Array(&Shape::Object(&[("input", Shape::Value)], &Shape::Plain)),
    )],
    &Shape::Plain,
);
const RESULT: Shape = Shape::Object(&[("ok", Shape::Value)], &Shape::Plain);
pub(crate) const OBSERVATION: Shape = Shape::Object(&[("result", RESULT)], &Shape::Value);
const RECORD: Shape = Shape::Object(&[("observation", OBSERVATION)], &Shape::Plain);

/// Whether `name` matches the shared whole-string name pattern `[a-z0-9][a-z0-9._-]*`.
pub fn is_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let initial = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    bytes.next().is_some_and(initial) && bytes.all(|b| initial(b) || b"._-".contains(&b))
}

/// Validate declared members and allow only well-named `x-` extensions when enabled.
pub(crate) fn fields(
    object: &Map<String, Json>,
    allowed: &[&str],
    extensions: bool,
) -> Result<(), DecodeError> {
    for name in object.keys() {
        let extension = extensions && is_extension_member(name);
        if !(allowed.contains(&name.as_str()) || extension) {
            return Err(error("$", format!("unexpected member {name:?}")));
        }
    }
    Ok(())
}

/// Whether `name` is a standard component or an `x-` extension component.
pub fn is_component_name(name: &str) -> bool {
    matches!(
        name,
        "result" | "args_after" | "stdout" | "stderr" | "exit_code" | "files"
    ) || is_extension_member(name)
}

/// Identity of a scenario producer (fuzzer, recorder, or tool).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProducerIdentity {
    /// Producer name matching the shared name pattern.
    pub name: String,
    /// Non-empty producer version string.
    pub version: String,
    /// Content digest (`sha256:`) of the producer artifact.
    pub digest: String,
}

/// One provenance entry on a scenario (ADR-016).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceRecord {
    /// The producer that generated or transformed this scenario.
    pub producer: ProducerIdentity,
    /// Optional nonnegative safe integer seed used by the producer.
    pub seed: Option<u64>,
}

/// One content-addressed scenario: its id and the body the id hashes.
#[derive(Debug, Clone)]
pub struct Scenario {
    /// `sha256:` digest of the canonical body.
    pub scenario_id: String,
    /// The validated body with canonical ADR-015 values and plain numbers.
    pub body: Json,
    /// Optional provenance records preserved from scenario records or attached by producers.
    pub provenance: Option<Vec<ProvenanceRecord>>,
}

/// A declared observation point as the kernel sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointDecl {
    /// Point name, unique within the scenario.
    pub name: String,
    /// Declared component names, in declaration order.
    pub components: Vec<String>,
}

impl Scenario {
    /// Read a scenario or pool entry record: `scenario_id`, `body`, optional `schema`
    /// (which must be this format's) and `provenance`, and `x-` metadata.
    pub fn from_json(record: &Json) -> Result<Self, DecodeError> {
        let members = object(record)?;
        fields(
            members,
            &["schema", "scenario_id", "body", "provenance"],
            true,
        )?;
        if let Some(schema) = members.get("schema")
            && schema != SCHEMA
        {
            return Err(error("$.schema", "not an ADR-016 scenario record"));
        }
        let provenance = if let Some(provenance) = members.get("provenance") {
            let records = array(provenance)?;
            if records.is_empty() {
                return Err(error("$.provenance", "provenance must not be empty"));
            }
            let mut parsed = Vec::with_capacity(records.len());
            for (index, record) in records.iter().enumerate() {
                let entry = provenance_record(record)
                    .map_err(|reason| error(&format!("$.provenance[{index}]"), reason))?;
                parsed.push(entry);
            }
            Some(parsed)
        } else {
            None
        };
        let id = string(members, "scenario_id")?;
        for (name, value) in members {
            if name != "body" {
                json::validate_plain(value)
                    .map_err(|reason| error(&format!("$.{name}"), reason))?;
            }
        }
        let body = record
            .get("body")
            .ok_or_else(|| error("$", "missing body"))?;
        let mut scenario = Self::read_body(body)?;
        if scenario.scenario_id != id {
            return Err(error(
                "$.scenario_id",
                format!("{id} does not match body digest {}", scenario.scenario_id),
            ));
        }
        scenario.provenance = provenance;
        Ok(scenario)
    }

    /// Validate a body and compute its id.
    pub fn from_body(body: Json) -> Result<Self, DecodeError> {
        Self::read_body(&body)
    }

    fn read_body(body: &Json) -> Result<Self, DecodeError> {
        validate_body(body)
            .map_err(|err| error(&format!("$.body{}", &err.path[1..]), err.reason))?;
        let canonical = canonical_document(body, &BODY).map_err(|reason| {
            // Locate a bad input only on failure; successful inputs need just one value decode.
            body["steps"]
                .as_array()
                .expect("validated steps")
                .iter()
                .enumerate()
                .find_map(|(index, step)| {
                    let err = Value::from_json(step.get("input")?).err()?;
                    Some(error(
                        &format!("$.body.steps[{index}].input{}", &err.path[1..]),
                        err.reason,
                    ))
                })
                .unwrap_or_else(|| error("$.body", reason))
        })?;
        Ok(Self {
            scenario_id: json::digest(&canonical),
            body: json::parse(&canonical)?,
            provenance: None,
        })
    }

    /// The record without schema: `{scenario_id, body}`, plus `provenance` when present.
    pub fn to_json(&self) -> Json {
        match &self.provenance {
            None => json!({"scenario_id": self.scenario_id, "body": self.body}),
            Some(records) => {
                let provenance: Vec<Json> = records
                    .iter()
                    .map(|record| {
                        json!({
                            "producer": {
                                "name": record.producer.name,
                                "version": record.producer.version,
                                "digest": record.producer.digest,
                            },
                            "seed": record.seed,
                        })
                    })
                    .collect();
                json!({
                    "scenario_id": self.scenario_id,
                    "body": self.body,
                    "provenance": provenance,
                })
            }
        }
    }

    /// Declared points in name order with their components.
    pub fn points(&self) -> Vec<PointDecl> {
        self.body["points"]
            .as_object()
            .expect("validated points")
            .iter()
            .map(|(name, decl)| PointDecl {
                name: name.clone(),
                components: decl["components"]
                    .as_array()
                    .expect("validated components")
                    .iter()
                    .map(|c| c.as_str().expect("validated component").to_owned())
                    .collect(),
            })
            .collect()
    }
}

/// `{producer: {name, version, digest}, seed}` with `x-` metadata (ADR-016).
fn provenance_record(record: &Json) -> Result<ProvenanceRecord, String> {
    let members = record
        .as_object()
        .ok_or("a provenance record must be an object")?;
    fields(members, &["producer", "seed"], true).map_err(|err| err.reason)?;
    let producer = members
        .get("producer")
        .and_then(Json::as_object)
        .ok_or("producer must be an object")?;
    fields(producer, &["name", "version", "digest"], true).map_err(|err| err.reason)?;
    let (Some(name), Some(version), Some(digest)) = (
        producer
            .get("name")
            .and_then(Json::as_str)
            .filter(|v| is_name(v)),
        producer
            .get("version")
            .and_then(Json::as_str)
            .filter(|v| !v.is_empty()),
        producer
            .get("digest")
            .and_then(Json::as_str)
            .filter(|d| is_digest(d)),
    ) else {
        return Err("producer needs a name, a nonempty version and a sha256 digest".into());
    };
    let seed = match members.get("seed") {
        Some(Json::Null) => None,
        Some(seed) => {
            Some(safe_uint(seed).ok_or("seed must be null or a nonnegative safe integer")?)
        }
        None => return Err("seed must be null or a nonnegative safe integer".into()),
    };
    Ok(ProvenanceRecord {
        producer: ProducerIdentity {
            name: name.to_owned(),
            version: version.to_owned(),
            digest: digest.to_owned(),
        },
        seed,
    })
}

fn validate_body(body: &Json) -> Result<(), DecodeError> {
    let members = object(body)?;
    fields(members, &["steps", "points"], true)?;
    let steps = array(
        members
            .get("steps")
            .ok_or_else(|| error("$", "missing steps"))?,
    )?;
    if steps.is_empty() {
        return Err(error("$.steps", "steps must not be empty"));
    }
    for (index, step) in steps.iter().enumerate() {
        let path = format!("$.steps[{index}]");
        let step_members = object(step).map_err(|err| error(&path, err.reason))?;
        fields(step_members, &["action", "input"], true).map_err(|err| error(&path, err.reason))?;
        let action = string(step_members, "action").map_err(|err| error(&path, err.reason))?;
        if !is_name(action) {
            return Err(error(&path, format!("invalid action name {action:?}")));
        }
    }
    let points = object(
        members
            .get("points")
            .ok_or_else(|| error("$", "missing points"))?,
    )?;
    if points.is_empty() {
        return Err(error("$.points", "points must not be empty"));
    }
    for (name, decl) in points {
        let path = format!("$.points.{name}");
        if !is_name(name) {
            return Err(error("$.points", format!("invalid point name {name:?}")));
        }
        let decl = object(decl).map_err(|err| error(&path, err.reason))?;
        fields(decl, &["after_step", "components"], true)
            .map_err(|err| error(&path, err.reason))?;
        let after = decl
            .get("after_step")
            .and_then(safe_uint)
            .ok_or_else(|| error(&path, "after_step must be a nonnegative safe integer"))?;
        if after >= steps.len() as u64 {
            return Err(error(&path, "after_step is out of range"));
        }
        let components = array(
            decl.get("components")
                .ok_or_else(|| error(&path, "missing components"))?,
        )
        .map_err(|err| error(&path, err.reason))?;
        let mut seen = BTreeSet::new();
        if components.is_empty() {
            return Err(error(&path, "components must not be empty"));
        }
        for component in components {
            let component =
                string_value(component, "component").map_err(|err| error(&path, err.reason))?;
            if !is_component_name(component) || !seen.insert(component) {
                return Err(error(
                    &path,
                    format!("invalid or repeated component {component:?}"),
                ));
            }
        }
    }
    Ok(())
}

/// How a step ended, as the standard `result` component.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// Returned a value.
    Ok(Value),
    /// Raised or returned an error.
    Error(ErrorInfo),
}

/// Validate and re-emit an observation JSON object in canonical ADR-016 form.
pub fn canonical_observation(value: &Json) -> Result<Json, String> {
    let text = canonical_document(value, &OBSERVATION)?;
    Ok(json::parse(&text).expect("canonical observation is valid JSON"))
}

/// A neutral error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorInfo {
    /// `error` or `x-<name>`.
    pub kind: String,
    /// The message, if captured; absent is not equal to empty.
    pub message: Option<String>,
    /// The language's own error name; ignored by comparison.
    pub native: Option<String>,
}

impl Outcome {
    pub(crate) fn from_json(json: &Json) -> Result<Self, DecodeError> {
        let members = object(json)?;
        fields(members, &["ok", "error"], true)?;
        for (name, value) in members {
            if name != "ok" {
                json::validate_plain(value)
                    .map_err(|reason| error(&format!("$.result.{name}"), reason))?;
            }
        }
        match (json.get("ok"), json.get("error")) {
            (Some(value), None) => Value::from_json(value).map(Self::Ok),
            (None, Some(info)) => ErrorInfo::from_json(object(info)?).map(Self::Error),
            _ => Err(error("$.result", "expected exactly one of ok or error")),
        }
    }

    /// The ADR-016 JSON form.
    pub fn to_json(&self) -> Json {
        match self {
            Self::Ok(value) => json!({"ok": value.to_json()}),
            Self::Error(info) => {
                let mut error = Map::new();
                error.insert("kind".into(), json!(info.kind));
                if let Some(message) = &info.message {
                    error.insert("message".into(), json!(message));
                }
                if let Some(native) = &info.native {
                    error.insert("native".into(), json!(native));
                }
                json!({"error": error})
            }
        }
    }
}

impl ErrorInfo {
    pub(crate) fn from_json(info: &Map<String, Json>) -> Result<Self, DecodeError> {
        fields(info, &["kind", "message", "native"], true)?;
        let kind = string(info, "kind")?;
        if kind != "error" && !is_extension_member(kind) {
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

/// The captured components at one point.
#[derive(Debug, Clone, Default)]
pub struct Observation {
    /// The `result` component, when captured.
    pub result: Option<Outcome>,
    /// Every other component by name.
    pub values: BTreeMap<String, Value>,
}

/// A reference to one component of an observation (internal).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Component<'a> {
    /// The `result` component.
    Result(&'a Outcome),
    /// Any other component.
    Value(&'a Value),
}

impl Observation {
    /// Read an observation map. Every member is a component.
    pub fn from_json(json: &Json) -> Result<Self, DecodeError> {
        let mut observation = Self::default();
        for (name, value) in object(json)? {
            if !is_component_name(name) {
                return Err(error("$", format!("invalid component name {name:?}")));
            }
            if name == "result" {
                observation.result = Some(Outcome::from_json(value)?);
            } else {
                let value = Value::from_json(value)
                    .map_err(|err| error(&format!("$.{name}"), err.reason))?;
                observation.values.insert(name.clone(), value);
            }
        }
        Ok(observation)
    }

    /// Component names present, `result` first.
    pub fn names(&self) -> Vec<String> {
        self.result
            .as_ref()
            .map(|_| "result".to_owned())
            .into_iter()
            .chain(self.values.keys().cloned())
            .collect()
    }

    /// One component by name.
    pub(crate) fn get(&self, name: &str) -> Option<Component<'_>> {
        if name == "result" {
            self.result.as_ref().map(Component::Result)
        } else {
            self.values.get(name).map(Component::Value)
        }
    }

    /// Whether exactly these components are present.
    pub fn has_exactly(&self, components: &[String]) -> bool {
        let count = usize::from(self.result.is_some()) + self.values.len();
        count == components.len()
            && components.iter().all(|c| {
                if c == "result" {
                    self.result.is_some()
                } else {
                    self.values.contains_key(c)
                }
            })
    }

    /// The ADR-016 JSON form.
    pub fn to_json(&self) -> Json {
        let mut map = Map::new();
        if let Some(result) = &self.result {
            map.insert("result".into(), result.to_json());
        }
        for (name, value) in &self.values {
            map.insert(name.clone(), value.to_json());
        }
        Json::Object(map)
    }
}

/// An observation keyed by `(scenario_id, point)`.
#[derive(Debug, Clone)]
pub struct PointObservation {
    /// The scenario.
    pub scenario_id: String,
    /// The declared point name.
    pub point: String,
    /// The captured components.
    pub observation: Observation,
    received: Option<String>,
}

impl PointObservation {
    /// Construct a point record produced locally rather than received on the wire.
    pub fn new(scenario_id: String, point: String, observation: Observation) -> Self {
        Self {
            scenario_id,
            point,
            observation,
            received: None,
        }
    }

    /// Read a record. `schema` is required in stand-alone records and omitted when embedded.
    pub fn from_json(json: &Json, standalone: bool) -> Result<Self, DecodeError> {
        Self::decode(json, standalone.then_some(SCHEMA))
    }

    /// Read a stand-alone record using a host-approved schema alias, keeping the
    /// received schema in the canonical evidence instead of rewriting the envelope.
    pub fn from_json_with_schema(json: &Json, schema: &str) -> Result<Self, DecodeError> {
        Self::decode(json, Some(schema))
    }

    fn decode(json: &Json, schema: Option<&str>) -> Result<Self, DecodeError> {
        let members = object(json)?;
        let allowed: &[&str] = if schema.is_some() {
            &["schema", "scenario_id", "point", "observation"]
        } else {
            &["scenario_id", "point", "observation"]
        };
        fields(members, allowed, true)?;
        if let Some(schema) = schema
            && members.get("schema").and_then(Json::as_str) != Some(schema)
        {
            return Err(error("$.schema", "not an ADR-016 point observation"));
        }
        let mut record = Self::project(members)?;
        record.received =
            Some(canonical_document(json, &RECORD).map_err(|reason| error("$", reason))?);
        Ok(record)
    }

    fn project(members: &Map<String, Json>) -> Result<Self, DecodeError> {
        let scenario_id = string(members, "scenario_id")?;
        if !is_digest(scenario_id) {
            return Err(error("$.scenario_id", "invalid scenario id"));
        }
        let point = string(members, "point")?;
        if !is_name(point) {
            return Err(error("$.point", "invalid point name"));
        }
        let observation = Observation::from_json(
            members
                .get("observation")
                .ok_or_else(|| error("$", "missing observation"))?,
        )
        .map_err(|err| error(&format!("$.observation{}", &err.path[1..]), err.reason))?;
        Ok(Self::new(
            scenario_id.to_owned(),
            point.to_owned(),
            observation,
        ))
    }

    /// Consume the canonical wire record and restore the projection from that exact record
    /// before comparison. Locally constructed records use the embedded ADR-016 form.
    pub fn take_received_canonical(&mut self) -> Result<String, DecodeError> {
        if let Some(received) = self.received.take() {
            let json = json::parse_strict(&received)?;
            *self = Self::project(object(&json)?)?;
            Ok(received)
        } else {
            canonical_document(&self.to_json(false), &RECORD).map_err(|reason| error("$", reason))
        }
    }

    /// Baselines embed observations rather than storing the replay transport envelope.
    /// The observation record without `schema`: `{scenario_id, point, observation}`.
    pub fn embedded_json(&self) -> Json {
        match &self.received {
            Some(text) => {
                let mut json = json::parse(text).expect("validated observation record");
                json.as_object_mut()
                    .expect("observation record is an object")
                    .retain(|name, _| {
                        matches!(name.as_str(), "scenario_id" | "point" | "observation")
                    });
                json
            }
            None => self.to_json(false),
        }
    }

    /// Restore plain values using the schema recorded on receipt, if present.
    pub fn restore_received(&mut self) -> Result<(), DecodeError> {
        if let Some(text) = self.received.take() {
            *self = Self::project(object(&json::parse(&text)?)?)?;
            self.received = Some(text);
        }
        Ok(())
    }

    /// The record; `standalone` adds `schema`.
    pub fn to_json(&self, standalone: bool) -> Json {
        let mut record = json!({
            "scenario_id": self.scenario_id,
            "point": self.point,
            "observation": self.observation.to_json(),
        });
        if standalone {
            record["schema"] = json!(SCHEMA);
        }
        record
    }
}

/// A scenario-level execution failure reported by a runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The scenario that could not complete.
    pub scenario_id: String,
    /// Diagnostic reason; never an observation.
    pub reason: String,
}

/// A runner reply for one side and selection: not a completeness claim or verdict.
#[derive(Debug, Clone, Default)]
pub struct ExecutionReply {
    /// Point observations in receipt order.
    pub observations: Vec<PointObservation>,
    /// Scenario failures in receipt order.
    pub failures: Vec<Failure>,
}
