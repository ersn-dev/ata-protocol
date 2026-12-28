//! The runner-side driver session: launches a tool driver over the line protocol, negotiates
//! `initialize` and runs the selection with the driver's declared exchange.
//!
//! - `Client`, `negotiation`: the JSON-RPC session, its transport and the `initialize` check.
//! - `batch`: one `execute` request per scenario, with per-scenario timeout isolation and
//!   validation of each `{observations, failures}` reply.
//! - `sequence` (`ata-driver-sequence/0`): `begin`, then one `step` per scenario step with the
//!   points anchored after it. The runner buffers a scenario's records and discards them if a
//!   later step reports a failure. Only the runner and the driver see steps; the reply to the
//!   host is the same point-keyed `{observations, failures}` as a batch.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::Path,
    process::Command,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

use ata_types::{
    json::{
        serde_json::{self, Map, Value as Json, json},
        validate_plain,
    },
    scenario::{ExecutionReply, Failure, PointObservation, SCHEMA, Scenario, is_name},
};

use crate::{ProcessTree, json, process};

/// The driver protocol negotiated for a declared execution shape.
pub(crate) fn protocol(execution: &str) -> Option<&'static str> {
    match execution {
        "batch" => Some("ata-driver-batch/0"),
        "sequence" => Some("ata-driver-sequence/0"),
        _ => None,
    }
}
const TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum consecutive scenario timeouts before the runner stops failing fast.
const MAX_CONSECUTIVE_TIMEOUTS: usize = 3;
/// Bound on one JSON-RPC line from a driver, which may carry a whole batch's observations.
/// Non-normative.
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(1);

#[derive(Debug)]
enum CallError {
    Timeout(String),
    Other(String),
}

impl CallError {
    fn into_message(self) -> String {
        match self {
            Self::Timeout(msg) | Self::Other(msg) => msg,
        }
    }
}

type Exchange = (Json, bool);

pub(crate) struct Client {
    tree: ProcessTree,
    /// The end of the driver's stderr.
    stderr: Option<Receiver<Vec<u8>>>,
    requests: Sender<Exchange>,
    replies: Receiver<Result<Json, String>>,
    id: u64,
    timeout: Duration,
}

impl Client {
    pub(crate) fn start(command: &mut Command) -> Result<Self, String> {
        Self::start_with_timeout(command, TIMEOUT)
    }

