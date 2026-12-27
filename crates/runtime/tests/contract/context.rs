//! Agent context projection through `Runtime::context`, `context::envelope`/`merge`, and
//! the checker identities the context exposes.

use std::fs;

use ata_host::MANIFEST_FILE;
use ata_runtime::context;
use ata_types::{
    api::{
        AgentUnitState, DecideRequest, ErrorCode, ProposalRequest, ProposeContractRequest,
        RecordRequest, StatusRequest, UnitStatus,
    },
    compare::{CompareReport, Diff, DiffKind, Outcome as CompareOutcome, PointReport, Status},
    contract::Category,
    json::{canonical_json, parse_strict, serde_json::json},
    scenario::Scenario,
    state::{SESSION_SCHEMA, Session},
};

use crate::{
    CHECKER_SCRIPT_OK, Fixture, TARGET, TOOL, approve_policy, install_checker_fixture, unit,
};

#[test]
fn context_projects_latest_visible_findings_and_preserves_ata_fields() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let directory = fixture.tools.join(TOOL);
    let manifest_path = directory.join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["files"]["context"] = json!("context.py");
    manifest["operations"]["context"] = json!({"mode":"own", "command":["python3", "context.py"]});
    fs::write(manifest_path, canonical_json(&manifest).unwrap()).unwrap();
    fs::write(
        directory.join("context.py"),
        r#"
import json, sys
request = json.load(sys.stdin)
context = request['agent_context']
assert all(item['source'] == 'ata' for item in context['items'])
assert context['data'] == {'ata': context['data']['ata']}
print(json.dumps({'ok': {
    'items': [{'severity': 'error', 'category': 'hint', 'message': 'tool advice'}],
    'text': ['context fixture'],
    'data': {'ata': {'workspace': 'tool-local'}, 'ata_count': len(context['items'])},
}}))
"#,
    )
    .unwrap();
    let mut runtime = fixture.runtime();
    let discovered = runtime.context(unit("textkit")).unwrap();
    assert_eq!(discovered["status"], "discovered");
    assert_eq!(discovered["data"]["ata"], json!({"workspace":"migrated"}));
    assert_eq!(
        runtime.context(unit("unknown")).unwrap_err().code,
        ErrorCode::UnknownUnit
    );

    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    assert!(runtime.api().gate(unit("textkit")).unwrap().event.passed);
    let verified = runtime.context(unit("textkit")).unwrap();
    assert_eq!(verified["status"], "verified");
    assert_eq!(verified["data"]["ata"]["last_gate"], true);
    assert_eq!(
        verified["text"],
        json!([{"source":"tool:textkit-pyo3", "body":"context fixture"}])
    );

    let words = fixture.workspace.join("python/textkit/words.py");
    let original = fs::read_to_string(&words).unwrap();
    fs::write(
        &words,
        format!("{original}\ndef slugify(*args, **kwargs):\n    return 'context-target-edit'\n"),
    )
    .unwrap();
    runtime
        .api()
        .propose_contract(ProposeContractRequest {
            unit: "textkit".into(),
            contract: json!({
                "schema":"urn:ata-protocol:schema:contract:1", "unit":"textkit",
                "revision":1, "compare":{"key_order":true, "messages":true}, "rules":{},
            })
            .to_string(),
            reason: "wait for a decision".into(),
        })
        .unwrap();
    let changed = runtime.context(unit("textkit")).unwrap();
    let canonical = canonical_json(&changed).unwrap();
    assert_eq!(
        canonical_json(&runtime.context(unit("textkit")).unwrap()).unwrap(),
        canonical
    );
    assert!(!canonical.contains(fixture.root.to_str().unwrap()));
    assert_eq!(changed["status"], "recorded");
    assert_eq!(
        changed["data"]["ata"],
        json!({"workspace":"migrated", "last_gate":true})
    );
    let (tool, ata) = changed["items"].as_array().unwrap().split_last().unwrap();
    assert_eq!(tool["category"], "tool:textkit-pyo3/hint");
    assert_eq!(changed["data"]["tool:textkit-pyo3"]["ata_count"], ata.len());
    assert!(
        ata.iter().any(|item| {
            item["source"] == "ata"
                && item["category"] == "ata/mismatch"
                && item["location"]["path"] == "after-call:$.result.ok"
                && item["evidence"][0]["kind"] == "baseline"
                && item["evidence"][1]
                    == json!({"kind":"target", "value":"\"context-target-edit\""})
        }),
        "{canonical}"
    );

    fs::remove_file(words).unwrap();
    let stale = runtime.context(unit("textkit")).unwrap();
    assert_eq!(stale["items"][0]["category"], "ata/stale");
    assert!(!canonical_json(&stale).unwrap().contains("words.py"));
}

