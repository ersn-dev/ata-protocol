//! Tool contributions to `plan` and `context` (ADR-018).
//!
//! The command returns optional `items` (without `id` or `source`, local categories),
//! `text` (strings) and `data` (an object in the tool's namespace). The host stamps the
//! source `tool:<name>`, deterministic ids, namespaced categories and data. A contribution
//! is a suggestion, not evidence or an approval.

use ata_types::{
    contract::{Category, Path as PointPath},
    json::{
        canonical_json,
        serde_json::{Map, Value as Json, json},
    },
    scenario::is_name,
};

use crate::wire;

/// Raw stdout bound, including the wire envelope and any JSON whitespace/escaping.
pub(crate) const MAX_REPLY_BYTES: u64 = 1024 * 1024;
pub(crate) const MAX_CONTEXT_BYTES: usize = 64 * 1024;

const SEVERITIES: [&str; 3] = ["error", "warning", "info"];

pub(crate) fn check_context_size(payload: &Json) -> Result<(), String> {
    if canonical_json(payload)?.len() > MAX_CONTEXT_BYTES {
        return Err(format!(
            "canonical contribution exceeds {MAX_CONTEXT_BYTES} bytes"
        ));
    }
    Ok(())
}

pub(crate) fn validate_context(payload: &Json) -> Result<(), String> {
    validate("context", payload)
}

fn validate(operation: &str, payload: &Json) -> Result<(), String> {
    let fields = wire::fields(payload, &[], &["items", "text", "data"], false)?;
    if let Some(items) = fields.get("items") {
        for (index, item) in wire::list(items, "items")?.iter().enumerate() {
            let members = wire::fields(
                item,
                &["severity", "category", "message"],
                &["contract", "location", "evidence"],
                true,
            )?;
            let severity = wire::text(&members["severity"], "item severity")?;
            let category = wire::text(&members["category"], "item category")?;
            if !SEVERITIES.contains(&severity) || !wire::name(category) {
                return Err(format!(
                    "{operation} item {index}: invalid severity or category"
                ));
            }
            wire::text(&members["message"], "item message")?;
            if let Some(location) = members.get("location") {
                validate_location(location)?;
            }
            if let Some(contract) = members.get("contract") {
                validate_contract(contract)?;
            }
            if let Some(evidence) = members.get("evidence") {
                validate_evidence(evidence)?;
            }
        }
    }
    if let Some(text) = fields.get("text")
        && !wire::list(text, "text")?.iter().all(Json::is_string)
    {
        return Err(format!("{operation} text entries must be strings"));
    }
    if fields.get("data").is_some_and(|data| !data.is_object()) {
        return Err(format!("{operation} data must be an object"));
    }
    Ok(())
}

fn validate_location(location: &Json) -> Result<(), String> {
    let fields = wire::fields(
        location,
        &[],
        &["scenario", "observation", "path", "file", "line"],
        true,
    )?;
    if let Some(scenario) = fields.get("scenario") {
        wire::text(scenario, "location scenario")?;
    }
    let observation = fields
        .get("observation")
        .map(|observation| wire::text(observation, "location observation"))
        .transpose()?;
    if let Some(observation) = observation {
        if !is_name(observation) {
            return Err("invalid location observation name".into());
        }
        if !fields.contains_key("scenario") {
            return Err("location observation requires a scenario".into());
        }
    }
    if let Some(path) = fields.get("path") {
        let path = PointPath::parse(wire::text(path, "location path")?)?;
        if observation != Some(path.point.as_str()) {
            return Err("location path must match its observation".into());
        }
    }
    if let Some(file) = fields.get("file") {
        wire::reply_path(wire::text(file, "location file")?)?;
    }
    if let Some(line) = fields.get("line")
        && !line.as_u64().is_some_and(|line| line > 0)
    {
        return Err("location line must be a positive integer".into());
    }
    Ok(())
}

fn validate_contract(contract: &Json) -> Result<(), String> {
    let fields = wire::fields(contract, &["category", "result"], &[], false)?;
    let category = wire::text(&fields["category"], "contract category")?;
    let result = wire::text(&fields["result"], "contract result")?;
    if ![
        Category::Preserve,
        Category::MustChange,
        Category::OutOfScope,
        Category::MayDiffer,
        Category::NewRequirement,
    ]
    .iter()
    .any(|known| known.as_str() == category)
    {
        return Err("invalid contract category".into());
    }
    if !matches!(
        result,
        "match" | "differs-as-allowed" | "meets-new-expectation" | "meets-requirement" | "fails"
    ) {
        return Err("invalid contract result".into());
    }
    Ok(())
}

fn validate_evidence(evidence: &Json) -> Result<(), String> {
    for entry in wire::list(evidence, "evidence")? {
        let fields = wire::fields(entry, &["role", "value"], &[], false)?;
        let role = wire::text(&fields["role"], "evidence role")?;
        if !matches!(role, "baseline" | "expectation" | "port") {
            return Err("invalid evidence role".into());
        }
        let value = wire::text(&fields["value"], "evidence value")?;
        let parsed =
            wire::parse(value.as_bytes()).map_err(|err| format!("evidence value: {err}"))?;
        if canonical_json(&parsed)? != value {
            return Err("evidence value must be canonical JSON text".into());
        }
    }
    Ok(())
}

pub(crate) fn stamp(tool: &str, operation: &str, mut payload: Json) -> Result<Json, String> {
    validate(operation, &payload)?;
    let fields = payload.as_object_mut().expect("validated contribution");
    let array = |value| match value {
        Some(Json::Array(items)) => items,
        None => Vec::new(),
        _ => unreachable!("validated array"),
    };
    let source = format!("tool:{tool}");
    let mut items = array(fields.remove("items"));
    if operation == "context" {
        items.sort_by_key(|item| {
            SEVERITIES
                .iter()
                .position(|severity| item["severity"] == *severity)
        });
    }
    for (index, item) in items.iter_mut().enumerate() {
        item["id"] = json!(format!("{source}/{operation}/{index}"));
        item["source"] = json!(source);
        item["category"] = json!(format!(
            "{source}/{}",
            item["category"].as_str().expect("validated category")
        ));
    }
    let text = array(fields.remove("text"))
        .into_iter()
        .map(|body| {
            Json::Object(Map::from_iter([
                ("source".into(), json!(source)),
                ("body".into(), body),
            ]))
        })
        .collect::<Vec<_>>();
    let mut data = Map::new();
    if let Some(value) = fields.remove("data") {
        data.insert(source, value);
    }
    Ok(Json::Object(Map::from_iter([
        ("items".into(), Json::Array(items)),
        ("text".into(), Json::Array(text)),
        ("data".into(), Json::Object(data)),
    ])))
}
