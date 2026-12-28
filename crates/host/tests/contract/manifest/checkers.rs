//! Checker manifests: parsing, identities, request validation and evidence stamping.

use std::{collections::BTreeMap, fs, path::PathBuf};

use ata_types::{
    json::serde_json::{self, Value as Json, json},
    sides::{CheckerRequest, EvidenceStatus, TargetSide},
};

use ata_host::{MANIFEST_FILE, Tool, ToolSession};

use crate::{byte_digest, json};

struct CheckerFixture {
    dir: tempfile::TempDir,
    workspace: PathBuf,
}

impl CheckerFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("migrated");
        fs::create_dir_all(&workspace).unwrap();
        Self { dir, workspace }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn write(&self, rel: &str, contents: impl AsRef<[u8]>) {
        let path = self.dir.path().join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn write_out(&self, rel: &str, contents: impl AsRef<[u8]>) {
        let path = self.workspace.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn base_manifest(&self) -> Json {
        self.write(
            "stub.py",
            "import sys; sys.stdin.read(); print('{\"ok\":{}}')\n",
        );
        self.write(
            "prep.py",
            r#"
import json, sys
sys.stdin.read()
print(json.dumps({"ok": {"artifacts": {"target": "target.bin", "extra": "extra.bin"}, "target_artifact": "target"}}))
"#,
        );
        self.write("pool.jsonl", "{}\n");
        self.write("helper.txt", "helper-v1");
        self.write("cargo.lock", "lock-v1");
        self.write(
            "verify.py",
            r#"
import json, pathlib, sys
req = json.load(sys.stdin)
pathlib.Path(sys.argv[1]).write_text(json.dumps(req, sort_keys=True), encoding="utf-8")
print(json.dumps({"ok": {"claim": "checked all scenarios", "status": "pass"}}))
"#,
        );
        self.write_out("target.bin", b"target-binary-v1");
        self.write_out("extra.bin", b"extra-artifact-v1");

        let mut manifest = json!({
            "schema": "urn:ata-protocol:schema:manifest:0",
            "name": "calc",
            "version": "0.1.0",
            "original_files": {"calc": "src/calc.py"}
        });
        manifest["files"] = json!({
            "stub": "stub.py",
            "prep": "prep.py",
            "pool": "pool.jsonl",
            "helper": "helper.txt",
            "checker-script": "verify.py"
        });
        manifest["lock_files"] = json!({
            "cargo": "cargo.lock"
        });
        manifest["scenario_pools"] = json!({"calc": "pool"});
        manifest["operations"] = json!({
            "discover": {"mode": "own", "command": ["python3", "stub.py"]}
        });
        manifest["sources"] = json!({"original": {"driver": {
            "name": "stub-orig",
            "version": "1",
            "execution": "batch",
            "command": ["python3", "stub.py"],
            "files": ["stub"],
            "slots": {"observations": ["result"]}
        }}});
        manifest["targets"] = json!({"target": {
            "prepare": {"mode": "own", "command": ["python3", "prep.py"]},
            "driver": {
                "name": "stub-target",
                "version": "1",
                "execution": "batch",
                "command": ["python3", "stub.py"],
                "files": ["stub"],
                "slots": {"observations": ["result"]}
            },
            "checkers": {
                "zeta": {
                    "version": "1.0.0",
                    "command": ["python3", "verify.py", "captured.json"],
                    "files": ["checker-script"],
                    "inputs": {
                        "files": ["helper"],
                        "lock_files": ["cargo"],
                        "artifacts": ["target"]
                    },
                    "slots": {"strict": true},
                    "x-owner": "team"
                },
                "alpha": {
                    "version": "0.2.0",
                    "command": ["python3", "stub.py"],
                    "files": ["stub"]
                }
            }
        }});
        manifest
    }

    fn load(&self, manifest: &Json) -> Result<Tool, ata_types::sides::SideError> {
        self.write(MANIFEST_FILE, manifest.to_string());
        Tool::load(self.dir.path().join(MANIFEST_FILE), "calc".into(), None)
    }

    fn session(&self) -> ToolSession {
        ToolSession {
            root: self.root(),
            workspace: self.workspace.canonicalize().unwrap(),
            target: "target".into(),
            source: None,
        }
    }
}

fn digest(ch: char) -> String {
    format!("sha256:{}", ch.to_string().repeat(64))
}

fn sample_request(checker: &str) -> CheckerRequest {
    CheckerRequest {
        check: "ext-check".into(),
        kind: "x-custom".into(),
        checker: checker.into(),
        scenario_ids: vec![digest('b'), digest('a'), digest('b')],
        kernel_bound: BTreeMap::from([
            ("policy".into(), digest('1')),
            ("contract".into(), digest('2')),
            ("baseline-set".into(), digest('3')),
        ]),
        bound_keys: vec![
            "manifest".into(),
            "scenario-pool".into(),
            "target-artifact".into(),
            "policy".into(),
            "contract".into(),
            "baseline-set".into(),
            "file.helper".into(),
            "lock.cargo".into(),
            "prepared.extra".into(),
            "policy".into(),
        ],
    }
}

#[test]
fn checkers_manifest_parsing_validation_and_sorted_identities() {
    let fixture = CheckerFixture::new();
    let base = fixture.base_manifest();
    let tool = fixture.load(&base).unwrap();
    let target = tool.target(fixture.session());

    let ids = target.checkers().unwrap();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0].name, "alpha");
    assert_eq!(ids[0].version, "0.2.0");
    assert_eq!(ids[1].name, "zeta");
    assert_eq!(ids[1].version, "1.0.0");
    let root = fixture.root();
    let components = &base["targets"]["target"]["checkers"];
    assert_eq!(
        ids[0].digest,
        json::json_digest(&json!({
            "entry": components["alpha"],
            "files": {"stub": byte_digest(&root.join("stub.py")).unwrap()}
        }))
        .unwrap()
    );
    assert_eq!(
        ids[1].digest,
        json::json_digest(&json!({
            "entry": components["zeta"],
            "files": {"checker-script": byte_digest(&root.join("verify.py")).unwrap()}
        }))
        .unwrap()
    );

    // Editing a checker's configuration changes its identity digest and no other checker's.
    let edits: [(&str, Json); 5] = [
        ("command", json!(["python3", "verify.py", "other.json"])),
        ("slots", json!({"strict": false})),
        ("inputs", json!({"files": ["helper"]})),
        ("version", json!("1.0.1")),
        ("x-owner", json!("other")),
    ];
    for (member, value) in edits {
        let mut edited = base.clone();
        edited["targets"]["target"]["checkers"]["zeta"][member] = value;
        let edited_ids = fixture
            .load(&edited)
            .unwrap()
            .target(fixture.session())
            .checkers()
            .unwrap();
        assert_eq!(edited_ids[0].digest, ids[0].digest, "{member}");
        assert_ne!(edited_ids[1].digest, ids[1].digest, "{member}");
    }
    let target = fixture.load(&base).unwrap().target(fixture.session());

    // Changing a checker's implementation file changes its identity digest.
    fixture.write(
        "verify.py",
        "print('{\"ok\":{\"claim\":\"changed\",\"status\":\"pass\"}}')\n",
    );
    let updated_ids = target.checkers().unwrap();
    assert_eq!(updated_ids[0].digest, ids[0].digest);
    assert_ne!(updated_ids[1].digest, ids[1].digest);

    // Editing the manifest on disk after load fails checkers() freshness check.
    let mut modified = base.clone();
    modified["version"] = json!("9.9.9");
    fixture.write(MANIFEST_FILE, modified.to_string());
    let err = target.checkers().unwrap_err();
    assert!(err.message.contains("tool manifest changed after binding"));

    // Invalid checker manifests are rejected cleanly.
    let invalid_cases: Vec<(Json, &str)> = vec![
        (json!([]), "checkers must be an object"),
        (
            json!({"BadName": {"version": "1", "command": ["python3", "stub.py"], "files": ["stub"]}}),
            "invalid checker name",
        ),
        (
            json!({"v": {"command": ["python3", "stub.py"], "files": ["stub"]}}),
            "missing member \"version\"",
        ),
        (
            json!({"v": {"version": "1", "command": ["python3", "stub.py"], "files": []}}),
            "checker files must not be empty",
        ),
        (
            json!({"v": {"version": "1", "command": ["python3", "stub.py"], "files": ["missing"]}}),
            "unknown checker file binding",
        ),
        (
            json!({"v": {"version": "1", "command": ["python3", "stub.py"], "files": ["stub", "stub"]}}),
            "duplicate checker file binding",
        ),
        (
            json!({"v": {"version": "1", "command": ["python3", "bin/verify.py"], "files": ["stub"]}}),
            "has no file binding",
        ),
        (
            json!({"v": {"version": "1", "command": ["python3", "stub.py"], "files": ["stub"], "slots": "bad"}}),
            "checker slots must be an object",
        ),
        (
            json!({"v": {"version": "1", "command": ["python3", "stub.py"], "files": ["stub"], "inputs": {"unknown": []}}}),
            "unexpected member \"unknown\"",
        ),
        (
            json!({"v": {"version": "1", "command": ["python3", "stub.py"], "files": ["stub"], "inputs": {"files": ["missing"]}}}),
            "unknown checker input file binding",
        ),
        (
            json!({"v": {"version": "1", "command": ["python3", "stub.py"], "files": ["stub"], "inputs": {"lock_files": ["missing"]}}}),
            "unknown checker input lock_file binding",
        ),
        (
            json!({"v": {"version": "1", "command": ["python3", "stub.py"], "files": ["stub"], "inputs": {"artifacts": ["BadArtifact"]}}}),
            "invalid checker input artifact binding name",
        ),
        (
            json!({"v": {"version": "1", "command": ["python3", "stub.py"], "files": ["stub"], "inputs": {"artifacts": ["a", "a"]}}}),
            "duplicate checker input artifact binding",
        ),
    ];

    for (checkers_json, expected) in invalid_cases {
        let mut manifest = base.clone();
        manifest["targets"]["target"]["checkers"] = checkers_json;
        let Err(err) = fixture.load(&manifest) else {
            panic!("expected invalid checker manifest ({expected}) to fail");
        };
        assert!(
            err.message.contains(expected),
            "{expected}: {}",
            err.message
        );
    }

    // Command args may reference inputs.files as well as checker.files.
    let mut manifest = base;
    manifest["targets"]["target"]["checkers"]["with_input_arg"] = json!({
        "version": "1",
        "command": ["python3", "stub.py", "helper.txt"],
        "files": ["stub"],
        "inputs": {"files": ["helper"]}
    });
    assert!(fixture.load(&manifest).is_ok());
}

