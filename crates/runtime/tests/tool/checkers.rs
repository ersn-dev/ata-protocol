//! External checkers: installation, policy pinning, and their effect on the gate.

use std::{
    fs,
    path::{Path, PathBuf},
};

use ata_host::MANIFEST_FILE;
use ata_runtime::Runtime;
use ata_types::{
    api::{
        DecideRequest, ErrorCode, ProposalRequest, ProposePolicyRequest, RecordRequest,
        StatusRequest, UnitStatus,
    },
    json::{canonical_json, digest, parse_strict, serde_json::json},
    sides::TargetSide as _,
};

use crate::fixture::*;

fn install_checker_fixture(fixture: &Fixture, script_body: &str, capture: Option<&Path>) {
    fixture.install_tool(true);
    let tool = fixture.tools.join(TOOL);
    let pool = fs::read_to_string(fixture.source_tool.join("pools/textkit.jsonl")).unwrap();
    let five = pool
        .split_terminator('\n')
        .take(5)
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(tool.join("small.jsonl"), five).unwrap();
    fs::write(tool.join("checker.py"), script_body).unwrap();

    let manifest_path = tool.join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    let target = &mut manifest["targets"][TARGET];
    target["files"]["checker"] = json!("checker.py");
    target["checkers"] = json!({
        "target-checker": {
            "version": "1.0.0",
            "command": ["python3", "checker.py"],
            "files": ["checker"],
            "inputs": {"artifacts": ["words"]},
            "slots": {
                "capture": capture.map(|p| p.to_str().unwrap()).unwrap_or("")
            }
        }
    });
    fs::write(manifest_path, canonical_json(&manifest).unwrap()).unwrap();
}

/// The installed `target-checker` checker pinned as a gate policy expects it.
fn target_checker_pin(fixture: &Fixture) -> ata_types::json::serde_json::Value {
    let identity = fixture.target().checkers().unwrap().remove(0);
    assert_eq!(identity.name, "target-checker");
    json!({"name": identity.name, "digest": identity.digest})
}

fn approve_policy(
    runtime: &mut Runtime,
    unit_id: &str,
    policy: &ata_types::json::serde_json::Value,
) -> String {
    let proposal = runtime
        .api()
        .propose_policy(ProposePolicyRequest {
            unit: unit_id.into(),
            policy: policy.to_string(),
            reason: "e2e hidden policy".into(),
        })
        .unwrap()
        .proposal;
    let digest_str = proposal.artifact().to_owned();
    let reviewed = runtime
        .api()
        .proposal(ProposalRequest {
            proposal: proposal.id.clone(),
        })
        .unwrap();
    runtime
        .api()
        .decide(DecideRequest {
            proposal: proposal.id,
            proposal_digest: reviewed.proposal_digest,
            approve: true,
        })
        .unwrap();
    digest_str
}

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_files(&path, files);
        } else if path.is_file() {
            files.push(path);
        }
    }
}

const CHECKER_SCRIPT_OK: &str = r#"
import json, pathlib, sys
req = json.load(sys.stdin)
cap = req["slots"].get("capture")
if cap:
    pathlib.Path(cap).write_text(json.dumps(req, sort_keys=True), encoding="utf-8")
print(json.dumps({"ok": {"claim": "target verified", "status": "pass"}}))
"#;

