use std::{
    error::Error,
    ffi::OsString,
    fmt::{self, Write as _},
    io::{self, Read, Write as _},
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use ata_types::{
    compare::{CompareReport, Status},
    scenario::{PointObservation, Scenario},
};

/// The information an agent needs to create or revise one target port.
#[derive(Debug)]
pub struct AgentTask {
    /// Unit id.
    pub unit: String,
    /// Absolute path to the target workspace.
    pub workspace: PathBuf,
    /// Sample scenarios from the trusted baseline set, in recording order.
    pub scenarios: Vec<Scenario>,
    /// Their baseline observations, keyed by scenario and point.
    pub baseline: Vec<PointObservation>,
    /// Comparison from the latest verification, absent on the first attempt.
    pub previous_comparison: Option<CompareReport>,
}

impl AgentTask {
    /// Render the task for an agent that accepts a plain-text prompt.
    pub fn prompt(&self) -> String {
        let mut prompt = format!(
            "Implement the target port for this unit. Write code in the target workspace; do not edit ATA state.\n\nUnit: {}\nTarget workspace: {}\n\nBaseline examples (scenarios and expected observations by point):\n",
            self.unit,
            self.workspace.display(),
        );
        for scenario in &self.scenarios {
            writeln!(prompt, "scenario {}", scenario.to_json()).unwrap();
            for record in self
                .baseline
                .iter()
                .filter(|record| record.scenario_id == scenario.scenario_id)
            {
                writeln!(
                    prompt,
                    "  {}: expected={}",
                    record.point,
                    record.observation.to_json()
                )
                .unwrap();
            }
        }
        if let Some(report) = &self.previous_comparison {
            prompt.push_str("\nLatest mismatches:\n");
            for point in &report.points {
                for outcome in point
                    .outcomes
                    .iter()
                    .filter(|outcome| outcome.status != Status::Match)
                {
                    writeln!(
                        prompt,
                        "Scenario {} point {} ({} {}):",
                        point.scenario_id,
                        point.point,
                        outcome.category.as_str(),
                        outcome.status.as_str()
                    )
                    .unwrap();
                    for diff in &outcome.differences {
                        writeln!(
                            prompt,
                            "  {} ({}): expected {}, actual {}",
                            diff.path,
                            diff.kind.as_str(),
                            diff.expected.as_deref().unwrap_or("<absent>"),
                            diff.actual.as_deref().unwrap_or("<absent>"),
                        )
                        .unwrap();
                    }
                }
            }
            for record in &report.unexpected {
                writeln!(
                    prompt,
                    "Unexpected observation for scenario {} ({})",
                    record.scenario_id,
                    record.kind.as_str()
                )
                .unwrap();
            }
        }
        prompt
    }
}

/// Output from an invoked agent, even if it failed or timed out.
#[derive(Debug)]
pub struct AgentOutcome {
    /// Captured standard output, as bytes.
    pub stdout: Vec<u8>,
    /// Captured standard error, as bytes.
    pub stderr: Vec<u8>,
    /// Process exit code, absent if a signal terminated the process.
    pub exit_code: Option<i32>,
    /// The command or its output streams did not finish by the deadline.
    pub timed_out: bool,
}

/// An error sending a task or collecting its outcome.
#[derive(Debug)]
pub struct AgentError {
    /// What happened.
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
    /// Send one task and collect its outcome.
    fn invoke(&mut self, task: AgentTask) -> Result<AgentOutcome, AgentError>;
}

/// Runs an argv directly from the repository root with the prompt on standard input.
///
/// `ATA_UNIT` and `ATA_TARGET_WORKSPACE` make the task's identifiers available to
/// non-interactive agents without requiring them to parse the human-readable prompt.
pub struct CommandAgent {
    root: PathBuf,
    argv: Vec<OsString>,
    timeout: Duration,
}

impl CommandAgent {
    /// Configure the working directory, argv and per-attempt timeout.
    pub fn new(root: PathBuf, argv: Vec<OsString>, timeout: Duration) -> Self {
        Self {
            root,
            argv,
            timeout,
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
            .env("ATA_UNIT", &task.unit)
            .env("ATA_TARGET_WORKSPACE", &task.workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let prompt = task.prompt();
        let start = Instant::now();
        let mut child = command.spawn()?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let input = thread::spawn(move || match stdin.write_all(prompt.as_bytes()) {
            // A command is allowed to finish without consuming the entire prompt.
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            result => result,
        });
        let stdout = Capture::start(child.stdout.take().expect("piped stdout"));
        let stderr = Capture::start(child.stderr.take().expect("piped stderr"));
        let (status, timed_out): (ExitStatus, bool) = loop {
            let status = match child.try_wait() {
                Ok(status) => status,
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error.into());
                }
            };
            if let Some(status) = status
                && input.is_finished()
                && stdout.worker.is_finished()
                && stderr.worker.is_finished()
            {
                break (status, false);
            }
            let time_left = self.timeout.saturating_sub(start.elapsed());
            if time_left.is_zero() {
                let status = match status {
                    Some(status) => status,
                    None => {
                        child.kill()?;
                        child.wait()?
                    }
                };
                break (status, true);
            }
            thread::sleep(time_left.min(Duration::from_millis(5)));
        };
        if !timed_out {
            input.join().expect("stdin worker panicked")?;
        }
        Ok(AgentOutcome {
            stdout: stdout.finish(timed_out)?,
            stderr: stderr.finish(timed_out)?,
            exit_code: status.code(),
            timed_out,
        })
    }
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
        // A descendant may still hold a pipe open after the direct child exits.
        // Never let such a pipe keep the caller past the deadline.
        if !timed_out || self.worker.is_finished() {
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
