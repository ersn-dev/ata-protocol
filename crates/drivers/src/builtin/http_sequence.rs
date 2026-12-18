//! Shipped stepwise HTTP driver: `ata-driver-sequence/0` over NDJSON JSON-RPC 2.0 on
//! stdin/stdout.
//!
//! Each scenario runs against a fresh app process started lazily at step 0 and stopped after the
//! last step, on a scenario failure, or on `shutdown`, so no state survives between scenarios.
//!
//! - this module: the JSON-RPC session (`initialize`, `begin`, `step`, `shutdown`) and the
//!   per-scenario state.
//! - `slots`: the `initialize` bindings and slots.
//! - `step`: `request` step decoding, JSON body encoding and placeholder substitution.
//! - `app`: the per-scenario app process and its readiness.
//! - `http`: the HTTP/1.1 client against the app.
//! - `body`: response body decoding, binding lookups and ADR-015 conversion.

mod app;
mod body;
mod http;
mod slots;
mod step;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use ata_types::{
    json::serde_json::{Map, Value as Json, json},
    scenario::SCHEMA,
    value::{Data, Value},
};

use self::{
    app::App,
    body::{BodyValue, decode_body},
    slots::{
        Bindings, read_headers_slot, read_observations_slot, read_timeout_slot, resolve_app,
        resolve_launch,
    },
    step::{BodyInput, RequestInput, substitute_placeholders},
};
use crate::rpc::{
    self, Handler, MAX_SAFE_INT, METHOD_NOT_FOUND, Rpc, SESSION_STATE, check_members, is_digest,
    read_points,
};

const PROTOCOL: &str = "ata-driver-sequence/0";
const NAME: &str = "http-sequence";
const VERSION: &str = "0.1.0";
const COMPONENTS: [&str; 1] = ["result"];
const SLOTS: [&str; 5] = [
    "app",
    "launch",
    "headers",
    "timeout_seconds",
    "observations",
];
const ACTION: &str = "request";

/// Serve one `http-sequence` driver session: one request per line in, one reply per line out.
/// Returns whether the session ended with `shutdown`.
pub fn serve(input: impl BufRead, output: impl Write) -> io::Result<bool> {
    rpc::serve::<Driver>(input, output)
}

#[derive(Debug)]
struct ScenarioFailure(String);

impl ScenarioFailure {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

#[derive(Default)]
struct Driver {
    config: Option<Config>,
    active: Option<Active>,
    finished: bool,
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.end();
    }
}

#[derive(Debug)]
struct Config {
    argv: Vec<OsString>,
    cwd: PathBuf,
    headers: Vec<String>,
    timeout: Duration,
}

struct Active {
    scenario_id: String,
    step_count: u64,
    next: u64,
    app: Option<App>,
    variables: BTreeMap<String, String>,
}

impl Handler for Driver {
    fn dispatch(&mut self, method: &str, params: &Map<String, Json>) -> Result<Json, Rpc> {
        match method {
            "initialize" => self.initialize(params),
            "shutdown" => self.shutdown(params),
            "begin" => {
                if self.config.is_none() {
                    return Err(Rpc::new(SESSION_STATE, "not initialized"));
                }
                self.begin(params)
            }
            "step" => {
                if self.config.is_none() {
                    return Err(Rpc::new(SESSION_STATE, "not initialized"));
                }
                self.step(params)
            }
            _ => Err(Rpc::new(
                METHOD_NOT_FOUND,
                format!("unknown method {method:?}"),
            )),
        }
    }

    fn finished(&self) -> bool {
        self.finished
    }

    fn close(&mut self) {
        self.end();
    }
}

