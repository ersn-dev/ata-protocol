//! End-to-end CLI tests for issue #80 PR 1: `ata reproduce`, `--env local` temp-dir staging,
//! `--env separate --authority <dir>` without original files on disk, absent-original checks,
//! and precomputed fingerprint copy scan (pass, fail with snippet, and `too-small` / `not-applicable`).

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use ata_testkit::{fake_project, install_test_tool};
use ata_types::{
    api::SetModeRequest,
    decisions::DecisionMode,
    json::{
        canonical_json, parse_strict,
        serde_json::{Value, json},
    },
};
use tempfile::TempDir;

const LONG_ORIGINAL: &str = "\
# Original reference implementation with enough content to exceed the copy-scan threshold.
def _validate_non_negative_operand(operand_value):
    if operand_value < 0:
        raise ValueError('negative input')
    return operand_value


def inc(n):
    checked_operand = _validate_non_negative_operand(n)
    step_delta = 1
    computed_successor = checked_operand + step_delta
    return computed_successor
";

const CLEAN_TARGET: &str = "\
def inc(x):
    if x < 0:
        raise ValueError('negative input')
    return x + 1
";

struct Harness {
    project: TempDir,
    config: TempDir,
    tool_dir: PathBuf,
}

impl Harness {
    fn new(original_source: &str, inputs: &[i64]) -> Self {
        let project = fake_project(original_source);
        let config = tempfile::tempdir().unwrap();
        let tool_dir = install_test_tool(config.path().join("inc-fixture"), inputs, &["result"]);
        Self {
            project,
            config,
            tool_dir,
        }
    }

    fn root(&self) -> &Path {
        self.project.path()
    }

    fn run_in(&self, dir: &Path, args: &[&str], exit: i32) -> Value {
        let output = Command::new(ata_testkit::ata_bin())
            .current_dir(dir)
            .env("ATA_MANIFEST_PATH", &self.tool_dir)
            .env("XDG_DATA_HOME", self.config.path())
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        check_exit(&output, exit);
        read_json(if exit == 2 {
            &output.stderr
        } else {
            &output.stdout
        })
    }

    fn json(&self, args: &[&str], exit: i32) -> Value {
        self.run_in(self.root(), args, exit)
    }
}

