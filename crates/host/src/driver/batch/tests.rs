use std::{fs, time::Duration};

use ata_types::{json::serde_json::json, scenario::Scenario};

use super::*;
use crate::driver::{Client, MAX_CONSECUTIVE_TIMEOUTS, tests::python};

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

const HANGING_BATCH_DRIVER: &str = r#"
import json, sys, time

log_path = sys.argv[1]
for line in sys.stdin:
    req = json.loads(line)
    method, params = req["method"], req.get("params", {})
    if method == "initialize":
        result = {
            "protocol": "ata-driver-batch/0",
            "name": "peer",
            "version": "1",
            "execution": "batch",
            "observations": ["result"],
        }
    elif method == "execute":
        observations = []
        for sc in params["scenarios"]:
            action = sc["body"]["steps"][0]["action"]
            with open(log_path, "a", encoding="utf-8") as fh:
                fh.write(sc["scenario_id"] + "\n")
            if action == "hang":
                time.sleep(30)
            observations.append({
                "schema": "urn:ata-protocol:schema:scenario:0",
                "scenario_id": sc["scenario_id"],
                "point": "after-call",
                "observation": {"result": {"ok": action}},
            })
        result = {"observations": observations, "failures": []}
    else:
        result = None
    print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": result}), flush=True)
    if method == "shutdown":
        break
"#;

fn batch_scenario(action: &str, tag: i64) -> Scenario {
    Scenario::from_body(json!({
        "steps": [{"action": action, "input": [tag]}],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}},
    }))
    .unwrap()
}

#[test]
fn batch_timeout_isolates_hanging_scenario_and_restarts_driver() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("batch_driver.py");
    let log = dir.path().join("seen.log");
    fs::write(&script, HANGING_BATCH_DRIVER).unwrap();

    let mut starts = 0usize;
    let mut start = || -> Result<Client, String> {
        starts += 1;
        let mut client =
            Client::start_with_timeout(python(&script).arg(&log), Duration::from_millis(200))?;
        client.initialize(
            "target",
            dir.path(),
            json!({}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}}),
            "peer",
            "1",
            "batch",
            &["result".to_owned()],
        )?;
        Ok(client)
    };

    let s1 = batch_scenario("ok-1", 1);
    let s2 = batch_scenario("hang", 2);
    let s3 = batch_scenario("ok-3", 3);
    let mut client = Some(start().unwrap());
    let reply = run(&mut client, &[s1.clone(), s2.clone(), s3.clone()], start).unwrap();
    client.unwrap().finish().unwrap();

    assert_eq!(
        starts, 2,
        "driver must restart exactly once after s2 times out"
    );
    assert_eq!(reply.observations.len(), 2);
    assert_eq!(reply.observations[0].scenario_id, s1.scenario_id);
    assert_eq!(reply.observations[1].scenario_id, s3.scenario_id);
    assert_eq!(reply.failures.len(), 1);
    assert_eq!(reply.failures[0].scenario_id, s2.scenario_id);
    assert_eq!(reply.failures[0].reason, "timeout");
}

#[test]
fn batch_consecutive_timeout_guard_stops_fast_and_preserves_earlier_observations() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("batch_driver.py");
    let log = dir.path().join("seen.log");
    fs::write(&script, HANGING_BATCH_DRIVER).unwrap();

    let mut starts = 0usize;
    let mut start = || -> Result<Client, String> {
        starts += 1;
        let mut client =
            Client::start_with_timeout(python(&script).arg(&log), Duration::from_millis(200))?;
        client.initialize(
            "target",
            dir.path(),
            json!({}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}}),
            "peer",
            "1",
            "batch",
            &["result".to_owned()],
        )?;
        Ok(client)
    };

    let s1 = batch_scenario("ok-1", 1);
    let s2 = batch_scenario("hang", 2);
    let s3 = batch_scenario("hang", 3);
    let s4 = batch_scenario("hang", 4);
    let s5 = batch_scenario("ok-5", 5);
    let mut client = Some(start().unwrap());
    let reply = run(
        &mut client,
        &[s1.clone(), s2.clone(), s3.clone(), s4.clone(), s5.clone()],
        start,
    )
    .unwrap();

    assert!(
        client.is_none(),
        "client must remain closed after guard trips"
    );
    assert_eq!(starts, MAX_CONSECUTIVE_TIMEOUTS);
    assert_eq!(reply.observations.len(), 1);
    assert_eq!(reply.observations[0].scenario_id, s1.scenario_id);
    assert_eq!(reply.failures.len(), MAX_CONSECUTIVE_TIMEOUTS);
    assert_eq!(
        reply
            .failures
            .iter()
            .map(|f| (f.scenario_id.as_str(), f.reason.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (s2.scenario_id.as_str(), "timeout"),
            (s3.scenario_id.as_str(), "timeout"),
            (s4.scenario_id.as_str(), "timeout"),
        ]
    );
    let seen = fs::read_to_string(&log).unwrap();
    assert!(!seen.contains(&s5.scenario_id), "s5 must never be sent");
}
