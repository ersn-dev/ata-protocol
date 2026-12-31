//! End-to-end tests for `ata add --record` (HTTP reverse proxy, `--sequence`, `--out`, live mode,
//! and CLI shim capture via `ATA_RECORD_CMD` / hidden `_record-exec`).

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    process::Stdio,
};

use ata_types::json::{
    parse_strict,
    serde_json::{self, Value, json},
};

use super::start::Project;

const HTTP_APP_OLD: &str = r#"from http.server import BaseHTTPRequestHandler, HTTPServer
import json

ITEMS = {}

class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *args):
        pass
    def send_json(self, status, data):
        raw = json.dumps(data, sort_keys=True).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)
    def do_GET(self):
        if self.path == "/items":
            self.send_json(200, {"count": len(ITEMS)})
            return
        if self.path.startswith("/items/"):
            key = self.path[len("/items/"):]
            item = ITEMS.get(key)
            if item is None:
                self.send_json(404, {"error": "missing"})
            else:
                self.send_json(200, item)
            return
        self.send_json(404, {"error": "unknown"})
    def do_POST(self):
        raw = self.rfile.read(int(self.headers.get("content-length") or 0))
        payload = json.loads(raw) if raw else {}
        item_id = str(len(ITEMS) + 1)
        item = {"id": item_id, "name": payload.get("name", "")}
        ITEMS[item_id] = item
        self.send_json(201, item)

server = HTTPServer(("127.0.0.1", 0), H)
print(server.server_address[1], flush=True)
server.serve_forever()
"#;

const HTTP_APP_NEW: &str = r#"import http.server as srv, json as js

STORE = {}

class Target(srv.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, fmt, *rest):
        return None
    def reply(self, code, obj):
        blob = js.dumps(obj, sort_keys=True).encode("utf-8")
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(blob)))
        self.end_headers()
        self.wfile.write(blob)
    def do_GET(self):
        route = self.path
        if route == "/items":
            self.reply(200, {"count": len(STORE)})
            return
        if route.startswith("/items/"):
            found = STORE.get(route.split("/", 2)[2])
            self.reply(200, found) if found is not None else self.reply(404, {"error": "missing"})
            return
        self.reply(404, {"error": "unknown"})
    def do_POST(self):
        n = int(self.headers.get("content-length", "0"))
        body = js.loads(self.rfile.read(n).decode("utf-8")) if n else {}
        next_id = str(len(STORE) + 1)
        entry = {"id": next_id, "name": body.get("name", "")}
        STORE[next_id] = entry
        self.reply(201, entry)

httpd = srv.HTTPServer(("127.0.0.1", 0), Target)
print(httpd.server_address[1], flush=True)
httpd.serve_forever()
"#;

fn setup_http_project() -> Project {
    let project = Project::new();
    project.write("orig/app.py", HTTP_APP_OLD);
    project.write("port/app.py", HTTP_APP_NEW);
    project.write(
        "tool/ata-manifest.json",
        &serde_json::to_string_pretty(&json!({
            "schema": "urn:ata-protocol:schema:manifest:0",
            "name": "http-record-test",
            "version": "0.1.0",
            "operations": {
                "discover": {
                    "mode": "own",
                    "command": ["ata", "operation", "discover"]
                }
            },
            "sources": {
                "http": {
                    "driver": {
                        "name": "http-sequence",
                        "version": "0.1.0",
                        "execution": "sequence",
                        "command": ["ata", "driver", "http-sequence"],
                        "files": [],
                        "slots": {
                            "app": "orig/app.py",
                            "launch": ["python3"],
                            "headers": ["content-type"],
                            "observations": ["result"]
                        },
                        "env": {"PYTHONDONTWRITEBYTECODE": "1"}
                    }
                }
            },
            "targets": {
                "port": {
                    "prepare": {
                        "mode": "own",
                        "command": ["ata", "operation", "prepare"],
                        "slots": {"artifacts": {"app": "app.py"}}
                    },
                    "driver": {
                        "name": "http-sequence",
                        "version": "0.1.0",
                        "execution": "sequence",
                        "command": ["ata", "driver", "http-sequence"],
                        "files": [],
                        "slots": {
                            "app": "app.py",
                            "launch": ["python3"],
                            "headers": ["content-type"],
                            "observations": ["result"]
                        },
                        "env": {"PYTHONDONTWRITEBYTECODE": "1"}
                    }
                }
            },
            "files": {
                "api-pool": "pool.jsonl"
            },
            "original_files": {
                "orig-app": "orig/app.py"
            },
            "scenario_pools": {
                "api": "api-pool"
            }
        }))
        .unwrap(),
    );
    project.write("tool/pool.jsonl", "");
    project.write(
        "seed.jsonl",
        &(json!({
            "steps": [{
                "action": "request",
                "input": {"$map": [["method", "GET"], ["path", "/items"]]}
            }],
            "points": {"done": {"after_step": 0, "components": ["result"]}}
        })
        .to_string()
            + "\n"),
    );
    project.ata(
        &[
            "start",
            "--manifest",
            "tool/ata-manifest.json",
            "--workspace",
            "port",
            "--inputs",
            "seed.jsonl",
        ],
        0,
    );
    project
}