    fn start_with_timeout(command: &mut Command, timeout: Duration) -> Result<Self, String> {
        let mut tree = ProcessTree::spawn(command)
            .map_err(|err| format!("cannot start driver {:?}: {err}", command.get_program()))?;
        let mut stdin = BufWriter::new(tree.stdin.take().expect("piped stdin"));
        let mut stdout = BufReader::new(tree.stdout.take().expect("piped stdout"));
        let (requests, incoming) = mpsc::channel::<Exchange>();
        let (outgoing, replies) = mpsc::channel();
        let stderr = process::drain(tree.stderr.take());
        if let Err(err) = thread::Builder::new()
            .name("ata-driver-stdio".into())
            .spawn(move || {
                let mut line = Vec::new();
                while let Ok((request, final_reply)) = incoming.recv() {
                    let result = exchange(&mut stdin, &mut stdout, request, &mut line, final_reply);
                    let stop = final_reply || result.is_err();
                    if outgoing.send(result).is_err() || stop {
                        break;
                    }
                }
            })
        {
            return Err(format!("cannot start driver I/O: {err}"));
        }
        Ok(Self {
            tree,
            stderr,
            requests,
            replies,
            id: 0,
            timeout,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn initialize(
        &mut self,
        side: &str,
        root: &Path,
        slots: Json,
        bindings: Json,
        name: &str,
        version: &str,
        execution: &str,
        declared: &[String],
    ) -> Result<(), String> {
        let root = root.to_str().ok_or("driver root must be UTF-8")?;
        let protocol = protocol(execution)
            .ok_or_else(|| format!("unsupported execution shape {execution:?}"))?;
        self.call(
            "initialize",
            json!({"protocols":[protocol], "side":side, "root":root, "slots":slots, "bindings":bindings}),
            |result| negotiation(&result, name, version, execution, declared),
        )
        .map_err(|err| {
            // No input was sent yet, so what the driver wrote can be told.
            let _ = self.tree.terminate();
            process::with_stderr(err, self.stderr.as_ref())
        })
    }

    pub(crate) fn finish(mut self) -> Result<(), String> {
        let start = Instant::now();
        self.call("shutdown", json!({}), |result| {
            if result.is_null() {
                Ok(())
            } else {
                Err("shutdown must return null".into())
            }
        })?;
        loop {
            match self
                .tree
                .try_finish()
                .map_err(|err| format!("waiting for driver: {err}"))?
            {
                Some(status) if status.success() => return Ok(()),
                Some(status) => return Err(format!("driver exited with {status} after shutdown")),
                None if start.elapsed() < self.timeout => thread::sleep(Duration::from_millis(1)),
                None => return Err("timed out waiting for driver to exit after shutdown".into()),
            }
        }
    }

    fn call<T>(
        &mut self,
        method: &str,
        params: Json,
        decode: impl FnOnce(Json) -> Result<T, String>,
    ) -> Result<T, String> {
        self.call_detailed(method, params, decode)
            .map_err(CallError::into_message)
    }

    fn call_detailed<T>(
        &mut self,
        method: &str,
        params: Json,
        decode: impl FnOnce(Json) -> Result<T, String>,
    ) -> Result<T, CallError> {
        match self.exchange_detailed(method, params) {
            Ok(Reply::Error(error)) => Err(CallError::Other(format!("driver {method}: {error}"))),
            Ok(Reply::Result(result)) => {
                decode(result).map_err(|err| CallError::Other(self.close(method, err)))
            }
            Err(CallError::Timeout(err)) => Err(CallError::Timeout(self.close(method, err))),
            Err(CallError::Other(err)) => Err(CallError::Other(self.close(method, err))),
        }
    }

    fn close(&mut self, method: &str, err: String) -> String {
        let _ = self.tree.terminate();
        format!("driver {method}: {err}")
    }

    fn exchange_detailed(&mut self, method: &str, params: Json) -> Result<Reply, CallError> {
        if self
            .tree
            .try_finish()
            .map_err(|err| CallError::Other(err.to_string()))?
            .is_some()
            && self.id != 0
        {
            return Err(CallError::Other("driver session has closed".into()));
        }
        self.id += 1;
        let mut request = json!({"jsonrpc":"2.0", "id":self.id, "method":method});
        request["params"] = params;
        self.requests
            .send((request, method == "shutdown"))
            .map_err(|_| CallError::Other("driver I/O has closed".to_owned()))?;
        let start = Instant::now();
        let reply = loop {
            let left = self.timeout.saturating_sub(start.elapsed());
            match self.replies.recv_timeout(left.min(POLL)) {
                Ok(reply) => break reply.map_err(CallError::Other)?,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(CallError::Other("driver I/O has closed".into()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) if left.is_zero() => {
                    return Err(CallError::Timeout(format!(
                        "driver call timed out after {:?}",
                        self.timeout
                    )));
                }
                // An exited driver's tree is killed, so a descendant holding stdout cannot
                // keep the reply open until the deadline.
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    self.tree
                        .try_finish()
                        .map_err(|err| CallError::Other(err.to_string()))?;
                }
            }
        };
        decode_reply(reply, self.id).map_err(CallError::Other)
    }
}

/// Check a driver's `initialize` result against the manifest's driver entry.
fn negotiation(
    result: &Json,
    name: &str,
    version: &str,
    execution: &str,
    declared: &[String],
) -> Result<(), String> {
    validate_plain(result)?;
    let protocol =
        protocol(execution).ok_or_else(|| format!("unsupported execution shape {execution:?}"))?;
    let members = json::fields(
        result,
        &["protocol", "name", "version", "execution", "observations"],
        &[],
        true,
    )?;
    if members["protocol"] != protocol || members["execution"] != execution {
        return Err(format!(
            "driver must negotiate {protocol} and {execution} execution"
        ));
    }
    if members["name"] != name || members["version"] != version {
        return Err(format!(
            "driver identity disagrees with manifest: expected {name} {version}"
        ));
    }
    let mut observations = std::collections::BTreeSet::new();
    for item in json::list(&members["observations"], "observations")? {
        let observation = json::text(item, "observation name")?;
        if !is_name(observation) || !observations.insert(observation) {
            return Err(format!(
                "invalid or repeated driver observation {observation:?}"
            ));
        }
    }
    if let Some(missing) = declared
        .iter()
        .find(|name| !observations.contains(name.as_str()))
    {
        return Err(format!("driver does not support observation {missing:?}"));
    }
    Ok(())
}

fn exchange(
    stdin: &mut impl Write,
    stdout: &mut impl BufRead,
    request: Json,
    line: &mut Vec<u8>,
    final_reply: bool,
) -> Result<Json, String> {
    serde_json::to_writer(&mut *stdin, &request)
        .map_err(|err| format!("writing driver request: {err}"))?;
    stdin
        .write_all(b"\n")
        .and_then(|()| stdin.flush())
        .map_err(|err| format!("writing driver request: {err}"))?;
    line.clear();
    if read_line(stdout, line, MAX_LINE_BYTES)
        .map_err(|err| format!("reading driver reply: {err}"))?
        == 0
    {
        return Err("EOF reading driver reply".into());
    }
    let reply = line
        .strip_suffix(b"\n")
        .ok_or("EOF in unterminated driver reply")?;
    let reply = json::parse(reply).map_err(|err| format!("invalid driver reply: {err}"))?;
    if final_reply
        && !stdout
            .fill_buf()
            .map_err(|err| format!("reading driver shutdown: {err}"))?
            .is_empty()
    {
        return Err("unexpected output after driver shutdown reply".into());
    }
    Ok(reply)
}

/// `read_until(b'\n')` that fails instead of buffering more than `limit` bytes.
fn read_line(stdout: &mut impl BufRead, line: &mut Vec<u8>, limit: usize) -> io::Result<usize> {
    loop {
        let buffer = match stdout.fill_buf() {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        let (take, done) = match buffer.iter().position(|&byte| byte == b'\n') {
            Some(index) => (index + 1, true),
            None => (buffer.len(), buffer.is_empty()),
        };
        if line.len() + take > limit {
            return Err(io::Error::other(format!("line exceeds {limit} bytes")));
        }
        line.extend_from_slice(&buffer[..take]);
        stdout.consume(take);
        if done {
            return Ok(line.len());
        }
    }
}

enum Reply {
    Result(Json),
    Error(String),
}

fn decode_reply(mut reply: Json, id: u64) -> Result<Reply, String> {
    let members = json::fields(&reply, &["jsonrpc", "id"], &["result", "error"], false)?;
    if members["jsonrpc"] != "2.0" {
        return Err("expected JSON-RPC 2.0 reply".into());
    }
    validate_plain(&members["id"])?;
    if members["id"].as_f64() != Some(id as f64) {
        return Err(format!("reply id does not match request id {id}"));
    }
    match (members.contains_key("result"), members.get("error")) {
        (true, None) => Ok(Reply::Result(reply["result"].take())),
        (false, Some(error)) => {
            validate_plain(error)?;
            let fields = json::fields(error, &["code", "message"], &["data"], false)?;
            let code = fields["code"]
                .as_f64()
                .filter(|number| number.fract() == 0.0)
                .ok_or("RPC error code must be an integer")?;
            let message = fields["message"]
                .as_str()
                .ok_or("RPC error message must be a string")?;
            Ok(Reply::Error(format!("RPC error {code}: {message}")))
        }
        _ => Err("reply must contain exactly one of result or error".into()),
    }
}

/// The batch exchange: execute `scenarios` one per `execute` call over `client`, restarting the
/// driver via `restart` after a per-scenario timeout up to [`MAX_CONSECUTIVE_TIMEOUTS`]
/// consecutive timeouts.
pub(crate) fn batch(
    client: &mut Option<Client>,
    scenarios: &[Scenario],
    mut restart: impl FnMut() -> Result<Client, String>,
) -> Result<ExecutionReply, String> {
    let assigned: BTreeSet<&str> = scenarios.iter().map(|s| s.scenario_id.as_str()).collect();
    if assigned.len() != scenarios.len() {
        return Err("a selection cannot repeat a scenario".into());
    }
    let mut reply = ExecutionReply::default();
    let mut consecutive_timeouts = 0usize;
    for scenario in scenarios {
        if client.is_none() {
            *client = Some(restart()?);
        }
        let active = client.as_mut().expect("driver client started");
        let single = BTreeSet::from([scenario.scenario_id.as_str()]);
        let params = json!({
            "scenarios": [{
                "scenario_id": scenario.scenario_id,
                "body": scenario.body,
            }]
        });
        match active.call_detailed("execute", params, |part| decode_batch(part, &single)) {
            Ok(part) => {
                consecutive_timeouts = 0;
                reply.observations.extend(part.observations);
                reply.failures.extend(part.failures);
            }
            Err(CallError::Timeout(_)) => {
                *client = None;
                reply.failures.push(Failure {
                    scenario_id: scenario.scenario_id.clone(),
                    reason: "timeout".into(),
                });
                consecutive_timeouts += 1;
                if consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS {
                    break;
                }
            }
            Err(CallError::Other(err)) => return Err(err),
        }
    }
    Ok(reply)
}

/// Validate an `{observations, failures}` reply against the assigned scenario ids.
/// Point-set completeness is the kernel's check; this enforces the record shapes and the
/// failure rules of ADR-018.
fn decode_batch(mut reply: Json, assigned: &BTreeSet<&str>) -> Result<ExecutionReply, String> {
    let fields = json::fields(&reply, &["observations", "failures"], &[], true)?;
    json::validate_extensions(fields)?;
    let mut decoded = ExecutionReply::default();
    let Json::Array(failures) = reply["failures"].take() else {
        return Err("failures must be an array".into());
    };
    let mut failed = BTreeSet::new();
    for record in failures {
        validate_plain(&record)?;
        let fields = json::fields(&record, &["scenario_id", "reason"], &[], true)?;
        let id = json::text(&fields["scenario_id"], "scenario_id")?;
        if !assigned.contains(id) || !failed.insert(id.to_owned()) {
            return Err(format!(
                "failure for an unassigned or repeated scenario {id}"
            ));
        }
        decoded.failures.push(Failure {
            scenario_id: id.to_owned(),
            reason: json::text(&fields["reason"], "failure reason")?.to_owned(),
        });
    }
    let Json::Array(records) = reply["observations"].take() else {
        return Err("observations must be an array".into());
    };
    for record in records {
        let record = point_record(record)?;
        if failed.contains(&record.scenario_id) {
            return Err(format!(
                "scenario {} has both observations and a failure",
                record.scenario_id
            ));
        }
        decoded.observations.push(record);
    }
    Ok(decoded)
}

/// Decode one stand-alone point observation record.
fn point_record(record: Json) -> Result<PointObservation, String> {
    PointObservation::from_json_with_schema(&record, SCHEMA)
        .map_err(|err| format!("observation record: {err}"))
}

/// The sequence exchange: execute each scenario step by step through one driver session,
/// restarting the driver via `restart` after a per-scenario timeout up to
/// [`MAX_CONSECUTIVE_TIMEOUTS`] consecutive timeouts.
pub(crate) fn sequence(
    client: &mut Option<Client>,
    scenarios: &[Scenario],
    mut restart: impl FnMut() -> Result<Client, String>,
) -> Result<ExecutionReply, String> {
    let mut reply = ExecutionReply::default();
    let mut consecutive_timeouts = 0usize;
    for scenario in scenarios {
        if client.is_none() {
            *client = Some(restart()?);
        }
        let active = client.as_mut().expect("driver client started");
        let id = &scenario.scenario_id;
        let steps = scenario.body["steps"].as_array().expect("validated steps");
        let mut anchored: BTreeMap<u64, Map<String, Json>> = BTreeMap::new();
        for (name, decl) in scenario.body["points"]
            .as_object()
            .expect("validated points")
        {
            let step = decl["after_step"].as_u64().expect("validated after_step");
            anchored
                .entry(step)
                .or_default()
                .insert(name.clone(), decl["components"].clone());
        }
        match active.call_detailed(
            "begin",
            json!({"scenario_id": id, "step_count": steps.len()}),
            |result| {
                if result.is_null() {
                    Ok(())
                } else {
                    Err("begin must return null".into())
                }
            },
        ) {
            Ok(()) => {}
            Err(CallError::Timeout(_)) => {
                *client = None;
                reply.failures.push(Failure {
                    scenario_id: id.clone(),
                    reason: "timeout".into(),
                });
                consecutive_timeouts += 1;
                if consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS {
                    break;
                }
                continue;
            }
            Err(CallError::Other(err)) => return Err(err),
        }
        let mut buffer = Vec::new();
        let mut failure = None;
        let mut timed_out = false;
        for (index, step) in steps.iter().enumerate() {
            let points = anchored.remove(&(index as u64)).unwrap_or_default();
            let mut params = json!({"scenario_id": id, "index": index});
            params["step"] = step.clone();
            params["points"] = Json::Object(points.clone());
            let outcome = match active.call_detailed("step", params, |mut result| {
                let members = json::fields(&result, &[], &["observations", "failure"], false)?;
                match (members.get("observations"), members.get("failure")) {
                    (Some(_), None) => {
                        let Json::Array(records) = result["observations"].take() else {
                            return Err("step observations must be an array".into());
                        };
                        let mut expected = points.clone();
                        let mut decoded = Vec::with_capacity(records.len());
                        for record in records {
                            let record = point_record(record)?;
                            if record.scenario_id != *id || expected.remove(&record.point).is_none()
                            {
                                return Err(format!(
                                    "step {index} returned an unexpected or repeated point {}",
                                    record.point
                                ));
                            }
                            decoded.push(record);
                        }
                        if let Some(point) = expected.keys().next() {
                            return Err(format!("step {index} omitted point {point}"));
                        }
                        Ok(Ok(decoded))
                    }
                    (None, Some(failure)) => {
                        validate_plain(failure)?;
                        let fields = json::fields(failure, &["reason"], &[], true)?;
                        Ok(Err(
                            json::text(&fields["reason"], "failure reason")?.to_owned()
                        ))
                    }
                    _ => {
                        Err("step reply must contain exactly one of observations or failure".into())
                    }
                }
            }) {
                Ok(outcome) => outcome,
                Err(CallError::Timeout(_)) => {
                    timed_out = true;
                    break;
                }
                Err(CallError::Other(err)) => return Err(err),
            };
            match outcome {
                Ok(records) => buffer.extend(records),
                Err(reason) => {
                    failure = Some(reason);
                    break;
                }
            }
        }
        if timed_out {
            *client = None;
            reply.failures.push(Failure {
                scenario_id: id.clone(),
                reason: "timeout".into(),
            });
            consecutive_timeouts += 1;
            if consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS {
                break;
            }
            continue;
        }
        consecutive_timeouts = 0;
        match failure {
            None => reply.observations.extend(buffer),
            Some(reason) => reply.failures.push(Failure {
                scenario_id: id.clone(),
                reason,
            }),
        }
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    //! Driver session and exchange tests against scripted driver processes.

    use std::{fs, path::Path, process::Stdio};

    use ata_types::{
        json::MAX_DEPTH,
        json::parse_strict,
        scenario::{Outcome, Scenario},
    };

    use super::*;

    fn python(script: &Path) -> Command {
        let mut command = Command::new("python3");
        command
            .arg(script)
            .env("PYTHONHASHSEED", "0")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        command
    }

    #[test]
    fn real_driver_executes_a_batch_after_an_rpc_error() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/subject.py"),
            "def slugify(text, sep='-', *, max_length=None):\n    slug = sep.join(text.lower().split())\n    return slug[:max_length].rstrip(sep) if max_length is not None else slug\n",
        )
        .unwrap();
        let driver = ata_testkit::python_driver_dir();
        let mut client = Client::start(&mut python(&driver.join("driver.py"))).unwrap();
        client
            .initialize(
                "original",
                root,
                json!({
                    "module":"subject", "import_root":"src",
                    "value_codec":"default-codec"
                }),
                json!({
                    "files": {
                        "python-function": driver.join("driver.py"),
                        "default-codec": driver.join("codecs/default.py")
                    },
                    "lock_files": {}, "artifacts": {}
                }),
                "python-function",
                "0.1.0",
                "batch",
                &["result".to_owned()],
            )
            .unwrap();
        let err = client
            .call("execute", json!({"scenarios": true}), Ok)
            .unwrap_err();
        assert!(err.contains("RPC error -32602"), "{err}");
        let err = client.call("unknown", json!({}), Ok).unwrap_err();
        assert!(err.contains("RPC error -32601"), "{err}");
        let sid = format!("sha256:{}", "0".repeat(64));
        let absent = format!("sha256:{}", "1".repeat(64));
        let result = client.call("execute", json!({"scenarios":[
        {"scenario_id":sid, "body": {
            "steps":[{"action":"call","input":{"$map":[["fn","slugify"],["args",["Hello WORLD"]],["kwargs",{"$map":[["max_length",5]]}]]}}],
            "points":{"after-call":{"after_step":0,"components":["result"]}}
        }},
        {"scenario_id":absent, "body": {
            "steps":[{"action":"call","input":{"$map":[["fn","not_an_export"],["args",[]]]}}],
            "points":{"after-call":{"after_step":0,"components":["result"]}}
        }}
    ]}), Ok).unwrap();
        assert_eq!(
            result["observations"],
            json!([{
                "schema":"urn:ata-protocol:schema:scenario:0", "scenario_id":sid,
                "point":"after-call", "observation":{"result":{"ok":"hello"}}
            }])
        );
        assert_eq!(result["failures"][0]["scenario_id"], absent);
        assert!(
            result["failures"][0]["reason"]
                .as_str()
                .unwrap()
                .contains("not_an_export")
        );
        client.finish().unwrap();
    }

    #[test]
    fn transport_faults_close_an_initialized_driver() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("invalid_reply.py");
        fs::write(
            &script,
            r#"
import json
import sys

initialize = json.loads(sys.stdin.readline())
print(json.dumps({"jsonrpc": "2.0", "id": initialize["id"], "result": {
    "protocol": "ata-driver-batch/0", "name": "peer", "version": "1",
    "execution": "batch", "observations": ["result"],
}}), flush=True)
sys.stdin.readline()
mode = sys.argv[1]
if mode == 'wrong-id':
    print('{"jsonrpc":"2.0","id":99,"result":null}', flush=True)
elif mode == 'malformed':
    print('{unterminated', flush=True)
elif mode == 'wrong-shape':
    print('{"jsonrpc":"2.0","id":2,"result":{"observations":[]}}', flush=True)
elif mode == 'duplicate':
    print('{"jsonrpc":"2.0","id":2,"result":{"observations":[],"observations":[]}}', flush=True)
elif mode == 'partial-eof':
    print('{"jsonrpc":"2.0","id":2,"result":null}', end='', flush=True)
if mode not in ('eof', 'partial-eof'):
    sys.stdin.readline()
"#,
        )
        .unwrap();
        for (mode, message) in [
            ("wrong-id", "reply id does not match request id 2"),
            ("malformed", "invalid driver reply"),
            ("wrong-shape", "missing member \"failures\""),
            ("duplicate", "duplicate"),
            ("eof", "EOF reading driver reply"),
            ("partial-eof", "EOF in unterminated driver reply"),
            ("timeout", "timed out"),
        ] {
            let mut client =
                Client::start_with_timeout(python(&script).arg(mode), Duration::from_millis(500))
                    .unwrap();
            client
                .initialize(
                    "target",
                    dir.path(),
                    json!({}),
                    json!({}),
                    "peer",
                    "1",
                    "batch",
                    &["result".to_owned()],
                )
                .unwrap();
            let err = client
                .call("execute", json!({"scenarios":[]}), |reply| {
                    decode_batch(reply, &Default::default())
                })
                .unwrap_err();
            assert!(err.contains(message), "{mode}: {err}");
            let err = client.call("execute", json!({}), Ok).unwrap_err();
            assert!(err.contains("driver session has closed"), "{mode}: {err}");
        }
    }

    #[test]
    fn negotiation_requires_offered_protocol_identity_and_capabilities() {
        let valid = json!({
            "protocol": "ata-driver-batch/0", "name": "peer", "version": "1",
            "execution": "batch", "observations": ["result", "stdout"],
        });
        let declared = ["result".into(), "stdout".into()];
        for (field, value, expected) in [
            ("protocol", json!("ata-driver-batch/9"), "must negotiate"),
            ("execution", json!("sequence"), "must negotiate"),
            ("name", json!("other"), "disagrees with manifest"),
            ("version", json!("9"), "disagrees with manifest"),
            (
                "observations",
                json!(["result"]),
                "does not support observation",
            ),
        ] {
            let mut reply = valid.clone();
            reply[field] = value;
            let err = negotiation(&reply, "peer", "1", "batch", &declared).unwrap_err();
            assert!(err.contains(expected), "{field}: {err}");
        }
    }

    #[test]
    fn function_driver_preserves_deep_arguments_and_rejects_truncated_execution() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        fs::write(
            root.join("subject.py"),
            "def echo(value):\n    return value\n",
        )
        .unwrap();
        let driver = ata_testkit::python_driver_dir().join("driver.py");
        let mut client = Client::start(&mut python(&driver)).unwrap();
        client
            .initialize(
                "target",
                root,
                json!({"module":"subject","import_root":"."}),
                json!({"files":{},"lock_files":{},"artifacts":{}}),
                "python-function",
                "0.1.0",
                "batch",
                &["result".into(), "args_after".into()],
            )
            .unwrap();
        let depth = MAX_DEPTH - 4; // Map, pair array, pair and args enclose the value.
        let nested = format!("{}null{}", "[".repeat(depth), "]".repeat(depth));
        let call = |args| json!({"action":"call","input":{"$map":[["fn","echo"],["args",args]]}});
        let scenario = |steps| {
            Scenario::from_body(json!({
                "steps": steps,
                "points":{"after-call":{"after_step":0,"components":["result","args_after"]}},
            }))
            .unwrap()
        };
        let deep = scenario(vec![call(json!([parse_strict(&nested).unwrap()]))]);
        let wrong_arity = scenario(vec![call(json!([1, 2]))]);
        let multi = scenario(vec![call(json!([1])), call(json!([2]))]);
        let ids = [
            deep.scenario_id.clone(),
            wrong_arity.scenario_id.clone(),
            multi.scenario_id.clone(),
        ];
        let mut client = Some(client);
        let reply = batch(&mut client, &[deep, wrong_arity, multi], || {
            unreachable!("no timeout expected")
        })
        .unwrap();
        let [deep, wrong_arity] = reply.observations.as_slice() else {
            panic!("expected deep and wrong-arity observations");
        };
        assert_eq!(deep.scenario_id, ids[0]);
        let Some(Outcome::Ok(result)) = &deep.observation.result else {
            panic!("deep argument did not return");
        };
        assert_eq!(result.to_canonical(), nested);
        assert_eq!(
            deep.observation.values["args_after"].to_canonical(),
            format!("[{nested}]")
        );
        assert_eq!(wrong_arity.scenario_id, ids[1]);
        let Some(Outcome::Error(err)) = &wrong_arity.observation.result else {
            panic!("wrong arity must surface as a program exception");
        };
        assert_eq!(err.kind, "error");
        assert_eq!(err.native.as_deref(), Some("TypeError"));
        let [refused] = reply.failures.as_slice() else {
            panic!("expected the multi-step scenario to be refused");
        };
        assert_eq!(refused.scenario_id, ids[2]);
        assert!(
            refused.reason.contains("exactly one step"),
            "{}",
            refused.reason
        );
        client.unwrap().finish().unwrap();
    }

    const HANGING_BATCH_DRIVER: &str = r#"
import json, sys, time

log_path = sys.argv[1]
for line in sys.stdin:
    req = json.loads(line)
    method, params = req["method"], req.get("params", {})
    if method == "initialize":
        result = {
            "protocol": "ata-driver-batch/0",
            "name": "peer",
            "version": "1",
            "execution": "batch",
            "observations": ["result"],
        }
    elif method == "execute":
        observations = []
        for sc in params["scenarios"]:
            action = sc["body"]["steps"][0]["action"]
            with open(log_path, "a", encoding="utf-8") as fh:
                fh.write(sc["scenario_id"] + "\n")
            if action == "hang":
                time.sleep(30)
            observations.append({
                "schema": "urn:ata-protocol:schema:scenario:0",
                "scenario_id": sc["scenario_id"],
                "point": "after-call",
                "observation": {"result": {"ok": action}},
            })
        result = {"observations": observations, "failures": []}
    else:
        result = None
    print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": result}), flush=True)
    if method == "shutdown":
        break
"#;

    fn batch_scenario(action: &str, tag: i64) -> Scenario {
        Scenario::from_body(json!({
            "steps": [{"action": action, "input": [tag]}],
            "points": {"after-call": {"after_step": 0, "components": ["result"]}},
        }))
        .unwrap()
    }

    #[test]
    fn batch_timeout_isolates_hanging_scenario_and_restarts_driver() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("batch_driver.py");
        let log = dir.path().join("seen.log");
        fs::write(&script, HANGING_BATCH_DRIVER).unwrap();

        let mut starts = 0usize;
        let mut start = || -> Result<Client, String> {
            starts += 1;
            let mut client =
                Client::start_with_timeout(python(&script).arg(&log), Duration::from_millis(200))?;
            client.initialize(
                "target",
                dir.path(),
                json!({}),
                json!({"files": {}, "lock_files": {}, "artifacts": {}}),
                "peer",
                "1",
                "batch",
                &["result".to_owned()],
            )?;
            Ok(client)
        };

        let s1 = batch_scenario("ok-1", 1);
        let s2 = batch_scenario("hang", 2);
        let s3 = batch_scenario("ok-3", 3);
        let mut client = Some(start().unwrap());
        let reply = batch(&mut client, &[s1.clone(), s2.clone(), s3.clone()], start).unwrap();
        client.unwrap().finish().unwrap();

        assert_eq!(
            starts, 2,
            "driver must restart exactly once after s2 times out"
        );
        assert_eq!(reply.observations.len(), 2);
        assert_eq!(reply.observations[0].scenario_id, s1.scenario_id);
        assert_eq!(reply.observations[1].scenario_id, s3.scenario_id);
        assert_eq!(reply.failures.len(), 1);
        assert_eq!(reply.failures[0].scenario_id, s2.scenario_id);
        assert_eq!(reply.failures[0].reason, "timeout");
    }

