//! Sealed inputs through the runtime: recording and adding make none, the gate makes and reveals
//! them, and what agents are told about additions.

use std::{collections::BTreeSet, fs, path::Path, time::Duration};

use ata_host::MANIFEST_FILE;
use ata_runtime::{Runtime, open, open_agent, response};
use ata_types::{
    api::{
        AddInputsRequest, AgentKernelApi as _, DecideRequest, GateEnvironment, GateResponse,
        ProposalRequest, ProposeContractRequest, ProposeRemovalRequest, RecordRequest, UnitInputs,
    },
    json::{canonical_json, parse_strict, serde_json::json},
    policy::VerificationMode,
    scenario::Scenario,
    state::Action,
};

use crate::{Fixture, TARGET, TOOL, unit};

fn record() -> RecordRequest {
    RecordRequest {
        units: Some(vec!["textkit".into()]),
    }
}

fn slugify(text: &str) -> Scenario {
    Scenario::from_body(json!({
        "steps": [{
            "action": "call",
            "input": {"$map": [["fn", "slugify"], ["args", [text]]]}
        }],
        "points": {
            "after-call": {
                "after_step": 0,
                "components": ["result", "args_after", "stdout", "x-kwargs-after"]
            }
        }
    }))
    .unwrap()
}

fn inputs(texts: &[&str]) -> AddInputsRequest {
    AddInputsRequest {
        units: vec![UnitInputs {
            unit: "textkit".into(),
            scenarios: texts.iter().map(|text| slugify(text)).collect(),
        }],
    }
}

/// Make the original write one line to `log` for every call, with the function and its arguments.
fn log_calls(fixture: &Fixture, log: &Path) {
    let words = fixture.root.join("src/textkit/words.py");
    let source = fs::read_to_string(&words).unwrap();
    let wrapper = r#"
import functools


def _logged(function):
    @functools.wraps(function)
    def call(*args, **kwargs):
        with open(LOG, "a", encoding="utf-8") as log:
            log.write(ascii((function.__name__, args, kwargs)) + "\n")
        return function(*args, **kwargs)

    return call


slugify = _logged(slugify)
chunk = _logged(chunk)
"#;
    let path = json!(log.to_str().unwrap());
    fs::write(words, format!("{source}\nLOG = {path}\n{wrapper}")).unwrap();
}

/// The different calls that the original has answered.
fn calls(log: &Path) -> BTreeSet<String> {
    let text = fs::read_to_string(log).unwrap();
    text.lines().map(str::to_owned).collect()
}

/// Whether the kernel's private storage holds a file of sealed batches.
fn has_sealed_store(directory: &Path) -> bool {
    fs::read_dir(directory).unwrap().any(|entry| {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            has_sealed_store(&entry.path())
        } else {
            let name = entry.file_name();
            name.to_string_lossy().starts_with("sealed-batches-")
        }
    })
}

/// The number of sealed inputs that a gate of `textkit` ran and passed.
fn sealed_run(gate: &GateResponse) -> u64 {
    let sealed = &gate.sealed;
    assert_eq!(sealed.status, "pass", "{sealed:?}");
    let in_batches: u64 = sealed.batches.iter().map(|batch| batch.count).sum();
    assert_eq!(in_batches, sealed.batch_size);
    sealed.batch_size
}

#[test]
fn recording_and_adding_run_only_the_given_inputs_and_seal_nothing() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let log = fixture.tools.with_file_name("calls.log");
    log_calls(&fixture, &log);
    let mut runtime = fixture.runtime();

    runtime.record(record()).unwrap();
    let recorded = calls(&log);
    assert_eq!(recorded.len(), 3, "{recorded:?}");

    runtime.add_inputs(inputs(&["first", "second"])).unwrap();
    let added = calls(&log);
    assert_eq!(added.len(), 5, "{added:?}");
    assert!(!has_sealed_store(&fixture.key));
}