#[test]
fn context_envelope_projects_may_differ_and_new_requirement_without_leaks() {
    let session = Session {
        schema: SESSION_SCHEMA.into(),
        project_id: "0".repeat(32),
        tool: Some("p".into()),
        manifest: None,
        source: None,
        target: "target".into(),
        workspace: "migrated".into(),
        snapshot: Some(true),
    };
    let state = AgentUnitState {
        unit: "calc".into(),
        source: "python".into(),
        status: UnitStatus::Recorded,
        reasons: Vec::new(),
        decisions: Default::default(),
        requires_human: false,
        next_command: None,
        last_gate: Some(false),
    };
    let report = CompareReport {
        arm_kind: "visible".into(),
        points: vec![
            PointReport {
                scenario_id: format!("sha256:{}", "1".repeat(64)),
                point: "after-call".into(),
                outcomes: vec![
                    CompareOutcome {
                        accepted_by: None,
                        category: Category::MayDiffer,
                        rule_id: Some("note".into()),
                        path: Some("after-call:$.result.ok{\"note\"}".into()),
                        status: Status::DiffersAsAllowed,
                        expectation: None,
                        differences: vec![Diff {
                            path: "after-call:$.result.ok{\"note\"}".into(),
                            kind: DiffKind::Value,
                            expected: Some("\"old\"".into()),
                            actual: Some("\"new\"".into()),
                        }],
                    },
                    CompareOutcome {
                        category: Category::Preserve,
                        rule_id: None,
                        path: None,
                        status: Status::Match,
                        expectation: None,
                        differences: Vec::new(),
                        accepted_by: None,
                    },
                ],
                baseline_kind: None,
                baseline: None,
                target: None,
            },
            PointReport {
                scenario_id: format!("sha256:{}", "2".repeat(64)),
                point: "after-call".into(),
                outcomes: vec![CompareOutcome {
                    category: Category::MayDiffer,
                    rule_id: Some("note".into()),
                    path: Some("after-call:$.result.ok{\"note\"}".into()),
                    status: Status::Match,
                    expectation: None,
                    differences: Vec::new(),
                    accepted_by: None,
                }],
                baseline_kind: None,
                baseline: None,
                target: None,
            },
            PointReport {
                scenario_id: format!("sha256:{}", "3".repeat(64)),
                point: "after-call".into(),
                outcomes: vec![CompareOutcome {
                    category: Category::NewRequirement,
                    rule_id: Some("req-ok".into()),
                    path: Some("after-call:$".into()),
                    status: Status::MeetsRequirement,
                    expectation: Some(json!({"result": {"ok": 42}})),
                    differences: Vec::new(),
                    accepted_by: None,
                }],
                baseline_kind: None,
                baseline: None,
                target: None,
            },
            PointReport {
                scenario_id: format!("sha256:{}", "4".repeat(64)),
                point: "after-call".into(),
                outcomes: vec![CompareOutcome {
                    accepted_by: None,
                    category: Category::NewRequirement,
                    rule_id: Some("req-fail".into()),
                    path: Some("after-call:$".into()),
                    status: Status::Mismatch,
                    expectation: Some(json!({"result": {"ok": 42}})),
                    differences: vec![Diff {
                        path: "after-call:$.result.ok".into(),
                        kind: DiffKind::Value,
                        expected: Some("42".into()),
                        actual: Some("0".into()),
                    }],
                }],
                baseline_kind: None,
                baseline: None,
                target: None,
            },
        ],
        unexpected: Vec::new(),
        failures: vec![("hidden-id".into(), "secret internal failure".into())],
        unapplied: Vec::new(),
        warnings: vec!["internal warning".into()],
    };
    let envelope =
        context::envelope(session, "p".into(), state, Some(Ok(report)), Vec::new()).unwrap();
    let canonical = canonical_json(&envelope).unwrap();
    assert!(!canonical.contains("hidden-id"));
    assert!(!canonical.contains("secret internal failure"));
    assert!(!canonical.contains("internal warning"));

    let items = envelope["items"].as_array().unwrap();
    assert_eq!(items.len(), 4, "{canonical}");
    // Errors sort before info items; baseline-free new-requirement mismatch uses expectation role.
    assert_eq!(items[0]["id"], "ata:1");
    assert_eq!(items[0]["severity"], "error");
    assert_eq!(items[0]["category"], "ata/mismatch");
    assert_eq!(
        items[0]["contract"],
        json!({"category": "new-requirement", "result": "mismatch"})
    );
    assert_eq!(
        items[0]["evidence"],
        json!([{"kind": "expectation", "value": "42"}, {"kind": "target", "value": "0"}])
    );

    assert_eq!(items[1]["severity"], "info");
    assert_eq!(items[1]["category"], "ata/contract");
    assert_eq!(
        items[1]["contract"],
        json!({"category": "may-differ", "result": "differs-as-allowed"})
    );
    assert_eq!(
        items[1]["evidence"],
        json!([{"kind": "baseline", "value": "\"old\""}, {"kind": "target", "value": "\"new\""}])
    );

    assert_eq!(items[2]["severity"], "info");
    assert_eq!(items[2]["category"], "ata/contract");
    assert_eq!(
        items[2]["contract"],
        json!({"category": "may-differ", "result": "match"})
    );
    assert!(items[2].get("evidence").is_none());

    assert_eq!(items[3]["severity"], "info");
    assert_eq!(items[3]["category"], "ata/contract");
    assert_eq!(
        items[3]["contract"],
        json!({"category": "new-requirement", "result": "meets-requirement"})
    );
    assert_eq!(items[3]["location"]["path"], "after-call:$");
}

