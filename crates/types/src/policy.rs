//! Gate policies (ADR-029): hidden selection counts and required checker checks.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::json::{self, canonical_json, is_digest, validate_plain};
use crate::scenario::is_name;
use crate::sides::{ComponentIdentity, is_extension_member};
use crate::value::safe_uint;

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

/// Defaults for sealed scenarios declared in a tool manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ToolSealedDefaults {
    /// The least sealed scenarios per batch. It counts only above the built-in minimum, except
    /// `0`, which turns Phase 2 off in `default` mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_size: Option<u64>,
    /// The least sealed scenarios per batch in `--strict` mode, when above the doubled minimum.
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

/// A tool-declared checker specification resolved with its component identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCheckerSpec {
    /// Checker name declared under the target's `checkers`.
    pub name: String,
    /// Evidence kind (`"differential"`, `"independence"`, or an `x-` extension kind).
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
/// `baseline-set`, `target-artifact`, `scenario-pool`, `host`, or `(file|lock|prepared|shared).<name>`).
pub fn is_binding_key(key: &str) -> bool {
    matches!(
        key,
        "manifest"
            | "contract"
            | "policy"
            | "baseline-set"
            | "target-artifact"
            | "scenario-pool"
            | "host"
    ) || ["file.", "lock.", "prepared.", "shared."]
        .iter()
        .any(|kind| key.strip_prefix(kind).is_some_and(is_name))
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

/// One required checker check in a [`GatePolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckPolicy {
    /// Evidence kind (`"differential"`, `"independence"`, or an `x-` extension kind).
    pub kind: String,
    /// Required checker, pinned by name and identity digest.
    pub checker: PinnedChecker,
    /// Required scenario coverage for the check.
    pub scenarios: CheckScenarios,
    /// Required binding keys the evidence item must carry.
    pub bound: Vec<String>,
}

/// Approved minimum of sealed scenarios (ADR-030).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SealedPolicy {
    /// The least sealed scenarios per batch; `--strict` doubles it. `0` turns Phase 2 off in
    /// every mode.
    pub batch_size: u64,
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

/// A validated gate policy document (ADR-029).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatePolicy {
    /// The opaque unit id.
    pub unit: String,
    /// Revision number (`0` for the implicit policy; positive for approved documents).
    pub revision: u64,
    /// Number of scenarios hidden from the visible pool (`0` when omitted).
    pub hidden_count: u64,
    /// Optional sealed scenario draw policy.
    pub sealed: Option<SealedPolicy>,
    /// Required checker checks keyed by check name.
    pub checks: BTreeMap<String, CheckPolicy>,
    /// Optional gate environment requirement (`local` or `separate`).
    pub environment: Option<GateEnvironment>,
    /// Optional copy-scan policy configuration.
    pub copy_scan: Option<CopyScanPolicy>,
    canonical: Option<String>,
}

impl GatePolicy {
    /// The implicit gate policy used when a unit has no approved policy (`hidden_count = 0`, no checks).
    pub fn implicit(unit: impl Into<String>) -> Self {
        Self {
            unit: unit.into(),
            revision: 0,
            hidden_count: 0,
            sealed: None,
            checks: BTreeMap::new(),
            environment: None,
            copy_scan: None,
            canonical: None,
        }
    }

    /// Whether this is the implicit policy rather than an approved document.
    pub fn is_implicit(&self) -> bool {
        self.canonical.is_none()
    }

    /// Canonical document text (empty for the implicit policy).
    pub fn to_canonical(&self) -> &str {
        self.canonical.as_deref().unwrap_or("")
    }

    /// Digest of the canonical document, metadata included; absent for the implicit policy.
    pub fn digest(&self) -> Option<String> {
        self.canonical.as_deref().map(json::digest)
    }

