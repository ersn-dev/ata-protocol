//! End-to-end tests for Issue #120:
//! 1. Multi-source manifests, target source filtering, and `--source` pinned sessions.
//! 2. `ata start --manifest <path>`, default tool snapshotting (live edits ignored until
//!    `ata snapshot`), `--no-snapshot`, and verdict provenance.

use std::{fmt::Write as _, fs, path::Path, process::Command};

use ata_runtime::{Runtime, RuntimeConfig};
use ata_types::{
    api::{ApiError, ErrorCode, SnapshotCommit, SnapshotRequest, SnapshotResponse},
    json::{
        canonical_json, digest, parse_strict,
        serde_json::{Value, json},
    },
    scenario::Scenario,
    state::StagedObject,
};
use tempfile::TempDir;

const PROG_A: &str = "import sys\nsys.stdout.write('a:' + ' '.join(sys.argv[1:]) + '\\n')\n";
const PROG_B: &str = "import sys\nsys.stdout.write('b:' + ' '.join(sys.argv[1:]) + '\\n')\n";

fn pool(arg: &str) -> String {
    let body = json!({
        "steps": [{"action": "run", "input": {"$map": [["args", [arg]]]}}],
        "points": {"done": {"after_step": 0, "components": ["stdout", "exit_code"]}},
    });
    let scenario = Scenario::from_body(body).unwrap();
    let mut text = String::new();
    writeln!(text, "{}", canonical_json(&scenario.to_json()).unwrap()).unwrap();
    text
}

fn source_driver(file_key: &str) -> Value {
    json!({
        "name": "command",
        "version": "0.1.0",
        "execution": "batch",
        "command": ["ata", "driver", "command"],
        "files": [],
        "inputs": {"files": [file_key]},
        "slots": {
            "program": ["python3", {"file": file_key}],
            "observations": ["stdout", "exit_code"],
        },
    })
}

fn target_driver(artifact_key: &str) -> Value {
    json!({
        "name": "command",
        "version": "0.1.0",
        "execution": "batch",
        "command": ["ata", "driver", "command"],
        "files": [],
        "inputs": {"artifacts": [artifact_key]},
        "slots": {
            "program": ["python3", {"artifact": artifact_key}],
            "observations": ["stdout", "exit_code"],
        },
    })
}

fn run_ata(
    project: &Path,
    data_home: &Path,
    tool_path: Option<&Path>,
    args: &[&str],
    exit: i32,
) -> Value {
    let mut cmd = Command::new(ata_testkit::ata_bin());
    cmd.arg("--json")
        .args(args)
        .current_dir(project)
        .env("ATA_AUTHORITY_DIR", data_home)
        .env_remove("ATA_MANIFEST_PATH");
    if let Some(path) = tool_path {
        cmd.env("ATA_MANIFEST_PATH", path);
    }
    let output = cmd.output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(exit),
        "args={args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stream = if output.stdout.is_empty() {
        &output.stderr
    } else {
        &output.stdout
    };
    parse_strict(&String::from_utf8_lossy(stream)).unwrap()
}

/// `ata snapshot` as the user, without a terminal.
fn replace_snapshot(project: &Path, data_home: &Path) -> Result<SnapshotResponse, ApiError> {
    let config = RuntimeConfig {
        authority_dir: Some(data_home.to_owned()),
        ..RuntimeConfig::default()
    };
    Runtime::replace_snapshot(project.to_owned(), config)
}

