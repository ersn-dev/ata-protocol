//! Shared construction of the embedded kernel for local front ends.

use std::{fs, path::PathBuf};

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

/// An embedded kernel bound to a repository and its installed plugin roles.
pub struct Runtime {
    kernel: Kernel,
    session: Session,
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
    let mut kernel = bind(store, root, &request.source, &request.target, &request.out)?;
    let session = kernel.init(request)?.session;
    Ok(Runtime { kernel, session })
}

/// Open the repository's saved session and bind its installed plugin roles.
pub fn open(repo: PathBuf) -> Result<Runtime, ApiError> {
    let root = repository(repo)?;
    let store = FsStore::new(root.clone());
    let session = store.lock()?.session()?.ok_or_else(|| ApiError {
        code: ErrorCode::NoSession,
        message: "initialize a session first".into(),
    })?;
    let kernel = bind(store, root, &session.source, &session.target, &session.out)?;
    Ok(Runtime { kernel, session })
}

fn repository(repo: PathBuf) -> Result<PathBuf, ApiError> {
    fs::canonicalize(&repo).map_err(|err| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", repo.display()),
    })
}

fn bind(
    store: FsStore,
    root: PathBuf,
    source: &RoleBinding,
    target: &RoleBinding,
    out: &str,
) -> Result<Kernel, ApiError> {
    let source_plugin = load(&source.plugin)?;
    let out = root.join(out);
    let source_role = source_plugin
        .source(source.role.clone(), root.clone())
        .map_err(|err| role_error(source, err))?;
    let target_plugin;
    let plugin = if target.plugin == source.plugin {
        &source_plugin
    } else {
        target_plugin = load(&target.plugin)?;
        &target_plugin
    };
    let target_role = plugin
        .target(target.role.clone(), root, out)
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
