//! The generic `command` driver: the command observation profile (data-model §2.7) over
//! `ata-driver-batch/0` or `ata-driver-sequence/0`, whichever the runner offers.
//!
//! Each `run` step launches the configured program directly, without a shell, with the step's
//! `args` appended, its `stdin` written and closed, and an environment that holds only the
//! configured and the step's variables. A scenario's steps share one run directory, which is empty
//! or holds copies of `run_files`; no scenario sees what another one did there. Points capture the
//! most recent step's `stdout`, `stderr` and `exit_code`, the declared `files`, and with
//! `changed_files` everything that differs from the start of the scenario.
//!
//! Sections, in order:
//! - the JSON-RPC session (`initialize`, `execute`, `begin`, `step`, `shutdown`).
//! - one `run` step: launch, output capture and point records.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, Write},
    path::Path,
    process::Command,
};

use ata_host::{ProgramRun, exit_code, run_program};
use ata_types::{
    json::serde_json::{Map, Value as Json, json},
    scenario::{SCHEMA, Scenario},
    value::{Data, Value},
};

use super::{
    command_config::{Bindings, COMPONENTS, Config, variable},
    command_folder::{Change, RunCopy, RunDirectory},
};
use crate::rpc::{
    self, Handler, INFRASTRUCTURE, MAX_SAFE_INT, METHOD_NOT_FOUND, Rpc, SESSION_STATE,
    check_members, is_digest, plain_extension, read_points,
};

const NAME: &str = "command";
const VERSION: &str = "0.1.0";
const BATCH: &str = "ata-driver-batch/0";
const SEQUENCE: &str = "ata-driver-sequence/0";
/// Bound on each captured stream, each declared output file and all changed files together; a
/// larger capture fails the scenario. Non-normative.
const MAX_CAPTURE: usize = 4 << 20;

/// Serve one driver session: one request per line in, one reply per line out. Returns whether
/// the session ended with `shutdown`.
pub fn serve(input: impl BufRead, output: impl Write) -> io::Result<bool> {
    rpc::serve::<Driver>(input, output)
}

/// Why a step produced no observations: the scenario cannot run (a `failures` entry), or the
/// driver itself failed (a call-wide JSON-RPC error).
#[derive(Debug)]
enum Fault {
    Scenario(String),
    Rpc(Rpc),
}

impl From<Rpc> for Fault {
    fn from(rpc: Rpc) -> Self {
        Self::Rpc(rpc)
    }
}

#[derive(Default)]
struct Driver {
    session: Option<Session>,
    finished: bool,
}

struct Session {
    config: Config,
    sequence: bool,
    /// The copies of `run_files`, once a scenario needed them.
    copy: Option<RunCopy>,
    active: Option<Active>,
}

/// The scenario an `ata-driver-sequence/0` session is running.
struct Active {
    scenario_id: String,
    step_count: u64,
    next: u64,
    directory: RunDirectory,
}

impl Handler for Driver {
    fn dispatch(&mut self, method: &str, params: &Map<String, Json>) -> Result<Json, Rpc> {
        if method == "initialize" {
            return self.initialize(params);
        }
        if !matches!(method, "execute" | "begin" | "step" | "shutdown") {
            return Err(Rpc::new(
                METHOD_NOT_FOUND,
                format!("unknown method {method:?}"),
            ));
        }
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| Rpc::new(SESSION_STATE, "not initialized"))?;
        match method {
            "shutdown" => {
                if !params.is_empty() {
                    return Err(Rpc::params("shutdown takes {}"));
                }
                self.finished = true;
                Ok(Json::Null)
            }
            "execute" if !session.sequence => session.execute(params),
            "begin" | "step" if session.sequence => {
                if method == "begin" {
                    session.begin(params)
                } else {
                    session.step(params)
                }
            }
            _ => Err(Rpc::new(
                SESSION_STATE,
                format!("{method} is not part of the negotiated protocol"),
            )),
        }
    }

    fn finished(&self) -> bool {
        self.finished
    }
}

impl Driver {
    fn initialize(&mut self, params: &Map<String, Json>) -> Result<Json, Rpc> {
        if self.session.is_some() {
            return Err(Rpc::new(SESSION_STATE, "already initialized"));
        }
        check_members(
            params,
            &["protocols", "side", "root", "slots", "bindings"],
            "initialize",
        )
        .map_err(Rpc::params)?;
        let protocol = params
            .get("protocols")
            .and_then(Json::as_array)
            .and_then(|offered| {
                offered
                    .iter()
                    .filter_map(Json::as_str)
                    .find(|protocol| [BATCH, SEQUENCE].contains(protocol))
            })
            .ok_or_else(|| Rpc::params(format!("protocols must include {BATCH} or {SEQUENCE}")))?;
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
        let _ = root;
        let slots = params
            .get("slots")
            .and_then(Json::as_object)
            .ok_or_else(|| Rpc::params("slots must be an object"))?;
        let bindings = Bindings::read(params.get("bindings")).map_err(Rpc::params)?;
        let config = Config::read(slots, bindings).map_err(Rpc::params)?;
        let sequence = protocol == SEQUENCE;
        self.session = Some(Session {
            config,
            sequence,
            copy: None,
            active: None,
        });
        Ok(json!({
            "protocol": protocol,
            "name": NAME,
            "version": VERSION,
            "execution": if sequence { "sequence" } else { "batch" },
            "observations": COMPONENTS,
        }))
    }
}

