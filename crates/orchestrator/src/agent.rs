//! Agent invocation contract: task/outcome types, invoke request encoding, and reply parsing.

use std::{collections::BTreeMap, error::Error, fmt, io, num::NonZeroU32};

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
