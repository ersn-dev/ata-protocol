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
        AgentSnapshot, AgentUnitState, ApiError, DiscoverResponse, ErrorCode, FilesResponse,
        InitRequest, KernelApi, ProposeContractRequest, RecordRequest, StatusRequest, UnitRequest,
        UserDecisionApi,
    },
    compare::CompareReport,
    contract::CompareSettings,
    json::{parse_strict, serde_json::Value as Json},
    scenario::is_name,
    sides::{ComponentIdentity, SideError},
    state::{Session, Store},
};

mod agent;
mod context;
pub mod response;
mod workspace;

pub use agent::CommandAgent;

#[cfg(test)]
mod calc_tests;
#[cfg(test)]
mod go_tests;
#[cfg(test)]
mod tool_tests;

/// An embedded kernel bound to a project, its tool, and the session's target.
pub struct Runtime {
    kernel: Kernel,
    tool: Tool,
    session: Session,
    root: PathBuf,
    workspace: PathBuf,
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
            &self.session,
            snapshot.state,
            snapshot.comparison,
            &checkers,
        )?;
        let session = tool_session(&self.root, &self.workspace, &self.session.target);
        if let Some(contribution) = self
            .tool
            .context(
                session,
                envelope["unit"].as_str().expect("unit id").to_owned(),
                envelope.clone(),
            )
            .map_err(|err| side_error(&self.session.tool, Some(&self.session.target), err))?
        {
            context::merge(&mut envelope, contribution);
        }
        Ok(envelope)
    }

    /// Transfer ownership of the kernel as an agent-restricted non-deciding API handle.
    pub fn into_api(mut self) -> Box<dyn KernelApi> {
        self.kernel.restrict_to_agent();
        Box::new(self.kernel)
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

    /// Optional comparison settings declared for the resolved source × target combination.
    pub fn tool_compare(&self) -> Option<CompareSettings> {
        self.tool.compare()
    }

    /// The tool manifest's source name.
    pub fn source_name(&self) -> &str {
        self.tool.source_name()
    }
}

/// An embedded runtime bound to the agent channel, exposing only redacted views and
/// non-deciding kernel operations.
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
    let mut runtime = open(project).map_err(sanitize_agent_error)?;
    runtime.kernel.restrict_to_agent();
    Ok(AgentRuntime { runtime })
}

/// Load the tool, resolve its target, and initialize a session through the kernel.
///
/// `target` names one of the targets the tool's manifest declares; `None` selects the
/// only declared target.
pub fn init(
    project: PathBuf,
    tool: String,
    target: Option<String>,
    workspace: String,
) -> Result<Runtime, ApiError> {
    if let Some(name) = std::iter::once(&tool)
        .chain(&target)
        .find(|name| !is_name(name))
    {
        return Err(ApiError {
            code: ErrorCode::InvalidRequest,
            message: format!("invalid tool or target name {name:?}"),
        });
    }
    let root = project_root(project)?;
    let store = FsStore::new(root.clone());
    if store.peek_session()?.is_some() {
        return Err(ApiError {
            code: ErrorCode::AlreadyInitialized,
            message: "session already exists".into(),
        });
    }
    let resolved = workspace::resolve(&root, &workspace, ErrorCode::InvalidRequest)?;
    let (mut kernel, tool_handle) = bind(store, &root, &tool, target.as_deref(), &resolved)?;
    let target = tool_handle.target_name().to_owned();
    let session = kernel
        .init(InitRequest {
            tool,
            target,
            workspace,
        })?
        .session;
    Ok(Runtime {
        kernel,
        tool: tool_handle,
        session,
        root,
        workspace: resolved,
    })
}

/// Open the project's saved session and bind its tool and target.
pub fn open(project: PathBuf) -> Result<Runtime, ApiError> {
    let root = project_root(project)?;
    let store = FsStore::new(root.clone());
    let session = store.peek_session()?.ok_or_else(|| ApiError {
        code: ErrorCode::NoSession,
        message: "initialize a session first".into(),
    })?;
    let workspace = workspace::resolve(&root, &session.workspace, ErrorCode::InvalidStateFile)?;
    let (kernel, tool) = bind(
        store,
        &root,
        &session.tool,
        Some(&session.target),
        &workspace,
    )?;
    Ok(Runtime {
        kernel,
        tool,
        session,
        root,
        workspace,
    })
}

fn project_root(project: PathBuf) -> Result<PathBuf, ApiError> {
    fs::canonicalize(&project).map_err(|err| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", project.display()),
    })
}

fn bind(
    store: FsStore,
    root: &Path,
    tool: &str,
    target: Option<&str>,
    workspace: &Path,
) -> Result<(Kernel, Tool), ApiError> {
    let (roots, allow_direct) = tool_roots();
    bind_in(store, root, tool, target, workspace, &roots, allow_direct)
}

fn bind_in(
    store: FsStore,
    root: &Path,
    tool: &str,
    target: Option<&str>,
    workspace: &Path,
    roots: &[PathBuf],
    allow_direct: bool,
) -> Result<(Kernel, Tool), ApiError> {
    let tool = load(tool, target, roots, allow_direct)?;
    let session = || tool_session(root, workspace, tool.target_name());
    let original_side = tool.original(session());
    let target_side = tool.target(session());
    Ok((
        Kernel::new(
            Box::new(original_side),
            Box::new(target_side),
            Box::new(BuiltinComparator),
            Box::new(store),
            Box::new(|| jiff::Timestamp::now().to_string()),
        ),
        tool,
    ))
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
