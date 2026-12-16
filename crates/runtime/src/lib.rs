//! Shared construction of the embedded kernel for local front ends.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs, io,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ata_compare::BuiltinComparator;
use ata_host::{
    MANIFEST_FILE, Tool, ToolSession, copy_scan,
    fuzzer::{self, DEFAULT_FUZZER_NAME, DEFAULT_FUZZER_VERSION},
    host_identity_digest,
};
use ata_kernel::{Kernel, agent_gate_response, sanitize_agent_error};
use ata_store_fs::FsStore;
use ata_types::{
    api::{
        AgentGateResponse, AgentKernelApi, AgentPendingUnit, AgentProposalSummary,
        AgentRecordResponse, AgentSnapshot, AgentUnitState, ApiError, CompareResponse,
        CopyScanReport, CopyScanStatus, DiscoverResponse, ErrorCode, ExecutionIsolation,
        FilesResponse, GateEnvironment, GateOptions, GateResponse, InitRequest, InitResponse,
        IsolationMethod, KernelApi, ProposalRequest, ProposalResponse, ProposeContractRequest,
        ProposePolicyRequest, ProposeResponse, RecordRequest, RecordResponse, ReproduceResponse,
        SealRequest, SealResponse, SnapshotCommit, SnapshotRequest, SnapshotResponse,
        StatusRequest, StatusResponse, UnitRequest, UserDecisionApi,
    },
    baseline::BaselineSet,
    compare::CompareReport,
    confidence::{ConfidenceRequest, ConfidenceResponse},
    contract::{CompareSettings, Rule},
    json::{digest, parse_strict, serde_json::Value as Json},
    policy::{ToolCheckerSpec, ToolPolicyDefaults, VerificationMode},
    scenario::{ExecutionReply, PointObservation, ProducerIdentity, Scenario, is_name},
    sealed::{BaselineKind, SealedEntry},
    sides::{
        ComponentIdentity, DiscoveredUnit, OriginalSide, Recording, SideError, SideIdentity,
        TargetSide,
    },
    state::{Event, Session, Store, ToolSnapshot},
};

/// Environment variable overriding the local authority directory outside `.ata/`.
pub const AUTHORITY_ENV: &str = "ATA_AUTHORITY_DIR";

fn storage_failure(message: String) -> ApiError {
    ApiError {
        code: ErrorCode::StorageFailure,
        message,
    }
}

/// Default sealed pool target count per unit.
pub const DEFAULT_SEAL_COUNT: usize = 80;

/// Default record-time sealing budget per unit.
pub const DEFAULT_SEAL_BUDGET: Duration = Duration::from_secs(30);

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

/// Summary of sealing fuzzed scenarios for one unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealUnitReport {
    /// Kernel seal response.
    pub response: SealResponse,
    /// Candidates dropped in run 1 due to failures, crashes, timeouts, or incomplete observations.
    pub dropped_failures: u64,
    /// Candidates dropped in run 2 because the two runs disagreed (nondeterminism).
    pub dropped_nondeterministic: u64,
    /// Whether sealing stopped because the time budget was reached.
    pub budget_reached: bool,
}

mod agent;
pub mod context;
pub mod response;
mod snapshot;
mod workspace;

