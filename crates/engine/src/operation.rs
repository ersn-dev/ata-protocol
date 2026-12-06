use std::{
    io::{Read, Write},
    process::{Child, Command},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use ata_types::json::serde_json::{self, Value as Json};

use crate::wire;

pub(crate) fn run(
    command: &mut Command,
    operation: &str,
    request: Json,
    timeout: Duration,
    max_reply_bytes: Option<u64>,
) -> Result<Vec<u8>, String> {
    let start = Instant::now();
    let mut child = command
        .spawn()
        .map_err(|err| format!("cannot start {operation} command: {err}"))?;
    let result = exchange(&mut child, request, start, timeout, max_reply_bytes);
    if result.is_err() {
        wire::terminate(&mut child);
    }
    result.map_err(|err| format!("{operation}: {err}"))
}

fn exchange(
    child: &mut Child,
    request: Json,
    start: Instant,
    timeout: Duration,
    max_reply_bytes: Option<u64>,
) -> Result<Vec<u8>, String> {
    let mut input = child.stdin.take().expect("piped stdin");
    let mut output = child.stdout.take().expect("piped stdout");
    let (finished, reply) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("ata-tool-operation".into())
        .spawn(move || {
            let wrote = serde_json::to_writer(&mut input, &request)
                .and_then(|()| input.write_all(b"\n").map_err(serde_json::Error::io));
            drop(input);
            let mut bytes = Vec::new();
            let read = match max_reply_bytes {
                Some(limit) => output.take(limit + 1).read_to_end(&mut bytes),
                None => output.read_to_end(&mut bytes),
            };
            let exceeded = max_reply_bytes.filter(|&limit| bytes.len() as u64 > limit);
            let result = wrote
                .map_err(|err| format!("writing request: {err}"))
                .and_then(|()| {
                    read.map(|_| bytes)
                        .map_err(|err| format!("reading reply: {err}"))
                });
            let _ = finished.send((result, exceeded));
        })
        .map_err(|err| format!("cannot start command I/O: {err}"))?;

    let remaining = || timeout.saturating_sub(start.elapsed());
    let timed_out = || format!("command timed out after {timeout:?}");
    let (output, exceeded) = reply.recv_timeout(remaining()).map_err(|err| match err {
        mpsc::RecvTimeoutError::Timeout => timed_out(),
        mpsc::RecvTimeoutError::Disconnected => "command I/O has closed".into(),
    })?;
    if let Some(limit) = exceeded {
        return Err(format!("command reply exceeds {limit} bytes"));
    }
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|err| format!("waiting for command: {err}"))?
        {
            break status;
        }
        let left = remaining();
        if left.is_zero() {
            return Err(timed_out());
        }
        thread::sleep(left.min(Duration::from_millis(1)));
    };
    if !status.success() {
        return Err(format!("command exited with {status}"));
    }
    output
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;

    use super::*;

    #[test]
    fn operation_deadline_covers_pipes_and_process_exit() {
        let closed = "import os, sys, time; sys.stdin.read(); os.close(1); time.sleep(5)";
        let sleeping = "import time; time.sleep(5)";
        let limit = Duration::from_millis(75);
        for (operation, script, request) in [
            ("discover", sleeping, Json::String("x".repeat(1 << 20))),
            ("prepare", closed, Json::Object(serde_json::Map::new())),
        ] {
            let err = run(
                Command::new("python3")
                    .args(["-c", script])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped()),
                operation,
                request,
                limit,
                None,
            )
            .unwrap_err();
            assert_eq!(
                err,
                format!("{operation}: command timed out after {limit:?}")
            );
        }
    }
}