#[test]
fn a_gate_makes_runs_and_reveals_sealed_inputs_on_both_channels() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    // The fixture's target is a copy of the original, which the copy scan would reject.
    let path = fixture.tools.join(TOOL).join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&path).unwrap()).unwrap();
    manifest["targets"][TARGET]["policy"] = json!({"copy_scan": {"enabled": false}});
    fs::write(path, canonical_json(&manifest).unwrap()).unwrap();
    // No time beyond the minimum, which keeps the test short.
    let mut config = fixture.config();
    config.check_budget = Duration::ZERO;
    fixture.runtime().record(record()).unwrap();

    let mut runtime = open(fixture.root.clone(), config.clone()).unwrap();
    runtime.begin_check();
    let gate = runtime
        .gate_with_options(
            "textkit".into(),
            GateEnvironment::Local,
            VerificationMode::Default,
            false,
        )
        .unwrap();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert!(gate.event.revealed_digest.is_some());
    assert!(sealed_run(&gate) >= 30);
    assert!(has_sealed_store(&fixture.key));
    drop(runtime);

    let mut agent = open_agent(fixture.root.clone(), config).unwrap();
    let report = agent
        .final_check(
            vec!["textkit".into()],
            GateEnvironment::Local,
            VerificationMode::Default,
            false,
        )
        .unwrap();
    let agent_gate = &report.units[0].gate;
    assert!(agent_gate.event.passed, "{:?}", agent_gate.event.reasons);
    assert!(sealed_run(agent_gate) >= 30);
}

#[test]
fn final_check_lists_fields_checked_by_type_when_every_value_is_equal() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let path = fixture.tools.join(TOOL).join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&path).unwrap()).unwrap();
    manifest["targets"][TARGET]["policy"] = json!({"copy_scan": {"enabled": false}});
    fs::write(path, canonical_json(&manifest).unwrap()).unwrap();
    let mut config = fixture.config();
    config.check_budget = Duration::ZERO;
    fixture.runtime().record(record()).unwrap();
    let mut runtime = open(fixture.root.clone(), config).unwrap();
    let check = |runtime: &mut Runtime| {
        let report = runtime.final_check(
            vec!["textkit".into()],
            GateEnvironment::Local,
            VerificationMode::Default,
            false,
        );
        response::final_report(&report.unwrap())["units"][0].take()
    };
    let unit_json = check(&mut runtime);
    assert!(unit_json.get("checked_by_type").is_none(), "{unit_json}");

    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "textkit",
        "revision": 1,
        "compare": {"key_order": true, "messages": true},
        "rules": {"slug": {
            "category": "match-type",
            "selector": {"path": "after-call:$.result.ok"}
        }}
    });
    let proposed = runtime.api().propose_contract(ProposeContractRequest {
        unit: "textkit".into(),
        contract: contract.to_string(),
        reason: "the slug may change".into(),
    });
    let proposal = proposed.unwrap().proposal.id;
    let reviewed = runtime.api().proposal(ProposalRequest {
        proposal: proposal.clone(),
    });
    runtime
        .api()
        .decide(DecideRequest {
            proposal,
            proposal_digest: reviewed.unwrap().proposal_digest,
            approve: true,
        })
        .unwrap();

    let unit_json = check(&mut runtime);
    assert_eq!(unit_json["passed"], true, "{unit_json}");
    assert_eq!(unit_json["accepted_differences"], json!([]));
    let fields = unit_json["checked_by_type"].as_array().unwrap();
    assert_eq!(fields.len(), 1, "{unit_json}");
    assert_eq!(fields[0]["path"], "after-call:$.result.ok");
    assert_eq!(fields[0]["rule_id"], "slug");
    let count = |name: &str| fields[0][name].as_u64().unwrap();
    assert!(count("visible_count") > 0 && count("sealed_count") > 0);
    assert_eq!(
        count("count"),
        count("visible_count") + count("sealed_count")
    );
}