impl Driver {
    fn initialize(&mut self, params: &Map<String, Json>) -> Result<Json, Rpc> {
        if self.config.is_some() {
            return Err(Rpc::new(SESSION_STATE, "already initialized"));
        }
        check_members(
            params,
            &["protocols", "side", "root", "slots", "bindings"],
            "initialize",
        )
        .map_err(Rpc::params)?;
        let offered = params
            .get("protocols")
            .and_then(Json::as_array)
            .ok_or_else(|| Rpc::params(format!("protocols must include {PROTOCOL}")))?;
        if !offered.iter().any(|p| p.as_str() == Some(PROTOCOL)) {
            return Err(Rpc::params(format!("protocols must include {PROTOCOL}")));
        }
        if !matches!(
            params.get("side").and_then(Json::as_str),
            Some("original" | "target")
        ) {
            return Err(Rpc::params("side must be original or target"));
        }
        let root = params
            .get("root")
            .and_then(Json::as_str)
            .map(Path::new)
            .filter(|root| root.is_absolute() && root.is_dir())
            .ok_or_else(|| Rpc::params("root must be an absolute directory"))?;
        let slots = params
            .get("slots")
            .and_then(Json::as_object)
            .ok_or_else(|| Rpc::params("slots must be an object"))?;
        check_members(slots, &SLOTS, "slot").map_err(Rpc::params)?;
        let bindings = Bindings::read(params.get("bindings")).map_err(Rpc::params)?;

        let app_path = resolve_app(slots.get("app"), root, &bindings)?;
        let launch = resolve_launch(slots.get("launch"), &app_path, &bindings)?;
        let headers = read_headers_slot(slots.get("headers")).map_err(Rpc::params)?;
        let timeout = read_timeout_slot(slots.get("timeout_seconds")).map_err(Rpc::params)?;
        read_observations_slot(slots.get("observations")).map_err(Rpc::params)?;

        let cwd = app_path.parent().unwrap_or(root).to_path_buf();
        self.config = Some(Config {
            argv: launch,
            cwd,
            headers,
            timeout,
        });
        Ok(json!({
            "protocol": PROTOCOL,
            "name": NAME,
            "version": VERSION,
            "execution": "sequence",
            "observations": COMPONENTS,
        }))
    }

    fn begin(&mut self, params: &Map<String, Json>) -> Result<Json, Rpc> {
        if let Some(active) = &self.active {
            return Err(Rpc::new(
                SESSION_STATE,
                format!("scenario {} is still active", active.scenario_id),
            ));
        }
        check_members(params, &["scenario_id", "step_count"], "begin").map_err(Rpc::params)?;
        let scenario_id = params
            .get("scenario_id")
            .and_then(Json::as_str)
            .filter(|id| is_digest(id))
            .ok_or_else(|| {
                Rpc::params("scenario_id must be sha256: plus 64 lowercase hex digits")
            })?;
        let step_count = params
            .get("step_count")
            .and_then(as_positive_safe_u64)
            .ok_or_else(|| Rpc::params("step_count must be a positive integer"))?;
        self.active = Some(Active {
            scenario_id: scenario_id.to_owned(),
            step_count,
            next: 0,
            app: None,
            variables: BTreeMap::new(),
        });
        Ok(Json::Null)
    }

    fn step(&mut self, params: &Map<String, Json>) -> Result<Json, Rpc> {
        let Some(active) = self.active.as_ref() else {
            return Err(Rpc::new(SESSION_STATE, "no active scenario"));
        };
        check_members(params, &["scenario_id", "index", "step", "points"], "step")
            .map_err(Rpc::params)?;
        let sid = params.get("scenario_id").and_then(Json::as_str);
        if sid != Some(active.scenario_id.as_str()) {
            return Err(Rpc::new(
                SESSION_STATE,
                format!(
                    "step for {:?} while {} is active",
                    params.get("scenario_id"),
                    active.scenario_id
                ),
            ));
        }
        let index = params.get("index").and_then(as_nonneg_safe_u64);
        if index != Some(active.next) {
            return Err(Rpc::new(
                SESSION_STATE,
                format!(
                    "expected step index {}, got {:?}",
                    active.next,
                    params.get("index")
                ),
            ));
        }
        let points = read_points(params.get("points")).map_err(Rpc::params)?;
        let step = params
            .get("step")
            .ok_or_else(|| Rpc::params("step requires a step"))?;
        let scenario_id = active.scenario_id.clone();

        let outcome = self.run_step(step).and_then(|response| {
            let mut records = Vec::with_capacity(points.len());
            for (point, components) in &points {
                let mut observation = Map::new();
                for name in components {
                    if !COMPONENTS.contains(&name.as_str()) {
                        return Err(ScenarioFailure::new(format!(
                            "point {point:?}: unsupported component {name:?}"
                        )));
                    }
                    observation.insert(name.clone(), response.clone());
                }
                records.push(json!({
                    "schema": SCHEMA,
                    "scenario_id": scenario_id,
                    "point": point,
                    "observation": observation,
                }));
            }
            Ok(records)
        });

        match outcome {
            Ok(records) => {
                let done = {
                    let active = self.active.as_mut().expect("active scenario");
                    active.next += 1;
                    active.next == active.step_count
                };
                if done {
                    self.end();
                }
                Ok(json!({"observations": records}))
            }
            Err(ScenarioFailure(reason)) => {
                self.end();
                Ok(json!({"failure": {"reason": reason}}))
            }
        }
    }

    fn shutdown(&mut self, params: &Map<String, Json>) -> Result<Json, Rpc> {
        if !params.is_empty() {
            return Err(Rpc::params("shutdown takes {}"));
        }
        self.end();
        self.finished = true;
        Ok(Json::Null)
    }