#[test]
fn hidden_and_configured_checker_pass_with_disk_level_secrecy() {
    let fixture = Fixture::new();
    let capture = fixture._temp.path().join("checker-request.json");
    install_checker_fixture(&fixture, CHECKER_SCRIPT_OK, Some(&capture));

    let mut runtime = fixture.runtime();
    let rec = runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let baseline_digest = rec.recorded[0].baseline_digest.clone();
    let baseline = runtime.api().baseline(unit("textkit")).unwrap();
    assert_eq!(baseline.scenarios.len(), 5);
    let mut all_ids: Vec<String> = baseline
        .scenarios
        .iter()
        .map(|s| s.scenario_id.clone())
        .collect();
    all_ids.sort();

    let policy = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "revision": 1,
        "hidden_count": 2,
        "checks": {
            "target-check": {
                "kind": "x-target-check",
                "checker": target_checker_pin(&fixture),
                "scenarios": "selection",
                "bound": ["manifest", "baseline-set", "prepared.words"]
            }
        }
    });
    let policy_digest = approve_policy(&mut runtime, "textkit", &policy);

    let gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(
        gate.event.policy_digest.as_deref(),
        Some(policy_digest.as_str())
    );
    assert_eq!(gate.event.counts["match"], 5);

    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Verified);
    assert_eq!(
        status.units[0].policy_digest.as_deref(),
        Some(policy_digest.as_str())
    );

    // Check checker received exact checker-request:0 with all 5 sorted scenario_ids and no arm membership.
    let captured = parse_strict(&fs::read_to_string(&capture).unwrap()).unwrap();
    assert_eq!(
        captured["schema"],
        "urn:ata-protocol:schema:checker-request:0"
    );
    assert_eq!(captured["check"], "target-check");
    assert_eq!(captured["kind"], "x-target-check");
    assert_eq!(captured["scenario_ids"], json!(all_ids));
    assert!(captured.get("arm").is_none());
    assert!(captured.get("hidden").is_none());
    assert_eq!(captured["bound"]["baseline-set"], baseline_digest);
    let manifest_bytes = fs::read(fixture.tools.join(TOOL).join(MANIFEST_FILE)).unwrap();
    let manifest_json = parse_strict(std::str::from_utf8(&manifest_bytes).unwrap()).unwrap();
    let manifest_digest = digest(canonical_json(&manifest_json).unwrap());
    assert_eq!(captured["bound"]["manifest"], manifest_digest);
    let words_bytes = fs::read(fixture.workspace.join("python/textkit/words.py")).unwrap();
    assert_eq!(captured["bound"]["prepared.words"], digest(words_bytes));
    assert_eq!(
        captured["bindings"]["artifacts"]["words"],
        fixture
            .workspace
            .join("python/textkit/words.py")
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
    assert!(captured["bindings"]["files"].get("checker").is_some());

    // Check public evidence report in .ata/objects/.
    let report_digest = gate.event.report_digest.as_deref().unwrap();
    let report_hex = &report_digest[7..];
    let public_report_text =
        fs::read_to_string(fixture.root.join(".ata/objects").join(report_hex)).unwrap();
    let public_report = parse_strict(&public_report_text).unwrap();
    assert_eq!(public_report["independence"]["hidden"]["status"], "used");
    let arms = public_report["arms"].as_array().unwrap();
    assert_eq!(arms.len(), 2);
    assert_eq!(arms[0]["kind"], "visible");
    assert_eq!(arms[0]["counts"]["match"], 3);
    assert_eq!(arms[0]["points"].as_array().unwrap().len(), 3);
    assert_eq!(arms[1]["kind"], "hidden");
    assert_eq!(arms[1]["counts"]["match"], 2);
    assert_eq!(arms[1]["points"], json!([]));
    let items = public_report["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["check"], "target-check");
    assert_eq!(items[0]["kind"], "x-target-check");
    assert_eq!(items[0]["checker"], captured["checker"]);
    assert_eq!(items[0]["bound"], captured["bound"]);
    assert_eq!(items[0]["status"], "pass");

    // Disk-level secrecy scan: read private bundle from external key_dir/.private/<scope>/gate-<report_hex>.
    let canonical_root = fixture.root.canonicalize().unwrap();
    let scope_hash = digest(canonical_root.as_os_str().as_encoded_bytes());
    let private_key = format!("gate-{report_hex}");
    let private_path = fixture
        .key
        .join(".private")
        .join(&scope_hash[7..])
        .join(&private_key);
    assert!(
        private_path.is_file(),
        "expected external private bundle at {}",
        private_path.display()
    );
    assert!(!private_path.starts_with(&canonical_root));
    let bundle = parse_strict(&fs::read_to_string(&private_path).unwrap()).unwrap();
    let hidden_ids: Vec<String> = bundle["hidden_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(hidden_ids.len(), 2);
    assert_eq!(
        bundle["full_report"]["arms"][1]["points"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&private_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Scan every file under <project>/.ata/ (excluding the baseline object itself).
    let baseline_obj_path = fixture
        .root
        .join(".ata/objects")
        .join(&baseline_digest[7..]);
    let mut ata_files = Vec::new();
    collect_files(&fixture.root.join(".ata"), &mut ata_files);
    assert!(!ata_files.is_empty());
    let key_dir_str = fixture.key.to_str().unwrap();
    for path in ata_files {
        if path == baseline_obj_path {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        for hidden_id in &hidden_ids {
            assert!(
                !text.contains(hidden_id),
                "hidden scenario_id {hidden_id} leaked into {}",
                path.display()
            );
        }
        assert!(
            !text.contains(".private"),
            "private path leaked into {}",
            path.display()
        );
        assert!(
            !text.contains(&private_key),
            "private key {private_key} leaked into {}",
            path.display()
        );
        assert!(
            !text.contains(key_dir_str),
            "key_dir leaked into {}",
            path.display()
        );
    }
}

#[test]
fn failing_external_check_rejects_matching_target() {
    let fixture = Fixture::new();
    install_checker_fixture(
        &fixture,
        r#"
import json, sys
sys.stdin.read()
print(json.dumps({"ok": {"claim": "lint check failed", "status": "fail"}}))
"#,
        None,
    );
    let mut runtime = fixture.runtime();
    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let policy = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "revision": 1,
        "hidden_count": 2,
        "checks": {
            "lint": {
                "kind": "x-lint",
                "checker": target_checker_pin(&fixture),
                "scenarios": "selection",
                "bound": ["manifest", "prepared.words"]
            }
        }
    });
    approve_policy(&mut runtime, "textkit", &policy);

    let gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(!gate.event.passed);
    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Recorded);
}

#[test]
fn passing_differential_external_check_never_clears_behavioral_mismatch() {
    let fixture = Fixture::new();
    install_checker_fixture(&fixture, CHECKER_SCRIPT_OK, None);
    let mut runtime = fixture.runtime();
    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let policy = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "revision": 1,
        "hidden_count": 1,
        "checks": {
            "ext-diff": {
                "kind": "differential",
                "checker": target_checker_pin(&fixture),
                "scenarios": "selection",
                "bound": ["manifest", "baseline-set"]
            }
        }
    });
    approve_policy(&mut runtime, "textkit", &policy);

    let words = fixture.workspace.join("python/textkit/words.py");
    let orig = fs::read_to_string(&words).unwrap();
    fs::write(
        &words,
        format!("{orig}\ndef slugify(*args, **kwargs):\n    return 'mismatch'\n"),
    )
    .unwrap();

    let gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(!gate.event.passed);
    let report_hex = &gate.event.report_digest.as_deref().unwrap()[7..];
    let report = parse_strict(
        &fs::read_to_string(fixture.root.join(".ata/objects").join(report_hex)).unwrap(),
    )
    .unwrap();
    assert_eq!(report["items"][0]["status"], "pass");
    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Recorded);
}

