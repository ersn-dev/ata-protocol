//! Embedded ATA runtime: binds the kernel to a project's saved session, its tool, and the
//! session's target for the local front ends (`ata` CLI and MCP server).
//!
//! - `open`: session open/init, tool loading (live or snapshotted), and kernel construction.
//! - `sealed_inputs`: making the sealed inputs of the final check on the original.
//! - `workspace`: target workspace resolution, gate isolation (`--env local|separate`), copy scan.
//! - `snapshot`: materializing pinned tool snapshots into a private temporary directory.
//! - `context`: agent context envelope construction and tool-contribution merging.
//! - `add`: `ata add`, which records more inputs or saves a generator of inputs for `ata diff`.
//! - `channel`: the agent channel of the daily commands `ata start`, `ata add` and `ata diff`.
//! - `diff`: `ata diff`, comparing two programs on given or on recorded inputs.
//! - `proposals`: contract proposals for saved `ata diff` options (`--ignore-file`, `--read-with`, `--ignore-stderr`).
//! - `start`: `ata start`, which connects two programs or a manifest and records the original.
//! - `work`: working files in `.ata/work`, which are notes and no evidence.
//! - `final_report`: grouped final-check report, coverage summary, and end-state classification.
//! - `status`: `ata` alone, how the migration stands and what to do next.
//! - `inputs`: `ata inputs`, the recorded inputs that an agent may see.
//! - `hidden`: `ata --show-hidden`, the hidden results of the last final check for a person.
//! - `example`: what the last final check saw of the differences that a proposal would accept.
//! - `independence`: the independence facts of a final check, as JSON and as one line.
//! - `tool_log`: the unprotected log of the daily commands, and its summary for the final report.
//! - `response`: JSON response shapes shared by the CLI and MCP front ends.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use ata_host::{Tool, ToolSession, copy_scan};
use ata_kernel::{Kernel, agent_gate_response, sanitize_agent_error, sanitize_recording_error};
use ata_types::{
    api::{
        AddInputsRequest, AddInputsResponse, AgentAddedInputs, AgentGateResponse, AgentInputs,
        AgentKernelApi, AgentProposalSummary, AgentRecordResponse, AgentSnapshot, AgentUnitState,
        ApiError, DiscoverResponse, ErrorCode, FilesResponse, GateEnvironment, GateResponse,
        KernelApi, ProposalRequest, ProposalResponse, ProposeContractRequest,
        ProposeRemovalRequest, ProposeResponse, RecordRequest, RecordResponse, ReproduceResponse,
        SetModeRequest, StatusRequest, UnitRequest, UserDecisionApi,
    },
    compare::CompareReport,
    contract::{CompareSettings, Rule},
    decisions::{DecisionMode, UndecidedProposal},
    independence::{GateSummaryRequest, GateSummaryResponse},
    json::serde_json::Value as Json,
    policy::{ToolCheckerSpec, ToolPolicyDefaults, VerificationMode},
    sides::{ComponentIdentity, SideError},
    state::{Event, Session, Store},
};

/// Environment variable overriding the local authority directory outside `.ata/`.
pub const AUTHORITY_ENV: &str = "ATA_AUTHORITY_DIR";

/// Rules for the agent that writes the migration target, as a Markdown list. `ata-mcp` sends
/// them as its `instructions`; `docs/agents.md` repeats them verbatim.
pub const AGENT_RULES: &str = "\
- Call `ata_context` for the unit first (or `ata_discover` / `ata_record` if not yet recorded), and do the work it describes.
- Write only in the target workspace, except to restore a changed original. Never edit `.ata/` or the tool's files.
- Loop: edit the target, call `ata_compare` until only differences that your proposals cover remain, then call `ata_gate`. A unit is done when `ata_gate` passes, or when only a waiting proposal keeps it from passing.
- Add inputs at any time with `ata_add_inputs`; no approval is needed. To remove one, submit `ata_propose_removal` and keep working.
- If the original changed, restore it; the gate cannot pass and no inputs can be added until then. If the change is wanted, `ata_record` stages it as a proposal; keep working.
- If a difference cannot be removed, submit a contract proposal (`ata_propose_contract`) and keep working. Never stop to wait for a decision: the user decides the waiting proposals at the end. A proposal has an effect only when approved, or at once under a decision mode that the user set (`in_effect`).
- `requires_human: true` (for example a `copy_scan` match, or recovery) means that only the user can settle it: finish all other work first, then report the `next_command`.
- End with a report: the `summary` of `ata_gate`, what was accepted without the user, and what waits for a decision.
- Some scenarios and results are hidden on purpose. Do not try to reach them; make the target behave like the original instead of fitting the visible results.
";

