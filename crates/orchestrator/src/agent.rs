use std::{
    collections::BTreeMap,
    error::Error,
    ffi::OsString,
    fmt,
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

use ata_types::json::{
    canonical_json, digest, parse_strict,
    serde_json::{Map, Value, json},
};

/// The identifiers for one port attempt. Context itself is delivered through MCP.
#[derive(Debug)]
pub struct AgentTask {
    /// Unit id.
    pub unit: String,
    /// Repository-relative target workspace.
    pub workspace: String,
}

/// MCP startup configuration sent to a launcher.
pub struct McpLaunch {
    /// MCP server argv, with an absolute executable.
    pub command: Vec<String>,
    /// Explicit environment overrides for the MCP server.
    pub env: BTreeMap<String, String>,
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
}

fn parse_reply(stdout: &[u8]) -> Option<InvocationResult> {
    let Value::Object(mut reply) = parse_strict(std::str::from_utf8(stdout).ok()?).ok()? else {
        return None;
    };
    if reply.len() != 4 || reply.get("format")?.as_str()? != "ata.agent-invoke-result/0" {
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

/// Invokes an agent for one port attempt. The agent may edit the target workspace.
pub trait AgentInvoker {
    /// Run the task and collect the launcher result.
    fn invoke(&mut self, task: AgentTask) -> Result<AgentOutcome, AgentError>;
}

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

        let unit = task.unit;
        let instruction = format!(
            "Call the ata_context tool for unit {unit} before anything else, then do the work it describes in the target workspace. Do not edit .ata/."
        );
        let instruction_digest = digest(&instruction);
        let request = canonical_json(&json!({
            "format": "ata.agent-invoke/0",
            "unit": unit,
            "workspace": task.workspace,
            "mcp": {"command": self.mcp.command, "cwd": ".", "env": self.mcp.env},
            "instruction": instruction,
            "deadline_s": self.deadline_s,
        }))
        .map_err(|message| AgentError { message })?;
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
            Some(_) => parse_reply(&stdout).unwrap_or(InvocationResult::BadResult),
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