#[test]
fn agent_adds_inputs_and_proposes_removal_without_evidence_or_a_stop() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let mut runtime = fixture.runtime();
    runtime.record(record()).unwrap();
    let recorded = runtime.api().baseline(unit("textkit")).unwrap().scenarios;
    let mut request = inputs(&["from the agent"]);
    request.units[0].scenarios.push(recorded[0].clone());
    let added = runtime.add_inputs(request).unwrap();
    assert_eq!((added.units[0].added, added.units[0].known), (1, 1));
    drop(runtime);

    let mut agent = open_agent(fixture.root.clone(), fixture.config()).unwrap();
    let proposal = agent
        .propose_removal(ProposeRemovalRequest {
            unit: "textkit".into(),
            scenario_ids: vec![recorded[0].scenario_id.clone()],
            reason: "not a real input".into(),
        })
        .unwrap();
    assert_eq!(proposal.proposal.action, Action::RemoveInputs);
    drop(agent);

    // Nothing waits for the decision.
    let mut runtime = fixture.open();
    let more = runtime.add_inputs(inputs(&["still working"])).unwrap();
    assert_eq!(more.units[0].added, 1);
    drop(runtime);

    let mut agent = open_agent(fixture.root.clone(), fixture.config()).unwrap();
    assert_eq!(
        agent.agent_inputs(unit("textkit")).unwrap().scenarios.len(),
        5
    );
}

#[test]
fn final_check_crash_stderr_propose_ignore_stderr_and_json_shape() {
    use ata_runtime::{
        InitOptions, ToolSource,
        final_report::{DifferenceCause, EndState},
    };
    use ata_types::{
        api::{ErrorCode, GateEnvironment, SetModeRequest},
        decisions::{AcceptedBy, DecisionMode},
        policy::VerificationMode,
    };

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    fs::create_dir_all(root.join("old")).unwrap();
    fs::create_dir_all(root.join("new")).unwrap();
    fs::create_dir_all(root.join("tool")).unwrap();

    // Old program: succeeds on "ok", crashes with exit 1 and python-like stderr on "bad".
    fs::write(
        root.join("old/app.py"),
        r#"import sys
if sys.argv[1:] == ["bad"]:
    sys.stderr.write("old error: bad input\n")
    sys.exit(1)
sys.stdout.write("ok:" + ",".join(sys.argv[1:]) + "\n")
"#,
    )
    .unwrap();
    // New program: same stdout and exit code, different crash stderr.
    fs::write(
        root.join("new/app.py"),
        r#"import sys
if sys.argv[1:] == ["bad"]:
    sys.stderr.write("new error: invalid input\n")
    sys.exit(1)
sys.stdout.write("ok:" + ",".join(sys.argv[1:]) + "\n")
"#,
    )
    .unwrap();

    // Minimal Python discover/prepare/driver scripts implementing the ATA manifest protocol.
    fs::write(
        root.join("tool/discover.py"),
        r#"import json, sys
json.load(sys.stdin)
print(json.dumps({"ok": {"units": [{"id": "app", "source": "old"}]}}))
"#,
    )
    .unwrap();
    fs::write(
        root.join("tool/prepare.py"),
        r#"import json, sys
json.load(sys.stdin)
print(json.dumps({"ok": {"artifacts": {"new": "app.py"}}}))
"#,
    )
    .unwrap();
    fs::write(
        root.join("tool/driver.py"),
        r#"import base64, json, os, subprocess, sys

def b64(data):
    return {"$bytes": base64.b64encode(data).decode("ascii")}

def decode_stdin(val):
    if isinstance(val, dict) and "$bytes" in val:
        return base64.b64decode(val["$bytes"])
    if isinstance(val, str):
        return val.encode("utf-8")
    return b""

script = None
for line in sys.stdin:
    if not line.strip():
        continue
    req = json.loads(line)
    rid = req["id"]
    method = req["method"]
    params = req.get("params", {})
    if method == "initialize":
        bindings = params.get("bindings", {})
        if "artifacts" in bindings and "new" in bindings["artifacts"]:
            script = bindings["artifacts"]["new"]
        else:
            script = os.path.join(bindings["original_files"]["old"], "app.py")
        res = {
            "protocol": "ata-driver-batch/0",
            "name": "mini-driver",
            "version": "1.0.0",
            "execution": "batch",
            "observations": ["exit_code", "stdout", "stderr"],
        }
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": res}), flush=True)
    elif method == "execute":
        observations = []
        for sc in params["scenarios"]:
            step = sc["body"]["steps"][0]
            inp = dict(step["input"]["$map"])
            args = inp.get("args", [])
            stdin = decode_stdin(inp.get("stdin", b""))
            proc = subprocess.run([sys.executable, script, *args], input=stdin, capture_output=True)
            observations.append({
                "schema": "urn:ata-protocol:schema:scenario:0",
                "scenario_id": sc["scenario_id"],
                "point": "end",
                "observation": {
                    "exit_code": proc.returncode,
                    "stdout": b64(proc.stdout),
                    "stderr": b64(proc.stderr),
                },
            })
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"observations": observations, "failures": []}}), flush=True)
    elif method == "shutdown":
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": None}), flush=True)
        break