fn ata_json(project: &Project, args: &[&str], expected_code: i32) -> Value {
    let output = project.command(args).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(expected_code),
        "args={args:?}\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    parse_strict(&String::from_utf8(output.stdout).unwrap()).unwrap()
}

#[test]
fn http_record_oneshot_out_and_sequence_capture() {
    let project = setup_http_project();

    // 1. One-shot direct capture: 4 requests (1 duplicate + 1 already recorded) -> 2 new inputs.
    project.write(
        "client.py",
        r#"import json, os, urllib.request, urllib.error
base = os.environ["ATA_RECORD_URL"]
urllib.request.urlopen(base + "/items").read()
urllib.request.urlopen(base + "/items").read()
req = urllib.request.Request(
    base + "/items",
    data=json.dumps({"name": "alpha"}).encode(),
    headers={"Content-Type": "application/json", "X-Custom": "demo"},
    method="POST",
)
assert urllib.request.urlopen(req).status == 201
try:
    urllib.request.urlopen(base + "/items/99")
except urllib.error.HTTPError as e:
    assert e.code == 404
"#,
    );
    let recorded = ata_json(
        &project,
        &["add", "--record", "--json", "--", "python3", "client.py"],
        0,
    );
    assert_eq!(recorded["part"], "api", "{recorded}");
    assert_eq!(recorded["added"], 2, "{recorded}");
    assert_eq!(recorded["known"], 1, "{recorded}");

    // 2. Inspect-before-add with `--out FILE` does not touch migration state until `ata add FILE`.
    project.write(
        "client2.py",
        r#"import json, os, urllib.request
base = os.environ["ATA_RECORD_URL"]
req = urllib.request.Request(
    base + "/items",
    data=json.dumps({"name": "beta"}).encode(),
    headers={"Content-Type": "application/json"},
    method="POST",
)
assert urllib.request.urlopen(req).status == 201
assert urllib.request.urlopen(req).status == 201
"#,
    );
    let before_count = project.ata(&["inputs"], 0)["units"][0]["inputs"]
        .as_array()
        .unwrap()
        .len();
    let written = ata_json(
        &project,
        &[
            "add",
            "--record",
            "--json",
            "--out",
            "captured.jsonl",
            "--",
            "python3",
            "client2.py",
        ],
        0,
    );
    assert_eq!(written["captured"], 2, "{written}");
    assert_eq!(written["unique"], 1, "{written}");
    assert_eq!(written["repeated"], 1, "{written}");
    let after_out_count = project.ata(&["inputs"], 0)["units"][0]["inputs"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(before_count, after_out_count);

    let file_lines: Vec<Value> = project
        .read("captured.jsonl")
        .lines()
        .map(|l| parse_strict(l).unwrap())
        .collect();
    assert_eq!(file_lines.len(), 1);
    assert_eq!(file_lines[0]["steps"][0]["action"], "request");
    let added_file = project.ata(&["add", "captured.jsonl"], 0);
    assert_eq!(added_file["added"], 1, "{added_file}");

    // 3. `--sequence` combines a stateful CRUD flow (`POST` -> `GET /items/1`) into one 2-step
    //    scenario that replays cleanly against a fresh server in `ata diff`.
    project.write(
        "crud.py",
        r#"import json, os, urllib.request
base = os.environ["ATA_RECORD_URL"]
req = urllib.request.Request(
    base + "/items",
    data=json.dumps({"name": "seq-item"}).encode(),
    headers={"Content-Type": "application/json"},
    method="POST",
)
created = json.loads(urllib.request.urlopen(req).read())
assert created["id"] == "1"
fetched = json.loads(urllib.request.urlopen(base + "/items/1").read())
assert fetched["name"] == "seq-item"
"#,
    );
    let seq = ata_json(
        &project,
        &[
            "add",
            "--record",
            "--sequence",
            "--json",
            "--",
            "python3",
            "crud.py",
        ],
        0,
    );
    assert_eq!(seq["added"], 1, "{seq}");

    // Verify all captured scenarios (including the 2-step sequence) compare cleanly.
    let diff = project.ata(&["diff"], 0);
    assert_eq!(diff["different"], 0, "{diff}");
    assert_eq!(diff["same"], 5, "{diff}");
}

#[test]
fn http_record_live_mode_stops_cleanly_on_stdin_eof() {
    let project = setup_http_project();

    let mut child = project
        .command(&["add", "--record", "--out", "live.jsonl"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stderr = child.stderr.take().unwrap();
    let mut reader = BufReader::new(stderr);
    let mut first_line = String::new();
    reader.read_line(&mut first_line).unwrap();
    let url_start = first_line
        .find("http://127.0.0.1:")
        .unwrap_or_else(|| panic!("expected proxy URL on stderr, got: {first_line:?}"));
    let addr = first_line[url_start + "http://".len()..]
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned();

    // Send 2 requests (1 duplicate) to the live proxy, then close stdin to stop cleanly.
    for _ in 0..2 {
        let mut stream = TcpStream::connect(&addr).unwrap();
        stream
            .write_all(b"GET /items HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    }

    drop(child.stdin.take());
    let status = child.wait().unwrap();
    assert!(status.success(), "live record exited with {status}");

    let captured = project.read("live.jsonl");
    let lines: Vec<&str> = captured.lines().collect();
    assert_eq!(lines.len(), 1, "expected 1 deduplicated line: {captured}");
    let body = parse_strict(lines[0]).unwrap();
    assert_eq!(body["steps"][0]["action"], "request");
}

const CLI_OLD: &str = r#"import os, sys
data = sys.stdin.read()
mode = os.environ.get("MODE", "")
print(f"args={sys.argv[1:]}|stdin={data}|mode={mode}")
"#;

const CLI_NEW: &str = r#"from os import environ
from sys import argv, stdin
text = stdin.read()
m = environ.get("MODE", "")
print("args=" + repr(argv[1:]) + "|stdin=" + text + "|mode=" + m)
"#;

#[test]
fn cli_record_oneshot_captures_args_stdin_env_and_global_flags() {
    let project = Project::new();
    project.write("src/old.py", CLI_OLD);
    project.write("port/new.py", CLI_NEW);
    project.write("inputs.jsonl", "{\"args\":[\"seed\"]}\n");
    project.start(&[], 0);

    project.write(
        "run_tests.py",
        r#"import os, subprocess
cmd = os.environ["ATA_RECORD_CMD"]
# 1. Duplicate calls deduplicate to 1.
for _ in range(2):
    r = subprocess.run([cmd, "hello", "42"], capture_output=True, text=True, check=True)
    assert "['hello', '42']" in r.stdout, r.stdout
# 2. Global-looking flags (`--json`, `--help`, `--project`) pass through untouched.
r = subprocess.run([cmd, "--json", "--help", "--project", "x"], capture_output=True, text=True, check=True)
assert "['--json', '--help', '--project', 'x']" in r.stdout, r.stdout
# 3. Stdin + added env var are captured.
env = dict(os.environ, MODE="fast")
r = subprocess.run([cmd, "pipe"], input="line1\n", env=env, capture_output=True, text=True, check=True)
assert "stdin=line1\n|mode=fast" in r.stdout, r.stdout
"#,
    );

    // Direct recording via `ata add --record`.
    let recorded = ata_json(
        &project,
        &["add", "--record", "--json", "--", "python3", "run_tests.py"],
        0,
    );
    assert_eq!(recorded["part"], "main", "{recorded}");
    assert_eq!(recorded["added"], 3, "{recorded}");

    let inputs = project.ata(&["inputs"], 0);
    assert_eq!(inputs["units"][0]["inputs"].as_array().unwrap().len(), 4);

    // `--out FILE` writes deduplicated lines without modifying migration state.
    let out = ata_json(
        &project,
        &[
            "add",
            "--record",
            "--json",
            "--out",
            "cli.jsonl",
            "--",
            "python3",
            "run_tests.py",
        ],
        0,
    );
    assert_eq!(out["captured"], 4, "{out}");
    assert_eq!(out["unique"], 3, "{out}");
    assert_eq!(out["repeated"], 1, "{out}");

    let diff = project.ata(&["diff", "--extra", "0"], 0);
    assert_eq!(diff["different"], 0, "{diff}");
    assert_eq!(diff["same"], 4, "{diff}");
}