fn storage_failure(message: String) -> ApiError {
    ApiError {
        code: ErrorCode::StorageFailure,
        message,
    }
}

pub mod add;
mod channel;
pub mod context;
pub mod diff;
pub mod example;
pub mod final_report;
pub mod hidden;
pub mod independence;
pub mod inputs;
mod open;
pub mod proposals;
pub mod response;
mod sealed_inputs;
mod snapshot;
pub mod start;
pub mod status;
pub mod tool_log;
pub mod work;
mod workspace;

pub use open::{open, open_agent};
use open::{store_for, tool_roots};
pub use sealed_inputs::{CheckBudget, DEFAULT_CHECK_BUDGET, InputMaker, MakeLimits};
use snapshot::MaterializedTool;

/// Explicit tool-root and key-directory configuration for programmatic callers
/// that do not want to rely on process-global environment variables.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// Directories searched for installed tool manifests (`<root>/<name>/ata-tool.json`).
    pub tool_roots: Vec<PathBuf>,
    /// Also accept direct `<root>/ata-tool.json` entries (as `ATA_TOOL_PATH` does).
    pub allow_direct: bool,
    /// Optional local authority key directory for `FsStore` (`None` uses the default XDG/HOME lookup).
    /// Keyed by canonical checkout path (for local tests and path-bound overrides).
    pub key_dir: Option<PathBuf>,
    /// Optional portable authority directory (`--authority` / `ATA_AUTHORITY_DIR`), keyed by `session.project_id`.
    pub authority_dir: Option<PathBuf>,
    /// Open with the original side disabled (`--env separate`); ignored by [`Runtime::init`]
    /// and [`Runtime::replace_snapshot`].
    pub separate: bool,
    /// How long one check may go on making sealed inputs beyond the minimum, over all its units.
    pub check_budget: Duration,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            tool_roots: Vec::new(),
            allow_direct: false,
            key_dir: None,
            authority_dir: None,
            separate: false,
            check_budget: DEFAULT_CHECK_BUDGET,
        }
    }
}

/// The check budget of [`RuntimeConfig::from_env`]. Debug builds let tests shorten it with
/// `ATA_TEST_SEALED_BUDGET_MS`. Release builds ignore that variable, so that nobody can weaken
/// a real check.
fn check_budget_from_env() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(millis) = std::env::var("ATA_TEST_SEALED_BUDGET_MS")
        .ok()
        .and_then(|value| value.parse().ok())
    {
        return Duration::from_millis(millis);
    }
    DEFAULT_CHECK_BUDGET
}

impl RuntimeConfig {
    /// Read tool-search configuration from `ATA_TOOL_PATH`, `XDG_CONFIG_HOME`, or `HOME`,
    /// using the default authority key directory.
    pub fn from_env() -> Self {
        let (tool_roots, allow_direct) = tool_roots();
        Self {
            tool_roots,
            allow_direct,
            key_dir: None,
            authority_dir: None,
            separate: false,
            check_budget: check_budget_from_env(),
        }
    }

    /// Override the authority directory when `authority` is `Some` (`--authority`).
    pub fn with_authority(mut self, authority: Option<PathBuf>) -> Self {
        if let Some(dir) = authority {
            self.authority_dir = Some(dir);
        }
        self
    }
}

/// How `Runtime::init` / `ata start` locates the tool manifest.
#[derive(Debug, Clone)]
pub enum ToolSource {
    /// Installed tool name (`--tool <NAME>`).
    Installed(String),
    /// Project-relative path to a manifest (`--manifest <PATH>`).
    Manifest(PathBuf),
}

/// Options for initializing a migration session.
#[derive(Debug, Clone)]
pub struct InitOptions {
    /// Installed tool name or project-relative manifest path.
    pub tool: ToolSource,
    /// Optional source pin restricting the session to one declared source.
    pub source: Option<String>,
    /// Optional target name; `None` selects the only declared target.
    pub target: Option<String>,
    /// Project-relative target workspace directory.
    pub workspace: String,
    /// Whether to snapshot the tool manifest and bound files (`true` unless `--no-snapshot`).
    pub snapshot: bool,
}

/// Tool-declared defaults for one accepted source × resolved target combination.
#[derive(Debug, Clone)]
pub struct SourceDefaults {
    /// Declared source name.
    pub source: String,
    /// Optional comparison settings override.
    pub compare: Option<CompareSettings>,
    /// Optional `may-differ` rules.
    pub may_differ: Vec<Rule>,
    /// Effective policy defaults (target merged with combination).
    pub policy: Option<ToolPolicyDefaults>,
}

