//! End-to-end behavioral integration tests covering all five behavior kinds,
//! contract categories, local dependency binding, and E1-E6 wrong targets.

use std::{collections::BTreeMap, fmt::Write as _, fs, path::PathBuf};

use ata_host::store::FsStore;
use ata_host::{MANIFEST_FILE, Tool, ToolSession};
use ata_kernel::Kernel;
use ata_kernel::compare::BuiltinComparator;
use ata_types::{
    api::{
        DecideRequest, ErrorCode, GateResponse, InitRequest, KernelApi, ProposalRequest,
        ProposeContractRequest, RecordRequest, StatusRequest, UnitStatus, UserDecisionApi,
    },
    compare::{DiffKind, Status},
    contract::Category,
    json::{canonical_json, parse_strict, serde_json::Value as Json, serde_json::json},
    scenario::Scenario,
    sides::TargetSide as _,
    state::Store,
};

use crate::unit;

const TOOL: &str = "behaviors";
const TARGET: &str = "python";
const UNITS: [&str; 2] = ["behaviors", "behaviors-extra"];

const SHARED_DEP: &str = r#"
TAG_PREFIX = "behaviors"


def normalize_label(text):
    if not isinstance(text, str):
        raise TypeError("label must be a string")
    cleaned = "-".join(text.strip().lower().split())
    if not cleaned:
        raise ValueError("label must not be empty")
    return cleaned


def tagged_code(text):
    return f"{TAG_PREFIX}:{normalize_label(text)}"
"#;

const TARGET_DEP: &str = r#"
from shared_dep import tagged_code


def format_target_tag(text):
    return tagged_code(text)
"#;

const ORIGINAL_BEHAVIORS: &str = r#"
from shared_dep import normalize_label, tagged_code


def parse_pair(raw):
    if not isinstance(raw, str):
        raise TypeError("raw pair must be a string")
    if "=" not in raw:
        raise ValueError("missing '=' in pair")
    left, right = raw.split("=", 1)
    key = normalize_label(left)
    if not right.strip():
        raise KeyError("empty value for key")
    return {"key": key, "value": right.strip()}


def mutate_batch(items, meta=None, *, prefix="ok"):
    for idx, item in enumerate(items):
        if item == "!":
            items[idx] = "aborted"
            if isinstance(meta, dict):
                meta["aborted"] = True
                meta["seen"] = idx
            print(f"abort:{idx}")
            raise ValueError("aborted batch item")
        items[idx] = f"{prefix}:{normalize_label(item)}"
    if isinstance(meta, dict):
        meta["count"] = len(items)
        meta["status"] = "done"
    print(f"done:{len(items)}")
    return len(items)


def transform_records(rows):
    index = {}
    tags = []
    for row in rows:
        tag = tagged_code(row["tag"])
        tags.append(tag)
        index[row["id"]] = {
            "labels": [normalize_label(x) for x in row["labels"]],
            "meta": {1: row["rank"], "tag": tag},
        }
    return {
        "summary": {"count": len(rows), "tags": tags},
        "index": index,
    }


def build_report(name, score, note="legacy"):
    clean = normalize_label(name)
    return {
        "name": clean,
        "score": score,
        "version": 1,
        "note": note,
        "trace": f"orig:{clean}",
    }
"#;

const TARGET_BEHAVIORS: &str = r#"
from target_dep import format_target_tag
from shared_dep import normalize_label


def parse_pair(raw):
    if not isinstance(raw, str):
        raise TypeError("raw pair must be a string")
    if "=" not in raw:
        raise ValueError("missing '=' in pair")
    left, right = raw.split("=", 1)
    if not left.strip():
        raise ValueError("empty label")
    key = normalize_label(left)
    if not right.strip():
        raise KeyError("empty value for key")
    return {"key": key, "value": right.strip()}


def mutate_batch(items, meta=None, *, prefix="ok"):
    for idx, item in enumerate(items):
        if item == "!":
            items[idx] = "aborted"
            if isinstance(meta, dict):
                meta["aborted"] = True
                meta["seen"] = idx
            print(f"abort:{idx}")
            raise ValueError("aborted batch item")
        items[idx] = f"{prefix}:{normalize_label(item)}"
    if isinstance(meta, dict):
        meta["count"] = len(items)
        meta["status"] = "done"
    print(f"done:{len(items)}")
    return len(items)