pub use agent::CommandAgent;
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
        }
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
        let (digest, object) = match copy_scan::build_fingerprints(&self.root, &original_files)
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

    /// Resolve effective copy-scan configuration: approved `policy:1` > tool defaults > built-in default.
    fn resolve_copy_scan_config(&mut self, unit: &str) -> Result<(bool, Vec<String>), ApiError> {
        let policy = self.kernel.active_policy(unit)?;
        if let Some(cs) = policy.copy_scan {
            return Ok((true, cs.ignore));
        }
        let tool_policy = match self.kernel.unit_source(unit)? {
            Some(source) => self.tool.policy_for(&source),
            None => self.tool.target_policy(),
        };
        if let Some(tp) = tool_policy {
            return Ok((tp.copy_scan_enabled(), tp.copy_scan_ignore().to_vec()));
        }
        Ok((true, Vec::new()))
    }

    /// Copy scan for `--env local`: fingerprints are computed from the original files on disk
    /// and the staged target workspace (after its `prepare` step) is scanned.
    fn local_copy_scan(
        &mut self,
        unit: &str,
        original_files: &[(String, PathBuf)],
        staged: &StagedWorkspace,
        target: &mut ata_host::ToolTarget,
    ) -> Result<CopyScanReport, ApiError> {
        let (enabled, ignore) = self.resolve_copy_scan_config(unit)?;
        if !enabled {
            return Ok(CopyScanReport {
                status: CopyScanStatus::NotRun,
                fingerprints_digest: None,
                reason: Some("copy scan disabled by tool defaults".into()),
                matches: Vec::new(),
                too_small_files: Vec::new(),
            });
        }
        let Some((index, _object)) =
            copy_scan::build_fingerprints(&self.root, original_files).map_err(storage_failure)?
        else {
            return Ok(copy_scan::not_applicable_no_originals());
        };
        // The digest is published only when a trusted `reproduce` event stored this index.
        let stored = self
            .kernel
            .latest_reproduce(unit)?
            .and_then(|event| event.fingerprints_digest)
            .is_some_and(|digest| digest == index.digest());
        let mut report = self.scan_with(unit, &index, &staged.workspace, &ignore, target)?;
        if !stored {
            report.fingerprints_digest = None;
        }
        Ok(report)
    }

    /// Copy scan for `--env separate`: the fingerprint index comes from the trusted `reproduce`
    /// event, so no original source file is needed on disk.
    fn separate_copy_scan(
        &mut self,
        unit: &str,
        original_files: &[(String, PathBuf)],
        target: &mut ata_host::ToolTarget,
    ) -> Result<CopyScanReport, ApiError> {
        let (enabled, ignore) = self.resolve_copy_scan_config(unit)?;
        if !enabled {
            return Ok(CopyScanReport {
                status: CopyScanStatus::NotRun,
                fingerprints_digest: None,
                reason: Some("copy scan disabled by tool defaults".into()),
                matches: Vec::new(),
                too_small_files: Vec::new(),
            });
        }
        if original_files.is_empty() {
            return Ok(copy_scan::not_applicable_no_originals());
        }
        let Some(digest) = self
            .kernel
            .latest_reproduce(unit)?
            .and_then(|event| event.fingerprints_digest)
        else {
            return Ok(CopyScanReport {
                status: CopyScanStatus::NotRun,
                fingerprints_digest: None,
                reason: Some("no trusted reproduce event carries copy-scan fingerprints".into()),
                matches: Vec::new(),
                too_small_files: Vec::new(),
            });
        };
        let text = store_for(self.root.clone(), &self.config)
            .lock()?
            .object(digest.clone())?
            .ok_or_else(|| ApiError {
                code: ErrorCode::InvalidStateFile,
                message: format!("copy-scan fingerprints {digest} are missing from .ata/objects"),
            })?;
        let index = copy_scan::FingerprintIndex::parse(&text).map_err(|message| ApiError {
            code: ErrorCode::InvalidStateFile,
            message: format!("copy-scan fingerprints {digest}: {message}"),
        })?;
        let workspace = self.workspace.clone();
        self.scan_with(unit, &index, &workspace, &ignore, target)
    }

    /// Run the target's `prepare` once so build outputs exist for scanning and the subsequent
    /// kernel gate reuses that prepared result. A failing `prepare` leaves the scan `not-run`;
    /// the gate itself reports the failure.
    fn scan_with(
        &mut self,
        unit: &str,
        index: &copy_scan::FingerprintIndex,
        workspace: &Path,
        ignore: &[String],
        target: &mut ata_host::ToolTarget,
    ) -> Result<CopyScanReport, ApiError> {
        let artifacts = match target.prepare_once_for_gate(unit.to_owned()) {
            Ok(paths) => paths,
            Err(err) => {
                return Ok(CopyScanReport {
                    status: CopyScanStatus::NotRun,
                    fingerprints_digest: Some(index.digest().to_owned()),
                    reason: Some(format!("target prepare failed: {}", err.message)),
                    matches: Vec::new(),
                    too_small_files: Vec::new(),
                });
            }
        };
        copy_scan::scan_target(workspace, &artifacts, index, ignore).map_err(storage_failure)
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

    /// Generate, double-run filter, and seal fuzzed scenarios for `unit` against its active `B0`.
    pub fn seal_unit(
        &mut self,
        unit: &str,
        count: usize,
        seed: Option<u64>,
        budget: Duration,
    ) -> Result<SealUnitReport, ApiError> {
        Self::seal_unit_with_kernel(
            &mut self.kernel,
            &self.tool,
            &self.session,
            &self.root,
            &self.workspace,
            unit,
            count,
            seed,
            budget,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn seal_unit_with_kernel(
        kernel: &mut Kernel,
        tool: &Tool,
        session: &Session,
        root: &Path,
        workspace: &Path,
        unit: &str,
        count: usize,
        seed: Option<u64>,
        budget: Duration,
    ) -> Result<SealUnitReport, ApiError> {
        let info = kernel.seal_info(UnitRequest {
            unit: unit.to_owned(),
        })?;
        let mut original = tool.original(tool_session(root, workspace, &session.target));
        let current_rev = original
            .revision(unit.to_owned(), info.source.clone())
            .map_err(|err| side_error(session.tool_reference(), None, err))?;
        if current_rev != info.revision {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!(
                    "original revision {current_rev} does not match active baseline revision {}",
                    info.revision
                ),
            });
        }
        if count == 0 || info.scenarios.is_empty() {
            let response = kernel.seal(SealRequest {
                unit: unit.to_owned(),
                entries: Vec::new(),
            })?;
            return Ok(SealUnitReport {
                response,
                dropped_failures: 0,
                dropped_nondeterministic: 0,
                budget_reached: false,
            });
        }
        let host_digest = host_identity_digest()
            .or_else(|_| {
                let current = env::current_exe().map_err(|err| err.to_string())?;
                let file = fs::File::open(&current).map_err(|err| err.to_string())?;
                ata_types::json::reader_digest(file).map_err(|err| err.to_string())
            })
            .map_err(|msg| ApiError {
                code: ErrorCode::StorageFailure,
                message: format!("cannot compute host fuzzer identity: {msg}"),
            })?;
        let producer = ProducerIdentity {
            name: DEFAULT_FUZZER_NAME.to_owned(),
            version: DEFAULT_FUZZER_VERSION.to_owned(),
            digest: host_digest,
        };
        let base_seed = seed.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(1, |d| d.as_nanos() as u64)
        });
        let started = Instant::now();
        let mut exclude_ids: BTreeSet<String> = info.known_ids;
        let mut collected: Vec<SealedEntry> = Vec::new();
        let mut dropped_failures = 0u64;
        let mut dropped_nondeterministic = 0u64;
        let mut budget_reached = false;
        let mut round = 0u64;
        const BATCH_SIZE: usize = 20;
        const MAX_ROUNDS: u64 = 16;

        while collected.len() < count && round < MAX_ROUNDS {
            if started.elapsed() >= budget {
                budget_reached = true;
                break;
            }
            let remaining_needed = count - collected.len();
            let batch_target = remaining_needed.min(BATCH_SIZE);
            let round_seed = base_seed.wrapping_add(round.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            round += 1;

            let candidates = fuzzer::generate(
                &info.scenarios,
                batch_target,
                round_seed,
                producer.clone(),
                &exclude_ids,
            );
            if candidates.is_empty() {
                break;
            }
            for candidate in &candidates {
                exclude_ids.insert(candidate.scenario_id.clone());
            }

            // Run 1: drop candidates that fail, crash, time out, or lack complete observations.
            let (rev1, reply1) = match original.run_scenarios(
                unit.to_owned(),
                info.source.clone(),
                candidates.clone(),
            ) {
                Ok(res) => res,
                Err(_) => {
                    dropped_failures += candidates.len() as u64;
                    continue;
                }
            };
            if rev1 != info.revision {
                return Err(ApiError {
                    code: ErrorCode::InvalidRequest,
                    message: "original revision changed while sealing".into(),
                });
            }
            let (survivors, run1_obs, run1_dropped) =
                extract_complete_observations(&candidates, reply1);
            dropped_failures += run1_dropped;
            if survivors.is_empty() {
                continue;
            }
            if started.elapsed() >= budget {
                budget_reached = true;
                break;
            }

            // Run 2: only run survivors; keep candidates whose two runs agree canonically.
            let (rev2, reply2) = match original.run_scenarios(
                unit.to_owned(),
                info.source.clone(),
                survivors.clone(),
            ) {
                Ok(res) => res,
                Err(_) => {
                    dropped_failures += survivors.len() as u64;
                    continue;
                }
            };
            if rev2 != info.revision {
                return Err(ApiError {
                    code: ErrorCode::InvalidRequest,
                    message: "original revision changed while sealing".into(),
                });
            }
            let (survivors2, run2_obs, run2_dropped) =
                extract_complete_observations(&survivors, reply2);
            dropped_failures += run2_dropped;

            for scenario in survivors2 {
                if collected.len() >= count {
                    break;
                }
                let Some(obs1) = run1_obs.get(&scenario.scenario_id) else {
                    continue;
                };
                let Some(obs2) = run2_obs.get(&scenario.scenario_id) else {
                    continue;
                };
                if observations_equal(obs1, obs2) {
                    collected.push(SealedEntry {
                        scenario,
                        baseline_kind: BaselineKind::Reproduced,
                        observations: obs1.clone(),
                    });
                } else {
                    dropped_nondeterministic += 1;
                }
            }
        }

        let response = kernel.seal(SealRequest {
            unit: unit.to_owned(),
            entries: collected,
        })?;
        Ok(SealUnitReport {
            response,
            dropped_failures,
            dropped_nondeterministic,
            budget_reached,
        })
    }
}

