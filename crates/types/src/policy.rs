//! Gate policies (ADR-029): hidden selection counts and required checker checks.

use serde::{Deserialize, Serialize};

use crate::scenario::is_name;
use crate::sides::ComponentIdentity;

mod gate;
mod tool_defaults;

pub use gate::{CheckPolicy, GatePolicy, SealedPolicy};
pub use tool_defaults::{
    CheckersSource, DefaultsProvenance, DefaultsSource, ToolCopyScanDefaults, ToolPolicyDefaults,
    ToolSealedDefaults,
};

/// Verification mode for a gate run (`default` or `strict`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VerificationMode {
    /// Standard verification mode.
    #[default]
    Default,
    /// Strict verification mode (larger sealed batch, runs optional checkers, full breakdown).
    Strict,
}

impl VerificationMode {
    /// Wire string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Strict => "strict",
        }
    }
}

/// A tool-declared checker specification resolved with its component identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCheckerSpec {
    /// Checker name declared under the target's `checkers`.
    pub name: String,
    /// Evidence kind (`"differential"` or an `x-` extension kind).
    pub kind: String,
    /// Whether this checker runs only in `--strict` mode (unless enabled by `policy:1`).
    pub optional: bool,
    /// Scenario coverage required by this checker.
    pub scenarios: CheckScenarios,
    /// Binding keys the checker's evidence item must carry.
    pub bound: Vec<String>,
    /// Computed identity of this checker component.
    pub identity: ComponentIdentity,
}

impl ToolCheckerSpec {
    /// Convert this tool checker specification into a [`CheckPolicy`] pinned to its identity.
    pub fn to_check_policy(&self) -> CheckPolicy {
        CheckPolicy {
            kind: self.kind.clone(),
            checker: PinnedChecker {
                name: self.identity.name.clone(),
                digest: self.identity.digest.clone(),
            },
            scenarios: self.scenarios.clone(),
            bound: self.bound.clone(),
        }
    }
}

/// Schema id of a gate policy document.
pub const POLICY_SCHEMA: &str = "urn:ata-protocol:schema:policy:1";

/// Whether `key` is a valid evidence binding key (`manifest`, `contract`, `policy`,
/// `baseline-set`, `target-artifact`, `scenario-pool`, or `(file|lock|prepared).<name>`).
pub fn is_binding_key(key: &str) -> bool {
    matches!(
        key,
        "manifest" | "contract" | "policy" | "baseline-set" | "target-artifact" | "scenario-pool"
    ) || key
        .strip_prefix("file.")
        .or_else(|| key.strip_prefix("lock."))
        .or_else(|| key.strip_prefix("prepared."))
        .is_some_and(is_name)
}

/// Scenario coverage required by a configured checker check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckScenarios {
    /// Cover the gate's full scenario selection.
    Selection,
    /// Cover an explicit non-empty list of distinct scenario digests.
    Explicit(Vec<String>),
}

/// The checker a [`CheckPolicy`] requires, pinned by name and identity digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedChecker {
    /// Key under the session target's `checkers`, matching the shared name pattern.
    pub name: String,
    /// The checker's identity digest; evidence from any other identity cannot satisfy the check.
    pub digest: String,
}

/// Gate execution environment requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GateEnvironment {
    /// Local environment where the original side is available.
    Local,
    /// Separate environment where the original side is absent and not invoked.
    Separate,
}

impl GateEnvironment {
    /// Wire string representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Separate => "separate",
        }
    }
}

/// Copy-scan policy configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CopyScanPolicy {
    /// Unique non-empty paths or patterns to ignore during copy scanning.
    pub ignore: Vec<String>,
}

#[cfg(test)]
mod tests;
