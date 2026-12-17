//! `IsolationMethod`, `ExecutionIsolation` and the `CopyScan*` report types recorded in gate evidence.

use serde::{Deserialize, Serialize};

/// How target execution was isolated from the original sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IsolationMethod {
    /// Target ran in an isolated temporary directory copy.
    TempDir,
    /// Gate ran in a separate environment without the original sources.
    Separate,
    /// No execution isolation was applied.
    #[default]
    None,
}

impl IsolationMethod {
    /// Wire string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TempDir => "temp-dir",
            Self::Separate => "separate",
            Self::None => "none",
        }
    }
}

/// Execution isolation metadata recorded in gate evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionIsolation {
    /// Isolation method used during target execution.
    pub method: IsolationMethod,
    /// Whether the absence of original source paths was verified.
    pub original_absent_checked: bool,
}

/// Outcome of copy-scanning target files against original fingerprints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CopyScanStatus {
    /// Scan ran and found no disallowed matches.
    Pass,
    /// Scan found disallowed matches or failed a required check.
    Fail,
    /// Scan did not run.
    NotRun,
    /// Scan is not applicable to this gate.
    NotApplicable,
}

impl CopyScanStatus {
    /// Wire string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::NotRun => "not-run",
            Self::NotApplicable => "not-applicable",
        }
    }
}

/// Kind of copy-scan match between target and original files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CopyScanMatchKind {
    /// A long contiguous matching run.
    Contiguous,
    /// Multiple matching fingerprint windows.
    Windows,
}

impl CopyScanMatchKind {
    /// Wire string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Contiguous => "contiguous",
            Self::Windows => "windows",
        }
    }
}

/// One copy-scan match between a target file and an original file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyScanMatch {
    /// Path of the matched target file.
    pub target_path: String,
    /// Path of the matched original file.
    pub original_path: String,
    /// Excerpt of the matched content.
    pub snippet: String,
    /// Kind of match detected.
    pub kind: CopyScanMatchKind,
}

/// Result of copy-scanning target files for copied original code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyScanReport {
    /// Scan status.
    pub status: CopyScanStatus,
    /// Digest of the original fingerprint set used, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprints_digest: Option<String>,
    /// Human-readable reason when failed, not run, or not applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Detected matches, omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<CopyScanMatch>,
    /// Target files too small to fingerprint, omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub too_small_files: Vec<String>,
}