/// Outcome of [`Runtime::record_discovering`].
#[derive(Debug)]
pub struct RecordRun {
    /// Number of units discovered if `record` auto-ran discovery on an empty session.
    pub auto_discovered: Option<usize>,
    /// Kernel record response.
    pub response: RecordResponse,
}

/// An embedded kernel bound to a project, its tool, and the session's target.
pub struct Runtime {
    kernel: Kernel,
    tool: Tool,
    session: Session,
    root: PathBuf,
    workspace: PathBuf,
    config: RuntimeConfig,
    agent_channel: bool,
    /// Shared by the input makers of every kernel this runtime builds.
    check_budget: CheckBudget,
    /// Keeps a materialized tool snapshot directory alive for the lifetime of this runtime.
    _materialized: Option<MaterializedTool>,
}

impl Runtime {
    fn restrict_to_agent(&mut self) {
        self.agent_channel = true;
        self.kernel.restrict_to_agent();
    }

    /// Access the kernel's user-channel migration and decision operations.
    pub fn api(&mut self) -> &mut dyn UserDecisionApi {
        &mut self.kernel
    }

    /// The decision mode in force, also before any unit is discovered.
    pub fn decision_mode(&mut self) -> Result<DecisionMode, ApiError> {
        let mut tx = store_for(self.root.clone(), &self.config).lock()?;
        Ok(tx.history()?.mode)
    }

    /// The current proposals that nobody has decided, in log order for each unit.
    pub fn waiting_proposals(&mut self) -> Result<Vec<UndecidedProposal>, ApiError> {
        let status = self.api().status(StatusRequest { unit: None })?;
        Ok(status
            .units
            .into_iter()
            .flat_map(|unit| unit.decisions.undecided)
            .collect())
    }

    /// The waiting proposals that setting `mode` accepts at once, each with its review.
    pub fn would_accept(&mut self, mode: DecisionMode) -> Result<Vec<ProposalResponse>, ApiError> {
        let accepted = self.api().would_accept(SetModeRequest { mode })?;
        accepted
            .proposals
            .into_iter()
            .map(|proposal| self.api().proposal(ProposalRequest { proposal }))
            .collect()
    }

