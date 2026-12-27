//! The `textkit-pyo3` tool: target binding, installed-tool search, `prepare` bindings,
//! failed init, the agent-channel runtime handle, and external checkers in the gate.

use std::{
    fs,
    path::{Path, PathBuf},
};

use ata_host::MANIFEST_FILE;
use ata_runtime::{InitOptions, Runtime, RuntimeConfig, ToolSource, open_agent};
use ata_types::{
    api::{
        AgentKernelApi as _, DecideRequest, ErrorCode, ProposalRequest, ProposeContractRequest,
        RecordRequest, StatusRequest, UnitStatus,
    },
    json::{canonical_json, digest, parse_strict, serde_json::json},
    scenario::Scenario,
    sides::TargetSide as _,
};

use crate::{
    CHECKER_SCRIPT_OK, Fixture, TARGET, TOOL, approve_policy, install_checker_fixture,
    target_checker_pin, unit,
};

#[test]
fn textkit_tool_refuses_go_and_gates_python_target() {
    let rejected = Fixture::new();
    rejected.install_tool(false);
    let Err(err) = rejected.init(Some("go")) else {
        panic!("an undeclared target bound");
    };
    assert_eq!(err.code, ErrorCode::SideFailure);
    assert!(
        err.message
            .contains("target \"go\" is not declared; declared targets: rust-pyo3"),
        "{}",
        err.message
    );

    let python = Fixture::new();
    python.install_tool(true);
    python.run();
}

#[cfg(target_os = "linux")]
#[test]
fn textkit_tool_binds_an_available_native_target() {
    use std::env;

    use ata_types::compare::Status;

    use crate::copy_files;

    const NATIVE_FILES: [&str; 2] = ["__init__.py", "_native.abi3.so"];

    // A locally built PyO3 `textkit_rs` package (rust-anything 47d5302's target implementation); CI has none.
    let package = env::var_os("ATA_TEXTKIT_NATIVE").map(PathBuf::from);
    let Some(package) =
        package.filter(|path| NATIVE_FILES.iter().all(|name| path.join(name).is_file()))
    else {
        eprintln!(
            "skipping native textkit target: set ATA_TEXTKIT_NATIVE to a built textkit_rs package"
        );
        return;
    };
    let native = Fixture::new();
    native.install_tool(false);
    copy_files(
        &package,
        &native.workspace.join("python/textkit_rs"),
        &NATIVE_FILES,
    );
    let original_revision = native.run();
    // Modify only the copy; an ELF shared object tolerates trailing bytes.
    use std::io::Write as _;
    fs::OpenOptions::new()
        .append(true)
        .open(native.workspace.join("python/textkit_rs/_native.abi3.so"))
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    let changed = native.open().api().compare(unit("textkit")).unwrap();
    assert_ne!(changed.target_revision, original_revision);
    assert!(
        changed
            .comparison
            .points
            .iter()
            .all(|point| point.verdict() == Status::Match)
    );
}

#[test]
fn installed_tool_search_preserves_root_and_named_directory_order() {
    let fixture = Fixture::new();
    fixture.install_tool(false);
    let earlier = fixture._temp.path().join("earlier");
    let named = earlier.join(TOOL);
    fs::create_dir_all(&named).unwrap();
    fs::write(named.join(MANIFEST_FILE), "{}").unwrap();
    let direct_tool = fixture.tools.join(TOOL);
    fs::copy(direct_tool.join(MANIFEST_FILE), earlier.join(MANIFEST_FILE)).unwrap();
    let options = InitOptions {
        tool: ToolSource::Installed(TOOL.into()),
        source: None,
        target: None,
        workspace: "migrated".into(),
        snapshot: false,
    };
    for roots in [
        vec![earlier, direct_tool.clone()],
        vec![named, direct_tool.clone()],
    ] {
        let Err(err) = Runtime::init(
            fixture.root.clone(),
            options.clone(),
            RuntimeConfig {
                tool_roots: roots,
                allow_direct: true,
                key_dir: Some(fixture.key.clone()),
                authority_dir: None,
                separate: false,
                check_budget: std::time::Duration::ZERO,
            },
        ) else {
            panic!("a later tool overrode the first named manifest");
        };
        assert!(err.message.contains("missing"), "{}", err.message);
    }
    assert!(
        Runtime::init(
            fixture.root.clone(),
            options.clone(),
            RuntimeConfig {
                tool_roots: vec![direct_tool.clone()],
                allow_direct: false,
                key_dir: Some(fixture.key.clone()),
                authority_dir: None,
                separate: false,
                check_budget: std::time::Duration::ZERO,
            },
        )
        .is_err()
    );
    assert!(
        Runtime::init(
            fixture.root.clone(),
            options,
            RuntimeConfig {
                tool_roots: vec![direct_tool],
                allow_direct: true,
                key_dir: Some(fixture.key.clone()),
                authority_dir: None,
                separate: false,
                check_budget: std::time::Duration::ZERO,
            },
        )
        .is_ok()
    );
}