"#,
    )
    .unwrap();

    let scenario_line = |arg: &str| {
        let sc = Scenario::from_body(json!({
            "steps": [{
                "action": "run",
                "input": {"$map": [["args", [arg]]]}
            }],
            "points": {
                "end": {
                    "after_step": 0,
                    "components": ["exit_code", "stdout", "stderr"]
                }
            }
        }))
        .unwrap();
        canonical_json(&sc.to_json()).unwrap()
    };
    fs::write(
        root.join("tool/pool.jsonl"),
        format!("{}\n{}\n", scenario_line("ok"), scenario_line("bad")),
    )
    .unwrap();

    let manifest = json!({
        "schema": "urn:ata-protocol:schema:manifest:0",
        "name": "mini-cli",
        "version": "1.0.0",
        "files": {
            "discover": "discover.py",
            "prepare": "prepare.py",
            "driver": "driver.py",
            "pool": "pool.jsonl"
        },
        "original_files": {"old": "old"},
        "scenario_pools": {"app": "pool"},
        "operations": {
            "discover": {
                "mode": "default",
                "command": ["python3", "discover.py"]
            }
        },
        "sources": {
            "old": {
                "driver": {
                    "name": "mini-driver",
                    "version": "1.0.0",
                    "execution": "batch",
                    "command": ["python3", "driver.py"],
                    "files": ["driver"],
                    "inputs": {"original_files": ["old"]},
                    "slots": {
                        "program": "old/app.py",
                        "pass_env": ["APP_MODE"],
                        "observations": ["exit_code", "stdout", "stderr"]
                    }
                }
            }
        },
        "targets": {
            "new": {
                "prepare": {
                    "mode": "default",
                    "command": ["python3", "prepare.py"]
                },
                "policy": {"copy_scan": {"enabled": false}},
                "driver": {
                    "name": "mini-driver",
                    "version": "1.0.0",
                    "execution": "batch",
                    "command": ["python3", "driver.py"],
                    "files": ["driver"],
                    "inputs": {"artifacts": ["new"]},
                    "slots": {
                        "program": "app.py",
                        "pass_env": ["APP_MODE"],
                        "observations": ["exit_code", "stdout", "stderr"]
                    }
                }
            }
        }
    });
    fs::write(
        root.join("tool/ata-manifest.json"),
        canonical_json(&manifest).unwrap(),
    )
    .unwrap();

    let config = ata_runtime::RuntimeConfig {
        key_dir: Some(temp.path().join("keys")),
        check_budget: Duration::ZERO,
        ..Default::default()
    };

    let mut runtime = Runtime::init(
        root.clone(),
        InitOptions {
            tool: ToolSource::Manifest("tool/ata-manifest.json".into()),
            source: None,
            target: Some("new".into()),
            workspace: "new".into(),
            snapshot: false,
        },
        config.clone(),
    )
    .unwrap();
    runtime.record(RecordRequest { units: None }).unwrap();

    // 1. First final check: only crash stderr differs -> Fix with suggest_ignore_stderr.
    let report = runtime
        .final_check(
            vec!["app".into()],
            GateEnvironment::Local,
            VerificationMode::Default,
            false,
        )
        .unwrap();
    assert_eq!(report.end_state, EndState::Fix);
    let u = &report.units[0];
    assert_eq!(u.end_state, EndState::Fix);
    assert!(u.suggest_ignore_stderr);
    assert_eq!(u.pass_env, vec!["APP_MODE"]);
    assert_eq!(u.memory_mb, None);
    assert_eq!(u.differences.len(), 1);
    assert_eq!(u.differences[0].cause, DifferenceCause::CrashStderr);
    assert!(u.next.as_deref().unwrap().contains("--ignore-stderr"));
    assert!(u.coverage.checked_inputs >= 2);
    assert!(u.coverage.short_line.starts_with("Checked "));
    assert!(
        u.coverage
            .never_tried
            .iter()
            .any(|line| line.contains("stdin"))
    );

    let json = response::final_report(&report);
    assert_eq!(json["end_state"], "fix");
    let ujson = &json["units"][0];
    assert_eq!(ujson["unit"], "app");
    assert_eq!(ujson["passed"], false);
    assert_eq!(ujson["suggest_ignore_stderr"], true);
    assert_eq!(ujson["pass_env"], json!(["APP_MODE"]));
    assert!(ujson.get("memory_mb").is_none());
    assert!(ujson.get("next").is_some());
    assert!(ujson.get("input_origins").is_some());
    assert!(ujson.get("coverage").is_some());
    assert!(ujson.get("never_tried").is_some());
    assert!(ujson.get("independence").is_some());
    assert!(ujson.get("differences").is_some());
    assert!(ujson.get("accepted_differences").is_some());
    assert!(ujson.get("decisions").is_some());
    assert!(ujson.get("hidden_not_counted").is_some());
    assert!(ujson.get("event").is_some());
    assert!(ujson.get("tool").is_some());
    assert!(ujson.get("fixed_positions").is_none());
    assert!(u.fixed_positions.is_empty());

    // 2. Propose --ignore-stderr under default `ask` mode -> waits for decision.
    let proposed = runtime
        .propose_ignore_stderr("app", "crash stderr differs between languages")
        .unwrap();
    assert!(proposed.decision.is_none());

    let waiting = runtime
        .final_check(
            vec!["app".into()],
            GateEnvironment::Local,
            VerificationMode::Default,
            true,
        )
        .unwrap();
    assert_eq!(waiting.end_state, EndState::WaitingForDecision);
    assert_eq!(waiting.units[0].end_state, EndState::WaitingForDecision);
    assert!(waiting.units[0].next.is_none());
    assert!(matches!(
        waiting.units[0].differences[0].cause,
        DifferenceCause::WaitingDecision { ref location, .. } if location == "stderr"
    ));
    let waiting_json = response::final_report(&waiting);
    assert_eq!(waiting_json["end_state"], "waiting-for-decision");
    assert!(waiting_json["units"][0].get("next").is_none());

    // 3. Introduce a real stdout bug while stderr proposal is still pending -> Fix.
    fs::write(
        root.join("new/app.py"),
        r#"import sys
if sys.argv[1:] == ["bad"]:
    sys.stderr.write("new error: invalid input\n")
    sys.exit(1)
sys.stdout.write("WRONG\n")
"#,
    )
    .unwrap();
    let mixed = runtime
        .final_check(
            vec!["app".into()],
            GateEnvironment::Local,
            VerificationMode::Default,
            false,
        )
        .unwrap();
    assert_eq!(mixed.end_state, EndState::Fix);
    assert!(mixed.units[0].next.is_some());

    // 4. Fix stdout and switch mode to `auto` -> proposal takes effect -> Done, next is None.
    fs::write(
        root.join("new/app.py"),
        r#"import sys
if sys.argv[1:] == ["bad"]:
    sys.stderr.write("new error: invalid input\n")
    sys.exit(1)
sys.stdout.write("ok:" + ",".join(sys.argv[1:]) + "\n")
"#,
    )
    .unwrap();
    runtime
        .api()
        .set_mode(SetModeRequest {
            mode: DecisionMode::Auto,
        })
        .unwrap();
    let done = runtime
        .final_check(
            vec!["app".into()],
            GateEnvironment::Local,
            VerificationMode::Default,
            false,
        )
        .unwrap();
    assert_eq!(done.end_state, EndState::Done);
    assert!(done.units[0].next.is_none());
    assert!(done.units[0].differences.is_empty());
    assert!(!done.units[0].accepted_differences.is_empty());
    assert_eq!(done.units[0].accepted_differences[0].location, "stderr");
    assert_eq!(done.units[0].accepted_differences[0].category, "ignored");
    assert_eq!(
        done.units[0].accepted_differences[0].accepted_by,
        AcceptedBy::Auto
    );
    let done_json = response::final_report(&done);
    assert_eq!(done_json["end_state"], "done");
    assert!(done_json["units"][0].get("next").is_none());

    // 5. Proposing --ignore-stderr again when already excluded returns InvalidRequest.
    let err = runtime
        .propose_ignore_stderr("app", "duplicate")
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
    assert!(err.message.contains("already excluded"), "{}", err.message);
}

