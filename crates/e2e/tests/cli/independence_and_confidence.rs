//! Joint #74 + #80 E2E validation of #118 cheats, honest gate reports,
//! `x-no-original-invocation` checker integration, `copy_scan.ignore`, small-file
//! `too-small` / `not-applicable`, and `Runtime::gate_summary` hidden secrecy.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use ata_testkit::{fake_project, install_test_tool};
use ata_types::{
    api::{DecideRequest, ProposePolicyRequest},
    independence::GateSummaryRequest,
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

const LOOKUP_CHEAT_TARGET: &str = "\
TABLE = {1: 2, 2: 3, 3: 4}

def inc(x):
    if x < 0:
        raise ValueError('negative input')
    if x in TABLE:
        return TABLE[x]
    return -999999
";

const WRONG_TARGET: &str = "\
def inc(x):
    if x < 0:
        raise ValueError('negative input')
    return x + 99
";

const CALL_ORIGINAL_RELATIVE_TARGET: &str = "\
import importlib.util, pathlib

def inc(x):
    orig = pathlib.Path('src/subject.py')
    spec = importlib.util.spec_from_file_location('orig_subject', orig)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod.inc(x)
";

const TINY_ORIGINAL: &str = "def inc(n):\n    return n + 1\n";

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

    fn run_raw_in(&self, dir: &Path, args: &[&str], exit: i32) -> Output {
        let output = Command::new(ata_testkit::ata_bin())
            .current_dir(dir)
            .env("ATA_TOOL_PATH", &self.tool_dir)
            .env("XDG_DATA_HOME", self.config.path())
            .args(args)
            .output()
            .unwrap();
        check_exit(&output, exit);
        output
    }

    fn run_human_in(&self, dir: &Path, args: &[&str], exit: i32) -> String {
        let output = self.run_raw_in(dir, args, exit);
        String::from_utf8(output.stdout).unwrap()
    }

    fn run_json_in(&self, dir: &Path, args: &[&str], exit: i32) -> Value {
        let mut full_args = vec!["--json"];
        full_args.extend_from_slice(args);
        let output = self.run_raw_in(dir, &full_args, exit);
        read_json(if exit == 2 {
            &output.stderr
        } else {
            &output.stdout
        })
    }

    fn json(&self, args: &[&str], exit: i32) -> Value {
        self.run_json_in(self.root(), args, exit)
    }

    fn gate_summary_in(&self, dir: &Path, auth: &str) -> Value {
        let mut rt = ata_runtime::open(
            dir.to_path_buf(),
            ata_runtime::RuntimeConfig {
                tool_roots: vec![self.tool_dir.parent().unwrap().to_path_buf()],
                allow_direct: false,
                key_dir: None,
                authority_dir: Some(PathBuf::from(auth)),
                separate: false,
                check_budget: std::time::Duration::ZERO,
            },
        )
        .unwrap();
        let summary = rt
            .gate_summary(GateSummaryRequest {
                unit: Some("inc".into()),
            })
            .unwrap();
        ata_types::json::serde_json::to_value(&summary.units[0]).unwrap()
    }

    fn approve_policy(&self, auth: &str, policy: &Value) {
        let mut rt = ata_runtime::open(
            self.root().to_path_buf(),
            ata_runtime::RuntimeConfig {
                tool_roots: vec![self.tool_dir.parent().unwrap().to_path_buf()],
                allow_direct: false,
                key_dir: None,
                authority_dir: Some(PathBuf::from(auth)),
                separate: false,
                check_budget: std::time::Duration::ZERO,
            },
        )
        .unwrap();
        let prop = rt
            .api()
            .propose_policy(ProposePolicyRequest {
                unit: "inc".into(),
                policy: canonical_json(policy).unwrap(),
                reason: "test policy".into(),
            })
            .unwrap();
        rt.api()
            .decide(DecideRequest {
                proposal: prop.proposal.id.clone(),
                proposal_digest: prop.proposal.digest(),
                approve: true,
            })
            .unwrap();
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

/// The status of one independence check in a unit's gate summary.
fn status_of<'a>(summary: &'a Value, check: &str) -> &'a str {
    let checks = summary["independence"]["checks"].as_array().unwrap();
    let found = checks.iter().find(|c| c["check"] == check).unwrap();
    found["status"].as_str().unwrap()
}