fn native_filenames() -> Vec<String> {
    let result = std::process::Command::new("python3")
        .args(["-c", "from importlib.machinery import EXTENSION_SUFFIXES; print(*EXTENSION_SUFFIXES, sep='\\n')"])
        .output()
        .unwrap();
    assert!(result.status.success());
    String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|suffix| format!("_native{suffix}"))
        .collect()
}

#[test]
fn textkit_prepare_binds_package_files_and_refuses_ambiguous_native() {
    let fixture = Fixture::new();
    fixture.install_tool(false);
    let package = fixture.workspace.join("python/textkit_rs");
    fs::create_dir_all(package.join("helpers")).unwrap();
    fs::create_dir_all(package.join("__pycache__")).unwrap();
    let native = native_filenames();
    fs::write(package.join("__init__.py"), []).unwrap();
    fs::write(package.join(&native[0]), []).unwrap();
    let helper = package.join("helpers/value.py");
    fs::write(&helper, b"value = 1\n").unwrap();
    let cache = package.join("__pycache__/value.pyc");
    fs::write(&cache, b"cache").unwrap();

    let mut runtime = fixture.init(Some(TARGET)).unwrap();
    runtime.api().discover().unwrap();
    let mut paths = runtime.api().files(unit("textkit")).unwrap().files;
    paths.sort();
    assert_eq!(
        paths,
        [
            "python/textkit_rs/__init__.py".into(),
            format!("python/textkit_rs/{}", native[0]),
            "python/textkit_rs/helpers/value.py".into(),
        ]
    );

    let mut target = fixture.target();
    let initial = target.prepare("textkit".into()).unwrap();
    fs::write(cache, b"updated cache").unwrap();
    assert_eq!(initial, target.revision("textkit".into()).unwrap());
    fs::write(&helper, b"value = 2\n").unwrap();
    assert_ne!(initial, target.revision("textkit".into()).unwrap());
    let err = target
        .run("textkit".into(), initial, Vec::new())
        .unwrap_err();
    assert_eq!(err.message, "target revision changed after prepare");

    let pool = fixture.tools.join(TOOL).join("small.jsonl");
    let moved_pool = pool.with_extension("bak");
    fs::rename(&pool, &moved_pool).unwrap();
    let err = target.revision("textkit".into()).unwrap_err();
    assert!(
        err.message.contains("small.jsonl") && err.message.contains("missing"),
        "{}",
        err.message
    );
    fs::rename(moved_pool, pool).unwrap();

    #[cfg(unix)]
    {
        let within = fixture.workspace.join("value.py");
        fs::rename(&helper, &within).unwrap();
        let current = target.revision("textkit".into()).unwrap();
        std::os::unix::fs::symlink(&within, &helper).unwrap();
        assert_ne!(target.revision("textkit".into()).unwrap(), current);

        let external = fixture.root.join("external.py");
        fs::rename(within, &external).unwrap();
        fs::remove_file(&helper).unwrap();
        std::os::unix::fs::symlink(external, &helper).unwrap();
        let err = target.revision("textkit".into()).unwrap_err();
        assert!(
            err.message
                .contains("escapes the workspace: python/textkit_rs/helpers/value.py"),
            "{}",
            err.message
        );
        fs::remove_file(&helper).unwrap();
    }

    fs::write(package.join(&native[1]), []).unwrap();
    let err = runtime.api().files(unit("textkit")).unwrap_err();
    assert_eq!(err.code, ErrorCode::SideFailure);
    for expected in ["ambiguous_native", &native[0], &native[1]] {
        assert!(err.message.contains(expected), "{}", err.message);
    }
}

#[test]
fn failed_init_does_not_create_state_directory() {
    let fixture = Fixture::new();
    assert!(!fixture.root.join(".ata").exists());

    assert_eq!(
        Runtime::init(
            fixture.root.clone(),
            InitOptions {
                tool: ToolSource::Installed(TOOL.into()),
                source: None,
                target: None,
                workspace: ".ata/migrated".into(),
                snapshot: false,
            },
            fixture.config(),
        )
        .err()
        .unwrap()
        .code,
        ErrorCode::InvalidRequest
    );
    assert!(!fixture.root.join(".ata").exists());

    assert_eq!(
        Runtime::init(
            fixture.root.clone(),
            InitOptions {
                tool: ToolSource::Installed("missing-tool".into()),
                source: None,
                target: None,
                workspace: "migrated".into(),
                snapshot: false,
            },
            fixture.config(),
        )
        .err()
        .unwrap()
        .code,
        ErrorCode::SideFailure
    );
    assert!(!fixture.root.join(".ata").exists());
}