fn extract_complete_observations(
    scenarios: &[Scenario],
    reply: ata_types::scenario::ExecutionReply,
) -> (Vec<Scenario>, BTreeMap<String, Vec<PointObservation>>, u64) {
    let failed_ids: BTreeSet<String> = reply.failures.into_iter().map(|f| f.scenario_id).collect();
    let mut by_key: BTreeMap<(String, String), PointObservation> = BTreeMap::new();
    let mut duplicate_ids: BTreeSet<String> = BTreeSet::new();
    for mut record in reply.observations {
        if record.restore_received().is_err() {
            duplicate_ids.insert(record.scenario_id);
            continue;
        }
        let scenario_id = record.scenario_id.clone();
        let key = (scenario_id.clone(), record.point.clone());
        if by_key.insert(key, record).is_some() {
            duplicate_ids.insert(scenario_id);
        }
    }
    let mut survivors = Vec::new();
    let mut grouped: BTreeMap<String, Vec<PointObservation>> = BTreeMap::new();
    let mut dropped = 0u64;
    for scenario in scenarios {
        if failed_ids.contains(&scenario.scenario_id)
            || duplicate_ids.contains(&scenario.scenario_id)
        {
            dropped += 1;
            continue;
        }
        let mut obs = Vec::new();
        let mut ok = true;
        for decl in scenario.points() {
            let Some(record) = by_key.remove(&(scenario.scenario_id.clone(), decl.name.clone()))
            else {
                ok = false;
                break;
            };
            if !record.observation.has_exactly(&decl.components) {
                ok = false;
                break;
            }
            obs.push(record);
        }
        if ok {
            grouped.insert(scenario.scenario_id.clone(), obs);
            survivors.push(scenario.clone());
        } else {
            dropped += 1;
        }
    }
    (survivors, grouped, dropped)
}

