use std::{
    ffi::OsString,
    io::{self, Read, Write},
    num::NonZeroU32,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use ata_host::ProcessTree;
use ata_orchestrator::{
    AgentError, AgentInvoker, AgentOutcome, AgentTask, InvocationResult, InvokeRequest, McpLaunch,
    invoke_request, parse_invoke_reply,
};

/// Runs a launcher argv from the project root. On Unix the deadline applies
/// to its process group; elsewhere only the direct child is terminated.
pub struct CommandAgent {
    root: PathBuf,
    argv: Vec<OsString>,
    deadline_seconds: NonZeroU32,
    mcp: McpLaunch,
}

impl CommandAgent {
    /// Configure a launcher and the MCP server it gives to the agent.
    pub fn new(
        root: PathBuf,
        argv: Vec<OsString>,
        deadline_seconds: NonZeroU32,
        mcp: McpLaunch,
    ) -> Self {
        Self {
            root,
            argv,
            deadline_seconds,
            mcp,
        }
    }
}

/// Agent stdout bound; an agent reply is one small JSON object. Non-normative.
const MAX_STDOUT_BYTES: usize = 1024 * 1024;
/// Agent stderr bytes kept (the tail); the pipe is still drained to the end. Non-normative.
const STDERR_TAIL_BYTES: usize = 64 * 1024;

impl AgentInvoker for CommandAgent {
    fn invoke(&mut self, task: AgentTask) -> Result<AgentOutcome, AgentError> {
        let (program, args) = self.argv.split_first().ok_or_else(|| AgentError {
            message: "agent command is empty".into(),
        })?;
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&self.root)
            .env_remove("ATA_UNIT")
            .env_remove("ATA_TARGET_WORKSPACE")
            .env_remove("ATA_CONTEXT_DELIVERY_LOG")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let InvokeRequest {
            json: request,
            instruction_digest,
        } = invoke_request(task, self.mcp.clone(), self.deadline_seconds)?;
        let timeout = Duration::from_secs(self.deadline_seconds.get().into());
        let start = Instant::now();
        let mut tree = ProcessTree::spawn(&mut command)?;
        let mut stdin = tree.stdin.take().expect("piped stdin");
        let input = thread::spawn(move || match stdin.write_all(request.as_bytes()) {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            result => result,
        });
        let stdout = Capture::start(
            tree.stdout.take().expect("piped stdout"),
            Keep::Head(MAX_STDOUT_BYTES),
        );
        let stderr = Capture::start(
            tree.stderr.take().expect("piped stderr"),
            Keep::Tail(STDERR_TAIL_BYTES),
        );
        // The tree is killed when the leader exits, on timeout, on overflow, and on any error
        // return below (drop), so no pipe outlives this call.
        let mut overflow = false;
        let status = loop {
            if stdout.state.lock().unwrap().dropped > 0 {
                overflow = true;
                tree.terminate()?;
                break None;
            }
            let time_left = timeout.saturating_sub(start.elapsed());
            if time_left.is_zero() {
                tree.terminate()?;
                break None;
            }
            if let Some(status) = tree.try_finish()? {
                break Some(status);
            }
            thread::sleep(time_left.min(Duration::from_millis(5)));
        };
        let killed = status.is_none();
        if !killed {
            input.join().expect("stdin worker panicked")?;
        }
        let stdout = stdout.finish(killed)?;
        let stderr = stderr.finish(killed)?;
        let overflow = overflow || stdout.dropped > 0;
        let result = match status {
            _ if overflow => InvocationResult::BadResult,
            None => InvocationResult::Timeout,
            Some(status) if !status.success() => InvocationResult::Exit(status.code()),
            Some(_) => parse_invoke_reply(stdout.bytes).unwrap_or(InvocationResult::BadResult),
        };
        Ok(AgentOutcome {
            result,
            instruction_digest,
            stderr: stderr.bytes,
            stderr_truncated: stderr.dropped > 0,
            stderr_dropped_bytes: stderr.dropped,
        })
    }
}

/// Which end of a stream a [`Capture`] keeps once it reaches its bound.
#[derive(Clone, Copy)]
enum Keep {
    Head(usize),
    Tail(usize),
}

#[derive(Default)]
struct Captured {
    bytes: Vec<u8>,
    /// Bytes read but not kept.
    dropped: u64,
}

struct Capture {
    state: Arc<Mutex<Captured>>,
    worker: JoinHandle<io::Result<()>>,
}