#[test]
fn open_agent_works_while_a_proposal_waits_and_refuses_decisions() {
    let fixture = Fixture::new();
    fixture.install_tool(false);
    let mut runtime = fixture.runtime();
    runtime.api().record(RecordRequest { units: None }).unwrap();

    let baseline = runtime.api().baseline(unit("textkit")).unwrap();
    let sid = baseline.scenarios[0].scenario_id.clone();
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "textkit",
        "revision": 1,
        "compare": {"key_order": true, "messages": true},
        "rules": {
            "allow": {
                "category": "may-differ",
                "selector": {"scenario": sid, "path": "after-call:$.result.ok"}
            }
        }
    });
    runtime
        .api()
        .propose_contract(ProposeContractRequest {
            unit: "textkit".into(),
            contract: contract.to_string(),
            reason: "allow a difference".into(),
        })
        .unwrap();

    drop(runtime);

    let mut agent = open_agent(fixture.root.clone(), fixture.config()).unwrap();
    agent.agent_discover().unwrap();
    agent
        .agent_record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let gate = agent.agent_gate(unit("textkit")).unwrap();
    // The gate ran under the rules in force and lists what waits.
    assert_eq!(gate.decisions.undecided.len(), 1);
}

#[test]
fn a_unit_without_a_baseline_is_verified_by_its_approved_requirement() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let mut runtime = fixture.runtime();
    // Nothing is recorded: the unit stays `discovered`.
    let new_req = Scenario::from_body(json!({
        "steps": [{
            "action": "call",
            "input": {"$map": [["fn", "slugify"], ["args", ["brand-new"]]]}
        }],
        "points": {
            "after-call": {
                "after_step": 0,
                "components": ["result", "args_after", "stdout", "x-kwargs-after"]
            }
        }
    }))
    .unwrap();
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "textkit",
        "revision": 1,
        "compare": {"key_order": true, "messages": true},
        "new_requirement_scenarios": [new_req.to_json()],
        "rules": {
            "brand-new-req": {
                "category": "new-requirement",
                "selector": {"scenario": new_req.scenario_id, "path": "after-call:$"},
                "expected": {
                    "result": {"ok": "brand-new"},
                    "args_after": ["brand-new"],
                    "stdout": {"$bytes": ""},
                    "x-kwargs-after": {"$map": []}
                }
            }
        }
    });
    let request = ProposeContractRequest {
        unit: "textkit".into(),
        contract: contract.to_string(),
        reason: "zero-baseline requirement".into(),
    };
    let proposal = runtime.propose_contract(request).unwrap().proposal.id;
    let reviewed = runtime.api().proposal(ProposalRequest {
        proposal: proposal.clone(),
    });
    let decided = DecideRequest {
        proposal,
        proposal_digest: reviewed.unwrap().proposal_digest,
        approve: true,
    };
    runtime.api().decide(decided).unwrap();

    let compare = runtime.api().compare(unit("textkit")).unwrap();
    assert!(compare.baseline_digest.is_none());
    assert_eq!(compare.comparison.counts()["meets-requirement"], 1);

    let gate = runtime.api().gate(unit("textkit")).unwrap().event;
    assert!(gate.passed, "{:?}", gate.reasons);
    assert!(gate.baseline_digest.is_none());
    assert!(gate.original_revision.is_none());
    assert_eq!(gate.counts["meets-requirement"], 1);
    let status = runtime.api().status(StatusRequest { unit: None }).unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Verified);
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
    assert_eq!(gate.event.counts["match"], 5 + 30);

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
    assert_eq!(arms.len(), 3);
    assert_eq!(arms[0]["kind"], "visible");
    assert_eq!(arms[0]["counts"]["match"], 3);
    assert_eq!(arms[0]["points"].as_array().unwrap().len(), 3);
    assert_eq!(arms[1]["kind"], "hidden");
    assert_eq!(arms[1]["counts"]["match"], 2);
    assert_eq!(arms[1]["points"], json!([]));
    assert_eq!(arms[2]["kind"], "sealed");
    assert_eq!(arms[2]["counts"]["match"], 30);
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