    #[test]
    fn batch_consecutive_timeout_guard_stops_fast_and_preserves_earlier_observations() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("batch_driver.py");
        let log = dir.path().join("seen.log");
        fs::write(&script, HANGING_BATCH_DRIVER).unwrap();

        let mut starts = 0usize;
        let mut start = || -> Result<Client, String> {
            starts += 1;
            let mut client =
                Client::start_with_timeout(python(&script).arg(&log), Duration::from_millis(200))?;
            client.initialize(
                "target",
                dir.path(),
                json!({}),
                json!({"files": {}, "lock_files": {}, "artifacts": {}}),
                "peer",
                "1",
                "batch",
                &["result".to_owned()],
            )?;
            Ok(client)
        };

        let s1 = batch_scenario("ok-1", 1);
        let s2 = batch_scenario("hang", 2);
        let s3 = batch_scenario("hang", 3);
        let s4 = batch_scenario("hang", 4);
        let s5 = batch_scenario("ok-5", 5);
        let mut client = Some(start().unwrap());
        let reply = batch(
            &mut client,
            &[s1.clone(), s2.clone(), s3.clone(), s4.clone(), s5.clone()],
            start,
        )
        .unwrap();

        assert!(
            client.is_none(),
            "client must remain closed after guard trips"
        );
        assert_eq!(starts, MAX_CONSECUTIVE_TIMEOUTS);
        assert_eq!(reply.observations.len(), 1);
        assert_eq!(reply.observations[0].scenario_id, s1.scenario_id);
        assert_eq!(reply.failures.len(), MAX_CONSECUTIVE_TIMEOUTS);
        assert_eq!(
            reply
                .failures
                .iter()
                .map(|f| (f.scenario_id.as_str(), f.reason.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (s2.scenario_id.as_str(), "timeout"),
                (s3.scenario_id.as_str(), "timeout"),
                (s4.scenario_id.as_str(), "timeout"),
            ]
        );
        let seen = fs::read_to_string(&log).unwrap();
        assert!(!seen.contains(&s5.scenario_id), "s5 must never be sent");
    }

