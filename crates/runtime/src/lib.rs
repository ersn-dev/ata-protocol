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
    json::{parse_strict, serde_json::Value as Json},
    sides::{ComponentIdentity, SideError},
    state::{Session, SideBinding, Store},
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

/// An embedded kernel bound to a project and its selected tool sides.
pub struct Runtime {
    kernel: Kernel,
    original: Tool,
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

    /// Build the ATA context for a unit and add the selected original tool's contribution.
    pub fn context(&mut self, request: UnitRequest) -> Result<Json, ApiError> {
        let snapshot = self.kernel.agent_snapshot(request)?;
        let checkers = self.kernel.checkers().map_err(sanitize_agent_error)?;
        let mut envelope = context::envelope(
            &self.session,
            snapshot.state,
            snapshot.comparison,
            &checkers,
        )?;
        let session = tool_session(
            &self.root,
            &self.workspace,
            &self.session.original,
            &self.session.target,
        );
        if let Some(contribution) = self
            .original
            .context(
                session,
                envelope["unit"].as_str().expect("unit id").to_owned(),
                envelope.clone(),
            )
            .map_err(|err| side_error(&self.session.original, err))?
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

    /// The canonical project root used to bind the sides.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The resolved workspace used by the target side.
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }
}

/// An embedded runtime bound to the agent channel, exposing only redacted views and
/// non-deciding kernel operations.
pub struct AgentRuntime {
    runtime: Runtime,
}

impl AgentRuntime {
    /// Build the sanitized ATA context envelope and merge the original tool's contribution.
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

/// Bind the requested sides and initialize a session through the kernel.
pub fn init(project: PathBuf, request: InitRequest) -> Result<Runtime, ApiError> {
    let root = project_root(project)?;
    let store = FsStore::new(root.clone());
    if store.peek_session()?.is_some() {
        return Err(ApiError {
            code: ErrorCode::AlreadyInitialized,
            message: "session already exists".into(),
        });
    }
    let workspace = workspace::resolve(
        &root,
        &request.original,
        &request.target,
        &request.workspace,
        ErrorCode::InvalidRequest,
    )?;
    let (mut kernel, original) =
        bind(store, &root, &request.original, &request.target, &workspace)?;
    let session = kernel.init(request)?.session;
    Ok(Runtime {
        kernel,
        original,
        session,
        root,
        workspace,
    })
}

/// Open the project's saved session and bind its selected tool sides.
pub fn open(project: PathBuf) -> Result<Runtime, ApiError> {
    let root = project_root(project)?;
    let store = FsStore::new(root.clone());
    let session = store.peek_session()?.ok_or_else(|| ApiError {
        code: ErrorCode::NoSession,
        message: "initialize a session first".into(),
    })?;
    let workspace = workspace::resolve(
        &root,
        &session.original,
        &session.target,
        &session.workspace,
        ErrorCode::InvalidStateFile,
    )?;
    let (kernel, original) = bind(store, &root, &session.original, &session.target, &workspace)?;
    Ok(Runtime {
        kernel,
        original,
        session,
        root,
        workspace,
    })
}

/// Run the session's original tool `plan` operation for a unit and return its stamped
/// agent-context contribution. Tools without a `plan` operation refuse.
pub fn plan(project: PathBuf, unit: String) -> Result<Json, ApiError> {
    let root = project_root(project)?;
    let (roots, allow_direct) = tool_roots();
    plan_in(
        FsStore::new(root.clone()),
        &root,
        unit,
        &roots,
        allow_direct,
    )
}

fn plan_in(
    store: FsStore,
    root: &Path,
    unit: String,
    roots: &[PathBuf],
    allow_direct: bool,
) -> Result<Json, ApiError> {
    let session = store.peek_session()?.ok_or_else(|| ApiError {
        code: ErrorCode::NoSession,
        message: "initialize a session first".into(),
    })?;
    let workspace = workspace::resolve(
        root,
        &session.original,
        &session.target,
        &session.workspace,
        ErrorCode::InvalidStateFile,
    )?;
    let tool = load(&session.original, roots, allow_direct)?;
    tool.plan(
        tool_session(root, &workspace, &session.original, &session.target),
        unit,
    )
    .map_err(|err| side_error(&session.original, err))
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
    original: &SideBinding,
    target: &SideBinding,
    workspace: &Path,
) -> Result<(Kernel, Tool), ApiError> {
    let (roots, allow_direct) = tool_roots();
    bind_in(
        store,
        root,
        original,
        target,
        workspace,
        &roots,
        allow_direct,
    )
}

fn bind_in(
    store: FsStore,
    root: &Path,
    original_binding: &SideBinding,
    target: &SideBinding,
    workspace: &Path,
    roots: &[PathBuf],
    allow_direct: bool,
) -> Result<(Kernel, Tool), ApiError> {
    let original_tool = load(original_binding, roots, allow_direct)?;
    let separate_target;
    let installed_target = if target.tool == original_binding.tool {
        &original_tool
    } else {
        separate_target = load(target, roots, allow_direct)?;
        &separate_target
    };
    let session = || tool_session(root, workspace, original_binding, target);
    let original_side = original_tool.original(session());
    let target_side = installed_target.target(session());
    Ok((
        Kernel::new(
            Box::new(original_side),
            Box::new(target_side),
            Box::new(BuiltinComparator),
            Box::new(store),
            Box::new(|| jiff::Timestamp::now().to_string()),
        ),
        original_tool,
    ))
}

fn tool_session(
    root: &Path,
    workspace: &Path,
    original: &SideBinding,
    target: &SideBinding,
) -> ToolSession {
    ToolSession {
        root: root.to_owned(),
        workspace: workspace.to_owned(),
        original: original.side.clone(),
        target: target.side.clone(),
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

fn load(binding: &SideBinding, roots: &[PathBuf], allow_direct: bool) -> Result<Tool, ApiError> {
    let name = &binding.tool;
    let path = find_manifest(name, roots, allow_direct)
        .map_err(|err| side_error(binding, err))?
        .ok_or_else(|| {
            side_error(
                binding,
                SideError {
                    message: format!("tool {name:?} is not installed"),
                },
            )
        })?;
    Tool::load(path, name.clone()).map_err(|err| side_error(binding, err))
}

fn side_error(binding: &SideBinding, err: SideError) -> ApiError {
    ApiError {
        code: ErrorCode::SideFailure,
        message: format!(
            "tool {:?}, side {:?}: {}",
            binding.tool, binding.side, err.message
        ),
    }
}
