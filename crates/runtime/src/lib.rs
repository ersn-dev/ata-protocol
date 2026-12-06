//! Shared construction of the embedded kernel for local front ends.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use ata_compare::BuiltinComparator;
use ata_engine::{MANIFEST_FILE, Tool, ToolSession};
use ata_kernel::Kernel;
use ata_plugin_host::{Manifest as PluginManifest, Plugin};
use ata_store_fs::FsStore;
use ata_types::{
    api::{ApiError, ErrorCode, InitRequest, KernelApi},
    json::{parse_strict, serde_json::Value as Json},
    protocol::{RoleError, SourceRole, TargetRole},
    state::{RoleBinding, Session, Store},
};

pub mod wire;
mod workspace;

#[cfg(test)]
mod h11_tests;
#[cfg(test)]
mod tool_tests;

/// An embedded kernel bound to a repository and its installed plugin roles.
pub struct Runtime {
    kernel: Kernel,
    session: Session,
    root: PathBuf,
    workspace: PathBuf,
}

impl Runtime {
    /// Access the kernel's migration operations.
    pub fn api(&mut self) -> &mut dyn KernelApi {
        &mut self.kernel
    }

    /// Transfer ownership of the kernel to a client.
    pub fn into_api(self) -> Box<dyn KernelApi> {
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

/// Bind the requested roles and initialize a session through the kernel.
pub fn init(repo: PathBuf, request: InitRequest) -> Result<Runtime, ApiError> {
    let root = repository(repo)?;
    let store = FsStore::new(root.clone());
    if store.lock()?.session()?.is_some() {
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
    let mut kernel = bind(store, &root, &request.source, &request.target, &workspace)?;
    let session = kernel.init(request)?.session;
    Ok(Runtime {
        kernel,
        session,
        root,
        workspace,
    })
}

/// Open the repository's saved session and bind its installed plugin roles.
pub fn open(repo: PathBuf) -> Result<Runtime, ApiError> {
    let root = repository(repo)?;
    let store = FsStore::new(root.clone());
    let session = store.lock()?.session()?.ok_or_else(|| ApiError {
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
    let kernel = bind(store, &root, &session.source, &session.target, &workspace)?;
    Ok(Runtime {
        kernel,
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
    let session = store.lock()?.session()?.ok_or_else(|| ApiError {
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
    let Installed::Tool(tool) = load(&session.source, roots, allow_direct)? else {
        return Err(role_error(
            &session.source,
            RoleError {
                message: "only tool manifests offer a plan operation".into(),
            },
        ));
    };
    tool.plan(
        ToolSession {
            root: root.to_owned(),
            out,
            original: session.source.role.clone(),
            target: session.target.role.clone(),
        },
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
) -> Result<Kernel, ApiError> {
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
) -> Result<Kernel, ApiError> {
    let original = load(source, roots, allow_direct)?;
    let port;
    let installed_target = if target.plugin == source.plugin {
        &original
    } else {
        port = load(target, roots, allow_direct)?;
        &port
    };
    let session = || ToolSession {
        root: root.to_owned(),
        out: out.to_owned(),
        original: source.role.clone(),
        target: target.role.clone(),
    };
    let source_role: Box<dyn SourceRole> = match &original {
        Installed::Tool(tool) => Box::new(
            tool.source(session())
                .map_err(|err| role_error(source, err))?,
        ),
        Installed::Legacy(plugin) => Box::new(
            plugin
                .source(source.role.clone(), root.to_owned())
                .map_err(|err| role_error(source, err))?,
        ),
    };
    let target_role: Box<dyn TargetRole> = match installed_target {
        Installed::Tool(tool) => Box::new(tool.target(session())),
        Installed::Legacy(plugin) => Box::new(
            plugin
                .target(target.role.clone(), root.to_owned(), out.to_owned())
                .map_err(|err| role_error(target, err))?,
        ),
    };
    Ok(Kernel::new(
        source_role,
        target_role,
        Box::new(BuiltinComparator),
        Box::new(store),
        Box::new(|| jiff::Timestamp::now().to_string()),
    ))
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

const LEGACY_MANIFEST_FILE: &str = "ata-plugin.json";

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
            // Named subdirectories win over direct entries within a root. If
            // both formats are in one directory, prefer its tool manifest.
            for file in [MANIFEST_FILE, LEGACY_MANIFEST_FILE] {
                let path = directory.join(file);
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

enum Installed {
    Tool(Tool),
    Legacy(Plugin),
}

fn load(
    binding: &RoleBinding,
    roots: &[PathBuf],
    allow_direct: bool,
) -> Result<Installed, ApiError> {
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
    if path.ends_with(MANIFEST_FILE) {
        return Tool::load(path, name.clone())
            .map(Installed::Tool)
            .map_err(|err| role_error(binding, err));
    }
    load_legacy(&path, name)
        .map(Installed::Legacy)
        .map_err(|err| role_error(binding, err))
}

fn load_legacy(path: &Path, name: &str) -> Result<Plugin, RoleError> {
    let text = read_manifest(path)?;
    let manifest: PluginManifest = text
        .parse()
        .map_err(|err: RoleError| manifest_error(path, err.message))?;
    if !matches_name(path, &text, name)? {
        return Err(manifest_error(
            path,
            format!("manifest name must match the installed name {name:?}"),
        ));
    }
    let directory = std::path::absolute(path.parent().expect("manifest path has a parent"))
        .map_err(|err| manifest_error(path, err))?;
    Plugin::spawn(manifest, directory)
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
