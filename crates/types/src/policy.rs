//! Gate policies (ADR-029): hidden selection counts and required checker checks.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::json::{self, canonical_json, is_digest, validate_plain};
use crate::scenario::is_name;
use crate::sides::is_extension_member;
use crate::value::safe_uint;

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

/// One required checker check in a [`GatePolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckPolicy {
    /// Evidence kind (`"differential"` or an `x-` extension kind).
    pub kind: String,
    /// Required checker, pinned by name and identity digest.
    pub checker: PinnedChecker,
    /// Required scenario coverage for the check.
    pub scenarios: CheckScenarios,
    /// Required binding keys the evidence item must carry.
    pub bound: Vec<String>,
}

/// Sealed scenario draw policy (ADR-030 / issue #74).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SealedPolicy {
    /// Number of unspent sealed scenarios drawn per gate (`0` disables Phase 2).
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
        .filter(|k| *k == "differential" || is_extension_member(k))
        .ok_or_else(|| "kind must be \"differential\" or an x- extension name".to_owned())?;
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
}
