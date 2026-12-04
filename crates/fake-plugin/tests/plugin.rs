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
    idl::Unit,
    json::{parse_strict, serde_json},
    protocol::{RoleIdentity, RunCase, SourceRole, TargetRole},
    trace::{Outcome, Trace},
    value::{MAX_DEPTH, Value},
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

fn source_contract(source: &mut impl SourceRole, root: &Path) -> (Unit, Trace) {
    assert_eq!(
        source.identity(),
        RoleIdentity {
            plugin: "fake".into(),
            version: "0.1.0".into(),
            role: "fake-src".into(),
            lang: "fake".into(),
            checks: vec![],
            observes: vec![],
        }
    );
    let mut idl = source.discover().unwrap();
    assert_eq!(idl.units.len(), 1);
    let unit = idl.units.pop().unwrap();
    assert_eq!(unit.id, "inc");
    assert_eq!(unit.params[0].name, "n");
    let revision = source.revision(unit.id.clone()).unwrap();
    let first = source.record(vec![unit.id.clone()]).unwrap();
    assert_eq!(first.len(), 1);
    let trace: Trace = first[0].parse().unwrap();
    assert_eq!(trace.header.unit, unit.id);
    assert_eq!(trace.header.revision, revision);
    assert_eq!(trace.header.observes, ["args_after", "stdout"]);
    assert_eq!(trace.cases[0].args[0].to_canonical(), "1");
    assert_eq!(trace.cases[0].observation.to_json()["result"]["ok"], 2);
    assert_eq!(source.record(vec![unit.id.clone()]).unwrap(), first);

    let changed = UNITS.replace(r#""ok": 2"#, r#""ok": 3"#);
    fs::write(root.join("fake/units.json"), changed).unwrap();
    let new_revision = source.revision(unit.id.clone()).unwrap();
    assert_ne!(new_revision, revision);
    let changed: Trace = source.record(vec![unit.id.clone()]).unwrap()[0]
        .parse()
        .unwrap();
    assert_eq!(changed.header.revision, new_revision);
    assert_eq!(changed.cases[0].observation.to_json()["result"]["ok"], 3);
    (unit, trace)
}

fn target_contract(target: &mut impl TargetRole, out: &Path, unit: Unit, trace: &Trace) {
    assert_eq!(
        target.identity(),
        RoleIdentity {
            plugin: "fake".into(),
            version: "0.1.0".into(),
            role: "fake-dst".into(),
            lang: "fake".into(),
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
    let stub = target.prepare(unit.id.clone()).unwrap();
    let cases = || {
        let case = &trace.cases[0];
        vec![RunCase {
            case_id: case.case_id(),
            args: case.args.clone(),
        }]
    };
    let observes = &trace.header.observes;
    let unknown = target
        .run(unit.clone(), stub.clone(), observes.clone(), cases())
        .unwrap();
    let Outcome::Error(err) = &unknown[0].observation.result else {
        panic!("missing program error")
    };
    assert_eq!(err.message.as_deref(), Some("not ported"));

    fs::write(&path, PORT).unwrap();
    assert_eq!(target.scaffold(unit.clone()).unwrap(), files);
    assert_eq!(fs::read(&path).unwrap(), PORT.as_bytes());
    let stale = target
        .run(unit.clone(), stub.clone(), observes.clone(), cases())
        .unwrap_err();
    assert!(stale.message.contains("stale target revision"));
    let revision = target.prepare(unit.id.clone()).unwrap();
    assert_ne!(revision, stub);
    assert_eq!(target.revision(unit.id.clone()).unwrap(), revision);
    let replay = target
        .run(unit.clone(), revision.clone(), observes.clone(), cases())
        .unwrap();
    assert_eq!(replay.len(), 1);
    assert_eq!(replay[0].case_id, trace.cases[0].case_id());
    assert_eq!(
        replay[0].observation.digest(),
        trace.cases[0].observation.digest()
    );
    assert!(target.check(unit.id.clone(), revision).unwrap()[0].passed);

    fs::write(
        &path,
        r#"{"unit":"inc","table":[{"args":[1],"observation":{"result":{"ok":2,"ok":3}}}]}"#,
    )
    .unwrap();
    let revision = target.prepare(unit.id.clone()).unwrap();
    let checks = target.check(unit.id, revision).unwrap();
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
fn scaffold_rejects_an_unknown_nested_type_without_writing() {
    let repo = repository();
    let plugin = plugin(repo.path());
    let out = repo.path().join("port");
    let mut target = plugin
        .target("fake-dst".into(), repo.path().to_owned(), out.clone())
        .unwrap();
    let unit = Unit::from_json(&json!({
        "id":"inc", "kind":"function", "params":[],
        "returns":{"type":"list", "items":{"type":"unknown"}}
    }))
    .unwrap();
    let err = target.scaffold(unit).unwrap_err();
    assert!(
        err.message.contains("unsupported_interface") && err.message.contains("\"unknown\""),
        "{err:?}"
    );
    assert!(!out.exists());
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
    let (unit, trace) = source_contract(&mut source, &root);
    target_contract(&mut target, &out, unit, &trace);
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
        .units
        .remove(0);
    let mut target = plugin.target("fake-dst".into(), root, out.clone()).unwrap();
    target.scaffold(unit.clone()).unwrap();
    let revision = target.prepare(unit.id.clone()).unwrap();
    let text = format!("{}null{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
    let arg: Value = text.parse().unwrap();
    let cases = vec![RunCase {
        case_id: "deep".into(),
        args: vec![arg],
    }];
    let replay = target
        .run(unit, revision, vec!["args_after".into()], cases)
        .unwrap();
    let args = replay[0].observation.after_args.as_ref().unwrap();
    assert_eq!(args[0].to_canonical(), text);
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