#[test]
fn run_check_passes_request_and_stamps_evidence_item() {
    let fixture = CheckerFixture::new();
    let manifest = fixture.base_manifest();
    let tool = fixture.load(&manifest).unwrap();
    let mut target = tool.target(fixture.session());
    let revision = target.prepare("calc".into()).unwrap();

    let checker_id = target
        .checkers()
        .unwrap()
        .into_iter()
        .find(|v| v.name == "zeta")
        .unwrap();

    let request = sample_request("zeta");
    let item = target.run_check("calc".into(), revision, request).unwrap();

    let expected_scenarios = json::json_digest(&json!([digest('a'), digest('b')])).unwrap();
    assert_eq!(item.schema, "urn:ata-protocol:schema:evidence:1");
    assert_eq!(item.check.as_deref(), Some("ext-check"));
    assert_eq!(item.kind, "x-custom");
    assert_eq!(item.claim, "checked all scenarios");
    assert_eq!(item.scenarios_digest, expected_scenarios);
    assert_eq!(item.checker, checker_id);
    assert_eq!(item.status, EvidenceStatus::Pass);

    let root = fixture.root();
    let workspace = fixture.workspace.canonicalize().unwrap();
    assert_eq!(
        item.bound.get("manifest").unwrap(),
        &json::json_digest(&manifest).unwrap()
    );
    assert_eq!(
        item.bound.get("scenario-pool").unwrap(),
        &byte_digest(&root.join("pool.jsonl")).unwrap()
    );
    assert_eq!(
        item.bound.get("target-artifact").unwrap(),
        &byte_digest(&workspace.join("target.bin")).unwrap()
    );
    assert_eq!(item.bound.get("policy").unwrap(), &digest('1'));
    assert_eq!(item.bound.get("contract").unwrap(), &digest('2'));
    assert_eq!(item.bound.get("baseline-set").unwrap(), &digest('3'));
    assert_eq!(
        item.bound.get("file.helper").unwrap(),
        &byte_digest(&root.join("helper.txt")).unwrap()
    );
    assert_eq!(
        item.bound.get("lock.cargo").unwrap(),
        &byte_digest(&root.join("cargo.lock")).unwrap()
    );
    assert_eq!(
        item.bound.get("prepared.extra").unwrap(),
        &byte_digest(&workspace.join("extra.bin")).unwrap()
    );

    let captured: Json =
        serde_json::from_str(&fs::read_to_string(root.join("captured.json")).unwrap()).unwrap();
    assert_eq!(
        captured["schema"],
        "urn:ata-protocol:schema:checker-request:0"
    );
    let schema: Json = serde_json::from_str(include_str!(
        "../../../../../schemas/checker-request.schema.json"
    ))
    .unwrap();
    let validator = jsonschema::options().build(&schema).unwrap();
    let errors: Vec<_> = validator
        .iter_errors(&captured)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(captured["check"], "ext-check");
    assert_eq!(captured["kind"], "x-custom");
    assert_eq!(captured["checker"], json!(checker_id));
    assert_eq!(captured["scenario_ids"], json!([digest('a'), digest('b')]));
    assert_eq!(captured["slots"], json!({"strict": true}));
    assert_eq!(
        captured["bindings"],
        json!({
            "files": {
                "checker-script": root.join("verify.py").to_str().unwrap(),
                "helper": root.join("helper.txt").to_str().unwrap()
            },
            "lock_files": {
                "cargo": root.join("cargo.lock").to_str().unwrap()
            },
            "artifacts": {
                "target": workspace.join("target.bin").to_str().unwrap()
            }
        })
    );
    assert!(captured.get("arm").is_none());
    assert!(captured.get("hidden").is_none());
}