#[test]
fn invalid_checker_fails_gate_and_mutated_checker_invalidates_verified() {
    let fixture = Fixture::new();
    install_checker_fixture(
        &fixture,
        "import sys; sys.stdin.read(); print('{bad')\n",
        None,
    );
    let mut runtime = fixture.runtime();
    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let policy = |version: u64| {
        json!({
            "schema": "urn:ata-protocol:schema:policy:1",
            "unit": "textkit",
            "revision": version,
            "hidden_count": 2,
            "checks": {
                "target-check": {
                    "kind": "x-target-check",
                    "checker": target_checker_pin(&fixture),
                    "scenarios": "selection",
                    "bound": ["manifest", "prepared.words"]
                }
            }
        })
    };
    approve_policy(&mut runtime, "textkit", &policy(1));

    // Invalid checker output fails the gate cleanly.
    let failed_gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(!failed_gate.event.passed);
    let report_hex = &failed_gate.event.report_digest.as_deref().unwrap()[7..];
    let failed_report = parse_strict(
        &fs::read_to_string(fixture.root.join(".ata/objects").join(report_hex)).unwrap(),
    )
    .unwrap();
    assert_eq!(failed_report["items"][0]["status"], "not-run");

    // Replacing the checker after approval fails the gate without running it.
    let checker_path = fixture.tools.join(TOOL).join("checker.py");
    fs::write(&checker_path, CHECKER_SCRIPT_OK).unwrap();
    let swapped_gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(!swapped_gate.event.passed);
    assert!(
        swapped_gate
            .event
            .reasons
            .iter()
            .any(|r| r.starts_with("check \"target-check\" pins checker \"target-checker\" at ")),
        "{:?}",
        swapped_gate.event.reasons
    );

    // Approving the new checker identity passes the gate.
    approve_policy(&mut runtime, "textkit", &policy(2));
    let passed_gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(passed_gate.event.passed, "{:?}", passed_gate.event.reasons);
    assert_eq!(
        runtime
            .api()
            .status(StatusRequest {
                unit: Some("textkit".into()),
            })
            .unwrap()
            .units[0]
            .status,
        UnitStatus::Verified
    );

    let target = fixture.target();
    let before_digest = target.checkers().unwrap()[0].digest.clone();

    // Mutating the checker implementation file invalidates Verified and changes checker digest.
    fs::write(&checker_path, format!("{CHECKER_SCRIPT_OK}# modified\n")).unwrap();
    let after_digest = target.checkers().unwrap()[0].digest.clone();
    assert_ne!(before_digest, after_digest);
    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Recorded);
    assert!(
        status.units[0]
            .reasons
            .iter()
            .any(|r| r.contains("target revision changed since gate")),
        "{:?}",
        status.units[0].reasons
    );
}

