//! Agent invocation contract (tasks, invoke request encoding, reply parsing, invoker trait) and
//! [`CommandAgent`], the subprocess launcher with bounded output capture and a deadline.

use std::{
    collections::BTreeMap,
    error::Error,
    ffi::OsString,
    fmt,
    io::{self, Read, Write},
    num::NonZeroU32,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use ata_host::ProcessTree;
use ata_types::json::{
    canonical_json, digest, parse_strict,
    serde_json::{Map, Value, json},
};
/// Rules for the agent that writes the migration target, as a Markdown list. The single
/// source for the `ata migrate` launch instruction and the `ata-mcp` `instructions` field;
/// `docs/agents.md` repeats it verbatim.
pub const AGENT_RULES: &str = "\
- Call `ata_context` for the unit first (or `ata_discover` / `ata_record` if not yet recorded), and do the work it describes.
- Write only in the target workspace. Never edit `.ata/` or the tool's files.
- Loop: edit the target, call `ata_compare` until no differences remain, then call `ata_gate`. A unit is done only when `ata_gate` passes.
- If a difference cannot be removed, submit a contract proposal (`ata_propose_contract`); only the user approves it.
- If any tool reports `requires_human: true` (for example a pending proposal, exhausted sealed pool, `copy_scan` match, stale original revision, or recovery), stop and ask the user to run the suggested `next_command`.
- Some scenarios and results are hidden on purpose. Do not try to reach them; make the target behave like the original instead of fitting the visible results.
";

/// The identifiers for one migration attempt. Context itself is delivered through MCP.
#[derive(Debug)]
pub struct AgentTask {
    /// Unit id.
    pub unit: String,
    /// Project-relative target workspace.
    pub workspace: String,
}

/// MCP startup configuration sent to a launcher.
#[derive(Debug, Clone)]
pub struct McpLaunch {
    /// MCP server argv, with an absolute executable.
    pub command: Vec<String>,
    /// Explicit environment overrides for the MCP server.
    pub env: BTreeMap<String, String>,
}

/// Canonical `urn:ata-protocol:schema:agent-invoke:0` request payload and instruction digest.
#[derive(Debug, Clone)]
pub struct InvokeRequest {
    /// Canonical JSON payload written to the launcher's stdin.
    pub json: String,
    /// SHA-256 digest of the instruction string sent in the request.
    pub instruction_digest: String,
}

/// Launcher-reported identity, not verification evidence.
#[derive(Debug)]
pub struct AgentIdentity {
    /// Launcher-reported client name.
    pub cli: String,
    /// Client version string.
    pub cli_version: String,
    /// Model selected for the invocation.
    pub model: String,
}

/// Validated, launcher-reported provenance for either reply outcome.
#[derive(Debug)]
pub struct AgentProvenance {
    /// Launcher-reported client and model.
    pub agent: AgentIdentity,
    /// Launcher-reported transcript path.
    pub transcript: String,
}

/// Launcher result, independent of the comparison and gate verdicts.
#[derive(Debug)]
pub enum InvocationResult {
    /// The agent finished its turn, without claiming verification success.
    Finished(AgentProvenance),
    /// The launcher reported that the agent could not finish.
    Failed(AgentProvenance),
    /// The launcher exceeded its deadline.
    Timeout,
    /// Nonzero exit, or no numeric code if terminated by a signal.
    Exit(Option<i32>),
    /// The launcher exited normally but did not return a valid result.
    BadResult,
}

impl InvocationResult {
    /// Stable name used in the invocation report.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Finished(_) => "finished",
            Self::Failed(_) => "failed",
            Self::Timeout => "timeout",
            Self::Exit(_) => "exit",
            Self::BadResult => "bad-result",
        }
    }
}

/// One invocation record. Kept outside kernel state and gate evidence.
#[derive(Debug)]
pub struct AgentOutcome {
    /// Launcher outcome and, where available, its provenance.
    pub result: InvocationResult,
    /// Digest of the instruction sent to the launcher.
    pub instruction_digest: String,
    /// Launcher diagnostics, not verification evidence.
    pub stderr: Vec<u8>,
    /// Whether `stderr` is only the tail of what the launcher wrote.
    pub stderr_truncated: bool,
    /// Bytes written to stderr that `stderr` no longer holds.
    pub stderr_dropped_bytes: u64,
}