#[test]
fn propose_ignore_stderr_on_custom_manifest_rejects_unit_without_stderr() {
    use ata_types::api::ErrorCode;

    let fixture = Fixture::new();
    fixture.install_tool(true);
    let mut runtime = fixture.runtime();
    runtime.record(record()).unwrap();

    // `textkit` points observe `["result", "args_after", "stdout", "x-kwargs-after"]` (no stderr).
    let err = runtime
        .propose_ignore_stderr("textkit", "ignore stderr")
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
    assert!(
        err.message.contains("does not observe stderr"),
        "{}",
        err.message
    );
}

#[test]
fn final_check_reports_non_default_memory_mb_only() {
    use ata_runtime::{InitOptions, ToolSource};

    for (target_mb, source_mb, expected) in [
        (Some(2048u64), None, Some(2048u64)),
        (Some(0), None, Some(0)),
        (Some(ata_host::DEFAULT_MEMORY_MB), None, None),
        (Some(ata_host::DEFAULT_MEMORY_MB), Some(0), Some(0)),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        fs::create_dir_all(root.join("old")).unwrap();
        fs::create_dir_all(root.join("new")).unwrap();
        fs::create_dir_all(root.join("tool")).unwrap();
        fs::write(root.join("old/app.py"), "print('ok')\n").unwrap();
        fs::write(root.join("new/app.py"), "print('ok')\n").unwrap();
        fs::write(
            root.join("tool/discover.py"),
            "import json, sys\njson.load(sys.stdin)\nprint(json.dumps({'ok': {'units': [{'id': 'app', 'source': 'old'}]}}))\n",
        )
        .unwrap();
        fs::write(
            root.join("tool/prepare.py"),
            "import json, sys\njson.load(sys.stdin)\nprint(json.dumps({'ok': {'artifacts': {'new': 'app.py'}}}))\n",
        )
        .unwrap();
        fs::write(
            root.join("tool/driver.py"),
            r#"import base64, json, os, subprocess, sys
script = None
for line in sys.stdin:
    if not line.strip(): continue
    req = json.loads(line)
    rid, method, params = req["id"], req["method"], req.get("params", {})
    if method == "initialize":
        b = params.get("bindings", {})
        script = b["artifacts"]["new"] if "artifacts" in b and "new" in b["artifacts"] else os.path.join(b["original_files"]["old"], "app.py")
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"protocol": "ata-driver-batch/0", "name": "mini", "version": "1.0.0", "execution": "batch", "observations": ["stdout"]}}), flush=True)
    elif method == "execute":
        obs = []
        for sc in params["scenarios"]:
            p = subprocess.run([sys.executable, script], capture_output=True)
            obs.append({"schema": "urn:ata-protocol:schema:scenario:0", "scenario_id": sc["scenario_id"], "point": "end", "observation": {"stdout": {"$bytes": base64.b64encode(p.stdout).decode("ascii")}}})
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"observations": obs, "failures": []}}), flush=True)
    elif method == "shutdown":
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": None}), flush=True)
        break
