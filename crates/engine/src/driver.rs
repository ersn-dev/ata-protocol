use std::{
    io::{BufRead, BufReader, BufWriter, Write},
    path::Path,
    process::{Child, Command},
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

use crate::wire;

/// The driver protocol negotiated for a declared execution shape.
pub(crate) fn protocol(execution: &str) -> Option<&'static str> {
    match execution {
        "batch" => Some("ata-driver/0"),
        "sequence" => Some("ata-driver-sequence/0"),
        _ => None,
    }
}
const TIMEOUT: Duration = Duration::from_secs(30);

type Exchange = (Json, bool);

pub(crate) struct Client {
    child: Child,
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
        let mut child = command
            .spawn()
            .map_err(|err| format!("cannot start driver {:?}: {err}", command.get_program()))?;
        let mut stdin = BufWriter::new(child.stdin.take().expect("piped stdin"));
        let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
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
            wire::terminate(&mut child);
            return Err(format!("cannot start driver I/O: {err}"));
        }
        Ok(Self {
            child,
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
                .child
                .try_wait()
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
        let result = self.exchange(method, params);
        match result {
            Ok(Reply::Error(error)) => Err(format!("driver {method}: {error}")),
            Ok(Reply::Result(result)) => decode(result).map_err(|err| self.close(method, err)),
            Err(err) => Err(self.close(method, err)),
        }
    }

    fn close(&mut self, method: &str, err: String) -> String {
        wire::terminate(&mut self.child);
        format!("driver {method}: {err}")
    }

    fn exchange(&mut self, method: &str, params: Json) -> Result<Reply, String> {
        if self
            .child
            .try_wait()
            .map_err(|err| err.to_string())?
            .is_some()
            && self.id != 0
        {
            return Err("driver session has closed".into());
        }
        self.id += 1;
        let mut request = json!({"jsonrpc":"2.0", "id":self.id, "method":method});
        request["params"] = params;
        self.requests
            .send((request, method == "shutdown"))
            .map_err(|_| "driver I/O has closed".to_owned())?;
        let reply = self
            .replies
            .recv_timeout(self.timeout)
            .map_err(|err| match err {
                mpsc::RecvTimeoutError::Timeout => {
                    format!("driver call timed out after {:?}", self.timeout)
                }
                mpsc::RecvTimeoutError::Disconnected => "driver I/O has closed".into(),
            })??;
        decode_reply(reply, self.id)
    }
}

/// Check a driver's `initialize` result against the manifest's driver entry. The built-in
/// exchange and the engine command boundary (on the result an engine forwards) share it.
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
    let members = wire::fields(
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
    for item in wire::list(&members["observations"], "observations")? {
        let observation = wire::text(item, "observation name")?;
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

impl Drop for Client {
    fn drop(&mut self) {
        wire::terminate(&mut self.child);
    }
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
    if stdout
        .read_until(b'\n', line)
        .map_err(|err| format!("reading driver reply: {err}"))?
        == 0
    {
        return Err("EOF reading driver reply".into());
    }
    let reply = line
        .strip_suffix(b"\n")
        .ok_or("EOF in unterminated driver reply")?;
    let reply = wire::parse(reply).map_err(|err| format!("invalid driver reply: {err}"))?;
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

enum Reply {
    Result(Json),
    Error(String),
}

fn decode_reply(mut reply: Json, id: u64) -> Result<Reply, String> {
    let members = wire::fields(&reply, &["jsonrpc", "id"], &["result", "error"], false)?;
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
            let fields = wire::fields(error, &["code", "message"], &["data"], false)?;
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
