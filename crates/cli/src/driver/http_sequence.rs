//! Shipped stepwise HTTP driver: `ata-driver-sequence/0` over NDJSON JSON-RPC 2.0 on
//! stdin/stdout.
//!
//! Each scenario runs against a fresh app process started lazily at step 0 and stopped after the
//! last step, on a scenario failure, or on `shutdown`, so no state survives between scenarios.

mod app;
mod body;
mod request;

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::{self, BufRead, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};

use ata_types::{
    json::{
        canonical_json, parse_strict,
        serde_json::{Map, Value as Json, json},
        validate_plain,
    },
    scenario::{SCHEMA, is_name},
    value::{Data, Value},
};

use super::rpc::{
    INFRASTRUCTURE, INVALID_REQUEST, MAX_SAFE_INT, METHOD_NOT_FOUND, PARSE_ERROR, Rpc,
    SESSION_STATE, echoable, is_digest, is_extension,
};
use app::App;
use body::{BodyValue, decode_body};
use request::{BodyInput, RequestInput, substitute_placeholders};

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
const DEFAULT_TIMEOUT_SECS: f64 = 10.0;
const MAX_TIMEOUT_SECS: f64 = 600.0;

/// Serve one `http-sequence` driver session: one request per line in, one reply per line out.
/// Returns whether the session ended with `shutdown`.
pub(super) fn serve(mut input: impl BufRead, mut output: impl Write) -> io::Result<bool> {
    let mut driver = Driver::default();
    let mut line = Vec::new();
    let result = loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            break Ok(false);
        }
        let request = line.strip_suffix(b"\n").unwrap_or(&line);
        if let Some(reply) = driver.handle(request) {
            output.write_all(reply.as_bytes())?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
        if driver.finished {
            break Ok(true);
        }
    };
    driver.end();
    result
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

impl Driver {
    fn handle(&mut self, line: &[u8]) -> Option<String> {
        let message = match std::str::from_utf8(line)
            .map_err(|err| err.to_string())
            .and_then(|text| parse_strict(text).map_err(|err| err.to_string()))
        {
            Ok(message) => message,
            Err(err) => {
                return Some(error_reply(
                    &Json::Null,
                    PARSE_ERROR,
                    &format!("parse error: {err}"),
                ));
            }
        };
        let Some(request) = message.as_object() else {
            return Some(error_reply(
                &Json::Null,
                INVALID_REQUEST,
                "a request is one JSON object",
            ));
        };
        let id = request.get("id").cloned().unwrap_or(Json::Null);
        if !echoable(&id) {
            return Some(error_reply(
                &Json::Null,
                INVALID_REQUEST,
                "id must be a string, an integer within 2^53-1 or null",
            ));
        }
        let method = request.get("method").and_then(Json::as_str);
        let known = request
            .keys()
            .all(|key| matches!(key.as_str(), "jsonrpc" | "method" | "params" | "id"));
        let (Some(method), true) = (
            method,
            known && request.get("jsonrpc") == Some(&json!("2.0")),
        ) else {
            return Some(error_reply(
                &id,
                INVALID_REQUEST,
                "not a JSON-RPC 2.0 request",
            ));
        };
        if !request.contains_key("id") {
            return None;
        }
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
        let result = match params.as_object() {
            None => Err(Rpc::params("params must be an object")),
            Some(params) => self.dispatch(method, params),
        };
        Some(match result {
            Ok(result) => reply_text(&id, result),
            Err(err) => error_reply(&id, err.code, &err.message),
        })
    }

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

// -- Bindings & slot parsing -----------------------------------------------------------------

struct Bindings {
    files: BTreeMap<String, PathBuf>,
    artifacts: BTreeMap<String, PathBuf>,
}

impl Bindings {
    fn read(bindings: Option<&Json>) -> Result<Self, String> {
        let bindings = bindings
            .and_then(Json::as_object)
            .ok_or("bindings must be exactly {files, lock_files, artifacts}")?;
        if bindings.len() != 3
            || !bindings.contains_key("files")
            || !bindings.contains_key("lock_files")
            || !bindings.contains_key("artifacts")
        {
            return Err("bindings must be exactly {files, lock_files, artifacts}".into());
        }
        let read_map = |section: &str| -> Result<BTreeMap<String, PathBuf>, String> {
            let entries = bindings[section]
                .as_object()
                .ok_or_else(|| format!("bindings.{section} must be an object"))?;
            let mut out = BTreeMap::new();
            for (key, value) in entries {
                let path = value
                    .as_str()
                    .filter(|p| is_name(key) && !p.contains('\0') && Path::new(p).is_absolute())
                    .ok_or_else(|| {
                        format!("bindings.{section} maps binding names to absolute paths")
                    })?;
                out.insert(key.clone(), PathBuf::from(path));
            }
            Ok(out)
        };
        let files = read_map("files")?;
        let _lock_files = read_map("lock_files")?;
        let artifacts = read_map("artifacts")?;
        Ok(Self { files, artifacts })
    }

