//! End-to-end tests for Issue #120:
//! 1. Multi-source manifests, target source filtering, and `--source` pinned sessions.
//! 2. `ata init --manifest <path>`, default tool snapshotting (live edits ignored until
//!    `ata snapshot`), `--no-snapshot`, and verdict provenance.

use std::{fmt::Write as _, fs, path::Path, process::Command};

use ata_types::{
    json::{
        canonical_json, parse_strict,
        serde_json::{Value, json},
    },
    scenario::Scenario,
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
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ata"));
    cmd.arg("--json")
        .args(args)
        .current_dir(project)
        .env("XDG_DATA_HOME", data_home)
        .env_remove("ATA_TOOL_PATH");
    if let Some(path) = tool_path {
        cmd.env("ATA_TOOL_PATH", path);
    }
    let output = cmd.output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(exit),
        "args={args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stream = if exit == 2 {
        &output.stderr
    } else {
        &output.stdout
    };
    parse_strict(&String::from_utf8_lossy(stream)).unwrap()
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
        tool_dir.join("ata-tool.json"),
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
            "init",
            "--manifest",
            "tools/multi/ata-tool.json",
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

    let init = run_ata(
        project_a.path(),
        data_a.path(),
        None,
        &[
            "init",
            "--manifest",
            "tools/multi/ata-tool.json",
            "--target",
            "only-a",
            "--workspace",
            "migrated",
        ],
        0,
    );
    assert_eq!(init["session"]["manifest"], "tools/multi/ata-tool.json");
    assert_eq!(init["session"]["target"], "only-a");
    assert_eq!(init["session"]["snapshot"], true);

    let discovered = run_ata(project_a.path(), data_a.path(), None, &["discover"], 0);
    assert_eq!(
        discovered["units"],
        json!([
            {"id": "unit-a", "source": "py-a"},
            {"id": "unit-b", "source": "py-b"}
        ])
    );

    let status = run_ata(project_a.path(), data_a.path(), None, &["status"], 0);
    let units = status["units"].as_array().unwrap();
    assert_eq!(units.len(), 2);
    assert_eq!(units[0]["unit"], "unit-a");
    assert_eq!(units[0]["source"], "py-a");
    assert_eq!(units[0]["status"], "discovered");
    assert_eq!(units[1]["unit"], "unit-b");
    assert_eq!(units[1]["source"], "py-b");
    assert_eq!(units[1]["status"], "not-supported");
    assert!(
        units[1]["reasons"][0]
            .as_str()
            .unwrap()
            .contains("not supported by this target"),
        "{}",
        units[1]
    );

    // Bulk record skips `unit-b` and records only `unit-a`.
    let recorded = run_ata(project_a.path(), data_a.path(), None, &["record"], 0);
    assert_eq!(recorded["recorded"].as_array().unwrap().len(), 1);
    assert_eq!(recorded["recorded"][0]["unit"], "unit-a");

    // Explicit record / gate on `unit-b` is refused with `unsupported_source`.
    let rec_b = run_ata(
        project_a.path(),
        data_a.path(),
        None,
        &["record", "unit-b"],
        2,
    );
    assert_eq!(rec_b["code"], "unsupported_source");
    let gate_b = run_ata(
        project_a.path(),
        data_a.path(),
        None,
        &["gate", "unit-b"],
        2,
    );
    assert_eq!(gate_b["code"], "unsupported_source");

    // `unit-a` gates cleanly and verdict names its source and tool provenance.
    let gate_a = run_ata(
        project_a.path(),
        data_a.path(),
        None,
        &["gate", "unit-a"],
        0,
    );
    assert_eq!(gate_a["event"]["passed"], true);
    assert_eq!(gate_a["source"], "py-a");
    assert_eq!(gate_a["tool"]["origin"], "manifest");
    assert_eq!(gate_a["tool"]["reference"], "tools/multi/ata-tool.json");
    assert_eq!(gate_a["tool"]["snapshotted"], true);
    assert_eq!(gate_a["tool"]["snapshot_replaced"], false);

    // 2. Target `both` with `--source py-a`: pins the session to `py-a`.
    let project_b = TempDir::new().unwrap();
    let data_b = TempDir::new().unwrap();
    write_multi_source_project(project_b.path());

    let init_pinned = run_ata(
        project_b.path(),
        data_b.path(),
        None,
        &[
            "init",
            "--manifest",
            "tools/multi/ata-tool.json",
            "--target",
            "both",
            "--source",
            "py-a",
            "--workspace",
            "migrated",
        ],
        0,
    );
    assert_eq!(init_pinned["session"]["source"], "py-a");

    run_ata(project_b.path(), data_b.path(), None, &["discover"], 0);
    let status_pinned = run_ata(project_b.path(), data_b.path(), None, &["status"], 0);
    assert_eq!(status_pinned["units"][0]["status"], "discovered");
    assert_eq!(status_pinned["units"][1]["status"], "not-supported");
    assert!(
        status_pinned["units"][1]["reasons"][0]
            .as_str()
            .unwrap()
            .contains("not supported in this session"),
        "{}",
        status_pinned["units"][1]
    );

    let recorded_pinned = run_ata(project_b.path(), data_b.path(), None, &["record"], 0);
    assert_eq!(recorded_pinned["recorded"].as_array().unwrap().len(), 1);
    assert_eq!(recorded_pinned["recorded"][0]["unit"], "unit-a");
    let gate_pinned = run_ata(
        project_b.path(),
        data_b.path(),
        None,
        &["gate", "unit-a"],
        0,
    );
    assert_eq!(gate_pinned["event"]["passed"], true);
    assert_eq!(gate_pinned["source"], "py-a");

    // Human-readable gate output also names the unit's source, tool comparison, and provenance.
    let human = Command::new(env!("CARGO_BIN_EXE_ata"))
        .args(["gate", "unit-a"])
        .current_dir(project_b.path())
        .env("XDG_DATA_HOME", data_b.path())
        .env_remove("ATA_TOOL_PATH")
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(0));
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains("source: py-a"), "{text}");
    assert!(text.contains("comparison: tool combination"), "{text}");
    assert!(text.contains("snapshot sha256:"), "{text}");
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
            "init",
            "--manifest",
            "tools/multi/ata-tool.json",
            "--target",
            "only-a",
            "--workspace",
            "migrated",
        ],
        0,
    );
    run_ata(project.path(), data_home.path(), None, &["discover"], 0);
    run_ata(project.path(), data_home.path(), None, &["record"], 0);
    let gate1 = run_ata(
        project.path(),
        data_home.path(),
        None,
        &["gate", "unit-a"],
        0,
    );
    assert_eq!(gate1["event"]["passed"], true);
    assert_eq!(gate1["tool"]["origin"], "manifest");
    assert_eq!(gate1["tool"]["snapshotted"], true);
    assert_eq!(gate1["tool"]["snapshot_replaced"], false);
    assert_eq!(gate1["tool"]["replacement_count"], 0);

    // Edit the source manifest AND add a checker script on disk after init.
    let tool_dir = project.path().join("tools/multi");
    fs::write(
        tool_dir.join("checker.py"),
        "import json, sys\nsys.stdin.read()\nprint(json.dumps({'ok': {'claim': 'ok', 'status': 'pass'}}))\n",
    )
    .unwrap();
    let manifest_path = tool_dir.join("ata-tool.json");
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
    let checkers_before = run_ata(
        project.path(),
        data_home.path(),
        None,
        &["show", "checkers"],
        0,
    );
    assert_eq!(checkers_before["checkers"].as_array().unwrap().len(), 0);
    let gate_still_old = run_ata(
        project.path(),
        data_home.path(),
        None,
        &["gate", "unit-a"],
        0,
    );
    assert_eq!(gate_still_old["tool"]["snapshot_replaced"], false);
    assert_eq!(gate_still_old["tool"]["replacement_count"], 0);

    // Explicitly replace the snapshot on the local user channel.
    let snap = run_ata(project.path(), data_home.path(), None, &["snapshot"], 0);
    assert!(snap["replaces"].as_str().unwrap().starts_with("sha256:"));
    assert!(
        snap["snapshot_digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );

    // The edited manifest is now active and the verdict records the replacement.
    let checkers_after = run_ata(
        project.path(),
        data_home.path(),
        None,
        &["show", "checkers"],
        0,
    );
    assert_eq!(checkers_after["checkers"].as_array().unwrap().len(), 1);
    assert_eq!(checkers_after["checkers"][0]["name"], "smoke");

    let gate2 = run_ata(
        project.path(),
        data_home.path(),
        None,
        &["gate", "unit-a"],
        0,
    );
    assert_eq!(gate2["event"]["passed"], true);
    assert_eq!(gate2["tool"]["origin"], "manifest");
    assert_eq!(gate2["tool"]["snapshotted"], true);
    assert_eq!(gate2["tool"]["snapshot_replaced"], true);
    assert_eq!(gate2["tool"]["replacement_count"], 1);

    // 2. `--no-snapshot` session: runs from live files, refuses `ata snapshot`, and reports
    //    `snapshotted: false` in the verdict.
    let live_project = TempDir::new().unwrap();
    let live_data = TempDir::new().unwrap();
    write_multi_source_project(live_project.path());

    let live_init = run_ata(
        live_project.path(),
        live_data.path(),
        None,
        &[
            "init",
            "--manifest",
            "tools/multi/ata-tool.json",
            "--target",
            "only-a",
            "--workspace",
            "migrated",
            "--no-snapshot",
        ],
        0,
    );
    assert_eq!(live_init["session"]["snapshot"], false);

    // `ata snapshot` is refused on a `--no-snapshot` session.
    let refused_snap = run_ata(
        live_project.path(),
        live_data.path(),
        None,
        &["snapshot"],
        2,
    );
    assert_eq!(refused_snap["code"], "invalid_request");

    // Live edit to the manifest takes effect immediately without `ata snapshot`.
    let live_tool_dir = live_project.path().join("tools/multi");
    fs::write(
        live_tool_dir.join("checker.py"),
        "import json, sys\nsys.stdin.read()\nprint(json.dumps({'ok': {'claim': 'ok', 'status': 'pass'}}))\n",
    )
    .unwrap();
    let live_manifest_path = live_tool_dir.join("ata-tool.json");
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

    let live_checkers = run_ata(
        live_project.path(),
        live_data.path(),
        None,
        &["show", "checkers"],
        0,
    );
    assert_eq!(live_checkers["checkers"][0]["name"], "live-check");

    run_ata(
        live_project.path(),
        live_data.path(),
        None,
        &["discover"],
        0,
    );
    run_ata(live_project.path(), live_data.path(), None, &["record"], 0);
    let live_gate = run_ata(
        live_project.path(),
        live_data.path(),
        None,
        &["gate", "unit-a"],
        0,
    );
    assert_eq!(live_gate["event"]["passed"], true);
    assert_eq!(live_gate["tool"]["origin"], "manifest");
    assert_eq!(live_gate["tool"]["snapshotted"], false);
    assert_eq!(live_gate["tool"]["snapshot_replaced"], false);
}
