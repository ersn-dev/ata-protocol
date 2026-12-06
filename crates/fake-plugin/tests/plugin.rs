//! Run the source/target contracts through the adapters against the real plugin process.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use ata_plugin_host::{Manifest, Plugin};
use ata_types::{
    json::{parse_strict, serde_json},
    protocol::{Recording, RoleIdentity, SourceRole, TargetRole},
    scenario::{Outcome, Scenario},
    value::MAX_DEPTH,
};
use serde_json::{Value as Json, json};

const BIN: &str = env!("CARGO_BIN_EXE_ata-fake-plugin");
const UNITS: &str = include_str!("../../../conformance/protocol/units.json");
const PORT: &str = include_str!("../../../conformance/protocol/port.json");
const REQUESTS: &str = include_str!("../../../conformance/protocol/session.requests.ndjson");
const RESPONSES: &str = include_str!("../../../conformance/protocol/session.responses.ndjson");
const WAIT: Duration = Duration::from_secs(3);

fn repository() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    fs::create_dir(repo.path().join("fake")).unwrap();
    fs::write(repo.path().join("fake/units.json"), UNITS).unwrap();
    repo
}

fn plugin_manifest() -> Json {
    // The distributed manifest resolves the installed binary on PATH. In tests, replace its
    // command with Cargo's absolute target path, independent of the developer's PATH.
    let mut manifest = parse_strict(include_str!("../plugin/ata-plugin.json")).unwrap();
    manifest["command"] = json!([BIN]);
    manifest
}

fn plugin(root: &Path) -> Plugin {
    let manifest: Manifest = plugin_manifest().to_string().parse().unwrap();
    Plugin::spawn_with_timeout(manifest, root.to_owned(), WAIT).unwrap()
}

fn result_ok(recording: &Recording) -> Json {
    recording.reply.observations[0].observation.to_json()["result"]["ok"].clone()
}

fn source_contract(source: &mut impl SourceRole, root: &Path) -> (String, Recording) {
    assert_eq!(
        source.identity(),
        RoleIdentity {
            plugin: "fake".into(),
            version: "0.1.0".into(),
            role: "fake-src".into(),
            checks: vec![],
            observes: vec![],
        }
    );
    let units = source.discover().unwrap();
    assert_eq!(units, ["inc"]);
    let unit = units[0].clone();
    let revision = source.revision(unit.clone()).unwrap();
    let mut first = source.record(vec![unit.clone()]).unwrap();
    assert_eq!(first.len(), 1);
    let recording = first.pop().unwrap();
    assert_eq!(recording.unit, unit);
    assert_eq!(recording.revision, revision);
    // One Stage-1 case becomes a one-step scenario with one point.
    let points = recording.scenarios[0].points();
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].components, ["result", "args_after", "stdout"]);
    assert_eq!(recording.scenarios[0].body["steps"][0]["input"], json!([1]));
    assert_eq!(result_ok(&recording), 2);
    let again = source.record(vec![unit.clone()]).unwrap();
    assert_eq!(
        again[0].scenarios[0].scenario_id,
        recording.scenarios[0].scenario_id
    );

    let changed = UNITS.replace(r#""ok": 2"#, r#""ok": 3"#);
    fs::write(root.join("fake/units.json"), changed).unwrap();
    let new_revision = source.revision(unit.clone()).unwrap();
    assert_ne!(new_revision, revision);
    let changed = source.record(vec![unit.clone()]).unwrap().remove(0);
    assert_eq!(changed.revision, new_revision);
    assert_eq!(result_ok(&changed), 3);
    (unit, recording)
}