    fn end(&mut self) {
        if let Some(mut active) = self.active.take()
            && let Some(mut app) = active.app.take()
        {
            app.stop();
        }
    }

    fn run_step(&mut self, step: &Json) -> Result<Json, ScenarioFailure> {
        let step = step
            .as_object()
            .ok_or_else(|| ScenarioFailure::new("step is not an object"))?;
        check_members(step, &["action", "input"], "step").map_err(ScenarioFailure::new)?;
        if step.get("action").and_then(Json::as_str) != Some(ACTION) {
            return Err(ScenarioFailure::new(format!(
                "unknown action {:?}",
                step.get("action")
            )));
        }
        let input = step
            .get("input")
            .ok_or_else(|| ScenarioFailure::new("request step without input"))?;
        let value = Value::from_json(input)
            .map_err(|err| ScenarioFailure::new(format!("invalid input: {err}")))?;
        let req = RequestInput::parse(value)?;

        let config = self.config.as_ref().expect("initialized");
        let active = self.active.as_mut().expect("active scenario");
        let path = substitute_placeholders(&req.path, &active.variables)?;

        if active.app.is_none() {
            active.app = Some(App::start(&config.argv, &config.cwd, config.timeout)?);
        }
        let app = active.app.as_ref().expect("started app");

        let mut headers = req.headers;
        let raw_body: Option<Vec<u8>> = match req.body {
            None => None,
            Some(BodyInput::Raw(bytes)) => Some(bytes),
            Some(BodyInput::Json(text)) => {
                headers
                    .entry("content-type".to_owned())
                    .or_insert_with(|| "application/json".to_owned());
                Some(text.into_bytes())
            }
        };

        let response = app.request(&req.method, &path, &headers, raw_body.as_deref())?;

        let mut selected = Vec::new();
        for name in &config.headers {
            let values: Vec<&str> = response
                .headers
                .iter()
                .filter(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
                .collect();
            if !values.is_empty() {
                selected.push(json!([name, values.join(", ")]));
            }
        }

        let decoded = decode_body(&response.headers, &response.body);
        for (var_name, location) in &req.bind {
            let found = decoded.as_ref().and_then(|body| body.lookup(location));
            let bound = match found {
                Some(BodyValue::String(s)) => s.clone(),
                Some(BodyValue::Int(s)) => s.clone(),
                _ => {
                    return Err(ScenarioFailure::new(format!(
                        "bind {var_name:?}: no string or integer at {location:?} in the response body"
                    )));
                }
            };
            active.variables.insert(var_name.clone(), bound);
        }

        let body_value = match decoded {
            Some(body) => body.to_adr015_json(),
            None => Value {
                data: Data::Bytes(response.body),
                native: None,
            }
            .to_json(),
        };

        Ok(json!({
            "ok": {
                "$map": [
                    ["status", response.status],
                    ["headers", {"$map": selected}],
                    ["body", body_value],
                ]
            }
        }))
    }
}

// -- Helpers ---------------------------------------------------------------------------------

fn is_header_name(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|b| {
            matches!(
                b,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
                    | b'-'
                    | b'0'..=b'9'
                    | b'a'..=b'z'
            )
        })
}

fn as_nonneg_safe_u64(value: &Json) -> Option<u64> {
    if let Some(n) = value.as_u64() {
        return (n <= MAX_SAFE_INT as u64).then_some(n);
    }
    let f = value.as_f64()?;
    if f.is_finite() && f >= 0.0 && f <= MAX_SAFE_INT as f64 && f.fract() == 0.0 {
        Some(f as u64)
    } else {
        None
    }
}

fn as_positive_safe_u64(value: &Json) -> Option<u64> {
    as_nonneg_safe_u64(value).filter(|&n| n >= 1)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ata_types::json::{parse_strict, serde_json::json};
    use tempfile::TempDir;

    use super::*;
    use crate::rpc::INVALID_PARAMS;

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
    fn an_invalid_point_name_is_not_a_components_error() {
        let mut session = Session::new();
        session.initialize(json!({}));
        session.call("begin", json!({"scenario_id": SID_A, "step_count": 1}));
        let reply = session.send(
            "step",
            json!({"scenario_id": SID_A, "index": 0, "step": request("GET", "/x", &[]),
                   "points": {"Bad Name": ["result"]}}),
        );
        assert_eq!(reply["error"]["code"], INVALID_PARAMS);
        assert_eq!(
            reply["error"]["message"],
            "points must map point names to component arrays"
        );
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
}
