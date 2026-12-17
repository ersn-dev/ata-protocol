//! Precomputed whitespace-normalized chunk fingerprint copy scan.
//!
//! During baseline reproduction (`original` side), [`build_fingerprints`] hashes 64-char
//! whitespace-normalized windows of each declared original source file into a canonical JSON
//! [`FingerprintIndex`] without storing any raw original source text. During gate verification
//! (`target` side), [`scan_target`] scans the target workspace and any prepared artifacts against
//! that precomputed index.

mod fingerprints;
mod scan;
#[cfg(test)]
mod tests;
mod walk;

pub use fingerprints::{FingerprintIndex, build_fingerprints};
pub use scan::scan_target;

use ata_types::api::{CopyScanReport, CopyScanStatus};

/// Canonical JSON schema identifier for precomputed copy-scan fingerprint indexes.
pub const FINGERPRINTS_SCHEMA: &str = "urn:ata-protocol:schema:copy-scan-fingerprints:0";

/// Minimum contiguous whitespace-normalized character match length that triggers a failure.
pub const CONTIGUOUS_THRESHOLD: usize = 200;

/// Window size in whitespace-normalized characters.
pub const WINDOW_SIZE: usize = 64;

/// Minimum number of non-overlapping 64-character windows from the same original file that
/// triggers a failure.
pub const WINDOWS_THRESHOLD: usize = 3;

/// Report returned when a tool manifest declares no `original_files` to fingerprint.
pub fn not_applicable_no_originals() -> CopyScanReport {
    CopyScanReport {
        status: CopyScanStatus::NotApplicable,
        fingerprints_digest: None,
        reason: Some("no original_files declared in manifest".into()),
        matches: Vec::new(),
        too_small_files: Vec::new(),
    }
}