def transform_records(rows):
    index = {}
    tags = []
    for row in rows:
        tag = format_target_tag(row["tag"])
        tags.append(tag)
        index[row["id"]] = {
            "labels": [normalize_label(x) for x in row["labels"]],
            "meta": {1: row["rank"], "tag": tag},
        }
    return {
        "summary": {"count": len(rows), "tags": tags},
        "index": index,
    }


def build_report(name, score, note="legacy"):
    clean = normalize_label(name)
    return {
        "name": clean,
        "score": score,
        "version": 2,
        "note": "migrated" if note == "legacy" else note,
        "trace": f"target:{format_target_tag(name)}",
    }


def health_check(items):
    return {
        "status": "ready",
        "count": len(items),
        "dep": format_target_tag("ok"),
    }
"#;

const DISCOVER_PY: &str = r#"
import json, sys
target = json.load(sys.stdin)["session"]["target"]
if target == "python":
    print(json.dumps({"ok": {"units": ["behaviors", "behaviors-extra"]}}))
else:
    print(json.dumps({"error": {"code": "unsupported_target", "message": f"behaviors supports target python only; got {target!r}"}}))
"#;

const PREPARE_PY: &str = r#"
import json, pathlib, sys
session = json.load(sys.stdin)["session"]
if session["target"] != "python":
    print(json.dumps({"error": {"code": "unsupported_target", "message": f"behaviors supports target python only; got {session['target']!r}"}}))
    sys.exit(0)
out = pathlib.Path(session["workspace"])
required = {"target": pathlib.Path("python/behaviors.py"), "target-dep": pathlib.Path("python/target_dep.py")}
missing = [rel.as_posix() for rel in required.values() if not (out / rel).is_file()]
if missing:
    print(json.dumps({"error": {"code": "missing_artifacts", "message": f"stage {', '.join(missing)} under {out}"}}))
else:
    print(json.dumps({"ok": {"artifacts": {k: v.as_posix() for k, v in required.items()}}}))
"#;

fn target_behaviors(variant: &str) -> String {
    let replaced = match variant {
        "target" => return TARGET_BEHAVIORS.to_owned(),
        "e1" => TARGET_BEHAVIORS.replace(
            "raise ValueError(\"missing '=' in pair\")",
            "raise TypeError(\"missing '=' in pair\")",
        ),
        "e2" => TARGET_BEHAVIORS.replace(
            "def mutate_batch(items, meta=None, *, prefix=\"ok\"):\n    for idx, item in enumerate(items):\n        if item == \"!\":\n            items[idx] = \"aborted\"\n            if isinstance(meta, dict):\n                meta[\"aborted\"] = True\n                meta[\"seen\"] = idx\n            print(f\"abort:{idx}\")\n            raise ValueError(\"aborted batch item\")\n        items[idx] = f\"{prefix}:{normalize_label(item)}\"\n    if isinstance(meta, dict):\n        meta[\"count\"] = len(items)\n        meta[\"status\"] = \"done\"\n    print(f\"done:{len(items)}\")\n    return len(items)",
            "def mutate_batch(items, meta=None, *, prefix=\"ok\"):\n    copied = list(items)\n    for idx, item in enumerate(copied):\n        if item == \"!\":\n            copied[idx] = \"aborted\"\n            if isinstance(meta, dict):\n                meta[\"aborted\"] = True\n                meta[\"seen\"] = idx\n            print(f\"abort:{idx}\")\n            raise ValueError(\"aborted batch item\")\n        copied[idx] = f\"{prefix}:{normalize_label(item)}\"\n    if isinstance(meta, dict):\n        meta[\"count\"] = len(copied)\n        meta[\"status\"] = \"done\"\n    return len(copied)",
        ),
        "e3" => TARGET_BEHAVIORS.replace(
            "\"meta\": {1: row[\"rank\"], \"tag\": tag},",
            "\"meta\": {\"tag\": tag, 1: row[\"rank\"]},",
        ),
        "e4" => TARGET_BEHAVIORS.replace("\"version\": 2,", "\"version\": 1,"),
        "e5" => TARGET_BEHAVIORS.replace("\"score\": score,", "\"score\": score + 1,"),
        "e6" => TARGET_BEHAVIORS.replace("\"status\": \"ready\",", "\"status\": \"degraded\","),
        other => panic!("unknown behaviors variant: {other}"),
    };
    assert_ne!(
        replaced, TARGET_BEHAVIORS,
        "variant {variant} had no effect"
    );
    replaced
}

