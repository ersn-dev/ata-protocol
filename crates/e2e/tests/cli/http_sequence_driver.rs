//! End-to-end tests of the shipped `ata driver http-sequence` subcommand over NDJSON stdin/stdout,
//! and of `ata diff` for a migration of an HTTP service.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
};

use ata_types::json::{
    parse_strict,
    serde_json::{Value, json},
};

use super::start::Project;

const SID_A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const APP: &str = r#"
from http.server import BaseHTTPRequestHandler, HTTPServer
import json

ITEMS = {}

class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def send_json(self, status, data):
        raw = json.dumps(data).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_POST(self):
        raw = self.rfile.read(int(self.headers.get("content-length") or 0))
        item = {"id": len(ITEMS) + 1, "got": json.loads(raw) if raw else None}
        ITEMS[item["id"]] = item
        self.send_json(201, item)

    def do_GET(self):
        item = ITEMS.get(int(self.path.rsplit("/", 1)[1]))
        self.send_json(200 if item else 404, item or {"error": "none"})

server = HTTPServer(("127.0.0.1", 0), H)
print(server.server_address[1], flush=True)
server.serve_forever()
"#;

#[test]
fn http_sequence_driver_runs_scenario_and_shuts_down() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("app.py"), APP).unwrap();

    let mut child = Command::new(ata_testkit::ata_bin())
        .args(["driver", "http-sequence"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let mut rpc = |id: u64, method: &str, params: Value| -> Value {
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let reply = parse_strict(line.trim_end()).unwrap();
        assert_eq!(reply["id"], id);
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].clone()
    };

    let init = rpc(
        1,
        "initialize",
        json!({
            "protocols": ["ata-driver-sequence/0"],
            "side": "original",
            "root": dir.path().to_str().unwrap(),
            "slots": {
                "app": "app.py",
                "launch": ["python3"],
                "headers": ["content-type"],
                "observations": ["result"],
            },
            "bindings": {"files": {}, "lock_files": {}, "artifacts": {}},
        }),
    );
    assert_eq!(init["protocol"], "ata-driver-sequence/0");
    assert_eq!(init["name"], "http-sequence");
    assert_eq!(init["execution"], "sequence");

    assert_eq!(
        rpc(2, "begin", json!({"scenario_id": SID_A, "step_count": 2})),
        Value::Null
    );

    let first = rpc(
        3,
        "step",
        json!({
            "scenario_id": SID_A,
            "index": 0,
            "step": {
                "action": "request",
                "input": {"$map": [
                    ["method", "POST"],
                    ["path", "/items"],
                    ["body", {"$map": [["k", "v"]]}],
                    ["bind", {"$map": [["item", ["id"]]]}],
                ]}
            },
            "points": {"created": ["result"]},
        }),
    );
    assert_eq!(first["observations"][0]["point"], "created");
    assert_eq!(
        first["observations"][0]["observation"]["result"]["ok"]["$map"][0],
        json!(["status", 201])
    );

    let second = rpc(
        4,
        "step",
        json!({
            "scenario_id": SID_A,
            "index": 1,
            "step": {
                "action": "request",
                "input": {"$map": [
                    ["method", "GET"],
                    ["path", "/items/{item}"],
                ]}
            },
            "points": {"fetched": ["result"]},
        }),
    );
    assert_eq!(
        second["observations"][0]["observation"]["result"]["ok"]["$map"][0],
        json!(["status", 200])
    );
    assert_eq!(
        second["observations"][0]["observation"]["result"]["ok"]["$map"][2],
        json!(["body", {"$map": [["id", 1], ["got", {"$map": [["k", "v"]]}]]}])
    );

    assert_eq!(rpc(5, "shutdown", json!({})), Value::Null);
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "driver exited with {status}");
}

#[test]
fn http_sequence_subcommand_needs_no_session() {
    let output = Command::new(ata_testkit::ata_bin())
        .args(["--project", "/nonexistent", "driver", "http-sequence"])
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}

fn service_manifest() -> Value {
    let driver = |app: Value, inputs: Value| {
        json!({
            "name": "http-sequence",
            "version": "0.1.0",
            "execution": "sequence",
            "command": ["ata", "driver", "http-sequence"],
            "files": [],
            "inputs": inputs,
            "slots": {"app": app, "launch": ["python3"], "observations": ["result"]},
        })
    };
    json!({
        "schema": "urn:ata-protocol:schema:manifest:0",
        "name": "items",
        "version": "0.1.0",
        "operations": {"discover": {
            "mode": "default", "command": ["ata", "operation", "discover"],
        }},
        "sources": {"old": {
            "driver": driver(json!("service/app.py"), json!({"original_files": ["service"]})),
        }},
        "targets": {"new": {
            "prepare": {
                "mode": "default",
                "command": ["ata", "operation", "prepare"],
                "slots": {"artifacts": {"app": "app.py"}},
            },
            "driver": driver(json!({"artifact": "app"}), json!({"artifacts": ["app"]})),
        }},
        "files": {"pool": "pool.jsonl"},
        "original_files": {"service": "service/app.py"},
        "scenario_pools": {"items": "pool"},
    })
}