    /// Parse and strictly validate a gate policy JSON document against `schemas/policy.schema.json`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let json = json::parse_strict(text).map_err(|err| err.to_string())?;
        Self::from_json(&json)
    }

    /// Validate a parsed JSON value as a gate policy document.
    pub fn from_json(json: &Json) -> Result<Self, String> {
        validate_plain(json)?;
        let members = json
            .as_object()
            .ok_or_else(|| "gate policy must be a JSON object".to_owned())?;
        for name in members.keys() {
            if !matches!(
                name.as_str(),
                "schema"
                    | "unit"
                    | "revision"
                    | "hidden_count"
                    | "sealed"
                    | "checks"
                    | "environment"
                    | "copy_scan"
            ) && !is_extension_member(name)
            {
                return Err(format!("unexpected gate policy member {name:?}"));
            }
        }
        if members.get("schema").and_then(Json::as_str) != Some(POLICY_SCHEMA) {
            return Err("schema must be urn:ata-protocol:schema:policy:1".into());
        }
        let unit = members
            .get("unit")
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "unit must be a non-empty string".to_owned())?;
        let revision = members
            .get("revision")
            .and_then(safe_uint)
            .filter(|&n| n >= 1)
            .ok_or_else(|| "revision must be a positive safe integer".to_owned())?;
        let hidden_count = match members.get("hidden_count") {
            None => 0,
            Some(value) => safe_uint(value)
                .ok_or_else(|| "hidden_count must be a nonnegative safe integer".to_owned())?,
        };
        let sealed = members
            .get("sealed")
            .map(parse_sealed)
            .transpose()
            .map_err(|reason| format!("sealed: {reason}"))?;
        let mut checks = BTreeMap::new();
        if let Some(raw_checks) = members.get("checks") {
            let map = raw_checks
                .as_object()
                .ok_or_else(|| "checks must be an object".to_owned())?;
            for (name, value) in map {
                if !is_name(name) {
                    return Err(format!("invalid check name {name:?}"));
                }
                let check =
                    parse_check(value).map_err(|reason| format!("checks.{name}: {reason}"))?;
                checks.insert(name.clone(), check);
            }
        }
        let environment = match members.get("environment") {
            None => None,
            Some(value) => match value.as_str() {
                Some("local") => Some(GateEnvironment::Local),
                Some("separate") => Some(GateEnvironment::Separate),
                _ => return Err("environment must be \"local\" or \"separate\"".into()),
            },
        };
        let copy_scan = members
            .get("copy_scan")
            .map(parse_copy_scan)
            .transpose()
            .map_err(|reason| format!("copy_scan: {reason}"))?;
        let canonical = canonical_json(json)?;
        Ok(Self {
            unit: unit.to_owned(),
            revision,
            hidden_count,
            sealed,
            checks,
            environment,
            copy_scan,
            canonical: Some(canonical),
        })
    }
}

fn parse_copy_scan(json: &Json) -> Result<CopyScanPolicy, String> {
    let members = json
        .as_object()
        .ok_or_else(|| "must be an object".to_owned())?;
    for name in members.keys() {
        if name != "ignore" && !is_extension_member(name) {
            return Err(format!("unexpected member {name:?}"));
        }
    }
    let mut ignore = Vec::new();
    if let Some(raw_ignore) = members.get("ignore") {
        let items = raw_ignore
            .as_array()
            .ok_or_else(|| "ignore must be an array of strings".to_owned())?;
        let mut seen = BTreeSet::new();
        for item in items {
            let entry = item
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "ignore entries must be non-empty strings".to_owned())?;
            if !seen.insert(entry) {
                return Err(format!("duplicate ignore entry {entry:?}"));
            }
            ignore.push(entry.to_owned());
        }
    }
    Ok(CopyScanPolicy { ignore })
}

fn parse_sealed(json: &Json) -> Result<SealedPolicy, String> {
    let members = json
        .as_object()
        .ok_or_else(|| "must be an object".to_owned())?;
    for name in members.keys() {
        if name != "batch_size" && !is_extension_member(name) {
            return Err(format!("unexpected member {name:?}"));
        }
    }
    let batch_size = members
        .get("batch_size")
        .and_then(safe_uint)
        .ok_or_else(|| "batch_size must be a nonnegative safe integer".to_owned())?;
    Ok(SealedPolicy { batch_size })
}

