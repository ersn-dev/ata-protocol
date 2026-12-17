//! Session entry points: open or initialize a project's session and bind its kernel.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use ata_compare::BuiltinComparator;
use ata_host::Tool;
use ata_kernel::{Kernel, sanitize_agent_error};
use ata_store_fs::FsStore;
use ata_types::{
    api::{ApiError, ErrorCode, InitRequest, KernelApi, SnapshotCommit},
    json::digest,
    scenario::{ExecutionReply, Scenario, is_name},
    sides::{DiscoveredUnit, OriginalSide, Recording, SideError, SideIdentity, TargetSide},
    state::Store,
};

use crate::{
    AUTHORITY_ENV, AgentRuntime, InitOptions, Runtime, RuntimeConfig, ToolSource,
    snapshot::load_snapshotted_tool,
    tool::{load, load_live_tool, resolve_manifest_path, side_error, tool_session},
    workspace,
};

/// Open the project's saved session and bind its tool and target using explicit configuration.
///
/// `config.separate` disables the original side (`--env separate`).
pub fn open(project: PathBuf, config: RuntimeConfig) -> Result<Runtime, ApiError> {
    let separate = config.separate;
    open_inner(project, config, separate)
}

/// Open the project's saved session bound strictly to the agent channel using explicit configuration.
pub fn open_agent(project: PathBuf, config: RuntimeConfig) -> Result<AgentRuntime, ApiError> {
    let mut runtime = open(project, config).map_err(sanitize_agent_error)?;
    runtime.restrict_to_agent();
    Ok(AgentRuntime { runtime })
}

/// Load the tool, resolve its target, and initialize a session through the kernel using explicit
/// configuration.
pub(crate) fn init(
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

pub(crate) fn store_for(root: PathBuf, config: &RuntimeConfig) -> FsStore {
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

pub(crate) fn kernel_for_tool(
    store: FsStore,
    root: &Path,
    workspace: &Path,
    tool: &Tool,
) -> Kernel {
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
pub(crate) struct NoOriginalSide {
    pub(crate) tool: String,
    pub(crate) version: String,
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

pub(crate) fn project_root(project: PathBuf) -> Result<PathBuf, ApiError> {
    fs::canonicalize(&project).map_err(|err| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", project.display()),
    })
}