impl Session {
    /// The directory for the next scenario, which holds nothing of an earlier one.
    fn run_directory(&mut self) -> Result<RunDirectory, Rpc> {
        let mut directory = || {
            let Some(run_files) = &self.config.run_files else {
                return RunDirectory::empty();
            };
            // Taken out, so that a copy that could not be renewed is not used again.
            let copy = match self.copy.take() {
                None => RunCopy::new(run_files, &self.config.ignored_names)?,
                Some(mut copy) => {
                    copy.renew()?;
                    copy
                }
            };
            self.copy.insert(copy).directory()
        };
        directory().map_err(|err| {
            Rpc::new(
                INFRASTRUCTURE,
                format!("cannot create a run directory: {err}"),
            )
        })
    }

    fn execute(&mut self, params: &Map<String, Json>) -> Result<Json, Rpc> {
        check_members(params, &["scenarios"], "execute").map_err(Rpc::params)?;
        let scenarios = params
            .get("scenarios")
            .and_then(Json::as_array)
            .ok_or_else(|| Rpc::params("scenarios must be an array"))?;
        let mut assigned = Vec::with_capacity(scenarios.len());
        for item in scenarios {
            let pair = item
                .as_object()
                .filter(|pair| pair.len() == 2)
                .and_then(|pair| Some((pair.get("scenario_id")?.as_str()?, pair.get("body")?)))
                .filter(|(id, _)| is_digest(id))
                .ok_or_else(|| Rpc::params("each scenario is exactly {scenario_id, body}"))?;
            assigned.push(pair);
        }
        let mut observations = Vec::new();
        let mut failures = Vec::new();
        for (id, body) in assigned {
            match self.scenario(id, body) {
                Ok(records) => observations.extend(records),
                Err(Fault::Scenario(reason)) => {
                    failures.push(json!({"scenario_id": id, "reason": reason}));
                }
                Err(Fault::Rpc(rpc)) => return Err(rpc),
            }
        }
        Ok(json!({"observations": observations, "failures": failures}))
    }

    /// Run one whole scenario in a run directory of its own.
    fn scenario(&mut self, id: &str, body: &Json) -> Result<Vec<Json>, Fault> {
        let scenario = Scenario::from_body(body.clone())
            .map_err(|err| Fault::Scenario(format!("malformed scenario body: {err}")))?;
        if scenario.scenario_id != id {
            return Err(Fault::Scenario(
                "scenario_id does not match the body".into(),
            ));
        }
        let mut anchored: BTreeMap<u64, Vec<(String, Vec<String>)>> = BTreeMap::new();
        for point in scenario.points() {
            supported(&point.components)?;
            let step = scenario.body["points"][&point.name]["after_step"]
                .as_u64()
                .expect("validated after_step");
            anchored
                .entry(step)
                .or_default()
                .push((point.name, point.components));
        }
        let steps = scenario.body["steps"].as_array().expect("validated steps");
        let runs = steps
            .iter()
            .map(|step| read_step(step).map_err(Fault::Scenario))
            .collect::<Result<Vec<_>, _>>()?;
        let directory = self.run_directory()?;
        let mut records = Vec::new();
        for (index, run) in runs.iter().enumerate() {
            let captured = self.config.run(&directory, run, index as u64)?;
            let points = anchored.remove(&(index as u64)).unwrap_or_default();
            let copy = self.copy.as_ref();
            let seen = self
                .config
                .records(id, &directory, copy, &captured, &points)?;
            records.extend(seen);
        }
        Ok(records)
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
            .ok_or_else(|| Rpc::params("scenario_id must be a sha256 digest"))?;
        let step_count = params
            .get("step_count")
            .and_then(Json::as_u64)
            .filter(|count| (1..=MAX_SAFE_INT as u64).contains(count))
            .ok_or_else(|| Rpc::params("step_count must be a positive integer"))?;
        let directory = self.run_directory()?;
        self.active = Some(Active {
            scenario_id: scenario_id.to_owned(),
            step_count,
            next: 0,
            directory,
        });
        Ok(Json::Null)
    }