fn target_contract(target: &mut impl TargetRole, out: &Path, unit: String, recording: &Recording) {
    assert_eq!(
        target.identity(),
        RoleIdentity {
            plugin: "fake".into(),
            version: "0.1.0".into(),
            role: "fake-dst".into(),
            checks: vec!["format".into()],
            observes: vec!["args_after".into(), "stdout".into()],
        }
    );
    assert_eq!(target.required_checks(), ["format"]);
    let files = target.scaffold(unit.clone()).unwrap();
    assert_eq!(files, ["fa9383a4bc9106e8f9d975a803a6f700.json"]);
    let path = out.join(&files[0]);
    assert_eq!(
        parse_strict(&fs::read_to_string(&path).unwrap()).unwrap(),
        json!({"unit":"inc","table":[]})
    );
    let stub = target.prepare(unit.clone()).unwrap();
    let scenarios = || vec![recording.scenarios[0].clone()];
    let unknown = target.run(unit.clone(), stub.clone(), scenarios()).unwrap();
    let Some(Outcome::Error(err)) = &unknown.observations[0].observation.result else {
        panic!("missing program error")
    };
    assert_eq!(err.message.as_deref(), Some("not ported"));

    fs::write(&path, PORT).unwrap();
    assert_eq!(target.scaffold(unit.clone()).unwrap(), files);
    assert_eq!(fs::read(&path).unwrap(), PORT.as_bytes());
    let stale = target
        .run(unit.clone(), stub.clone(), scenarios())
        .unwrap_err();
    assert!(stale.message.contains("stale target revision"));
    let revision = target.prepare(unit.clone()).unwrap();
    assert_ne!(revision, stub);
    assert_eq!(target.revision(unit.clone()).unwrap(), revision);
    let replay = target
        .run(unit.clone(), revision.clone(), scenarios())
        .unwrap();
    assert_eq!(replay.observations.len(), 1);
    let record = &replay.observations[0];
    assert_eq!(record.scenario_id, recording.scenarios[0].scenario_id);
    assert_eq!(record.point, "after-call");
    assert_eq!(
        record.observation.to_json(),
        recording.reply.observations[0].observation.to_json()
    );
    assert!(target.check(unit.clone(), revision).unwrap()[0].passed);

    fs::write(
        &path,
        r#"{"unit":"inc","table":[{"args":[1],"observation":{"result":{"ok":2,"ok":3}}}]}"#,
    )
    .unwrap();
    let revision = target.prepare(unit.clone()).unwrap();
    let checks = target.check(unit, revision).unwrap();
    assert_eq!(checks[0].id, "format");
    assert!(!checks[0].passed);
    assert!(checks[0].detail.as_deref().unwrap().contains("duplicate"));
}

#[test]
fn negotiated_observations_must_match_the_manifest() {
    let repo = repository();
    let mut manifest = plugin_manifest();
    manifest["roles"][1]["observes"] = json!(["stdout"]);
    let manifest: Manifest = manifest.to_string().parse().unwrap();
    let err = Plugin::spawn_with_timeout(manifest, repo.path().to_owned(), WAIT)
        .err()
        .unwrap();
    assert!(err.message.contains("differ from the manifest"), "{err:?}");
}

#[test]
fn adapters_satisfy_the_role_contracts() {
    let repo = repository();
    let root = repo.path().to_owned();
    let out = root.join("port");
    let plugin = plugin(&root);
    let mut source = plugin.source("fake-src".into(), root.clone()).unwrap();
    let mut target = plugin
        .target("fake-dst".into(), root.clone(), out.clone())
        .unwrap();
    let (unit, recording) = source_contract(&mut source, &root);
    target_contract(&mut target, &out, unit, &recording);
}

#[test]
fn deeply_nested_arg_survives_both_rpc_envelopes() {
    let repo = repository();
    let plugin = plugin(repo.path());
    let root = repo.path().to_owned();
    let out = root.join("port");
    let unit = plugin
        .source("fake-src".into(), root.clone())
        .unwrap()
        .discover()
        .unwrap()
        .remove(0);
    let mut target = plugin.target("fake-dst".into(), root, out.clone()).unwrap();
    target.scaffold(unit.clone()).unwrap();
    let revision = target.prepare(unit.clone()).unwrap();
    let text = format!(
        "{}null{}",
        "[".repeat(MAX_DEPTH - 1),
        "]".repeat(MAX_DEPTH - 1)
    );
    let scenario = Scenario::from_body(json!({
        "steps": [{"action": "call", "input": [parse_strict(&text).unwrap()]}],
        "points": {"after-call": {"after_step": 0, "components": ["result", "args_after"]}}
    }))
    .unwrap();
    let replay = target.run(unit, revision, vec![scenario]).unwrap();
    let args = &replay.observations[0].observation.values["args_after"];
    assert_eq!(args.to_canonical(), format!("[{text}]"));
}