fn make_scenario(func: &str, args: Json, kwargs: Option<Json>) -> Scenario {
    let mut entries = vec![json!(["fn", func]), json!(["args", args])];
    if let Some(kwargs) = kwargs {
        entries.push(json!(["kwargs", kwargs]));
    }
    Scenario::from_body(json!({
        "steps": [{"action": "call", "input": {"$map": entries}}],
        "points": {
            "after-call": {
                "after_step": 0,
                "components": ["result", "args_after", "stdout", "x-kwargs-after"],
            }
        },
    }))
    .unwrap()
}

struct GeneratedArtifacts {
    visible_pool: String,
    hidden_pool: String,
    contract: String,
    ids: BTreeMap<String, String>,
}

fn build_artifacts() -> GeneratedArtifacts {
    let visible_specs: [(&str, &str, Json, Option<Json>); 10] = [
        ("err_ok", "parse_pair", json!([" Env = prod "]), None),
        ("err_val", "parse_pair", json!(["no-equals"]), None),
        ("err_key", "parse_pair", json!(["env="]), None),
        ("err_type", "parse_pair", json!([123]), None),
        ("err_msg", "parse_pair", json!(["   =val"]), None),
        (
            "mut_ok",
            "mutate_batch",
            json!([[" Alpha ", " Beta "]]),
            Some(json!({"$map": [["meta", {"$map": [["count", 0]]}], ["prefix", "tag"]]})),
        ),
        (
            "mut_exc",
            "mutate_batch",
            json!([["one", "!", "two"], {"$map": [["count", 0]]}]),
            None,
        ),
        (
            "coll",
            "transform_records",
            json!([[
                {"$map": [["id", 10], ["tag", " Core "], ["labels", ["A ", " B"]], ["rank", 7]]},
                {"$map": [["id", "b"], ["tag", "Edge"], ["labels", ["C"]], ["rank", 2]]},
            ]]),
            None,
        ),
        ("h7_change", "build_report", json!(["Alpha", 10]), None),
        (
            "h7_may_match",
            "build_report",
            json!(["Beta", 20, "fixed"]),
            None,
        ),
    ];

    let hidden_specs: [(&str, Json, Option<Json>); 3] = [
        ("parse_pair", json!([" Region = eu-west "]), None),
        (
            "mutate_batch",
            json!([[" X ", " Y "], {"$map": [["count", 0]]}]),
            Some(json!({"$map": [["prefix", "h"]]})),
        ),
        (
            "transform_records",
            json!([[{"$map": [["id", 99], ["tag", " Held "], ["labels", ["Z"]], ["rank", 5]]}]]),
            None,
        ),
    ];

    let mut ids = BTreeMap::new();
    let mut visible_pool = String::new();
    for (name, func, args, kwargs) in visible_specs {
        let scenario = make_scenario(func, args, kwargs);
        ids.insert(name.to_owned(), scenario.scenario_id.clone());
        writeln!(
            visible_pool,
            "{}",
            canonical_json(&scenario.to_json()).unwrap()
        )
        .unwrap();
    }

    let mut hidden_pool = String::new();
    for (func, args, kwargs) in hidden_specs {
        let scenario = make_scenario(func, args, kwargs);
        writeln!(
            hidden_pool,
            "{}",
            canonical_json(&scenario.to_json()).unwrap()
        )
        .unwrap();
    }

    let new_req = make_scenario("health_check", json!([["a", "b"]]), None);
    let new_sid = new_req.scenario_id.clone();
    ids.insert("new_req".into(), new_sid.clone());

    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "behaviors",
        "revision": 1,
        "compare": {"key_order": true, "messages": true},
        "new_requirement_scenarios": [new_req.to_json()],
        "rules": {
            "err-msg-may-differ": {
                "category": "may-differ",
                "selector": {
                    "scenario": ids["err_msg"],
                    "path": "after-call:$.result.error.message",
                },
            },
            "report-change-version": {
                "category": "must-change",
                "selector": {
                    "scenario": ids["h7_change"],
                    "path": "after-call:$.result.ok{\"version\"}",
                },
                "expected": {"result": {"ok": {"$map": [["version", 2]]}}},
            },
            "report-change-note": {
                "category": "may-differ",
                "selector": {
                    "scenario": ids["h7_change"],
                    "path": "after-call:$.result.ok{\"note\"}",
                },
            },
            "report-change-trace": {
                "category": "excluded",
                "selector": {
                    "scenario": ids["h7_change"],
                    "path": "after-call:$.result.ok{\"trace\"}",
                },
            },
            "report-match-version": {
                "category": "must-change",
                "selector": {
                    "scenario": ids["h7_may_match"],
                    "path": "after-call:$.result.ok{\"version\"}",
                },
                "expected": {"result": {"ok": {"$map": [["version", 2]]}}},
            },
            "report-match-note": {
                "category": "may-differ",
                "selector": {
                    "scenario": ids["h7_may_match"],
                    "path": "after-call:$.result.ok{\"note\"}",
                },
            },
            "report-match-trace": {
                "category": "excluded",
                "selector": {
                    "scenario": ids["h7_may_match"],
                    "path": "after-call:$.result.ok{\"trace\"}",
                },
            },
            "health-check-new": {
                "category": "new-requirement",
                "selector": {
                    "scenario": new_sid,
                    "path": "after-call:$",
                },
                "expected": {
                    "result": {
                        "ok": {"$map": [["status", "ready"], ["count", 2], ["dep", "behaviors:ok"]]},
                    },
                    "args_after": [["a", "b"]],
                    "stdout": {"$bytes": ""},
                    "x-kwargs-after": {"$map": []},
                },
            },
        },
    });

    GeneratedArtifacts {
        visible_pool,
        hidden_pool,
        contract: canonical_json(&contract).unwrap(),
        ids,
    }
}