    fn step(&mut self, params: &Map<String, Json>) -> Result<Json, Rpc> {
        let active = self
            .active
            .as_mut()
            .ok_or_else(|| Rpc::new(SESSION_STATE, "no active scenario"))?;
        check_members(params, &["scenario_id", "index", "step", "points"], "step")
            .map_err(Rpc::params)?;
        if params.get("scenario_id").and_then(Json::as_str) != Some(&active.scenario_id) {
            return Err(Rpc::new(
                SESSION_STATE,
                format!("step outside the active scenario {}", active.scenario_id),
            ));
        }
        if params.get("index").and_then(Json::as_u64) != Some(active.next) {
            return Err(Rpc::new(
                SESSION_STATE,
                format!("expected step index {}", active.next),
            ));
        }
        let points = read_points(params.get("points")).map_err(Rpc::params)?;
        let step = params
            .get("step")
            .ok_or_else(|| Rpc::params("step requires a step"))?;
        let outcome = supported_points(&points)
            .and_then(|()| read_step(step).map_err(Fault::Scenario))
            .and_then(|run| self.config.run(&active.directory, &run, active.next))
            .and_then(|captured| {
                let (id, copy) = (&active.scenario_id, self.copy.as_ref());
                self.config
                    .records(id, &active.directory, copy, &captured, &points)
            });
        active.next += 1;
        let last = active.next == active.step_count;
        let reply = match outcome {
            Ok(records) => json!({"observations": records}),
            Err(Fault::Scenario(reason)) => json!({"failure": {"reason": reason}}),
            Err(Fault::Rpc(rpc)) => {
                self.active = None;
                return Err(rpc);
            }
        };
        if last || reply.get("failure").is_some() {
            self.active = None;
        }
        Ok(reply)
    }
}

fn supported(components: &[String]) -> Result<(), Fault> {
    match components
        .iter()
        .find(|component| !COMPONENTS.contains(&component.as_str()))
    {
        Some(component) => Err(Fault::Scenario(format!(
            "unsupported component {component:?}"
        ))),
        None => Ok(()),
    }
}

fn supported_points(points: &[(String, Vec<String>)]) -> Result<(), Fault> {
    points
        .iter()
        .try_for_each(|(_, components)| supported(components))
}

impl Config {
    /// Launch the program for the step with this `index` in `directory` and capture its output.
    fn run(&self, directory: &RunDirectory, run: &Run, index: u64) -> Result<Captured, Fault> {
        // An absolute path stays what it is.
        let mut command = Command::new(directory.path.join(&self.executable));
        command
            .args(&self.arguments)
            .args(&run.args)
            .current_dir(&directory.path)
            .env_clear()
            .envs(&self.env)
            .envs(run.env.iter().map(|(key, value)| (key, value)));
        let ended = run_program(&mut command, run.stdin.clone(), self.timeout, MAX_CAPTURE)
            .map_err(|err| {
                let reason = format!("cannot run {}: {err}", self.executable.display());
                // It could start before, so this scenario itself broke its copy of the program.
                if index > 0 && self.executable.is_relative() {
                    return Fault::Scenario(reason);
                }
                Rpc::new(INFRASTRUCTURE, reason).into()
            })?;
        let ProgramRun::Finished {
            status,
            stdout,
            stderr,
        } = ended
        else {
            return Err(Fault::Scenario(format!(
                "the program did not finish within {} s",
                self.timeout.as_secs()
            )));
        };
        let exit_code = exit_code(status).ok_or_else(|| {
            Fault::Scenario(format!("the program ended without an exit code: {status}"))
        })?;
        for (stream, capture) in [("stdout", &stdout), ("stderr", &stderr)] {
            if capture.truncated {
                return Err(Fault::Scenario(format!(
                    "{stream} exceeds {MAX_CAPTURE} bytes"
                )));
            }
        }
        Ok(Captured {
            stdout: directory.outward(stdout.bytes),
            stderr: directory.outward(stderr.bytes),
            exit_code,
        })
    }

    /// The observation records of the `points` anchored after a step.
    fn records(
        &self,
        id: &str,
        directory: &RunDirectory,
        copy: Option<&RunCopy>,
        captured: &Captured,
        points: &[(String, Vec<String>)],
    ) -> Result<Vec<Json>, Fault> {
        let (mut files, mut changed_files) = (None, None);
        let mut records = Vec::with_capacity(points.len());
        for (point, components) in points {
            let mut observation = Map::new();
            for component in components {
                let value = match component.as_str() {
                    "stdout" => bytes(captured.stdout.clone()),
                    "stderr" => bytes(captured.stderr.clone()),
                    "exit_code" => json!(captured.exit_code),
                    "files" => {
                        if files.is_none() {
                            files = Some(self.files(directory)?);
                        }
                        files.clone().expect("captured files")
                    }
                    "changed_files" => {
                        if changed_files.is_none() {
                            changed_files = Some(self.changed_files(directory, copy)?);
                        }
                        changed_files.clone().expect("captured changes")
                    }
                    other => {
                        return Err(Fault::Scenario(format!("unsupported component {other:?}")));
                    }
                };
                observation.insert(component.clone(), value);
            }
            records.push(json!({
                "schema": SCHEMA,
                "scenario_id": id,
                "point": point,
                "observation": observation,
            }));
        }
        Ok(records)
    }