fn write_multi_source_project(root: &Path) {
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/a.py"), PROG_A).unwrap();
    fs::write(root.join("src/b.py"), PROG_B).unwrap();

    fs::create_dir_all(root.join("migrated")).unwrap();
    fs::write(root.join("migrated/a.py"), PROG_A).unwrap();

    let tool_dir = root.join("tools/multi");
    fs::create_dir_all(&tool_dir).unwrap();
    fs::write(tool_dir.join("pool-a.jsonl"), pool("one")).unwrap();
    fs::write(tool_dir.join("pool-b.jsonl"), pool("two")).unwrap();

    let manifest = json!({
        "schema": "urn:ata-protocol:schema:manifest:0",
        "name": "multi-source",
        "version": "0.1.0",
        "operations": {
            "discover": {"mode": "default", "command": ["ata", "operation", "discover"]},
        },
        "sources": {
            "py-a": {"driver": source_driver("prog-a")},
            "py-b": {"driver": source_driver("prog-b")},
        },
        "targets": {
            "only-a": {
                "prepare": {
                    "mode": "default",
                    "command": ["ata", "operation", "prepare"],
                    "slots": {"artifacts": {"target": "a.py"}, "target_artifact": "target"},
                },
                "driver": target_driver("target"),
                "sources": {
                    "py-a": {},
                },
            },
            "both": {
                "prepare": {
                    "mode": "default",
                    "command": ["ata", "operation", "prepare"],
                    "slots": {"artifacts": {"target": "a.py"}, "target_artifact": "target"},
                },
                "driver": target_driver("target"),
                "sources": {
                    "py-a": {"compare": {"key_order": true, "messages": false}},
                    "py-b": {},
                },
            },
        },
        "files": {
            "pool-a": "pool-a.jsonl",
            "pool-b": "pool-b.jsonl",
            "prog-a": "../../src/a.py",
            "prog-b": "../../src/b.py",
        },
        "original_files": {
            "a": "src/a.py",
            "b": "src/b.py",
        },
        "scenario_pools": {
            "unit-a": {"pool": "pool-a", "source": "py-a"},
            "unit-b": {"pool": "pool-b", "source": "py-b"},
        },
    });
    fs::write(
        tool_dir.join("ata-manifest.json"),
        canonical_json(&manifest).unwrap(),
    )
    .unwrap();
}

