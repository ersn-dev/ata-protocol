//! Agent-context contributions returned by `plan` (ADR-018 "Agent context").
//!
//! The command returns optional `items` (without `id` or `source`, local categories),
//! `text` (strings) and `data` (an object in the tool's namespace). The host stamps the
//! source `tool:<name>`, deterministic ids, namespaced categories and data. A contribution
//! is a suggestion, not evidence or an approval.

use ata_types::json::serde_json::{Value as Json, json};

use crate::wire;

/// The host allows at most 1 MiB of stdout per contribution command, including its JSON envelope.
pub(crate) const MAX_REPLY_BYTES: u64 = 1024 * 1024;

const SEVERITIES: [&str; 3] = ["error", "warning", "info"];

pub(crate) fn stamp(tool: &str, operation: &str, payload: &Json) -> Result<Json, String> {
    let fields = wire::fields(payload, &[], &["items", "text", "data"], false)?;
    let source = format!("tool:{tool}");
    let mut items = Vec::new();
    for (index, item) in fields
        .get("items")
        .map_or(Ok(&[][..]), |items| wire::list(items, "items"))?
        .iter()
        .enumerate()
    {
        let members = wire::fields(
            item,
            &["severity", "category", "message"],
            &["location"],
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
        let mut stamped = item.clone();
        stamped["id"] = json!(format!("{source}/{operation}/{index}"));
        stamped["source"] = json!(source);
        stamped["category"] = json!(format!("{source}/{category}"));
        items.push(stamped);
    }
    let text = fields
        .get("text")
        .map_or(Ok(&[][..]), |text| wire::list(text, "text"))?
        .iter()
        .map(|body| {
            body.as_str()
                .map(|body| json!({"source": source, "body": body}))
                .ok_or_else(|| format!("{operation} text entries must be strings"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut data = json!({});
    if let Some(value) = fields.get("data") {
        if !value.is_object() {
            return Err(format!("{operation} data must be an object"));
        }
        data[&source] = value.clone();
    }
    Ok(json!({"items": items, "text": text, "data": data}))
}
