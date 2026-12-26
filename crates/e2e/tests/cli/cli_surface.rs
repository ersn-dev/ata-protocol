//! Integration tests for the Issue #133 CLI surface, grouping, auto-discover,
//! multi-unit defaults, and `Next:` guidance hints.

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use ata_testkit::{INC_PROGRAM, install_test_tool};
use ata_types::json::{
    canonical_json, parse_strict,
    serde_json::{Value, json},
};
use tempfile::TempDir;

fn ata_cmd(project: &Path, tool_root: &Path, auth: &Path) -> Command {
    let mut cmd = Command::new(ata_testkit::ata_bin());
    cmd.arg("--project")
        .arg(project)
        .arg("--authority")
        .arg(auth)
        .env("ATA_TOOL_PATH", tool_root);
    cmd
}

fn run_json(
    project: &Path,
    tool_root: &Path,
    auth: &Path,
    args: &[&str],
    expected_exit: i32,
) -> Value {
    let output = ata_cmd(project, tool_root, auth)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(expected_exit),
        "args={args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stream = if expected_exit == 2 {
        &output.stderr
    } else {
        &output.stdout
    };
    parse_strict(&String::from_utf8_lossy(stream)).unwrap()
}

fn run_human(
    project: &Path,
    tool_root: &Path,
    auth: &Path,
    args: &[&str],
    expected_exit: i32,
) -> Output {
    let output = ata_cmd(project, tool_root, auth)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(expected_exit),
        "args={args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    output
}

#[test]
fn help_hides_internal_hosts_groups_commands_and_marks_advanced_flags() {
    let out = Command::new(ata_testkit::ata_bin())
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout).unwrap();

    // Grouped headings present.
    for heading in [
        "Setup & Recording:",
        "Verification:",
        "Review & Trust:",
        "Inspection & Authoring:",
        "Options:",
        "Advanced:",
        "Workflow:",
    ] {
        assert!(help.contains(heading), "missing heading {heading}:\n{help}");
    }
    assert!(help.contains("\n  start "), "{help}");
    assert!(help.contains("\n  add "), "{help}");
    // Internal host subcommands hidden from top-level help.
    for hidden in ["\n  operation ", "\n  driver ", "\n  fuzzer "] {
        assert!(
            !help.contains(hidden),
            "unexpected hidden command {hidden}:\n{help}"
        );
    }
    // Agent-first workflow in after-help.
    assert!(help.contains("ata-mcp"), "{help}");
    assert!(help.contains("ata confidence"), "{help}");
    // `--authority` under `Advanced:`.
    let advanced_pos = help.find("Advanced:").unwrap();
    let authority_pos = help.find("--authority").unwrap();
    assert!(authority_pos > advanced_pos, "{help}");

    // Hidden subcommands still work directly with `--help`.
    for hidden_cmd in ["operation", "driver", "fuzzer"] {
        let sub = Command::new(ata_testkit::ata_bin())
            .args([hidden_cmd, "--help"])
            .output()
            .unwrap();
        assert!(
            sub.status.success(),
            "{hidden_cmd} --help failed: {}",
            String::from_utf8_lossy(&sub.stderr)
        );
    }

    // Subcommand-specific Advanced headings.
    for (subcmd, expected_flags) in [
        ("start", &["--no-snapshot", "--seal-count", "--no-seal"][..]),
        ("init", &["--no-snapshot", "--authority"][..]),
        ("record", &["--seal-count", "--no-seal", "--authority"][..]),
        ("seal", &["--authority"][..]),
    ] {
        let sub = Command::new(ata_testkit::ata_bin())
            .args([subcmd, "--help"])
            .output()
            .unwrap();
        assert!(sub.status.success());
        let text = String::from_utf8(sub.stdout).unwrap();
        let adv = text
            .find("Advanced:")
            .unwrap_or_else(|| panic!("{subcmd} --help missing Advanced heading:\n{text}"));
        for flag in expected_flags {
            let pos = text
                .find(flag)
                .unwrap_or_else(|| panic!("{subcmd} --help missing {flag}:\n{text}"));
            assert!(
                pos > adv,
                "{flag} not under Advanced in {subcmd} --help:\n{text}"
            );
        }
    }

    // Old top-level inspection commands are gone (moved under `ata show`).
    for removed in ["baseline", "files", "checkers", "context", "proposal"] {
        let out = Command::new(ata_testkit::ata_bin())
            .args([removed, "--help"])
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "old top-level subcommand `{removed}` should not exist"
        );
    }
}

