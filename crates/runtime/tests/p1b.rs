//! P1b end-to-end behavioral integration tests for `tools/p1b-behaviors`.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

static PROCESS_TEST: Mutex<()> = Mutex::new(());

use ata_compare::BuiltinComparator;
use ata_engine::{MANIFEST_FILE, Tool, ToolSession};
use ata_kernel::Kernel;
use ata_store_fs::FsStore;
use ata_types::{
    api::{
        DecideRequest, ErrorCode, GateResponse, InitRequest, KernelApi, ProposalRequest,
        ProposeRequest, RecordRequest, StatusRequest, UnitRequest, UnitStatus, UserDecisionApi,
    },
    compare::{DiffKind, Status},
    contract::Category,
    json::{parse_strict, serde_json::Value as Json, serde_json::json},
    protocol::TargetRole as _,
    state::{RoleBinding, Store},
};

const TOOL: &str = "p1b-behaviors";
const UNITS: [&str; 2] = ["behaviors", "behaviors-heldout"];

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            if entry.file_name() != "__pycache__" {
                copy_tree(&path, &target.join(entry.file_name()));
            }
        } else {
            fs::copy(&path, target.join(entry.file_name())).unwrap();
        }
    }
}

struct Fixture {
    root: PathBuf,
    out: PathBuf,
    tool_dir: PathBuf,
    key: PathBuf,
    _temp: tempfile::TempDir,
}

impl Fixture {
    fn new(port_variant: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let out = root.join("out");
        let source_tool = checkout().join("tools").join(TOOL);
        let tool_dir = temp.path().join("tools").join(TOOL);

        copy_tree(&source_tool.join("project/src"), &root.join("src"));
        copy_tree(&source_tool.join("project/port"), &out.join("python"));
        if port_variant != "port" {
            fs::copy(
                source_tool.join(format!("project/{port_variant}/behaviors.py")),
                out.join("python/behaviors.py"),
            )
            .unwrap();
        }
        // Reuse drivers/python-function/ completely unchanged.
        copy_tree(
            &checkout().join("drivers/python-function"),
            &temp.path().join("drivers/python-function"),
        );
        copy_tree(&source_tool, &tool_dir);

        Self {
            root,
            out,
            tool_dir,
            key: temp.path().join("keys"),
            _temp: temp,
        }
    }

    fn bindings() -> (RoleBinding, RoleBinding) {
        let role = |role: &str| RoleBinding {
            plugin: TOOL.into(),
            role: role.into(),
        };
        (role("original"), role("python"))
    }

    fn store(&self) -> FsStore {
        FsStore::with_key_dir(self.root.clone(), self.key.clone())
    }

    fn open_kernel(&self, target_role: &str) -> Kernel {
        let source = RoleBinding {
            plugin: TOOL.into(),
            role: "original".into(),
        };
        let target = RoleBinding {
            plugin: TOOL.into(),
            role: target_role.into(),
        };
        let tool = Tool::load(self.tool_dir.join(MANIFEST_FILE), TOOL.into()).unwrap();
        let session = ToolSession {
            root: self.root.clone(),
            out: self.out.clone(),
            original: source.role.clone(),
            target: target.role.clone(),
        };
        let source_role = tool.source(session.clone()).unwrap();
        let target_role = tool.target(session);
        Kernel::new(
            Box::new(source_role),
            Box::new(target_role),
            Box::new(BuiltinComparator),
            Box::new(self.store()),
            Box::new(|| "2026-12-08T12:00:00Z".into()),
        )
    }

    fn init_discover_record(&self) -> Kernel {
        let (source, target) = Self::bindings();
        let mut kernel = self.open_kernel("python");
        kernel
            .init(InitRequest {
                source,
                target,
                out: "out".into(),
            })
            .unwrap();
        let units = kernel.discover().unwrap().units;
        assert_eq!(units, UNITS);
        kernel.record(RecordRequest { units: None }).unwrap();
        kernel
    }