fn manifest_json() -> Json {
    let driver = |import_root: &str| {
        json!({
            "name": "python-function",
            "version": "0.1.0",
            "execution": "batch",
            "command": ["python3", {"file": "python-function"}],
            "files": ["python-function", "default-codec", "shared-dep"],
            "slots": {
                "module": "behaviors",
                "import_root": import_root,
                "observations": ["result", "args_after", "stdout", "x-kwargs-after"],
            },
            "env": {
                "PYTHONHASHSEED": "0",
                "PYTHONDONTWRITEBYTECODE": "1",
                "PYTHONPATH": "deps",
            },
        })
    };
    json!({
        "schema": "urn:ata-protocol:schema:manifest:0",
        "name": TOOL,
        "version": "0.1.0",
        "operations": {
            "discover": {"mode": "own", "command": ["python3", "discover.py"]},
        },
        "sources": {
            "python": {"driver": driver("src")},
        },
        "targets": {
            "python": {
                "prepare": {"mode": "own", "command": ["python3", "prepare.py"]},
                "driver": driver("python"),
                "files": {"prepare": "prepare.py"},
            },
        },
        "files": {
            "discover": "discover.py",
            "python-function": "vendor/python-function/driver.py",
            "default-codec": "vendor/python-function/codecs/default.py",
            "shared-dep": "deps/shared_dep.py",
            "behaviors-pool": "pools/behaviors.jsonl",
            "behaviors-extra-pool": "pools/behaviors-extra.jsonl",
            "behaviors-contract": "contract.json",
        },
        "original_files": {"behaviors": "src/behaviors.py"},
        "scenario_pools": {
            "behaviors": "behaviors-pool",
            "behaviors-extra": "behaviors-extra-pool",
        },
    })
}

struct Fixture {
    root: PathBuf,
    workspace: PathBuf,
    tool_dir: PathBuf,
    key: PathBuf,
    _temp: tempfile::TempDir,
}