#[test]
fn record_auto_discovers_only_when_empty_and_preserves_rerecord_boundary() {
    let project = TempDir::new().unwrap();
    let tools = TempDir::new().unwrap();
    let auth = TempDir::new().unwrap();
    install_test_tool(tools.path().join("inc-fixture"), &[-1, 1], &["result"]);
    fs::create_dir(project.path().join("src")).unwrap();
    fs::write(project.path().join("src/subject.py"), INC_PROGRAM).unwrap();

    // `init` prints `Next: ata record`.
    let init_out = run_human(
        project.path(),
        tools.path(),
        auth.path(),
        &["init", "--tool", "inc-fixture", "--workspace", "migrated"],
        0,
    );
    let init_text = String::from_utf8(init_out.stdout).unwrap();
    assert!(init_text.contains("Next: ata record"), "{init_text}");

    // `status` before discover prints `Next: ata record`.
    let status_empty = run_human(project.path(), tools.path(), auth.path(), &["status"], 0);
    let status_empty_text = String::from_utf8(status_empty.stdout).unwrap();
    assert!(
        status_empty_text.contains("Next: ata record"),
        "{status_empty_text}"
    );

    // `record` without prior `discover` auto-discovers and records!
    let rec_out = run_human(
        project.path(),
        tools.path(),
        auth.path(),
        &["record", "--no-seal"],
        0,
    );
    let rec_text = String::from_utf8(rec_out.stdout).unwrap();
    assert!(rec_text.contains("Discovered 1 units"), "{rec_text}");
    assert!(rec_text.contains("Recorded 1 baselines"), "{rec_text}");
    assert!(
        rec_text.contains("Next: connect your agent via ata-mcp"),
        "{rec_text}"
    );

    // Re-running `record` when units already exist does NOT re-discover, and an unchanged
    // recording stages nothing.
    let rerecord_out = run_human(
        project.path(),
        tools.path(),
        auth.path(),
        &["record", "--no-seal"],
        0,
    );
    let rerecord_text = String::from_utf8(rerecord_out.stdout).unwrap();
    assert!(
        !rerecord_text.contains("Discovered "),
        "should not re-discover when units already exist:\n{rerecord_text}"
    );
    assert!(
        rerecord_text.contains("\"inc\": unchanged"),
        "{rerecord_text}"
    );
    assert!(!rerecord_text.contains("ata decide"), "{rerecord_text}");
    assert!(
        rerecord_text.contains("Next: connect your agent via ata-mcp"),
        "{rerecord_text}"
    );

    // A changed original stages a proposal; the hint offers restoring before deciding.
    fs::write(
        project.path().join("src/subject.py"),
        "def inc(n):\n    return 8\n",
    )
    .unwrap();
    let changed_out = run_human(
        project.path(),
        tools.path(),
        auth.path(),
        &["record", "--no-seal"],
        0,
    );
    let changed_text = String::from_utf8(changed_out.stdout).unwrap();
    assert!(
        changed_text.contains(
            "Next: restore the original, then run ata record inc again; if the change is wanted, \
             go on with other work: at the end the user can decide proposal p-1 with ata decide"
        ),
        "{changed_text}"
    );

    // JSON mode must remain valid canonical JSON with no `Next:` contamination.
    let rerecord_json = run_json(
        project.path(),
        tools.path(),
        auth.path(),
        &["record", "--no-seal"],
        0,
    );
    assert_eq!(rerecord_json["pending"][0]["unit"], "inc");
}

