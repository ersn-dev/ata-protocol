//! Replay-record and gate-report canonicalization: record texts, hidden-id filtering, and
//! strict validation of persisted observation records.

use std::collections::BTreeSet;

use ata_types::json::{canonical_json, parse_strict, serde_json::Value as Json, validate_plain};
use ata_types::scenario::{ExecutionReply, PointObservation, canonical_observation};

fn canonicalize_observation(value: &mut Json) -> Result<(), String> {
    *value = canonical_observation(value)?;
    Ok(())
}

fn canonicalize_report_arms(arms: &mut Json) -> Result<(), String> {
    let arms = arms.as_array_mut().ok_or("expected an array")?;
    for arm in arms {
        let members = arm.as_object_mut().ok_or("expected an object")?;
        for (key, value) in members {
            if key == "points" {
                let points = value.as_array_mut().ok_or("expected an array")?;
                for point in points {
                    let point_members = point.as_object_mut().ok_or("expected an object")?;
                    for (pkey, pvalue) in point_members {
                        match pkey.as_str() {
                            "baseline" | "target" => canonicalize_observation(pvalue)?,
                            "outcomes" => {
                                let outcomes = pvalue.as_array_mut().ok_or("expected an array")?;
                                for outcome in outcomes {
                                    let outcome_members =
                                        outcome.as_object_mut().ok_or("expected an object")?;
                                    for (okey, ovalue) in outcome_members {
                                        if okey == "expectation" {
                                            canonicalize_observation(ovalue)?;
                                        } else {
                                            validate_plain(ovalue)?;
                                        }
                                    }
                                }
                            }
                            _ => validate_plain(pvalue)?,
                        }
                    }
                }
            } else {
                validate_plain(value)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn original_observations(report: &str) -> Result<Option<String>, String> {
    let mut report_json = parse_strict(report).map_err(|err| err.to_string())?;
    let members = report_json.as_object_mut().ok_or("expected an object")?;
    for (key, value) in members {
        if key == "arms" {
            canonicalize_report_arms(value)?;
        } else {
            validate_plain(value)?;
        }
    }
    let canonical = canonical_json(&report_json)?;
    if canonical != report {
        return Err("gate report is not canonical".into());
    }
    report_json
        .get("original_observations_digest")
        .map(|value| {
            value
                .as_str()
                .filter(|address| is_digest(address))
                .map(str::to_owned)
                .ok_or_else(|| "invalid original observations digest".to_owned())
        })
        .transpose()
}

pub(super) fn is_digest(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

pub(crate) fn record_text(
    reply: &mut ExecutionReply,
) -> Result<String, ata_types::json::DecodeError> {
    let mut text = String::from("[");
    for (index, record) in reply.observations.iter_mut().enumerate() {
        if index != 0 {
            text.push(',');
        }
        text.push_str(&record.take_received_canonical()?);
    }
    text.push(']');
    Ok(text)
}

pub(crate) fn record_texts(
    reply: &mut ExecutionReply,
    hidden_ids: &BTreeSet<String>,
) -> Result<(String, String), ata_types::json::DecodeError> {
    let mut full = String::from("[");
    let mut public = String::from("[");
    let mut first_public = true;
    for (index, record) in reply.observations.iter_mut().enumerate() {
        let is_hidden = hidden_ids.contains(&record.scenario_id);
        let canonical = record.take_received_canonical()?;
        if index != 0 {
            full.push(',');
        }
        full.push_str(&canonical);
        if !is_hidden {
            if !first_public {
                public.push(',');
            }
            first_public = false;
            public.push_str(&canonical);
        }
    }
    full.push(']');
    public.push(']');
    Ok((full, public))
}

pub(super) fn filter_replay_records(
    text: &str,
    hidden_ids: &BTreeSet<String>,
) -> Result<String, String> {
    let (_, filtered) = canonicalize_replay_records(text, Some(hidden_ids))?;
    Ok(filtered)
}

pub(crate) fn validate_replay_records(text: &str) -> Result<(), String> {
    let (canonical, _) = canonicalize_replay_records(text, None)?;
    if canonical != text {
        return Err("replay records are not canonical".into());
    }
    Ok(())
}

fn canonicalize_replay_records(
    text: &str,
    hidden_ids: Option<&BTreeSet<String>>,
) -> Result<(String, String), String> {
    let json = parse_strict(text).map_err(|err| err.to_string())?;
    let records = json.as_array().ok_or("replay records must be an array")?;
    let mut canonical = String::from("[");
    let mut filtered = String::from("[");
    let mut first_filtered = true;
    for (index, record) in records.iter().enumerate() {
        let decoded = match record.get("schema") {
            Some(_) => PointObservation::from_json(record, true),
            None => PointObservation::from_json(record, false),
        };
        let mut decoded = decoded.map_err(|err| err.to_string())?;
        let is_hidden = hidden_ids.is_some_and(|ids| ids.contains(&decoded.scenario_id));
        let entry = decoded
            .take_received_canonical()
            .map_err(|err| err.to_string())?;
        if index != 0 {
            canonical.push(',');
        }
        canonical.push_str(&entry);
        if hidden_ids.is_some() && !is_hidden {
            if !first_filtered {
                filtered.push(',');
            }
            first_filtered = false;
            filtered.push_str(&entry);
        }
    }
    canonical.push(']');
    filtered.push(']');
    Ok((canonical, filtered))
}

#[cfg(test)]
mod tests {
    use super::validate_replay_records;
    use ata_types::json::{canonical_json, serde_json::json};

    #[test]
    fn validate_replay_records_rejects_foreign_schema() {
        let sid = format!("sha256:{}", "0".repeat(64));
        let valid_with_schema = canonical_json(&json!([{
            "schema": ata_types::scenario::SCHEMA,
            "scenario_id": sid,
            "point": "after-call",
            "observation": {"result": {"ok": 1}}
        }]))
        .unwrap();
        validate_replay_records(&valid_with_schema).unwrap();

        let valid_without_schema = canonical_json(&json!([{
            "scenario_id": sid,
            "point": "after-call",
            "observation": {"result": {"ok": 1}}
        }]))
        .unwrap();
        validate_replay_records(&valid_without_schema).unwrap();

        let foreign = canonical_json(&json!([{
            "schema": "urn:ata-protocol:schema:scenario:foreign-0",
            "scenario_id": sid,
            "point": "after-call",
            "observation": {"result": {"ok": 1}}
        }]))
        .unwrap();
        let err = validate_replay_records(&foreign).unwrap_err();
        assert!(err.contains("schema"), "{err}");
    }
}
