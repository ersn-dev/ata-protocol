//! The `Store` and `StoreTransaction` traits and the objects staged for commit.

use super::{Event, History, LogEvent, Session, SessionConfig};
use crate::api::ApiError;

/// Project store; operations must be serialized even across independent handles.
pub trait Store {
    /// Read the persisted session without creating `.ata/` or `.ata/lock`.
    fn peek_session(&self) -> Result<Option<Session>, ApiError>;
    /// Try to acquire an exclusive transaction. Contention returns `locked` without waiting.
    fn lock(&self) -> Result<Box<dyn StoreTransaction>, ApiError>;
}

/// A content-addressed object staged for durable publication alongside a log event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedObject {
    /// Expected `sha256:` digest of `bytes`.
    pub digest: String,
    /// Raw bytes whose SHA-256 equals `digest`.
    pub bytes: Vec<u8>,
}

impl StagedObject {
    /// Stage UTF-8 text under its `sha256:` digest.
    pub fn text(digest: String, text: String) -> Self {
        Self {
            digest,
            bytes: text.into_bytes(),
        }
    }

    /// Stage raw bytes under their `sha256:` digest.
    pub fn bytes(digest: String, bytes: Vec<u8>) -> Self {
        Self { digest, bytes }
    }
}

/// Persistent operations performed while an exclusive lock is held. Dropping it releases the lock.
pub trait StoreTransaction {
    /// Read the session, if initialized.
    fn session(&self) -> Result<Option<Session>, ApiError>;
    /// Generate a project id and key, and persist the session.
    fn initialize(&mut self, config: SessionConfig) -> Result<Session, ApiError>;
    /// Read an immutable UTF-8 object by its expected `sha256:` digest.
    fn object(&self, digest: String) -> Result<Option<String>, ApiError>;
    /// Read an immutable raw byte object by its expected `sha256:` digest.
    fn object_bytes(&self, digest: String) -> Result<Option<Vec<u8>>, ApiError>;
    /// Load the complete log and verify the chain against the local pin.
    fn history(&mut self) -> Result<History, ApiError>;
    /// Begin a locally authenticated suffix if authentication was lost.
    fn recover(&mut self, at: String) -> Result<(), ApiError>;
    /// Install objects durably, append the signed event, then advance the local pin.
    fn commit(&mut self, event: Event, objects: Vec<StagedObject>) -> Result<LogEvent, ApiError>;
    /// Generate `len` cryptographically secure random bytes.
    fn random_bytes(&self, len: usize) -> Result<Vec<u8>, ApiError>;
    /// Store a private artifact outside `.ata/` under `key`.
    fn put_private(&mut self, key: String, content: String) -> Result<(), ApiError>;
    /// Read a private artifact stored outside `.ata/` under `key`, if present.
    fn get_private(&self, key: String) -> Result<Option<String>, ApiError>;
}