    fn resolve_ref(&self, element: &Json, what: &str) -> Result<PathBuf, String> {
        let shape = || format!("{what} reference must be {{\"file\": …}} or {{\"artifact\": …}}");
        let object = element
            .as_object()
            .filter(|object| object.len() == 1)
            .ok_or_else(shape)?;
        let (kind, value) = object.iter().next().ok_or_else(shape)?;
        let key = value
            .as_str()
            .filter(|key| !key.is_empty())
            .ok_or_else(shape)?;
        match kind.as_str() {
            "file" => self
                .files
                .get(key)
                .cloned()
                .ok_or_else(|| format!("unknown file binding {key:?}")),
            "artifact" => self
                .artifacts
                .get(key)
                .cloned()
                .ok_or_else(|| format!("unknown artifact binding {key:?}")),
            _ => Err(shape()),
        }
    }
}

fn resolve_app(app: Option<&Json>, root: &Path, bindings: &Bindings) -> Result<PathBuf, Rpc> {
    let app = app.ok_or_else(|| Rpc::params("slot app must be a path relative to root"))?;
    match app {
        Json::String(rel) => {
            if rel.is_empty() || rel.contains('\0') || Path::new(rel).is_absolute() {
                return Err(Rpc::params("slot app must be a path relative to root"));
            }
            let app_path = normalize_path(&root.join(rel));
            if !app_path.is_file() {
                return Err(Rpc::new(
                    INFRASTRUCTURE,
                    format!("app {rel:?} is not a file under root"),
                ));
            }
            Ok(app_path)
        }
        Json::Object(_) => {
            let app_path = bindings.resolve_ref(app, "slot app").map_err(Rpc::params)?;
            if !app_path.is_file() {
                return Err(Rpc::new(
                    INFRASTRUCTURE,
                    format!("app {} is not a file", app_path.display()),
                ));
            }
            Ok(app_path)
        }
        _ => Err(Rpc::params("slot app must be a path relative to root")),
    }
}

fn resolve_launch(
    launch: Option<&Json>,
    app_path: &Path,
    bindings: &Bindings,
) -> Result<Vec<OsString>, Rpc> {
    let Some(launch) = launch else {
        return Ok(vec![app_path.as_os_str().to_owned()]);
    };
    let items = launch
        .as_array()
        .ok_or_else(|| Rpc::params("slot launch must be an array of non-empty strings"))?;
    let mut argv = Vec::with_capacity(items.len() + 1);
    let mut has_placeholder = false;
    for item in items {
        match item {
            Json::String(s) if !s.is_empty() && !s.contains('\0') => {
                if s == "{app}" {
                    argv.push(app_path.as_os_str().to_owned());
                    has_placeholder = true;
                } else {
                    argv.push(OsString::from(s));
                }
            }
            Json::Object(_) => {
                let path = bindings
                    .resolve_ref(item, "slot launch")
                    .map_err(Rpc::params)?;
                if !path.is_file() {
                    return Err(Rpc::params(format!(
                        "slot launch binding {} is not a file",
                        path.display()
                    )));
                }
                argv.push(path.into_os_string());
            }
            _ => {
                return Err(Rpc::params(
                    "slot launch must be an array of non-empty strings or binding references",
                ));
            }
        }
    }
    if !has_placeholder {
        argv.push(app_path.as_os_str().to_owned());
    }
    Ok(argv)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn read_headers_slot(headers: Option<&Json>) -> Result<Vec<String>, String> {
    let Some(headers) = headers else {
        return Ok(Vec::new());
    };
    let items = headers
        .as_array()
        .ok_or("slot headers must be an array of distinct lowercase header names")?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let name = item
            .as_str()
            .filter(|h| is_header_name(h) && seen.insert(*h))
            .ok_or("slot headers must be an array of distinct lowercase header names")?;
        out.push(name.to_owned());
    }
    Ok(out)
}

fn read_timeout_slot(timeout: Option<&Json>) -> Result<Duration, String> {
    let Some(timeout) = timeout else {
        return Ok(Duration::from_secs_f64(DEFAULT_TIMEOUT_SECS));
    };
    let seconds = timeout
        .as_f64()
        .filter(|s| s.is_finite() && *s > 0.0 && *s <= MAX_TIMEOUT_SECS)
        .ok_or("slot timeout_seconds must be a number in (0, 600]")?;
    Ok(Duration::from_secs_f64(seconds))
}

fn read_observations_slot(observations: Option<&Json>) -> Result<(), String> {
    let Some(observations) = observations else {
        return Ok(());
    };
    let items = observations
        .as_array()
        .ok_or("slot observations must be an array of distinct names")?;
    let mut seen = BTreeSet::new();
    let mut unsupported = Vec::new();
    for item in items {
        let name = item
            .as_str()
            .filter(|n| seen.insert(*n))
            .ok_or("slot observations must be an array of distinct names")?;
        if !COMPONENTS.contains(&name) {
            unsupported.push(format!("{name:?}"));
        }
    }
    if !unsupported.is_empty() {
        return Err(format!(
            "unsupported observations {}",
            unsupported.join(", ")
        ));
    }
    Ok(())
}

fn read_points(points: Option<&Json>) -> Result<Vec<(String, Vec<String>)>, String> {
    let points = points
        .and_then(Json::as_object)
        .ok_or("points must map point names to component arrays")?;
    points
        .iter()
        .map(|(point, components)| {
            if !is_name(point) {
                return Err(format!(
                    "point {point:?} needs a non-empty components array"
                ));
            }
            let components = components
                .as_array()
                .filter(|c| !c.is_empty())
                .and_then(|c| {
                    c.iter()
                        .map(|item| item.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(|| format!("point {point:?} needs a non-empty components array"))?;
            Ok((point.clone(), components))
        })
        .collect()
}

// -- Helpers ---------------------------------------------------------------------------------

fn check_members(params: &Map<String, Json>, allowed: &[&str], what: &str) -> Result<(), String> {
    for (key, payload) in params {
        if allowed.contains(&key.as_str()) {
            continue;
        }
        if !is_extension(key) {
            return Err(format!("unknown {what} member {key:?}"));
        }
        validate_plain(payload).map_err(|err| format!("invalid {what} member {key:?}: {err}"))?;
    }
    Ok(())
}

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

fn reply_text(id: &Json, result: Json) -> String {
    let payload = json!({"jsonrpc": "2.0", "id": id, "result": result});
    canonical_json(&payload).unwrap_or_else(|_| payload.to_string())
}

fn error_reply(id: &Json, code: i64, message: &str) -> String {
    let payload = json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}});
    canonical_json(&payload).unwrap_or_else(|_| payload.to_string())
}

#[cfg(test)]
mod tests;