#[test]
fn multi_source_target_filtering_and_source_pinned_session() {
    // 1. Target `only-a` accepts only `py-a`; `unit-b` (on `py-b`) is visible as not-supported
    //    and is never recorded or gated.
    let project_a = TempDir::new().unwrap();
    let data_a = TempDir::new().unwrap();
    write_multi_source_project(project_a.path());

    // Refuses `--source py-b` on target `only-a`.
    let refused = run_ata(
        project_a.path(),
        data_a.path(),
        None,
        &[
            "start",
            "--manifest",
            "tools/multi/ata-manifest.json",
            "--target",
            "only-a",
            "--source",
            "py-b",
            "--workspace",
            "migrated",
        ],
        2,
    );
    assert_eq!(refused["code"], "invalid_request");

    // `start` initializes, discovers all units, and records only supported `unit-a` (skipping `unit-b`).
    let started = run_ata(
        project_a.path(),
        data_a.path(),
        None,
        &[
            "start",
            "--manifest",
            "tools/multi/ata-manifest.json",
            "--target",
            "only-a",
            "--workspace",
            "migrated",
        ],
        0,
    );
    assert_eq!(
        started["session"]["manifest"],
        "tools/multi/ata-manifest.json"
    );
    assert_eq!(started["session"]["target"], "only-a");
    assert_eq!(started["session"]["snapshot"], true);
    assert_eq!(
        started["recording"]["recorded"].as_array().unwrap().len(),
        1
    );
    assert_eq!(started["recording"]["recorded"][0]["unit"], "unit-a");

    let units = started["units"].as_array().unwrap();
    assert_eq!(units[0]["source"], "py-a", "{started}");
    assert_eq!(units[1]["source"], "py-b", "{started}");

    let status = run_ata(project_a.path(), data_a.path(), None, &[], 0);
    let units = status["units"].as_array().unwrap();
    assert_eq!(units.len(), 2);
    assert_eq!(units[0]["unit"], "unit-a");
    assert_eq!(units[0]["state"], "not-checked");
    assert_eq!(units[0]["inputs"], 1);
    assert_eq!(units[1]["unit"], "unit-b");
    assert!(
        units[1]["unsupported"]
            .as_str()
            .unwrap()
            .contains("not supported by this target"),
        "{}",
        units[1]
    );

    // Explicit re-record / final check on `unit-b` is refused with `unsupported_source`.
    let rec_b = run_ata(
        project_a.path(),
        data_a.path(),
        None,
        &["start", "--again", "--part", "unit-b"],
        2,
    );
    assert_eq!(rec_b["code"], "unsupported_source");
    let gate_b = run_ata(
        project_a.path(),
        data_a.path(),
        None,
        &["--final", "unit-b"],
        2,
    );
    assert_eq!(gate_b["code"], "unsupported_source");

    // `unit-a` passes cleanly and the verdict names its tool provenance.
    let gate_a = run_ata(
        project_a.path(),
        data_a.path(),
        None,
        &["--final", "unit-a"],
        0,
    );
    assert_eq!(gate_a["units"][0]["event"]["passed"], true);
    assert_eq!(gate_a["units"][0]["tool"]["origin"], "manifest");
    assert_eq!(
        gate_a["units"][0]["tool"]["reference"],
        "tools/multi/ata-manifest.json"
    );
    assert_eq!(gate_a["units"][0]["tool"]["snapshotted"], true);
    assert_eq!(gate_a["units"][0]["tool"]["snapshot_replaced"], false);

    // 2. Target `both` with `--source py-a`: pins the session to `py-a`.
    let project_b = TempDir::new().unwrap();
    let data_b = TempDir::new().unwrap();
    write_multi_source_project(project_b.path());

    let started_pinned = run_ata(
        project_b.path(),
        data_b.path(),
        None,
        &[
            "start",
            "--manifest",
            "tools/multi/ata-manifest.json",
            "--target",
            "both",
            "--source",
            "py-a",
            "--workspace",
            "migrated",
        ],
        0,
    );
    assert_eq!(started_pinned["session"]["source"], "py-a");
    assert_eq!(
        started_pinned["recording"]["recorded"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(started_pinned["recording"]["recorded"][0]["unit"], "unit-a");

    let status_pinned = run_ata(project_b.path(), data_b.path(), None, &[], 0);
    assert_eq!(status_pinned["units"][0]["state"], "not-checked");
    assert!(
        status_pinned["units"][1]["unsupported"]
            .as_str()
            .unwrap()
            .contains("not supported in this session"),
        "{}",
        status_pinned["units"][1]
    );

    let gate_pinned = run_ata(
        project_b.path(),
        data_b.path(),
        None,
        &["--final", "unit-a"],
        0,
    );
    assert_eq!(gate_pinned["units"][0]["event"]["passed"], true);

    // The report for a person also names the tool comparison and the provenance.
    let human = Command::new(ata_testkit::ata_bin())
        .args(["--final", "unit-a", "--verbose"])
        .current_dir(project_b.path())
        .env("ATA_AUTHORITY_DIR", data_b.path())
        .env_remove("ATA_MANIFEST_PATH")
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(0));
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains("comparison: tool combination"), "{text}");
    assert!(text.contains("(snapshot sha256:"), "{text}");
}

