use std::{fs, io::Cursor, sync::mpsc, time::Instant};

use ata_types::json::serde_json::json;
use tempfile::TempDir;

use super::{
    super::rpc::SESSION_STATE,
    app::{parse_port_line, read_app_stdout},
    *,
};

const SID_A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SID_B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

const APP: &str = r#"
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import time

ITEMS = {}

class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def send(self, status, data, kind="application/json"):
        raw = data if isinstance(data, bytes) else json.dumps(data).encode()
        self.send_response(status)
        self.send_header("content-type", kind)
        self.send_header("content-length", str(len(raw)))
        self.send_header("x-trace", "t")
        self.send_header("set-cookie", "a=1")
        self.send_header("set-cookie", "b=2")
        self.end_headers()
        self.wfile.write(raw)

    def do_POST(self):
        raw = self.rfile.read(int(self.headers.get("content-length") or 0))
        if self.path == "/raw":
            self.send(200, raw, "application/octet-stream")
            return
        item = {"id": len(ITEMS) + 1, "got": json.loads(raw) if raw else None,
                "type": self.headers.get("content-type"), "x": 1.5}
        ITEMS[item["id"]] = item
        self.send(201, item)

    def do_GET(self):
        if self.path == "/text":
            return self.send(200, b"plain", "text/plain")
        if self.path == "/drop":
            self.close_connection = True
            return
        if self.path == "/wide":
            return self.send(200, b'{"n":1e300,"z":-0}')
        if self.path == "/chunked":
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("transfer-encoding", "chunked")
            self.end_headers()
            for chunk in (b'{"ok":', b'true}'):
                self.wfile.write(f"{len(chunk):x}\r\n".encode() + chunk + b"\r\n")
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
            return
        if self.path == "/drip":
            self.send_response(200)
            self.send_header("content-length", "100")
            self.end_headers()
            for _ in range(100):
                self.wfile.write(b".")
                self.wfile.flush()
                time.sleep(0.02)
            return
        item = ITEMS.get(int(self.path.rsplit("/", 1)[1]))
        self.send(200 if item else 404, item or {"error": "none"})

server = HTTPServer(("127.0.0.1", 0), H)
print(server.server_address[1], flush=True)
server.serve_forever()
"#;

struct Session {
    driver: Driver,
    root: TempDir,
    id: u64,
}

impl Session {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("app.py"), APP).unwrap();
        fs::write(
            root.path().join("silent.py"),
            "print('not a port', flush=True)\n",
        )
        .unwrap();
        Self {
            driver: Driver::default(),
            root,
            id: 0,
        }
    }

    fn send(&mut self, method: &str, params: Json) -> Json {
        self.id += 1;
        let req = json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params});
        let reply = self.driver.handle(req.to_string().as_bytes()).unwrap();
        let reply = parse_strict(&reply).unwrap();
        assert_eq!(reply["id"], self.id);
        reply
    }

    fn call(&mut self, method: &str, params: Json) -> Json {
        let reply = self.send(method, params);
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].clone()
    }

    fn initialize(&mut self, extra_slots: Json) -> Json {
        let mut slots = json!({
            "app": "app.py",
            "launch": ["python3"],
            "headers": ["content-type", "set-cookie"],
            "observations": ["result"],
        });
        for (k, v) in extra_slots.as_object().unwrap() {
            slots[k] = v.clone();
        }
        self.send(
            "initialize",
            json!({
                "protocols": ["ata-driver-batch/0", "ata-driver-sequence/0"],
                "side": "target",
                "root": self.root.path().to_str().unwrap(),
                "slots": slots,
                "bindings": {"files": {}, "lock_files": {}, "artifacts": {}},
            }),
        )
    }

    fn step(&mut self, sid: &str, index: u64, step: Json, points: Json) -> Json {
        self.call(
            "step",
            json!({"scenario_id": sid, "index": index, "step": step, "points": points}),
        )
    }
}

fn adr_value(v: Json) -> Json {
    match v {
        Json::Object(map) => {
            let entries: Vec<Json> = map
                .into_iter()
                .map(|(k, v)| json!([k, adr_value(v)]))
                .collect();
            json!({"$map": entries})
        }
        Json::Array(items) => Json::Array(items.into_iter().map(adr_value).collect()),
        other => other,
    }
}

fn request(method: &str, path: &str, extra: &[(&str, Json)]) -> Json {
    let mut entries = vec![json!(["method", method]), json!(["path", path])];
    for (k, v) in extra {
        entries.push(json!([k, v]));
    }
    json!({"action": "request", "input": {"$map": entries}})
}

