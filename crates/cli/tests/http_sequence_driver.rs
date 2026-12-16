//! End-to-end tests of the shipped `ata driver http-sequence` subcommand over NDJSON stdin/stdout.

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

    let mut child = Command::new(env!("CARGO_BIN_EXE_ata"))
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
    let output = Command::new(env!("CARGO_BIN_EXE_ata"))
        .args(["--project", "/nonexistent", "driver", "http-sequence"])
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}
