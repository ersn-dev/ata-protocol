use std::io::Cursor;

use ata_types::json::serde_json::json;

use super::{
    super::rpc::{INVALID_PARAMS, METHOD_NOT_FOUND, PARSE_ERROR, SESSION_STATE},
    *,
};

/// A program whose behavior each step selects through its first argument. It echoes its stdin
/// to stdout and its arguments to stderr, and exits with the number of arguments.
const PROGRAM: &str = r#"
import os, sys, time
args = sys.argv[1:]
data = sys.stdin.buffer.read()
if args[:1] == ["write"]:
    open(args[1], "w").write(args[2])
elif args[:1] == ["cat"]:
    sys.stdout.buffer.write(open(args[1], "rb").read())
elif args[:1] == ["env"]:
    sys.stdout.buffer.write(os.environ.get(args[1], "<unset>").encode())
elif args[:1] == ["cwd"]:
    sys.stdout.buffer.write(str(len(os.listdir("."))).encode())
elif args[:1] == ["mkdir"]:
    os.mkdir(args[1])
elif args[:1] == ["sleep"]:
    time.sleep(30)
elif args[:1] == ["kill"]:
    os.kill(os.getpid(), 9)
sys.stdout.buffer.write(data)
sys.stderr.write("err:" + ",".join(args))
sys.exit(len(args))
"#;

struct Session {
    driver: Driver,
    root: TempDir,
    id: u64,
}

impl Session {
    fn new() -> Self {
        Self {
            driver: Driver::default(),
            root: tempfile::tempdir().unwrap(),
            id: 0,
        }
    }

    /// Send one request and return its whole reply.
    fn send(&mut self, method: &str, params: Json) -> Json {
        self.id += 1;
        let request = json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params});
        let reply = self.driver.handle(request.to_string().as_bytes()).unwrap();
        let reply = parse_strict(&reply).unwrap();
        assert_eq!(reply["id"], self.id);
        reply
    }

    fn call(&mut self, method: &str, params: Json) -> Json {
        let reply = self.send(method, params);
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].clone()
    }

    fn error(&mut self, method: &str, params: Json) -> (i64, String) {
        let reply = self.send(method, params);
        let error = &reply["error"];
        (
            error["code"].as_i64().unwrap(),
            error["message"].as_str().unwrap().to_owned(),
        )
    }

    fn initialize_params(&self, protocol: &str, slots: Json) -> Json {
        json!({
            "protocols": [protocol],
            "side": "original",
            "root": self.root.path().to_str().unwrap(),
            "slots": slots,
            "bindings": {"files": {}, "lock_files": {}, "artifacts": {}},
        })
    }

    fn start(protocol: &str, slots: Json) -> Self {
        let mut session = Self::new();
        let params = session.initialize_params(protocol, slots);
        let result = session.call("initialize", params);
        assert_eq!(result["protocol"], protocol);
        assert_eq!(result["name"], "command");
        assert_eq!(result["version"], VERSION);
        assert_eq!(
            result["observations"],
            json!(["stdout", "stderr", "exit_code", "files"])
        );
        session
    }

    fn execute(&mut self, bodies: &[Json]) -> Json {
        let scenarios: Vec<_> = bodies
            .iter()
            .map(|body| Scenario::from_body(body.clone()).unwrap().to_json())
            .collect();
        self.call("execute", json!({"scenarios": scenarios}))
    }
}

fn slots(extra: Json) -> Json {
    let mut slots = json!({"program": ["python3", "-c", PROGRAM]});
    for (key, value) in extra.as_object().unwrap() {
        slots[key] = value.clone();
    }
    slots
}

fn run(args: &[&str]) -> Json {
    json!({"action": "run", "input": {"$map": [["args", args]]}})
}

fn id(body: &Json) -> String {
    Scenario::from_body(body.clone()).unwrap().scenario_id
}

fn observation<'a>(reply: &'a Json, body: &Json, point: &str) -> &'a Json {
    let id = id(body);
    let records: Vec<_> = reply["observations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|record| record["scenario_id"] == id.as_str() && record["point"] == point)
        .collect();
    assert_eq!(records.len(), 1, "{reply}");
    assert_eq!(records[0]["schema"], SCHEMA);
    &records[0]["observation"]
}