fn observations_equal(a: &[PointObservation], b: &[PointObservation]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.embedded_json() == y.embedded_json())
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
        let response = self.runtime.record(request).map_err(sanitize_agent_error)?;
        Ok(AgentRecordResponse {
            recorded: response
                .recorded
                .into_iter()
                .map(|entry| entry.unit)
                .collect(),
            pending: response
                .pending
                .into_iter()
                .map(|entry| AgentPendingUnit {
                    unit: entry.unit,
                    proposal: entry.proposal,
                })
                .collect(),
        })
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
        let proposal = self
            .runtime
            .propose_contract(request)
            .map_err(sanitize_agent_error)?
            .proposal;
        Ok(AgentProposalSummary {
            id: proposal.id,
            action: proposal.action,
        })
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

/// Open the project's saved session bound strictly to the agent channel.
pub fn open_agent(project: PathBuf) -> Result<AgentRuntime, ApiError> {
    open_agent_with_config(project, RuntimeConfig::from_env())
}

/// Open the project's saved session bound strictly to the agent channel, using an explicit
/// local authority directory if provided (or `ATA_AUTHORITY_DIR` when set).
pub fn open_agent_with_authority(
    project: PathBuf,
    authority: Option<PathBuf>,
) -> Result<AgentRuntime, ApiError> {
    let mut config = RuntimeConfig::from_env();
    if let Some(dir) = authority {
        config.authority_dir = Some(dir);
    }
    open_agent_with_config(project, config)
}

/// Open the project's saved session bound strictly to the agent channel using explicit configuration.
pub fn open_agent_with_config(
    project: PathBuf,
    config: RuntimeConfig,
) -> Result<AgentRuntime, ApiError> {
    let mut runtime = open_with_config(project, config).map_err(sanitize_agent_error)?;
    runtime.restrict_to_agent();
    Ok(AgentRuntime { runtime })
}

/// Load the tool, resolve its target, and initialize a session through the kernel.
///
/// `options.target` names one of the targets the tool's manifest declares; `None` selects the
/// only declared target.
pub fn init(project: PathBuf, options: InitOptions) -> Result<Runtime, ApiError> {
    init_with_config(project, options, RuntimeConfig::from_env())
}

/// Load the tool, resolve its target, and initialize a session through the kernel using explicit
/// configuration.
pub fn init_with_config(
    project: PathBuf,
    options: InitOptions,
    config: RuntimeConfig,
) -> Result<Runtime, ApiError> {
    if let Some(name) = options
        .target
        .iter()
        .chain(&options.source)
        .find(|name| !is_name(name))
    {
        return Err(ApiError {
            code: ErrorCode::InvalidRequest,
            message: format!("invalid source or target name {name:?}"),
        });
    }
    let root = project_root(project)?;
    let store = store_for(root.clone(), &config);
    if store.peek_session()?.is_some() {
        return Err(ApiError {
            code: ErrorCode::AlreadyInitialized,
            message: "session already exists".into(),
        });
    }
    let resolved = workspace::resolve(&root, &options.workspace, ErrorCode::InvalidRequest)?;
    let (tool_name, manifest_rel, tool_handle) = match options.tool {
        ToolSource::Installed(name) => {
            if !is_name(&name) {
                return Err(ApiError {
                    code: ErrorCode::InvalidRequest,
                    message: format!("invalid tool name {name:?}"),
                });
            }
            let handle = load(
                &name,
                options.target.as_deref(),
                &config.tool_roots,
                config.allow_direct,
            )?;
            (Some(name), None, handle)
        }
        ToolSource::Manifest(path) => {
            let (abs, rel) = resolve_manifest_path(&root, &path)?;
            let handle = Tool::load_manifest(abs, options.target.as_deref())
                .map_err(|err| side_error(&rel, options.target.as_deref(), err))?;
            (None, Some(rel), handle)
        }
    };
    let target = tool_handle.target_name().to_owned();
    if let Some(source) = &options.source {
        if !tool_handle.has_source(source) {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!(
                    "source {source:?} is not declared by tool {:?}",
                    tool_handle.name()
                ),
            });
        }
        if !tool_handle.accepts_source(source) {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!("target {target:?} does not accept source {source:?}"),
            });
        }
    }
    let initial_snapshot = if options.snapshot {
        let (snap, objects) = tool_handle.capture_snapshot().map_err(|err| {
            side_error(
                tool_name
                    .as_deref()
                    .or(manifest_rel.as_deref())
                    .unwrap_or(""),
                Some(&target),
                err,
            )
        })?;
        let snapshot_digest = digest(snap.to_canonical());
        Some(SnapshotCommit {
            snapshot_digest,
            objects,
        })
    } else {
        None
    };
    let mut kernel = kernel_for_tool(store, &root, &resolved, &tool_handle);
    let session = kernel
        .init(InitRequest {
            tool: tool_name,
            manifest: manifest_rel,
            source: options.source,
            target,
            workspace: options.workspace,
            snapshot: options.snapshot,
            initial_snapshot,
        })?
        .session;
    let (kernel, tool, materialized) = if session.is_snapshotted() {
        drop(kernel);
        let store = store_for(root.clone(), &config);
        let (tool, materialized) = load_snapshotted_tool(&store, &session)?;
        let kernel = kernel_for_tool(store, &root, &resolved, &tool);
        (kernel, tool, Some(materialized))
    } else {
        (kernel, tool_handle, None)
    };
    Ok(Runtime {
        kernel,
        tool,
        session,
        root,
        workspace: resolved,
        config,
        agent_channel: false,
        _materialized: materialized,
    })
}