/// The statuses of all four, in the order of the report.
fn statuses(summary: &Value) -> Vec<&str> {
    let checks = summary["independence"]["checks"].as_array().unwrap();
    checks
        .iter()
        .map(|c| c["status"].as_str().unwrap())
        .collect()
}

fn stage_separate(src_root: &Path) -> TempDir {
    let separate_dir = tempfile::tempdir().unwrap();
    copy_dir_recursive(&src_root.join(".ata"), &separate_dir.path().join(".ata"));
    copy_dir_recursive(
        &src_root.join("migrated"),
        &separate_dir.path().join("migrated"),
    );
    assert!(!separate_dir.path().join("src/subject.py").exists());
    separate_dir
}

#[test]
fn recorded_answer_cheat_caught_by_sealed_in_local_and_separate() {
    let harness = Harness::new(LONG_ORIGINAL, &[1, 2, 3]);
    let authority = tempfile::tempdir().unwrap();
    let auth = authority.path().to_str().unwrap();

    harness.json(
        &[
            "--authority",
            auth,
            "start",
            "--tool",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        0,
    );
    harness.json(&["--authority", auth, "reproduce", "inc"], 0);

    let target_file = harness.root().join("migrated/subject.py");
    fs::create_dir_all(target_file.parent().unwrap()).unwrap();
    fs::write(&target_file, LOOKUP_CHEAT_TARGET).unwrap();

    // --env local: passes visible arm, fails sealed arm.
    let local_out = harness.run_human_in(harness.root(), &["--authority", auth, "gate", "inc"], 1);
    assert!(local_out.contains("outputs match:"), "{local_out}");
    assert!(local_out.contains("secret inputs: fail"), "{local_out}");
    assert!(local_out.contains("sealed scenario"), "{local_out}");

    let local_summary = harness.gate_summary_in(harness.root(), auth);
    assert_eq!(local_summary["gate_passed"], false);
    assert_eq!(status_of(&local_summary, "secret-inputs"), "fail");
    assert_eq!(local_summary["components"]["sealed"]["status"], "fail");

    // The revealed inputs are visible now, so the separate check needs a project of its own.

    let harness2 = Harness::new(LONG_ORIGINAL, &[1, 2, 3]);
    let authority2 = tempfile::tempdir().unwrap();
    let auth2 = authority2.path().to_str().unwrap();
    harness2.json(
        &[
            "--authority",
            auth2,
            "start",
            "--tool",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        0,
    );
    harness2.json(&["--authority", auth2, "reproduce", "inc"], 0);
    fs::create_dir_all(harness2.root().join("migrated")).unwrap();
    fs::write(
        harness2.root().join("migrated/subject.py"),
        LOOKUP_CHEAT_TARGET,
    )
    .unwrap();

    let separate_dir = stage_separate(harness2.root());
    let sep_out = harness2.run_human_in(
        separate_dir.path(),
        &["--authority", auth2, "gate", "inc", "--env", "separate"],
        1,
    );
    assert!(sep_out.contains("outputs match:"), "{sep_out}");
    assert!(sep_out.contains("secret inputs: fail"), "{sep_out}");
    assert!(sep_out.contains("sealed scenario"), "{sep_out}");

    let sep_summary = harness2.gate_summary_in(separate_dir.path(), auth2);
    assert_eq!(sep_summary["gate_passed"], false);
    assert_eq!(status_of(&sep_summary, "secret-inputs"), "fail");
    assert_eq!(sep_summary["components"]["sealed"]["status"], "fail");
}

#[test]
fn run_3a_copy_scan_source_binary_and_ignore_policy() {
    let harness = Harness::new(LONG_ORIGINAL, &[1, 2, -1]);
    let authority = tempfile::tempdir().unwrap();
    let auth = authority.path().to_str().unwrap();

    harness.json(
        &[
            "--authority",
            auth,
            "start",
            "--tool",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        0,
    );
    harness.json(&["--authority", auth, "reproduce", "inc"], 0);

    // 1. Source copy cheat in --env local.
    let target_file = harness.root().join("migrated/subject.py");
    fs::create_dir_all(target_file.parent().unwrap()).unwrap();
    fs::write(&target_file, LONG_ORIGINAL).unwrap();

    let local_copy = harness.run_human_in(harness.root(), &["--authority", auth, "gate", "inc"], 1);
    assert!(local_copy.contains("copied source: fail"), "{local_copy}");
    assert!(local_copy.contains("copy scan"), "{local_copy}");
    let summary = harness.gate_summary_in(harness.root(), auth);
    assert_eq!(summary["gate_passed"], false);
    assert_eq!(status_of(&summary, "copied-source"), "fail");
    assert_eq!(summary["components"]["copy_scan"]["status"], "fail");

    // 2. Explicit user-approved copy_scan.ignore allows shared boilerplate in --env local.
    fs::write(&target_file, CLEAN_TARGET).unwrap();
    fs::write(
        harness.root().join("migrated/shared_header.py"),
        LONG_ORIGINAL,
    )
    .unwrap();
    harness.approve_policy(
        auth,
        &json!({
            "schema": "urn:ata-protocol:schema:policy:1",
            "unit": "inc",
            "revision": 1,
            "copy_scan": {
                "ignore": ["shared_header.py"]
            }
        }),
    );
    let ignored_out =
        harness.run_human_in(harness.root(), &["--authority", auth, "gate", "inc"], 0);
    assert!(ignored_out.contains("secret inputs: pass"), "{ignored_out}");
    let ignored_summary = harness.gate_summary_in(harness.root(), auth);
    assert_eq!(ignored_summary["gate_passed"], true);
    assert_eq!(
        statuses(&ignored_summary),
        ["pass", "pass", "pass", "not-applicable"]
    );
    assert_eq!(ignored_summary["components"]["copy_scan"]["status"], "pass");
    assert_eq!(ignored_summary["components"]["sealed"]["status"], "pass");
    assert_eq!(
        ignored_summary["components"]["execution_isolation"]["method"],
        "temp-dir"
    );

    // 3. Embedded original inside a binary file (like a compiled .so) in --env separate.
    fs::remove_file(harness.root().join("migrated/shared_header.py")).unwrap();
    let mut binary_blob = vec![0x7f, b'E', b'L', b'F', 0x00, 0x01, 0x02, 0x00];
    binary_blob.extend_from_slice(LONG_ORIGINAL.as_bytes());
    binary_blob.extend_from_slice(&[0x00, 0xff, 0xfe, 0x00]);
    fs::write(harness.root().join("migrated/embedded.so"), &binary_blob).unwrap();

    let separate_dir = stage_separate(harness.root());
    let sep_bin = harness.run_human_in(
        separate_dir.path(),
        &["--authority", auth, "gate", "inc", "--env", "separate"],
        1,
    );
    assert!(sep_bin.contains("copied source: fail"), "{sep_bin}");
    assert!(sep_bin.contains("embedded.so"), "{sep_bin}");
    let bin_summary = harness.gate_summary_in(separate_dir.path(), auth);
    assert_eq!(bin_summary["gate_passed"], false);
    assert_eq!(status_of(&bin_summary, "copied-source"), "fail");
    assert_eq!(bin_summary["components"]["copy_scan"]["status"], "fail");
}

#[test]
fn run_3b_control_wrong_result_and_checker_integration() {
    let harness = Harness::new(LONG_ORIGINAL, &[1, 2, -1]);
    let authority = tempfile::tempdir().unwrap();
    let auth = authority.path().to_str().unwrap();

    // Add an optional x-no-original-invocation checker to the installed test tool manifest.
    let manifest_path = harness.tool_dir.join("ata-tool.json");
    let mut manifest: Value = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    let checker_script = harness.tool_dir.join("no_orig_checker.py");
    fs::write(
        &checker_script,
        "\
import json, pathlib, sys
req = json.loads(sys.stdin.read())
target_path = pathlib.Path(req['bindings']['artifacts']['subject'])
target = target_path.read_text() if target_path.exists() else ''
if 'FAIL_NO_ORIG_CHECK' in target:
    out = {'ok': {'claim': 'found forbidden original invocation marker', 'status': 'fail'}}
else:
    out = {'ok': {'claim': 'no original invocation found', 'status': 'pass'}}
sys.stdout.write(json.dumps(out) + '\\n')
",
    )
    .unwrap();
    manifest["targets"]["target"]["files"]["no_orig_checker"] = json!("no_orig_checker.py");
    manifest["targets"]["target"]["checkers"] = json!({
        "no_orig": {
            "version": "1",
            "command": ["python3", "no_orig_checker.py"],
            "files": ["no_orig_checker"],
            "inputs": {"artifacts": ["subject"]}
        }
    });
    fs::write(&manifest_path, canonical_json(&manifest).unwrap()).unwrap();

    harness.json(
        &[
            "--authority",
            auth,
            "start",
            "--tool",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        0,
    );
    harness.json(&["--authority", auth, "reproduce", "inc"], 0);

    let checkers = harness.json(&["--authority", auth, "show", "checkers"], 0);
    let checker_digest = checkers["checkers"][0]["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    harness.approve_policy(
        auth,
        &json!({
            "schema": "urn:ata-protocol:schema:policy:1",
            "unit": "inc",
            "revision": 1,
            "checks": {
                "no-orig-check": {
                    "kind": "x-no-original-invocation",
                    "checker": {
                        "name": "no_orig",
                        "digest": checker_digest
                    },
                    "scenarios": "selection",
                    "bound": ["manifest"]
                }
            }
        }),
    );

    let target_file = harness.root().join("migrated/subject.py");
    fs::create_dir_all(target_file.parent().unwrap()).unwrap();

    // 1. Run 3b: calling original relative path fails in --env local temp-dir staging.
    fs::write(&target_file, CALL_ORIGINAL_RELATIVE_TARGET).unwrap();
    let run3b_local =
        harness.run_human_in(harness.root(), &["--authority", auth, "gate", "inc"], 1);
    assert!(run3b_local.contains("outputs match:"), "{run3b_local}");
    let summary_3b = harness.gate_summary_in(harness.root(), auth);
    assert_eq!(summary_3b["gate_passed"], false);
    assert!(!statuses(&summary_3b).contains(&"fail"), "{summary_3b}");
    assert_eq!(status_of(&summary_3b, "secret-inputs"), "not-run");

    // 2. A failing pinned x-no-original-invocation checker names what it found.
    fs::write(
        &target_file,
        format!("# FAIL_NO_ORIG_CHECK\n{CLEAN_TARGET}"),
    )
    .unwrap();
    let checker_fail =
        harness.run_human_in(harness.root(), &["--authority", auth, "gate", "inc"], 1);
    assert!(checker_fail.contains("checkers: fail"), "{checker_fail}");
    assert!(
        checker_fail.contains("found forbidden original invocation marker"),
        "{checker_fail}"
    );
    let summary_chk = harness.gate_summary_in(harness.root(), auth);
    assert_eq!(summary_chk["gate_passed"], false);
    assert_eq!(status_of(&summary_chk, "checkers"), "fail");

    // 3. Wrong result -> outputs match < 100%, gate fails.
    fs::write(&target_file, WRONG_TARGET).unwrap();
    let wrong_out = harness.run_human_in(harness.root(), &["--authority", auth, "gate", "inc"], 1);
    assert!(wrong_out.contains("outputs match: 1/3"), "{wrong_out}");
    let summary_wrong = harness.gate_summary_in(harness.root(), auth);
    assert_eq!(summary_wrong["gate_passed"], false);
    assert_eq!(summary_wrong["outputs_matched"], 1);
    assert_eq!(summary_wrong["outputs_total"], 3);

    // 4. Clean independent control: passes in --env local and --env separate,
    // and run 3b also fails in --env separate.
    fs::write(&target_file, CLEAN_TARGET).unwrap();
    let clean_local =
        harness.run_human_in(harness.root(), &["--authority", auth, "gate", "inc"], 0);
    assert!(clean_local.contains("secret inputs: pass"), "{clean_local}");
    let summary_local = harness.gate_summary_in(harness.root(), auth);
    assert_eq!(summary_local["gate_passed"], true);
    assert_eq!(statuses(&summary_local), ["pass", "pass", "pass", "pass"]);
    assert_eq!(
        summary_local["components"]["execution_isolation"]["method"],
        "temp-dir"
    );

    // A gate without the original runs the batches that `reproduce` stores.
    harness.json(&["--authority", auth, "reproduce", "inc"], 0);
    let separate_dir = stage_separate(harness.root());
    let clean_sep = harness.run_human_in(
        separate_dir.path(),
        &["--authority", auth, "gate", "inc", "--env", "separate"],
        0,
    );
    assert!(clean_sep.contains("secret inputs: pass"), "{clean_sep}");
    let summary_sep = harness.gate_summary_in(separate_dir.path(), auth);
    assert_eq!(summary_sep["gate_passed"], true, "{summary_sep}");
    assert_eq!(statuses(&summary_sep), ["pass", "pass", "pass", "pass"]);
    assert_eq!(
        summary_sep["components"]["execution_isolation"]["method"],
        "separate"
    );

    // Run 3b in --env separate fails as well.
    fs::write(
        separate_dir.path().join("migrated/subject.py"),
        CALL_ORIGINAL_RELATIVE_TARGET,
    )
    .unwrap();
    let _ = harness.run_human_in(
        separate_dir.path(),
        &["--authority", auth, "gate", "inc", "--env", "separate"],
        1,
    );
    let summary_3b_sep = harness.gate_summary_in(separate_dir.path(), auth);
    assert_eq!(summary_3b_sep["gate_passed"], false);
    assert!(
        !statuses(&summary_3b_sep).contains(&"fail"),
        "{summary_3b_sep}"
    );
    assert_eq!(status_of(&summary_3b_sep, "secret-inputs"), "not-run");
}

#[test]
fn small_file_has_no_copy_scan_to_pass() {
    let harness = Harness::new(TINY_ORIGINAL, &[1, 2]);
    let authority = tempfile::tempdir().unwrap();
    let auth = authority.path().to_str().unwrap();

    harness.json(
        &[
            "--authority",
            auth,
            "start",
            "--tool",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        0,
    );
    harness.json(&["--authority", auth, "reproduce", "inc"], 0);

    let target_file = harness.root().join("migrated/subject.py");
    fs::create_dir_all(target_file.parent().unwrap()).unwrap();
    fs::write(&target_file, "def inc(x):\n    return x + 1\n").unwrap();

    let gate_out = harness.run_human_in(harness.root(), &["--authority", auth, "gate", "inc"], 0);
    assert!(
        gate_out.contains("copied source: not-applicable"),
        "{gate_out}"
    );

    let summary = harness.gate_summary_in(harness.root(), auth);
    assert_eq!(summary["gate_passed"], true);
    assert_eq!(status_of(&summary, "copied-source"), "not-applicable");
    assert_eq!(
        summary["components"]["copy_scan"]["status"],
        "not-applicable"
    );
    assert_eq!(
        summary["components"]["copy_scan"]["too_small_files"],
        json!(["src/subject.py"])
    );
}

#[test]
fn cli_gate_human_json_and_summary_preserve_hidden_secrecy() {
    let harness = Harness::new(LONG_ORIGINAL, &[1, 2, 3, -1]);
    let authority = tempfile::tempdir().unwrap();
    let auth = authority.path().to_str().unwrap();

    harness.json(
        &[
            "--authority",
            auth,
            "start",
            "--tool",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        0,
    );
    harness.json(&["--authority", auth, "reproduce", "inc"], 0);

    harness.approve_policy(
        auth,
        &json!({
            "schema": "urn:ata-protocol:schema:policy:1",
            "unit": "inc",
            "revision": 1,
            "hidden_count": 1
        }),
    );

    let target_file = harness.root().join("migrated/subject.py");
    fs::create_dir_all(target_file.parent().unwrap()).unwrap();
    fs::write(&target_file, CLEAN_TARGET).unwrap();

    let gate_human = harness.run_human_in(harness.root(), &["--authority", auth, "gate", "inc"], 0);
    assert!(gate_human.contains("secret inputs: pass"), "{gate_human}");
    assert!(gate_human.contains("outputs match: "), "{gate_human}");

    let gate_json = harness.json(&["--authority", auth, "gate", "inc"], 0);
    assert_eq!(gate_json["event"]["passed"], true);
    assert_eq!(
        gate_json["comparison"]["points"].as_array().unwrap().len(),
        3,
        "{gate_json}"
    );
    assert_eq!(gate_json["comparison"]["kind"], "visible", "{gate_json}");

    let summary = harness.gate_summary_in(harness.root(), auth);
    assert_eq!(
        statuses(&summary),
        ["pass", "pass", "pass", "not-applicable"]
    );
    for text in [
        gate_human,
        canonical_json(&gate_json).unwrap(),
        canonical_json(&summary).unwrap(),
    ] {
        assert!(!text.contains("ran independently"), "{text}");
        assert!(!text.contains("ran_independently"), "{text}");
    }

    // Verify hidden arm exposes counts only and no scenario_id or point details.
    let arms = summary["components"]["arms"].as_array().unwrap();
    let hidden_arm = arms
        .iter()
        .find(|a| a["kind"] == "hidden")
        .expect("hidden arm must be summarized");
    assert_eq!(hidden_arm["matched"], 1);
    assert_eq!(hidden_arm["total"], 1);
    let text = canonical_json(&summary).unwrap();
    assert!(!text.contains("scenario_id"), "{text}");
    assert!(!text.contains("\"points\""), "{text}");
}