"#,
        )
        .unwrap();
        let sc = Scenario::from_body(json!({
            "steps": [{"action": "run", "input": {"$map": [["args", []]]}}],
            "points": {"end": {"after_step": 0, "components": ["stdout"]}}
        }))
        .unwrap();
        fs::write(
            root.join("tool/pool.jsonl"),
            format!("{}\n", canonical_json(&sc.to_json()).unwrap()),
        )
        .unwrap();

        let mut source_slots = json!({"observations": ["stdout"]});
        if let Some(mb) = source_mb {
            source_slots["memory_mb"] = json!(mb);
        }
        let mut target_slots = json!({"observations": ["stdout"]});
        if let Some(mb) = target_mb {
            target_slots["memory_mb"] = json!(mb);
        }
        let manifest = json!({
            "schema": "urn:ata-protocol:schema:manifest:0",
            "name": "mini-mem",
            "version": "1.0.0",
            "files": {"discover": "discover.py", "prepare": "prepare.py", "driver": "driver.py", "pool": "pool.jsonl"},
            "original_files": {"old": "old"},
            "scenario_pools": {"app": "pool"},
            "operations": {"discover": {"mode": "default", "command": ["python3", "discover.py"]}},
            "sources": {"old": {"driver": {"name": "mini", "version": "1.0.0", "execution": "batch", "command": ["python3", "driver.py"], "files": ["driver"], "inputs": {"original_files": ["old"]}, "slots": source_slots}}},
            "targets": {"new": {"prepare": {"mode": "default", "command": ["python3", "prepare.py"]}, "policy": {"copy_scan": {"enabled": false}}, "driver": {"name": "mini", "version": "1.0.0", "execution": "batch", "command": ["python3", "driver.py"], "files": ["driver"], "inputs": {"artifacts": ["new"]}, "slots": target_slots}}}
        });
        fs::write(
            root.join("tool/ata-manifest.json"),
            canonical_json(&manifest).unwrap(),
        )
        .unwrap();

        let config = ata_runtime::RuntimeConfig {
            key_dir: Some(temp.path().join("keys")),
            check_budget: Duration::ZERO,
            ..Default::default()
        };
        let mut runtime = Runtime::init(
            root.clone(),
            InitOptions {
                tool: ToolSource::Manifest("tool/ata-manifest.json".into()),
                source: None,
                target: Some("new".into()),
                workspace: "new".into(),
                snapshot: false,
            },
            config,
        )
        .unwrap();
        runtime.record(RecordRequest { units: None }).unwrap();
        let report = runtime
            .final_check(
                vec!["app".into()],
                GateEnvironment::Local,
                VerificationMode::Default,
                false,
            )
            .unwrap();
        assert_eq!(
            report.units[0].memory_mb, expected,
            "target={target_mb:?} source={source_mb:?}"
        );
        let unit_json = &response::final_report(&report)["units"][0];
        assert_eq!(
            unit_json.get("memory_mb").and_then(|v| v.as_u64()),
            expected,
            "{unit_json}"
        );
    }
}