/// Replace the session's pinned tool snapshot from the current live manifest and bound files.
///
/// Local user channel only; refuses sessions initialized with `--no-snapshot`.
pub fn replace_snapshot(project: PathBuf) -> Result<SnapshotResponse, ApiError> {
    replace_snapshot_with_config(project, RuntimeConfig::from_env())
}

/// Replace the session's pinned tool snapshot from the current live manifest and bound files
/// using explicit configuration.
///
/// Local user channel only; refuses sessions initialized with `--no-snapshot`.
pub fn replace_snapshot_with_config(
    project: PathBuf,
    config: RuntimeConfig,
) -> Result<SnapshotResponse, ApiError> {
    let root = project_root(project.clone())?;
    let store = store_for(root.clone(), &config);
    let session = store.peek_session()?.ok_or_else(|| ApiError {
        code: ErrorCode::NoSession,
        message: "initialize a session first".into(),
    })?;
    if !session.is_snapshotted() {
        return Err(ApiError {
            code: ErrorCode::InvalidRequest,
            message:
                "session was initialized with --no-snapshot; snapshot replacement is not applicable"
                    .into(),
        });
    }
    let live_tool = load_live_tool(&root, &session, &config)?;
    if let Some(source) = &session.source {
        if !live_tool.has_source(source) {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!(
                    "pinned source {source:?} is no longer declared by tool {:?}",
                    live_tool.name()
                ),
            });
        }
        if !live_tool.accepts_source(source) {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!(
                    "target {:?} no longer accepts pinned source {source:?}",
                    session.target
                ),
            });
        }
    }
    let (snap, objects) = live_tool
        .capture_snapshot()
        .map_err(|err| side_error(session.tool_reference(), Some(&session.target), err))?;
    let snapshot_digest = digest(snap.to_canonical());
    let mut runtime = open_with_config(project, config)?;
    runtime.api().replace_snapshot(SnapshotRequest {
        commit: SnapshotCommit {
            snapshot_digest,
            objects,
        },
    })
}

/// Open the project's saved session and bind its tool and target.
pub fn open(project: PathBuf) -> Result<Runtime, ApiError> {
    open_with_config(project, RuntimeConfig::from_env())
}

/// Load the tool, resolve its target, and initialize a session through the kernel with an
/// optional authority directory override.
pub fn init_with_authority(
    project: PathBuf,
    options: InitOptions,
    authority: Option<PathBuf>,
) -> Result<Runtime, ApiError> {
    let mut config = RuntimeConfig::from_env();
    if let Some(dir) = authority {
        config.authority_dir = Some(dir);
    }
    init_with_config(project, options, config)
}

/// Open the project's saved session and bind its tool and target, with an optional authority
/// directory override.
pub fn open_with_authority(
    project: PathBuf,
    authority: Option<PathBuf>,
) -> Result<Runtime, ApiError> {
    let mut config = RuntimeConfig::from_env();
    if let Some(dir) = authority {
        config.authority_dir = Some(dir);
    }
    open_with_config(project, config)
}

/// Open the project's saved session and bind its tool and target using explicit configuration.
pub fn open_with_config(project: PathBuf, config: RuntimeConfig) -> Result<Runtime, ApiError> {
    open_inner(project, config, false)
}

/// Open the project's saved session with the original side disabled (`--env separate`),
/// using an optional authority directory override.
pub fn open_separate_with_authority(
    project: PathBuf,
    authority: Option<PathBuf>,
) -> Result<Runtime, ApiError> {
    let mut config = RuntimeConfig::from_env();
    if let Some(dir) = authority {
        config.authority_dir = Some(dir);
    }
    open_separate_with_config(project, config)
}

