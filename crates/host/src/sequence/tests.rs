//! Stepwise exchange tests against scripted driver processes.

use std::{fs, process::Stdio, time::Duration};

use ata_types::json::serde_json::json;

use super::*;

/// A scripted `ata-driver-sequence/0` driver: it echoes each step's action as the result
/// of every point anchored there, except on the `fail`, `omit`, and `add` actions.
const DRIVER: &str = r#"
import json, sys, time
for line in sys.stdin:
    req = json.loads(line)
    method, params = req["method"], req.get("params", {})
    if method == "initialize":
        result = {"protocol": "ata-driver-sequence/0", "name": "echo", "version": "1",
                  "execution": "sequence", "observations": ["result"]}
    elif method == "begin":
        result = None
    elif method == "step":
        action = params["step"]["action"]
        if action == "hang":
            time.sleep(30)
        if action == "fail":
            result = {"failure": {"reason": "service refused"}}
        else:
            points = {} if action == "omit" else params["points"]
            if action == "add":
                points = [*points, "unexpected"]
            result = {"observations": [
                {"schema": "urn:ata-protocol:schema:scenario:0", "scenario_id": params["scenario_id"],
                 "point": name, "observation": {"result": {"ok": [params["index"], action]}}}
                for name in points]}
    else:
        result = None
    print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": result}), flush=True)
    if method == "shutdown":
        break
"#;

fn scenario(actions: &[&str]) -> Scenario {
    let steps: Vec<_> = actions.iter().map(|a| json!({"action": a})).collect();
    Scenario::from_body(json!({
        "steps": steps,
        "points": {
            "first": {"after_step": 0, "components": ["result"]},
            "last": {"after_step": actions.len() - 1, "components": ["result"]}
        }
    }))
    .unwrap()
}

fn client_with_timeout(dir: &std::path::Path, timeout: Option<Duration>) -> Client {
    let script = dir.join("echo.py");
    fs::write(&script, DRIVER).unwrap();
    let mut command = std::process::Command::new("python3");
    command
        .arg(&script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut client = match timeout {
        Some(timeout) => Client::start_with_timeout(&mut command, timeout).unwrap(),
        None => Client::start(&mut command).unwrap(),
    };
    client
        .initialize(
            "target",
            dir,
            json!({}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}}),
            "echo",
            "1",
            "sequence",
            &["result".to_owned()],
        )
        .unwrap();
    client
}

fn client(dir: &std::path::Path) -> Client {
    client_with_timeout(dir, None)
}

#[test]
fn points_are_captured_after_their_step_and_failures_discard_the_scenario() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = Some(client(dir.path()));
    let ok = scenario(&["create", "publish", "read"]);
    let failing = scenario(&["create", "fail", "read"]);
    let reply = run(&mut client, &[ok.clone(), failing.clone()], || {
        unreachable!("no timeout expected")
    })
    .unwrap();
    client.unwrap().finish().unwrap();
    let keys: Vec<_> = reply
        .observations
        .iter()
        .map(|o| {
            (
                o.scenario_id.clone(),
                o.point.clone(),
                o.observation.to_json(),
            )
        })
        .collect();
    assert_eq!(
        keys,
        [
            (
                ok.scenario_id.clone(),
                "first".to_owned(),
                json!({"result": {"ok": [0, "create"]}})
            ),
            (
                ok.scenario_id.clone(),
                "last".to_owned(),
                json!({"result": {"ok": [2, "read"]}})
            ),
        ]
    );
    // The failed scenario's earlier `first` record was buffered and discarded.
    assert_eq!(reply.failures.len(), 1);
    assert_eq!(reply.failures[0].scenario_id, failing.scenario_id);
    assert_eq!(reply.failures[0].reason, "service refused");
}

#[test]
fn a_step_reply_without_its_anchored_points_fails_the_invocation() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = Some(client(dir.path()));
    let err = run(&mut client, &[scenario(&["create", "omit"])], || {
        unreachable!("no timeout expected")
    })
    .unwrap_err();
    assert!(err.contains("omitted point last"), "{err}");
}

#[test]
fn a_step_reply_with_an_unanchored_point_fails_the_invocation() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = Some(client(dir.path()));
    let err = run(&mut client, &[scenario(&["create", "add"])], || {
        unreachable!("no timeout expected")
    })
    .unwrap_err();
    assert!(
        err.contains("unexpected or repeated point unexpected"),
        "{err}"
    );
}

#[test]
fn sequence_timeout_discards_buffered_observations_and_restarts_driver() {
    let dir = tempfile::tempdir().unwrap();
    let mut starts = 0usize;
    let mut start = || -> Result<Client, String> {
        starts += 1;
        Ok(client_with_timeout(
            dir.path(),
            Some(Duration::from_millis(200)),
        ))
    };
    let hanging = scenario(&["create", "hang", "read"]);
    let ok = scenario(&["create", "read"]);
    let mut client = Some(start().unwrap());
    let reply = run(&mut client, &[hanging.clone(), ok.clone()], start).unwrap();
    client.unwrap().finish().unwrap();

    assert_eq!(starts, 2, "driver must restart once after hanging step");
    assert_eq!(reply.failures.len(), 1);
    assert_eq!(reply.failures[0].scenario_id, hanging.scenario_id);
    assert_eq!(reply.failures[0].reason, "timeout");
    let keys: Vec<_> = reply
        .observations
        .iter()
        .map(|o| (o.scenario_id.as_str(), o.point.as_str()))
        .collect();
    assert_eq!(
        keys,
        vec![
            (ok.scenario_id.as_str(), "first"),
            (ok.scenario_id.as_str(), "last"),
        ]
    );
}