    fn approve_contract(
        &self,
        kernel: &mut Kernel,
        unit: &str,
        contract_json: &str,
    ) -> Vec<String> {
        let proposed = kernel
            .propose(ProposeRequest {
                unit: unit.into(),
                contract: contract_json.into(),
                reason: "P1b behavioral migration contract".into(),
            })
            .unwrap()
            .proposal;
        let reviewed = kernel
            .proposal(ProposalRequest {
                proposal: proposed.id.clone(),
            })
            .unwrap();
        kernel
            .decide(DecideRequest {
                proposal: proposed.id,
                proposal_digest: reviewed.proposal_digest,
                approve: true,
            })
            .unwrap();
        reviewed.review
    }

    fn read_object(&self, digest: &str) -> Json {
        let tx = self.store().lock().unwrap();
        let text = tx.object(digest.into()).unwrap().unwrap();
        parse_strict(&text).unwrap()
    }
}

fn default_contract_text() -> String {
    fs::read_to_string(checkout().join("tools").join(TOOL).join("contract.json")).unwrap()
}

fn scenario_ids() -> BTreeMap<String, String> {
    let pool_path = checkout()
        .join("tools")
        .join(TOOL)
        .join("pools/behaviors.jsonl");
    let pool_ids: Vec<String> = fs::read_to_string(pool_path)
        .unwrap()
        .lines()
        .map(|line| {
            parse_strict(line).unwrap()["scenario_id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(pool_ids.len(), 10);
    let contract = parse_strict(&default_contract_text()).unwrap();
    let new_req_id = contract["x-scenarios"][0]["scenario_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let names = [
        "err_ok",
        "err_val",
        "err_key",
        "err_type",
        "err_msg",
        "mut_ok",
        "mut_exc",
        "coll",
        "h7_change",
        "h7_may_match",
    ];
    let mut map: BTreeMap<String, String> =
        names.into_iter().map(str::to_owned).zip(pool_ids).collect();
    map.insert("new_req".into(), new_req_id);
    map
}

fn unit(name: &str) -> UnitRequest {
    UnitRequest { unit: name.into() }
}

fn assert_rejected_at(
    gate: &GateResponse,
    expected_scenario: &str,
    expected_point: &str,
    expected_path: &str,
    expected_category: Category,
    expected_diff_kind: DiffKind,
) {
    assert!(!gate.event.passed, "expected gate rejection");
    assert!(
        gate.event
            .reasons
            .iter()
            .any(|r| r == "mismatches outside the approved contract"),
        "unexpected reasons: {:?}",
        gate.event.reasons
    );
    let report = gate.report.as_ref().expect("gate report");
    let point = report
        .points
        .iter()
        .find(|p| p.scenario_id == expected_scenario && p.point == expected_point)
        .unwrap_or_else(|| {
            panic!("missing point ({expected_scenario}, {expected_point}) in report")
        });
    let outcome = point
        .outcomes
        .iter()
        .find(|o| o.category == expected_category && o.status == Status::Mismatch)
        .unwrap_or_else(|| {
            panic!(
                "missing mismatch outcome for category {:?} at ({expected_scenario}, {expected_point}): {:?}",
                expected_category, point.outcomes
            )
        });
    assert!(
        outcome
            .differences
            .iter()
            .any(|d| d.path == expected_path && d.kind == expected_diff_kind),
        "expected diff ({expected_path}, {:?}), got: {:?}",
        expected_diff_kind,
        outcome.differences
    );
}

#[test]
fn p1b_correct_port_gates_all_five_behavior_kinds_and_h7_categories() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new("port");
    let rejected = Fixture::new("port");
    let mut rejected_kernel = rejected.open_kernel("go");
    rejected_kernel
        .init(InitRequest {
            source: RoleBinding {
                plugin: TOOL.into(),
                role: "original".into(),
            },
            target: RoleBinding {
                plugin: TOOL.into(),
                role: "go".into(),
            },
            out: "out".into(),
        })
        .unwrap();
    let err = rejected_kernel.discover().unwrap_err();
    assert_eq!(err.code, ErrorCode::RoleFailure);
    assert!(
        err.message
            .contains("unsupported-target: p1b-behaviors supports target python only; got 'go'"),
        "{}",
        err.message
    );

    let mut kernel = fixture.init_discover_record();
    let review = fixture.approve_contract(&mut kernel, "behaviors", &default_contract_text());
    assert!(review.iter().any(|line| line.contains("may-differ")));
    assert!(review.iter().any(|line| line.contains("must-change")));
    assert!(review.iter().any(|line| line.contains("out-of-scope")));
    assert!(review.iter().any(|line| line.contains("new-requirement")));

    let ids = scenario_ids();
    let visible = kernel.gate(unit("behaviors")).unwrap();
    assert!(
        visible.event.passed,
        "behaviors gate failed: {:?}",
        visible.event.reasons
    );
    assert_eq!(
        visible.event.counts,
        BTreeMap::from([
            ("differs-as-allowed".into(), 2),
            ("match".into(), 11),
            ("meets-new-expectation".into(), 2),
            ("meets-requirement".into(), 1),
            ("out-of-scope".into(), 2),
        ])
    );

    let report = visible.report.as_ref().unwrap();
    // Baseline, expectation, and port stay separate on must-change; may-differ reports both
    // differs-as-allowed and match; out-of-scope and baseline-free new-requirement are distinct.
    let h7_change = report
        .points
        .iter()
        .find(|p| p.scenario_id == ids["h7_change"] && p.point == "after-call")
        .unwrap();
    let baseline_json = h7_change.baseline.as_ref().unwrap().to_json();
    let port_json = h7_change.port.as_ref().unwrap().to_json();
    assert_ne!(baseline_json, port_json);
    assert_eq!(
        baseline_json["result"]["ok"]["$map"][2],
        json!(["version", 1])
    );
    assert_eq!(port_json["result"]["ok"]["$map"][2], json!(["version", 2]));
    let stored_baseline = kernel.baseline(unit("behaviors")).unwrap();
    let stored_h7 = stored_baseline
        .observations
        .iter()
        .find(|obs| obs.scenario_id == ids["h7_change"] && obs.point == "after-call")
        .unwrap();
    assert_eq!(
        stored_h7.observation.to_json()["result"]["ok"]["$map"][2],
        json!(["version", 1])
    );
    let must_change = h7_change
        .outcomes
        .iter()
        .find(|o| o.category == Category::MustChange)
        .unwrap();
    assert_eq!(must_change.status, Status::MeetsNewExpectation);
    assert_eq!(
        must_change.expectation.as_ref().unwrap()["result"]["ok"]["$map"][0],
        json!(["version", 2])
    );
    assert_eq!(
        h7_change
            .outcomes
            .iter()
            .find(|o| o.category == Category::MayDiffer)
            .unwrap()
            .status,
        Status::DiffersAsAllowed
    );
    assert_eq!(
        h7_change
            .outcomes
            .iter()
            .find(|o| o.category == Category::OutOfScope)
            .unwrap()
            .status,
        Status::OutOfScope
    );
    assert_eq!(
        h7_change
            .outcomes
            .iter()
            .find(|o| o.category == Category::Preserve)
            .unwrap()
            .status,
        Status::Match
    );

    let h7_may_match = report
        .points
        .iter()
        .find(|p| p.scenario_id == ids["h7_may_match"] && p.point == "after-call")
        .unwrap();
    assert_eq!(
        h7_may_match
            .outcomes
            .iter()
            .find(|o| o.category == Category::MayDiffer)
            .unwrap()
            .status,
        Status::Match
    );

    let new_req = report
        .points
        .iter()
        .find(|p| p.scenario_id == ids["new_req"] && p.point == "after-call")
        .unwrap();
    assert!(new_req.baseline.is_none());
    let new_req_outcome = new_req
        .outcomes
        .iter()
        .find(|o| o.category == Category::NewRequirement)
        .unwrap();
    assert_eq!(new_req_outcome.status, Status::MeetsRequirement);
    assert!(new_req_outcome.expectation.is_some());
    assert!(new_req.port.is_some());

    // Error message may-differ passes while error kind remains preserved.
    let err_msg = report
        .points
        .iter()
        .find(|p| p.scenario_id == ids["err_msg"] && p.point == "after-call")
        .unwrap();
    assert_eq!(
        err_msg
            .outcomes
            .iter()
            .find(|o| o.category == Category::MayDiffer)
            .unwrap()
            .status,
        Status::DiffersAsAllowed
    );
    assert_eq!(
        err_msg
            .outcomes
            .iter()
            .find(|o| o.category == Category::Preserve)
            .unwrap()
            .status,
        Status::Match
    );

    // Held-out unit also passes with all-preserve.
    let heldout = kernel.gate(unit("behaviors-heldout")).unwrap();
    assert!(heldout.event.passed, "{:?}", heldout.event.reasons);
    assert_eq!(heldout.event.counts, BTreeMap::from([("match".into(), 3)]));

    let status = kernel.status(StatusRequest { unit: None }).unwrap();
    assert!(
        status
            .units
            .iter()
            .all(|entry| entry.status == UnitStatus::Verified)
    );

    // Evidence report binds all artifacts and kernel checks.
    let stored_report = fixture.read_object(visible.event.report.as_deref().unwrap());
    assert_eq!(stored_report["passed"], true);
    assert_eq!(
        stored_report["kernel_checks"],
        json!({
            "bindings": "pass",
            "baseline_reproduction": "pass",
            "completeness": "pass",
            "comparison": "pass",
        })
    );
}

#[test]
fn p1b_e1_through_e6_wrong_ports_are_rejected_with_exact_locations() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let ids = scenario_ids();
    let contract = default_contract_text();

    // E1: wrong error class (TypeError instead of ValueError).
    let f1 = Fixture::new("e1");
    let mut k1 = f1.init_discover_record();
    f1.approve_contract(&mut k1, "behaviors", &contract);
    let g1 = k1.gate(unit("behaviors")).unwrap();
    assert_rejected_at(
        &g1,
        &ids["err_val"],
        "after-call",
        "after-call:$.result.error.kind",
        Category::Preserve,
        DiffKind::ErrorKind,
    );

    // E2: right return value, but breaks args_after and stdout.
    let f2 = Fixture::new("e2");
    let mut k2 = f2.init_discover_record();
    f2.approve_contract(&mut k2, "behaviors", &contract);
    let g2 = k2.gate(unit("behaviors")).unwrap();
    assert_rejected_at(
        &g2,
        &ids["mut_ok"],
        "after-call",
        "after-call:$.args_after[0][0]",
        Category::Preserve,
        DiffKind::Value,
    );
    assert_rejected_at(
        &g2,
        &ids["mut_ok"],
        "after-call",
        "after-call:$.stdout",
        Category::Preserve,
        DiffKind::Value,
    );
    let mut_ok_diffs = &g2
        .report
        .as_ref()
        .unwrap()
        .points
        .iter()
        .find(|p| p.scenario_id == ids["mut_ok"])
        .unwrap()
        .outcomes[0]
        .differences;
    assert!(
        mut_ok_diffs
            .iter()
            .all(|d| !d.path.starts_with("after-call:$.result")),
        "E2 must keep return value equal: {mut_ok_diffs:?}"
    );

    // E3: breaks map key insertion order in nested collection output.
    let f3 = Fixture::new("e3");
    let mut k3 = f3.init_discover_record();
    f3.approve_contract(&mut k3, "behaviors", &contract);
    let g3 = k3.gate(unit("behaviors")).unwrap();
    assert_rejected_at(
        &g3,
        &ids["coll"],
        "after-call",
        "after-call:$.result.ok{\"index\"}{10}{\"meta\"}",
        Category::Preserve,
        DiffKind::Value,
    );

    // E4: keeps old baseline (`version: 1`) instead of meeting `must-change` expectation (`2`).
    let f4 = Fixture::new("e4");
    let mut k4 = f4.init_discover_record();
    f4.approve_contract(&mut k4, "behaviors", &contract);
    let g4 = k4.gate(unit("behaviors")).unwrap();
    assert_rejected_at(
        &g4,
        &ids["h7_change"],
        "after-call",
        "after-call:$.result.ok{\"version\"}",
        Category::MustChange,
        DiffKind::Value,
    );

    // E5: breaks preserved sibling field `score` outside `may-differ`.
    let f5 = Fixture::new("e5");
    let mut k5 = f5.init_discover_record();
    f5.approve_contract(&mut k5, "behaviors", &contract);
    let g5 = k5.gate(unit("behaviors")).unwrap();
    assert_rejected_at(
        &g5,
        &ids["h7_change"],
        "after-call",
        "after-call:$.result.ok{\"score\"}",
        Category::Preserve,
        DiffKind::Value,
    );

    // E6: fails `new-requirement` expectation (`status: degraded` vs `ready`).
    let f6 = Fixture::new("e6");
    let mut k6 = f6.init_discover_record();
    f6.approve_contract(&mut k6, "behaviors", &contract);
    let g6 = k6.gate(unit("behaviors")).unwrap();
    assert_rejected_at(
        &g6,
        &ids["new_req"],
        "after-call",
        "after-call:$.result.ok{\"status\"}",
        Category::NewRequirement,
        DiffKind::Value,
    );
}

#[test]
fn p1b_error_return_vs_exception_message_and_key_order_sensitivity() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let ids = scenario_ids();

    // 1. Return vs exception: returning None instead of raising KeyError fails at $.result.
    let ret_fixture = Fixture::new("port");
    let behaviors_path = ret_fixture.out.join("python/behaviors.py");
    let original_port = fs::read_to_string(&behaviors_path).unwrap();
    fs::write(
        &behaviors_path,
        original_port.replace("raise KeyError(\"empty value for key\")", "return None"),
    )
    .unwrap();
    let mut kernel = ret_fixture.init_discover_record();
    ret_fixture.approve_contract(&mut kernel, "behaviors", &default_contract_text());
    let gate = kernel.gate(unit("behaviors")).unwrap();
    assert_rejected_at(
        &gate,
        &ids["err_key"],
        "after-call",
        "after-call:$.result",
        Category::Preserve,
        DiffKind::ErrorKind,
    );

    // 2. Error message sensitivity: removing `err-msg-may-differ` while `messages: true`
    // rejects the message difference on `err_msg`.
    let msg_fixture = Fixture::new("port");
    let mut msg_kernel = msg_fixture.init_discover_record();
    let mut no_msg_perm = parse_strict(&default_contract_text()).unwrap();
    no_msg_perm["rules"]
        .as_object_mut()
        .unwrap()
        .remove("err-msg-may-differ");
    msg_fixture.approve_contract(&mut msg_kernel, "behaviors", &no_msg_perm.to_string());
    let msg_gate = msg_kernel.gate(unit("behaviors")).unwrap();
    assert_rejected_at(
        &msg_gate,
        &ids["err_msg"],
        "after-call",
        "after-call:$.result.error.message",
        Category::Preserve,
        DiffKind::Message,
    );

    // 3. Key-order sensitivity: E3 fails with `key_order: true`, passes if `key_order: false`.
    let ko_fixture = Fixture::new("e3");
    let mut ko_kernel = ko_fixture.init_discover_record();
    let mut relaxed_ko = parse_strict(&default_contract_text()).unwrap();
    relaxed_ko["compare"]["key_order"] = json!(false);
    ko_fixture.approve_contract(&mut ko_kernel, "behaviors", &relaxed_ko.to_string());
    let ko_gate = ko_kernel.gate(unit("behaviors")).unwrap();
    assert!(ko_gate.event.passed, "{:?}", ko_gate.event.reasons);
}