    /// The declared output files present in `directory`, in declaration order.
    fn files(&self, directory: &RunDirectory) -> Result<Json, Fault> {
        let mut entries = Vec::new();
        for (name, path) in &self.output_files {
            let path = directory.path.join(path);
            let metadata = match fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(Fault::Scenario(format!("output file {name:?}: {err}")));
                }
            };
            if !metadata.is_file() {
                return Err(Fault::Scenario(format!(
                    "output file {name:?} is not a regular file"
                )));
            }
            if metadata.len() > MAX_CAPTURE as u64 {
                return Err(Fault::Scenario(format!(
                    "output file {name:?} exceeds {MAX_CAPTURE} bytes"
                )));
            }
            let content = fs::read(&path)
                .map_err(|err| Fault::Scenario(format!("output file {name:?}: {err}")))?;
            entries.push((
                value(Data::String(name.clone())),
                value(Data::Bytes(directory.outward(content))),
            ));
        }
        Ok(value(Data::Map(entries)).to_json())
    }

    /// Everything that the scenario changed in `directory` so far, in order of the paths.
    fn changed_files(
        &self,
        directory: &RunDirectory,
        copy: Option<&RunCopy>,
    ) -> Result<Json, Fault> {
        let changes = directory
            .changes(copy, &self.ignored_names, MAX_CAPTURE as u64)
            .map_err(|err| Fault::Scenario(format!("changed files: {err}")))?;
        let text = |text: &str| value(Data::String(text.to_owned()));
        let entries = changes.into_iter().map(|(path, change)| {
            let change = match change {
                Change::File(content) => Data::Bytes(content),
                Change::Link(target) => Data::Map(vec![(text("link"), text(&target))]),
                Change::EmptyFolder => Data::Map(vec![(text("folder"), value(Data::Bool(true)))]),
                Change::Gone => Data::Null,
            };
            (text(&path), value(change))
        });
        Ok(value(Data::Map(entries.collect())).to_json())
    }
}

/// One `run` step's input.
#[derive(Debug, Default)]
struct Run {
    args: Vec<String>,
    stdin: Vec<u8>,
    env: Vec<(String, String)>,
}

struct Captured {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    exit_code: i64,
}

/// Decode a step: `action` `"run"` and an input `$map` with `args`, optional `stdin` and `env`.
fn read_step(step: &Json) -> Result<Run, String> {
    let step = step.as_object().ok_or("a step must be an object")?;
    for (key, value) in step {
        if !matches!(key.as_str(), "action" | "input") && !plain_extension(key, value, "step")? {
            return Err(format!("unexpected step member {key:?}"));
        }
    }
    if step.get("action").and_then(Json::as_str) != Some("run") {
        return Err("step action must be \"run\"".into());
    }
    let input = step.get("input").ok_or("a run step requires input")?;
    let input = Value::from_json(input).map_err(|err| format!("run input: {err}"))?;
    let Data::Map(entries) = input.data else {
        return Err("run input must be a $map".into());
    };
    let mut run = Run::default();
    let mut has_args = false;
    for (key, value) in entries {
        let Data::String(key) = key.data else {
            return Err("run input keys must be strings".into());
        };
        match (key.as_str(), value.data) {
            ("args", Data::List(items)) => {
                has_args = true;
                for item in items {
                    match item.data {
                        Data::String(arg) if !arg.contains('\0') => run.args.push(arg),
                        _ => return Err("args must be a list of strings without NUL".into()),
                    }
                }
            }
            ("stdin", Data::Bytes(bytes)) => run.stdin = bytes,
            ("env", Data::Map(vars)) => {
                for (name, value) in vars {
                    let (Data::String(name), Data::String(value)) = (name.data, value.data) else {
                        return Err("env must map strings to strings".into());
                    };
                    variable(&name, &value)?;
                    run.env.push((name, value));
                }
            }
            ("args" | "stdin" | "env", _) => {
                return Err(format!("run input {key:?} has the wrong type"));
            }
            _ => return Err(format!("unexpected run input key {key:?}")),
        }
    }
    if !has_args {
        return Err("run input requires args".into());
    }
    Ok(run)
}

fn value(data: Data) -> Value {
    Value { data, native: None }
}