/// Open the project's saved session with the original side disabled (`--env separate`)
/// using explicit configuration.
pub fn open_separate_with_config(
    project: PathBuf,
    config: RuntimeConfig,
) -> Result<Runtime, ApiError> {
    open_inner(project, config, true)
}

fn open_inner(
    project: PathBuf,
    config: RuntimeConfig,
    separate: bool,
) -> Result<Runtime, ApiError> {
    let root = project_root(project)?;
    let store = store_for(root.clone(), &config);
    let session = store.peek_session()?.ok_or_else(|| ApiError {
        code: ErrorCode::NoSession,
        message: "initialize a session first".into(),
    })?;
    let workspace = workspace::resolve(&root, &session.workspace, ErrorCode::InvalidStateFile)?;
    let (tool, materialized) = if session.is_snapshotted() {
        let (tool, materialized) = load_snapshotted_tool(&store, &session)?;
        (tool, Some(materialized))
    } else {
        (load_live_tool(&root, &session, &config)?, None)
    };
    let kernel = if separate {
        kernel_for_separate_tool(store, &root, &workspace, &tool)
    } else {
        kernel_for_tool(store, &root, &workspace, &tool)
    };
    Ok(Runtime {
        kernel,
        tool,
        session,
        root,
        workspace,
        config,
        agent_channel: false,
        _materialized: materialized,
    })
}

fn store_for(root: PathBuf, config: &RuntimeConfig) -> FsStore {
    let authority_dir = config.authority_dir.clone().or_else(|| {
        env::var_os(AUTHORITY_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });
    if let Some(dir) = authority_dir {
        return FsStore::with_authority_dir(root, dir);
    }
    match &config.key_dir {
        Some(dir) => FsStore::with_key_dir(root, dir.clone()),
        None => FsStore::new(root),
    }
}

fn load_snapshotted_tool(
    store: &FsStore,
    session: &Session,
) -> Result<(Tool, MaterializedTool), ApiError> {
    let (materialized, manifest_path) = materialize_active_snapshot(store)?;
    let tool = match &session.tool {
        Some(name) => Tool::load(manifest_path, name.clone(), Some(&session.target)),
        None => Tool::load_manifest(manifest_path, Some(&session.target)),
    }
    .map_err(|err| side_error(session.tool_reference(), Some(&session.target), err))?;
    Ok((tool, materialized))
}

fn load_live_tool(
    root: &Path,
    session: &Session,
    config: &RuntimeConfig,
) -> Result<Tool, ApiError> {
    match (&session.tool, &session.manifest) {
        (Some(name), None) => load(
            name,
            Some(&session.target),
            &config.tool_roots,
            config.allow_direct,
        ),
        (None, Some(rel)) => {
            let path = root.join(rel);
            Tool::load_manifest(path, Some(&session.target))
                .map_err(|err| side_error(rel, Some(&session.target), err))
        }
        _ => Err(ApiError {
            code: ErrorCode::InvalidStateFile,
            message: "session must specify exactly one of tool or manifest".into(),
        }),
    }
}

fn materialize_active_snapshot(store: &FsStore) -> Result<(MaterializedTool, PathBuf), ApiError> {
    let mut tx = store.lock()?;
    let history = tx.history()?;
    let snapshot_digest = history
        .events
        .iter()
        .rev()
        .find_map(|line| match &line.event {
            Event::Snapshot(ev) if history.trusts(line.seq) => Some(ev.snapshot_digest.clone()),
            _ => None,
        })
        .or_else(|| {
            history
                .events
                .iter()
                .rev()
                .find_map(|line| match &line.event {
                    Event::Snapshot(ev) => Some(ev.snapshot_digest.clone()),
                    _ => None,
                })
        })
        .ok_or_else(|| ApiError {
            code: ErrorCode::InvalidStateFile,
            message: "snapshotted session has no snapshot event in history".into(),
        })?;
    let descriptor_text = tx
        .object(snapshot_digest.clone())?
        .ok_or_else(|| ApiError {
            code: ErrorCode::InvalidStateFile,
            message: format!("tool snapshot descriptor {snapshot_digest} is missing"),
        })?;
    let descriptor: ToolSnapshot = descriptor_text.parse()?;
    let materialized = MaterializedTool::materialize(tx.as_ref(), &descriptor)?;
    let manifest_path = materialized.manifest_path();
    Ok((materialized, manifest_path))
}

fn resolve_manifest_path(root: &Path, input: &Path) -> Result<(PathBuf, String), ApiError> {
    let joined = if input.is_absolute() {
        input.to_path_buf()
    } else {
        root.join(input)
    };
    let canonical = fs::canonicalize(&joined).map_err(|err| ApiError {
        code: ErrorCode::InvalidRequest,
        message: format!("{}: {err}", joined.display()),
    })?;
    let relative = canonical.strip_prefix(root).map_err(|_| ApiError {
        code: ErrorCode::InvalidRequest,
        message: format!(
            "manifest path {} must be inside the project root {}",
            input.display(),
            root.display()
        ),
    })?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            std::path::Component::Normal(part) => {
                let s = part.to_str().ok_or_else(|| ApiError {
                    code: ErrorCode::InvalidRequest,
                    message: "manifest path must be valid UTF-8".into(),
                })?;
                if s.contains(['\\', ':', '\0']) {
                    return Err(ApiError {
                        code: ErrorCode::InvalidRequest,
                        message: format!("invalid manifest path segment {s:?}"),
                    });
                }
                parts.push(s);
            }
            _ => {
                return Err(ApiError {
                    code: ErrorCode::InvalidRequest,
                    message: "manifest path must be a project-relative file path".into(),
                });
            }
        }
    }
    if parts.is_empty() || !canonical.is_file() {
        return Err(ApiError {
            code: ErrorCode::InvalidRequest,
            message: format!("manifest path {} must name a regular file", input.display()),
        });
    }
    let rel = parts.join("/");
    Ok((canonical, rel))
}