#[test]
fn final_check_surfaces_explicit_fixed_positions_in_report_and_json() {
    use ata_host::store::FsStore;
    use ata_runtime::{
        InitOptions, ToolSource,
        work::{Marks, SavedDiff},
    };

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    fs::create_dir_all(root.join("old")).unwrap();
    fs::create_dir_all(root.join("new")).unwrap();
    fs::create_dir_all(root.join("tool")).unwrap();
    fs::write(
        root.join("old/app.py"),
        "import sys\nprint(','.join(sys.argv[1:]))\n",
    )
    .unwrap();
    fs::write(
        root.join("new/app.py"),
        "import sys\nprint(','.join(sys.argv[1:]))\n",
    )
    .unwrap();
    fs::write(
        root.join("tool/discover.py"),
        "import json, sys\njson.load(sys.stdin)\nprint(json.dumps({'ok': {'units': [{'id': 'app', 'source': 'old'}]}}))\n",
    )
    .unwrap();
    fs::write(
        root.join("tool/prepare.py"),
        "import json, sys\njson.load(sys.stdin)\nprint(json.dumps({'ok': {'artifacts': {'new': 'app.py'}}}))\n",
    )
    .unwrap();
    fs::write(
        root.join("tool/driver.py"),
        r#"import base64, json, os, subprocess, sys
script = None
for line in sys.stdin:
    if not line.strip(): continue
    req = json.loads(line)
    rid, method, params = req["id"], req["method"], req.get("params", {})
    if method == "initialize":
        b = params.get("bindings", {})
        script = b["artifacts"]["new"] if "artifacts" in b and "new" in b["artifacts"] else os.path.join(b["original_files"]["old"], "app.py")
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"protocol": "ata-driver-batch/0", "name": "mini", "version": "1.0.0", "execution": "batch", "observations": ["stdout"]}}), flush=True)
    elif method == "execute":
        obs = []
        for sc in params["scenarios"]:
            inp = dict(sc["body"]["steps"][0]["input"]["$map"])
            args = inp.get("args", [])
            p = subprocess.run([sys.executable, script, *args], capture_output=True)
            obs.append({"schema": "urn:ata-protocol:schema:scenario:0", "scenario_id": sc["scenario_id"], "point": "end", "observation": {"stdout": {"$bytes": base64.b64encode(p.stdout).decode("ascii")}}})
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"observations": obs, "failures": []}}), flush=True)
    elif method == "shutdown":
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": None}), flush=True)
        break