#[test]
fn context_projects_may_differ_and_baseline_free_new_requirement_end_to_end() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    // The target below differs on purpose for one text, which a made input can hold as well.
    let manifest_path = fixture.tools.join(TOOL).join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["targets"][TARGET]["policy"] = json!({"sealed": {"batch_size": 0}});
    fs::write(&manifest_path, canonical_json(&manifest).unwrap()).unwrap();
    let mut runtime = fixture.runtime();
    let record = runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let baseline_digest = record.recorded[0].baseline_digest.clone();
    let baseline = runtime.api().baseline(unit("textkit")).unwrap();
    let slugify_id = baseline.scenarios[0].scenario_id.clone();
    let chunk_match_id = baseline.scenarios[2].scenario_id.clone();

    let new_req = Scenario::from_body(json!({
        "steps": [{
            "action": "call",
            "input": {"$map": [["fn", "slugify"], ["args", ["new-req"]]]}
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
            "may-diff-slugify": {
                "category": "may-differ",
                "selector": {"scenario": slugify_id, "path": "after-call:$.result.ok"}
            },
            "may-diff-chunk": {
                "category": "may-differ",
                "selector": {"scenario": chunk_match_id, "path": "after-call:$.result.ok"}
            },
            "new-req": {
                "category": "new-requirement",
                "selector": {"scenario": new_req.scenario_id, "path": "after-call:$"},
                "expected": {
                    "result": {"ok": "custom-req"},
                    "args_after": ["new-req"],
                    "stdout": {"$bytes": ""},
                    "x-kwargs-after": {"$map": []}
                }
            }
        }
    });
    let proposal = runtime
        .api()
        .propose_contract(ProposeContractRequest {
            unit: "textkit".into(),
            contract: contract.to_string(),
            reason: "exercise may-differ and baseline-free new-requirement".into(),
        })
        .unwrap()
        .proposal;
    let contract_digest = proposal.artifact().unwrap().to_owned();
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

    let words = fixture.workspace.join("python/textkit/words.py");
    let original_words = fs::read_to_string(&words).unwrap();
    let target_with = |new_req_result: &str| {
        format!(
            "{original_words}\n_orig_slugify = slugify\ndef slugify(text, sep='-', *, max_length=None):\n    if text == 'a..b':\n        return 'allowed-diff'\n    if text == 'new-req':\n        return {new_req_result:?}\n    return _orig_slugify(text, sep, max_length=max_length)\n"
        )
    };
    fs::write(&words, target_with("wrong-req")).unwrap();

    let failing = runtime.context(unit("textkit")).unwrap();
    let failing_canonical = canonical_json(&failing).unwrap();
    assert!(!failing_canonical.contains(fixture.root.to_str().unwrap()));
    assert!(!failing_canonical.contains(&baseline_digest));
    assert!(!failing_canonical.contains(&contract_digest));
    let failing_items = failing["items"].as_array().unwrap();
    assert_eq!(failing_items.len(), 3, "{failing_canonical}");
    assert!(failing_items.iter().any(|item| {
        item["severity"] == "error"
            && item["category"] == "ata/mismatch"
            && item["contract"] == json!({"category": "new-requirement", "result": "mismatch"})
            && item["location"]["scenario_id"] == new_req.scenario_id
            && item["location"]["path"] == "after-call:$.result.ok"
            && item["evidence"]
                == json!([
                    {"kind": "expectation", "value": "\"custom-req\""},
                    {"kind": "target", "value": "\"wrong-req\""}
                ])
    }));
    assert!(failing_items.iter().any(|item| {
        item["severity"] == "info"
            && item["category"] == "ata/contract"
            && item["contract"] == json!({"category": "may-differ", "result": "differs-as-allowed"})
            && item["location"]["scenario_id"] == slugify_id
            && item["evidence"][0]["kind"] == "baseline"
            && item["evidence"][1] == json!({"kind": "target", "value": "\"allowed-diff\""})
    }));
    assert!(failing_items.iter().any(|item| {
        item["severity"] == "info"
            && item["category"] == "ata/contract"
            && item["contract"] == json!({"category": "may-differ", "result": "match"})
            && item["location"]["scenario_id"] == chunk_match_id
            && item.get("evidence").is_none()
    }));

    fs::write(&words, target_with("custom-req")).unwrap();
    let passing = runtime.context(unit("textkit")).unwrap();
    let passing_items = passing["items"].as_array().unwrap();
    assert_eq!(passing_items.len(), 3, "{passing}");
    assert!(passing_items.iter().any(|item| {
        item["severity"] == "info"
            && item["category"] == "ata/contract"
            && item["contract"]
                == json!({"category": "new-requirement", "result": "meets-requirement"})
            && item["location"]["scenario_id"] == new_req.scenario_id
            && item["location"]["path"] == "after-call:$"
    }));
    let gate = runtime.api().gate(unit("textkit")).unwrap().event;
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(gate.counts["differs-as-allowed"], 1);
    assert_eq!(gate.counts["meets-requirement"], 1);
}

#[test]
fn zero_baseline_unit_verifies_and_gates_through_runtime_and_context() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let mut runtime = fixture.runtime();
    // Do NOT call `record`: the unit stays at `Discovered` with zero baseline.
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
    let proposal = runtime
        .api()
        .propose_contract(ProposeContractRequest {
            unit: "textkit".into(),
            contract: contract.to_string(),
            reason: "zero-baseline requirement".into(),
        })
        .unwrap()
        .proposal;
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

    // Context and compare work without any baseline recorded.
    let ctx = runtime.context(unit("textkit")).unwrap();
    assert_eq!(ctx["status"], "discovered");
    assert!(ctx["items"].as_array().unwrap().iter().any(|item| {
        item["category"] == "ata/contract"
            && item["contract"]
                == json!({"category": "new-requirement", "result": "meets-requirement"})
    }));
    let compare = runtime.api().compare(unit("textkit")).unwrap();
    assert!(compare.baseline_digest.is_none());
    assert!(compare.comparison.no_mismatch());

    // Gate passes without baseline and transitions unit directly from Discovered -> Verified.
    let gate = runtime.api().gate(unit("textkit")).unwrap().event;
    assert!(gate.passed, "{:?}", gate.reasons);
    assert!(gate.baseline_digest.is_none());
    assert!(gate.original_revision.is_none());
    assert_eq!(gate.counts["meets-requirement"], 1);
    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Verified);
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

