//! Behavior contract of `ata-host`, one module per `src/` module.
//!
//! - `copy_scan`: precomputed copy-scan fingerprinting and target scanning.
//! - `manifest`: manifest loading, references, and checkers.
//! - `prerequisite`: side prerequisites (`required_commands`) and their checks.
//! - `store`: `FsStore` through the `Store` traits.
//!
//! Shared helpers: strict JSON parsing and digests for building manifests, and the wire
//! limits the host enforces.

mod copy_scan;
mod manifest;
mod prerequisite;
mod store;

/// Size bound of a canonical context contribution (tool protocol).
pub const MAX_CONTEXT_BYTES: usize = 64 * 1024;

/// Raw stdout bound of one operation reply (tool protocol).
pub const MAX_REPLY_BYTES: u64 = 1024 * 1024;

/// Strict JSON helpers for manifest fixtures.
pub mod json {
    use ata_types::json::{canonical_json, digest, parse_strict, serde_json::Value as Json};

    /// Parse strict JSON from bytes.
    pub fn parse(bytes: &[u8]) -> Result<Json, String> {
        let text = std::str::from_utf8(bytes).map_err(|err| err.to_string())?;
        parse_strict(text).map_err(|err| err.to_string())
    }

    /// Digest of the canonical form of `json`.
    pub fn json_digest(json: &Json) -> Result<String, String> {
        canonical_json(json).map(digest)
    }
}

/// Digest of a regular file's bytes.
pub fn byte_digest(path: &std::path::Path) -> Result<String, String> {
    std::fs::read(path)
        .map(ata_types::json::digest)
        .map_err(|err| format!("{}: {err}", path.display()))
}