#[test]
fn init_manifest_snapshot_isolation_replacement_and_no_snapshot() {
    // 1. Default snapshotted `--manifest` session: editing the manifest after init changes
    //    nothing until the user explicitly runs `ata snapshot`.
    let project = TempDir::new().unwrap();
    let data_home = TempDir::new().unwrap();
    write_multi_source_project(project.path());

    run_ata(
        project.path(),
        data_home.path(),
        None,
        &[
            "start",
            "--manifest",
            "tools/multi/ata-manifest.json",
            "--target",
            "only-a",
            "--workspace",
            "migrated",
        ],
        0,
    );
    let gate1 = run_ata(
        project.path(),
        data_home.path(),
        None,
        &["--final", "unit-a"],
        0,
    );
    assert_eq!(gate1["units"][0]["event"]["passed"], true);
    assert_eq!(gate1["units"][0]["tool"]["origin"], "manifest");
    assert_eq!(gate1["units"][0]["tool"]["snapshotted"], true);
    assert_eq!(gate1["units"][0]["tool"]["snapshot_replaced"], false);
    assert_eq!(gate1["units"][0]["tool"]["replacement_count"], 0);

    // Edit the source manifest AND add a checker script on disk after init.
    let tool_dir = project.path().join("tools/multi");
    fs::write(
        tool_dir.join("checker.py"),
        "import json, sys\nsys.stdin.read()\nprint(json.dumps({'ok': {'claim': 'ok', 'status': 'pass'}}))\n",
    )
    .unwrap();
    let manifest_path = tool_dir.join("ata-manifest.json");
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["targets"]["only-a"]["files"] = json!({"checker": "checker.py"});
    manifest["targets"]["only-a"]["checkers"] = json!({
        "smoke": {
            "version": "0.1.0",
            "command": ["python3", {"file": "checker"}],
            "files": ["checker"],
        }
    });
    fs::write(&manifest_path, canonical_json(&manifest).unwrap()).unwrap();

    // Nothing changes while running from the snapshot.
    let checkers_before = run_ata(project.path(), data_home.path(), None, &[], 0);
    assert_eq!(checkers_before["checkers"].as_array().unwrap().len(), 0);
    let gate_still_old = run_ata(
        project.path(),
        data_home.path(),
        None,
        &["--final", "unit-a"],
        0,
    );
    assert_eq!(
        gate_still_old["units"][0]["tool"]["snapshot_replaced"],
        false
    );
    assert_eq!(gate_still_old["units"][0]["tool"]["replacement_count"], 0);

    // Explicitly replace the snapshot on the local user channel.
    let snap = replace_snapshot(project.path(), data_home.path()).unwrap();
    assert!(snap.replaces.unwrap().starts_with("sha256:"));
    assert!(snap.snapshot_digest.starts_with("sha256:"));

    // The edited manifest is now active and the verdict records the replacement.
    let checkers_after = run_ata(project.path(), data_home.path(), None, &[], 0);
    assert_eq!(checkers_after["checkers"].as_array().unwrap().len(), 1);
    assert_eq!(checkers_after["checkers"][0]["name"], "smoke");

    let gate2 = run_ata(
        project.path(),
        data_home.path(),
        None,
        &["--final", "unit-a"],
        0,
    );
    assert_eq!(gate2["units"][0]["event"]["passed"], true);
    assert_eq!(gate2["units"][0]["tool"]["origin"], "manifest");
    assert_eq!(gate2["units"][0]["tool"]["snapshotted"], true);
    assert_eq!(gate2["units"][0]["tool"]["snapshot_replaced"], true);
    assert_eq!(gate2["units"][0]["tool"]["replacement_count"], 1);

    // 2. `--no-snapshot` session: runs from live files, refuses `ata snapshot`, and reports
    //    `snapshotted: false` in the verdict.
    let live_project = TempDir::new().unwrap();
    let live_data = TempDir::new().unwrap();
    write_multi_source_project(live_project.path());

    let live_start = run_ata(
        live_project.path(),
        live_data.path(),
        None,
        &[
            "start",
            "--manifest",
            "tools/multi/ata-manifest.json",
            "--target",
            "only-a",
            "--workspace",
            "migrated",
            "--no-snapshot",
        ],
        0,
    );
    assert_eq!(live_start["session"]["snapshot"], false);

    // `ata snapshot` is refused on a `--no-snapshot` session.
    let refused_snap = replace_snapshot(live_project.path(), live_data.path()).unwrap_err();
    assert_eq!(refused_snap.code, ErrorCode::InvalidRequest);
    assert!(
        refused_snap.message.contains("--no-snapshot"),
        "{refused_snap}"
    );

    // Live edit to the manifest takes effect immediately without `ata snapshot`.
    let live_tool_dir = live_project.path().join("tools/multi");
    fs::write(
        live_tool_dir.join("checker.py"),
        "import json, sys\nsys.stdin.read()\nprint(json.dumps({'ok': {'claim': 'ok', 'status': 'pass'}}))\n",
    )
    .unwrap();
    let live_manifest_path = live_tool_dir.join("ata-manifest.json");
    let mut live_manifest =
        parse_strict(&fs::read_to_string(&live_manifest_path).unwrap()).unwrap();
    live_manifest["targets"]["only-a"]["files"] = json!({"checker": "checker.py"});
    live_manifest["targets"]["only-a"]["checkers"] = json!({
        "live-check": {
            "version": "0.1.0",
            "command": ["python3", {"file": "checker"}],
            "files": ["checker"],
        }
    });
    fs::write(&live_manifest_path, canonical_json(&live_manifest).unwrap()).unwrap();

    let live_checkers = run_ata(live_project.path(), live_data.path(), None, &[], 0);
    assert_eq!(live_checkers["checkers"][0]["name"], "live-check");

    let live_gate = run_ata(
        live_project.path(),
        live_data.path(),
        None,
        &["--final", "unit-a"],
        0,
    );
    assert_eq!(live_gate["units"][0]["event"]["passed"], true);
    assert_eq!(live_gate["units"][0]["tool"]["origin"], "manifest");
    assert_eq!(live_gate["units"][0]["tool"]["snapshotted"], false);
    assert_eq!(live_gate["units"][0]["tool"]["snapshot_replaced"], false);
}