    #[test]
    fn point_record_rejects_foreign_schema() {
        let wire = json!({
            "schema": "urn:ata-protocol:schema:scenario:foreign-0",
            "scenario_id": format!("sha256:{}", "0".repeat(64)),
            "point": "seen",
            "observation": {"result": {"ok": 1}}
        });
        let err = point_record(wire).unwrap_err();
        assert!(err.contains("schema"), "{err}");
    }

    #[cfg(unix)]
    mod process_tree {
        use super::*;
        use crate::process::dead_soon;

        /// A driver that negotiates, then misbehaves in `mode` after the first request following
        /// `initialize`. It leaves a stdout-holding `sleep` descendant and records its PID.
        fn misbehaving(dir: &Path, mode: &str) -> Result<Client, String> {
            let script = dir.join("driver.py");
            fs::write(
                &script,
                r#"
import json, subprocess, sys, time
mode, pidfile = sys.argv[1], sys.argv[2]
sleeper = subprocess.Popen(["sleep", "30"])
open(pidfile, "w").write(str(sleeper.pid))
initialize = json.loads(sys.stdin.readline())
print(json.dumps({"jsonrpc": "2.0", "id": initialize["id"], "result": {
    "protocol": "ata-driver-batch/0", "name": "peer", "version": "1",
    "execution": "batch", "observations": ["result"],
}}), flush=True)
request = json.loads(sys.stdin.readline())
if mode == "oversized":
    sys.stdout.write("x" * (16 * 1024 * 1024 + 1))
    sys.stdout.flush()
    time.sleep(30)
print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": None}), flush=True)
if mode == "hang":
    time.sleep(30)
"#,
            )
            .unwrap();
            let mut client = Client::start_with_timeout(
                python(&script).arg(mode).arg(dir.join("pid")),
                Duration::from_millis(1500),
            )?;
            client.initialize(
                "target",
                dir,
                json!({}),
                json!({}),
                "peer",
                "1",
                "batch",
                &["result".to_owned()],
            )?;
            Ok(client)
        }

