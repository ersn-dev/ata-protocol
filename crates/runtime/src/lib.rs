//! Shared construction of the embedded kernel for local front ends.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use ata_compare::BuiltinComparator;
use ata_host::Tool;
use ata_kernel::{Kernel, sanitize_agent_error};
use ata_types::{
    api::{
        AgentKernelApi, ApiError, CompareResponse, DiscoverResponse, ErrorCode, ExecutionIsolation,
        FilesResponse, GateEnvironment, GateOptions, GateResponse, InitRequest, InitResponse,
        IsolationMethod, KernelApi, ProposalRequest, ProposalResponse, ProposeContractRequest,
        ProposePolicyRequest, ProposeResponse, RecordRequest, RecordResponse, ReproduceResponse,
        SnapshotResponse, StatusRequest, StatusResponse, UnitRequest, UserDecisionApi,
    },
    baseline::BaselineSet,
    confidence::{ConfidenceRequest, ConfidenceResponse},
    contract::{CompareSettings, Rule},
    json::serde_json::Value as Json,
    policy::{ToolCheckerSpec, ToolPolicyDefaults, VerificationMode},
    sides::{ComponentIdentity, TargetSide},
    state::{Event, Session, Store},
};

/// Environment variable overriding the local authority directory outside `.ata/`.
pub const AUTHORITY_ENV: &str = "ATA_AUTHORITY_DIR";

fn storage_failure(message: String) -> ApiError {
    ApiError {
        code: ErrorCode::StorageFailure,
        message,
    }
}

/// Options controlling baseline recording and automatic sealing on [`Runtime::record_with_options`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordOptions {
    /// Target number of fuzzed scenarios to auto-seal per newly recorded unit (`0` skips sealing).
    pub seal_count: usize,
    /// Per-unit time budget for automatic sealing.
    pub seal_budget: Duration,
}

impl Default for RecordOptions {
    fn default() -> Self {
        Self {
            seal_count: DEFAULT_SEAL_COUNT,
            seal_budget: DEFAULT_SEAL_BUDGET,
        }
    }
}

/// Outcome of [`Runtime::record_with_options`], combining optional auto-discovery,
/// baseline recording, and per-unit auto-sealing results.
#[derive(Debug)]
pub struct RecordRun {
    /// Number of units discovered if `record` auto-ran discovery on an empty session.
    pub auto_discovered: Option<usize>,
    /// Kernel record response.
    pub response: RecordResponse,
    /// Best-effort auto-sealing outcome for each newly recorded unit, in recording order.
    pub seals: Vec<(String, Result<SealUnitReport, ApiError>)>,
}

mod agent_api;
mod command_agent;
pub mod context;
mod copy_scan;
mod open;
pub mod response;
mod seal;
mod snapshot;
mod tool;
mod workspace;

pub use agent_api::AgentRuntime;
pub use command_agent::CommandAgent;
use open::{NoOriginalSide, kernel_for_tool, store_for};
pub use open::{open, open_agent};
pub use seal::{DEFAULT_SEAL_BUDGET, DEFAULT_SEAL_COUNT, SealUnitReport};
use snapshot::MaterializedTool;
use tool::{side_error, tool_session};
use workspace::{StagedWorkspace, path_present, portable_slash_path};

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
    /// Disable the original side so original drivers are never loaded or run (`--env separate`).
    pub separate: bool,
}

impl RuntimeConfig {
    /// Read tool-search configuration from `ATA_TOOL_PATH`, `XDG_CONFIG_HOME`, or `HOME`,
    /// using the default authority key directory.
    pub fn from_env() -> Self {
        let (tool_roots, allow_direct) = tool::tool_roots();
        Self {
            tool_roots,
            allow_direct,
            key_dir: None,
            authority_dir: None,
            separate: false,
        }
    }

    /// Use `authority` as the portable authority directory when set (`--authority`); `None`
    /// keeps the current setting.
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
    /// Load the tool, resolve its target, and initialize a session through the kernel.
    ///
    /// `options.target` names one of the targets the tool's manifest declares; `None` selects the
    /// only declared target.
    pub fn init(
        project: PathBuf,
        options: InitOptions,
        config: RuntimeConfig,
    ) -> Result<Runtime, ApiError> {
        open::init(project, options, config)
    }