    /// Discover units through the bound tool and record them in the migration log.
    pub fn discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        self.kernel.discover()
    }

    /// Record baselines for the requested (or all supported) units, auto-running `discover` once
    /// when no units have been discovered yet.
    pub fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError> {
        Ok(self.record_discovering(request)?.response)
    }

    /// [`Runtime::record`], also saying how many units the automatic discovery found.
    pub fn record_discovering(&mut self, request: RecordRequest) -> Result<RecordRun, ApiError> {
        let auto_discovered = if !self.kernel.has_discovered_units()? {
            Some(self.kernel.discover()?.units.len())
        } else {
            None
        };
        Ok(RecordRun {
            auto_discovered,
            response: self.kernel.record(request)?,
        })
    }

    /// Start a new check: the gates and `reproduce` runs that follow share one fresh budget for
    /// making sealed inputs. A front end calls this once per command, before the first unit.
    pub fn begin_check(&mut self) {
        self.check_budget.renew(self.config.check_budget);
    }

    /// Add inputs to recorded or empty units without approval.
    pub fn add_inputs(&mut self, request: AddInputsRequest) -> Result<AddInputsResponse, ApiError> {
        self.kernel.add_inputs(request)
    }

    /// Propose to remove recorded inputs; they count until the proposal is approved.
    pub fn propose_removal(
        &mut self,
        request: ProposeRemovalRequest,
    ) -> Result<ProposeResponse, ApiError> {
        self.kernel.propose_removal(request)
    }

    /// List the original files associated with a discovered unit.
    pub fn files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError> {
        self.kernel.files(request)
    }

    /// Propose a migration contract for a unit.
    pub fn propose_contract(
        &mut self,
        request: ProposeContractRequest,
    ) -> Result<ProposeResponse, ApiError> {
        self.kernel.propose_contract(request)
    }

    /// Compute the latest gate summary for one unit or the full session.
    pub fn gate_summary(
        &mut self,
        request: GateSummaryRequest,
    ) -> Result<GateSummaryResponse, ApiError> {
        self.kernel.gate_summary(request)
    }

    /// Declared checker component identities available on the bound target.
    pub fn checkers(&self) -> Result<Vec<ComponentIdentity>, ApiError> {
        self.kernel.checkers()
    }

    /// Reproduce a unit's baseline on the original side, precompute copy-scan fingerprints over
    /// the manifest's `original_files`, and append a signed `reproduce` event.
    pub fn reproduce(&mut self, unit: String) -> Result<ReproduceResponse, ApiError> {
        let original_files = self.tool.original_file_paths();
        let ignored_names = self.tool.ignored_names();
        let built = copy_scan::build_fingerprints(&self.root, &original_files, &ignored_names);
        let (digest, object) = match built.map_err(storage_failure)? {
            Some((index, object)) => (Some(index.digest().to_owned()), Some(object)),
            None => (None, None),
        };
        self.kernel.reproduce(unit, digest, object)
    }

    /// Run the verification gate with default local temp-dir isolation and copy scan.
    pub fn gate(&mut self, unit: String) -> Result<GateResponse, ApiError> {
        self.gate_with_env(unit, GateEnvironment::Local)
    }

    /// Run the verification gate with explicit environment isolation (`local` temp-dir staging or
    /// `separate` without original sources) using the default verification mode.
    pub fn gate_with_env(
        &mut self,
        unit: String,
        env: GateEnvironment,
    ) -> Result<GateResponse, ApiError> {
        self.gate_with_env_and_mode(unit, env, VerificationMode::Default)
    }

    /// Build the agent context for a unit and add the tool's contribution.
    pub fn context(&mut self, request: UnitRequest) -> Result<Json, ApiError> {
        let snapshot = self.kernel.agent_snapshot(request)?;
        let checkers = self.kernel.checkers().map_err(sanitize_agent_error)?;
        let mut envelope = context::envelope(
            self.session.clone(),
            self.tool.name().to_owned(),
            snapshot.state,
            snapshot.comparison,
            checkers,
        )?;
        let session = tool_session(&self.root, &self.workspace, &self.session.target);
        if let Some(contribution) = self
            .tool
            .context(
                session,
                envelope["unit"].as_str().expect("unit id").to_owned(),
                envelope.clone(),
            )
            .map_err(|err| {
                side_error(
                    self.session.tool_reference(),
                    Some(&self.session.target),
                    err,
                )
            })?
        {
            envelope = context::merge(envelope, contribution);
        }
        Ok(envelope)
    }

    /// The persistent configuration used to construct this runtime.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The resolved workspace used by the target side.
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Optional comparison settings declared for the given source × resolved target combination.
    pub fn tool_compare_for(&self, source: &str) -> Option<CompareSettings> {
        self.tool.compare_for(source)
    }

    /// All source names declared by the tool manifest.
    pub fn source_names(&self) -> Vec<String> {
        self.tool.source_names()
    }

    /// Accepted source names and their optional tool-level comparison settings for the resolved target.
    pub fn accepted_sources(&self) -> Vec<(String, Option<CompareSettings>)> {
        self.tool
            .source_names()
            .into_iter()
            .filter(|source| self.tool.accepts_source(source))
            .filter(|source| {
                self.session
                    .source
                    .as_deref()
                    .is_none_or(|pin| pin == source)
            })
            .map(|source| {
                let compare = self.tool.compare_for(&source);
                (source, compare)
            })
            .collect()
    }

    /// Accepted source names with their full tool-declared defaults (comparison, `may_differ`,
    /// and merged policy defaults) for transparent `ata start` reporting.
    pub fn accepted_source_defaults(&self) -> Vec<SourceDefaults> {
        self.tool
            .source_names()
            .into_iter()
            .filter(|source| self.tool.accepts_source(source))
            .filter(|source| {
                self.session
                    .source
                    .as_deref()
                    .is_none_or(|pin| pin == source)
            })
            .map(|source| {
                let compare = self.tool.compare_for(&source);
                let may_differ = self.tool.may_differ_for(&source);
                let policy = self.tool.policy_for(&source);
                SourceDefaults {
                    source,
                    compare,
                    may_differ,
                    policy,
                }
            })
            .collect()
    }

    /// Target-level policy defaults declared in the tool manifest, if any.
    pub fn target_policy(&self) -> Option<ToolPolicyDefaults> {
        self.tool.target_policy()
    }

    /// Resolved checker specifications declared on the resolved target.
    pub fn default_checkers(&self) -> Result<Vec<ToolCheckerSpec>, ApiError> {
        self.tool.checker_specs().map_err(|err| {
            side_error(
                self.session.tool_reference(),
                Some(&self.session.target),
                err,
            )
        })
    }

    /// Active snapshot digest if the session was initialized with a pinned tool snapshot.
    pub fn snapshot_digest(&self) -> Result<Option<String>, ApiError> {
        let mut tx = store_for(self.root.clone(), &self.config).lock()?;
        let history = tx.history()?;
        Ok(history
            .events
            .iter()
            .rev()
            .find_map(|line| match &line.event {
                Event::Snapshot(ev) if history.trusts(line.seq) => Some(ev.snapshot_digest.clone()),
                _ => None,
            }))
    }
}