fn failure(reply: &Json, body: &Json) -> String {
    let id = id(body);
    reply["failures"]
        .as_array()
        .unwrap()
        .iter()
        .find(|failure| failure["scenario_id"] == id.as_str())
        .unwrap_or_else(|| panic!("no failure for {id}: {reply}"))["reason"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn b64(text: &str) -> Json {
    bytes(text.as_bytes().to_vec())
}

#[test]
fn batch_runs_each_scenario_in_its_own_directory() {
    let mut session = batch(json!({
        "output_files": ["out.txt", "sub/missing.txt"],
        "env": {"BASE": "slot", "KEPT": "slot"},
    }));
    let steps = json!({
        "steps": [
            run(&["write", "out.txt", "hi"]),
            {"action": "run", "input": {"$map": [["args", ["cat", "out.txt"]], ["stdin", {"$bytes": "SU4="}]]}},
        ],
        "points": {
            "written": {"after_step": 0, "components": ["files", "exit_code"]},
            "read": {"after_step": 1, "components": ["stdout", "stderr", "exit_code", "files"]},
        },
    });
    let fresh = json!({
        "steps": [run(&["cwd"])],
        "points": {"done": {"after_step": 0, "components": ["stdout", "files"]}},
    });
    let env = json!({
        "steps": [
            {"action": "run", "input": {"$map": [["args", ["env", "BASE"]], ["env", {"$map": [["BASE", "step"]]}]]}},
            run(&["env", "KEPT"]),
            run(&["env", "HOME"]),
        ],
        "points": {
            "step-wins": {"after_step": 0, "components": ["stdout"]},
            "slot": {"after_step": 1, "components": ["stdout"]},
            "cleared": {"after_step": 2, "components": ["stdout"]},
        },
    });
    let reply = session.execute(&[steps.clone(), fresh.clone(), env.clone()]);
    assert_eq!(reply["failures"], json!([]), "{reply}");

    let written = observation(&reply, &steps, "written");
    assert_eq!(written["exit_code"], 3);
    assert_eq!(
        written["files"],
        json!({"$map": [["out.txt", {"$bytes": "aGk="}]]})
    );
    let read = observation(&reply, &steps, "read");
    assert_eq!(read["stdout"], b64("hiIN"));
    assert_eq!(read["stderr"], b64("err:cat,out.txt"));
    assert_eq!(read["exit_code"], 2);
    assert_eq!(read["files"], written["files"]);

    // The next scenario starts in an empty directory: the earlier file is gone.
    let fresh = observation(&reply, &fresh, "done");
    assert_eq!(fresh["stdout"], b64("0"));
    assert_eq!(fresh["files"], json!({"$map": []}));

    assert_eq!(
        observation(&reply, &env, "step-wins")["stdout"],
        b64("step")
    );
    assert_eq!(observation(&reply, &env, "slot")["stdout"], b64("slot"));
    assert_eq!(
        observation(&reply, &env, "cleared")["stdout"],
        b64("<unset>")
    );
}

#[test]
fn scenario_failures_stay_local() {
    let mut session = batch(json!({"timeout_seconds": 1}));
    let good = json!({
        "steps": [run(&["ok"])],
        "points": {"done": {"after_step": 0, "components": ["exit_code"]}},
    });
    let result = json!({
        "steps": [run(&[])],
        "points": {"done": {"after_step": 0, "components": ["result"]}},
    });
    let slow = json!({
        "steps": [run(&["sleep"])],
        "points": {"done": {"after_step": 0, "components": ["exit_code"]}},
    });
    let reply = session.execute(&[good.clone(), result.clone(), slow.clone()]);
    assert_eq!(observation(&reply, &good, "done")["exit_code"], 1);
    assert!(failure(&reply, &result).contains("unsupported component"));
    assert!(failure(&reply, &slow).contains("did not finish within 1 s"));
    assert_eq!(reply["observations"].as_array().unwrap().len(), 1);

    // A declared output path that is a directory fails the scenario and discards its earlier
    // points.
    let mut session = batch(json!({"output_files": ["made"]}));
    let made = json!({
        "steps": [run(&["write", "x", ""]), run(&["mkdir", "made"])],
        "points": {"first": {"after_step": 0, "components": ["exit_code"]}, "second": {"after_step": 1, "components": ["files"]}},
    });
    let reply = session.execute(std::slice::from_ref(&made));
    assert!(failure(&reply, &made).contains("not a regular file"));
    assert_eq!(reply["observations"], json!([]));
}

#[cfg(unix)]
#[test]
fn a_program_ended_by_a_signal_has_no_exit_code() {
    let mut session = batch(json!({}));
    let killed = json!({
        "steps": [run(&["kill"])],
        "points": {"done": {"after_step": 0, "components": ["exit_code"]}},
    });
    let reply = session.execute(std::slice::from_ref(&killed));
    assert!(failure(&reply, &killed).contains("without an exit code"));
}

#[test]
fn sequence_keeps_the_directory_until_the_last_step() {
    let mut session = Session::start(SEQUENCE, slots(json!({"output_files": ["out.txt"]})));
    let scenario = format!("sha256:{}", "1".repeat(64));
    assert_eq!(
        session.call("begin", json!({"scenario_id": scenario, "step_count": 2})),
        Json::Null
    );
    let points = json!({"written": ["files"]});
    let first = session.call(
        "step",
        json!({"scenario_id": scenario, "index": 0, "step": run(&["write", "out.txt", "v"]), "points": points}),
    );
    assert_eq!(
        first["observations"][0]["observation"]["files"],
        json!({"$map": [["out.txt", {"$bytes": "dg=="}]]})
    );
    assert_eq!(first["observations"][0]["point"], "written");
    // Out-of-order steps are protocol errors, not retries.
    let (code, _) = session.error(
        "step",
        json!({"scenario_id": scenario, "index": 0, "step": run(&[]), "points": {}}),
    );
    assert_eq!(code, SESSION_STATE);
    let second = session.call(
        "step",
        json!({"scenario_id": scenario, "index": 1, "step": run(&["cat", "out.txt"]), "points": {"read": ["stdout"]}}),
    );
    assert_eq!(second["observations"][0]["observation"]["stdout"], b64("v"));
    assert!(session.driver.session.as_ref().unwrap().active.is_none());

    // A failed step ends its scenario; the next one starts fresh.
    let other = format!("sha256:{}", "2".repeat(64));
    session.call("begin", json!({"scenario_id": other, "step_count": 3}));
    let failed = session.call(
        "step",
        json!({"scenario_id": other, "index": 0, "step": {"action": "call"}, "points": {}}),
    );
    assert!(
        failed["failure"]["reason"]
            .as_str()
            .unwrap()
            .contains("\"run\"")
    );
    let (code, message) = session.error(
        "step",
        json!({"scenario_id": other, "index": 1, "step": run(&[]), "points": {}}),
    );
    assert_eq!(
        (code, message.as_str()),
        (SESSION_STATE, "no active scenario")
    );
    session.call("begin", json!({"scenario_id": other, "step_count": 1}));
    let fresh = session.call(
        "step",
        json!({"scenario_id": other, "index": 0, "step": run(&["cwd"]), "points": {"done": ["stdout", "files"]}}),
    );
    assert_eq!(
        fresh["observations"][0]["observation"],
        json!({"stdout": b64("0"), "files": {"$map": []}})
    );
    let (code, _) = session.error("execute", json!({"scenarios": []}));
    assert_eq!(code, SESSION_STATE);
}

#[test]
fn rejects_malformed_requests_and_configuration() {
    let mut session = Session::new();
    let reply = parse_strict(&session.driver.handle(b"{").unwrap()).unwrap();
    assert_eq!(reply["error"]["code"], PARSE_ERROR);
    assert_eq!(reply["id"], Json::Null);
    assert!(
        session
            .driver
            .handle(br#"{"jsonrpc":"2.0","method":"shutdown"}"#)
            .is_none()
    );
    assert_eq!(session.error("execute", json!({})).0, SESSION_STATE);
    assert_eq!(session.error("frobnicate", json!({})).0, METHOD_NOT_FOUND);

    let root = session.root.path().to_owned();
    std::fs::create_dir(root.join("bin")).unwrap();
    let tool = root.join("bin/tool");
    let missing = root.join("bin/missing");
    let batch_file = root.join("bin/run.bat");
    std::fs::write(&tool, "").unwrap();
    std::fs::write(&batch_file, "").unwrap();
    let bindings = json!({
        "files": {
            "tool": tool.to_str().unwrap(),
            "missing": missing.to_str().unwrap(),
            "batch": batch_file.to_str().unwrap(),
        },
        "lock_files": {},
        "artifacts": {
            "built": tool.to_str().unwrap(),
        },
    });
    for (slots, detail) in [
        (json!({}), "slot program"),
        (json!({"program": []}), "slot program"),
        (json!({"program": ["bin/tool"]}), "is a path"),
        (
            json!({"program": [{"path": "bin/tool"}]}),
            "program elements",
        ),
        (
            json!({"program": ["python3", {"path": "bin/tool"}]}),
            "program elements",
        ),
        (json!({"program": [{"file": "missing"}]}), "not a file"),
        (json!({"program": [{"file": "batch"}]}), "batch files"),
        (
            json!({"program": ["python3", {"file": "unknown"}]}),
            "unknown file binding",
        ),
        (
            json!({"program": ["python3", {"artifact": "unknown"}]}),
            "unknown artifact binding",
        ),
        (
            json!({"program": ["python3", {"file": "tool", "artifact": "built"}]}),
            "program elements",
        ),
        (json!({"program": ["ata-no-such-program"]}), "not on PATH"),
        (
            json!({"program": [{"file": "tool"}], "cwd": "."}),
            "unknown slot",
        ),
        (
            json!({"program": ["python3"], "output_files": ["a", "a"]}),
            "distinct",
        ),
        (
            json!({"program": ["python3"], "output_files": ["/abs"]}),
            "portable",
        ),
        (
            json!({"program": ["python3"], "env": {"A=B": "x"}}),
            "invalid environment",
        ),
        (
            json!({"program": ["python3"], "timeout_seconds": 0}),
            "timeout_seconds",
        ),
        (
            json!({"program": ["python3"], "observations": ["result"]}),
            "unsupported observation",
        ),
    ] {
        let mut params = session.initialize_params(BATCH, slots.clone());
        params["bindings"] = bindings.clone();
        let (code, message) = session.error("initialize", params);
        assert_eq!(code, INVALID_PARAMS, "{slots}");
        assert!(message.contains(detail), "{slots}: {message}");
    }
    let mut bad_bindings = session.initialize_params(BATCH, slots(json!({})));
    bad_bindings["bindings"] = json!({"files": {}});
    assert_eq!(session.error("initialize", bad_bindings).0, INVALID_PARAMS);

    let mut params = session.initialize_params(BATCH, slots(json!({})));
    params["protocols"] = json!(["ata-driver-stream/0"]);
    assert_eq!(session.error("initialize", params).0, INVALID_PARAMS);

    let mut params = session.initialize_params(
        BATCH,
        json!({"program": [{"file": "tool"}, {"artifact": "built"}]}),
    );
    params["bindings"] = bindings;
    session.call("initialize", params.clone());
    assert_eq!(session.error("initialize", params).0, SESSION_STATE);
    assert_eq!(
        session
            .error(
                "begin",
                json!({"scenario_id": format!("sha256:{}", "0".repeat(64)), "step_count": 1})
            )
            .0,
        SESSION_STATE
    );
    assert_eq!(session.call("shutdown", json!({})), Json::Null);
    assert!(session.driver.finished);
}

#[test]
fn conformance_runs_succeed_or_fail_per_scenario() {
    let cases = parse_strict(
        &std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/command/cases.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let mut session = batch(json!({"output_files": ["out.txt"]}));
    for case in cases["runs"].as_array().unwrap() {
        let body = &case["body"];
        let reply = session.execute(std::slice::from_ref(body));
        let failed = reply["failures"].as_array().unwrap().len();
        assert_eq!(
            failed == 0,
            case["valid"] == true,
            "{}: {reply}",
            case["name"]
        );
        if failed == 0 {
            let points = body["points"].as_object().unwrap().len();
            assert_eq!(reply["observations"].as_array().unwrap().len(), points);
        }
    }
}

#[test]
fn serve_stops_after_shutdown() {
    let root = tempfile::tempdir().unwrap();
    let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocols": [BATCH], "side": "target", "root": root.path().to_str().unwrap(),
        "slots": slots(json!({})), "bindings": {"files": {}, "lock_files": {}, "artifacts": {}},
    }});
    let input = format!(
        "{initialize}\n{}\n{}\n",
        json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown", "params": {}}),
    );
    let mut output = Vec::new();
    assert!(serve(Cursor::new(input), &mut output).unwrap());
    let replies: Vec<_> = std::str::from_utf8(&output).unwrap().lines().collect();
    assert_eq!(replies.len(), 2);
    assert_eq!(
        parse_strict(replies[1]).unwrap(),
        json!({"jsonrpc": "2.0", "id": 2, "result": null})
    );
    assert!(!serve(Cursor::new(""), &mut Vec::new()).unwrap());
}

/// A batch session on the test program.
fn batch(extra: Json) -> Session {
    Session::start(BATCH, slots(extra))
}
