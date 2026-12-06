//! The stepwise exchange (`ata-driver-sequence/0`): `begin`, then one `step` per scenario
//! step with the points anchored after it. The engine buffers a scenario's records and
//! discards them if a later step reports a failure. Only the engine and the driver see steps;
//! the reply to the host is the same point-keyed `{observations, failures}` as a batch.

use std::collections::BTreeMap;

use ata_types::{
    json::{
        serde_json::{Map, Value as Json, json},
        validate_plain,
    },
    scenario::{ExecutionReply, Failure, Scenario},
};

use crate::{batch::point_record, driver::Client, wire};

/// Execute each scenario step by step through one driver session.
pub(crate) fn run(client: &mut Client, scenarios: &[Scenario]) -> Result<ExecutionReply, String> {
    let mut reply = ExecutionReply::default();
    for scenario in scenarios {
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
        client.call(
            "begin",
            json!({"scenario_id": id, "step_count": steps.len()}),
            |result| {
                if result.is_null() {
                    Ok(())
                } else {
                    Err("begin must return null".into())
                }
            },
        )?;
        let mut buffer = Vec::new();
        let mut failure = None;
        for (index, step) in steps.iter().enumerate() {
            let points = anchored.remove(&(index as u64)).unwrap_or_default();
            let mut params = json!({"scenario_id": id, "index": index});
            params["step"] = step.clone();
            params["points"] = Json::Object(points.clone());
            let outcome = client.call("step", params, |mut result| {
                let members = wire::fields(&result, &[], &["observations", "failure"], false)?;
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
                        let fields = wire::fields(failure, &["reason"], &[], true)?;
                        Ok(Err(
                            wire::text(&fields["reason"], "failure reason")?.to_owned()
                        ))
                    }
                    _ => {
                        Err("step reply must contain exactly one of observations or failure".into())
                    }
                }
            })?;
            match outcome {
                Ok(records) => buffer.extend(records),
                Err(reason) => {
                    failure = Some(reason);
                    break;
                }
            }
        }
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