impl Capture {
    fn start(mut pipe: impl Read + Send + 'static, keep: Keep) -> Self {
        let state = Arc::new(Mutex::new(Captured::default()));
        let output = Arc::clone(&state);
        let worker = thread::spawn(move || {
            let mut buf = [0; 8192];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => return Ok(()),
                    Ok(n) => {
                        let mut state = output.lock().unwrap();
                        match keep {
                            Keep::Head(limit) => {
                                let room = limit.saturating_sub(state.bytes.len()).min(n);
                                state.bytes.extend_from_slice(&buf[..room]);
                                state.dropped += (n - room) as u64;
                                if state.dropped > 0 {
                                    // The caller kills the group; stop reading.
                                    return Ok(());
                                }
                            }
                            Keep::Tail(limit) => {
                                state.bytes.extend_from_slice(&buf[..n]);
                                let excess = state.bytes.len().saturating_sub(limit);
                                state.bytes.drain(..excess);
                                state.dropped += excess as u64;
                            }
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                }
            }
        });
        Self { state, worker }
    }

    fn finish(self, killed: bool) -> io::Result<Captured> {
        // A process outside the group (or a Windows descendant outside the job) may keep
        // a pipe open. Do not wait for it once the tree was killed (timeout or overflow).
        if !killed {
            self.worker.join().expect("output worker panicked")?;
        }
        Ok(std::mem::take(&mut *self.state.lock().unwrap()))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn launcher(root: &std::path::Path, script: &str, arg: &str) -> AgentOutcome {
        let mcp = McpLaunch {
            command: vec!["/fixture/ata-mcp".into(), "--stdio".into()],
            env: BTreeMap::from([(
                "ATA_CONTEXT_DELIVERY_LOG".into(),
                "/fixture/delivery".into(),
            )]),
        };
        CommandAgent::new(
            root.into(),
            ["sh", "-c", script, "launcher", arg]
                .map(Into::into)
                .to_vec(),
            std::num::NonZeroU32::MIN,
            mcp,
        )
        .invoke(AgentTask {
            unit: "inc".into(),
            workspace: "relative migrated".into(),
        })
        .unwrap()
    }

    #[test]
    fn launcher_gets_one_canonical_request_and_failed_reply_is_valid() {
        let root = tempfile::tempdir().unwrap();
        let outcome = launcher(
            root.path(),
            r#"cat > request.json; printf '%s' "$1""#,
            r#"{"schema":"urn:ata-protocol:schema:agent-invoke-result:0","outcome":"failed","agent":{"cli":"fixture","cli_version":"1","model":"test"},"transcript":"tr.log"}"#,
        );
        let instruction = "Call the ata_context tool for unit inc before anything else, then do the work it describes in the target workspace. Do not edit .ata/.";
        let expected = concat!(
            r#"{"deadline_seconds":1,"instruction":""#,
            "Call the ata_context tool for unit inc before anything else, then do the work it describes in the target workspace. Do not edit .ata/.",
            r#"","mcp":{"command":["/fixture/ata-mcp","--stdio"],"cwd":".","env":{"ATA_CONTEXT_DELIVERY_LOG":"/fixture/delivery"}},"schema":"urn:ata-protocol:schema:agent-invoke:0","unit":"inc","workspace":"relative migrated"}"#,
        );
        assert_eq!(
            std::fs::read(root.path().join("request.json")).unwrap(),
            expected.as_bytes()
        );
        assert_eq!(
            outcome.instruction_digest,
            ata_types::json::digest(instruction)
        );
        let InvocationResult::Failed(provenance) = outcome.result else {
            panic!(
                "expected the launcher's failure reply, got {:?}",
                outcome.result
            );
        };
        assert_eq!(provenance.transcript, "tr.log");
        assert_eq!(provenance.agent.cli_version, "1");
    }

    #[test]
    fn malformed_launcher_result_differs_from_nonzero_exit() {
        let root = tempfile::tempdir().unwrap();
        let valid = r#"{"schema":"urn:ata-protocol:schema:agent-invoke-result:0","outcome":"finished","agent":{"cli":"fixture","cli_version":"1","model":"test"},"transcript":"tr.log"}"#;
        for invalid in [
            "".into(),
            format!("{valid}{valid}"),
            valid.replace("invoke-result:0", "invoke-result:1"),
            valid.replace(r#""model":"test""#, r#""model":"first","model":"test""#),
            valid.replace("tr.log", ""),
        ] {
            let outcome = launcher(root.path(), r#"printf '%s' "$1""#, &invalid);
            assert!(
                matches!(outcome.result, InvocationResult::BadResult),
                "{invalid:?}"
            );
        }
        let outcome = launcher(
            root.path(),
            r#"printf '%s' "$1"; printf '\000exit' >&2; exit 7"#,
            valid,
        );
        assert!(matches!(outcome.result, InvocationResult::Exit(Some(7))));
        assert_eq!(outcome.stderr, b"\0exit");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn launcher_exit_kills_group_when_exited_leader_left_a_descendant() {
        use std::{
            fs, thread,
            time::{Duration, Instant},
        };

        let root = tempfile::tempdir().unwrap();
        let outcome = launcher(
            root.path(),
            r#"sleep 5 & printf '%s %s\n' "$$" "$!" > pids; exit 7"#,
            "",
        );
        let pids = fs::read_to_string(root.path().join("pids")).unwrap();
        let (leader, descendant) = pids.trim().split_once(' ').unwrap();
        let descendant_alive = || match fs::read_to_string(format!("/proc/{descendant}/stat")) {
            Ok(stat) => !matches!(stat.rsplit_once(") ").unwrap().1.as_bytes()[0], b'Z' | b'X'),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(err) => panic!("cannot inspect descendant: {err}"),
        };
        let until = Instant::now() + Duration::from_millis(150);
        while descendant_alive() && Instant::now() < until {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !descendant_alive(),
            "exit left descendant {descendant} alive"
        );
        assert!(
            !std::path::Path::new(&format!("/proc/{leader}")).exists(),
            "launcher was not reaped"
        );
        assert!(matches!(outcome.result, InvocationResult::Exit(Some(7))));
    }

    const VALID: &str = r#"{"schema":"urn:ata-protocol:schema:agent-invoke-result:0","outcome":"finished","agent":{"cli":"fixture","cli_version":"1","model":"test"},"transcript":"tr.log"}"#;

    #[test]
    fn agent_stdout_over_the_cap_is_a_bad_result_and_kills_the_group() {
        let root = tempfile::tempdir().unwrap();
        let over = MAX_STDOUT_BYTES + 1;
        let outcome = launcher(
            root.path(),
            &format!(
                r#"sleep 30 & echo $! > pid; head -c {over} /dev/zero; printf '%s' "$1"; sleep 30"#
            ),
            VALID,
        );
        assert!(matches!(outcome.result, InvocationResult::BadResult));
        let pid = std::fs::read_to_string(root.path().join("pid")).unwrap();
        assert!(descendant_dead(pid.trim()), "descendant {pid} survived");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stdout_overflow_does_not_wait_for_an_escaped_stderr_holder() {
        let root = tempfile::tempdir().unwrap();
        let over = MAX_STDOUT_BYTES + 1;
        let start = Instant::now();
        let outcome = launcher(
            root.path(),
            &format!(r#"setsid sleep 30 >/dev/null & echo $! > pid; head -c {over} /dev/zero"#),
            "",
        );
        let elapsed = start.elapsed();
        let pid = std::fs::read_to_string(root.path().join("pid")).unwrap();
        Command::new("kill").arg(pid.trim()).status().unwrap();
        assert!(matches!(outcome.result, InvocationResult::BadResult));
        assert!(
            elapsed < Duration::from_secs(10),
            "collection waited {elapsed:?} for a descendant outside the group"
        );
    }

    #[test]
    fn agent_stderr_keeps_a_tail_with_a_truncation_flag() {
        let root = tempfile::tempdir().unwrap();
        let total = STDERR_TAIL_BYTES * 3 + 5;
        let outcome = launcher(
            root.path(),
            &format!(
                r#"head -c {total} /dev/zero | tr '\0' a >&2; printf TAIL >&2; printf '%s' "$1""#
            ),
            VALID,
        );
        assert!(matches!(outcome.result, InvocationResult::Finished(_)));
        assert!(outcome.stderr_truncated);
        assert_eq!(outcome.stderr.len(), STDERR_TAIL_BYTES);
        assert!(outcome.stderr.ends_with(b"aTAIL"));
        assert_eq!(
            outcome.stderr_dropped_bytes,
            (total + 4 - STDERR_TAIL_BYTES) as u64
        );
    }

    fn descendant_dead(pid: &str) -> bool {
        let alive = || {
            let out = Command::new("ps")
                .args(["-o", "stat=", "-p", pid])
                .output()
                .unwrap();
            let stat = String::from_utf8_lossy(&out.stdout);
            !stat.trim().is_empty() && !stat.trim().starts_with('Z')
        };
        let until = Instant::now() + Duration::from_secs(2);
        while alive() && Instant::now() < until {
            thread::sleep(Duration::from_millis(5));
        }
        !alive()
    }
}