fn kernel_for_tool(store: FsStore, root: &Path, workspace: &Path, tool: &Tool) -> Kernel {
    let session = || tool_session(root, workspace, tool.target_name());
    let original_side = tool.original(session());
    let target_side = tool.target(session());
    Kernel::new(
        Box::new(original_side),
        Box::new(target_side),
        Box::new(BuiltinComparator),
        Box::new(store),
        Box::new(|| jiff::Timestamp::now().to_string()),
    )
}

fn kernel_for_separate_tool(store: FsStore, root: &Path, workspace: &Path, tool: &Tool) -> Kernel {
    let target_side = tool.target(tool_session(root, workspace, tool.target_name()));
    let target_id = target_side.identity();
    let original_side = NoOriginalSide {
        tool: target_id.tool,
        version: target_id.version,
    };
    Kernel::new(
        Box::new(original_side),
        Box::new(target_side),
        Box::new(BuiltinComparator),
        Box::new(store),
        Box::new(|| jiff::Timestamp::now().to_string()),
    )
}

/// Disabled original side used in `--env separate` so original drivers are never loaded or run.
struct NoOriginalSide {
    tool: String,
    version: String,
}

impl OriginalSide for NoOriginalSide {
    fn identity_for(&self, source: &str) -> SideIdentity {
        SideIdentity {
            tool: self.tool.clone(),
            version: self.version.clone(),
            name: source.to_owned(),
            observations: Vec::new(),
        }
    }

    fn discover(&mut self) -> Result<Vec<DiscoveredUnit>, SideError> {
        Err(SideError {
            message: "original side is disabled in separate gate environment".into(),
        })
    }

    fn revision(&mut self, _unit: String, _source: String) -> Result<String, SideError> {
        Err(SideError {
            message: "original side is disabled in separate gate environment".into(),
        })
    }

    fn record(&mut self, _units: Vec<DiscoveredUnit>) -> Result<Vec<Recording>, SideError> {
        Err(SideError {
            message: "original side is disabled in separate gate environment".into(),
        })
    }

    fn run_scenarios(
        &mut self,
        _unit: String,
        _source: String,
        _scenarios: Vec<Scenario>,
    ) -> Result<(String, ExecutionReply), SideError> {
        Err(SideError {
            message: "original side is disabled in separate gate environment".into(),
        })
    }
}

/// A private temporary directory holding only the staged target workspace, cleaned up on drop.
struct StagedWorkspace {
    root: PathBuf,
    workspace: PathBuf,
}

impl StagedWorkspace {
    fn create(
        project_root: &Path,
        project_workspace: &Path,
        workspace_rel: &str,
        original_files: &[(String, PathBuf)],
    ) -> Result<Self, ApiError> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let raw_root = loop {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = env::temp_dir().join(format!("ata-stage-{pid}-{nanos:x}-{seq}"));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(ApiError {
                        code: ErrorCode::StorageFailure,
                        message: format!("{}: {err}", candidate.display()),
                    });
                }
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(err) = fs::set_permissions(&raw_root, fs::Permissions::from_mode(0o700)) {
                let _ = fs::remove_dir_all(&raw_root);
                return Err(ApiError {
                    code: ErrorCode::StorageFailure,
                    message: format!("{}: {err}", raw_root.display()),
                });
            }
        }
        let root = fs::canonicalize(&raw_root).unwrap_or(raw_root);
        let workspace = if workspace_rel == "." {
            root.clone()
        } else {
            root.join(workspace_rel)
        };
        let guard = Self {
            root: root.clone(),
            workspace: workspace.clone(),
        };

        if project_workspace.exists() {
            copy_workspace_tree(project_root, project_workspace, &workspace, original_files)?;
        }
        Ok(guard)
    }
}

