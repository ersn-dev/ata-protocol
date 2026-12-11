//! The scenario engine command boundary (ADR-018 "Scenario Engine and drivers").
//!
//! A tool can select one of its `components.x-engines` with `components.x-engine`. The host
//! then invokes that engine once per side and selection with one engine request on stdin
//! and reads one `{"ok":{"observations":[...],"failures":[...],...}}` reply. The engine
//! launches the driver and drives it in the driver's declared `execution` shape; the host
//! decodes the reply just like a batch driver's `execute` result, including the rules for
//! scenario failures. The engine also
//! forwards `x-driver-initialize`, which the host checks like a built-in negotiation. The
//! reply is neither a completeness claim nor a verdict: the kernel still pairs and compares
//! its own point list.
//!
//! An engine's report is not evidence that the driver ran anything. A driver declaring
//! `x-attempt-log` appends one record per scenario attempt to the file named by
//! `ATA_X_ATTEMPT_LOG`, which the host sets in the engine's environment (the engine launches
//! the driver there). The host refuses a reply whose observations disagree with that log:
//! a scenario run more than once (a hidden retry) or observed without any attempt (a
//! fabrication). The log is driver-side evidence only as far as the engine leaves the
//! variable and the file alone; it is a behavioural check, not an isolation boundary.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ata_types::{
    json::{
        serde_json::{Value as Json, json},
        validate_plain,
    },
    scenario::{ExecutionReply, Scenario},
};

use crate::{
    driver,
    manifest::{self, Driver, Engine, Manifest},
    operation, wire,
};

const SCHEMA: &str = "urn:ata-protocol:schema:engine-request:0";
const TIMEOUT: Duration = Duration::from_secs(300);
/// Raw stdout bound for one engine reply, which carries a whole selection's observations.
/// Non-normative.
pub(crate) const MAX_REPLY_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const ATTEMPT_LOG_ENV: &str = "ATA_X_ATTEMPT_LOG";
/// Reply member carrying the driver's `initialize` result (an `x-` extension of ADR-018).
const NEGOTIATION: &str = "x-driver-initialize";

pub(crate) struct Invocation<'a> {
    pub(crate) manifest: &'a Manifest,
    pub(crate) engine: &'a Engine,
    pub(crate) driver: &'a Driver,
    /// The driver's resolved `initialize` bindings, input artifacts included.
    pub(crate) bindings: &'a Json,
    pub(crate) side: &'a str,
    pub(crate) root: &'a Path,
}

impl Invocation<'_> {
    /// Run the engine on the selection's `execute` parameters and decode its reply. The
    /// engine drives the driver in its declared execution shape.
    pub(crate) fn run(
        &self,
        scenarios: &[Scenario],
        mut params: Json,
        decode: &mut dyn FnMut(Json) -> Result<ExecutionReply, String>,
    ) -> Result<ExecutionReply, String> {
        let Self {
            manifest,
            engine,
            driver,
            bindings,
            side,
            root,
        } = *self;
        manifest.ensure_current()?;
        let (command, cwd) = manifest.driver_launch(driver)?;
        let root = root.to_str().ok_or("driver root must be UTF-8")?;
        let mut request = json!({
            "schema": SCHEMA, "side": side, "slots": engine.slots, "bindings": engine.bindings,
            "driver": {"name": driver.name, "version": driver.version,
                "execution": driver.execution, "command": command, "cwd": cwd, "root": root,
                "slots": driver.slots, "bindings": bindings},
        });
        request["scenarios"] = params["scenarios"].take();
        let mut process = manifest.engine_command(engine, driver)?;
        let log = driver.attempt_log.then(AttemptLog::create).transpose()?;
        match &log {
            Some(log) => process.env(ATTEMPT_LOG_ENV, &log.0),
            None => process.env_remove(ATTEMPT_LOG_ENV),
        };
        let label = format!("engine {}", engine.name);
        let output = operation::run(&mut process, &label, request, TIMEOUT, MAX_REPLY_BYTES)?;
        let mut reply = manifest::reply(&label, &output)?;
        // When the engine forwards the driver's `initialize` result (`x-driver-initialize`),
        // apply the built-in exchange's negotiation check to it. The accepted ADR-018 protocol
        // does not require this extension member, so compliant engines omitting it are accepted.
        if let Some(negotiated) = reply
            .as_object_mut()
            .and_then(|members| members.remove(NEGOTIATION))
        {
            driver::negotiation(
                &negotiated,
                &driver.name,
                &driver.version,
                &driver.execution,
                &driver.observations,
            )
            .map_err(|err| format!("{label}: driver initialize: {err}"))?;
        }
        let reply = decode(reply).map_err(|err| format!("{label} reply: {err}"))?;
        if let Some(log) = log {
            log.check(scenarios, &reply)?;
        }
        Ok(reply)
    }
}

