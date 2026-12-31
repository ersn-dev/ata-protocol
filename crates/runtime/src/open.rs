//! Session construction: `open`, `open_agent`, `Runtime::init`, and snapshot replacement, plus
//! project-root resolution, tool-manifest lookup and loading, and kernel wiring.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use ata_host::store::FsStore;
use ata_host::{MANIFEST_FILE, Tool};
use ata_kernel::compare::BuiltinComparator;
use ata_kernel::{Kernel, sanitize_agent_error};
use ata_types::{
    api::{
        ApiError, ErrorCode, InitRequest, KernelApi, SnapshotCommit, SnapshotRequest,
        SnapshotResponse, UserDecisionApi,
    },
    json::{digest, parse_strict},
    scenario::{ExecutionReply, Scenario, is_name},
    sides::{DiscoveredUnit, OriginalSide, SideError, SideIdentity, TargetSide},
    state::{Event, Session, Store},
};

use crate::{
    AUTHORITY_ENV, AgentRuntime, CheckBudget, InitOptions, InputMaker, MakeLimits, Runtime,
    RuntimeConfig, ToolSource, side_error,
    snapshot::{MaterializedTool, Use, materialize_active_snapshot, needs_recovery},
    tool_session,
    work::SavedDiff,
    workspace,
};

/// Open the project's saved session bound strictly to the agent channel.
pub fn open_agent(project: PathBuf, config: RuntimeConfig) -> Result<AgentRuntime, ApiError> {
    let mut runtime = open(project, config).map_err(agent_open_error)?;
    runtime.restrict_to_agent();
    Ok(AgentRuntime { runtime })
}