        fn pid(dir: &Path) -> String {
            fs::read_to_string(dir.join("pid")).unwrap()
        }

        #[test]
        fn finish_success_kills_a_leftover_descendant() {
            let dir = tempfile::tempdir().unwrap();
            let client = misbehaving(dir.path(), "exit").unwrap();
            client.finish().unwrap();
            assert!(dead_soon(&pid(dir.path())));
        }

        #[test]
        fn finish_timeout_kills_the_descendant() {
            let dir = tempfile::tempdir().unwrap();
            let client = misbehaving(dir.path(), "hang").unwrap();
            let err = client.finish().unwrap_err();
            assert!(err.contains("timed out"), "{err}");
            assert!(dead_soon(&pid(dir.path())));
        }

        #[test]
        fn oversized_driver_line_fails_and_kills_the_tree() {
            let dir = tempfile::tempdir().unwrap();
            let mut client = misbehaving(dir.path(), "oversized").unwrap();
            let err = client.call("execute", json!({}), Ok).unwrap_err();
            assert!(err.contains("exceeds 16777216 bytes"), "{err}");
            assert!(dead_soon(&pid(dir.path())));
        }
    }

    /// Sequence exchange tests against scripted driver processes.
    mod sequence {
        use std::{fs, process::Stdio, time::Duration};

