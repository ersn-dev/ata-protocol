//! Shipped stepwise HTTP driver: `ata-driver-sequence/0` over NDJSON JSON-RPC 2.0 on
//! stdin/stdout.
//!
//! Each scenario runs against a fresh app process started lazily at step 0 and stopped after the
//! last step, on a scenario failure, or on `shutdown`. With `run_files`, the app runs in a
//! directory of copies that are put back once it is stopped, and `files` and `changed_files` show
//! what it did there. So no state survives between scenarios.
//!
//! Sections, in order:
//! - the JSON-RPC session (`initialize`, `begin`, `step`, `shutdown`) and the per-scenario state.
//! - the `initialize` slots.
//! - `request` step decoding, JSON body encoding and placeholder substitution.
//! - the per-scenario app process and its readiness.
//! - the HTTP/1.1 client against the app.
//! - decoding of response bodies and JSON files, binding lookups and ADR-015 conversion.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use ata_host::{DEFAULT_MEMORY_MB, MemoryMonitor, ProcessTree, memory_bytes_of_mb};
use ata_types::{
    json::{
        MAX_DEPTH,
        serde_json::{Map, Value as Json, json},
    },
    scenario::{SCHEMA, is_name},
    value::{Data, Value},
};

use super::{
    bindings::{Bindings, binding_reference, read_output_files, read_run_files, run_file},
    run_directory::{RunCopy, RunDirectory, bytes, map},
};
use crate::rpc::{
    self, Handler, INFRASTRUCTURE, MAX_SAFE_INT, METHOD_NOT_FOUND, Rpc, SESSION_STATE,
    check_members, is_digest, read_points,
};

const PROTOCOL: &str = "ata-driver-sequence/0";
const NAME: &str = "http-sequence";
const VERSION: &str = "0.1.0";
/// What can be observed. All but the first need a run directory.
const COMPONENTS: [&str; 3] = ["result", "files", "changed_files"];
const SLOTS: [&str; 8] = [
    "app",
    "launch",
    "run_files",
    "output_files",
    "headers",
    "timeout_seconds",
    "memory_mb",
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
    /// The copies of `run_files`, once a scenario needed them.
    copy: Option<RunCopy>,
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
    /// Whether the app itself is the program, and not an argument of one.
    starts_app: bool,
    /// Where the app runs without `run_files`.
    cwd: PathBuf,
    /// The file or folder that is copied to each path in the run directory. `None` when there is
    /// no such directory.
    run_files: Option<BTreeMap<PathBuf, PathBuf>>,
    ignored_names: Vec<String>,
    output_files: Vec<(String, PathBuf)>,
    headers: Vec<String>,
    timeout: Duration,
    memory_mb: u64,
}

impl Config {
    fn components(&self) -> &'static [&'static str] {
        components(self.run_files.is_some())
    }
}

struct Active {
    scenario_id: String,
    step_count: u64,
    next: u64,
    /// The run directory, when the configuration has `run_files`.
    directory: Option<RunDirectory>,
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

/// A running HTTP app launched from `http-sequence` slots (for `ata add --record`), stopped on drop.
pub struct LaunchedApp {
    app: Option<App>,
    _directory: Option<RunDirectory>,
    _copy: Option<RunCopy>,
    observations: Vec<String>,
}

impl LaunchedApp {
    /// Loopback port reported by the app on startup.
    pub fn port(&self) -> u16 {
        self.app.as_ref().expect("running app").port
    }