"#,
    )
    .unwrap();
    let sc = Scenario::from_body(json!({
        "steps": [{"action": "run", "input": {"$map": [["args", ["locked", "42"]]]}}],
        "points": {"end": {"after_step": 0, "components": ["stdout"]}}
    }))
    .unwrap();
    fs::write(
        root.join("tool/pool.jsonl"),
        format!("{}\n", canonical_json(&sc.to_json()).unwrap()),
    )
    .unwrap();
    let manifest = json!({
        "schema": "urn:ata-protocol:schema:manifest:0",
        "name": "mini-fixed",
        "version": "1.0.0",
        "files": {"discover": "discover.py", "prepare": "prepare.py", "driver": "driver.py", "pool": "pool.jsonl"},
        "original_files": {"old": "old"},
        "scenario_pools": {"app": "pool"},
        "operations": {"discover": {"mode": "default", "command": ["python3", "discover.py"]}},
        "sources": {"old": {"driver": {"name": "mini", "version": "1.0.0", "execution": "batch", "command": ["python3", "driver.py"], "files": ["driver"], "inputs": {"original_files": ["old"]}, "slots": {"observations": ["stdout"]}}}},
        "targets": {"new": {"prepare": {"mode": "default", "command": ["python3", "prepare.py"]}, "policy": {"copy_scan": {"enabled": false}}, "driver": {"name": "mini", "version": "1.0.0", "execution": "batch", "command": ["python3", "driver.py"], "files": ["driver"], "inputs": {"artifacts": ["new"]}, "slots": {"observations": ["stdout"]}}}}
    });
    fs::write(
        root.join("tool/ata-manifest.json"),
        canonical_json(&manifest).unwrap(),
    )
    .unwrap();

    let config = ata_runtime::RuntimeConfig {
        key_dir: Some(temp.path().join("keys")),
        check_budget: Duration::ZERO,
        ..Default::default()
    };
    let mut runtime = Runtime::init(
        root.clone(),
        InitOptions {
            tool: ToolSource::Manifest("tool/ata-manifest.json".into()),
            source: None,
            target: Some("new".into()),
            workspace: "new".into(),
            snapshot: false,
        },
        config,
    )
    .unwrap();
    runtime.record(RecordRequest { units: None }).unwrap();

    let store = FsStore::with_key_dir(root.clone(), temp.path().join("keys"));
    let mut saved = SavedDiff {
        old: "python3 old/app.py".into(),
        new: "python3 new/app.py".into(),
        timeout_seconds: 10,
        ..SavedDiff::default()
    };
    saved.marks.insert(
        sc.scenario_id.clone(),
        Marks {
            fixed_args: vec![0],
            fixed_stdin: true,
            fixed_files: BTreeSet::from(["rules.txt".into()]),
            fixed_env: BTreeSet::from(["MODE".into()]),
            ..Marks::default()
        },
    );
    saved.write(&store).unwrap();

    let report = runtime
        .final_check(
            vec!["app".into()],
            GateEnvironment::Local,
            VerificationMode::Default,
            false,
        )
        .unwrap();
    let expected = vec![
        "args[0]".to_owned(),
        "env[\"MODE\"]".to_owned(),
        "files[\"rules.txt\"]".to_owned(),
        "stdin".to_owned(),
    ];
    assert_eq!(report.units[0].fixed_positions, expected);
    let unit_json = &response::final_report(&report)["units"][0];
    assert_eq!(unit_json["fixed_positions"], json!(expected));
}