#[test]
fn multi_unit_defaults_and_next_hints_work_across_gate_compare_reproduce_seal() {
    let project = TempDir::new().unwrap();
    let auth = TempDir::new().unwrap();

    // Build a 2-unit tool (u1, u2) plus an unsupported unit (u3) to verify
    // omitted `[units...]` resolves to all supported discovered units.
    let tool_dir = project.path().join("tools/multi");
    fs::create_dir_all(&tool_dir).unwrap();
    fs::create_dir_all(project.path().join("src")).unwrap();
    fs::create_dir_all(project.path().join("migrated")).unwrap();

    let prog = "import sys\nsys.stdout.write(sys.argv[1] if len(sys.argv) > 1 else 'ok')\n";
    fs::write(project.path().join("src/u1.py"), prog).unwrap();
    fs::write(project.path().join("migrated/app.py"), prog).unwrap();

    let scenario = json!({
        "steps": [{"action": "run", "input": {"$map": [["args", ["hi"]]]}}],
        "points": {"done": {"after_step": 0, "components": ["stdout", "exit_code"]}},
    });
    let body = canonical_json(&scenario).unwrap();
    let pool_line = canonical_json(&json!({
        "scenario_id": ata_types::json::digest(&body),
        "body": scenario,
    }))
    .unwrap();
    fs::write(tool_dir.join("pool.jsonl"), format!("{pool_line}\n")).unwrap();

    let manifest = json!({
        "schema": "urn:ata-protocol:schema:manifest:0",
        "name": "multi-unit",
        "version": "1.0.0",
        "operations": {
            "discover": {"mode": "default", "command": ["ata", "operation", "discover"]},
        },
        "sources": {
            "py": {
                "driver": {
                    "name": "command",
                    "version": "0.1.0",
                    "execution": "batch",
                    "command": ["ata", "driver", "command"],
                    "files": [],
                    "inputs": {"files": ["prog-u1"]},
                    "slots": {
                        "program": ["python3", {"file": "prog-u1"}],
                        "observations": ["stdout", "exit_code"],
                    },
                }
            },
            "unsupported-src": {
                "driver": {
                    "name": "command",
                    "version": "0.1.0",
                    "execution": "batch",
                    "command": ["ata", "driver", "command"],
                    "files": [],
                    "inputs": {"files": ["prog-u1"]},
                    "slots": {
                        "program": ["python3", {"file": "prog-u1"}],
                        "observations": ["stdout", "exit_code"],
                    },
                }
            },
        },
        "targets": {
            "py-out": {
                "prepare": {
                    "mode": "default",
                    "command": ["ata", "operation", "prepare"],
                    "slots": {"artifacts": {"target": "app.py"}, "target_artifact": "target"},
                },
                "driver": {
                    "name": "command",
                    "version": "0.1.0",
                    "execution": "batch",
                    "command": ["ata", "driver", "command"],
                    "files": [],
                    "inputs": {"artifacts": ["target"]},
                    "slots": {
                        "program": ["python3", {"artifact": "target"}],
                        "observations": ["stdout", "exit_code"],
                    },
                },
                "sources": {
                    "py": {},
                },
            }
        },
        "files": {
            "pool": "pool.jsonl",
            "prog-u1": "../../src/u1.py",
        },
        "original_files": {
            "u1": "src/u1.py",
        },
        "scenario_pools": {
            "u1": {"pool": "pool", "source": "py"},
            "u2": {"pool": "pool", "source": "py"},
            "u3": {"pool": "pool", "source": "unsupported-src"},
        },
    });
    fs::write(
        tool_dir.join("ata-tool.json"),
        canonical_json(&manifest).unwrap(),
    )
    .unwrap();

    run_json(
        project.path(),
        project.path(),
        auth.path(),
        &[
            "init",
            "--manifest",
            "tools/multi/ata-tool.json",
            "--target",
            "py-out",
            "--workspace",
            "migrated",
        ],
        0,
    );

    // Record auto-discovers and records supported units (u1, u2).
    let rec = run_json(
        project.path(),
        project.path(),
        auth.path(),
        &["record", "--no-seal"],
        0,
    );
    assert_eq!(rec["recorded"].as_array().unwrap().len(), 2);

    // `compare` with omitted units -> `{"units": [...]}` for u1 and u2 (skipping unsupported u3).
    let cmp_all = run_json(project.path(), project.path(), auth.path(), &["compare"], 0);
    assert_eq!(cmp_all["units"].as_array().unwrap().len(), 2);

    // `compare u1` (explicit single) -> single-object JSON shape (no top-level `units` array).
    let cmp_one = run_json(
        project.path(),
        project.path(),
        auth.path(),
        &["compare", "u1"],
        0,
    );
    assert!(cmp_one.get("units").is_none(), "{cmp_one}");
    assert!(cmp_one.get("comparison").is_some(), "{cmp_one}");

    // `reproduce` with omitted units -> reproduces u1 and u2, prints multi-unit `Next:` in human mode.
    let repro_human = run_human(
        project.path(),
        project.path(),
        auth.path(),
        &["reproduce"],
        0,
    );
    let repro_text = String::from_utf8(repro_human.stdout).unwrap();
    assert!(
        repro_text.contains("Next: ata gate --env separate"),
        "{repro_text}"
    );
    let repro_all = run_json(
        project.path(),
        project.path(),
        auth.path(),
        &["reproduce"],
        0,
    );
    assert_eq!(repro_all["units"].as_array().unwrap().len(), 2);

    // `seal` with omitted units -> seals u1 and u2.
    let seal_all = run_json(
        project.path(),
        project.path(),
        auth.path(),
        &["seal", "--count", "2"],
        0,
    );
    assert_eq!(seal_all["units"].as_array().unwrap().len(), 2);

    // `gate` with omitted units -> gates u1 and u2, exits 0, prints `Next: ata confidence`.
    let gate_human = run_human(project.path(), project.path(), auth.path(), &["gate"], 0);
    let gate_text = String::from_utf8(gate_human.stdout).unwrap();
    assert!(gate_text.contains("Next: ata confidence"), "{gate_text}");

    let gate_all = run_json(project.path(), project.path(), auth.path(), &["gate"], 0);
    assert_eq!(gate_all["units"].as_array().unwrap().len(), 2);

    // `status` when all supported units are verified prints `Next: ata confidence`.
    let status_out = run_human(project.path(), project.path(), auth.path(), &["status"], 0);
    let status_text = String::from_utf8(status_out.stdout).unwrap();
    assert!(
        status_text.contains("Next: ata confidence"),
        "{status_text}"
    );

    // Break target and run `gate u1 u2` -> exits 1 and prints actionable `Next:` hints.
    fs::write(
        project.path().join("migrated/app.py"),
        "import sys\nsys.stdout.write('wrong')\n",
    )
    .unwrap();
    let gate_fail = run_human(
        project.path(),
        project.path(),
        auth.path(),
        &["gate", "u1", "u2"],
        1,
    );
    let fail_text = String::from_utf8(gate_fail.stdout).unwrap();
    assert!(
        fail_text
            .contains("Next: fix the target, check with ata compare u2, then re-run ata gate u2"),
        "{fail_text}"
    );
}