    /// Observation components declared by this driver configuration.
    pub fn observations(&self) -> Vec<String> {
        self.observations.clone()
    }
}

impl Drop for LaunchedApp {
    fn drop(&mut self) {
        if let Some(mut app) = self.app.take() {
            app.stop();
        }
    }
}

/// Launch the HTTP app described by `http-sequence` `slots`, `bindings`, and `env` inside `root`
/// (creating a fresh run directory when `slots.run_files` is set) and wait until it prints its
/// loopback port line.
pub fn launch_app(
    root: &Path,
    slots: &Json,
    bindings: &Json,
    env: &BTreeMap<String, String>,
) -> Result<LaunchedApp, String> {
    let slots = slots
        .as_object()
        .ok_or_else(|| "slots must be an object".to_owned())?;
    check_members(slots, &SLOTS, "slot")?;
    let bindings = Bindings::read(Some(bindings))?;
    let run_files = match slots.get("run_files") {
        None => None,
        Some(run_files) => Some(read_run_files(run_files, &bindings)?),
    };
    let output_files = match slots.get("output_files") {
        None => Vec::new(),
        Some(_) if run_files.is_none() => {
            return Err("slot output_files needs the slot run_files".to_owned());
        }
        Some(files) => read_output_files(files)?,
    };
    let app_path = resolve_app(slots.get("app"), root, &bindings, run_files.as_ref())
        .map_err(|err| err.message)?;
    let (mut argv, starts_app) =
        resolve_launch(slots.get("launch"), &app_path, &bindings).map_err(|err| err.message)?;
    let headers = read_headers_slot(slots.get("headers"))?;
    let timeout = read_timeout_slot(slots.get("timeout_seconds"))?;
    let memory_mb = read_memory_mb_slot(slots.get("memory_mb"))?;
    read_observations_slot(slots.get("observations"), run_files.is_some())?;

    let config = Config {
        argv: argv.clone(),
        starts_app,
        cwd: app_path.parent().unwrap_or(root).to_path_buf(),
        run_files,
        ignored_names: bindings.ignored_names,
        output_files,
        headers,
        timeout,
        memory_mb,
    };
    let observations = config
        .components()
        .iter()
        .map(|&name| name.to_owned())
        .collect();
    let mut copy = None;
    let directory = match &config.run_files {
        None => None,
        Some(run_files) => {
            let dir = RunCopy::next_directory(&mut copy, run_files, &config.ignored_names)
                .map_err(|err| format!("cannot create a run directory: {err}"))?;
            Some(dir)
        }
    };
    let cwd = directory.as_ref().map_or(&config.cwd, |dir| &dir.path);
    if config.starts_app {
        argv[0] = cwd.join(&argv[0]).into_os_string();
    }
    let app = App::start_with_env(&argv, cwd, config.timeout, config.memory_mb, env)
        .map_err(|err| err.0)?;
    Ok(LaunchedApp {
        app: Some(app),
        _directory: directory,
        _copy: copy,
        observations,
    })
}

/// Parse a JSON request or response body into its canonical ADR-015 JSON representation (`$map`,
/// `$float`, `$int`), returning `None` if `text` is not valid JSON.
pub fn json_body_value(text: &str) -> Option<Json> {
    parse_body_json(text, MAX_DEPTH.saturating_sub(4), None).ok()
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

        let run_files = match slots.get("run_files") {
            None => None,
            Some(run_files) => Some(read_run_files(run_files, &bindings).map_err(Rpc::params)?),
        };
        let output_files = match slots.get("output_files") {
            None => Vec::new(),
            Some(_) if run_files.is_none() => {
                return Err(Rpc::params("slot output_files needs the slot run_files"));
            }
            Some(files) => read_output_files(files).map_err(Rpc::params)?,
        };
        let app_path = resolve_app(slots.get("app"), root, &bindings, run_files.as_ref())?;
        let (argv, starts_app) = resolve_launch(slots.get("launch"), &app_path, &bindings)?;
        let headers = read_headers_slot(slots.get("headers")).map_err(Rpc::params)?;
        let timeout = read_timeout_slot(slots.get("timeout_seconds")).map_err(Rpc::params)?;
        let memory_mb = read_memory_mb_slot(slots.get("memory_mb")).map_err(Rpc::params)?;
        read_observations_slot(slots.get("observations"), run_files.is_some())
            .map_err(Rpc::params)?;

        let config = self.config.insert(Config {
            argv,
            starts_app,
            cwd: app_path.parent().unwrap_or(root).to_path_buf(),
            run_files,
            ignored_names: bindings.ignored_names,
            output_files,
            headers,
            timeout,
            memory_mb,
        });
        Ok(json!({
            "protocol": PROTOCOL,
            "name": NAME,
            "version": VERSION,
            "execution": "sequence",
            "observations": config.components(),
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
        let config = self.config.as_ref().expect("initialized");
        let directory = match &config.run_files {
            None => None,
            Some(run_files) => {
                let next =
                    RunCopy::next_directory(&mut self.copy, run_files, &config.ignored_names);
                Some(next.map_err(|err| {
                    Rpc::new(
                        INFRASTRUCTURE,
                        format!("cannot create a run directory: {err}"),
                    )
                })?)
            }
        };
        self.active = Some(Active {
            scenario_id: scenario_id.to_owned(),
            step_count,
            next: 0,
            directory,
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
            // Each component is captured once, and only when a point declares it.
            let mut captured = BTreeMap::from([("result", response)]);
            let mut records = Vec::with_capacity(points.len());
            for (point, components) in &points {
                let mut observation = Map::new();
                for name in components {
                    let name = name.as_str();
                    if !captured.contains_key(name) {
                        let value = self.capture(name).map_err(|ScenarioFailure(reason)| {
                            ScenarioFailure(format!("point {point:?}: {reason}"))
                        })?;
                        captured.insert(name, value);
                    }
                    observation.insert(name.to_owned(), captured[name].clone());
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

    /// What the app has done to its files, while it still runs.
    fn capture(&self, component: &str) -> Result<Json, ScenarioFailure> {
        let config = self.config.as_ref().expect("initialized");
        let active = self.active.as_ref().expect("active scenario");
        let seen = match (component, &active.directory) {
            ("files", Some(directory)) => {
                directory.files(&config.output_files, |raw| file_value(raw, directory))
            }
            ("changed_files", Some(directory)) => {
                let (copy, ignored_names) = (self.copy.as_ref(), &config.ignored_names);
                directory.changed_files(copy, ignored_names, |raw| file_value(raw, directory))
            }
            _ => Err(format!("unsupported component {component:?}")),
        };
        seen.map_err(ScenarioFailure)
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
        let directory = active.directory.as_ref();

        if active.app.is_none() {
            let cwd = directory.map_or(&config.cwd, |directory| &directory.path);
            let mut argv = config.argv.clone();
            if config.starts_app {
                // Systems differ in where they look for a relative one. An absolute path stays
                // what it is.
                argv[0] = cwd.join(&argv[0]).into_os_string();
            }
            active.app = Some(App::start(&argv, cwd, config.timeout, config.memory_mb)?);
        }
        let app = active.app.as_mut().expect("started app");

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
                let mut value = values.join(", ");
                if let Some(directory) = directory {
                    value = directory.outward_text(value);
                }
                selected.push(json!([name, value]));
            }
        }

        let shown = decode_body(&response.headers, &response.body, directory);
        // The app gets a bound value back, and only knows the real path of the run directory.
        let real = if directory.is_some() && !req.bind.is_empty() {
            decode_body(&response.headers, &response.body, None)
        } else {
            None
        };
        let bindable = real.as_ref().or(shown.as_ref());
        for (var_name, location) in &req.bind {
            let bound = bindable
                .and_then(|body| lookup(body, location))
                .ok_or_else(|| {
                    ScenarioFailure::new(format!(
                        "bind {var_name:?}: no string or integer at {location:?} in the response body"
                    ))
                })?;
            active.variables.insert(var_name.clone(), bound);
        }

        let body_value = match (shown, directory) {
            (Some(body), _) => body,
            (None, Some(directory)) => bytes(directory.outward(response.body)),
            (None, None) => bytes(response.body),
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

const DEFAULT_TIMEOUT_SECS: f64 = 10.0;
const MAX_TIMEOUT_SECS: f64 = 600.0;

/// The path that a `{"file": …}` or `{"artifact": …}` names. `shape` is the error for anything else.
fn resolve_ref(element: &Json, bindings: &Bindings, shape: &str) -> Result<PathBuf, Rpc> {
    let (kind, key, paths) = match binding_reference(element) {
        Some(("file", key)) => ("file", key, &bindings.files),
        Some(("artifact", key)) => ("artifact", key, &bindings.artifacts),
        _ => return Err(Rpc::params(shape)),
    };
    let path = paths.get(key).cloned();
    path.ok_or_else(|| Rpc::params(format!("unknown {kind} binding {key:?}")))
}

/// The entry file: an absolute path, or for a `run_file` its path in the run directory.
fn resolve_app(
    app: Option<&Json>,
    root: &Path,
    bindings: &Bindings,
    run_files: Option<&BTreeMap<PathBuf, PathBuf>>,
) -> Result<PathBuf, Rpc> {
    let app = app.ok_or_else(|| Rpc::params("slot app must be a path relative to root"))?;
    if let Some(("run_file", path)) = binding_reference(app) {
        return run_file("app", path, run_files, &bindings.ignored_names).map_err(Rpc::params);
    }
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
            let app_path = resolve_ref(
                app,
                bindings,
                "slot app reference must be {\"file\": …}, {\"artifact\": …} or {\"run_file\": …}",
            )?;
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

/// The argument vector that starts the app, and whether the app is the first element.
fn resolve_launch(
    launch: Option<&Json>,
    app_path: &Path,
    bindings: &Bindings,
) -> Result<(Vec<OsString>, bool), Rpc> {
    let Some(launch) = launch else {
        return Ok((vec![app_path.as_os_str().to_owned()], true));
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
                let path = resolve_ref(
                    item,
                    bindings,
                    "slot launch reference must be {\"file\": …} or {\"artifact\": …}",
                )?;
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
    let starts_app = items.first().is_none_or(|first| first == "{app}");
    Ok((argv, starts_app))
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

fn read_memory_mb_slot(memory_mb: Option<&Json>) -> Result<u64, String> {
    let Some(memory_mb) = memory_mb else {
        return Ok(DEFAULT_MEMORY_MB);
    };
    memory_mb
        .as_u64()
        .filter(|mb| *mb <= MAX_SAFE_INT as u64)
        .ok_or_else(|| "slot memory_mb must be a non-negative integer".to_owned())
}

/// The components that can be observed with or without a run directory.
fn components(has_directory: bool) -> &'static [&'static str] {
    if has_directory {
        &COMPONENTS
    } else {
        &COMPONENTS[..1]
    }
}

fn read_observations_slot(observations: Option<&Json>, has_directory: bool) -> Result<(), String> {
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
        } else if !components(has_directory).contains(&name) {
            return Err(format!("observation {name:?} needs the slot run_files"));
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

enum BodyInput {
    Raw(Vec<u8>),
    Json(String),
}

#[derive(Debug, Clone)]
enum BindSegment {
    Key(String),
    Index(i64),
}

struct RequestInput {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Option<BodyInput>,
    bind: Vec<(String, Vec<BindSegment>)>,
}

impl RequestInput {
    fn parse(value: Value) -> Result<Self, ScenarioFailure> {
        let Data::Map(entries) = value.data else {
            return Err(ScenarioFailure::new(
                "request input must be a map of method, path, headers, body, bind",
            ));
        };
        let mut method: Option<String> = None;
        let mut path: Option<String> = None;
        let mut headers = BTreeMap::new();
        let mut body: Option<BodyInput> = None;
        let mut bind = Vec::new();

        for (key, val) in entries {
            let Data::String(key) = key.data else {
                return Err(ScenarioFailure::new("request maps need string keys"));
            };
            match key.as_str() {
                "method" => match val.data {
                    Data::String(s)
                        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_uppercase()) =>
                    {
                        method = Some(s);
                    }
                    _ => {
                        return Err(ScenarioFailure::new("method must be an uppercase token"));
                    }
                },
                "path" => match val.data {
                    Data::String(s) if s.starts_with('/') && !s.contains(['\r', '\n']) => {
                        path = Some(s);
                    }
                    _ => {
                        return Err(ScenarioFailure::new("path must start with /"));
                    }
                },
                "headers" => {
                    let Data::Map(items) = val.data else {
                        return Err(ScenarioFailure::new(
                            "headers must map lowercase header names to strings",
                        ));
                    };
                    for (hk, hv) in items {
                        let (Data::String(hk), Data::String(hv)) = (hk.data, hv.data) else {
                            return Err(ScenarioFailure::new(
                                "headers must map lowercase header names to strings",
                            ));
                        };
                        if !is_header_name(&hk) || hv.contains(['\r', '\n']) {
                            return Err(ScenarioFailure::new(
                                "headers must map lowercase header names to strings",
                            ));
                        }
                        headers.insert(hk, hv);
                    }
                }
                "body" => match val.data {
                    Data::Null => body = None,
                    Data::Bytes(bytes) => body = Some(BodyInput::Raw(bytes)),
                    _ => body = Some(BodyInput::Json(encode_body_json(&val)?)),
                },
                "bind" => {
                    let Data::Map(items) = val.data else {
                        return Err(ScenarioFailure::new(
                            "bind must map variable names to body locations",
                        ));
                    };
                    for (bk, bv) in items {
                        let Data::String(name) = bk.data else {
                            return Err(ScenarioFailure::new(
                                "bind must map variable names to body locations",
                            ));
                        };
                        if !is_name(&name) {
                            return Err(ScenarioFailure::new(format!(
                                "bind {name:?} needs a list of map keys and list indexes"
                            )));
                        }
                        let Data::List(segments) = bv.data else {
                            return Err(ScenarioFailure::new(format!(
                                "bind {name:?} needs a list of map keys and list indexes"
                            )));
                        };
                        let mut parsed = Vec::with_capacity(segments.len());
                        for seg in segments {
                            match seg.data {
                                Data::String(s) => parsed.push(BindSegment::Key(s)),
                                Data::Int(s) => {
                                    let idx = s.as_str().parse::<i64>().map_err(|_| {
                                        ScenarioFailure::new(format!(
                                            "bind {name:?} index out of range"
                                        ))
                                    })?;
                                    parsed.push(BindSegment::Index(idx));
                                }
                                _ => {
                                    return Err(ScenarioFailure::new(format!(
                                        "bind {name:?} needs a list of map keys and list indexes"
                                    )));
                                }
                            }
                        }
                        bind.push((name, parsed));
                    }
                }
                _ => {
                    return Err(ScenarioFailure::new(
                        "request input must be a map of method, path, headers, body, bind",
                    ));
                }
            }
        }

        let method =
            method.ok_or_else(|| ScenarioFailure::new("method must be an uppercase token"))?;
        let path = path.ok_or_else(|| ScenarioFailure::new("path must start with /"))?;
        Ok(Self {
            method,
            path,
            headers,
            body,
            bind,
        })
    }
}

fn encode_body_json(value: &Value) -> Result<String, ScenarioFailure> {
    let mut out = String::new();
    write_body_json(value, &mut out)?;
    Ok(out)
}

fn write_body_json(value: &Value, out: &mut String) -> Result<(), ScenarioFailure> {
    match &value.data {
        Data::Null => out.push_str("null"),
        Data::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Data::Int(s) => out.push_str(s.as_str()),
        Data::Float(x) => {
            if !x.is_finite() {
                return Err(ScenarioFailure::new(
                    "invalid body: JSON has no NaN or infinity",
                ));
            }
            if *x == 0.0 && x.is_sign_negative() {
                out.push_str("-0.0");
            } else {
                let s = ata_types::json::serde_json::to_string(x)
                    .map_err(|err| ScenarioFailure::new(format!("invalid body float: {err}")))?;
                out.push_str(&s);
            }
        }
        Data::String(s) => {
            let encoded = ata_types::json::serde_json::to_string(s)
                .map_err(|err| ScenarioFailure::new(format!("invalid body string: {err}")))?;
            out.push_str(&encoded);
        }
        Data::List(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_body_json(item, out)?;
            }
            out.push(']');
        }
        Data::Map(entries) => {
            out.push('{');
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let Data::String(key) = &k.data else {
                    return Err(ScenarioFailure::new("request maps need string keys"));
                };
                let encoded = ata_types::json::serde_json::to_string(key)
                    .map_err(|err| ScenarioFailure::new(format!("invalid body key: {err}")))?;
                out.push_str(&encoded);
                out.push(':');
                write_body_json(v, out)?;
            }
            out.push('}');
        }
        Data::Bytes(_) => {
            return Err(ScenarioFailure::new(
                "invalid body: nested $bytes cannot be JSON-encoded",
            ));
        }
        Data::Extension { tag, .. } => {
            return Err(ScenarioFailure::new(format!(
                "unsupported {tag} value in request body"
            )));
        }
    }
    Ok(())
}

fn substitute_placeholders(
    path: &str,
    variables: &BTreeMap<String, String>,
) -> Result<String, ScenarioFailure> {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            out.push_str(&rest[open..]);
            return Ok(out);
        };
        let inside = &after_open[..close];
        if inside.contains('{') {
            // Only replace innermost `{[^{}]*}`, matching Python's `\{([^{}]*)\}`.
            let next_open = inside.find('{').unwrap();
            out.push('{');
            out.push_str(&inside[..next_open]);
            rest = &after_open[next_open..];
            continue;
        }
        let value = variables.get(inside).ok_or_else(|| {
            ScenarioFailure::new(format!("path uses unbound variable {inside:?}"))
        })?;
        out.push_str(value);
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

const MAX_PORT_LINE: usize = 256;
const MEMORY_POLL: Duration = Duration::from_millis(25);
const TREE_MEMORY_POLL: Duration = Duration::from_millis(200);

struct MemoryGuard<'a> {
    pid: u32,
    memory_mb: u64,
    memory_limit: Option<u64>,
    monitor: &'a mut Option<MemoryMonitor>,
    next_self_check: Instant,
    next_tree_check: &'a mut Instant,
    exceeded: bool,
}

impl<'a> MemoryGuard<'a> {
    fn new(
        pid: u32,
        memory_mb: u64,
        memory_limit: Option<u64>,
        monitor: &'a mut Option<MemoryMonitor>,
        next_tree_check: &'a mut Instant,
    ) -> Self {
        Self {
            pid,
            memory_mb,
            memory_limit,
            monitor,
            next_self_check: Instant::now(),
            next_tree_check,
            exceeded: false,
        }
    }

    fn error(&self) -> ScenarioFailure {
        ScenarioFailure::new(format!(
            "app exceeded the memory limit ({} MiB)",
            self.memory_mb
        ))
    }

    fn check(&mut self, force_self: bool) -> Result<(), ScenarioFailure> {
        let Some(max_bytes) = self.memory_limit else {
            return Ok(());
        };
        let now = Instant::now();
        if !force_self && now < self.next_self_check {
            return Ok(());
        }
        let include_descendants = now >= *self.next_tree_check;
        let monitor = self
            .monitor
            .get_or_insert_with(|| MemoryMonitor::new(self.pid));
        if monitor.rss_bytes(include_descendants) > max_bytes {
            self.exceeded = true;
            return Err(self.error());
        }
        self.next_self_check = now + MEMORY_POLL;
        if include_descendants {
            *self.next_tree_check = now + TREE_MEMORY_POLL;
        }
        Ok(())
    }
}

struct App {
    tree: ProcessTree,
    port: u16,
    timeout: Duration,
    memory_mb: u64,
    memory_limit: Option<u64>,
    monitor: Option<MemoryMonitor>,
    next_tree_check: Instant,
    stdout_thread: Option<thread::JoinHandle<()>>,
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop();
    }
}

impl App {
    fn start(
        argv: &[OsString],
        cwd: &Path,
        timeout: Duration,
        memory_mb: u64,
    ) -> Result<Self, ScenarioFailure> {
        Self::start_with_env(argv, cwd, timeout, memory_mb, &BTreeMap::new())
    }

    fn start_with_env(
        argv: &[OsString],
        cwd: &Path,
        timeout: Duration,
        memory_mb: u64,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, ScenarioFailure> {
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .envs(env)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut tree = ProcessTree::spawn(&mut command)
            .map_err(|err| ScenarioFailure::new(format!("cannot start app: {err}")))?;
        let stdout = tree
            .stdout
            .take()
            .ok_or_else(|| ScenarioFailure::new("cannot capture app stdout"))?;

        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(1);
        let stdout_thread = thread::spawn(move || {
            read_app_stdout(stdout, tx, io::stderr());
        });

        let memory_limit = memory_bytes_of_mb(memory_mb);
        let mut monitor: Option<MemoryMonitor> = None;
        let started = Instant::now();
        let mut next_tree_check = started + TREE_MEMORY_POLL;
        let deadline = started + timeout;
        let mut guard = MemoryGuard::new(
            tree.pid(),
            memory_mb,
            memory_limit,
            &mut monitor,
            &mut next_tree_check,
        );
        let line = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let _ = tree.terminate();
                let _ = stdout_thread.join();
                return Err(ScenarioFailure::new(format!(
                    "app did not report its port within {} s",
                    format_timeout(timeout)
                )));
            }
            let wait = if memory_limit.is_some() {
                remaining.min(MEMORY_POLL)
            } else {
                remaining
            };
            match rx.recv_timeout(wait) {
                Ok(line) => break line,
                Err(RecvTimeoutError::Timeout) => {
                    if let Err(err) = guard.check(false) {
                        let _ = tree.terminate();
                        let _ = stdout_thread.join();
                        return Err(err);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break Vec::new(),
            }
        };

        if let Err(err) = guard.check(true) {
            let _ = tree.terminate();
            let _ = stdout_thread.join();
            return Err(err);
        }

        let Some(port) = parse_port_line(&line) else {
            let _ = tree.terminate();
            let _ = stdout_thread.join();
            return Err(ScenarioFailure::new(format!(
                "app did not report its port: {:?}",
                String::from_utf8_lossy(&line)
            )));
        };

        Ok(Self {
            tree,
            port,
            timeout,
            memory_mb,
            memory_limit,
            monitor,
            next_tree_check,
            stdout_thread: Some(stdout_thread),
        })
    }

    fn stop(&mut self) {
        let _ = self.tree.terminate();
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
    }
}

fn read_app_stdout(
    mut stdout: impl Read,
    first_tx: mpsc::SyncSender<Vec<u8>>,
    mut diagnostics: impl Write,
) {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while line.len() < MAX_PORT_LINE {
        match stdout.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                line.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                line.clear();
                break;
            }
        }
    }
    let ended_with_lf = line.ends_with(b"\n");
    let _ = first_tx.send(line);
    if ended_with_lf {
        let mut buf = [0u8; 8192];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let _ = diagnostics.write_all(&buf[..n]);
                    let _ = diagnostics.flush();
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }
}

fn parse_port_line(line: &[u8]) -> Option<u16> {
    if !line.ends_with(b"\n") {
        return None;
    }
    let trimmed = std::str::from_utf8(line).ok()?.trim();
    if !(1..=5).contains(&trimmed.len()) || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = trimmed.parse().ok()?;
    (port > 0).then_some(port)
}

fn format_timeout(timeout: Duration) -> String {
    let secs = timeout.as_secs_f64();
    if (secs.fract()).abs() < f64::EPSILON {
        format!("{}", secs as u64)
    } else {
        format!("{secs}")
    }
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl App {
    fn request(
        &mut self,
        method: &str,
        path: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, ScenarioFailure> {
        let deadline = Instant::now() + self.timeout;
        let timeout_err =
            || ScenarioFailure::new(format!("{method} {path}: HTTP request deadline exceeded"));
        let remaining = || -> Result<Duration, ScenarioFailure> {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                Err(timeout_err())
            } else {
                Ok(rem)
            }
        };

        let mut guard = MemoryGuard::new(
            self.tree.pid(),
            self.memory_mb,
            self.memory_limit,
            &mut self.monitor,
            &mut self.next_tree_check,
        );
        guard.check(true)?;

        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        let mut stream = loop {
            guard.check(false)?;
            let rem = remaining()?;
            let wait = if guard.memory_limit.is_some() {
                rem.min(MEMORY_POLL)
            } else {
                rem
            };
            match TcpStream::connect_timeout(&addr, wait) {
                Ok(stream) => break stream,
                Err(_) if Instant::now() >= deadline => return Err(timeout_err()),
                Err(err) if is_timeout(&err) && guard.memory_limit.is_some() => continue,
                Err(err) => {
                    guard.check(true)?;
                    return Err(if is_timeout(&err) {
                        timeout_err()
                    } else {
                        ScenarioFailure::new(format!("{method} {path}: {err}"))
                    });
                }
            }
        };
        let _ = stream.set_nodelay(true);

        // Build HTTP/1.1 request bytes.
        let mut req_buf = Vec::new();
        let _ = write!(req_buf, "{method} {path} HTTP/1.1\r\n");
        if !headers.contains_key("host") {
            let _ = write!(req_buf, "host: 127.0.0.1:{}\r\n", self.port);
        }
        if !headers.contains_key("connection") {
            req_buf.extend_from_slice(b"connection: close\r\n");
        }
        if let Some(bytes) = body
            && !headers.contains_key("content-length")
        {
            let _ = write!(req_buf, "content-length: {}\r\n", bytes.len());
        }
        for (k, v) in headers {
            let _ = write!(req_buf, "{k}: {v}\r\n");
        }
        req_buf.extend_from_slice(b"\r\n");
        if let Some(bytes) = body {
            req_buf.extend_from_slice(bytes);
        }

        // Write request with deadline.
        let mut written = 0;
        while written < req_buf.len() {
            guard.check(false)?;
            let rem = remaining()?;
            let wait = if guard.memory_limit.is_some() {
                rem.min(MEMORY_POLL)
            } else {
                rem
            };
            stream
                .set_write_timeout(Some(wait))
                .map_err(|err| ScenarioFailure::new(format!("{method} {path}: {err}")))?;
            match stream.write(&req_buf[written..]) {
                Ok(0) => {
                    guard.check(true)?;
                    return Err(ScenarioFailure::new(format!(
                        "{method} {path}: connection closed while sending request"
                    )));
                }
                Ok(n) => written += n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) if is_timeout(&err) && guard.memory_limit.is_some() => continue,
                Err(err) => {
                    guard.check(true)?;
                    return Err(if Instant::now() >= deadline || is_timeout(&err) {
                        timeout_err()
                    } else {
                        ScenarioFailure::new(format!("{method} {path}: {err}"))
                    });
                }
            }
        }

        let mut reader = BufReader::new(DeadlineReader {
            stream,
            deadline,
            guard,
        });
        let result = read_http_response(&mut reader, method, path, deadline);
        if reader.get_ref().guard.exceeded {
            return Err(reader.get_ref().guard.error());
        }
        reader.get_mut().guard.check(true)?;
        result
    }
}

struct DeadlineReader<'a> {
    stream: TcpStream,
    deadline: Instant,
    guard: MemoryGuard<'a>,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if let Err(ScenarioFailure(reason)) = self.guard.check(false) {
                return Err(io::Error::other(reason));
            }
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "HTTP request deadline exceeded",
                ));
            }
            let wait = if self.guard.memory_limit.is_some() {
                remaining.min(MEMORY_POLL)
            } else {
                remaining
            };
            self.stream.set_read_timeout(Some(wait))?;
            match self.stream.read(buf) {
                Ok(n) => return Ok(n),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) if is_timeout(&err) && self.guard.memory_limit.is_some() => continue,
                Err(err) => return Err(err),
            }
        }
    }
}

fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

fn map_http_io(err: io::Error, method: &str, path: &str, deadline: Instant) -> ScenarioFailure {
    if Instant::now() >= deadline || is_timeout(&err) {
        ScenarioFailure::new(format!("{method} {path}: HTTP request deadline exceeded"))
    } else {
        ScenarioFailure::new(format!("{method} {path}: {err}"))
    }
}

fn read_http_line(
    reader: &mut BufReader<DeadlineReader>,
    method: &str,
    path: &str,
    deadline: Instant,
) -> Result<Option<String>, ScenarioFailure> {
    let mut buf = Vec::new();
    let n = reader
        .read_until(b'\n', &mut buf)
        .map_err(|err| map_http_io(err, method, path, deadline))?;
    if n == 0 {
        return Ok(None);
    }
    if buf.ends_with(b"\n") {
        buf.pop();
        if buf.ends_with(b"\r") {
            buf.pop();
        }
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|err| ScenarioFailure::new(format!("{method} {path}: invalid HTTP header: {err}")))
}

fn read_http_response(
    reader: &mut BufReader<DeadlineReader>,
    method: &str,
    path: &str,
    deadline: Instant,
) -> Result<HttpResponse, ScenarioFailure> {
    let (status, headers) = loop {
        let Some(status_line) = read_http_line(reader, method, path, deadline)? else {
            return Err(ScenarioFailure::new(format!(
                "{method} {path}: RemoteDisconnected: connection closed without response"
            )));
        };
        let mut parts = status_line.splitn(3, ' ');
        let version = parts.next().unwrap_or("");
        let code_str = parts.next().unwrap_or("");
        if !version.starts_with("HTTP/1.") {
            return Err(ScenarioFailure::new(format!(
                "{method} {path}: BadStatusLine: {status_line:?}"
            )));
        }
        let status: u16 = code_str.parse().map_err(|_| {
            ScenarioFailure::new(format!("{method} {path}: BadStatusLine: {status_line:?}"))
        })?;
        let mut headers = Vec::new();
        loop {
            let Some(line) = read_http_line(reader, method, path, deadline)? else {
                return Err(ScenarioFailure::new(format!(
                    "{method} {path}: connection closed in headers"
                )));
            };
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
            }
        }
        // Skip 1xx interim responses (e.g. 100 Continue).
        if (100..200).contains(&status) && status != 101 {
            continue;
        }
        break (status, headers);
    };

    let raw = if method == "HEAD" || matches!(status, 204 | 304) || (100..200).contains(&status) {
        Vec::new()
    } else if is_chunked(&headers) {
        read_chunked_body(reader, method, path, deadline)?
    } else if let Some(len) = content_length(&headers, method, path)? {
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|err| map_http_io(err, method, path, deadline))?;
        buf
    } else {
        let mut buf = Vec::new();
        reader
            .read_to_end(&mut buf)
            .map_err(|err| map_http_io(err, method, path, deadline))?;
        buf
    };

    if Instant::now() >= deadline {
        return Err(ScenarioFailure::new(format!(
            "{method} {path}: HTTP request deadline exceeded"
        )));
    }
    Ok(HttpResponse {
        status,
        headers,
        body: raw,
    })
}