#[test]
fn public_context_envelope_and_merge_combine_ata_and_tool_contributions() {
    let session = Session {
        schema: SESSION_SCHEMA.into(),
        project_id: "0".repeat(32),
        tool: Some("demo".into()),
        manifest: None,
        source: None,
        target: "python".into(),
        workspace: "migrated".into(),
        snapshot: Some(true),
    };
    let state = AgentUnitState {
        unit: "unit-a".into(),
        source: "python".into(),
        status: UnitStatus::Recorded,
        reasons: Vec::new(),
        decisions: Default::default(),
        requires_human: false,
        next_command: None,
        last_gate: Some(true),
    };
    let envelope = context::envelope(session, "demo".into(), state, None, Vec::new()).unwrap();
    let contribution = json!({
        "items": [{"source": "tool:demo", "severity": "info", "category": "tool:demo/hint", "message": "check edge cases"}],
        "text": [{"source": "tool:demo", "body": "tool note"}],
        "data": {"tool:demo": {"count": 1}},
    });
    let merged = context::merge(envelope, contribution);
    assert_eq!(merged["unit"], "unit-a");
    assert_eq!(merged["tool"], "demo");
    assert_eq!(merged["items"].as_array().unwrap().len(), 1);
    assert_eq!(merged["items"][0]["category"], "tool:demo/hint");
    assert_eq!(
        merged["text"],
        json!([{"source": "tool:demo", "body": "tool note"}])
    );
    assert_eq!(
        merged["data"]["ata"],
        json!({"workspace": "migrated", "last_gate": true})
    );
    assert_eq!(merged["data"]["tool:demo"], json!({"count": 1}));
}
