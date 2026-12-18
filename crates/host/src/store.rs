//! Filesystem state store for one project root: durable immutable objects, a signed append-only
//! history, and local enrollment of the checkout.
//!
//! - `FsStore`: the public entry point; implements `ata_types::state::Store`.
//! - `transaction`: one locked transaction (objects, log append, recovery, private artifacts).
//! - `local`: authority directories, enrollment pins, and the signing key.
//! - `lock`: the exclusive `.ata/lock` hold.
//! - `files`: error mapping and crash-safe file primitives.
//!
//! Behavior is covered by `tests/contract/store.rs` (public API) and by inline tests in
//! `transaction` and `lock` (crash boundaries and lock inheritance).

mod files;
mod local;
mod lock;
mod transaction;

use std::path::PathBuf;

use ata_types::api::ApiError;
use ata_types::state::{Session, Store, StoreTransaction};

use files::io_error;
use local::{Authority, read_verified_session_for};
use transaction::Transaction;

/// Filesystem implementation of the state store for one project root.
pub struct FsStore {
    root: PathBuf,
    authority: Authority,
}

impl FsStore {
    /// Use the project root and the user's XDG data directory.
    ///
    /// The local authority lives in `$XDG_DATA_HOME/ata` (by default `~/.local/share/ata`).
    /// Its `keys/`, `heads/`, `sessions/` and `private/` directories hold one entry per enrolled
    /// checkout, named by its enrollment ID: the hex SHA-256 of the canonical checkout path.
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            authority: Authority::DefaultXdg,
        }
    }

    /// Override the private key directory. Pins live under `.heads` in that directory,
    /// keyed by the canonical checkout path.
    pub fn with_key_dir(root: PathBuf, key_dir: PathBuf) -> Self {
        Self {
            root,
            authority: Authority::KeyDir(key_dir),
        }
    }

    /// Use an explicit authority directory whose entries are keyed by `session.project_id`
    /// rather than the canonical checkout path.
    ///
    /// Keys live directly under `authority_dir`, with `.heads`, `.sessions`, and `.private`
    /// subdirectories matching [`FsStore::with_key_dir`].
    pub fn with_authority_dir(root: PathBuf, authority_dir: PathBuf) -> Self {
        Self {
            root,
            authority: Authority::ByProject(authority_dir),
        }
    }

    fn transaction(&self) -> Result<Transaction, ApiError> {
        Transaction::open(&self.root, self.authority.clone())
    }
}

impl Store for FsStore {
    fn peek_session(&self) -> Result<Option<Session>, ApiError> {
        let root = self
            .root
            .canonicalize()
            .map_err(|err| io_error(&self.root, err))?;
        read_verified_session_for(&root, &root.join(".ata"), &self.authority)
    }

    fn lock(&self) -> Result<Box<dyn StoreTransaction>, ApiError> {
        Ok(Box::new(self.transaction()?))
    }
}
