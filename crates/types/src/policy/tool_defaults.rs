//! Policy defaults a tool manifest declares, and where defaults in force came from.

use serde::{Deserialize, Serialize};

/// Copy-scan defaults declared in a tool manifest.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ToolCopyScanDefaults {
    /// Whether copy scanning is enabled by default (`None` means enabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Unique non-empty paths or prefixes to ignore during copy scanning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore: Option<Vec<String>>,
}

/// Sealed scenario draw defaults declared in a tool manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ToolSealedDefaults {
    /// Default sealed batch size in `default` mode (`0` disables Phase 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_size: Option<u64>,
    /// Sealed batch size target in `--strict` mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict_batch_size: Option<u64>,
}

/// Policy defaults declared on a target or source × target combination in a tool manifest.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ToolPolicyDefaults {
    /// Default hidden scenario count when no approved `policy:1` exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_count: Option<u64>,
    /// Default sealed scenario draw settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<ToolSealedDefaults>,
    /// Default copy-scan settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_scan: Option<ToolCopyScanDefaults>,
}

impl ToolPolicyDefaults {
    /// Whether all fields are unset.
    pub fn is_empty(&self) -> bool {
        self.hidden_count.is_none()
            && self
                .sealed
                .is_none_or(|s| s.batch_size.is_none() && s.strict_batch_size.is_none())
            && self
                .copy_scan
                .as_ref()
                .is_none_or(|c| c.enabled.is_none() && c.ignore.is_none())
    }

    /// Overlay combination-level defaults on top of target-level defaults field-by-field.
    pub fn merge_override(&self, combo: &ToolPolicyDefaults) -> ToolPolicyDefaults {
        let sealed = match (self.sealed, combo.sealed) {
            (None, None) => None,
            (Some(t), None) => Some(t),
            (None, Some(c)) => Some(c),
            (Some(t), Some(c)) => Some(ToolSealedDefaults {
                batch_size: c.batch_size.or(t.batch_size),
                strict_batch_size: c.strict_batch_size.or(t.strict_batch_size),
            }),
        };
        let copy_scan = match (&self.copy_scan, &combo.copy_scan) {
            (None, None) => None,
            (Some(t), None) => Some(t.clone()),
            (None, Some(c)) => Some(c.clone()),
            (Some(t), Some(c)) => Some(ToolCopyScanDefaults {
                enabled: c.enabled.or(t.enabled),
                ignore: c.ignore.clone().or_else(|| t.ignore.clone()),
            }),
        };
        ToolPolicyDefaults {
            hidden_count: combo.hidden_count.or(self.hidden_count),
            sealed,
            copy_scan,
        }
    }

    /// Effective copy-scan enabled flag (defaults to `true` unless explicitly `Some(false)`).
    pub fn copy_scan_enabled(&self) -> bool {
        self.copy_scan
            .as_ref()
            .and_then(|c| c.enabled)
            .unwrap_or(true)
    }

    /// Effective copy-scan ignore list.
    pub fn copy_scan_ignore(&self) -> &[String] {
        self.copy_scan
            .as_ref()
            .and_then(|c| c.ignore.as_deref())
            .unwrap_or(&[])
    }
}

/// Source of contract or policy defaults in force for a gate run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DefaultsSource {
    /// From an approved unit document (`contract:1` or `policy:1`).
    Approved,
    /// From tool manifest defaults.
    Tool,
    /// Built-in ATA defaults.
    #[default]
    Default,
}

impl DefaultsSource {
    /// Wire string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Tool => "tool",
            Self::Default => "default",
        }
    }
}

/// Source of configured checkers in force for a gate run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckersSource {
    /// All active checks came from an approved `policy:1`.
    Approved,
    /// All active checks came from tool manifest defaults.
    Tool,
    /// Active checks combine tool defaults and approved `policy:1` entries.
    Mixed,
    /// No checkers were active.
    #[default]
    None,
}

impl CheckersSource {
    /// Wire string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Tool => "tool",
            Self::Mixed => "mixed",
            Self::None => "none",
        }
    }
}

/// Provenance of contract, policy, and checker defaults active during a gate run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DefaultsProvenance {
    /// Source of contract settings (`approved`, `tool`, or `default`).
    pub contract: DefaultsSource,
    /// Source of gate policy settings (`approved`, `tool`, or `default`).
    pub policy: DefaultsSource,
    /// Source of active checker checks (`approved`, `tool`, `mixed`, or `none`).
    pub checkers: CheckersSource,
}