impl Drop for StagedWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn copy_workspace_tree(
    project_root: &Path,
    src_dir: &Path,
    dst_dir: &Path,
    original_files: &[(String, PathBuf)],
) -> Result<(), ApiError> {
    fs::create_dir_all(dst_dir).map_err(|err| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", dst_dir.display()),
    })?;
    let entries = fs::read_dir(src_dir).map_err(|err| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", src_dir.display()),
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| ApiError {
            code: ErrorCode::StorageFailure,
            message: format!("{}: {err}", src_dir.display()),
        })?;
        let name = entry.file_name();
        if name == ".git" || name == ".ata" {
            continue;
        }
        let src_path = entry.path();
        if let Ok(rel_from_root) = src_path.strip_prefix(project_root)
            && original_files
                .iter()
                .any(|(_, orig)| rel_from_root == orig || rel_from_root.starts_with(orig))
        {
            continue;
        }
        let dst_path = dst_dir.join(&name);
        let meta = fs::symlink_metadata(&src_path).map_err(|err| ApiError {
            code: ErrorCode::StorageFailure,
            message: format!("{}: {err}", src_path.display()),
        })?;
        let file_type = meta.file_type();
        if file_type.is_dir() {
            copy_workspace_tree(project_root, &src_path, &dst_path, original_files)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|err| ApiError {
                code: ErrorCode::StorageFailure,
                message: format!("{} -> {}: {err}", src_path.display(), dst_path.display()),
            })?;
        } else if file_type.is_symlink() {
            // Only copy symlinked files if the resolved target is a regular file inside the
            // workspace and not one of the declared original files.
            if let Ok(resolved) = fs::canonicalize(&src_path)
                && resolved.starts_with(src_dir)
                && resolved.is_file()
            {
                let is_orig = resolved.strip_prefix(project_root).is_ok_and(|rel| {
                    original_files
                        .iter()
                        .any(|(_, orig)| rel == orig || rel.starts_with(orig))
                });
                if !is_orig {
                    fs::copy(&resolved, &dst_path).map_err(|err| ApiError {
                        code: ErrorCode::StorageFailure,
                        message: format!("{} -> {}: {err}", resolved.display(), dst_path.display()),
                    })?;
                }
            }
        }
    }
    Ok(())
}

fn path_present(path: &Path) -> bool {
    path.exists() || fs::symlink_metadata(path).is_ok()
}

fn portable_slash_path(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn project_root(project: PathBuf) -> Result<PathBuf, ApiError> {
    fs::canonicalize(&project).map_err(|err| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", project.display()),
    })
}

fn tool_session(root: &Path, workspace: &Path, target: &str) -> ToolSession {
    ToolSession {
        root: root.to_owned(),
        workspace: workspace.to_owned(),
        target: target.to_owned(),
    }
}

fn tool_roots() -> (Vec<PathBuf>, bool) {
    if let Some(paths) = env::var_os("ATA_TOOL_PATH") {
        let roots = env::split_paths(&paths)
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
        return (roots, true);
    }
    let xdg = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let config = xdg.or_else(|| {
        env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map(|home| home.join(".config"))
    });
    (
        config
            .into_iter()
            .map(|path| path.join("ata/tools"))
            .collect(),
        false,
    )
}

fn find_manifest(
    name: &str,
    roots: &[PathBuf],
    allow_direct: bool,
) -> Result<Option<PathBuf>, SideError> {
    for root in roots {
        let named = root.join(name);
        for (directory, direct) in
            std::iter::once((&named, false)).chain(allow_direct.then_some((root, true)))
        {
            // Named subdirectories win over direct entries within a root.
            let path = directory.join(MANIFEST_FILE);
            match fs::symlink_metadata(&path) {
                Ok(_) => {
                    if !direct || matches_name(&path, &read_manifest(&path)?, name)? {
                        return Ok(Some(path));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                Err(err) => return Err(manifest_error(&path, err)),
            }
        }
    }
    Ok(None)
}

fn read_manifest(path: &Path) -> Result<String, SideError> {
    fs::read_to_string(path).map_err(|err| manifest_error(path, err))
}

fn matches_name(path: &Path, text: &str, name: &str) -> Result<bool, SideError> {
    let json = parse_strict(text).map_err(|err| manifest_error(path, err))?;
    let actual = json["name"]
        .as_str()
        .ok_or_else(|| manifest_error(path, "missing or invalid manifest name"))?;
    Ok(actual == name)
}

fn manifest_error(path: &Path, err: impl std::fmt::Display) -> SideError {
    SideError {
        message: format!("{}: {err}", path.display()),
    }
}

fn load(
    name: &str,
    target: Option<&str>,
    roots: &[PathBuf],
    allow_direct: bool,
) -> Result<Tool, ApiError> {
    let path = find_manifest(name, roots, allow_direct)
        .map_err(|err| side_error(name, target, err))?
        .ok_or_else(|| {
            side_error(
                name,
                target,
                SideError {
                    message: format!("tool {name:?} is not installed"),
                },
            )
        })?;
    Tool::load(path, name.to_owned(), target).map_err(|err| side_error(name, target, err))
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