#[test]
fn run_check_handles_fail_and_rejects_relabeling_and_tampering() {
    let fixture = CheckerFixture::new();
    let manifest = fixture.base_manifest();

    // Failing checker returns EvidenceStatus::Fail with host-stamped fields.
    fixture.write(
        "verify.py",
        r#"
import json, sys
sys.stdin.read()
print(json.dumps({"ok": {"claim": "counterexample found", "status": "fail", "x-detail": {"n": 1}}}))
"#,
    );
    let tool = fixture.load(&manifest).unwrap();
    let mut target = tool.target(fixture.session());
    let revision = target.prepare("calc".into()).unwrap();
    let item = target
        .run_check("calc".into(), revision.clone(), sample_request("zeta"))
        .unwrap();
    assert_eq!(item.status, EvidenceStatus::Fail);
    assert_eq!(item.claim, "counterexample found");
    assert_eq!(item.check.as_deref(), Some("ext-check"));

    // Invalid checker replies (relabeling attempts, invalid status, empty claim, error, exit != 0).
    for (script, expected) in [
        (
            r#"import json, sys; sys.stdin.read(); print(json.dumps({"ok": {"claim": "c", "status": "pass", "check": "other"}}))"#,
            "unexpected member \"check\"",
        ),
        (
            r#"import json, sys; sys.stdin.read(); print(json.dumps({"ok": {"claim": "c", "status": "not-run"}}))"#,
            "must be \"pass\" or \"fail\"",
        ),
        (
            r#"import json, sys; sys.stdin.read(); print(json.dumps({"ok": {"claim": "", "status": "pass"}}))"#,
            "checker claim must be a nonempty string",
        ),
        (
            r#"import json, sys; sys.stdin.read(); print(json.dumps({"error": {"code": "bad", "message": "nope"}}))"#,
            "checker: bad: nope",
        ),
        (
            "import sys; sys.stdin.read(); sys.exit(3)",
            "command exited",
        ),
    ] {
        fixture.write("verify.py", script);
        let tool = fixture.load(&manifest).unwrap();
        let mut target = tool.target(fixture.session());
        let rev = target.prepare("calc".into()).unwrap();
        let err = target
            .run_check("calc".into(), rev, sample_request("zeta"))
            .unwrap_err();
        assert!(
            err.message.contains(expected),
            "{expected}: {}",
            err.message
        );
    }

    // Mutating a bound file before run_check fails ensure_revision.
    fixture.write(
        "verify.py",
        r#"import json, sys; sys.stdin.read(); print(json.dumps({"ok": {"claim": "ok", "status": "pass"}}))"#,
    );
    let tool = fixture.load(&manifest).unwrap();
    let mut target = tool.target(fixture.session());
    let rev = target.prepare("calc".into()).unwrap();
    fixture.write_out("target.bin", b"tampered-before");
    let err = target
        .run_check("calc".into(), rev, sample_request("zeta"))
        .unwrap_err();
    assert!(
        err.message
            .contains("target revision changed after prepare")
    );

    // Mutating a prepared artifact during checker execution fails post-run reinspection.
    fixture.write_out("target.bin", b"target-binary-v1");
    fixture.write(
        "verify.py",
        r#"
import json, pathlib, sys
req = json.load(sys.stdin)
pathlib.Path(req["bindings"]["artifacts"]["target"]).write_bytes(b"mutated-during")
print(json.dumps({"ok": {"claim": "ok", "status": "pass"}}))
"#,
    );
    let tool = fixture.load(&manifest).unwrap();
    let mut target = tool.target(fixture.session());
    let rev = target.prepare("calc".into()).unwrap();
    let err = target
        .run_check("calc".into(), rev, sample_request("zeta"))
        .unwrap_err();
    assert!(
        err.message
            .contains("target revision changed after prepare")
    );
}

