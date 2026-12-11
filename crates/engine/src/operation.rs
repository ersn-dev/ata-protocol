use std::{
    io::{Read, Write},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use ata_types::json::serde_json::{self, Value as Json};

use crate::ProcessTree;

/// Raw stdout bound for one tool operation reply, including the wire envelope and any JSON
/// whitespace or escaping. Non-normative.
pub(crate) const MAX_REPLY_BYTES: u64 = 1024 * 1024;
const POLL: Duration = Duration::from_millis(1);

/// Run one operation command. Its whole process tree is killed on every exit path; a reply
/// longer than `max_reply_bytes` fails the operation and is never truncated.
pub(crate) fn run(
    command: &mut Command,
    operation: &str,
    request: Json,
    timeout: Duration,
    max_reply_bytes: u64,
) -> Result<Vec<u8>, String> {
    let start = Instant::now();
    let mut tree = ProcessTree::spawn(command)
        .map_err(|err| format!("cannot start {operation} command: {err}"))?;
    let result = exchange(&mut tree, request, start, timeout, max_reply_bytes);
    drop(tree);
    result.map_err(|err| format!("{operation}: {err}"))
}

fn exchange(
    tree: &mut ProcessTree,
    request: Json,
    start: Instant,
    timeout: Duration,
    limit: u64,
) -> Result<Vec<u8>, String> {
    let mut input = tree.stdin.take().expect("piped stdin");
    let output = tree.stdout.take().expect("piped stdout");
    let (finished, reply) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("ata-tool-operation".into())
        .spawn(move || {
            let wrote = serde_json::to_writer(&mut input, &request)
                .and_then(|()| input.write_all(b"\n").map_err(serde_json::Error::io));
            drop(input);
            let mut bytes = Vec::new();
            let read = output.take(limit + 1).read_to_end(&mut bytes);
            let exceeded = bytes.len() as u64 > limit;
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
    let mut output = None;
    let mut status = None;
    loop {
        if output.is_none() {
            match reply.recv_timeout(remaining().min(POLL)) {
                Ok((_, true)) => return Err(format!("command reply exceeds {limit} bytes")),
                Ok((result, false)) => output = Some(result),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("command I/O has closed".into());
                }
            }
        } else {
            thread::sleep(remaining().min(POLL));
        }
        // Once the direct child exits, its tree is killed, so a descendant that inherited
        // stdout cannot hold the reply open until the deadline.
        if status.is_none() {
            status = tree
                .try_finish()
                .map_err(|err| format!("waiting for command: {err}"))?;
        }
        if let (Some(output), Some(status)) = (&mut output, status) {
            if !status.success() {
                return Err(format!("command exited with {status}"));
            }
            return std::mem::replace(output, Ok(Vec::new()));
        }
        if remaining().is_zero() {
            return Err(format!("command timed out after {timeout:?}"));
        }
    }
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
                MAX_REPLY_BYTES,
            )
            .unwrap_err();
            assert_eq!(
                err,
                format!("{operation}: command timed out after {limit:?}")
            );
        }
    }

    #[cfg(unix)]
    mod process_tree {
        use std::{fs, path::Path};

        use super::*;
        use crate::process::dead_soon;

        /// Run `script` (which receives the temp dir as `$1` and writes the descendant's PID to
        /// `$1/pid`) and return the outcome with the descendant's PID.
        fn launch(
            script: &str,
            timeout: Duration,
            limit: u64,
        ) -> (Result<Vec<u8>, String>, String, Duration) {
            let dir = tempfile::tempdir().unwrap();
            let started = Instant::now();
            let result = run(
                Command::new("sh")
                    .args(["-c", script, "tool"])
                    .arg(dir.path())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped()),
                "discover",
                Json::Null,
                timeout,
                limit,
            );
            let elapsed = started.elapsed();
            let pid = fs::read_to_string(Path::new(dir.path()).join("pid")).unwrap();
            (result, pid.trim().to_owned(), elapsed)
        }

        const HOLDER: &str = r#"read line; sleep 30 & echo $! > "$1/pid"; "#;

        #[test]
        fn descendant_holding_stdout_does_not_turn_a_valid_reply_into_a_timeout() {
            let script = format!("{HOLDER} printf '{{\"ok\":{{}}}}'");
            let (result, pid, elapsed) = launch(&script, Duration::from_secs(20), 1024);
            assert_eq!(result.unwrap(), br#"{"ok":{}}"#);
            assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
            assert!(dead_soon(&pid), "descendant {pid} survived success");
        }

        #[test]
        fn timeout_kills_the_descendant() {
            let script = format!("{HOLDER} wait");
            let (result, pid, _) = launch(&script, Duration::from_millis(500), 1024);
            assert!(result.unwrap_err().contains("timed out"));
            assert!(dead_soon(&pid), "descendant {pid} survived timeout");
        }

        #[test]
        fn oversized_tool_reply_fails_and_kills_the_tree() {
            let script = format!("{HOLDER} head -c 100 /dev/zero; wait");
            let (result, pid, _) = launch(&script, Duration::from_secs(20), 99);
            assert_eq!(
                result.unwrap_err(),
                "discover: command reply exceeds 99 bytes"
            );
            assert!(dead_soon(&pid), "descendant {pid} survived overflow");
        }

        #[test]
        fn oversized_engine_reply_fails_at_the_engine_cap() {
            let limit = crate::engine_command::MAX_REPLY_BYTES;
            assert_eq!(limit, 16 * 1024 * 1024);
            let script = format!("{HOLDER} head -c {} /dev/zero; wait", limit + 1);
            let (result, pid, _) = launch(&script, Duration::from_secs(20), limit);
            assert_eq!(
                result.unwrap_err(),
                format!("discover: command reply exceeds {limit} bytes")
            );
            assert!(dead_soon(&pid), "descendant {pid} survived overflow");
        }
    }
}