        use ata_types::json::serde_json::json;

        use super::*;

        /// A scripted `ata-driver-sequence/0` driver: it echoes each step's action as the result
        /// of every point anchored there, except on the `fail`, `omit`, and `add` actions.
        const DRIVER: &str = r#"
import json, sys, time
for line in sys.stdin:
    req = json.loads(line)
    method, params = req["method"], req.get("params", {})
    if method == "initialize":
        result = {"protocol": "ata-driver-sequence/0", "name": "echo", "version": "1",
                  "execution": "sequence", "observations": ["result"]}
    elif method == "begin":
        result = None
    elif method == "step":
        action = params["step"]["action"]
        if action == "hang":
            time.sleep(30)
        if action == "fail":
            result = {"failure": {"reason": "service refused"}}
        else:
            points = {} if action == "omit" else params["points"]
            if action == "add":
                points = [*points, "unexpected"]
            result = {"observations": [
                {"schema": "urn:ata-protocol:schema:scenario:0", "scenario_id": params["scenario_id"],
                 "point": name, "observation": {"result": {"ok": [params["index"], action]}}}
                for name in points]}
    else:
        result = None
    print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": result}), flush=True)
    if method == "shutdown":
        break
"#;

        fn scenario(actions: &[&str]) -> Scenario {
            let steps: Vec<_> = actions.iter().map(|a| json!({"action": a})).collect();
            Scenario::from_body(json!({
                "steps": steps,
                "points": {
                    "first": {"after_step": 0, "components": ["result"]},
                    "last": {"after_step": actions.len() - 1, "components": ["result"]}
                }
            }))
            .unwrap()
        }