#[test]
fn run_check_rejects_invalid_requests_and_missing_inputs() {
    let fixture = CheckerFixture::new();
    let mut manifest = fixture.base_manifest();
    manifest["targets"]["target"]["checkers"]["needs-missing-art"] = json!({
        "version": "1",
        "command": ["python3", "stub.py"],
        "files": ["stub"],
        "inputs": {"artifacts": ["absent"]}
    });
    let tool = fixture.load(&manifest).unwrap();
    let mut target = tool.target(fixture.session());

    // Calling run_check before prepare fails.
    let err = target
        .run_check("calc".into(), digest('0'), sample_request("zeta"))
        .unwrap_err();
    assert!(err.message.contains("not prepared"));

    let rev = target.prepare("calc".into()).unwrap();

    // Missing input artifact in prepared.artifacts fails.
    let mut req = sample_request("needs-missing-art");
    req.bound_keys = vec![];
    let err = target
        .run_check("calc".into(), rev.clone(), req)
        .unwrap_err();
    assert!(err.message.contains("missing prepared artifact"));

    // Unknown checker, invalid check/kind, empty/bad scenarios, missing/invalid bound keys fail.
    let bad_requests = [
        (
            CheckerRequest {
                checker: "unknown".into(),
                ..sample_request("zeta")
            },
            "unknown checker",
        ),
        (
            CheckerRequest {
                check: "BadCheck".into(),
                ..sample_request("zeta")
            },
            "invalid checker check name",
        ),
        (
            CheckerRequest {
                kind: "bogus".into(),
                ..sample_request("zeta")
            },
            "invalid checker check kind",
        ),
        (
            CheckerRequest {
                scenario_ids: vec![],
                ..sample_request("zeta")
            },
            "scenario_ids must not be empty",
        ),
        (
            CheckerRequest {
                scenario_ids: vec!["not-a-digest".into()],
                ..sample_request("zeta")
            },
            "invalid checker scenario_id",
        ),
        (
            CheckerRequest {
                bound_keys: vec!["unknown-key".into()],
                ..sample_request("zeta")
            },
            "unsupported checker binding key",
        ),
        (
            CheckerRequest {
                kernel_bound: BTreeMap::new(),
                bound_keys: vec!["policy".into()],
                ..sample_request("zeta")
            },
            "missing kernel binding",
        ),
        (
            CheckerRequest {
                kernel_bound: BTreeMap::from([("policy".into(), "bad".into())]),
                bound_keys: vec!["policy".into()],
                ..sample_request("zeta")
            },
            "invalid digest for kernel binding",
        ),
    ];
    for (bad, expected) in bad_requests {
        let err = target
            .run_check("calc".into(), rev.clone(), bad)
            .unwrap_err();
        assert!(
            err.message.contains(expected),
            "{expected}: {}",
            err.message
        );
    }

    // Also test missing target_artifact when "target-artifact" is requested.
    fixture.write(
        "prep.py",
        r#"import json, sys; sys.stdin.read(); print(json.dumps({"ok": {"artifacts": {"target": "target.bin", "extra": "extra.bin"}}}))"#,
    );
    let rev2 = target.prepare("calc".into()).unwrap();
    let err = target
        .run_check("calc".into(), rev2, sample_request("zeta"))
        .unwrap_err();
    assert!(
        err.message.contains("missing prepared target_artifact"),
        "{}",
        err.message
    );
}