fn bytes(content: Vec<u8>) -> Json {
    value(Data::Bytes(content)).to_json()
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use tempfile::TempDir;

    use ata_types::{
        json::{parse_strict, serde_json::json},
        scenario::SCHEMA,
    };

    use super::*;
    use crate::rpc::{INVALID_PARAMS, PARSE_ERROR};

    /// A program whose behavior each step selects through its first argument. It echoes its stdin
    /// to stdout and its arguments to stderr, and exits with the number of arguments.
    const PROGRAM: &str = r#"
import os, sys, time
args = sys.argv[1:]
data = sys.stdin.buffer.read()
if args[:1] == ["write"]:
    open(args[1], "w").write(args[2])
elif args[:1] == ["cat"]:
    sys.stdout.buffer.write(open(args[1], "rb").read())
elif args[:1] == ["env"]:
    sys.stdout.buffer.write(os.environ.get(args[1], "<unset>").encode())
elif args[:1] == ["cwd"]:
    sys.stdout.buffer.write(str(len(os.listdir("."))).encode())
elif args[:1] == ["mkdir"]:
    os.mkdir(args[1])
elif args[:1] == ["sleep"]:
    time.sleep(30)
elif args[:1] == ["kill"]:
    os.kill(os.getpid(), 9)
sys.stdout.buffer.write(data)
sys.stderr.write("err:" + ",".join(args))
sys.exit(len(args))
"#;

    struct Session {
        driver: Driver,
        root: TempDir,
        id: u64,
    }

    impl Session {
        fn new() -> Self {
            Self {
                driver: Driver::default(),
                root: tempfile::tempdir().unwrap(),
                id: 0,
            }
        }

        /// Send one request and return its whole reply.
        fn send(&mut self, method: &str, params: Json) -> Json {
            self.id += 1;
            let request =
                json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params});
            let reply = self.driver.handle(request.to_string().as_bytes()).unwrap();
            let reply = parse_strict(&reply).unwrap();
            assert_eq!(reply["id"], self.id);
            reply
        }

        fn call(&mut self, method: &str, params: Json) -> Json {
            let reply = self.send(method, params);
            assert!(reply.get("error").is_none(), "{reply}");
            reply["result"].clone()
        }

        fn error(&mut self, method: &str, params: Json) -> (i64, String) {
            let reply = self.send(method, params);
            let error = &reply["error"];
            (
                error["code"].as_i64().unwrap(),
                error["message"].as_str().unwrap().to_owned(),
            )
        }

        fn initialize_params(&self, protocol: &str, slots: Json) -> Json {
            json!({
                "protocols": [protocol],
                "side": "original",
                "root": self.root.path().to_str().unwrap(),
                "slots": slots,
                "bindings": {"files": {}, "lock_files": {}, "artifacts": {}},
            })
        }

        fn start(protocol: &str, slots: Json) -> Self {
            let mut session = Self::new();
            let params = session.initialize_params(protocol, slots);
            let result = session.call("initialize", params);
            assert_eq!(result["protocol"], protocol);
            assert_eq!(result["name"], "command");
            assert_eq!(result["version"], VERSION);
            assert_eq!(
                result["observations"],
                json!(["stdout", "stderr", "exit_code", "files", "changed_files"])
            );
            session
        }

        fn execute(&mut self, bodies: &[Json]) -> Json {
            let scenarios: Vec<_> = bodies
                .iter()
                .map(|body| Scenario::from_body(body.clone()).unwrap().to_json())
                .collect();
            self.call("execute", json!({"scenarios": scenarios}))
        }
    }

    fn slots(extra: Json) -> Json {
        let mut slots = json!({"program": ["python3", "-c", PROGRAM]});
        for (key, value) in extra.as_object().unwrap() {
            slots[key] = value.clone();
        }
        slots
    }

    fn run(args: &[&str]) -> Json {
        json!({"action": "run", "input": {"$map": [["args", args]]}})
    }

    fn id(body: &Json) -> String {
        Scenario::from_body(body.clone()).unwrap().scenario_id
    }

    fn observation<'a>(reply: &'a Json, body: &Json, point: &str) -> &'a Json {
        let id = id(body);
        let records: Vec<_> = reply["observations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|record| record["scenario_id"] == id.as_str() && record["point"] == point)
            .collect();
        assert_eq!(records.len(), 1, "{reply}");
        assert_eq!(records[0]["schema"], SCHEMA);
        &records[0]["observation"]
    }

    fn failure(reply: &Json, body: &Json) -> String {
        let id = id(body);
        reply["failures"]
            .as_array()
            .unwrap()
            .iter()
            .find(|failure| failure["scenario_id"] == id.as_str())
            .unwrap_or_else(|| panic!("no failure for {id}: {reply}"))["reason"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn b64(text: &str) -> Json {
        bytes(text.as_bytes().to_vec())
    }

    #[test]
    fn batch_runs_each_scenario_in_its_own_directory() {
        let mut session = batch(json!({
            "output_files": ["out.txt", "sub/missing.txt"],
            "env": {"BASE": "slot", "KEPT": "slot"},
        }));
        let steps = json!({
            "steps": [
                run(&["write", "out.txt", "hi"]),
                {"action": "run", "input": {"$map": [["args", ["cat", "out.txt"]], ["stdin", {"$bytes": "SU4="}]]}},
            ],
            "points": {
                "written": {"after_step": 0, "components": ["files", "exit_code"]},
                "read": {"after_step": 1, "components": ["stdout", "stderr", "exit_code", "files"]},
            },
        });
        let fresh = json!({
            "steps": [run(&["cwd"])],
            "points": {"done": {"after_step": 0, "components": ["stdout", "files"]}},
        });
        let env = json!({
            "steps": [
                {"action": "run", "input": {"$map": [["args", ["env", "BASE"]], ["env", {"$map": [["BASE", "step"]]}]]}},
                run(&["env", "KEPT"]),
                run(&["env", "HOME"]),
            ],
            "points": {
                "step-wins": {"after_step": 0, "components": ["stdout"]},
                "slot": {"after_step": 1, "components": ["stdout"]},
                "cleared": {"after_step": 2, "components": ["stdout"]},
            },
        });
        let reply = session.execute(&[steps.clone(), fresh.clone(), env.clone()]);
        assert_eq!(reply["failures"], json!([]), "{reply}");

        let written = observation(&reply, &steps, "written");
        assert_eq!(written["exit_code"], 3);
        assert_eq!(
            written["files"],
            json!({"$map": [["out.txt", {"$bytes": "aGk="}]]})
        );
        let read = observation(&reply, &steps, "read");
        assert_eq!(read["stdout"], b64("hiIN"));
        assert_eq!(read["stderr"], b64("err:cat,out.txt"));
        assert_eq!(read["exit_code"], 2);
        assert_eq!(read["files"], written["files"]);

        // The next scenario starts in an empty directory: the earlier file is gone.
        let fresh = observation(&reply, &fresh, "done");
        assert_eq!(fresh["stdout"], b64("0"));
        assert_eq!(fresh["files"], json!({"$map": []}));

        assert_eq!(
            observation(&reply, &env, "step-wins")["stdout"],
            b64("step")
        );
        assert_eq!(observation(&reply, &env, "slot")["stdout"], b64("slot"));
        assert_eq!(
            observation(&reply, &env, "cleared")["stdout"],
            b64("<unset>")
        );
    }

    #[test]
    fn scenario_failures_stay_local() {
        let mut session = batch(json!({"timeout_seconds": 1}));
        let good = json!({
            "steps": [run(&["ok"])],
            "points": {"done": {"after_step": 0, "components": ["exit_code"]}},
        });
        let result = json!({
            "steps": [run(&[])],
            "points": {"done": {"after_step": 0, "components": ["result"]}},
        });
        let slow = json!({
            "steps": [run(&["sleep"])],
            "points": {"done": {"after_step": 0, "components": ["exit_code"]}},
        });
        let reply = session.execute(&[good.clone(), result.clone(), slow.clone()]);
        assert_eq!(observation(&reply, &good, "done")["exit_code"], 1);
        assert!(failure(&reply, &result).contains("unsupported component"));
        assert!(failure(&reply, &slow).contains("did not finish within 1 s"));
        assert_eq!(reply["observations"].as_array().unwrap().len(), 1);

        // A declared output path that is a directory fails the scenario and discards its earlier
        // points.
        let mut session = batch(json!({"output_files": ["made"]}));
        let made = json!({
            "steps": [run(&["write", "x", ""]), run(&["mkdir", "made"])],
            "points": {"first": {"after_step": 0, "components": ["exit_code"]}, "second": {"after_step": 1, "components": ["files"]}},
        });
        let reply = session.execute(std::slice::from_ref(&made));
        assert!(failure(&reply, &made).contains("not a regular file"));
        assert_eq!(reply["observations"], json!([]));
    }

    #[cfg(unix)]
    #[test]
    fn a_program_ended_by_a_signal_has_no_exit_code() {
        let mut session = batch(json!({}));
        let killed = json!({
            "steps": [run(&["kill"])],
            "points": {"done": {"after_step": 0, "components": ["exit_code"]}},
        });
        let reply = session.execute(std::slice::from_ref(&killed));
        assert!(failure(&reply, &killed).contains("without an exit code"));
    }

    #[test]
    fn sequence_keeps_the_directory_until_the_last_step() {
        let mut session = Session::start(SEQUENCE, slots(json!({"output_files": ["out.txt"]})));
        let scenario = format!("sha256:{}", "1".repeat(64));
        assert_eq!(
            session.call("begin", json!({"scenario_id": scenario, "step_count": 2})),
            Json::Null
        );
        let points = json!({"written": ["files"]});
        let first = session.call(
        "step",
        json!({"scenario_id": scenario, "index": 0, "step": run(&["write", "out.txt", "v"]), "points": points}),
    );
        assert_eq!(
            first["observations"][0]["observation"]["files"],
            json!({"$map": [["out.txt", {"$bytes": "dg=="}]]})
        );
        assert_eq!(first["observations"][0]["point"], "written");
        // Out-of-order steps are protocol errors, not retries.
        let (code, _) = session.error(
            "step",
            json!({"scenario_id": scenario, "index": 0, "step": run(&[]), "points": {}}),
        );
        assert_eq!(code, SESSION_STATE);
        let second = session.call(
        "step",
        json!({"scenario_id": scenario, "index": 1, "step": run(&["cat", "out.txt"]), "points": {"read": ["stdout"]}}),
    );
        assert_eq!(second["observations"][0]["observation"]["stdout"], b64("v"));
        assert!(session.driver.session.as_ref().unwrap().active.is_none());

        // A failed step ends its scenario; the next one starts fresh.
        let other = format!("sha256:{}", "2".repeat(64));
        session.call("begin", json!({"scenario_id": other, "step_count": 3}));
        let failed = session.call(
            "step",
            json!({"scenario_id": other, "index": 0, "step": {"action": "call"}, "points": {}}),
        );
        assert!(
            failed["failure"]["reason"]
                .as_str()
                .unwrap()
                .contains("\"run\"")
        );
        let (code, message) = session.error(
            "step",
            json!({"scenario_id": other, "index": 1, "step": run(&[]), "points": {}}),
        );
        assert_eq!(
            (code, message.as_str()),
            (SESSION_STATE, "no active scenario")
        );
        session.call("begin", json!({"scenario_id": other, "step_count": 1}));
        let fresh = session.call(
        "step",
        json!({"scenario_id": other, "index": 0, "step": run(&["cwd"]), "points": {"done": ["stdout", "files"]}}),
    );
        assert_eq!(
            fresh["observations"][0]["observation"],
            json!({"stdout": b64("0"), "files": {"$map": []}})
        );
        let (code, _) = session.error("execute", json!({"scenarios": []}));
        assert_eq!(code, SESSION_STATE);
    }

    #[test]
    fn rejects_malformed_requests_and_configuration() {
        let mut session = Session::new();
        let reply = parse_strict(&session.driver.handle(b"{").unwrap()).unwrap();
        assert_eq!(reply["error"]["code"], PARSE_ERROR);
        assert_eq!(reply["id"], Json::Null);
        assert!(
            session
                .driver
                .handle(br#"{"jsonrpc":"2.0","method":"shutdown"}"#)
                .is_none()
        );
        assert_eq!(session.error("execute", json!({})).0, SESSION_STATE);
        assert_eq!(session.error("frobnicate", json!({})).0, METHOD_NOT_FOUND);

        let root = session.root.path().to_owned();
        std::fs::create_dir(root.join("bin")).unwrap();
        let tool = root.join("bin/tool");
        let missing = root.join("bin/missing");
        let batch_file = root.join("bin/run.bat");
        std::fs::write(&tool, "").unwrap();
        std::fs::write(&batch_file, "").unwrap();
        let bindings = json!({
            "files": {
                "tool": tool.to_str().unwrap(),
                "missing": missing.to_str().unwrap(),
                "batch": batch_file.to_str().unwrap(),
            },
            "lock_files": {},
            "artifacts": {
                "built": tool.to_str().unwrap(),
            },
        });
        for (slots, detail) in [
            (json!({}), "slot program"),
            (json!({"program": []}), "slot program"),
            (json!({"program": ["bin/tool"]}), "is a path"),
            (
                json!({"program": [{"path": "bin/tool"}]}),
                "program elements",
            ),
            (
                json!({"program": ["python3", {"path": "bin/tool"}]}),
                "program elements",
            ),
            (json!({"program": [{"file": "missing"}]}), "not a file"),
            (json!({"program": [{"file": "batch"}]}), "batch files"),
            (
                json!({"program": ["python3", {"file": "unknown"}]}),
                "unknown file binding",
            ),
            (
                json!({"program": ["python3", {"artifact": "unknown"}]}),
                "unknown artifact binding",
            ),
            (
                json!({"program": ["python3", {"file": "tool", "artifact": "built"}]}),
                "program elements",
            ),
            (json!({"program": ["ata-no-such-program"]}), "not on PATH"),
            (
                json!({"program": [{"file": "tool"}], "cwd": "."}),
                "unknown slot",
            ),
            (
                json!({"program": ["python3"], "output_files": ["a", "a"]}),
                "distinct",
            ),
            (
                json!({"program": ["python3"], "output_files": ["/abs"]}),
                "portable",
            ),
            (
                json!({"program": ["python3"], "env": {"A=B": "x"}}),
                "invalid environment",
            ),
            (
                json!({"program": ["python3"], "timeout_seconds": 0}),
                "timeout_seconds",
            ),
            (
                json!({"program": ["python3"], "observations": ["result"]}),
                "unsupported observation",
            ),
        ] {
            let mut params = session.initialize_params(BATCH, slots.clone());
            params["bindings"] = bindings.clone();
            let (code, message) = session.error("initialize", params);
            assert_eq!(code, INVALID_PARAMS, "{slots}");
            assert!(message.contains(detail), "{slots}: {message}");
        }
        let mut bad_bindings = session.initialize_params(BATCH, slots(json!({})));
        bad_bindings["bindings"] = json!({"files": {}});
        assert_eq!(session.error("initialize", bad_bindings).0, INVALID_PARAMS);

        let mut params = session.initialize_params(BATCH, slots(json!({})));
        params["protocols"] = json!(["ata-driver-stream/0"]);
        assert_eq!(session.error("initialize", params).0, INVALID_PARAMS);

        let mut params = session.initialize_params(
            BATCH,
            json!({"program": [{"file": "tool"}, {"artifact": "built"}]}),
        );
        params["bindings"] = bindings;
        session.call("initialize", params.clone());
        assert_eq!(session.error("initialize", params).0, SESSION_STATE);
        assert_eq!(
            session
                .error(
                    "begin",
                    json!({"scenario_id": format!("sha256:{}", "0".repeat(64)), "step_count": 1})
                )
                .0,
            SESSION_STATE
        );
        assert_eq!(session.call("shutdown", json!({})), Json::Null);
        assert!(session.driver.finished);
    }

    #[test]
    fn conformance_runs_succeed_or_fail_per_scenario() {
        let cases = parse_strict(
            &std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/command/cases.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let mut session = batch(json!({"output_files": ["out.txt"]}));
        for case in cases["runs"].as_array().unwrap() {
            let body = &case["body"];
            let reply = session.execute(std::slice::from_ref(body));
            let failed = reply["failures"].as_array().unwrap().len();
            assert_eq!(
                failed == 0,
                case["valid"] == true,
                "{}: {reply}",
                case["name"]
            );
            if failed == 0 {
                let points = body["points"].as_object().unwrap().len();
                assert_eq!(reply["observations"].as_array().unwrap().len(), points);
            }
        }
    }

    #[test]
    fn step_rejects_an_invalid_point_name() {
        let mut session = Session::start(SEQUENCE, slots(json!({})));
        let scenario = format!("sha256:{}", "1".repeat(64));
        session.call("begin", json!({"scenario_id": scenario, "step_count": 1}));
        let mut step = |points: Json| {
            session.error(
                "step",
                json!({"scenario_id": scenario, "index": 0, "step": run(&[]), "points": points}),
            )
        };
        assert_eq!(
            step(json!({"Bad Name": ["stdout"]})),
            (
                INVALID_PARAMS,
                "points must map point names to component arrays".to_owned()
            )
        );
        assert_eq!(
            step(json!({"seen": []})),
            (
                INVALID_PARAMS,
                "point \"seen\" needs a non-empty components array".to_owned()
            )
        );
    }

    #[test]
    fn replies_are_canonical_json() {
        let mut driver = Driver::default();
        let reply = driver
            .handle(br#"{"jsonrpc":"2.0","id":-0,"method":"frobnicate"}"#)
            .unwrap();
        assert_eq!(
            reply,
            r#"{"error":{"code":-32601,"message":"unknown method \"frobnicate\""},"id":0,"jsonrpc":"2.0"}"#
        );
    }

    #[test]
    fn extension_members_must_be_plain_json() {
        let mut session = Session::new();
        let mut params = session.initialize_params(BATCH, slots(json!({})));
        params["x-note"] = json!(9_007_199_254_740_993_u64);
        let (code, message) = session.error("initialize", params);
        assert_eq!(code, INVALID_PARAMS);
        assert!(
            message.starts_with("invalid initialize member \"x-note\""),
            "{message}"
        );
        let params =
            session.initialize_params(BATCH, slots(json!({"x-note": 9_007_199_254_740_993_u64})));
        let (code, message) = session.error("initialize", params);
        assert_eq!(code, INVALID_PARAMS);
        assert!(
            message.starts_with("invalid slot member \"x-note\""),
            "{message}"
        );
    }

    #[test]
    fn serve_stops_after_shutdown() {
        let root = tempfile::tempdir().unwrap();
        let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocols": [BATCH], "side": "target", "root": root.path().to_str().unwrap(),
            "slots": slots(json!({})), "bindings": {"files": {}, "lock_files": {}, "artifacts": {}},
        }});
        let input = format!(
            "{initialize}\n{}\n{}\n",
            json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown", "params": {}}),
        );
        let mut output = Vec::new();
        assert!(serve(Cursor::new(input), &mut output).unwrap());
        let replies: Vec<_> = std::str::from_utf8(&output).unwrap().lines().collect();
        assert_eq!(replies.len(), 2);
        assert_eq!(
            parse_strict(replies[1]).unwrap(),
            json!({"jsonrpc": "2.0", "id": 2, "result": null})
        );
        assert!(!serve(Cursor::new(""), &mut Vec::new()).unwrap());
    }

    /// A batch session on the test program.
    fn batch(extra: Json) -> Session {
        Session::start(BATCH, slots(extra))
    }
}