/// Every file under `directory` named by the hex of `digest`.
fn stored_object(directory: &Path, digest: &str) -> String {
    let hex = &digest["sha256:".len()..];
    let mut folders = vec![directory.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.to_str().unwrap().ends_with(hex) {
                return fs::read_to_string(path).unwrap();
            }
        }
    }
    panic!("no object {digest}");
}

#[test]
fn a_pinned_manifest_that_is_refused_now_can_be_replaced() {
    let project = TempDir::new().unwrap();
    let data_home = TempDir::new().unwrap();
    write_multi_source_project(project.path());
    let start = [
        "start",
        "--manifest",
        "tools/multi/ata-manifest.json",
        "--target",
        "only-a",
        "--workspace",
        "migrated",
    ];
    run_ata(project.path(), data_home.path(), None, &start, 0);

    // Pin what an older ATA accepted: a manifest with the operation `context`.
    let log = fs::read_to_string(project.path().join(".ata/log.jsonl")).unwrap();
    let pinned = log
        .split("\"snapshot_digest\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap();
    let objects = project.path().join(".ata/objects");
    let mut descriptor = parse_strict(&stored_object(&objects, pinned)).unwrap();
    let former = descriptor["manifest"].as_str().unwrap().to_owned();
    let mut manifest = parse_strict(&stored_object(&objects, &former)).unwrap();
    manifest["operations"]["context"] = json!({"mode": "own", "command": ["true"]});
    let manifest = canonical_json(&manifest).unwrap();
    descriptor["manifest"] = json!(digest(&manifest));
    let descriptor = canonical_json(&descriptor).unwrap();
    let config = RuntimeConfig {
        authority_dir: Some(data_home.path().to_owned()),
        ..RuntimeConfig::default()
    };
    let mut runtime = ata_runtime::open(project.path().to_owned(), config).unwrap();
    runtime
        .api()
        .replace_snapshot(SnapshotRequest {
            commit: SnapshotCommit {
                snapshot_digest: digest(&descriptor),
                objects: vec![
                    StagedObject::text(digest(&manifest), manifest),
                    StagedObject::text(digest(&descriptor), descriptor),
                ],
            },
        })
        .unwrap();
    drop(runtime);
    let refused = run_ata(project.path(), data_home.path(), None, &[], 2);
    assert_eq!(refused["code"], "side_failure", "{refused}");

    // The live manifest has no `context`, so it can be pinned.
    replace_snapshot(project.path(), data_home.path()).unwrap();
    let gate = run_ata(
        project.path(),
        data_home.path(),
        None,
        &["--final", "unit-a"],
        0,
    );
    assert_eq!(gate["units"][0]["event"]["passed"], true);
}