#[test]
fn ata_diff_compares_an_http_service_with_the_recording() {
    let project = Project::new();
    project.write("service/app.py", APP);
    project.write("tool/ata-manifest.json", &service_manifest().to_string());
    project.write("tool/pool.jsonl", "");
    let body = |title: &str, read: &str| {
        json!({
            "steps": [
                {"action": "request", "input": {"$map": [
                    ["method", "POST"],
                    ["path", "/items"],
                    ["body", {"$map": [["title", title]]}],
                    ["bind", {"$map": [["item", ["id"]]]}],
                ]}},
                {"action": "request", "input": {"$map": [["method", "GET"], ["path", read]]}},
            ],
            "points": {
                "created": {"after_step": 0, "components": ["result"]},
                "fetched": {"after_step": 1, "components": ["result"]},
            },
        })
    };
    let lines = [body("one", "/items/{item}"), body("two", "/items/99")];
    project.write("bodies.jsonl", &format!("{}\n{}\n", lines[0], lines[1]));
    let start = "start --manifest tool/ata-manifest.json --workspace port --inputs bodies.jsonl";
    project.ata(&start.split(' ').collect::<Vec<_>>(), 0);

    // There is no new service yet.
    let missing = project.message(&["diff"]);
    assert!(missing.contains("nothing was compared"), "{missing}");

    // Only the second step shows the mistake: the item was not kept.
    project.write(
        "port/app.py",
        &APP.replace("200 if item else 404", "200 if item else 500"),
    );
    let wrong = project.ata(&["diff"], 1);
    assert_eq!(
        (&wrong["same"], &wrong["different"]),
        (&json!(1), &json!(1)),
        "{wrong}"
    );
    let example = &wrong["groups"][0]["example"];
    assert_eq!(example["input"]["steps"], lines[1]["steps"], "{wrong}");
    let path = example["difference"]["path"].as_str().unwrap();
    assert!(path.starts_with("fetched:"), "{wrong}");
    assert_eq!(example["difference"]["expected"]["text"], "404", "{wrong}");
    assert_eq!(example["difference"]["actual"]["text"], "500", "{wrong}");
    let shown = project.shown(&["diff"]);
    assert!(
        shown.contains("2. request {\"method\": \"GET\", \"path\": \"/items/99\"}"),
        "{shown}"
    );

    project.write("port/app.py", APP);
    let right = project.ata(&["diff"], 0);
    assert_eq!((&right["same"], &right["groups"]), (&json!(2), &json!([])));
    let status = project.ata(&[], 0);
    assert_eq!(status["units"][0]["last_check"], Value::Null, "{status}");
}

