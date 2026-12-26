//! Embedded ATA runtime: binds the kernel to a project's saved session, its tool, and the
//! session's target for the local front ends (`ata` CLI and MCP server).
//!
//! - `open`: session open/init, tool loading (live or snapshotted), and kernel construction.
//! - `seal`: record-time auto-sealing and `ata seal` fuzzed-scenario sealing.
//! - `workspace`: target workspace resolution, gate isolation (`--env local|separate`), copy scan.
//! - `snapshot`: materializing pinned tool snapshots into a private temporary directory.
//! - `context`: agent context envelope construction and tool-contribution merging.
//! - `diff`: `ata diff OLD NEW`, comparing two programs on given inputs without a session.
//! - `response`: JSON response shapes shared by the CLI and MCP front ends.

use std::path::{Path, PathBuf};

use ata_host::{Tool, ToolSession, copy_scan};
use ata_kernel::{Kernel, agent_gate_response, sanitize_agent_error, sanitize_recording_error};
use ata_types::{
    api::{
        AddInputsRequest, AddInputsResponse, AgentAddedInputs, AgentGateResponse, AgentKernelApi,
        AgentProposalSummary, AgentRecordResponse, AgentSnapshot, AgentUnitState, ApiError,
        DiscoverResponse, ErrorCode, FilesResponse, GateEnvironment, GateResponse, KernelApi,
        ProposalRequest, ProposalResponse, ProposeContractRequest, ProposeRemovalRequest,
        ProposeResponse, RecordRequest, RecordResponse, ReproduceResponse, StatusRequest,
        UnitRequest, UserDecisionApi,
    },
    compare::CompareReport,
    confidence::{ConfidenceRequest, ConfidenceResponse},
    contract::{CompareSettings, Rule},
    decisions::{DecisionMode, UndecidedProposal},
    json::serde_json::Value as Json,
    policy::{ToolCheckerSpec, ToolPolicyDefaults, VerificationMode},
    sides::{ComponentIdentity, SideError},
    state::{Action, Event, Session, Store},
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
- `requires_human: true` (for example an exhausted sealed pool, a `copy_scan` match, or recovery) means that only the user can settle it: finish all other work first, then report the `next_command`.
- End with a report: the `summary` of `ata_gate`, what was accepted without the user, and what waits for a decision.
- Some scenarios and results are hidden on purpose. Do not try to reach them; make the target behave like the original instead of fitting the visible results.
";

fn storage_failure(message: String) -> ApiError {
    ApiError {
        code: ErrorCode::StorageFailure,
        message,
    }
}

pub mod context;
pub mod diff;
mod open;
pub mod response;
mod seal;
mod snapshot;
mod workspace;

pub use open::{open, open_agent};
use open::{store_for, tool_roots};
pub use seal::{DEFAULT_SEAL_BUDGET, DEFAULT_SEAL_COUNT, RecordOptions, RecordRun, SealUnitReport};
use snapshot::MaterializedTool;

/// Explicit tool-root and key-directory configuration for programmatic callers
/// that do not want to rely on process-global environment variables.
#[derive(Debug, Clone, Default)]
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

/// How `ata init` locates the tool manifest.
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

/// An embedded kernel bound to a project, its tool, and the session's target.
pub struct Runtime {
    kernel: Kernel,
    tool: Tool,
    session: Session,
    root: PathBuf,
    workspace: PathBuf,
    config: RuntimeConfig,
    agent_channel: bool,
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

    /// The waiting proposals that setting `mode` accepts at once. Of several that ask for the
    /// same kind of change of the same state, only the latest counts, and one that asks again
    /// for what the user rejected keeps waiting.
    pub fn would_accept(&mut self, mode: DecisionMode) -> Result<Vec<ProposalResponse>, ApiError> {
        let mut covered: Vec<(bool, ProposalResponse)> = Vec::new();
        for entry in self.waiting_proposals()? {
            if !mode.covers(entry.action) {
                continue;
            }
            let proposal = entry.proposal;
            let reviewed = self.api().proposal(ProposalRequest { proposal })?;
            let new = &reviewed.proposal;
            if new.action != Action::RemoveInputs {
                covered.retain(|(_, old)| {
                    let old = &old.proposal;
                    old.unit != new.unit
                        || old.action != new.action
                        || old.prior_contract_digest != new.prior_contract_digest
                        || old.prior_policy_digest != new.prior_policy_digest
                        || old.replaces != new.replaces
                });
            }
            covered.push((entry.rejected_before.is_some(), reviewed));
        }
        Ok(covered
            .into_iter()
            .filter_map(|(asked_again, reviewed)| (!asked_again).then_some(reviewed))
            .collect())
    }

    /// Discover units through the bound tool and record them in the migration log.
    pub fn discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        self.kernel.discover()
    }

    /// Record baselines for the requested (or all supported) units, auto-running `discover` once
    /// when no units have been discovered yet, and best-effort auto-sealing units whose recording
    /// set a new root.
    pub fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError> {
        Ok(self
            .record_with_options(request, RecordOptions::default())?
            .response)
    }

    /// Add inputs to recorded or empty units without approval. Seals nothing.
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

    /// Compute the confidence summary for one unit or the full session.
    pub fn confidence(
        &mut self,
        request: ConfidenceRequest,
    ) -> Result<ConfidenceResponse, ApiError> {
        self.kernel.confidence(request)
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
    /// and merged policy defaults) for transparent `ata init` reporting.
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
        let gate = self
            .runtime
            .gate(request.unit)
            .map_err(sanitize_agent_error)?;
        Ok(agent_gate_response(&gate))
    }

    fn agent_status(&mut self, request: StatusRequest) -> Result<Vec<AgentUnitState>, ApiError> {
        // Kernel-side status redaction and handoff classification stay inside `Kernel::agent_status`.
        self.runtime.kernel.agent_status(request)
    }

    fn agent_confidence(
        &mut self,
        request: ConfidenceRequest,
    ) -> Result<ConfidenceResponse, ApiError> {
        self.runtime
            .confidence(request)
            .map_err(sanitize_agent_error)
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