#[test]
fn full_wire_transcript_replays() {
    let repo = repository();
    let out: PathBuf = repo.path().join("port");
    let mut child = Command::new(BIN)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let (send, replies) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    assert_eq!(REQUESTS.lines().count(), RESPONSES.lines().count());
    for (request, reply) in REQUESTS.lines().zip(RESPONSES.lines()) {
        let mut request = parse_strict(request).unwrap();
        let params = request["params"].as_object_mut().unwrap();
        if params.contains_key("root") {
            params.insert("root".into(), json!(repo.path()));
        }
        if params.contains_key("out") {
            params.insert("out".into(), json!(out));
        }
        writeln!(input, "{request}").unwrap();
        let actual = match replies.recv_timeout(WAIT) {
            Ok(line) => line.unwrap(),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("no wire reply to {request}: {err}");
            }
        };
        let actual = parse_strict(&actual).unwrap();
        assert_eq!(actual, parse_strict(reply).unwrap(), "request {request}");
        if request["id"] == 6 {
            fs::write(out.join("fa9383a4bc9106e8f9d975a803a6f700.json"), PORT).unwrap();
        }
    }
    drop(input);
    assert!(matches!(
        replies.recv_timeout(WAIT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
}

#[test]
fn invalid_params_and_unknown_method_are_rpc_errors() {
    let mut child = Command::new(BIN)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{}", REQUESTS.lines().next().unwrap()).unwrap();
    for (id, method, params) in [
        (2, "never.heard", json!({})),
        (
            3,
            "source.discover",
            json!({"role":"fake-src","root":"not-absolute"}),
        ),
    ] {
        writeln!(
            stdin,
            "{}",
            json!({"id":id,"jsonrpc":"2.0","method":method,"params":params})
        )
        .unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let replies: Vec<Json> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| parse_strict(line).unwrap())
        .collect();
    assert_eq!(replies[1]["error"]["code"], -32601);
    assert_eq!(replies[2]["error"]["code"], -32602);
}

#[test]
fn stage1_target_refuses_anything_but_one_call() {
    // P4 review finding 2: a truncated replay must not answer a longer scenario.
    let repo = repository();
    let root = repo.path().to_owned();
    let out = root.join("port");
    let plugin = plugin(&root);
    let mut target = plugin.target("fake-dst".into(), root, out.clone()).unwrap();
    target.scaffold("inc".into()).unwrap();
    fs::write(out.join("fa9383a4bc9106e8f9d975a803a6f700.json"), PORT).unwrap();
    let revision = target.prepare("inc".into()).unwrap();
    let two_steps = Scenario::from_body(json!({
        "steps": [{"action": "call", "input": [1]}, {"action": "call", "input": [2]}],
        "points": {"after-call": {"after_step": 1, "components": ["result"]}}
    }))
    .unwrap();
    let err = target
        .run("inc".into(), revision, vec![two_steps])
        .unwrap_err();
    assert!(err.message.contains("not a single Stage-1 call"), "{err:?}");
}

#[test]
fn stage1_source_rejects_wrong_arity_traces() {
    // P4 review finding 11: the adapter keeps the Stage-1 arity invariant.
    let repo = repository();
    let units = UNITS.replace(r#""args": [1]"#, r#""args": [1, 2]"#);
    assert_ne!(units, UNITS);
    fs::write(repo.path().join("fake/units.json"), units).unwrap();
    let plugin = plugin(repo.path());
    let mut source = plugin
        .source("fake-src".into(), repo.path().to_owned())
        .unwrap();
    let err = source.record(vec!["inc".into()]).unwrap_err();
    assert!(err.message.contains("arity"), "{err:?}");
}
