use std::{
    ffi::OsString,
    io::{self, Read, Write},
    num::NonZeroU32,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::process::CommandExt as _;

use ata_orchestrator::{
    AgentError, AgentInvoker, AgentOutcome, AgentTask, InvocationResult, InvokeRequest, McpLaunch,
    invoke_request, parse_invoke_reply,
};

/// Runs a launcher argv from the repository root. On Unix the deadline applies
/// to its process group; elsewhere only the direct child is terminated.
pub struct CommandAgent {
    root: PathBuf,
    argv: Vec<OsString>,
    deadline_s: NonZeroU32,
    mcp: McpLaunch,
}

impl CommandAgent {
    /// Configure a launcher and the MCP server it gives to the agent.
    pub fn new(root: PathBuf, argv: Vec<OsString>, deadline_s: NonZeroU32, mcp: McpLaunch) -> Self {
        Self {
            root,
            argv,
            deadline_s,
            mcp,
        }
    }
}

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
        #[cfg(unix)]
        command.process_group(0);

        let InvokeRequest {
            json: request,
            instruction_digest,
        } = invoke_request(task, self.mcp.clone(), self.deadline_s)?;
        let timeout = Duration::from_secs(self.deadline_s.get().into());
        let start = Instant::now();
        let mut child = command.spawn()?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let input = thread::spawn(move || match stdin.write_all(request.as_bytes()) {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            result => result,
        });
        let stdout = Capture::start(child.stdout.take().expect("piped stdout"));
        let stderr = Capture::start(child.stderr.take().expect("piped stderr"));
        let status = loop {
            let time_left = timeout.saturating_sub(start.elapsed());
            if time_left.is_zero() {
                terminate(&mut child)?;
                break None;
            }
            // Do not reap the leader while an inherited pipe is still open.
            // Its PID holds the group identity for timeout cleanup.
            if input.is_finished() && stdout.worker.is_finished() && stderr.worker.is_finished() {
                match child.try_wait() {
                    Ok(Some(status)) => break Some(status),
                    Ok(None) => {}
                    Err(error) => {
                        terminate(&mut child)?;
                        return Err(error.into());
                    }
                }
            }
            thread::sleep(time_left.min(Duration::from_millis(5)));
        };
        let timed_out = status.is_none();
        if !timed_out {
            input.join().expect("stdin worker panicked")?;
        }
        let stdout = stdout.finish(timed_out)?;
        let result = match status {
            None => InvocationResult::Timeout,
            Some(status) if !status.success() => InvocationResult::Exit(status.code()),
            Some(_) => parse_invoke_reply(stdout).unwrap_or(InvocationResult::BadResult),
        };
        Ok(AgentOutcome {
            result,
            instruction_digest,
            stderr: stderr.finish(timed_out)?,
        })
    }
}

fn terminate(child: &mut Child) -> io::Result<()> {
    #[cfg(unix)]
    {
        use rustix::{
            io::Errno,
            process::{Pid, Signal, kill_process_group},
        };
        let group = Pid::from_child(child);
        match kill_process_group(group, Signal::KILL) {
            Ok(()) | Err(Errno::SRCH) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.into());
            }
        }
    }
    #[cfg(not(unix))]
    {
        if child.try_wait()?.is_none() {
            child.kill()?;
        }
    }
    // Only the direct child is ours to reap on portable Unix. Orphaned
    // descendants that stayed in the group were signalled above.
    child.wait()?;
    Ok(())
}

struct Capture {
    bytes: Arc<Mutex<Option<Vec<u8>>>>,
    worker: JoinHandle<io::Result<()>>,
}

impl Capture {
    fn start(mut pipe: impl Read + Send + 'static) -> Self {
        let bytes = Arc::new(Mutex::new(Some(Vec::new())));
        let output = Arc::clone(&bytes);
        let worker = thread::spawn(move || {
            let mut buf = [0; 8192];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => return Ok(()),
                    Ok(n) => match output.lock().unwrap().as_mut() {
                        Some(bytes) => bytes.extend_from_slice(&buf[..n]),
                        None => return Ok(()),
                    },
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                }
            }
        });
        Self { bytes, worker }
    }

    fn finish(self, timed_out: bool) -> io::Result<Vec<u8>> {
        // A process outside the group (or a Windows descendant) may keep
        // a pipe open. Do not wait indefinitely for it after a timeout.
        if !timed_out {
            self.worker.join().expect("output worker panicked")?;
        }
        Ok(self
            .bytes
            .lock()
            .unwrap()
            .take()
            .expect("capture collected once"))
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
            workspace: "relative port".into(),
        })
        .unwrap()
    }

    #[test]
    fn launcher_gets_one_canonical_request_and_failed_reply_is_valid() {
        let root = tempfile::tempdir().unwrap();
        let outcome = launcher(
            root.path(),
            r#"cat > request.json; printf '%s' "$1""#,
            r#"{"format":"ata.agent-invoke-result/0","outcome":"failed","agent":{"cli":"fixture","cli_version":"1","model":"test"},"transcript":"tr.log"}"#,
        );
        let instruction = "Call the ata_context tool for unit inc before anything else, then do the work it describes in the target workspace. Do not edit .ata/.";
        let expected = concat!(
            r#"{"deadline_s":1,"format":"ata.agent-invoke/0","instruction":""#,
            "Call the ata_context tool for unit inc before anything else, then do the work it describes in the target workspace. Do not edit .ata/.",
            r#"","mcp":{"command":["/fixture/ata-mcp","--stdio"],"cwd":".","env":{"ATA_CONTEXT_DELIVERY_LOG":"/fixture/delivery"}},"unit":"inc","workspace":"relative port"}"#,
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
        let valid = r#"{"format":"ata.agent-invoke-result/0","outcome":"finished","agent":{"cli":"fixture","cli_version":"1","model":"test"},"transcript":"tr.log"}"#;
        for invalid in [
            "".into(),
            format!("{valid}{valid}"),
            valid.replace("result/0", "result/1"),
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
    fn launcher_timeout_kills_group_when_exited_leader_left_a_descendant() {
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
            "timeout left descendant {descendant} alive"
        );
        assert!(
            !std::path::Path::new(&format!("/proc/{leader}")).exists(),
            "launcher was not reaped"
        );
        assert!(matches!(outcome.result, InvocationResult::Timeout));
    }
}
