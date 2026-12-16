//! The stepwise exchange (`ata-driver-sequence/0`): `begin`, then one `step` per scenario
//! step with the points anchored after it. The runner buffers a scenario's records and
//! discards them if a later step reports a failure. Only the runner and the driver see steps;
//! the reply to the host is the same point-keyed `{observations, failures}` as a batch.

use std::collections::BTreeMap;

use ata_types::{
    json::{
        serde_json::{Map, Value as Json, json},
        validate_plain,
    },
    scenario::{ExecutionReply, Failure, Scenario},
};

use crate::{
    batch::point_record,
    driver::{CallError, Client, MAX_CONSECUTIVE_TIMEOUTS},
    json,
};

/// Execute each scenario step by step through one driver session, restarting the driver via
/// `restart` after a per-scenario timeout up to [`MAX_CONSECUTIVE_TIMEOUTS`] consecutive timeouts.
pub(crate) fn run(
    client: &mut Option<Client>,
    scenarios: &[Scenario],
    mut restart: impl FnMut() -> Result<Client, String>,
) -> Result<ExecutionReply, String> {
    let mut reply = ExecutionReply::default();
    let mut consecutive_timeouts = 0usize;
    for scenario in scenarios {
        if client.is_none() {
            *client = Some(restart()?);
        }
        let active = client.as_mut().expect("driver client started");
        let id = &scenario.scenario_id;
        let steps = scenario.body["steps"].as_array().expect("validated steps");
        let mut anchored: BTreeMap<u64, Map<String, Json>> = BTreeMap::new();
        for (name, decl) in scenario.body["points"]
            .as_object()
            .expect("validated points")
        {
            let step = decl["after_step"].as_u64().expect("validated after_step");
            anchored
                .entry(step)
                .or_default()
                .insert(name.clone(), decl["components"].clone());
        }
        match active.call_detailed(
            "begin",
            json!({"scenario_id": id, "step_count": steps.len()}),
            |result| {
                if result.is_null() {
                    Ok(())
                } else {
                    Err("begin must return null".into())
                }
            },
        ) {
            Ok(()) => {}
            Err(CallError::Timeout(_)) => {
                *client = None;
                reply.failures.push(Failure {
                    scenario_id: id.clone(),
                    reason: "timeout".into(),
                });
                consecutive_timeouts += 1;
                if consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS {
                    break;
                }
                continue;
            }
            Err(CallError::Other(err)) => return Err(err),
        }
        let mut buffer = Vec::new();
        let mut failure = None;
        let mut timed_out = false;
        for (index, step) in steps.iter().enumerate() {
            let points = anchored.remove(&(index as u64)).unwrap_or_default();
            let mut params = json!({"scenario_id": id, "index": index});
            params["step"] = step.clone();
            params["points"] = Json::Object(points.clone());
            let outcome = match active.call_detailed("step", params, |mut result| {
                let members = json::fields(&result, &[], &["observations", "failure"], false)?;
                match (members.get("observations"), members.get("failure")) {
                    (Some(_), None) => {
                        let Json::Array(records) = result["observations"].take() else {
                            return Err("step observations must be an array".into());
                        };
                        let mut expected = points.clone();
                        let mut decoded = Vec::with_capacity(records.len());
                        for record in records {
                            let record = point_record(record)?;
                            if record.scenario_id != *id || expected.remove(&record.point).is_none()
                            {
                                return Err(format!(
                                    "step {index} returned an unexpected or repeated point {}",
                                    record.point
                                ));
                            }
                            decoded.push(record);
                        }
                        if let Some(point) = expected.keys().next() {
                            return Err(format!("step {index} omitted point {point}"));
                        }
                        Ok(Ok(decoded))
                    }
                    (None, Some(failure)) => {
                        validate_plain(failure)?;
                        let fields = json::fields(failure, &["reason"], &[], true)?;
                        Ok(Err(
                            json::text(&fields["reason"], "failure reason")?.to_owned()
                        ))
                    }
                    _ => {
                        Err("step reply must contain exactly one of observations or failure".into())
                    }
                }
            }) {
                Ok(outcome) => outcome,
                Err(CallError::Timeout(_)) => {
                    timed_out = true;
                    break;
                }
                Err(CallError::Other(err)) => return Err(err),
            };
            match outcome {
                Ok(records) => buffer.extend(records),
                Err(reason) => {
                    failure = Some(reason);
                    break;
                }
            }
        }
        if timed_out {
            *client = None;
            reply.failures.push(Failure {
                scenario_id: id.clone(),
                reason: "timeout".into(),
            });
            consecutive_timeouts += 1;
            if consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS {
                break;
            }
            continue;
        }
        consecutive_timeouts = 0;
        match failure {
            None => reply.observations.extend(buffer),
            Some(reason) => reply.failures.push(Failure {
                scenario_id: id.clone(),
                reason,
            }),
        }
    }
    Ok(reply)
}

#[cfg(test)]
mod tests;