fn parse_check(json: &Json) -> Result<CheckPolicy, String> {
    let members = json
        .as_object()
        .ok_or_else(|| "check policy must be an object".to_owned())?;
    for name in members.keys() {
        if !matches!(name.as_str(), "kind" | "checker" | "scenarios" | "bound")
            && !is_extension_member(name)
        {
            return Err(format!("unexpected check member {name:?}"));
        }
    }
    let kind = members
        .get("kind")
        .and_then(Json::as_str)
        .filter(|k| *k == "differential" || *k == "independence" || is_extension_member(k))
        .ok_or_else(|| {
            "kind must be \"differential\", \"independence\", or an x- extension name".to_owned()
        })?;
    let checker = members
        .get("checker")
        .ok_or_else(|| "missing checker".to_owned())
        .and_then(parse_checker)
        .map_err(|reason| format!("checker: {reason}"))?;
    let scenarios = match members.get("scenarios") {
        Some(Json::String(s)) if s == "selection" => CheckScenarios::Selection,
        Some(Json::Array(items)) if !items.is_empty() => {
            let mut ids = Vec::with_capacity(items.len());
            let mut seen = BTreeSet::new();
            for item in items {
                let id = item
                    .as_str()
                    .filter(|s| is_digest(s))
                    .ok_or_else(|| "scenarios entries must be sha256 digests".to_owned())?;
                if !seen.insert(id) {
                    return Err(format!("duplicate scenario id {id:?}"));
                }
                ids.push(id.to_owned());
            }
            CheckScenarios::Explicit(ids)
        }
        _ => {
            return Err(
                "scenarios must be \"selection\" or a non-empty array of unique sha256 digests"
                    .into(),
            );
        }
    };
    let raw_bound = members
        .get("bound")
        .and_then(Json::as_array)
        .ok_or_else(|| "bound must be an array of binding keys".to_owned())?;
    let mut bound = Vec::with_capacity(raw_bound.len());
    let mut seen_bound = BTreeSet::new();
    for item in raw_bound {
        let key = item
            .as_str()
            .filter(|k| is_binding_key(k))
            .ok_or_else(|| format!("invalid binding key {item}"))?;
        if !seen_bound.insert(key) {
            return Err(format!("duplicate binding key {key:?}"));
        }
        bound.push(key.to_owned());
    }
    Ok(CheckPolicy {
        kind: kind.to_owned(),
        checker,
        scenarios,
        bound,
    })
}