        fn client_with_timeout(dir: &std::path::Path, timeout: Option<Duration>) -> Client {
            let script = dir.join("echo.py");
            fs::write(&script, DRIVER).unwrap();
            let mut command = std::process::Command::new("python3");
            command
                .arg(&script)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
            let mut client = match timeout {
                Some(timeout) => Client::start_with_timeout(&mut command, timeout).unwrap(),
                None => Client::start(&mut command).unwrap(),
            };
            client
                .initialize(
                    "target",
                    dir,
                    json!({}),
                    json!({"files": {}, "lock_files": {}, "artifacts": {}}),
                    "echo",
                    "1",
                    "sequence",
                    &["result".to_owned()],
                )
                .unwrap();
            client
        }

        fn client(dir: &std::path::Path) -> Client {
            client_with_timeout(dir, None)
        }

        #[test]
        fn points_are_captured_after_their_step_and_failures_discard_the_scenario() {
            let dir = tempfile::tempdir().unwrap();
            let mut client = Some(client(dir.path()));
            let ok = scenario(&["create", "publish", "read"]);
            let failing = scenario(&["create", "fail", "read"]);
            let reply = sequence(&mut client, &[ok.clone(), failing.clone()], || {
                unreachable!("no timeout expected")
            })
            .unwrap();
            client.unwrap().finish().unwrap();
            let keys: Vec<_> = reply
                .observations
                .iter()
                .map(|o| {
                    (
                        o.scenario_id.clone(),
                        o.point.clone(),
                        o.observation.to_json(),
                    )
                })
                .collect();
            assert_eq!(
                keys,
                [
                    (
                        ok.scenario_id.clone(),
                        "first".to_owned(),
                        json!({"result": {"ok": [0, "create"]}})
                    ),
                    (
                        ok.scenario_id.clone(),
                        "last".to_owned(),
                        json!({"result": {"ok": [2, "read"]}})
                    ),
                ]
            );
            // The failed scenario's earlier `first` record was buffered and discarded.
            assert_eq!(reply.failures.len(), 1);
            assert_eq!(reply.failures[0].scenario_id, failing.scenario_id);
            assert_eq!(reply.failures[0].reason, "service refused");
        }

