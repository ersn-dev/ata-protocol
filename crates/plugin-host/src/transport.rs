use std::{
    io::{BufRead, BufReader, BufWriter, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};

use ata_types::{json::parse_strict, protocol::RoleError};
use serde_json::{Value as Json, json};

use crate::{failure, manifest::Manifest, wire};

pub(crate) struct Transport {
    child: Child,
    requests: Option<Sender<Json>>,
    replies: Receiver<Result<Json, String>>,
    timeout: Duration,
    id: u64,
    initialized: bool,
}

impl Transport {
    pub(crate) fn spawn(
        manifest: &Manifest,
        directory: &Path,
        timeout: Duration,
    ) -> Result<Self, RoleError> {
        let executable = &manifest.command[0];
        let executable = if executable.contains('/') {
            std::path::absolute(directory.join(executable))
                .map_err(|err| failure(format!("{}: {err}", directory.display())))?
        } else {
            executable.into()
        };
        let mut child = Command::new(&executable)
            .args(&manifest.command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|err| failure(format!("cannot spawn {}: {err}", executable.display())))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (send, requests) = mpsc::channel();
        let (replies, receive) = mpsc::channel();
        if let Err(err) = thread::Builder::new()
            .name("ata-plugin-stdio".into())
            .spawn(move || {
                exchange(
                    BufWriter::new(stdin),
                    BufReader::new(stdout),
                    &requests,
                    &replies,
                )
            })
        {
            terminate(&mut child);
            return Err(failure(format!("cannot start plugin I/O: {err}")));
        }
        Ok(Self {
            child,
            requests: Some(send),
            replies: receive,
            timeout,
            id: 0,
            initialized: false,
        })
    }

    pub(crate) fn initialized(&mut self) {
        self.initialized = true;
    }

    pub(crate) fn call<T>(
        &mut self,
        method: &str,
        params: Json,
        decode: impl FnOnce(Json) -> Result<T, String>,
    ) -> Result<T, RoleError> {
        let requests = self
            .requests
            .as_ref()
            .ok_or_else(|| failure("plugin session is closed"))?;
        self.id += 1;
        let mut request = json!({"jsonrpc":"2.0", "id":self.id, "method":method});
        request["params"] = params;
        let result = requests
            .send(request)
            .map_err(|_| "plugin I/O has closed".into())
            .and_then(|()| {
                self.replies
                    .recv_timeout(self.timeout)
                    .map_err(|err| match err {
                        RecvTimeoutError::Timeout => {
                            format!("plugin call timed out after {:?}", self.timeout)
                        }
                        RecvTimeoutError::Disconnected => "plugin I/O has closed".into(),
                    })
            })
            .and_then(|reply| decode_reply(reply?, self.id));
        match result {
            Ok(Reply::Error(message)) => Err(failure(format!("{method}: {message}"))),
            Ok(Reply::Result(value)) => {
                decode(value).map_err(|err| self.close_on_error(method, err))
            }
            Err(err) => Err(self.close_on_error(method, err)),
        }
    }

    fn close_on_error(&mut self, method: &str, error: String) -> RoleError {
        if self.requests.take().is_some() {
            terminate(&mut self.child);
        }
        failure(format!("{method}: {error}"))
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        if self.requests.is_none() {
            return;
        }
        let start = Instant::now();
        if self.initialized
            && self
                .call("shutdown", json!({}), |result| {
                    if result.is_null() {
                        Ok(())
                    } else {
                        Err("shutdown must return null".into())
                    }
                })
                .is_ok()
        {
            self.requests.take();
            loop {
                match self.child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) if start.elapsed() < self.timeout => {
                        thread::sleep(Duration::from_millis(1))
                    }
                    _ => break,
                }
            }
            terminate(&mut self.child);
        } else if self.requests.take().is_some() {
            terminate(&mut self.child);
        }
    }
}

fn terminate(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn exchange(
    mut stdin: impl Write,
    mut stdout: impl BufRead,
    requests: &Receiver<Json>,
    replies: &Sender<Result<Json, String>>,
) {
    let mut line = String::new();
    while let Ok(request) = requests.recv() {
        let reply = exchange_one(&mut stdin, &mut stdout, request, &mut line);
        let failed = reply.is_err();
        if replies.send(reply).is_err() || failed {
            break;
        }
    }
}

fn exchange_one(
    stdin: &mut impl Write,
    stdout: &mut impl BufRead,
    request: Json,
    line: &mut String,
) -> Result<Json, String> {
    serde_json::to_writer(&mut *stdin, &request)
        .map_err(|err| format!("writing plugin request: {err}"))?;
    stdin
        .write_all(b"\n")
        .and_then(|()| stdin.flush())
        .map_err(|err| format!("writing plugin request: {err}"))?;
    line.clear();
    if stdout
        .read_line(line)
        .map_err(|err| format!("reading plugin reply: {err}"))?
        == 0
    {
        return Err("EOF reading plugin reply".into());
    }
    let line = line
        .strip_suffix('\n')
        .ok_or("EOF in unterminated plugin reply")?;
    parse_strict(line).map_err(|err| format!("invalid plugin reply: {err}"))
}

enum Reply {
    Result(Json),
    Error(String),
}

fn decode_reply(mut json: Json, expected: u64) -> Result<Reply, String> {
    let fields = wire::object(&json, &["jsonrpc", "id"], |key| {
        matches!(key, "result" | "error")
    })?;
    if fields["jsonrpc"] != "2.0" {
        return Err("expected JSON-RPC 2.0 reply".into());
    }
    if fields["id"].as_u64() != Some(expected) {
        return Err(format!("reply id does not match request id {expected}"));
    }
    match (fields.contains_key("result"), fields.get("error")) {
        (true, None) => Ok(Reply::Result(json["result"].take())),
        (false, Some(error)) => {
            let fields = wire::object(error, &["code", "message"], |key| key == "data")?;
            let code = fields["code"]
                .as_i64()
                .filter(|code| matches!(code, -32601 | -32602 | 1))
                .ok_or("invalid plugin error code")?;
            let message = wire::nonempty(&fields["message"])?;
            Ok(Reply::Error(format!("RPC error {code}: {message}")))
        }
        _ => Err("reply must contain either result or error".into()),
    }
}