#[cfg(unix)]
#[test]
fn http_service_example_runs_with_ata_cli() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let http_service = examples.join("http-service");
    let root = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();

    fs::create_dir_all(root.path().join("drafts")).unwrap();
    fs::copy(
        http_service.join("original/drafts_app.py"),
        root.path().join("drafts/app.py"),
    )
    .unwrap();

    let ata_cmd = |args: &[&str]| {
        let mut cmd = Command::new(ata_testkit::ata_bin());
        cmd.current_dir(root.path())
            .env("ATA_MANIFEST_PATH", &examples)
            .env("XDG_DATA_HOME", data.path())
            .env("ATA_AUTHORITY_DIR", data.path().join("authority"))
            .args(args);
        cmd
    };
    let ata_json = |args: &[&str], exit: i32| -> Value {
        let output = ata_cmd(args).arg("--json").output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(exit),
            "{args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        parse_strict(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
    };

    // `x-request-id` is random, so the first start proposes to check only its type, and records.
    let started = ata_json(
        &[
            "start",
            "--manifest",
            "http-service",
            "--workspace",
            "migrated",
        ],
        0,
    );
    assert_eq!(started["recording"]["pending"], json!([]), "{started}");
    let checked_by_type = started["proposals"][0]["match_type"].as_array().unwrap();
    // One path for each point name that the scenarios have.
    assert_eq!(checked_by_type.len(), 9, "{started}");
    assert!(
        checked_by_type.iter().all(|path| path
            .as_str()
            .is_some_and(|path| path.ends_with(r#"{"headers"}{"x-request-id"}"#))),
        "{started}"
    );

    // The full contract holds the same rules and requires the new status.
    let contract_path = http_service.join("contract.json");
    let proposed = ata_json(
        &[
            "propose",
            "drafts",
            "--contract",
            contract_path.to_str().unwrap(),
            "--reason",
            "check request ids by type and require 422 on untitled publish",
        ],
        0,
    );
    let proposal_id = proposed["proposal"]["id"].as_str().unwrap();
    let approved = ata_testkit::run_in_terminal(
        &ata_cmd(&["decide", proposal_id, "--approve"]),
        &format!("{proposal_id}\n"),
    );
    assert_eq!(approved.status.code(), Some(0), "{approved:?}");

    let target_dir = root.path().join("migrated/drafts-target");
    fs::create_dir_all(&target_dir).unwrap();
    fs::copy(http_service.join("targets/k.py"), target_dir.join("k.py")).unwrap();

    // Defective target p1 keeps returning 500 instead of the contract's 422.
    fs::copy(
        http_service.join("targets/p1.py"),
        target_dir.join("app.py"),
    )
    .unwrap();
    let failed = ata_json(&["--final", "drafts"], 1);
    assert_eq!(failed["units"][0]["event"]["passed"], false, "{failed}");
    let diffs = &failed["units"][0]["differences"];
    assert_eq!(diffs.as_array().map(Vec::len), Some(1), "{failed}");
    assert_eq!(
        diffs[0]["example"]["path"], "publish-rejected:$.result.ok{\"status\"}",
        "{failed}"
    );
    assert_eq!(diffs[0]["example"]["actual"]["text"], "500", "{failed}");

    // Matching target k satisfies all 27 outputs (13 matches, 1 must-change and 13 x-request-id
    // headers checked by type only) and passes copy_scan cleanly.
    fs::copy(http_service.join("targets/k.py"), target_dir.join("app.py")).unwrap();
    let checked = ata_json(&["--final", "drafts"], 0);
    assert_eq!(checked["end_state"], "done", "{checked}");
    let unit = &checked["units"][0];
    assert_eq!(unit["event"]["passed"], true, "{checked}");
    assert_eq!(unit["differences"], json!([]), "{checked}");
    assert_eq!(unit["outputs_matched"], 27, "{checked}");
    assert_eq!(unit["outputs_total"], 27, "{checked}");
    assert_eq!(
        unit["event"]["counts"],
        json!({"differs-as-allowed": 13, "match": 13, "meets-new-expectation": 1}),
        "{checked}"
    );
    assert_eq!(
        unit["independence"]["copy_scan"]["status"], "pass",
        "{checked}"
    );

    // Target p5 writes its ids in another format, still a string.
    fs::copy(
        http_service.join("targets/p5.py"),
        target_dir.join("app.py"),
    )
    .unwrap();
    let other_ids = ata_json(&["--final", "drafts"], 0);
    assert_eq!(other_ids["end_state"], "done", "{other_ids}");
}

#[cfg(unix)]
#[test]
fn http_service_sealed_batch_uses_valid_mutated_requests() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let http_service = examples.join("http-service");
    let tools = tempfile::tempdir().unwrap();
    let tool_dir = tools.path().join("http-service");
    let root = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();

    fs::create_dir_all(tool_dir.join("pools")).unwrap();
    for file in [
        "discover.py",
        "prepare.py",
        "contract.json",
        "pools/drafts.jsonl",
    ] {
        fs::copy(http_service.join(file), tool_dir.join(file)).unwrap();
    }
    let mut manifest =
        parse_strict(&fs::read_to_string(http_service.join("ata-manifest.json")).unwrap()).unwrap();
    manifest["targets"]["drafts"]["policy"] = json!({"sealed": {"batch_size": 12}});
    fs::write(tool_dir.join("ata-manifest.json"), manifest.to_string()).unwrap();

    fs::create_dir_all(root.path().join("drafts")).unwrap();
    fs::copy(
        http_service.join("original/drafts_app.py"),
        root.path().join("drafts/app.py"),
    )
    .unwrap();

    let ata_json = |args: &[&str], exit: i32| -> Value {
        let output = Command::new(ata_testkit::ata_bin())
            .current_dir(root.path())
            .env("ATA_MANIFEST_PATH", tools.path())
            .env("XDG_DATA_HOME", data.path())
            .env("ATA_AUTHORITY_DIR", data.path().join("authority"))
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(exit),
            "{args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        parse_strict(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
    };

    let started = ata_json(
        &[
            "start",
            "--manifest",
            "http-service",
            "--workspace",
            "migrated",
        ],
        0,
    );
    assert_eq!(started["recording"]["pending"], json!([]), "{started}");

    // Match the original's rules on `x-request-id` (checked by type), without the single-scenario
    // 500->422 rule so mutated untitled drafts match the original behavior in Phase 2.
    let mut contract =
        parse_strict(&fs::read_to_string(http_service.join("contract.json")).unwrap()).unwrap();
    contract["rules"]
        .as_object_mut()
        .unwrap()
        .remove("publish-rejected-status");
    let contract_path = root.path().join("contract.json");
    fs::write(&contract_path, contract.to_string()).unwrap();
    let proposed = ata_json(
        &[
            "propose",
            "drafts",
            "--contract",
            contract_path.to_str().unwrap(),
            "--reason",
            "check request ids by type",
        ],
        0,
    );
    let proposal_id = proposed["proposal"]["id"].as_str().unwrap();
    let approved = ata_testkit::run_in_terminal(
        &{
            let mut cmd = Command::new(ata_testkit::ata_bin());
            cmd.current_dir(root.path())
                .env("ATA_MANIFEST_PATH", tools.path())
                .env("XDG_DATA_HOME", data.path())
                .env("ATA_AUTHORITY_DIR", data.path().join("authority"))
                .args(["decide", proposal_id, "--approve"]);
            cmd
        },
        &format!("{proposal_id}\n"),
    );
    assert_eq!(approved.status.code(), Some(0), "{approved:?}");

    // Matching target service (k.py with untitled publish matching original 500) passes both
    // copy_scan and Phase 2 sealed HTTP verification.
    let target_dir = root.path().join("migrated/drafts-target");
    fs::create_dir_all(&target_dir).unwrap();
    let k_source = fs::read_to_string(http_service.join("targets/k.py")).unwrap();
    let matching_k = k_source
        .replace(
            "return 422, {\"error\": \"draft has no title\"}, ()",
            "return 500, {\"error\": \"draft has no title\"}, ()",
        )
        .replace(
            "return 404, {\"error\": \"not found\"}, ()",
            "return 404, {\"error\": \"no such draft\" if self.command == \"GET\" else \"not found\"}, ()",
        );
    fs::write(target_dir.join("app.py"), matching_k).unwrap();

    let checked = ata_json(&["--final", "drafts"], 0);
    assert_eq!(checked["end_state"], "done", "{checked}");
    let unit = &checked["units"][0];
    assert_eq!(unit["event"]["passed"], true, "{checked}");
    let revealed = unit["event"]["revealed_digest"].as_str().unwrap();
    let batch_path = root
        .path()
        .join(".ata/objects")
        .join(revealed.strip_prefix("sha256:").unwrap());
    let batch = parse_strict(&fs::read_to_string(batch_path).unwrap()).unwrap();
    let entries = batch["entries"].as_array().unwrap();
    assert!(entries.len() >= 12, "{batch}");

    // Every generated HTTP step keeps a valid HTTP verb and preserves bound `{draft}` placeholders.
    let seed_ids: std::collections::BTreeSet<String> =
        fs::read_to_string(http_service.join("pools/drafts.jsonl"))
            .unwrap()
            .lines()
            .map(|line| {
                parse_strict(line).unwrap()["scenario_id"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
    let mut mutated_count = 0usize;
    for entry in entries {
        let scenario = &entry["scenario"];
        if !seed_ids.contains(scenario["scenario_id"].as_str().unwrap()) {
            mutated_count += 1;
        }
        let steps = scenario["body"]["steps"].as_array().unwrap();
        let mut bound_draft = false;
        for step in steps {
            let map = step["input"]["$map"].as_array().unwrap();
            let field = |name: &str| map.iter().find(|pair| pair[0] == name).map(|pair| &pair[1]);
            let method = field("method").unwrap().as_str().unwrap();
            assert!(
                ["GET", "POST", "PATCH"].contains(&method),
                "unexpected mutated HTTP method {method:?} in {scenario}"
            );
            let path = field("path").unwrap().as_str().unwrap();
            assert!(
                path.starts_with("/drafts"),
                "unexpected path {path:?} in {scenario}"
            );
            if bound_draft {
                assert!(
                    path.contains("{draft}"),
                    "lost {{draft}} placeholder in {path:?}: {scenario}"
                );
            }
            if let Some(bind) = field("bind") {
                assert_eq!(
                    bind,
                    &json!({"$map": [["draft", ["id"]]]}),
                    "mutated bind declaration in {scenario}"
                );
                bound_draft = true;
            }
        }
    }
    assert!(mutated_count > 0, "expected mutated sealed HTTP scenarios");
}
