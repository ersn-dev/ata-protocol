//! Independence verdict and concrete gate-evidence summary types (ADR-031, #180).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::api::{ExecutionIsolation, ToolProvenance};
use crate::compare::ComparisonSource;
use crate::decisions::Decisions;
use crate::policy::{DefaultsProvenance, VerificationMode};
use crate::sides::MadeFrom;

/// Returns whether an evidence item `kind` denotes a no-original-invocation checker.
pub fn is_no_original_invocation_kind(kind: &str) -> bool {
    kind == "no-original-invocation" || kind == "x-no-original-invocation"
}

/// Honest independence verdict derived from recorded gate evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IndependenceVerdict {
    /// All three ATA independence layers passed and no no-original-invocation checker failed.
    Yes,
    /// At least one independence layer or no-original-invocation checker failed.
    No,
    /// No independence failure was recorded, but not all three ATA layers passed.
    Unknown,
}

impl IndependenceVerdict {
    /// Wire string representation (`yes`, `no`, or `unknown`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Unknown => "unknown",
        }
    }
}

/// Independence verdict paired with concrete failing evidence when the verdict is `no`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndependenceSummary {
    /// Honest independence verdict.
    pub verdict: IndependenceVerdict,
    /// Concrete failing evidence items (present when `verdict` is `no`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
}

/// Breakdown of where a unit's compared inputs came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputOrigins {
    /// Recorded inputs from the unit's initial recording (root of `B0`, minus later additions).
    pub start: u64,
    /// Recorded inputs added later via `ata add` / `add_inputs`.
    pub added: u64,
    /// Sealed inputs revealed by earlier gates (now part of the visible baseline).
    pub revealed: u64,
    /// Sealed inputs newly run in Phase 2 of this gate.
    pub sealed: u64,
    /// Baseline-free `new-requirement` scenarios declared by the active contract.
    pub new_requirement: u64,
}

/// Output agreement summary for one evidence arm (`visible`, `hidden`, or `sealed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArmAgreement {
    /// Arm kind (`visible`, `hidden`, or `sealed`).
    pub kind: String,
    /// Count of matched outcomes (`match`, `differs-as-allowed`, `meets-new-expectation`,
    /// `meets-requirement`).
    pub matched: u64,
    /// Total evaluated outcomes excluding `excluded`.
    pub total: u64,
    /// Raw outcome status counts for this arm.
    pub counts: BTreeMap<String, u64>,
    /// Arm status (`pass`, `fail`, `not-run`, or `unavailable`).
    pub status: String,
}

/// Sealed scenario layer summary from the latest gate report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedSummary {
    /// Sealed layer status (`pass`, `fail`, `not-run`, or `unavailable`).
    pub status: String,
    /// Number of sealed scenarios that ran, over all batches.
    pub batch_size: u64,
    /// Every batch made or stored for the gate; empty when there was none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub batches: Vec<SealedBatchSummary>,
    /// Optional human-readable reason when failed, not run, or unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl SealedSummary {
    /// The layer of a gate that did not reach it, or for which it is turned off.
    pub fn not_run() -> Self {
        Self {
            status: "not-run".into(),
            batch_size: 0,
            batches: Vec::new(),
            reason: None,
        }
    }
}

/// One batch of sealed scenarios, as the gate report lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedBatchSummary {
    /// Which inputs were varied.
    pub made_from: MadeFrom,
    /// How many inputs of the batch ran.
    pub count: u64,
    /// How many inputs were dropped because the original failed on them.
    pub failed: u64,
    /// How many inputs were dropped because two runs on the original differed.
    pub changing: u64,
    /// Whether no more different inputs existed.
    pub exhausted: bool,
}

/// Copy-scan layer summary from the latest gate report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyScanSummary {
    /// Copy-scan status (`pass`, `fail`, `not-run`, or `not-applicable`).
    pub status: String,
    /// Original files shorter than the scan threshold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub too_small_files: Vec<String>,
    /// Optional human-readable reason when failed, not run, or not applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Number of copy-scan matches reported.
    pub match_count: u64,
}