/// The error of opening a session as an agent may read it. That the history is not trusted is
/// said here, in words that name what the person has to run.
pub(crate) fn agent_open_error(err: ApiError) -> ApiError {
    match err.code {
        ErrorCode::UnauthenticatedHistory => err,
        _ => sanitize_agent_error(err),
    }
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
                        message: format!("invalid manifest name {name:?}"),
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
        tool_handle
            .check_project_files(&root, &resolved)
            .map_err(|err| ApiError {
                code: ErrorCode::InvalidRequest,
                message: err.message,
            })?;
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
        let check_budget = CheckBudget::new(config.check_budget);
        let mut kernel = kernel_for_tool(
            store,
            &root,
            &resolved,
            &tool_handle,
            options.source.as_deref(),
            &check_budget,
        );
        let session = kernel
            .init(InitRequest {
                manifest_name: tool_name,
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
            let (tool, materialized) = load_snapshotted_tool(&store, &session, Use::Run)?;
            let kernel = kernel_for_tool(
                store,
                &root,
                &resolved,
                &tool,
                session.source.as_deref(),
                &check_budget,
            );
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
            check_budget,
            _materialized: materialized,
        })
    }

    /// Refuse an authority directory that was given by hand although it is the default place of
    /// this checkout's key, which has another layout. Read as a given directory it authenticates
    /// nothing, and `recover` would start a second history there that the intact one loses to.
    /// Writes nothing. Whatever else is wrong is left to the command itself.
    pub fn check_authority(project: &Path, config: &RuntimeConfig) -> Result<(), ApiError> {
        let Some(directory) = given_authority(config) else {
            return Ok(());
        };
        let Ok(root) = fs::canonicalize(project) else {
            return Ok(());
        };
        // The default layout keeps the key in `keys/` under the digest of the checkout path.
        let by_path = &digest(root.as_os_str().as_encoded_bytes())["sha256:".len()..];
        if !directory.join("keys").join(by_path).is_file() {
            return Ok(());
        }
        let session = store_for(root, config).peek_session().ok().flatten();
        if session.is_some_and(|session| directory.join(session.project_id).exists()) {
            return Ok(());
        }
        Err(ApiError {
            code: ErrorCode::InvalidRequest,
            message: format!(
                "{} is where ATA keeps the key of this checkout by default, and it cannot be given as an authority directory, so nothing was read or written there. Run the command again without --authority and with ATA_AUTHORITY_DIR unset; --env separate needs neither in this checkout",
                directory.display()
            ),
        })
    }

    /// Replace the session's pinned tool snapshot from the current live manifest and bound files.
    ///
    /// Local user channel only; refuses sessions initialized with `--no-snapshot`.
    pub fn replace_snapshot(
        project: PathBuf,
        config: RuntimeConfig,
    ) -> Result<SnapshotResponse, ApiError> {
        let root = project_root(project)?;
        let store = store_for(root.clone(), &config);
        let session = read_session(&store)?.ok_or_else(|| ApiError {
            code: ErrorCode::NoSession,
            message: "nothing is set up here yet; run `ata start` first".into(),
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
        let workspace = workspace::resolve(&root, &session.workspace, ErrorCode::InvalidStateFile)?;
        live_tool
            .check_project_files(&root, &workspace)
            .map_err(|err| ApiError {
                code: ErrorCode::InvalidRequest,
                message: err.message,
            })?;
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
        // Not `open`: that loads the pinned tool, which may be the one that has to go.
        let mut kernel = kernel_for_tool(
            store,
            &root,
            &workspace,
            &live_tool,
            session.source.as_deref(),
            &CheckBudget::new(config.check_budget),
        );
        kernel.replace_snapshot(SnapshotRequest {
            commit: SnapshotCommit {
                snapshot_digest,
                objects,
            },
        })
    }
}

/// Open the project's saved session and bind its tool and target; `config.separate` disables
/// the original side (`--env separate`). Refuses a pinned copy of the tool that the trusted
/// history does not name.
pub fn open(project: PathBuf, config: RuntimeConfig) -> Result<Runtime, ApiError> {
    open_for(project, config, Use::Run)
}

/// [`open`] for a caller that runs nothing: it also works while the history is not trusted.
pub(crate) fn open_at_rest(project: PathBuf, config: RuntimeConfig) -> Result<Runtime, ApiError> {
    open_for(project, config, Use::Read)
}

fn open_for(project: PathBuf, config: RuntimeConfig, used: Use) -> Result<Runtime, ApiError> {
    let separate = config.separate;
    let root = project_root(project)?;
    let store = store_for(root.clone(), &config);
    let session = read_session(&store)?.ok_or_else(|| ApiError {
        code: ErrorCode::NoSession,
        message: "nothing is set up here yet; run `ata start` first".into(),
    })?;
    let workspace = workspace::resolve(&root, &session.workspace, ErrorCode::InvalidStateFile)?;
    let (tool, materialized) = if session.is_snapshotted() {
        let loaded = load_snapshotted_tool(&store, &session, used);
        let (tool, materialized) = match loaded {
            // Whatever is wrong with an untrusted copy, the recovery comes first.
            Err(_) if store.lock()?.history()?.trusted_from.is_none() => {
                return Err(needs_recovery());
            }
            loaded => loaded?,
        };
        (tool, Some(materialized))
    } else {
        (load_live_tool(&root, &session, &config)?, None)
    };
    let check_budget = CheckBudget::new(config.check_budget);
    let kernel = if separate {
        kernel_for_separate_tool(store, &root, &workspace, &tool, session.source.as_deref())
    } else {
        kernel_for_tool(
            store,
            &root,
            &workspace,
            &tool,
            session.source.as_deref(),
            &check_budget,
        )
    };
    Ok(Runtime {
        kernel,
        tool,
        session,
        root,
        workspace,
        config,
        agent_channel: false,
        check_budget,
        _materialized: materialized,
    })
}

/// The session of the project. Refuses one that denies the pinned copy that its log names, as
/// live files that nobody was shown would run in its place.
pub(crate) fn read_session(store: &FsStore) -> Result<Option<Session>, ApiError> {
    let session = store.peek_session()?;
    if session.as_ref().is_some_and(|s| !s.is_snapshotted()) {
        let history = store.lock()?.history()?;
        let mut events = history.events.iter();
        if events.any(|line| matches!(line.event, Event::Snapshot(_))) {
            return Err(ApiError {
                // Unlike other codes, an agent gets the message of this one, so it reads what to do.
                code: ErrorCode::UnauthenticatedHistory,
                message: "nothing runs: .ata/session.json says \"snapshot\": false, but the log names a pinned copy of the tool, so one of the two was changed. Set \"snapshot\" in .ata/session.json back to true and run the command again".into(),
            });
        }
    }
    Ok(session)
}

pub(crate) fn store_for(root: PathBuf, config: &RuntimeConfig) -> FsStore {
    if let Some(dir) = given_authority(config) {
        return FsStore::with_authority_dir(root, dir);
    }
    match &config.key_dir {
        Some(dir) => FsStore::with_key_dir(root, dir.clone()),
        None => FsStore::new(root),
    }
}

/// The authority directory that the caller or the environment names, if any.
fn given_authority(config: &RuntimeConfig) -> Option<PathBuf> {
    config.authority_dir.clone().or_else(|| {
        env::var_os(AUTHORITY_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    })
}

fn load_snapshotted_tool(
    store: &FsStore,
    session: &Session,
    used: Use,
) -> Result<(Tool, MaterializedTool), ApiError> {
    let (materialized, manifest_path) = materialize_active_snapshot(store, used)?;
    Ok((load_copy(manifest_path, session)?, materialized))
}

/// Load the manifest of a materialized snapshot. Runs nothing.
pub(crate) fn load_copy(manifest_path: PathBuf, session: &Session) -> Result<Tool, ApiError> {
    match &session.manifest_name {
        Some(name) => Tool::load(manifest_path, name.clone(), Some(&session.target)),
        None => Tool::load_manifest(manifest_path, Some(&session.target)),
    }
    .map_err(|err| side_error(session.tool_reference(), Some(&session.target), err))
}

/// Load the manifest as it is in the project, or as it is installed. Runs nothing.
pub(crate) fn load_live_tool(
    root: &Path,
    session: &Session,
    config: &RuntimeConfig,
) -> Result<Tool, ApiError> {
    match (&session.manifest_name, &session.manifest) {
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
            message: "session must specify exactly one of manifest_name or manifest".into(),
        }),
    }
}

