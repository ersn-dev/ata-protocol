use super::*;
use crate::json;
use serde_json::Value as Json;
use serde_json::json;

fn schema_validator() -> jsonschema::Validator {
    let schema: Json =
        serde_json::from_str(include_str!("../../../../schemas/policy.schema.json")).unwrap();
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
    let huge =
        r#"{"schema":"urn:ata-protocol:schema:policy:1","unit":"u","revision":9007199254740992}"#;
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
        kind: "x-no-original-invocation".into(),
        optional: true,
        scenarios: CheckScenarios::Selection,
        bound: vec!["target-artifact".into()],
        identity: ComponentIdentity {
            name: "no-orig".into(),
            version: "1.0.0".into(),
            digest: digest('b'),
        },
    };
    let check = spec.to_check_policy();
    assert_eq!(check.kind, "x-no-original-invocation");
    assert_eq!(check.checker.name, "no-orig");
    assert_eq!(check.checker.digest, digest('b'));
    assert_eq!(check.bound, vec!["target-artifact"]);

    assert_eq!(VerificationMode::default().as_str(), "default");
    assert_eq!(VerificationMode::Strict.as_str(), "strict");
    assert_eq!(DefaultsSource::Approved.as_str(), "approved");
    assert_eq!(DefaultsSource::Tool.as_str(), "tool");
    assert_eq!(DefaultsSource::Default.as_str(), "default");
    assert_eq!(CheckersSource::Mixed.as_str(), "mixed");
    assert_eq!(CheckersSource::None.as_str(), "none");
}