impl CopyScanSummary {
    /// Default summary when no copy scan ran.
    pub fn not_run() -> Self {
        Self {
            status: "not-run".into(),
            too_small_files: Vec::new(),
            reason: None,
            match_count: 0,
        }
    }
}

/// Configured checker counts grouped by evidence item kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckerKindSummary {
    /// Evidence item kind.
    pub kind: String,
    /// Number of passing items of this kind.
    pub passed: u64,
    /// Number of failing items of this kind.
    pub failed: u64,
    /// Number of not-run items of this kind.
    pub not_run: u64,
}

/// Comparison settings and relaxation summary for the latest gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparisonSummary {
    /// Whether map entry order was compared.
    pub key_order: bool,
    /// Whether error messages were compared.
    pub messages: bool,
    /// Whether native error names were compared.
    pub error_native: bool,
    /// Where the comparison settings came from (`default`, `tool`, or `contract`).
    pub source: ComparisonSource,
    /// Whether the active contract contains any `may-differ` or `excluded` rules.
    pub has_contract_relaxations: bool,
    /// Number of compared error pairs checked by error kind only.
    pub errors_checked_by_kind_only: u64,
}

/// Underlying evidence components of a unit's latest gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateComponents {
    /// Per-arm output agreement (hidden arm exposes counts only, never points or scenario ids).
    pub arms: Vec<ArmAgreement>,
    /// Sealed scenario layer summary.
    pub sealed: SealedSummary,
    /// Execution isolation metadata.
    pub execution_isolation: ExecutionIsolation,
    /// Copy-scan layer summary.
    pub copy_scan: CopyScanSummary,
    /// Configured checker results grouped by kind.
    pub checkers: Vec<CheckerKindSummary>,
    /// Comparison settings in force and relaxation summary.
    pub comparison: ComparisonSummary,
    /// Whether the latest gate is stale relative to current inputs, baseline, contract, or policy.
    pub stale: bool,
    /// Explicit reasons why the latest gate is stale, when `stale` is `true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale_reasons: Vec<String>,
    /// Verification mode recorded by the latest gate (`default` or `strict`), if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<VerificationMode>,
    /// Provenance of contract, policy, and checker defaults recorded by the latest gate, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defaults: Option<DefaultsProvenance>,
    /// Tool provenance recorded by the latest gate, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolProvenance>,
    /// Who accepted what the latest gate shows, as its report names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decisions: Option<Decisions>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Concrete facts and independence summary derived from a unit's latest trusted gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitGateSummary {
    /// Discovered unit id.
    pub unit: String,
    /// Outcome of the latest trusted gate, or `None` if no trusted gate exists.
    pub gate_passed: Option<bool>,
    /// Total trusted gate runs recorded for this unit in the trusted log suffix.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub runs: u64,
    /// Total trusted forced (`--again`) gate runs recorded for this unit.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub forced_runs: u64,
    /// Timestamps of refused `--again` attempts under `ask` mode in the trusted log suffix.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rerun_refused_at: Vec<String>,
    /// Exact behavioral matches across evaluated points.
    pub outputs_matched: u64,
    /// Total evaluated points across arms (excluding `excluded` and `not-run`).
    pub outputs_total: u64,
    /// Points not run due to driver timeout or earlier failure.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub outputs_not_run: u64,
    /// Honest independence verdict derived from gate evidence.
    pub ran_independently: IndependenceVerdict,
    /// Concrete failing evidence when `ran_independently` is `no`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub independence_evidence: Vec<String>,
    /// Underlying evidence components, present when a trusted gate exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<GateComponents>,
}

/// Select a unit or the entire session for latest gate summary inspection.
#[derive(Debug, Clone, Default)]
pub struct GateSummaryRequest {
    /// `None` selects all discovered units.
    pub unit: Option<String>,
}

/// Latest gate summaries for one or more units in discovery order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateSummaryResponse {
    /// Per-unit latest gate summaries in discovery order.
    pub units: Vec<UnitGateSummary>,
}