fn is_chunked(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(k, v)| {
        k == "transfer-encoding"
            && v.split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("chunked"))
    })
}

fn content_length(
    headers: &[(String, String)],
    method: &str,
    path: &str,
) -> Result<Option<usize>, ScenarioFailure> {
    let mut found = None;
    for (k, v) in headers {
        if k == "content-length" {
            let parsed = v.trim().parse::<usize>().map_err(|_| {
                ScenarioFailure::new(format!("{method} {path}: invalid content-length {v:?}"))
            })?;
            found = Some(parsed);
        }
    }
    Ok(found)
}

fn read_chunked_body(
    reader: &mut BufReader<DeadlineReader>,
    method: &str,
    path: &str,
    deadline: Instant,
) -> Result<Vec<u8>, ScenarioFailure> {
    let mut out = Vec::new();
    loop {
        let Some(size_line) = read_http_line(reader, method, path, deadline)? else {
            return Err(ScenarioFailure::new(format!(
                "{method} {path}: IncompleteRead in chunked body"
            )));
        };
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16).map_err(|_| {
            ScenarioFailure::new(format!("{method} {path}: invalid chunk size {size_line:?}"))
        })?;
        if size == 0 {
            // Drain trailer lines until empty line.
            while let Some(trailer) = read_http_line(reader, method, path, deadline)? {
                if trailer.is_empty() {
                    break;
                }
            }
            return Ok(out);
        }
        let start = out.len();
        out.resize(start + size, 0);
        reader
            .read_exact(&mut out[start..])
            .map_err(|err| map_http_io(err, method, path, deadline))?;
        // Consume trailing CRLF after chunk payload.
        let _ = read_http_line(reader, method, path, deadline)?;
    }
}

