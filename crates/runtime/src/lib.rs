//! Shared construction of the embedded kernel for local front ends.

use std::{
    fs,
    path::{Path, PathBuf},
};

use ata_compare::BuiltinComparator;
use ata_kernel::Kernel;
use ata_plugin_host::Plugin;
use ata_store_fs::FsStore;
use ata_types::{
    api::{ApiError, ErrorCode, InitRequest, KernelApi},
    protocol::RoleError,
    state::{RoleBinding, Session, Store},
};

pub mod wire;
mod workspace;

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
    let source_plugin = load(&source.plugin)?;
    let source_role = source_plugin
        .source(source.role.clone(), root.to_owned())
        .map_err(|err| role_error(source, err))?;
    let target_plugin;
    let plugin = if target.plugin == source.plugin {
        &source_plugin
    } else {
        target_plugin = load(&target.plugin)?;
        &target_plugin
    };
    let target_role = plugin
        .target(target.role.clone(), root.to_owned(), out.to_owned())
        .map_err(|err| role_error(target, err))?;
    Ok(Kernel::new(
        Box::new(source_role),
        Box::new(target_role),
        Box::new(BuiltinComparator),
        Box::new(store),
        Box::new(|| jiff::Timestamp::now().to_string()),
    ))
}

fn load(plugin: &str) -> Result<Plugin, ApiError> {
    Plugin::load(plugin.to_owned()).map_err(|err| ApiError {
        code: ErrorCode::RoleFailure,
        message: format!("plugin {plugin:?}: {}", err.message),
    })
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
