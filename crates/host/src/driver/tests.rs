//! Driver session tests against scripted driver processes.

use std::{fs, path::Path, process::Stdio};

use ata_types::{
    json::MAX_DEPTH,
    json::parse_strict,
    scenario::{Outcome, Scenario},
};

use super::*;

fn python(script: &Path) -> Command {
    let mut command = Command::new("python3");
    command
        .arg(script)
        .env("PYTHONHASHSEED", "0")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    command
}

#[test]
fn real_driver_executes_a_batch_after_an_rpc_error() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/python-function");
    let mut client = Client::start(&mut python(&root.join("driver.py"))).unwrap();
    client
        .initialize(
            "original",
            &root,
            json!({
                "module":"textkit.words", "import_root":"tests/fixtures/textkit/src",
                "value_codec":"default-codec"
            }),
            json!({
                "files": {
                    "python-function": root.join("driver.py"),
                    "default-codec": root.join("codecs/default.py")
                },
                "lock_files": {}, "artifacts": {}
            }),
            "python-function",
            "0.1.0",
            "batch",
            &["result".to_owned()],
        )
        .unwrap();
    let err = client
        .call("execute", json!({"scenarios": true}), Ok)
        .unwrap_err();
    assert!(err.contains("RPC error -32602"), "{err}");
    let err = client.call("unknown", json!({}), Ok).unwrap_err();
    assert!(err.contains("RPC error -32601"), "{err}");
    let sid = format!("sha256:{}", "0".repeat(64));
    let absent = format!("sha256:{}", "1".repeat(64));
    let result = client.call("execute", json!({"scenarios":[
        {"scenario_id":sid, "body": {
            "steps":[{"action":"call","input":{"$map":[["fn","slugify"],["args",["Hello WORLD"]],["kwargs",{"$map":[["max_length",5]]}]]}}],
            "points":{"after-call":{"after_step":0,"components":["result"]}}
        }},
        {"scenario_id":absent, "body": {
            "steps":[{"action":"call","input":{"$map":[["fn","not_an_export"],["args",[]]]}}],
            "points":{"after-call":{"after_step":0,"components":["result"]}}
        }}
    ]}), Ok).unwrap();
    assert_eq!(
        result["observations"],
        json!([{
            "schema":"urn:ata-protocol:schema:scenario:0", "scenario_id":sid,
            "point":"after-call", "observation":{"result":{"ok":"hello"}}
        }])
    );
    assert_eq!(result["failures"][0]["scenario_id"], absent);
    assert!(
        result["failures"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("not_an_export")
    );
    client.finish().unwrap();
}

#[test]
fn transport_faults_close_an_initialized_driver() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("invalid_reply.py");
    fs::write(
        &script,
        r#"
import json
import sys

initialize = json.loads(sys.stdin.readline())
print(json.dumps({"jsonrpc": "2.0", "id": initialize["id"], "result": {
    "protocol": "ata-driver-batch/0", "name": "peer", "version": "1",
    "execution": "batch", "observations": ["result"],
}}), flush=True)
sys.stdin.readline()
mode = sys.argv[1]
if mode == 'wrong-id':
    print('{"jsonrpc":"2.0","id":99,"result":null}', flush=True)
elif mode == 'malformed':
    print('{unterminated', flush=True)
elif mode == 'wrong-shape':
    print('{"jsonrpc":"2.0","id":2,"result":{"observations":[]}}', flush=True)
elif mode == 'duplicate':
    print('{"jsonrpc":"2.0","id":2,"result":{"observations":[],"observations":[]}}', flush=True)
elif mode == 'partial-eof':
    print('{"jsonrpc":"2.0","id":2,"result":null}', end='', flush=True)
if mode not in ('eof', 'partial-eof'):
    sys.stdin.readline()
"#,
    )
    .unwrap();
    for (mode, message) in [
        ("wrong-id", "reply id does not match request id 2"),
        ("malformed", "invalid driver reply"),
        ("wrong-shape", "missing member \"failures\""),
        ("duplicate", "duplicate"),
        ("eof", "EOF reading driver reply"),
        ("partial-eof", "EOF in unterminated driver reply"),
        ("timeout", "timed out"),
    ] {
        let mut client =
            Client::start_with_timeout(python(&script).arg(mode), Duration::from_millis(500))
                .unwrap();
        client
            .initialize(
                "target",
                dir.path(),
                json!({}),
                json!({}),
                "peer",
                "1",
                "batch",
                &["result".to_owned()],
            )
            .unwrap();
        let err = client
            .call("execute", json!({"scenarios":[]}), |reply| {
                crate::batch::decode(reply, &Default::default())
            })
            .unwrap_err();
        assert!(err.contains(message), "{mode}: {err}");
        let err = client.call("execute", json!({}), Ok).unwrap_err();
        assert!(err.contains("driver session has closed"), "{mode}: {err}");
    }
}

#[test]
fn negotiation_requires_offered_protocol_identity_and_capabilities() {
    let valid = json!({
        "protocol": "ata-driver-batch/0", "name": "peer", "version": "1",
        "execution": "batch", "observations": ["result", "stdout"],
    });
    let declared = ["result".into(), "stdout".into()];
    for (field, value, expected) in [
        ("protocol", json!("ata-driver-batch/9"), "must negotiate"),
        ("execution", json!("sequence"), "must negotiate"),
        ("name", json!("other"), "disagrees with manifest"),
        ("version", json!("9"), "disagrees with manifest"),
        (
            "observations",
            json!(["result"]),
            "does not support observation",
        ),
    ] {
        let mut reply = valid.clone();
        reply[field] = value;
        let err = negotiation(&reply, "peer", "1", "batch", &declared).unwrap_err();
        assert!(err.contains(expected), "{field}: {err}");
    }
}