const MAX_JSON_DEPTH: usize = 1024;

/// A string or integer in an ADR-015 value, whose maps have string keys.
fn lookup(value: &Json, path: &[BindSegment]) -> Option<String> {
    let mut current = value;
    for segment in path {
        current = match segment {
            BindSegment::Key(key) => {
                let mut pairs = current.get("$map")?.as_array()?.iter();
                &pairs.find(|pair| pair[0] == key.as_str())?[1]
            }
            BindSegment::Index(idx) => current.as_array()?.get(usize::try_from(*idx).ok()?)?,
        };
    }
    match current {
        Json::String(text) => Some(text.clone()),
        Json::Number(number) => Some(number.to_string()),
        _ => Some(current.get("$int")?.as_str()?.to_owned()),
    }
}

/// The content of a file: a JSON object or array as its value, anything else as bytes. Neither has
/// the path of the run directory.
fn file_value(raw: Vec<u8>, directory: &RunDirectory) -> Json {
    // Around the value are the object, list and pair of the component's map. A reader refuses a
    // whole reply that is nested deeper.
    const LEVELS: usize = MAX_DEPTH - 3;
    let text = std::str::from_utf8(&raw).ok();
    let decoded = text.and_then(|text| parse_body_json(text, LEVELS, Some(directory)).ok());
    let is_shown = |value: &Json| match value.get("$map").and_then(Json::as_array) {
        // What `changed_files` has for a link or folder stands for nothing else.
        Some(pairs) => match &pairs[..] {
            [pair] => {
                !(pair[0] == "link" && pair[1].is_string() || *pair == json!(["folder", true]))
            }
            _ => true,
        },
        None => value.is_array(),
    };
    decoded
        .filter(is_shown)
        .unwrap_or_else(|| bytes(directory.outward(raw)))
}