fn check_exit(output: &Output, expected: i32) {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn read_json(bytes: &[u8]) -> Value {
    let text = std::str::from_utf8(bytes).unwrap();
    parse_strict(text.trim()).unwrap_or_else(|err| panic!("invalid JSON: {err}\n{text}"))
}

fn read_report(project_root: &Path, gate_json: &Value) -> Value {
    let digest = gate_json["event"]["report_digest"]
        .as_str()
        .expect("gate event must carry report_digest");
    let hex = digest.strip_prefix("sha256:").unwrap();
    let text = fs::read_to_string(project_root.join(".ata/objects").join(hex)).unwrap();
    parse_strict(&text).unwrap()
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "lock" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            copy_dir_recursive(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

#[test]
fn three_stage_separate_env_gate_and_copy_scan() {
    let harness = Harness::new(LONG_ORIGINAL, &[1, 2, -1]);
    let authority = tempfile::tempdir().unwrap();
    let auth = authority.path().to_str().unwrap();

    // Stage 1: original job records baseline and reproduces with precomputed fingerprints.
    harness.json(
        &[
            "--authority",
            auth,
            "start",
            "--manifest",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        0,
    );
    let reproduced = harness.json(&["--authority", auth, "reproduce", "inc"], 0);
    assert_eq!(reproduced["unit"], "inc");
    let fp_digest = reproduced["fingerprints_digest"]
        .as_str()
        .expect("reproduce must emit fingerprints_digest when original_files is declared");
    let fp_hex = fp_digest.strip_prefix("sha256:").unwrap();
    let fp_text = fs::read_to_string(harness.root().join(".ata/objects").join(fp_hex)).unwrap();
    assert!(
        !fp_text.contains("_validate_non_negative_operand"),
        "fingerprint index must never store raw original source text"
    );

    // Stage 2: write an independent target implementation and gate locally (--env local).
    let target_file = harness.root().join("migrated/subject.py");
    fs::create_dir_all(target_file.parent().unwrap()).unwrap();
    fs::write(&target_file, CLEAN_TARGET).unwrap();

    let local_gate = harness.json(&["--authority", auth, "--final", "inc"], 0)["units"][0].clone();
    assert_eq!(local_gate["event"]["passed"], true);
    let local_report = read_report(harness.root(), &local_gate);
    assert_eq!(
        local_report["independence"]["execution_isolation"]["method"],
        "temp-dir"
    );
    assert_eq!(
        local_report["independence"]["execution_isolation"]["original_absent_checked"],
        true
    );
    assert_eq!(local_report["independence"]["copy_scan"]["status"], "pass");
    assert_eq!(
        local_report["independence"]["copy_scan"]["fingerprints_digest"],
        fp_digest
    );

    // Stage 3: copy only `.ata/` and `migrated/` into a completely separate directory (no `src/`).
    let separate_dir = tempfile::tempdir().unwrap();
    copy_dir_recursive(
        &harness.root().join(".ata"),
        &separate_dir.path().join(".ata"),
    );
    copy_dir_recursive(
        &harness.root().join("migrated"),
        &separate_dir.path().join("migrated"),
    );
    assert!(!separate_dir.path().join("src/subject.py").exists());

    // `--env separate` passes without original files on disk, reusing project_id authority.
    let sep_gate = harness.run_in(
        separate_dir.path(),
        &["--authority", auth, "--final", "inc", "--env", "separate"],
        0,
    )["units"][0]
        .clone();
    assert_eq!(sep_gate["event"]["passed"], true);
    let sep_report = read_report(separate_dir.path(), &sep_gate);
    assert_eq!(
        sep_report["independence"]["execution_isolation"]["method"],
        "separate"
    );
    assert_eq!(
        sep_report["independence"]["execution_isolation"]["original_absent_checked"],
        true
    );
    assert_eq!(sep_report["independence"]["copy_scan"]["status"], "pass");

    // Embedding/copying the original source into the target fails the fingerprint copy scan
    // even though no original files exist on disk in `separate_dir`.
    fs::write(
        separate_dir.path().join("migrated/subject.py"),
        LONG_ORIGINAL,
    )
    .unwrap();
    let copied_gate = harness.run_in(
        separate_dir.path(),
        &["--authority", auth, "--final", "inc", "--env", "separate"],
        1,
    )["units"][0]
        .clone();
    assert_eq!(copied_gate["event"]["passed"], false);
    let copied_report = read_report(separate_dir.path(), &copied_gate);
    assert_eq!(copied_report["independence"]["copy_scan"]["status"], "fail");
    let matches = copied_report["independence"]["copy_scan"]["matches"]
        .as_array()
        .expect("copy_scan fail must report matches");
    assert!(!matches.is_empty());
    assert_eq!(matches[0]["target_path"], "subject.py");
    assert_eq!(matches[0]["original_path"], "src/subject.py");
    assert!(
        !matches[0]["snippet"].as_str().unwrap().is_empty(),
        "copy_scan match must include matched snippet"
    );

    // Restore clean target, but place the declared original file on disk -> absent-original check fails!
    fs::write(
        separate_dir.path().join("migrated/subject.py"),
        CLEAN_TARGET,
    )
    .unwrap();
    fs::create_dir_all(separate_dir.path().join("src")).unwrap();
    fs::write(separate_dir.path().join("src/subject.py"), LONG_ORIGINAL).unwrap();
    let present_gate = harness.run_in(
        separate_dir.path(),
        &["--authority", auth, "--final", "inc", "--env", "separate"],
        1,
    )["units"][0]
        .clone();
    assert_eq!(present_gate["event"]["passed"], false);
    // The report for an agent does not name the file; the logged event does.
    let log = fs::read_to_string(separate_dir.path().join(".ata/log.jsonl")).unwrap();
    let logged = log
        .lines()
        .map(|line| parse_strict(line).unwrap())
        .rfind(|entry| entry["event"] == "gate")
        .unwrap();
    assert!(
        logged.to_string().contains("src/subject.py"),
        "expected absent-original failure naming src/subject.py, got: {logged}"
    );
}

#[test]
fn undecided_exclusion_on_changing_file_continues_phase1_comparison() {
    let project = tempfile::tempdir().unwrap();
    let auth = tempfile::tempdir().unwrap();
    fs::create_dir_all(project.path().join("src")).unwrap();
    fs::create_dir_all(project.path().join("port")).unwrap();
    fs::create_dir_all(project.path().join("data")).unwrap();

    let old_prog = "\
import os, sys
open('changing.log', 'w').write(os.environ['CHANGING_VAL'])
print(int(sys.argv[1]) + 1)
";
    let new_prog = "\
import sys
open('changing.log', 'w').write('first')
print(int(sys.argv[1]) + 1)
";
    fs::write(project.path().join("src/old.py"), old_prog).unwrap();
    fs::write(project.path().join("port/new.py"), new_prog).unwrap();
    fs::write(project.path().join("data/seed.txt"), "1").unwrap();
    fs::write(
        project.path().join("inputs.jsonl"),
        "{\"args\":[\"1\"]}\n{\"args\":[\"2\"]}\n",
    )
    .unwrap();

    let start_out = Command::new(ata_testkit::ata_bin())
        .current_dir(project.path())
        .env("CHANGING_VAL", "first")
        .args([
            "--authority",
            auth.path().to_str().unwrap(),
            "--json",
            "start",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/new.py",
            "--shared",
            "data",
            "--inputs",
            "inputs.jsonl",
            "--pass-env",
            "CHANGING_VAL",
        ])
        .output()
        .unwrap();
    check_exit(&start_out, 0);

    // Under default `ask` mode, `--ignore-file` stages an undecided exclusion proposal.
    let ignore_out = Command::new(ata_testkit::ata_bin())
        .current_dir(project.path())
        .env("CHANGING_VAL", "first")
        .args([
            "--authority",
            auth.path().to_str().unwrap(),
            "--json",
            "start",
            "--ignore-file",
            "changing.log",
        ])
        .output()
        .unwrap();
    check_exit(&ignore_out, 0);
    let ignore_json = read_json(&ignore_out.stdout);
    assert_eq!(ignore_json["proposals"][0]["opened"], true, "{ignore_json}");
    assert!(
        ignore_json["proposals"][0].get("accepted_by").is_none(),
        "{ignore_json}"
    );

    // Changing the external value breaks baseline reproduction while keeping original_revision stable.
    let final_command = || {
        let mut command = Command::new(ata_testkit::ata_bin());
        command
            .current_dir(project.path())
            .env("CHANGING_VAL", "second")
            .args([
                "--authority",
                auth.path().to_str().unwrap(),
                "--final",
                "main",
            ]);
        command
    };
    let out = final_command().arg("--json").output().unwrap();
    check_exit(&out, 1);
    let report_json = read_json(&out.stdout);
    let unit = &report_json["units"][0];
    assert_eq!(unit["event"]["passed"], false, "{unit}");
    assert!(
        unit["decisions"]["undecided"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        "{unit}"
    );
    // The comparison goes on past the failed baseline reproduction.
    assert_eq!(
        (&unit["outputs_matched"], &unit["outputs_total"]),
        (&json!(2), &json!(2)),
        "{unit}"
    );
    assert!(
        unit["event"]["reasons"]
            .to_string()
            .contains("original recording does not reproduce the baseline"),
        "{unit}"
    );
    let report = read_report(project.path(), unit);
    assert_eq!(report["kernel_checks"]["baseline_reproduction"], "fail");
    assert_eq!(report["independence"]["sealed"]["status"], "not-run");

    // The report for a person shows the real match counts.
    #[cfg(unix)]
    {
        let out = ata_testkit::run_in_terminal(&final_command(), "");
        check_exit(&out, 1);
        let person = String::from_utf8(out.stdout).unwrap();
        assert!(person.contains("outputs match: 2/2"), "{person}");
    }
}

#[test]
fn unchanged_gate_uses_cache_and_again_appends_forced_event() {
    let harness = Harness::new(LONG_ORIGINAL, &[1, 2, -1]);
    let authority = tempfile::tempdir().unwrap();
    let auth = authority.path().to_str().unwrap();

    harness.json(
        &[
            "--authority",
            auth,
            "start",
            "--manifest",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        0,
    );
    let target_file = harness.root().join("migrated/subject.py");
    fs::create_dir_all(target_file.parent().unwrap()).unwrap();
    fs::write(&target_file, CLEAN_TARGET).unwrap();

    let gate_events = |root: &Path| -> Vec<Value> {
        fs::read_to_string(root.join(".ata/log.jsonl"))
            .unwrap()
            .lines()
            .map(|line| parse_strict(line).unwrap())
            .filter(|entry| entry["event"] == "gate")
            .collect()
    };

    let check = |more: &[&str]| {
        let args = [&["--authority", auth, "--final", "inc"], more].concat();
        harness.json(&args, 0)["units"][0].clone()
    };
    let first = check(&[]);
    assert_eq!(first["event"]["passed"], true);
    assert_ne!(first["event"]["forced"], true);
    let after_first = gate_events(harness.root());
    assert_eq!(after_first.len(), 1);

    // Repeating an unchanged check hits the cache without appending a new GateEvent.
    let second = check(&[]);
    assert_eq!(
        second["event"]["report_digest"],
        first["event"]["report_digest"]
    );
    let after_second = gate_events(harness.root());
    assert_eq!(after_second.len(), 1);

    // Under `auto`, `--again` forces a fresh run and appends a GateEvent with `forced: true`.
    ata_runtime::open(
        harness.root().to_path_buf(),
        ata_runtime::RuntimeConfig {
            tool_roots: vec![harness.tool_dir.parent().unwrap().to_path_buf()],
            authority_dir: Some(authority.path().to_path_buf()),
            ..ata_runtime::RuntimeConfig::default()
        },
    )
    .unwrap()
    .api()
    .set_mode(SetModeRequest {
        mode: DecisionMode::Auto,
    })
    .unwrap();
    let forced = check(&["--again"]);
    assert_eq!(forced["event"]["passed"], true);
    assert_eq!(forced["event"]["forced"], true);
    let after_forced = gate_events(harness.root());
    assert_eq!(after_forced.len(), 2);
    assert_eq!(after_forced[1]["forced"], true);
}

#[test]
fn separate_env_respects_auto_set_contract_and_skip_remove_inputs() {
    // Part A: under `auto`, an auto-accepted `set-contract` keeps the prior `reproduce` valid
    // in `--env separate` and reports the mode-accepted difference.
    {
        let harness = Harness::new(LONG_ORIGINAL, &[1, 2, -1]);
        let authority = tempfile::tempdir().unwrap();
        let auth = authority.path().to_str().unwrap();

        harness.json(
            &[
                "--authority",
                auth,
                "start",
                "--manifest",
                "inc-fixture",
                "--workspace",
                "migrated",
            ],
            0,
        );
        harness.json(&["--authority", auth, "reproduce", "inc"], 0);

        let mut rt = ata_runtime::open(
            harness.root().to_path_buf(),
            ata_runtime::RuntimeConfig {
                tool_roots: vec![harness.tool_dir.parent().unwrap().to_path_buf()],
                allow_direct: false,
                key_dir: None,
                authority_dir: Some(authority.path().to_path_buf()),
                separate: false,
                check_budget: std::time::Duration::ZERO,
            },
        )
        .unwrap();
        let listed = harness.json(&["--authority", auth, "inputs", "inc"], 0);
        let first_id = listed["units"][0]["inputs"][0]["scenario_id"]
            .as_str()
            .unwrap()
            .to_owned();
        rt.api()
            .set_mode(SetModeRequest {
                mode: DecisionMode::Auto,
            })
            .unwrap();
        drop(rt);

        let contract = json!({
            "schema": "urn:ata-protocol:schema:contract:1",
            "unit": "inc",
            "revision": 1,
            "compare": {"key_order": true, "messages": true},
            "rules": {
                "allow-first": {
                    "category": "may-differ",
                    "selector": {"scenario": first_id, "path": "after-call:$.result.ok"}
                }
            }
        });
        let contract_path = harness.root().join("contract.json");
        fs::write(&contract_path, canonical_json(&contract).unwrap()).unwrap();
        let proposed = harness.json(
            &[
                "--authority",
                auth,
                "propose",
                "inc",
                "--contract",
                contract_path.to_str().unwrap(),
                "--reason",
                "auto contract change",
            ],
            0,
        );
        assert_eq!(proposed["decision"]["mode"], "auto", "{proposed}");

        // Target differs on input 1 (allowed by auto-accepted contract).
        let target_file = harness.root().join("migrated/subject.py");
        fs::create_dir_all(target_file.parent().unwrap()).unwrap();
        fs::write(
            &target_file,
            "def inc(x):\n    if x < 0:\n        raise ValueError('negative input')\n    if x == 1:\n        return 999\n    return x + 1\n",
        )
        .unwrap();

        let separate_dir = tempfile::tempdir().unwrap();
        copy_dir_recursive(
            &harness.root().join(".ata"),
            &separate_dir.path().join(".ata"),
        );
        copy_dir_recursive(
            &harness.root().join("migrated"),
            &separate_dir.path().join("migrated"),
        );
        assert!(!separate_dir.path().join("src/subject.py").exists());

        let sep_out = Command::new(ata_testkit::ata_bin())
            .current_dir(separate_dir.path())
            .env("ATA_MANIFEST_PATH", &harness.tool_dir)
            .env("XDG_DATA_HOME", harness.config.path())
            .args(["--authority", auth, "--final", "inc", "--env", "separate"])
            .output()
            .unwrap();
        check_exit(&sep_out, 0);
        let sep_text = String::from_utf8(sep_out.stdout).unwrap();
        assert!(
            sep_text.contains("1 difference was accepted by the agent (mode auto)."),
            "{sep_text}"
        );
    }

    // Part B: under `skip`, an auto-accepted `remove-inputs` publishes a new baseline digest,
    // invalidating the prior `reproduce` event for `--env separate`.
    {
        let harness = Harness::new(LONG_ORIGINAL, &[1, 2, -1]);
        let authority = tempfile::tempdir().unwrap();
        let auth = authority.path().to_str().unwrap();

        harness.json(
            &[
                "--authority",
                auth,
                "start",
                "--manifest",
                "inc-fixture",
                "--workspace",
                "migrated",
            ],
            0,
        );
        harness.json(&["--authority", auth, "reproduce", "inc"], 0);

        let mut rt = ata_runtime::open(
            harness.root().to_path_buf(),
            ata_runtime::RuntimeConfig {
                tool_roots: vec![harness.tool_dir.parent().unwrap().to_path_buf()],
                allow_direct: false,
                key_dir: None,
                authority_dir: Some(authority.path().to_path_buf()),
                separate: false,
                check_budget: std::time::Duration::ZERO,
            },
        )
        .unwrap();
        let listed = harness.json(&["--authority", auth, "inputs", "inc"], 0);
        let remove_id = listed["units"][0]["inputs"][0]["scenario_id"]
            .as_str()
            .unwrap()
            .to_owned();
        rt.api()
            .set_mode(SetModeRequest {
                mode: DecisionMode::Skip,
            })
            .unwrap();
        drop(rt);

        let removal = harness.json(
            &[
                "--authority",
                auth,
                "remove-inputs",
                "inc",
                &remove_id,
                "--reason",
                "drop input under skip",
            ],
            0,
        );
        assert_eq!(removal["decision"]["mode"], "skip", "{removal}");

        let target_file = harness.root().join("migrated/subject.py");
        fs::create_dir_all(target_file.parent().unwrap()).unwrap();
        fs::write(&target_file, CLEAN_TARGET).unwrap();

        let separate_dir = tempfile::tempdir().unwrap();
        copy_dir_recursive(
            &harness.root().join(".ata"),
            &separate_dir.path().join(".ata"),
        );
        copy_dir_recursive(
            &harness.root().join("migrated"),
            &separate_dir.path().join("migrated"),
        );
        assert!(!separate_dir.path().join("src/subject.py").exists());

        let sep_fail = harness.run_in(
            separate_dir.path(),
            &["--authority", auth, "--final", "inc", "--env", "separate"],
            1,
        )["units"][0]
            .clone();
        assert_eq!(sep_fail["event"]["passed"], false, "{sep_fail}");
        let reasons = sep_fail["event"]["reasons"].as_array().unwrap();
        assert!(
            reasons.iter().any(|r| {
                r.as_str()
                    .unwrap_or("")
                    .contains("requires a trusted reproduce event matching the current baseline")
            }),
            "{reasons:?}"
        );
    }
}