        #[test]
        fn a_step_reply_without_its_anchored_points_fails_the_invocation() {
            let dir = tempfile::tempdir().unwrap();
            let mut client = Some(client(dir.path()));
            let err = sequence(&mut client, &[scenario(&["create", "omit"])], || {
                unreachable!("no timeout expected")
            })
            .unwrap_err();
            assert!(err.contains("omitted point last"), "{err}");
        }

        #[test]
        fn a_step_reply_with_an_unanchored_point_fails_the_invocation() {
            let dir = tempfile::tempdir().unwrap();
            let mut client = Some(client(dir.path()));
            let err = sequence(&mut client, &[scenario(&["create", "add"])], || {
                unreachable!("no timeout expected")
            })
            .unwrap_err();
            assert!(
                err.contains("unexpected or repeated point unexpected"),
                "{err}"
            );
        }

        #[test]
        fn sequence_timeout_discards_buffered_observations_and_restarts_driver() {
            let dir = tempfile::tempdir().unwrap();
            let mut starts = 0usize;
            let mut start = || -> Result<Client, String> {
                starts += 1;
                Ok(client_with_timeout(
                    dir.path(),
                    Some(Duration::from_millis(200)),
                ))
            };
            let hanging = scenario(&["create", "hang", "read"]);
            let ok = scenario(&["create", "read"]);
            let mut client = Some(start().unwrap());
            let reply = sequence(&mut client, &[hanging.clone(), ok.clone()], start).unwrap();
            client.unwrap().finish().unwrap();

            assert_eq!(starts, 2, "driver must restart once after hanging step");
            assert_eq!(reply.failures.len(), 1);
            assert_eq!(reply.failures[0].scenario_id, hanging.scenario_id);
            assert_eq!(reply.failures[0].reason, "timeout");
            let keys: Vec<_> = reply
                .observations
                .iter()
                .map(|o| (o.scenario_id.as_str(), o.point.as_str()))
                .collect();
            assert_eq!(
                keys,
                vec![
                    (ok.scenario_id.as_str(), "first"),
                    (ok.scenario_id.as_str(), "last"),
                ]
            );
        }
    }
}
