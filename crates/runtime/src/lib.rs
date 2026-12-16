//! Shared construction of the embedded kernel for local front ends.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use ata_compare::BuiltinComparator;
use ata_host::{MANIFEST_FILE, Tool, ToolSession};
use ata_kernel::{Kernel, sanitize_agent_error};
use ata_store_fs::FsStore;
use ata_types::{
    api::{
        AgentGateResponse, AgentKernelApi, AgentProposalSummary, AgentRecordResponse,
        AgentSnapshot, AgentUnitState, ApiError, CompareResponse, DiscoverResponse, ErrorCode,
        FilesResponse, GateResponse, InitRequest, InitResponse, KernelApi, ProposalRequest,
        ProposalResponse, ProposeContractRequest, ProposePolicyRequest, ProposeResponse,
        RecordRequest, RecordResponse, SnapshotCommit, SnapshotRequest, SnapshotResponse,
        StatusRequest, StatusResponse, UnitRequest, UserDecisionApi,
    },
    baseline::BaselineSet,
    compare::CompareReport,
    contract::CompareSettings,
    json::{digest, parse_strict, serde_json::Value as Json},
    scenario::is_name,
    sides::{ComponentIdentity, SideError},
    state::{Event, Session, Store, ToolSnapshot},
};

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
    pub key_dir: Option<PathBuf>,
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

/// An embedded kernel bound to a project, its tool, and the session's target.
pub struct Runtime {
    kernel: Kernel,
    tool: Tool,
    session: Session,
    root: PathBuf,
    workspace: PathBuf,
    /// Keeps a materialized tool snapshot directory alive for the lifetime of this runtime.
    _materialized: Option<MaterializedTool>,
}

impl Runtime {
    /// Access the kernel's user-channel migration and decision operations.
    pub fn api(&mut self) -> &mut dyn UserDecisionApi {
        &mut self.kernel
    }

    /// Declared checker component identities available on the bound target.
    pub fn checkers(&self) -> Result<Vec<ComponentIdentity>, ApiError> {
        self.kernel.checkers()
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
        self.kernel.restrict_to_agent();
        Box::new(GuardedKernel {
            kernel: self.kernel,
            _materialized: self._materialized,
        })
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
}

/// An embedded runtime bound to the agent channel, exposing only redacted views and
/// non-deciding kernel operations.
/// Keeps a materialized tool snapshot alive while callers hold the boxed [`KernelApi`].
struct GuardedKernel {
    kernel: Kernel,
    _materialized: Option<MaterializedTool>,
}

impl KernelApi for GuardedKernel {
    fn init(&mut self, request: InitRequest) -> Result<InitResponse, ApiError> {
        self.kernel.init(request)
    }

    fn discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        self.kernel.discover()
    }

    fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError> {
        self.kernel.record(request)
    }

    fn baseline(&mut self, request: UnitRequest) -> Result<BaselineSet, ApiError> {
        self.kernel.baseline(request)
    }

    fn files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError> {
        self.kernel.files(request)
    }

    fn compare(&mut self, request: UnitRequest) -> Result<CompareResponse, ApiError> {
        self.kernel.compare(request)
    }

    fn propose_contract(
        &mut self,
        request: ProposeContractRequest,
    ) -> Result<ProposeResponse, ApiError> {
        self.kernel.propose_contract(request)
    }

    fn propose_policy(
        &mut self,
        request: ProposePolicyRequest,
    ) -> Result<ProposeResponse, ApiError> {
        self.kernel.propose_policy(request)
    }

    fn proposal(&mut self, request: ProposalRequest) -> Result<ProposalResponse, ApiError> {
        self.kernel.proposal(request)
    }

    fn gate(&mut self, request: UnitRequest) -> Result<GateResponse, ApiError> {
        self.kernel.gate(request)
    }

    fn status(&mut self, request: StatusRequest) -> Result<StatusResponse, ApiError> {
        self.kernel.status(request)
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
        self.runtime.kernel.agent_discover()
    }

    fn agent_record(&mut self, request: RecordRequest) -> Result<AgentRecordResponse, ApiError> {
        self.runtime.kernel.agent_record(request)
    }

    fn agent_files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError> {
        self.runtime.kernel.agent_files(request)
    }

    fn agent_compare(&mut self, request: UnitRequest) -> Result<CompareReport, ApiError> {
        self.runtime.kernel.agent_compare(request)
    }

    fn agent_snapshot(&mut self, request: UnitRequest) -> Result<AgentSnapshot, ApiError> {
        self.runtime.kernel.agent_snapshot(request)
    }

    fn agent_propose_contract(
        &mut self,
        request: ProposeContractRequest,
    ) -> Result<AgentProposalSummary, ApiError> {
        self.runtime.kernel.agent_propose_contract(request)
    }

    fn agent_gate(&mut self, request: UnitRequest) -> Result<AgentGateResponse, ApiError> {
        self.runtime.kernel.agent_gate(request)
    }

    fn agent_status(&mut self, request: StatusRequest) -> Result<Vec<AgentUnitState>, ApiError> {
        self.runtime.kernel.agent_status(request)
    }
}

/// Open the project's saved session bound strictly to the agent channel.
pub fn open_agent(project: PathBuf) -> Result<AgentRuntime, ApiError> {
    open_agent_with_config(project, RuntimeConfig::from_env())
}

/// Open the project's saved session bound strictly to the agent channel using explicit configuration.
pub fn open_agent_with_config(
    project: PathBuf,
    config: RuntimeConfig,
) -> Result<AgentRuntime, ApiError> {
    let mut runtime = open_with_config(project, config).map_err(sanitize_agent_error)?;
    runtime.kernel.restrict_to_agent();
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

/// Open the project's saved session and bind its tool and target using explicit configuration.
pub fn open_with_config(project: PathBuf, config: RuntimeConfig) -> Result<Runtime, ApiError> {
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
    let kernel = kernel_for_tool(store, &root, &workspace, &tool);
    Ok(Runtime {
        kernel,
        tool,
        session,
        root,
        workspace,
        _materialized: materialized,
    })
}

fn store_for(root: PathBuf, config: &RuntimeConfig) -> FsStore {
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