/// A fresh, host-owned file the driver appends attempt records to; removed on drop.
struct AttemptLog(PathBuf);

impl AttemptLog {
    fn create() -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "ata-attempts-{}-{}-{nanos}.jsonl",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|err| format!("{}: {err}", path.display()))?;
        Ok(Self(path))
    }

    fn check(&self, scenarios: &[Scenario], reply: &ExecutionReply) -> Result<(), String> {
        let observed: BTreeSet<_> = reply
            .observations
            .iter()
            .map(|record| record.scenario_id.as_str())
            .collect();
        let mut attempts = BTreeMap::<String, usize>::new();
        for line in wire::read(&self.0)?.split(|&byte| byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            let record = wire::parse(line).map_err(|err| format!("driver attempt log: {err}"))?;
            validate_plain(&record)?;
            let id = wire::text(&record["scenario_id"], "attempt scenario_id")?;
            *attempts.entry(id.to_owned()).or_default() += 1;
        }
        // A scenario can produce several points, a failure, or no records at all.
        // Check the attempts once for each assigned scenario, irrespective of reply order.
        for scenario in scenarios {
            let id = scenario.scenario_id.as_str();
            match attempts.remove(id).unwrap_or(0) {
                0 if observed.contains(id) => {
                    return Err(format!(
                        "driver attempt log: scenario {id} was reported observed but never attempted"
                    ));
                }
                0 | 1 => {}
                count => {
                    return Err(format!(
                        "driver attempt log: scenario {id} was attempted {count} times but reported once"
                    ));
                }
            }
        }
        match attempts.into_keys().next() {
            Some(id) => Err(format!(
                "driver attempt log: unassigned scenario {id} was attempted"
            )),
            None => Ok(()),
        }
    }
}

impl Drop for AttemptLog {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use ata_types::scenario::{Failure, Observation, PointObservation};

    use super::*;

    #[test]
    fn attempt_counts_are_per_assigned_scenario_not_per_record() {
        let scenario = |action| {
            Scenario::from_body(json!({
                "steps": [{"action": action}],
                "points": {
                    "one": {"after_step": 0, "components": ["result"]},
                    "two": {"after_step": 0, "components": ["result"]}
                }
            }))
            .unwrap()
        };
        let scenarios = [scenario("fail"), scenario("capture")];
        let [failed, observed] = scenarios.each_ref().map(|s| &s.scenario_id);
        let reply = ExecutionReply {
            observations: ["two", "one"]
                .map(|point| {
                    PointObservation::new(
                        observed.clone(),
                        point.into(),
                        Observation::from_json(&json!({"result": {"ok": 1}})).unwrap(),
                    )
                })
                .into(),
            failures: vec![Failure {
                scenario_id: failed.clone(),
                reason: "test failure".into(),
            }],
        };
        let log = AttemptLog::create().unwrap();
        let write_attempts = |ids: &[&str]| {
            let mut records = String::new();
            for id in ids {
                records.push_str(&json!({"scenario_id": id}).to_string());
                records.push('\n');
            }
            fs::write(&log.0, records).unwrap();
        };

        write_attempts(&[observed, failed]);
        log.check(&scenarios, &reply).unwrap();
        write_attempts(&[failed]);
        assert!(
            log.check(&scenarios, &reply)
                .unwrap_err()
                .contains(&format!(
                    "{observed} was reported observed but never attempted"
                ))
        );
        write_attempts(&[failed, observed, failed]);
        assert!(
            log.check(&scenarios, &reply)
                .unwrap_err()
                .contains(&format!("{failed} was attempted 2 times"))
        );
        write_attempts(&[observed, failed, "other"]);
        assert!(
            log.check(&scenarios, &reply)
                .unwrap_err()
                .contains("unassigned scenario other was attempted")
        );
    }

    #[test]
    fn engine_reply_conformance_vectors_agree_with_decoder() {
        let fixtures =
            wire::parse(include_str!("../../../conformance/engine/cases.json").as_bytes()).unwrap();
        for case in fixtures["replies"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let valid = case["valid"].as_bool().unwrap();
            let assigned: BTreeSet<&str> = case["assigned"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_str().unwrap())
                .collect();
            let raw = case["reply"].to_string();
            let is_error_envelope = case["reply"].get("error").is_some()
                && case["reply"].get("ok").is_none()
                && case["reply"].as_object().unwrap().len() == 1;
            let result = manifest::reply("engine", raw.as_bytes())
                .and_then(|ok| crate::batch::decode(ok, &assigned));
            if valid && !is_error_envelope {
                assert!(result.is_ok(), "{name}: {:?}", result.err());
            } else {
                assert!(result.is_err(), "{name}: expected error");
            }
        }
    }
}