/// Build the canonical `urn:ata-protocol:schema:agent-invoke:0` request and instruction digest for a task.
pub fn invoke_request(
    task: AgentTask,
    mcp: McpLaunch,
    deadline_seconds: NonZeroU32,
) -> Result<InvokeRequest, AgentError> {
    let (unit, workspace) = (task.unit, task.workspace);
    let instruction = format!(
        "You are migrating unit {unit}; the target workspace is {workspace}.\n\n{AGENT_RULES}"
    );
    let instruction_digest = digest(&instruction);
    let json = canonical_json(&json!({
        "schema": "urn:ata-protocol:schema:agent-invoke:0",
        "unit": unit,
        "workspace": workspace,
        "mcp": {"command": mcp.command, "cwd": ".", "env": mcp.env},
        "instruction": instruction,
        "deadline_seconds": deadline_seconds,
    }))
    .map_err(|message| AgentError { message })?;
    Ok(InvokeRequest {
        json,
        instruction_digest,
    })
}

/// Parse a launcher stdout payload as an `urn:ata-protocol:schema:agent-invoke-result:0` reply.
pub fn parse_invoke_reply(stdout: Vec<u8>) -> Option<InvocationResult> {
    let Value::Object(mut reply) = parse_strict(std::str::from_utf8(&stdout).ok()?).ok()? else {
        return None;
    };
    if reply.len() != 4
        || reply.get("schema")?.as_str()? != "urn:ata-protocol:schema:agent-invoke-result:0"
    {
        return None;
    }
    let Value::Object(mut agent) = reply.remove("agent")? else {
        return None;
    };
    if agent.len() != 3 {
        return None;
    }
    let provenance = AgentProvenance {
        agent: AgentIdentity {
            cli: take_string(&mut agent, "cli")?,
            cli_version: take_string(&mut agent, "cli_version")?,
            model: take_string(&mut agent, "model")?,
        },
        transcript: take_string(&mut reply, "transcript")?,
    };
    match reply.get("outcome")?.as_str()? {
        "finished" => Some(InvocationResult::Finished(provenance)),
        "failed" => Some(InvocationResult::Failed(provenance)),
        _ => None,
    }
}

fn take_string(object: &mut Map<String, Value>, key: &str) -> Option<String> {
    match object.remove(key)? {
        Value::String(s) if !s.trim().is_empty() && !s.contains('\0') => Some(s),
        _ => None,
    }
}

/// An error starting or communicating with the launcher.
#[derive(Debug)]
pub struct AgentError {
    /// Human-readable invocation failure.
    pub message: String,
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for AgentError {}

impl From<io::Error> for AgentError {
    fn from(error: io::Error) -> Self {
        Self {
            message: format!("agent I/O: {error}"),
        }
    }
}

/// Invokes an agent for one migration attempt. The agent may edit the target workspace.
pub trait AgentInvoker {
    /// Run the task and collect the launcher result.
    fn invoke(&mut self, task: AgentTask) -> Result<AgentOutcome, AgentError>;
}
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
        let instruction = format!(
            "You are migrating unit inc; the target workspace is relative migrated.\n\n{}",
            AGENT_RULES
        );
        let expected = format!(
            r#"{{"deadline_seconds":1,"instruction":{},"mcp":{{"command":["/fixture/ata-mcp","--stdio"],"cwd":".","env":{{"ATA_CONTEXT_DELIVERY_LOG":"/fixture/delivery"}}}},"schema":"urn:ata-protocol:schema:agent-invoke:0","unit":"inc","workspace":"relative migrated"}}"#,
            ata_types::json::canonical_json(&instruction.as_str().into()).unwrap()
        );
        assert_eq!(
            std::fs::read(root.path().join("request.json")).unwrap(),
            expected.as_bytes()
        );
        assert_eq!(
            outcome.instruction_digest,
            ata_types::json::digest(&instruction)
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
        let root = tempfile::tempdir().unwrap();
        let outcome = launcher(
            root.path(),
            r#"sleep 5 & printf '%s %s\n' "$$" "$!" > pids; exit 7"#,
            "",
        );
        let pids = std::fs::read_to_string(root.path().join("pids")).unwrap();
        let (leader, descendant) = pids.trim().split_once(' ').unwrap();
        assert!(
            descendant_dead(descendant),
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