pub(crate) fn resolve_manifest_path(
    root: &Path,
    input: &Path,
) -> Result<(PathBuf, String), ApiError> {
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

/// Makes sealed inputs on the original in the real project, never in a staged copy.
pub(crate) fn input_maker(
    root: &Path,
    workspace: &Path,
    tool: &Tool,
    source: Option<&str>,
    budget: &CheckBudget,
) -> Box<InputMaker> {
    let saved = SavedDiff::read(&FsStore::new(root.to_owned()))
        .ok()
        .flatten();
    let marks = saved.as_ref().map(SavedDiff::run_marks).unwrap_or_default();
    let generators = saved
        .as_ref()
        .map(|s| s.generators.clone())
        .unwrap_or_default();
    let allow_plain_cli = crate::start::is_generated_manifest(tool.manifest());
    let timeout_seconds = saved
        .as_ref()
        .map(|s| s.timeout_seconds)
        .filter(|&secs| secs > 0)
        .unwrap_or(u64::from(crate::start::DEFAULT_TIMEOUT_SECONDS));
    let memory_mb = saved
        .as_ref()
        .map(|s| s.memory_mb)
        .unwrap_or(ata_host::DEFAULT_MEMORY_MB);
    let original = tool.original(tool_session(root, workspace, tool.target_name(), source));
    Box::new(
        InputMaker::new(Box::new(original), budget.clone(), MakeLimits::default())
            .with_marks(marks)
            .with_generators(
                root.to_owned(),
                generators,
                allow_plain_cli,
                Duration::from_secs(timeout_seconds),
                memory_mb,
            ),
    )
}

pub(crate) fn kernel_for_tool(
    store: FsStore,
    root: &Path,
    workspace: &Path,
    tool: &Tool,
    source: Option<&str>,
    budget: &CheckBudget,
) -> Kernel {
    let session = || tool_session(root, workspace, tool.target_name(), source);
    let original_side = tool.original(session());
    let target_side = tool.target(session());
    Kernel::new(
        Box::new(original_side),
        Box::new(target_side),
        Box::new(BuiltinComparator),
        Box::new(store),
        Box::new(|| jiff::Timestamp::now().to_string()),
    )
    .with_sealed_inputs(input_maker(root, workspace, tool, source, budget))
}

fn kernel_for_separate_tool(
    store: FsStore,
    root: &Path,
    workspace: &Path,
    tool: &Tool,
    source: Option<&str>,
) -> Kernel {
    let target_side = tool.target(tool_session(root, workspace, tool.target_name(), source));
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

    fn pool(&mut self, _unit: String) -> Result<Vec<Scenario>, SideError> {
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

pub(crate) fn tool_roots() -> (Vec<PathBuf>, bool) {
    if let Some(paths) = env::var_os("ATA_MANIFEST_PATH") {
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
            .map(|path| path.join("ata/manifests"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_key_place_is_refused_as_an_authority_directory() {
        let around = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(around.path()).unwrap();
        let (project, data) = (root.join("project"), root.join("data"));
        fs::create_dir_all(data.join("keys")).unwrap();
        fs::create_dir(&project).unwrap();
        let config = RuntimeConfig::default().with_authority(Some(data.clone()));
        let check = || Runtime::check_authority(&project, &config);
        // A directory of one's own is fine, also before it holds anything.
        check().unwrap();

        let by_path = &digest(project.as_os_str().as_encoded_bytes())["sha256:".len()..];
        fs::write(data.join("keys").join(by_path), [0; 32]).unwrap();
        let refused = check().unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidRequest);
        assert!(
            refused.message.contains("without --authority"),
            "{refused:?}"
        );
        assert!(!project.join(".ata").exists());
    }
}