#[test]
fn evidence_can_bind_shared_and_artifact_folders_but_no_checker_receives_one() {
    let fixture = CheckerFixture::new();
    let mut manifest = fixture.base_manifest();
    manifest["shared_files"] = json!({"data": "data", "one": "helper.txt"});
    fixture.write("data/rate.txt", "3");
    fixture.write_out("pkg/mod.py", "mod");
    let reply = |artifacts: Json| {
        let ok = json!({"ok": {"artifacts": artifacts}}).to_string();
        fixture.write(
            "prep.py",
            format!("import sys; sys.stdin.read(); print({ok:?})\n"),
        );
    };
    let check = |keys: &[&str]| {
        let tool = fixture.load(&manifest).unwrap();
        let mut target = tool.target(fixture.session());
        let revision = target.prepare("calc".into()).unwrap();
        let mut request = sample_request("zeta");
        request.bound_keys = keys.iter().map(|key| (*key).to_owned()).collect();
        target
            .run_check("calc".into(), revision, request)
            .map_err(|err| err.message)
    };
    reply(json!({"target": "target.bin", "pkg": "pkg"}));
    let bound = check(&["shared.data", "shared.one", "prepared.pkg"])
        .unwrap()
        .bound;
    let folder = |path: &str, content: &str| {
        let entries = json!({path: {"digest": ata_types::json::digest(content)}});
        json::json_digest(&json!({"format": "folder/0", "entries": entries})).unwrap()
    };
    assert_eq!(bound["shared.data"], folder("rate.txt", "3"));
    assert_eq!(bound["prepared.pkg"], folder("mod.py", "mod"));
    assert_eq!(
        bound["shared.one"],
        byte_digest(&fixture.root().join("helper.txt")).unwrap()
    );
    let err = check(&["shared.other"]).unwrap_err();
    assert!(err.contains("unknown shared_files key \"other\""), "{err}");

    reply(json!({"target": "."}));
    let err = check(&[]).unwrap_err();
    assert!(err.contains("a checker can receive files only"), "{err}");
}