fn result_parts(observation: &Json) -> (i64, BTreeMap<String, String>, Json) {
    let map = observation["result"]["ok"]["$map"].as_array().unwrap();
    let mut status = 0;
    let mut headers = BTreeMap::new();
    let mut body = Json::Null;
    for pair in map {
        let arr = pair.as_array().unwrap();
        match arr[0].as_str().unwrap() {
            "status" => status = arr[1].as_i64().unwrap(),
            "headers" => {
                for hp in arr[1]["$map"].as_array().unwrap() {
                    let h = hp.as_array().unwrap();
                    headers.insert(
                        h[0].as_str().unwrap().to_owned(),
                        h[1].as_str().unwrap().to_owned(),
                    );
                }
            }
            "body" => body = arr[1].clone(),
            other => panic!("unexpected result key {other}"),
        }
    }
    (status, headers, body)
}

#[test]
fn silent_and_partial_port_apps_time_out_and_are_reaped() {
    let root = tempfile::tempdir().unwrap();
    for setup in ["", "print(12345, end='', flush=True)"] {
        let code = format!("{setup}\nimport time; time.sleep(4)");
        let argv = vec![
            OsString::from("python3"),
            OsString::from("-c"),
            OsString::from(code),
        ];
        let started = Instant::now();
        let err = App::start(&argv, root.path(), Duration::from_millis(200))
            .err()
            .expect("expected startup timeout");
        assert!(
            err.0.contains("did not report its port within"),
            "{}",
            err.0
        );
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}

#[test]
fn read_app_stdout_forwards_post_ready_diagnostics() {
    let input = b"12345\napp diagnostic";
    let (tx, rx) = mpsc::sync_channel(1);
    let mut diag = Vec::new();
    read_app_stdout(Cursor::new(input), tx, &mut diag);
    let line = rx.recv().unwrap();
    assert_eq!(parse_port_line(&line), Some(12345));
    assert_eq!(diag, b"app diagnostic");
}

#[test]
fn negotiates_sequence_protocol_and_rejects_second_init() {
    let mut session = Session::new();
    let reply = session.initialize(json!({}))["result"].clone();
    assert_eq!(
        reply,
        json!({
            "protocol": "ata-driver-sequence/0",
            "name": "http-sequence",
            "version": "0.1.0",
            "execution": "sequence",
            "observations": ["result"],
        })
    );
    assert_eq!(
        session.send("initialize", json!({}))["error"]["code"],
        SESSION_STATE
    );
}

#[test]
fn refuses_bad_initialize_and_supports_binding_refs_and_app_placeholder() {
    let mut session = Session::new();
    let root_str = session.root.path().to_str().unwrap().to_owned();
    let app_abs = session.root.path().join("app.py");
    for (protocols, slots) in [
        (json!(["ata-driver-batch/0"]), json!({"app": "app.py"})),
        (
            json!(["ata-driver-sequence/0"]),
            json!({"app": "/abs/app.py"}),
        ),
        (
            json!(["ata-driver-sequence/0"]),
            json!({"app": "app.py", "headers": ["Content-Type"]}),
        ),
        (
            json!(["ata-driver-sequence/0"]),
            json!({"app": "app.py", "observations": ["stdout"]}),
        ),
        (
            json!(["ata-driver-sequence/0"]),
            json!({"app": "app.py", "unknown": 1}),
        ),
        (
            json!(["ata-driver-sequence/0"]),
            json!({"app": {"file": "missing"}}),
        ),
        (
            json!(["ata-driver-sequence/0"]),
            json!({"app": "app.py", "launch": [{"artifact": "missing"}]}),
        ),
    ] {
        let reply = session.send(
            "initialize",
            json!({
                "protocols": protocols,
                "side": "target",
                "root": root_str,
                "slots": slots,
                "bindings": {"files": {}, "lock_files": {}, "artifacts": {}},
            }),
        );
        assert!(reply.get("error").is_some(), "{slots}: {reply}");
    }

    // Binding reference in `app` + `{app}` placeholder in `launch`.
    let reply = session.send(
        "initialize",
        json!({
            "protocols": ["ata-driver-sequence/0"],
            "side": "target",
            "root": root_str,
            "slots": {
                "app": {"artifact": "svc"},
                "launch": ["python3", "-u", "{app}"],
            },
            "bindings": {
                "files": {},
                "lock_files": {},
                "artifacts": {"svc": app_abs.to_str().unwrap()},
            },
        }),
    );
    assert!(reply.get("error").is_none(), "{reply}");
    let config = session.driver.config.as_ref().unwrap();
    assert_eq!(
        config.argv,
        vec![
            OsString::from("python3"),
            OsString::from("-u"),
            app_abs.into_os_string(),
        ]
    );
}

#[test]
fn keeps_state_between_steps_and_captures_declared_points() {
    let mut session = Session::new();
    session.initialize(json!({}));
    assert_eq!(
        session.call("begin", json!({"scenario_id": SID_A, "step_count": 3})),
        Json::Null
    );
    let first = session.step(
        SID_A,
        0,
        request(
            "POST",
            "/items",
            &[
                ("body", adr_value(json!({"n": 1}))),
                ("bind", adr_value(json!({"item": ["id"]}))),
            ],
        ),
        json!({"made": ["result"], "made-again": ["result"]}),
    );
    let obs = first["observations"].as_array().unwrap();
    let points: Vec<&str> = obs.iter().map(|r| r["point"].as_str().unwrap()).collect();
    assert_eq!(points, vec!["made", "made-again"]);
    let record = &obs[0];
    assert_eq!(record["schema"], SCHEMA);
    let (status, headers, body) = result_parts(&record["observation"]);
    assert_eq!(status, 201);
    assert_eq!(headers.get("content-type").unwrap(), "application/json");
    assert_eq!(headers.get("set-cookie").unwrap(), "a=1, b=2");
    assert!(!headers.contains_key("x-trace"));
    assert_eq!(
        body,
        json!({"$map": [
            ["id", 1],
            ["got", {"$map": [["n", 1]]}],
            ["type", "application/json"],
            ["x", {"$float": 1.5}],
        ]})
    );

    assert_eq!(
        session.step(SID_A, 1, request("POST", "/items", &[]), json!({})),
        json!({"observations": []})
    );
    let last = session.step(
        SID_A,
        2,
        request("GET", "/items/{item}", &[]),
        json!({"read": ["result"]}),
    );
    let (_, _, last_body) = result_parts(&last["observations"][0]["observation"]);
    assert_eq!(last_body["$map"][0], json!(["id", 1]));
}

#[test]
fn resets_state_between_scenarios() {
    let mut session = Session::new();
    session.initialize(json!({}));
    for sid in [SID_A, SID_B] {
        session.call("begin", json!({"scenario_id": sid, "step_count": 2}));
        session.step(sid, 0, request("POST", "/items", &[]), json!({}));
        let reply = session.step(
            sid,
            1,
            request("GET", "/items/2", &[]),
            json!({"p": ["result"]}),
        );
        let (status, _, _) = result_parts(&reply["observations"][0]["observation"]);
        assert_eq!(status, 404);
    }
}

#[test]
fn non_json_raw_bytes_and_chunked_bodies() {
    let mut session = Session::new();
    session.initialize(json!({}));
    session.call("begin", json!({"scenario_id": SID_A, "step_count": 3}));
    let text_reply = session.step(
        SID_A,
        0,
        request("GET", "/text", &[]),
        json!({"p": ["result"]}),
    );
    let (_, _, body) = result_parts(&text_reply["observations"][0]["observation"]);
    assert_eq!(body, json!({"$bytes": "cGxhaW4="}));

    let chunked_reply = session.step(
        SID_A,
        1,
        request("GET", "/chunked", &[]),
        json!({"p": ["result"]}),
    );
    let (status, _, body) = result_parts(&chunked_reply["observations"][0]["observation"]);
    assert_eq!(status, 200);
    assert_eq!(body, json!({"$map": [["ok", true]]}));

    let raw_reply = session.step(
        SID_A,
        2,
        request("POST", "/raw", &[("body", json!({"$bytes": "aGk="}))]),
        json!({"p": ["result"]}),
    );
    let (_, _, body) = result_parts(&raw_reply["observations"][0]["observation"]);
    assert_eq!(body, json!({"$bytes": "aGk="}));
}

#[test]
fn float_in_step_metadata_is_rejected_and_wide_json_body_is_preserved() {
    let mut session = Session::new();
    session.initialize(json!({}));
    let step = request("GET", "/wide", &[]);
    let mut bad_step = step.clone();
    bad_step["x-test"] = json!({"nested": [{"$float": 1e300}]});

    session.call("begin", json!({"scenario_id": SID_A, "step_count": 1}));
    let bad = session.step(SID_A, 0, bad_step, json!({}));
    assert!(
        bad["failure"]["reason"].is_string(),
        "expected failure: {bad}"
    );

    session.call("begin", json!({"scenario_id": SID_A, "step_count": 1}));
    let good = session.step(SID_A, 0, step, json!({"p": ["result"]}));
    let (_, _, body) = result_parts(&good["observations"][0]["observation"]);
    assert_eq!(
        body,
        json!({"$map": [["n", {"$float": 1e300}], ["z", {"$float": "-0"}]]})
    );
}

#[test]
fn slow_drip_cannot_extend_request_deadline() {
    let mut session = Session::new();
    session.initialize(json!({"timeout_seconds": 0.8}));
    session.call("begin", json!({"scenario_id": SID_A, "step_count": 2}));
    session.step(SID_A, 0, request("GET", "/wide", &[]), json!({}));
    let reply = session.step(
        SID_A,
        1,
        request("GET", "/drip", &[]),
        json!({"p": ["result"]}),
    );
    let reason = reply["failure"]["reason"].as_str().unwrap();
    assert!(
        reason.contains("GET /drip: HTTP request deadline exceeded"),
        "{reason}"
    );
}

#[test]
fn scenario_failures_end_the_scenario() {
    let mut session = Session::new();
    session.initialize(json!({}));
    for (step, expected) in [
        (request("GET", "/drop", &[]), "/drop"),
        (json!({"action": "call", "input": 1}), "unknown action"),
        (request("GET", "/items/{nope}", &[]), "unbound variable"),
        (request("get", "/items/1", &[]), "method"),
    ] {
        session.call("begin", json!({"scenario_id": SID_A, "step_count": 2}));
        let reply = session.step(SID_A, 0, step.clone(), json!({"p": ["result"]}));
        let reason = reply["failure"]["reason"].as_str().unwrap();
        assert!(reason.contains(expected), "{reason}");
        assert_eq!(
            session.send(
                "step",
                json!({"scenario_id": SID_A, "index": 1, "step": step, "points": {}})
            )["error"]["code"],
            SESSION_STATE
        );
    }

    session.call("begin", json!({"scenario_id": SID_A, "step_count": 1}));
    let reply = session.step(
        SID_A,
        0,
        request("GET", "/items/1", &[]),
        json!({"p": ["stdout"]}),
    );
    assert!(
        reply["failure"]["reason"]
            .as_str()
            .unwrap()
            .contains("unsupported component")
    );
}

#[test]
fn app_without_port_line_fails_the_scenario() {
    let mut session = Session::new();
    session.initialize(json!({"app": "silent.py"}));
    session.call("begin", json!({"scenario_id": SID_A, "step_count": 1}));
    let reply = session.step(SID_A, 0, request("GET", "/x", &[]), json!({}));
    assert!(
        reply["failure"]["reason"]
            .as_str()
            .unwrap()
            .contains("did not report its port")
    );
}

#[test]
fn protocol_order_errors_and_shutdown() {
    let mut session = Session::new();
    assert_eq!(
        session.send("begin", json!({"scenario_id": SID_A, "step_count": 1}))["error"]["code"],
        SESSION_STATE
    );
    session.initialize(json!({}));
    assert_eq!(
        session.send(
            "step",
            json!({"scenario_id": SID_A, "index": 0, "step": request("GET", "/x", &[]), "points": {}})
        )["error"]["code"],
        SESSION_STATE
    );
    assert!(
        session
            .send("begin", json!({"scenario_id": SID_A, "step_count": 0}))
            .get("error")
            .is_some()
    );
    session.call("begin", json!({"scenario_id": SID_A, "step_count": 2}));
    assert_eq!(
        session.send("begin", json!({"scenario_id": SID_B, "step_count": 1}))["error"]["code"],
        SESSION_STATE
    );
    assert_eq!(
        session.send(
            "step",
            json!({"scenario_id": SID_A, "index": 1, "step": request("GET", "/x", &[]), "points": {}})
        )["error"]["code"],
        SESSION_STATE
    );
    assert_eq!(
        session.send(
            "step",
            json!({"scenario_id": SID_B, "index": 0, "step": request("GET", "/x", &[]), "points": {}})
        )["error"]["code"],
        SESSION_STATE
    );
    assert_eq!(session.call("shutdown", json!({})), Json::Null);
    assert!(session.driver.finished);
    assert!(session.driver.active.is_none());
}