/// Agent-restricted runtime handle exposing sanitized kernel operations and agent context.
pub struct AgentRuntime {
    runtime: Runtime,
}

impl AgentRuntime {
    /// Build the sanitized agent context and merge the tool's contribution.
    pub fn agent_context(&mut self, request: UnitRequest) -> Result<Json, ApiError> {
        self.runtime.context(request).map_err(sanitize_agent_error)
    }

    /// Run the verification gate on the agent channel, optionally forcing a rerun (`--again`).
    pub fn agent_gate_with_again(
        &mut self,
        unit: String,
        again: bool,
    ) -> Result<AgentGateResponse, ApiError> {
        self.runtime.begin_check();
        let gate = self
            .runtime
            .gate_with_options(
                unit,
                GateEnvironment::Local,
                VerificationMode::Default,
                again,
            )
            .map_err(sanitize_agent_error)?;
        Ok(agent_gate_response(&gate))
    }
}

impl AgentKernelApi for AgentRuntime {
    fn agent_discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        self.runtime.discover().map_err(sanitize_agent_error)
    }

    fn agent_record(&mut self, request: RecordRequest) -> Result<AgentRecordResponse, ApiError> {
        let response = self
            .runtime
            .record(request)
            .map_err(sanitize_recording_error)?;
        Ok(response.into())
    }

    fn agent_add_inputs(
        &mut self,
        request: AddInputsRequest,
    ) -> Result<Vec<AgentAddedInputs>, ApiError> {
        let response = self
            .runtime
            .add_inputs(request)
            .map_err(sanitize_recording_error)?;
        Ok(response
            .units
            .into_iter()
            .map(|entry| AgentAddedInputs {
                unit: entry.unit,
                added: entry.added,
                known: entry.known,
            })
            .collect())
    }

    fn agent_propose_removal(
        &mut self,
        request: ProposeRemovalRequest,
    ) -> Result<AgentProposalSummary, ApiError> {
        let response = self
            .runtime
            .propose_removal(request)
            .map_err(sanitize_recording_error)?;
        Ok(response.into())
    }

    fn agent_files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError> {
        self.runtime.files(request).map_err(sanitize_agent_error)
    }

    fn agent_compare(&mut self, request: UnitRequest) -> Result<CompareReport, ApiError> {
        // Kernel-side hidden-scenario redaction stays inside `Kernel::agent_compare`.
        self.runtime.kernel.agent_compare(request)
    }

    fn agent_inputs(&mut self, request: UnitRequest) -> Result<AgentInputs, ApiError> {
        self.runtime.kernel.agent_inputs(request)
    }

    fn agent_snapshot(&mut self, request: UnitRequest) -> Result<AgentSnapshot, ApiError> {
        // Kernel-side hidden-scenario redaction stays inside `Kernel::agent_snapshot`.
        self.runtime.kernel.agent_snapshot(request)
    }

    fn agent_propose_contract(
        &mut self,
        request: ProposeContractRequest,
    ) -> Result<AgentProposalSummary, ApiError> {
        let response = self
            .runtime
            .propose_contract(request)
            .map_err(sanitize_agent_error)?;
        Ok(response.into())
    }

    fn agent_gate(&mut self, request: UnitRequest) -> Result<AgentGateResponse, ApiError> {
        self.agent_gate_with_again(request.unit, false)
    }

    fn agent_status(&mut self, request: StatusRequest) -> Result<Vec<AgentUnitState>, ApiError> {
        // Kernel-side status redaction and handoff classification stay inside `Kernel::agent_status`.
        self.runtime.kernel.agent_status(request)
    }
}

fn tool_session(root: &Path, workspace: &Path, target: &str) -> ToolSession {
    ToolSession {
        root: root.to_owned(),
        workspace: workspace.to_owned(),
        target: target.to_owned(),
    }
}

fn side_error(tool: &str, target: Option<&str>, err: SideError) -> ApiError {
    let message = match target {
        Some(target) => format!("tool {tool:?}, target {target:?}: {}", err.message),
        None => format!("tool {tool:?}: {}", err.message),
    };
    ApiError {
        code: ErrorCode::SideFailure,
        message,
    }
}