/// The ADR-015 value of a JSON body.
fn decode_body(
    headers: &[(String, String)],
    raw: &[u8],
    directory: Option<&RunDirectory>,
) -> Option<Json> {
    let media = headers
        .iter()
        .find(|(k, _)| k == "content-type")
        .map(|(_, v)| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    if !(media == "application/json" || media.ends_with("+json")) {
        return None;
    }
    let text = std::str::from_utf8(raw).ok()?;
    parse_body_json(text, usize::MAX, directory).ok()
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    /// The run directory whose path is not shown in strings. Only a decoded string has the path as
    /// it is: JSON can escape its separators.
    directory: Option<&'a RunDirectory>,
}

/// A list or map whose end was not read yet.
enum Open {
    Array(Vec<Json>),
    Object {
        pairs: Vec<(String, Json)>,
        seen: BTreeSet<String>,
        /// The key of the next value.
        key: String,
    },
}

impl Open {
    /// How many levels its ADR-015 value has around an item: a map is an object, a list and pairs.
    fn levels(&self) -> usize {
        match self {
            Self::Array(_) => 1,
            Self::Object { .. } => 3,
        }
    }
}

/// The ADR-015 value of a JSON text, which may be nested at most `levels` deep.
fn parse_body_json(
    text: &str,
    levels: usize,
    directory: Option<&RunDirectory>,
) -> Result<Json, ()> {
    let mut parser = JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
        directory,
    };
    let val = parser.parse_value(levels)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(());
    }
    Ok(val)
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    /// The next byte that is not space.
    fn next_token(&mut self) -> Result<u8, ()> {
        self.skip_ws();
        let byte = self.peek().ok_or(())?;
        self.pos += 1;
        Ok(byte)
    }

    /// Read one value. Without recursion: a file can be nested deeper than the stack allows, and
    /// a driver that is aborted leaves its app running.
    fn parse_value(&mut self, max_levels: usize) -> Result<Json, ()> {
        let mut open: Vec<Open> = Vec::new();
        let mut levels = 0;
        loop {
            self.skip_ws();
            let mut value = match self.peek().ok_or(())? {
                b'n' => self.expect_bytes(b"null").map(|()| Json::Null)?,
                b't' => self.expect_bytes(b"true").map(|()| Json::Bool(true))?,
                b'f' => self.expect_bytes(b"false").map(|()| Json::Bool(false))?,
                b'"' => Json::String(self.parse_string()?),
                start @ (b'[' | b'{') => {
                    self.pos += 1;
                    let (mut container, end) = if start == b'[' {
                        (Open::Array(Vec::new()), b']')
                    } else {
                        let (pairs, seen, key) = Default::default();
                        (Open::Object { pairs, seen, key }, b'}')
                    };
                    levels += container.levels();
                    if open.len() == MAX_JSON_DEPTH || levels > max_levels {
                        return Err(());
                    }
                    self.skip_ws();
                    if self.peek() != Some(end) {
                        self.parse_key(&mut container)?;
                        open.push(container);
                        continue;
                    }
                    self.pos += 1;
                    levels -= container.levels();
                    match container {
                        Open::Array(items) => Json::Array(items),
                        Open::Object { pairs, .. } => map(pairs),
                    }
                }
                b'-' | b'0'..=b'9' => {
                    let number = self.parse_number()?;
                    // One like `{"$float": 1.5}` is a level of its own.
                    if number.is_object() && levels == max_levels {
                        return Err(());
                    }
                    number
                }
                _ => return Err(()),
            };
            // The value can be the last one of its container, and that one of the next.
            loop {
                let Some(mut container) = open.pop() else {
                    return Ok(value);
                };
                let token = self.next_token()?;
                let end = match &mut container {
                    Open::Array(items) => {
                        items.push(value);
                        b']'
                    }
                    Open::Object { pairs, key, .. } => {
                        pairs.push((std::mem::take(key), value));
                        b'}'
                    }
                };
                if token == b',' {
                    self.parse_key(&mut container)?;
                    open.push(container);
                    break;
                }
                if token != end {
                    return Err(());
                }
                levels -= container.levels();
                value = match container {
                    Open::Array(items) => Json::Array(items),
                    Open::Object { pairs, .. } => map(pairs),
                };
            }
        }
    }

    /// Read what is before the next value of a container: in an object, a new key and its colon.
    fn parse_key(&mut self, container: &mut Open) -> Result<(), ()> {
        let Open::Object { seen, key, .. } = container else {
            return Ok(());
        };
        self.skip_ws();
        if self.peek() != Some(b'"') {
            return Err(());
        }
        *key = self.parse_string()?;
        if !seen.insert(key.clone()) || self.next_token()? != b':' {
            return Err(());
        }
        Ok(())
    }

    fn expect_bytes(&mut self, expected: &[u8]) -> Result<(), ()> {
        if self.bytes.get(self.pos..self.pos + expected.len()) == Some(expected) {
            self.pos += expected.len();
            Ok(())
        } else {
            Err(())
        }
    }

    fn parse_string(&mut self) -> Result<String, ()> {
        self.pos += 1; // '"'
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(match self.directory {
                    Some(directory) => directory.outward_text(out),
                    None => out,
                });
            }
            if b < 0x20 {
                return Err(());
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos).ok_or(())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            // High surrogate must be followed by `\u` + low surrogate.
                            if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                return Err(());
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(());
                            }
                            let scalar = 0x10000
                                + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                            let ch = char::from_u32(scalar).ok_or(())?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            // Lone low surrogate.
                            return Err(());
                        } else {
                            let ch = char::from_u32(u32::from(code)).ok_or(())?;
                            out.push(ch);
                        }
                    }
                    _ => return Err(()),
                }
            } else {
                let rest = &self.bytes[self.pos..];
                let special = |b: &u8| matches!(b, b'"' | b'\\' | 0..0x20);
                let plain = &rest[..rest.iter().position(special).unwrap_or(rest.len())];
                // Whole characters: the text is UTF-8 and ends here or goes on with ASCII.
                out.push_str(std::str::from_utf8(plain).map_err(|_| ())?);
                self.pos += plain.len();
            }
        }
        Err(())
    }

    fn parse_hex4(&mut self) -> Result<u16, ()> {
        let slice = self.bytes.get(self.pos..self.pos + 4).ok_or(())?;
        let text = std::str::from_utf8(slice).map_err(|_| ())?;
        let val = u16::from_str_radix(text, 16).map_err(|_| ())?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<Json, ()> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(()),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let token = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| ())?;
        if token == "-0" {
            return Ok(json!({"$float": "-0"}));
        }
        if is_float {
            let x: f64 = token.parse().map_err(|_| ())?;
            Ok(if x.is_infinite() {
                json!({"$float": if x.is_sign_positive() { "inf" } else { "-inf" }})
            } else if x == 0.0 && x.is_sign_negative() {
                json!({"$float": "-0"})
            } else {
                json!({"$float": x})
            })
        } else {
            let safe = token.parse::<i64>().ok();
            let safe = safe.filter(|n| (-MAX_SAFE_INT..=MAX_SAFE_INT).contains(n));
            Ok(safe.map_or_else(|| json!({"$int": token}), |n| json!(n)))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Cursor};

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
    fn bindings_accept_optional_project_files_and_refuse_invalid_shapes() {
        let mut session = Session::new();
        let root_str = session.root.path().to_str().unwrap().to_owned();
        let app_abs = session.root.path().join("app.py");
        let app_str = app_abs.to_str().unwrap().to_owned();
        let nul_path = format!("{root_str}\0bad");

        let invalid_bindings = [
            // Missing required member.
            json!({"files": {}, "lock_files": {}}),
            // Unknown member.
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "extra": {}}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "x-extra": {}}),
            // Non-object original_files / shared_files.
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "original_files": []}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "shared_files": "nope"}),
            // Invalid binding names in original_files / shared_files.
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "original_files": {"Bad Name": app_str}}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "shared_files": {"Bad Name": app_str}}),
            // Relative, empty, or NUL paths in original_files / shared_files.
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "original_files": {"src": "rel/path"}}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "shared_files": {"data": "rel/path"}}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "original_files": {"src": ""}}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "shared_files": {"data": ""}}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "original_files": {"src": nul_path}}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "shared_files": {"data": nul_path}}),
            // Non-array or non-string ignored_names.
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "ignored_names": {}}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "ignored_names": "__pycache__"}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "ignored_names": ["__pycache__", 1]}),
            json!({"files": {}, "lock_files": {}, "artifacts": {}, "ignored_names": [null]}),
        ];

        for bindings in invalid_bindings {
            let reply = session.send(
                "initialize",
                json!({
                    "protocols": ["ata-driver-sequence/0"],
                    "side": "original",
                    "root": root_str,
                    "slots": {"app": "app.py"},
                    "bindings": bindings,
                }),
            );
            assert_eq!(
                reply["error"]["code"], INVALID_PARAMS,
                "{bindings}: {reply}"
            );
        }

        // Valid: empty optional fields.
        let mut empty_session = Session::new();
        let empty_root = empty_session.root.path().to_str().unwrap().to_owned();
        let reply = empty_session.send(
            "initialize",
            json!({
                "protocols": ["ata-driver-sequence/0"],
                "side": "original",
                "root": empty_root,
                "slots": {"app": "app.py"},
                "bindings": {
                    "files": {},
                    "lock_files": {},
                    "artifacts": {},
                    "original_files": {},
                    "shared_files": {},
                    "ignored_names": [],
                },
            }),
        );
        assert!(reply.get("error").is_none(), "{reply}");

        // Valid: populated optional fields.
        let reply = session.send(
            "initialize",
            json!({
                "protocols": ["ata-driver-sequence/0"],
                "side": "original",
                "root": root_str,
                "slots": {"app": "app.py"},
                "bindings": {
                    "files": {},
                    "lock_files": {},
                    "artifacts": {},
                    "original_files": {"src": root_str},
                    "shared_files": {"data": app_str},
                    "ignored_names": ["__pycache__", ".venv"],
                },
            }),
        );
        assert!(reply.get("error").is_none(), "{reply}");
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
            let err = App::start(
                &argv,
                root.path(),
                Duration::from_millis(200),
                DEFAULT_MEMORY_MB,
            )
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
}