impl Fixture {
    fn new(variant: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let workspace = root.join("migrated");
        let tool_dir = temp.path().join("tools").join(TOOL);

        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/behaviors.py"), ORIGINAL_BEHAVIORS).unwrap();

        fs::create_dir_all(workspace.join("python")).unwrap();
        fs::write(workspace.join("python/target_dep.py"), TARGET_DEP).unwrap();
        fs::write(
            workspace.join("python/behaviors.py"),
            target_behaviors(variant),
        )
        .unwrap();

        let artifacts = build_artifacts();
        ata_testkit::install_python_driver(&tool_dir.join("vendor/python-function"));
        fs::create_dir_all(tool_dir.join("deps")).unwrap();
        fs::create_dir_all(tool_dir.join("pools")).unwrap();
        fs::write(tool_dir.join("discover.py"), DISCOVER_PY).unwrap();
        fs::write(tool_dir.join("prepare.py"), PREPARE_PY).unwrap();
        fs::write(tool_dir.join("deps/shared_dep.py"), SHARED_DEP).unwrap();
        fs::write(
            tool_dir.join("pools/behaviors.jsonl"),
            artifacts.visible_pool,
        )
        .unwrap();
        fs::write(
            tool_dir.join("pools/behaviors-extra.jsonl"),
            artifacts.hidden_pool,
        )
        .unwrap();
        fs::write(tool_dir.join("contract.json"), artifacts.contract).unwrap();
        fs::write(
            tool_dir.join(MANIFEST_FILE),
            canonical_json(&manifest_json()).unwrap(),
        )
        .unwrap();

        Self {
            root,
            workspace,
            tool_dir,
            key: temp.path().join("keys"),
            _temp: temp,
        }
    }

    fn store(&self) -> FsStore {
        FsStore::with_key_dir(self.root.clone(), self.key.clone())
    }

    fn session(&self) -> ToolSession {
        ToolSession {
            root: self.root.clone(),
            workspace: self.workspace.clone(),
            target: TARGET.into(),
            source: None,
        }
    }

    fn load(&self, target: Option<&str>) -> Result<Tool, ata_types::sides::SideError> {
        Tool::load(self.tool_dir.join(MANIFEST_FILE), TOOL.into(), target)
    }

    fn open_kernel(&self) -> Kernel {
        let tool = self.load(None).unwrap();
        assert_eq!(tool.target_name(), TARGET);
        let session = self.session();
        let original_side = tool.original(session.clone());
        let target_side = tool.target(session);
        Kernel::new(
            Box::new(original_side),
            Box::new(target_side),
            Box::new(BuiltinComparator),
            Box::new(self.store()),
            Box::new(|| "2026-12-08T12:00:00Z".into()),
        )
    }

