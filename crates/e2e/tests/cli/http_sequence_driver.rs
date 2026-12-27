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
    project.write("tool/ata-tool.json", &service_manifest().to_string());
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
    let start = "start --manifest tool/ata-tool.json --workspace port --inputs bodies.jsonl";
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
