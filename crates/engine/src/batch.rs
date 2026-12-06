//! The batch exchange: one `execute` request for the whole selection, and the validation
//! of an `{observations, failures}` reply. Transport-independent, so the same checks apply
//! to a batch driver's `execute` result and to an engine command's reply.

use std::collections::BTreeSet;

use ata_types::{
    json::{
        serde_json::{Value as Json, json},
        validate_plain,
    },
    scenario::{ExecutionReply, Failure, PointObservation, SCHEMA, Scenario},
};

use crate::wire;

/// The Python function driver's draft schema id, accepted as an alias of [`SCHEMA`].
/// Temporary adapter: removed once that driver emits `scenario:0`.
pub(crate) const DRAFT_SCHEMA: &str = "urn:ata-protocol:schema:scenario:draft-0";

/// Build the `execute` params for `scenarios` and let `execute` deliver them, decoding the
/// reply with [`decode`]. Inputs only: scenario ids and bodies.
pub(crate) fn run<E>(scenarios: &[Scenario], execute: E) -> Result<ExecutionReply, String>
where
    E: FnOnce(
        Json,
        &mut dyn FnMut(Json) -> Result<ExecutionReply, String>,
    ) -> Result<ExecutionReply, String>,
{
    let assigned: BTreeSet<&str> = scenarios.iter().map(|s| s.scenario_id.as_str()).collect();
    if assigned.len() != scenarios.len() {
        return Err("a selection cannot repeat a scenario".into());
    }
    let mut params = json!({});
    params["scenarios"] = Json::Array(scenarios.iter().map(Scenario::to_json).collect());
    execute(params, &mut |reply| decode(reply, &assigned))
}

/// Validate an `{observations, failures}` reply against the assigned scenario ids.
/// Point-set completeness is the kernel's check; this enforces the record shapes and the
/// failure rules of ADR-018.
pub(crate) fn decode(mut reply: Json, assigned: &BTreeSet<&str>) -> Result<ExecutionReply, String> {
    let fields = wire::fields(&reply, &["observations", "failures"], &[], true)?;
    wire::validate_extensions(fields)?;
    let mut decoded = ExecutionReply::default();
    let Json::Array(failures) = reply["failures"].take() else {
        return Err("failures must be an array".into());
    };
    let mut failed = BTreeSet::new();
    for record in failures {
        validate_plain(&record)?;
        let fields = wire::fields(&record, &["scenario_id", "reason"], &[], true)?;
        let id = wire::text(&fields["scenario_id"], "scenario_id")?;
        if !assigned.contains(id) || !failed.insert(id.to_owned()) {
            return Err(format!(
                "failure for an unassigned or repeated scenario {id}"
            ));
        }
        decoded.failures.push(Failure {
            scenario_id: id.to_owned(),
            reason: wire::text(&fields["reason"], "failure reason")?.to_owned(),
        });
    }
    let Json::Array(records) = reply["observations"].take() else {
        return Err("observations must be an array".into());
    };
    for record in records {
        let record = point_record(record)?;
        if failed.contains(&record.scenario_id) {
            return Err(format!(
                "scenario {} has both observations and a failure",
                record.scenario_id
            ));
        }
        decoded.observations.push(record);
    }
    Ok(decoded)
}

/// Decode one stand-alone point observation record.
pub(crate) fn point_record(record: Json) -> Result<PointObservation, String> {
    let schema = if record["schema"] == DRAFT_SCHEMA {
        DRAFT_SCHEMA
    } else {
        SCHEMA
    };
    PointObservation::from_json_with_schema(&record, schema)
        .map_err(|err| format!("observation record: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ata_types::json::canonical_json;

    #[test]
    fn draft_record_retains_its_received_schema() {
        let wire = json!({
            "schema": DRAFT_SCHEMA,
            "scenario_id": format!("sha256:{}", "0".repeat(64)),
            "point": "seen",
            "observation": {"result": {"ok": 1}}
        });
        let expected = canonical_json(&wire).unwrap();
        let mut record = point_record(wire).unwrap();
        assert_eq!(record.take_received_canonical().unwrap(), expected);
    }
}