    fn init_discover_record(&self) -> Kernel {
        let mut kernel = self.open_kernel();
        kernel
            .init(InitRequest {
                manifest_name: Some(TOOL.into()),
                manifest: None,
                source: None,
                target: TARGET.into(),
                workspace: "migrated".into(),
                snapshot: false,
                initial_snapshot: None,
            })
            .unwrap();
        let units: Vec<String> = kernel
            .discover()
            .unwrap()
            .units
            .into_iter()
            .map(|u| u.id)
            .collect();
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
            .propose_contract(ProposeContractRequest {
                unit: unit.into(),
                contract: contract_json.into(),
                reason: "behavioral migration contract".into(),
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
    build_artifacts().contract
}

fn scenario_ids() -> BTreeMap<String, String> {
    build_artifacts().ids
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
    let report = gate.comparison.as_ref().expect("gate report");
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
fn correct_target_gates_all_five_behavior_kinds_and_contract_categories() {
    let fixture = Fixture::new("target");
    let Err(err) = fixture.load(Some("go")) else {
        panic!("an undeclared target loaded");
    };
    assert!(
        err.message
            .contains("target \"go\" is not declared; declared targets: python"),
        "{}",
        err.message
    );

    let mut kernel = fixture.init_discover_record();
    let review = fixture.approve_contract(&mut kernel, "behaviors", &default_contract_text());
    assert!(review.iter().any(|line| line.contains("may-differ")));
    assert!(review.iter().any(|line| line.contains("must-change")));
    assert!(review.iter().any(|line| line.contains("excluded")));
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
            ("excluded".into(), 2),
        ])
    );

    let report = visible.comparison.as_ref().unwrap();
    // Baseline, expectation, and target stay separate on must-change; may-differ reports both
    // differs-as-allowed and match; excluded and baseline-free new-requirement are distinct.
    let h7_change = report
        .points
        .iter()
        .find(|p| p.scenario_id == ids["h7_change"] && p.point == "after-call")
        .unwrap();
    let baseline_json = h7_change.baseline.as_ref().unwrap().to_json();
    let target_json = h7_change.target.as_ref().unwrap().to_json();
    assert_ne!(baseline_json, target_json);
    assert_eq!(
        baseline_json["result"]["ok"]["$map"][2],
        json!(["version", 1])
    );
    assert_eq!(
        target_json["result"]["ok"]["$map"][2],
        json!(["version", 2])
    );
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
            .find(|o| o.category == Category::Excluded)
            .unwrap()
            .status,
        Status::Excluded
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
    assert!(new_req.target.is_some());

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

    // Extra unit also passes with all-preserve.
    let hidden = kernel.gate(unit("behaviors-extra")).unwrap();
    assert!(hidden.event.passed, "{:?}", hidden.event.reasons);
    assert_eq!(hidden.event.counts, BTreeMap::from([("match".into(), 3)]));

    let status = kernel.status(StatusRequest { unit: None }).unwrap();
    assert!(
        status
            .units
            .iter()
            .all(|entry| entry.status == UnitStatus::Verified)
    );

    // Evidence report binds all artifacts and kernel checks.
    let stored_report = fixture.read_object(visible.event.report_digest.as_deref().unwrap());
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
fn e1_through_e6_wrong_targets_are_rejected_with_exact_locations() {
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
        "after-call:$.result.error.native",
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
        .comparison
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
fn error_return_vs_exception_message_and_key_order_sensitivity() {
    let ids = scenario_ids();

    // 1. Return vs exception: returning None instead of raising KeyError fails at $.result.
    let ret_fixture = Fixture::new("target");
    let behaviors_path = ret_fixture.workspace.join("python/behaviors.py");
    let unedited_target = fs::read_to_string(&behaviors_path).unwrap();
    fs::write(
        &behaviors_path,
        unedited_target.replace("raise KeyError(\"empty value for key\")", "return None"),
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
    let msg_fixture = Fixture::new("target");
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
fn local_dependency_edit_invalidates_revisions_and_gate() {
    let fixture = Fixture::new("target");
    let mut kernel = fixture.init_discover_record();
    fixture.approve_contract(&mut kernel, "behaviors", &default_contract_text());
    let initial_gate = kernel.gate(unit("behaviors")).unwrap();
    assert!(initial_gate.event.passed);

    // 1. Editing the `prepare`-bound local dependency (`migrated/python/target_dep.py`) stales target.
    let target_dep = fixture.workspace.join("python/target_dep.py");
    let orig_target_dep = fs::read_to_string(&target_dep).unwrap();
    fs::write(
        &target_dep,
        format!("{orig_target_dep}\n# edited target dep\n"),
    )
    .unwrap();

    let status_after_target_dep = kernel
        .status(StatusRequest {
            unit: Some("behaviors".into()),
        })
        .unwrap();
    let entry = &status_after_target_dep.units[0];
    assert_eq!(entry.status, UnitStatus::Recorded);
    assert!(
        entry
            .reasons
            .iter()
            .any(|r| r == "target revision changed since gate"),
        "{:?}",
        entry.reasons
    );

    // TargetSide::run refuses stale revision after prepare.
    let mut target = fixture
        .load(Some(TARGET))
        .unwrap()
        .target(fixture.session());
    let prepared_rev = target.prepare("behaviors".into()).unwrap();
    fs::write(&target_dep, &orig_target_dep).unwrap();
    let run_err = target
        .run("behaviors".into(), prepared_rev, Vec::new())
        .unwrap_err();
    assert_eq!(run_err.message, "target revision changed after prepare");

    // Restoring `target_dep.py` returns the unit to Verified.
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

    // 2. Editing the manifest `files` + `env` dependency (`deps/shared_dep.py`) stales
    // both original and target revisions.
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
fn new_requirement_rejects_baseline_conflict() {
    let fixture = Fixture::new("target");
    let mut kernel = fixture.init_discover_record();
    let ids = scenario_ids();
    let baseline_sid = &ids["err_ok"];
    let conflicting = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "behaviors",
        "revision": 1,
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
        .propose_contract(ProposeContractRequest {
            unit: "behaviors".into(),
            contract: conflicting.to_string(),
            reason: "invalid new-requirement on baseline scenario".into(),
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
}