#[test]
fn policy_update_invalidates_prior_passing_gate() {
    let fixture = Fixture::new();
    install_checker_fixture(&fixture, CHECKER_SCRIPT_OK, None);
    let mut runtime = fixture.runtime();
    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let v1 = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "revision": 1,
        "hidden_count": 2
    });
    approve_policy(&mut runtime, "textkit", &v1);
    assert!(runtime.api().gate(unit("textkit")).unwrap().event.passed);
    assert_eq!(
        runtime
            .api()
            .status(StatusRequest {
                unit: Some("textkit".into()),
            })
            .unwrap()
            .units[0]
            .status,
        UnitStatus::Verified
    );

    let v2 = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "revision": 2,
        "hidden_count": 1
    });
    approve_policy(&mut runtime, "textkit", &v2);
    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Recorded);
    assert!(
        status.units[0]
            .reasons
            .iter()
            .any(|r| r.contains("policy changed since gate")),
        "{:?}",
        status.units[0].reasons
    );
}

#[test]
fn editing_checker_command_after_approval_fails_gate() {
    let fixture = Fixture::new();
    install_checker_fixture(
        &fixture,
        r#"
import json, sys
sys.stdin.read()
print(json.dumps({"ok": {"claim": "lint check failed", "status": "fail"}}))
"#,
        None,
    );
    let mut runtime = fixture.runtime();
    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let policy = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "revision": 1,
        "checks": {
            "lint": {
                "kind": "x-lint",
                "checker": target_checker_pin(&fixture),
                "scenarios": "selection",
                "bound": ["prepared.words"]
            }
        }
    });
    approve_policy(&mut runtime, "textkit", &policy);
    assert!(!runtime.api().gate(unit("textkit")).unwrap().event.passed);
    drop(runtime);

    // Swap the approved command for one that always passes; its files stay untouched.
    let manifest_path = fixture.tools.join(TOOL).join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["targets"][TARGET]["checkers"]["target-checker"]["command"] = json!([
        "python3",
        "-c",
        "import sys; sys.stdin.read(); print('{\"ok\":{\"claim\":\"ok\",\"status\":\"pass\"}}')"
    ]);
    fs::write(&manifest_path, canonical_json(&manifest).unwrap()).unwrap();

    let mut runtime = fixture.open();
    let gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(!gate.event.passed);
    assert!(
        gate.event
            .reasons
            .iter()
            .any(|r| r.starts_with("check \"lint\" pins checker \"target-checker\" at ")),
        "{:?}",
        gate.event.reasons
    );
}

#[test]
fn runtime_checkers_and_context_expose_policy_accepted_identities() {
    // Zero-checker tool: Runtime::checkers() is empty and data.ata.checkers is omitted.
    let empty_fixture = Fixture::new();
    empty_fixture.install_tool(true);
    let mut empty_runtime = empty_fixture.runtime();
    assert!(empty_runtime.checkers().unwrap().is_empty());
    let empty_ctx = empty_runtime.context(unit("textkit")).unwrap();
    assert!(empty_ctx["data"]["ata"].get("checkers").is_none());
    drop(empty_runtime);

    // Tool with a declared checker: Runtime::checkers() and ata_context expose the exact
    // {name, version, digest} identity accepted by a gate policy.
    let fixture = Fixture::new();
    install_checker_fixture(&fixture, CHECKER_SCRIPT_OK, None);
    let mut runtime = fixture.runtime();
    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();

    let checkers = runtime.checkers().unwrap();
    assert_eq!(checkers.len(), 1);
    assert_eq!(checkers[0].name, "target-checker");
    assert_eq!(checkers[0].version, "1.0.0");
    assert!(checkers[0].digest.starts_with("sha256:"));

    let ctx = runtime.context(unit("textkit")).unwrap();
    assert_eq!(
        ctx["data"]["ata"]["checkers"],
        json!([{
            "name": checkers[0].name,
            "version": checkers[0].version,
            "digest": checkers[0].digest,
        }])
    );

    let from_ctx = &ctx["data"]["ata"]["checkers"][0];
    let policy = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "revision": 1,
        "checks": {
            "target-check": {
                "kind": "x-target-check",
                "checker": {
                    "name": from_ctx["name"],
                    "digest": from_ctx["digest"],
                },
                "scenarios": "selection",
                "bound": ["prepared.words"]
            }
        }
    });
    approve_policy(&mut runtime, "textkit", &policy);
    let gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);

    // If target.checkers() fails during context() (e.g., manifest edited on disk after load),
    // the error is sanitized rather than leaking raw manifest paths or diagnostics.
    let manifest_path = fixture.tools.join(TOOL).join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["version"] = json!("9.9.9");
    fs::write(&manifest_path, canonical_json(&manifest).unwrap()).unwrap();

    let err = runtime.context(unit("textkit")).unwrap_err();
    assert_eq!(err.code, ErrorCode::SideFailure);
    assert_eq!(
        err.message,
        "A tool operation failed. See the user-facing ATA diagnostics."
    );
}