    /// Replace the session's pinned tool snapshot from the current live manifest and bound files.
    ///
    /// Local user channel only; refuses sessions initialized with `--no-snapshot`.
    pub fn replace_snapshot(
        project: PathBuf,
        config: RuntimeConfig,
    ) -> Result<SnapshotResponse, ApiError> {
        snapshot::replace_snapshot(project, config)
    }

    fn restrict_to_agent(&mut self) {
        self.agent_channel = true;
        self.kernel.restrict_to_agent();
    }

    /// Access the kernel's user-channel migration and decision operations.
    pub fn api(&mut self) -> &mut dyn UserDecisionApi {
        &mut self.kernel
    }

    /// Discover units through the bound tool and record them in the migration log.
    pub fn discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        self.kernel.discover()
    }

    /// Record baselines for the requested (or all supported) units, auto-running `discover` once
    /// when no units have been discovered yet, and best-effort auto-sealing newly recorded units.
    pub fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError> {
        Ok(self
            .record_with_options(request, RecordOptions::default())?
            .response)
    }

    /// Record baselines with explicit auto-sealing options, returning discovery and sealing details.
    pub fn record_with_options(
        &mut self,
        request: RecordRequest,
        options: RecordOptions,
    ) -> Result<RecordRun, ApiError> {
        let auto_discovered = if !self.kernel.has_discovered_units()? {
            Some(self.kernel.discover()?.units.len())
        } else {
            None
        };
        let response = self.kernel.record(request)?;
        let mut seals = Vec::new();
        if options.seal_count > 0 && !response.recorded.is_empty() {
            // When bound to the agent channel, use a local non-agent kernel for automatic sealing
            // so direct agent-channel `seal`/`seal_info` calls stay blocked.
            let mut local_seal_kernel = self.agent_channel.then(|| {
                let store = store_for(self.root.clone(), &self.config);
                kernel_for_tool(store, &self.root, &self.workspace, &self.tool)
            });
            for entry in &response.recorded {
                let seal_kernel = local_seal_kernel.as_mut().unwrap_or(&mut self.kernel);
                let result = Self::seal_unit_with_kernel(
                    seal_kernel,
                    &self.tool,
                    &self.session,
                    &self.root,
                    &self.workspace,
                    &entry.unit,
                    options.seal_count,
                    None,
                    options.seal_budget,
                );
                seals.push((entry.unit.clone(), result));
            }
        }
        Ok(RecordRun {
            auto_discovered,
            response,
            seals,
        })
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
        let (digest, object) =
            match ata_host::copy_scan::build_fingerprints(&self.root, &original_files)
                .map_err(storage_failure)?
            {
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

    /// Run the verification gate with explicit environment isolation and verification mode
    /// (`default` or `strict`).
    pub fn gate_with_env_and_mode(
        &mut self,
        unit: String,
        env: GateEnvironment,
        mode: VerificationMode,
    ) -> Result<GateResponse, ApiError> {
        self.kernel.preflight_gate(&unit, self.agent_channel)?;
        let original_files = self.tool.original_file_paths();
        match env {
            GateEnvironment::Local => {
                let staged = StagedWorkspace::create(
                    &self.root,
                    &self.workspace,
                    &self.session.workspace,
                    &original_files,
                )?;
                let original_absent_checked = !original_files.is_empty()
                    && original_files
                        .iter()
                        .all(|(_, rel)| !path_present(&staged.root.join(rel)));
                let store = store_for(self.root.clone(), &self.config);
                let original_side = self.tool.original(tool_session(
                    &self.root,
                    &self.workspace,
                    self.tool.target_name(),
                ));
                let mut target_side = self.tool.target(tool_session(
                    &staged.root,
                    &staged.workspace,
                    self.tool.target_name(),
                ));
                let scan =
                    self.local_copy_scan(&unit, &original_files, &staged, &mut target_side)?;
                let mut staged_kernel = Kernel::new(
                    Box::new(original_side),
                    Box::new(target_side),
                    Box::new(BuiltinComparator),
                    Box::new(store),
                    Box::new(|| jiff::Timestamp::now().to_string()),
                );
                if self.agent_channel {
                    staged_kernel.restrict_to_agent();
                }
                staged_kernel.gate_with_options(
                    unit,
                    GateOptions {
                        env: GateEnvironment::Local,
                        mode,
                        isolation: ExecutionIsolation {
                            method: IsolationMethod::TempDir,
                            original_absent_checked,
                        },
                        original_present_paths: Vec::new(),
                        copy_scan: Some(scan),
                    },
                )
            }
            GateEnvironment::Separate => {
                let mut original_present_paths = Vec::new();
                for (_, rel) in &original_files {
                    if path_present(&self.root.join(rel)) {
                        original_present_paths.push(portable_slash_path(rel));
                    }
                }
                original_present_paths.sort();
                original_present_paths.dedup();
                let original_absent_checked =
                    !original_files.is_empty() && original_present_paths.is_empty();
                let mut target_side = self.tool.target(tool_session(
                    &self.root,
                    &self.workspace,
                    self.tool.target_name(),
                ));
                let scan = self.separate_copy_scan(&unit, &original_files, &mut target_side)?;
                let store = store_for(self.root.clone(), &self.config);
                let target_id = target_side.identity();
                let mut separate_kernel = Kernel::new(
                    Box::new(NoOriginalSide {
                        tool: target_id.tool,
                        version: target_id.version,
                    }),
                    Box::new(target_side),
                    Box::new(BuiltinComparator),
                    Box::new(store),
                    Box::new(|| jiff::Timestamp::now().to_string()),
                );
                if self.agent_channel {
                    separate_kernel.restrict_to_agent();
                }
                separate_kernel.gate_with_options(
                    unit,
                    GateOptions {
                        env: GateEnvironment::Separate,
                        mode,
                        isolation: ExecutionIsolation {
                            method: IsolationMethod::Separate,
                            original_absent_checked,
                        },
                        original_present_paths,
                        copy_scan: Some(scan),
                    },
                )
            }
        }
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

    /// Transfer ownership of the kernel as an agent-restricted non-deciding API handle.
    pub fn into_api(mut self) -> Box<dyn KernelApi> {
        self.restrict_to_agent();
        Box::new(GuardedKernel { runtime: self })
    }

    /// The persistent configuration used to construct this runtime.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The canonical project root used to bind the tool.
    pub fn root(&self) -> &Path {
        &self.root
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

/// An embedded runtime bound to the agent channel, exposing only redacted views and
/// non-deciding kernel operations.
/// Keeps a materialized tool snapshot alive while callers hold the boxed [`KernelApi`].
struct GuardedKernel {
    runtime: Runtime,
}

impl KernelApi for GuardedKernel {
    fn init(&mut self, request: InitRequest) -> Result<InitResponse, ApiError> {
        self.runtime.kernel.init(request)
    }

    fn discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        self.runtime.discover()
    }

    fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError> {
        self.runtime.record(request)
    }

    fn baseline(&mut self, request: UnitRequest) -> Result<BaselineSet, ApiError> {
        self.runtime.kernel.baseline(request)
    }

    fn files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError> {
        self.runtime.files(request)
    }

    fn compare(&mut self, request: UnitRequest) -> Result<CompareResponse, ApiError> {
        self.runtime.kernel.compare(request)
    }

    fn propose_contract(
        &mut self,
        request: ProposeContractRequest,
    ) -> Result<ProposeResponse, ApiError> {
        self.runtime.propose_contract(request)
    }

    fn propose_policy(
        &mut self,
        request: ProposePolicyRequest,
    ) -> Result<ProposeResponse, ApiError> {
        self.runtime.kernel.propose_policy(request)
    }

    fn proposal(&mut self, request: ProposalRequest) -> Result<ProposalResponse, ApiError> {
        self.runtime.kernel.proposal(request)
    }

    fn gate(&mut self, request: UnitRequest) -> Result<GateResponse, ApiError> {
        self.runtime.gate(request.unit)
    }

    fn status(&mut self, request: StatusRequest) -> Result<StatusResponse, ApiError> {
        self.runtime.kernel.status(request)
    }

    fn confidence(&mut self, request: ConfidenceRequest) -> Result<ConfidenceResponse, ApiError> {
        self.runtime.confidence(request)
    }
}