#[test]
fn p1b_local_dependency_edit_invalidates_revisions_and_gate() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new("port");
    let mut kernel = fixture.init_discover_record();
    fixture.approve_contract(&mut kernel, "behaviors", &default_contract_text());
    let initial_gate = kernel.gate(unit("behaviors")).unwrap();
    assert!(initial_gate.event.passed);

    // 1. Editing the `prepare`-bound local dependency (`out/python/port_dep.py`) stales target.
    let port_dep = fixture.out.join("python/port_dep.py");
    let orig_port_dep = fs::read_to_string(&port_dep).unwrap();
    fs::write(&port_dep, format!("{orig_port_dep}\n# edited port dep\n")).unwrap();

    let status_after_port_dep = kernel
        .status(StatusRequest {
            unit: Some("behaviors".into()),
        })
        .unwrap();
    let entry = &status_after_port_dep.units[0];
    assert_eq!(entry.status, UnitStatus::Recorded);
    assert!(
        entry
            .reasons
            .iter()
            .any(|r| r == "target revision changed since gate"),
        "{:?}",
        entry.reasons
    );

    // TargetRole::run refuses stale revision after prepare.
    let tool = Tool::load(fixture.tool_dir.join(MANIFEST_FILE), TOOL.into()).unwrap();
    let mut target = tool.target(ToolSession {
        root: fixture.root.clone(),
        out: fixture.out.clone(),
        original: "original".into(),
        target: "python".into(),
    });
    let prepared_rev = target.prepare("behaviors".into()).unwrap();
    fs::write(&port_dep, &orig_port_dep).unwrap();
    let run_err = target
        .run("behaviors".into(), prepared_rev, Vec::new())
        .unwrap_err();
    assert_eq!(run_err.message, "target revision changed after prepare");

    // Restoring `port_dep.py` returns the unit to Verified.
    assert_eq!(
        kernel
            .status(StatusRequest {
                unit: Some("behaviors".into())
            })
            .unwrap()
            .units[0]
            .status,
        UnitStatus::Verified
    );

    // 2. Editing the manifest `files` + `x-env` dependency (`deps/shared_dep.py`) stales
    // both source and target revisions.
    let shared_dep = fixture.tool_dir.join("deps/shared_dep.py");
    let orig_shared_dep = fs::read_to_string(&shared_dep).unwrap();
    fs::write(
        &shared_dep,
        format!("{orig_shared_dep}\n# edited shared dep\n"),
    )
    .unwrap();

    let status_after_shared = kernel
        .status(StatusRequest {
            unit: Some("behaviors".into()),
        })
        .unwrap();
    let shared_entry = &status_after_shared.units[0];
    assert_eq!(shared_entry.status, UnitStatus::Recorded);
    assert!(
        shared_entry
            .reasons
            .iter()
            .any(|r| r == "stale original revision"),
        "{:?}",
        shared_entry.reasons
    );
    assert!(
        shared_entry
            .reasons
            .iter()
            .any(|r| r == "target revision changed since gate"),
        "{:?}",
        shared_entry.reasons
    );
    let stale_gate = kernel.gate(unit("behaviors")).unwrap();
    assert!(!stale_gate.event.passed);
    assert!(
        stale_gate
            .event
            .reasons
            .iter()
            .any(|r| r == "stale original revision"),
        "{:?}",
        stale_gate.event.reasons
    );
}

#[test]
fn p1b_new_requirement_rejects_baseline_conflict() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new("port");
    let mut kernel = fixture.init_discover_record();
    let ids = scenario_ids();
    let baseline_sid = &ids["err_ok"];
    let conflicting = json!({
        "schema": "urn:ata-protocol:schema:contract:0",
        "scope": "behaviors",
        "version": 1,
        "compare": {"key_order": true, "messages": true},
        "rules": {
            "bad-new-req": {
                "category": "new-requirement",
                "selector": {
                    "scenario": baseline_sid,
                    "path": "after-call:$",
                },
                "expected": {
                    "result": {"ok": {"$map": [["key", "env"], ["value", "prod"]]}},
                    "args_after": [" Env = prod "],
                    "stdout": {"$bytes": ""},
                    "x-kwargs-after": {"$map": []},
                },
            }
        }
    });
    let err = kernel
        .propose(ProposeRequest {
            unit: "behaviors".into(),
            contract: conflicting.to_string(),
            reason: "invalid new-requirement on baseline scenario".into(),
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
}
