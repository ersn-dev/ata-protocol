//! Shared construction of the embedded kernel for local front ends.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use ata_compare::BuiltinComparator;
use ata_engine::{MANIFEST_FILE, Tool, ToolSession};
use ata_kernel::{Kernel, sanitize_agent_error};
use ata_store_fs::FsStore;
use ata_types::{
    api::{
        AgentGateResponse, AgentKernelApi, AgentProposalSummary, AgentRecordResponse,
        AgentSnapshot, AgentUnitState, ApiError, DiscoverResponse, ErrorCode, InitRequest,
        KernelApi, ProposeRequest, RecordRequest, ScaffoldResponse, StatusRequest, UnitRequest,
        UserDecisionApi,
    },
    compare::CompareReport,
    json::{parse_strict, serde_json::Value as Json},
    protocol::RoleError,
    state::{RoleBinding, Session, Store},
};

mod context;
pub mod wire;
mod workspace;

#[cfg(test)]
mod h11_tests;
#[cfg(test)]
mod tool_tests;

/// An embedded kernel bound to a repository and its selected tool roles.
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

    /// Bind this front end to the agent channel before serving any requests.
    pub fn restrict_to_agent(&mut self) {
        self.kernel.restrict_to_agent();
    }

    /// Read the kernel's agent-facing unit status without private diagnostics.
    pub fn agent_status(
        &mut self,
        request: StatusRequest,
    ) -> Result<Vec<AgentUnitState>, ApiError> {
        self.kernel.agent_status(request)
    }

    /// Replay the current port and return the kernel's agent-facing comparison.
    pub fn agent_verify(&mut self, request: UnitRequest) -> Result<CompareReport, ApiError> {
        self.kernel.agent_verify(request)
    }

    /// Build the ATA context for a unit and add the selected original tool's contribution.
    pub fn context(&mut self, request: UnitRequest) -> Result<Json, ApiError> {
        let snapshot = self.kernel.agent_snapshot(request)?;
        let mut envelope = context::envelope(&self.session, snapshot.state, snapshot.comparison)?;
        let session = tool_session(
            &self.root,
            &self.workspace,
            &self.session.source,
            &self.session.target,
        );
        if let Some(contribution) = self
            .original
            .context(
                session,
                envelope["unit"].as_str().expect("unit id"),
                &envelope,
            )
            .map_err(|err| role_error(&self.session.source, err))?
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

    /// The canonical repository root used to bind the roles.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The resolved workspace used by the target role.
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

    fn agent_scaffold(&mut self, request: UnitRequest) -> Result<ScaffoldResponse, ApiError> {
        self.runtime.kernel.agent_scaffold(request)
    }

    fn agent_verify(&mut self, request: UnitRequest) -> Result<CompareReport, ApiError> {
        self.runtime.kernel.agent_verify(request)
    }

    fn agent_snapshot(&mut self, request: UnitRequest) -> Result<AgentSnapshot, ApiError> {
        self.runtime.kernel.agent_snapshot(request)
    }

    fn agent_propose(&mut self, request: ProposeRequest) -> Result<AgentProposalSummary, ApiError> {
        self.runtime.kernel.agent_propose(request)
    }

    fn agent_gate(&mut self, request: UnitRequest) -> Result<AgentGateResponse, ApiError> {
        self.runtime.kernel.agent_gate(request)
    }

    fn agent_status(&mut self, request: StatusRequest) -> Result<Vec<AgentUnitState>, ApiError> {
        self.runtime.kernel.agent_status(request)
    }
}

/// Open the repository's saved session bound strictly to the agent channel.
pub fn open_agent(repo: PathBuf) -> Result<AgentRuntime, ApiError> {
    let mut runtime = open(repo).map_err(sanitize_agent_error)?;
    runtime.kernel.restrict_to_agent();
    Ok(AgentRuntime { runtime })
}

/// Bind the requested roles and initialize a session through the kernel.
pub fn init(repo: PathBuf, request: InitRequest) -> Result<Runtime, ApiError> {
    let root = repository(repo)?;
    let store = FsStore::new(root.clone());
    if store.peek_session()?.is_some() {
        return Err(ApiError {
            code: ErrorCode::AlreadyInitialized,
            message: "session already exists".into(),
        });
    }
    let workspace = workspace::resolve(
        &root,
        &request.source,
        &request.target,
        &request.out,
        ErrorCode::InvalidRequest,
    )?;
    let (mut kernel, original) = bind(store, &root, &request.source, &request.target, &workspace)?;
    let session = kernel.init(request)?.session;
    Ok(Runtime {
        kernel,
        original,
        session,
        root,
        workspace,
    })
}

