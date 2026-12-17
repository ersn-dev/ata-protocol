//! The driver-process client: launches a driver, speaks its JSON-RPC protocol and enforces
//! its timeouts. Not `manifest::Driver`, the declared driver configuration.

use std::{
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::Path,
    process::Command,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

use ata_types::{
    json::{
        serde_json::{self, Value as Json, json},
        validate_plain,
    },
    scenario::is_name,
};

use crate::{ProcessTree, json};

pub(crate) mod batch;
pub(crate) mod sequence;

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
pub(crate) const MAX_CONSECUTIVE_TIMEOUTS: usize = 3;
/// Bound on one JSON-RPC line from a driver, which may carry a whole batch's observations.
/// Non-normative.
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(1);

#[derive(Debug)]
pub(crate) enum CallError {
    Timeout(String),
    Other(String),
}

impl CallError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Timeout(msg) | Self::Other(msg) => msg,
        }
    }
}

type Exchange = (Json, bool);

pub(crate) struct Client {
    tree: ProcessTree,
    requests: Sender<Exchange>,
    replies: Receiver<Result<Json, String>>,
    id: u64,
    timeout: Duration,
}

impl Client {
    pub(crate) fn start(command: &mut Command) -> Result<Self, String> {
        Self::start_with_timeout(command, TIMEOUT)
    }

    pub(crate) fn start_with_timeout(
        command: &mut Command,
        timeout: Duration,
    ) -> Result<Self, String> {
        let mut tree = ProcessTree::spawn(command)
            .map_err(|err| format!("cannot start driver {:?}: {err}", command.get_program()))?;
        let mut stdin = BufWriter::new(tree.stdin.take().expect("piped stdin"));
        let mut stdout = BufReader::new(tree.stdout.take().expect("piped stdout"));
        let (requests, incoming) = mpsc::channel::<Exchange>();
        let (outgoing, replies) = mpsc::channel();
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

    pub(crate) fn call<T>(
        &mut self,
        method: &str,
        params: Json,
        decode: impl FnOnce(Json) -> Result<T, String>,
    ) -> Result<T, String> {
        self.call_detailed(method, params, decode)
            .map_err(CallError::into_message)
    }

    pub(crate) fn call_detailed<T>(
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
pub(crate) fn negotiation(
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

#[cfg(test)]
mod tests;