fn parse_checker(json: &Json) -> Result<PinnedChecker, String> {
    let members = json
        .as_object()
        .ok_or_else(|| "must be an object with name and digest".to_owned())?;
    for name in members.keys() {
        if !matches!(name.as_str(), "name" | "digest") && !is_extension_member(name) {
            return Err(format!("unexpected member {name:?}"));
        }
    }
    let name = members
        .get("name")
        .and_then(Json::as_str)
        .filter(|v| is_name(v))
        .ok_or_else(|| "name must be a valid component name".to_owned())?;
    let digest = members
        .get("digest")
        .and_then(Json::as_str)
        .filter(|d| is_digest(d))
        .ok_or_else(|| "digest must be a sha256 digest".to_owned())?;
    Ok(PinnedChecker {
        name: name.to_owned(),
        digest: digest.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema_validator() -> jsonschema::Validator {
        let schema: Json =
            serde_json::from_str(include_str!("../../../schemas/policy.schema.json")).unwrap();
        jsonschema::options().build(&schema).unwrap()
    }

    fn digest(ch: char) -> String {
        format!("sha256:{}", ch.to_string().repeat(64))
    }

    fn pin(name: &str) -> Json {
        json!({"name": name, "digest": digest('f')})
    }

    #[test]
    fn implicit_policy_defaults_are_empty() {
        let policy = GatePolicy::implicit("calc");
        assert!(policy.is_implicit());
        assert_eq!(policy.unit, "calc");
        assert_eq!(policy.revision, 0);
        assert_eq!(policy.hidden_count, 0);
        assert!(policy.checks.is_empty());
        assert_eq!(policy.to_canonical(), "");
        assert_eq!(policy.digest(), None);
    }

    #[test]
    fn valid_policies_match_schema_and_canonicalize() {
        let validator = schema_validator();
        let minimal = json!({
            "schema": POLICY_SCHEMA,
            "unit": "calc",
            "revision": 1
        });
        assert!(validator.is_valid(&minimal));
        let parsed = GatePolicy::parse(&minimal.to_string()).unwrap();
        assert!(!parsed.is_implicit());
        assert_eq!(parsed.unit, "calc");
        assert_eq!(parsed.revision, 1);
        assert_eq!(parsed.hidden_count, 0);
        assert!(parsed.checks.is_empty());
        assert_eq!(parsed.digest(), Some(json::digest(parsed.to_canonical())));

        let full = json!({
            "schema": POLICY_SCHEMA,
            "unit": "calc",
            "revision": 2,
            "hidden_count": 3,
            "sealed": {
                "batch_size": 5,
                "x-note": "custom"
            },
            "environment": "separate",
            "copy_scan": {
                "ignore": ["generated/", "vendor/helper.rs"],
                "x-note": "allowlist"
            },
            "checks": {
                "diff": {
                    "kind": "differential",
                    "checker": pin("external-diff"),
                    "scenarios": "selection",
                    "bound": ["policy", "baseline-set", "prepared.target", "file.src", "lock.cargo"],
                    "x-note": "required"
                },
                "custom": {
                    "kind": "x-fuzz",
                    "checker": pin("fuzzer.v1"),
                    "scenarios": [digest('a'), digest('b')],
                    "bound": ["manifest", "contract", "target-artifact", "scenario-pool"]
                }
            },
            "x-owner": "team-a"
        });
        assert!(validator.is_valid(&full));
        let parsed = GatePolicy::parse(&full.to_string()).unwrap();
        assert_eq!(parsed.hidden_count, 3);
        assert_eq!(parsed.sealed, Some(SealedPolicy { batch_size: 5 }));
        assert_eq!(parsed.environment, Some(GateEnvironment::Separate));
        assert_eq!(
            parsed.copy_scan,
            Some(CopyScanPolicy {
                ignore: vec!["generated/".into(), "vendor/helper.rs".into()],
            })
        );
        assert_eq!(parsed.checks.len(), 2);
        assert_eq!(parsed.checks["diff"].scenarios, CheckScenarios::Selection);
        assert_eq!(
            parsed.checks["diff"].checker,
            PinnedChecker {
                name: "external-diff".into(),
                digest: digest('f')
            }
        );
        assert_eq!(
            parsed.checks["custom"].scenarios,
            CheckScenarios::Explicit(vec![digest('a'), digest('b')])
        );
    }

    #[test]
    fn invalid_policies_are_rejected_by_parser_and_schema() {
        let validator = schema_validator();
        let bad_cases = [
            json!({"schema": "urn:ata-protocol:schema:policy:0", "unit": "u", "revision": 1}),
            json!({"schema": POLICY_SCHEMA, "unit": "", "revision": 1}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 0}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": -1}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "hidden_count": -1}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "extra": true}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"BadName": {
                "kind": "differential", "checker": pin("v"), "scenarios": "selection", "bound": []
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"c": {
                "kind": "unknown", "checker": pin("v"), "scenarios": "selection", "bound": []
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"c": {
                "kind": "differential", "checker": pin("BadChecker"), "scenarios": "selection", "bound": []
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"c": {
                "kind": "differential", "checker": pin("v"), "scenarios": [], "bound": []
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"c": {
                "kind": "differential", "checker": pin("v"), "scenarios": [digest('a'), digest('a')], "bound": []
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"c": {
                "kind": "differential", "checker": pin("v"), "scenarios": ["not-a-digest"], "bound": []
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"c": {
                "kind": "differential", "checker": pin("v"), "scenarios": "selection", "bound": ["unknown-key"]
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"c": {
                "kind": "differential", "checker": pin("v"), "scenarios": "selection", "bound": ["policy", "policy"]
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"c": {
                "kind": "differential", "checker": pin("v"), "scenarios": "selection", "bound": [], "extra": 1
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"c": {
                "kind": "differential", "checker": "v", "scenarios": "selection", "bound": []
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"c": {
                "kind": "differential", "checker": {"name": "v"}, "scenarios": "selection", "bound": []
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"c": {
                "kind": "differential", "checker": {"name": "v", "digest": "sha256:ab"},
                "scenarios": "selection", "bound": []
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "checks": {"c": {
                "kind": "differential", "checker": {"name": "v", "digest": digest('f'), "version": "1"},
                "scenarios": "selection", "bound": []
            }}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "sealed": {}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "sealed": {"batch_size": -1}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "sealed": {"batch_size": 1, "extra": true}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "sealed": 5}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "environment": "remote"}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "environment": true}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "copy_scan": "off"}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "copy_scan": {"extra": true}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "copy_scan": {"ignore": "a"}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "copy_scan": {"ignore": [""]}}),
            json!({"schema": POLICY_SCHEMA, "unit": "u", "revision": 1, "copy_scan": {"ignore": ["a", "a"]}}),
        ];
        for case in bad_cases {
            assert!(!validator.is_valid(&case), "schema accepted invalid {case}");
            assert!(
                GatePolicy::parse(&case.to_string()).is_err(),
                "parser accepted invalid {case}"
            );
        }

        // Duplicate JSON keys rejected by strict parser.
        let dup =
            r#"{"schema":"urn:ata-protocol:schema:policy:1","unit":"u","revision":1,"revision":2}"#;
        assert!(GatePolicy::parse(dup).is_err());

        // Unsafe integer rejected.
        let huge = r#"{"schema":"urn:ata-protocol:schema:policy:1","unit":"u","revision":9007199254740992}"#;
        assert!(GatePolicy::parse(huge).is_err());
    }

    #[test]
    fn tool_policy_defaults_merge_and_helpers() {
        let empty = ToolPolicyDefaults::default();
        assert!(empty.is_empty());
        assert!(empty.copy_scan_enabled());
        assert!(empty.copy_scan_ignore().is_empty());

        let target = ToolPolicyDefaults {
            hidden_count: Some(2),
            sealed: Some(ToolSealedDefaults {
                batch_size: Some(8),
                strict_batch_size: Some(25),
            }),
            copy_scan: Some(ToolCopyScanDefaults {
                enabled: Some(true),
                ignore: Some(vec!["gen/".into()]),
            }),
        };
        let combo = ToolPolicyDefaults {
            hidden_count: None,
            sealed: Some(ToolSealedDefaults {
                batch_size: Some(12),
                strict_batch_size: None,
            }),
            copy_scan: Some(ToolCopyScanDefaults {
                enabled: Some(false),
                ignore: None,
            }),
        };
        let merged = target.merge_override(&combo);
        assert!(!merged.is_empty());
        assert_eq!(merged.hidden_count, Some(2));
        assert_eq!(
            merged.sealed,
            Some(ToolSealedDefaults {
                batch_size: Some(12),
                strict_batch_size: Some(25),
            })
        );
        assert!(!merged.copy_scan_enabled());
        assert_eq!(merged.copy_scan_ignore(), &["gen/".to_owned()]);

        let spec = ToolCheckerSpec {
            name: "no-orig".into(),
            kind: "independence".into(),
            optional: true,
            scenarios: CheckScenarios::Selection,
            bound: vec!["target-artifact".into(), "host".into()],
            identity: ComponentIdentity {
                name: "no-orig".into(),
                version: "1.0.0".into(),
                digest: digest('b'),
            },
        };
        let check = spec.to_check_policy();
        assert_eq!(check.kind, "independence");
        assert_eq!(check.checker.name, "no-orig");
        assert_eq!(check.checker.digest, digest('b'));
        assert_eq!(check.bound, vec!["target-artifact", "host"]);

        let policy_with_independence_and_host = json!({
            "schema": POLICY_SCHEMA,
            "unit": "calc",
            "revision": 1,
            "checks": {
                "no-orig": {
                    "kind": "independence",
                    "checker": pin("no-orig"),
                    "scenarios": "selection",
                    "bound": ["target-artifact", "host"]
                }
            }
        });
        let parsed = GatePolicy::parse(&policy_with_independence_and_host.to_string()).unwrap();
        assert_eq!(parsed.checks["no-orig"].kind, "independence");
        assert_eq!(
            parsed.checks["no-orig"].bound,
            vec!["target-artifact", "host"]
        );

        assert_eq!(VerificationMode::default().as_str(), "default");
        assert_eq!(VerificationMode::Strict.as_str(), "strict");
        assert_eq!(DefaultsSource::Approved.as_str(), "approved");
        assert_eq!(DefaultsSource::Tool.as_str(), "tool");
        assert_eq!(DefaultsSource::Default.as_str(), "default");
        assert_eq!(CheckersSource::Mixed.as_str(), "mixed");
        assert_eq!(CheckersSource::None.as_str(), "none");
    }
}
