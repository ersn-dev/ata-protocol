//! The batch exchange: one `execute` request per scenario over a long-lived driver session,
//! with per-scenario timeout isolation and validation of each `{observations, failures}` reply.

use std::collections::BTreeSet;

use ata_types::{
    json::{
        serde_json::{Value as Json, json},
        validate_plain,
    },
    scenario::{ExecutionReply, Failure, PointObservation, SCHEMA, Scenario},
};

use crate::{
    driver::{CallError, Client, MAX_CONSECUTIVE_TIMEOUTS},
    json,
};

/// Execute `scenarios` one per `execute` call over `client`, restarting the driver via `restart`
/// after a per-scenario timeout up to [`MAX_CONSECUTIVE_TIMEOUTS`] consecutive timeouts.
pub(crate) fn run(
    client: &mut Option<Client>,
    scenarios: &[Scenario],
    mut restart: impl FnMut() -> Result<Client, String>,
) -> Result<ExecutionReply, String> {
    let assigned: BTreeSet<&str> = scenarios.iter().map(|s| s.scenario_id.as_str()).collect();
    if assigned.len() != scenarios.len() {
        return Err("a selection cannot repeat a scenario".into());
    }
    let mut reply = ExecutionReply::default();
    let mut consecutive_timeouts = 0usize;
    for scenario in scenarios {
        if client.is_none() {
            *client = Some(restart()?);
        }
        let active = client.as_mut().expect("driver client started");
        let single = BTreeSet::from([scenario.scenario_id.as_str()]);
        let params = json!({
            "scenarios": [{
                "scenario_id": scenario.scenario_id,
                "body": scenario.body,
            }]
        });
        match active.call_detailed("execute", params, |part| decode(part, &single)) {
            Ok(part) => {
                consecutive_timeouts = 0;
                reply.observations.extend(part.observations);
                reply.failures.extend(part.failures);
            }
            Err(CallError::Timeout(_)) => {
                *client = None;
                reply.failures.push(Failure {
                    scenario_id: scenario.scenario_id.clone(),
                    reason: "timeout".into(),
                });
                consecutive_timeouts += 1;
                if consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS {
                    break;
                }
            }
            Err(CallError::Other(err)) => return Err(err),
        }
    }
    Ok(reply)
}

/// Validate an `{observations, failures}` reply against the assigned scenario ids.
/// Point-set completeness is the kernel's check; this enforces the record shapes and the
/// failure rules of ADR-018.
pub(crate) fn decode(mut reply: Json, assigned: &BTreeSet<&str>) -> Result<ExecutionReply, String> {
    let fields = json::fields(&reply, &["observations", "failures"], &[], true)?;
    json::validate_extensions(fields)?;
    let mut decoded = ExecutionReply::default();
    let Json::Array(failures) = reply["failures"].take() else {
        return Err("failures must be an array".into());
    };
    let mut failed = BTreeSet::new();
    for record in failures {
        validate_plain(&record)?;
        let fields = json::fields(&record, &["scenario_id", "reason"], &[], true)?;
        let id = json::text(&fields["scenario_id"], "scenario_id")?;
        if !assigned.contains(id) || !failed.insert(id.to_owned()) {
            return Err(format!(
                "failure for an unassigned or repeated scenario {id}"
            ));
        }
        decoded.failures.push(Failure {
            scenario_id: id.to_owned(),
            reason: json::text(&fields["reason"], "failure reason")?.to_owned(),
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
    PointObservation::from_json_with_schema(&record, SCHEMA)
        .map_err(|err| format!("observation record: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_record_rejects_foreign_schema() {
        let wire = json!({
            "schema": "urn:ata-protocol:schema:scenario:foreign-0",
            "scenario_id": format!("sha256:{}", "0".repeat(64)),
            "point": "seen",
            "observation": {"result": {"ok": 1}}
        });
        let err = point_record(wire).unwrap_err();
        assert!(err.contains("schema"), "{err}");
    }
}