/// Open the repository's saved session and bind its selected tool roles.
pub fn open(repo: PathBuf) -> Result<Runtime, ApiError> {
    let root = repository(repo)?;
    let store = FsStore::new(root.clone());
    let session = store.peek_session()?.ok_or_else(|| ApiError {
        code: ErrorCode::NoSession,
        message: "initialize a session first".into(),
    })?;
    let workspace = workspace::resolve(
        &root,
        &session.source,
        &session.target,
        &session.out,
        ErrorCode::InvalidStateFile,
    )?;
    let (kernel, original) = bind(store, &root, &session.source, &session.target, &workspace)?;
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
pub fn plan(repo: PathBuf, unit: String) -> Result<Json, ApiError> {
    let root = repository(repo)?;
    let (roots, allow_direct) = plugin_roots();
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
    let out = workspace::resolve(
        root,
        &session.source,
        &session.target,
        &session.out,
        ErrorCode::InvalidStateFile,
    )?;
    let tool = load(&session.source, roots, allow_direct)?;
    tool.plan(
        tool_session(root, &out, &session.source, &session.target),
        unit,
    )
    .map_err(|err| role_error(&session.source, err))
}

fn repository(repo: PathBuf) -> Result<PathBuf, ApiError> {
    fs::canonicalize(&repo).map_err(|err| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", repo.display()),
    })
}

fn bind(
    store: FsStore,
    root: &Path,
    source: &RoleBinding,
    target: &RoleBinding,
    out: &Path,
) -> Result<(Kernel, Tool), ApiError> {
    let (roots, allow_direct) = plugin_roots();
    bind_in(store, root, source, target, out, &roots, allow_direct)
}

fn bind_in(
    store: FsStore,
    root: &Path,
    source: &RoleBinding,
    target: &RoleBinding,
    out: &Path,
    roots: &[PathBuf],
    allow_direct: bool,
) -> Result<(Kernel, Tool), ApiError> {
    let original = load(source, roots, allow_direct)?;
    let port;
    let installed_target = if target.plugin == source.plugin {
        &original
    } else {
        port = load(target, roots, allow_direct)?;
        &port
    };
    let session = || tool_session(root, out, source, target);
    let source_role = original
        .source(session())
        .map_err(|err| role_error(source, err))?;
    let target_role = installed_target.target(session());
    Ok((
        Kernel::new(
            Box::new(source_role),
            Box::new(target_role),
            Box::new(BuiltinComparator),
            Box::new(store),
            Box::new(|| jiff::Timestamp::now().to_string()),
        ),
        original,
    ))
}

fn tool_session(
    root: &Path,
    out: &Path,
    source: &RoleBinding,
    target: &RoleBinding,
) -> ToolSession {
    ToolSession {
        root: root.to_owned(),
        out: out.to_owned(),
        original: source.role.clone(),
        target: target.role.clone(),
    }
}

fn plugin_roots() -> (Vec<PathBuf>, bool) {
    if let Some(paths) = env::var_os("ATA_PLUGIN_PATH") {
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
            .map(|path| path.join("ata/plugins"))
            .collect(),
        false,
    )
}

fn find_manifest(
    name: &str,
    roots: &[PathBuf],
    allow_direct: bool,
) -> Result<Option<PathBuf>, RoleError> {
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

fn read_manifest(path: &Path) -> Result<String, RoleError> {
    fs::read_to_string(path).map_err(|err| manifest_error(path, err))
}

fn matches_name(path: &Path, text: &str, name: &str) -> Result<bool, RoleError> {
    let json = parse_strict(text).map_err(|err| manifest_error(path, err))?;
    let actual = json["name"]
        .as_str()
        .ok_or_else(|| manifest_error(path, "missing or invalid manifest name"))?;
    Ok(actual == name)
}

fn manifest_error(path: &Path, err: impl std::fmt::Display) -> RoleError {
    RoleError {
        message: format!("{}: {err}", path.display()),
    }
}

fn load(binding: &RoleBinding, roots: &[PathBuf], allow_direct: bool) -> Result<Tool, ApiError> {
    let name = &binding.plugin;
    let path = find_manifest(name, roots, allow_direct)
        .map_err(|err| role_error(binding, err))?
        .ok_or_else(|| {
            role_error(
                binding,
                RoleError {
                    message: format!("plugin {name:?} is not installed"),
                },
            )
        })?;
    Tool::load(path, name.clone()).map_err(|err| role_error(binding, err))
}

fn role_error(binding: &RoleBinding, err: RoleError) -> ApiError {
    ApiError {
        code: ErrorCode::RoleFailure,
        message: format!(
            "plugin {:?}, role {:?}: {}",
            binding.plugin, binding.role, err.message
        ),
    }
}