#[test]
fn function_driver_preserves_deep_arguments_and_rejects_truncated_execution() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    fs::write(
        root.join("subject.py"),
        "def echo(value):\n    return value\n",
    )
    .unwrap();
    let driver =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/python-function/driver.py");
    let mut client = Client::start(&mut python(&driver)).unwrap();
    client
        .initialize(
            "target",
            root,
            json!({"module":"subject","import_root":"."}),
            json!({"files":{},"lock_files":{},"artifacts":{}}),
            "python-function",
            "0.1.0",
            "batch",
            &["result".into(), "args_after".into()],
        )
        .unwrap();
    let depth = MAX_DEPTH - 4; // Map, pair array, pair and args enclose the value.
    let nested = format!("{}null{}", "[".repeat(depth), "]".repeat(depth));
    let call = |args| json!({"action":"call","input":{"$map":[["fn","echo"],["args",args]]}});
    let scenario = |steps| {
        Scenario::from_body(json!({
            "steps": steps,
            "points":{"after-call":{"after_step":0,"components":["result","args_after"]}},
        }))
        .unwrap()
    };
    let deep = scenario(vec![call(json!([parse_strict(&nested).unwrap()]))]);
    let wrong_arity = scenario(vec![call(json!([1, 2]))]);
    let multi = scenario(vec![call(json!([1])), call(json!([2]))]);
    let ids = [
        deep.scenario_id.clone(),
        wrong_arity.scenario_id.clone(),
        multi.scenario_id.clone(),
    ];
    let mut client = Some(client);
    let reply = crate::batch::run(&mut client, &[deep, wrong_arity, multi], || {
        unreachable!("no timeout expected")
    })
    .unwrap();
    let [deep, wrong_arity] = reply.observations.as_slice() else {
        panic!("expected deep and wrong-arity observations");
    };
    assert_eq!(deep.scenario_id, ids[0]);
    let Some(Outcome::Ok(result)) = &deep.observation.result else {
        panic!("deep argument did not return");
    };
    assert_eq!(result.to_canonical(), nested);
    assert_eq!(
        deep.observation.values["args_after"].to_canonical(),
        format!("[{nested}]")
    );
    assert_eq!(wrong_arity.scenario_id, ids[1]);
    let Some(Outcome::Error(err)) = &wrong_arity.observation.result else {
        panic!("wrong arity must surface as a program exception");
    };
    assert_eq!(err.kind, "error");
    assert_eq!(err.native.as_deref(), Some("TypeError"));
    let [refused] = reply.failures.as_slice() else {
        panic!("expected the multi-step scenario to be refused");
    };
    assert_eq!(refused.scenario_id, ids[2]);
    assert!(
        refused.reason.contains("exactly one step"),
        "{}",
        refused.reason
    );
    client.unwrap().finish().unwrap();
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
    let reply =
        crate::batch::run(&mut client, &[s1.clone(), s2.clone(), s3.clone()], start).unwrap();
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
    let reply = crate::batch::run(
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

#[cfg(unix)]
mod process_tree {
    use super::*;
    use crate::process::dead_soon;

    /// A driver that negotiates, then misbehaves in `mode` after the first request following
    /// `initialize`. It leaves a stdout-holding `sleep` descendant and records its PID.
    fn misbehaving(dir: &Path, mode: &str) -> Result<Client, String> {
        let script = dir.join("driver.py");
        fs::write(
            &script,
            r#"
import json, subprocess, sys, time
mode, pidfile = sys.argv[1], sys.argv[2]
sleeper = subprocess.Popen(["sleep", "30"])
open(pidfile, "w").write(str(sleeper.pid))
initialize = json.loads(sys.stdin.readline())
print(json.dumps({"jsonrpc": "2.0", "id": initialize["id"], "result": {
    "protocol": "ata-driver-batch/0", "name": "peer", "version": "1",
    "execution": "batch", "observations": ["result"],
}}), flush=True)
request = json.loads(sys.stdin.readline())
if mode == "oversized":
    sys.stdout.write("x" * (16 * 1024 * 1024 + 1))
    sys.stdout.flush()
    time.sleep(30)
print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": None}), flush=True)
if mode == "hang":
    time.sleep(30)
"#,
        )
        .unwrap();
        let mut client = Client::start_with_timeout(
            python(&script).arg(mode).arg(dir.join("pid")),
            Duration::from_millis(1500),
        )?;
        client.initialize(
            "target",
            dir,
            json!({}),
            json!({}),
            "peer",
            "1",
            "batch",
            &["result".to_owned()],
        )?;
        Ok(client)
    }

    fn pid(dir: &Path) -> String {
        fs::read_to_string(dir.join("pid")).unwrap()
    }

    #[test]
    fn finish_success_kills_a_leftover_descendant() {
        let dir = tempfile::tempdir().unwrap();
        let client = misbehaving(dir.path(), "exit").unwrap();
        client.finish().unwrap();
        assert!(dead_soon(&pid(dir.path())));
    }

    #[test]
    fn finish_timeout_kills_the_descendant() {
        let dir = tempfile::tempdir().unwrap();
        let client = misbehaving(dir.path(), "hang").unwrap();
        let err = client.finish().unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(dead_soon(&pid(dir.path())));
    }

    #[test]
    fn oversized_driver_line_fails_and_kills_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        let mut client = misbehaving(dir.path(), "oversized").unwrap();
        let err = client.call("execute", json!({}), Ok).unwrap_err();
        assert!(err.contains("exceeds 16777216 bytes"), "{err}");
        assert!(dead_soon(&pid(dir.path())));
    }
}
