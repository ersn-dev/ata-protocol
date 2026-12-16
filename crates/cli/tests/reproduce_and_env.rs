//! End-to-end CLI tests for issue #80 PR 1: `ata reproduce`, `--env local` temp-dir staging,
//! `--env separate --authority <dir>` without original files on disk, absent-original checks,
//! and precomputed fingerprint copy scan (pass, fail with snippet, and `too-small` / `not-applicable`).

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use ata_testkit::{INC_PROGRAM, fake_project, install_test_tool};
use ata_types::json::{parse_strict, serde_json::Value};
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

    fn run_in(&self, dir: &Path, args: &[&str], exit: i32) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_ata"))
            .current_dir(dir)
            .env("ATA_TOOL_PATH", &self.tool_dir)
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
            "init",
            "--tool",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        0,
    );
    harness.json(&["--authority", auth, "discover"], 0);
    harness.json(&["--authority", auth, "record", "inc"], 0);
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

    let local_gate = harness.json(&["--authority", auth, "gate", "inc"], 0);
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
        &["--authority", auth, "gate", "inc", "--env", "separate"],
        0,
    );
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
        &["--authority", auth, "gate", "inc", "--env", "separate"],
        1,
    );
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
        &["--authority", auth, "gate", "inc", "--env", "separate"],
        1,
    );
    assert_eq!(present_gate["event"]["passed"], false);
    let reasons = present_gate["event"]["reasons"].as_array().unwrap();
    assert!(
        reasons
            .iter()
            .any(|r| r.as_str().unwrap_or("").contains("src/subject.py")),
        "expected absent-original failure naming src/subject.py, got: {reasons:?}"
    );
}

#[test]
fn small_original_file_reports_too_small_and_not_applicable() {
    // TINY_ORIGINAL is < 64 normalized chars -> copy scan must report not-applicable (never pass).
    let harness = Harness::new(TINY_ORIGINAL, &[1, 2]);
    let authority = tempfile::tempdir().unwrap();
    let auth = authority.path().to_str().unwrap();

    harness.json(
        &[
            "--authority",
            auth,
            "init",
            "--tool",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        0,
    );
    harness.json(&["--authority", auth, "discover"], 0);
    harness.json(&["--authority", auth, "record", "inc", "--no-seal"], 0);
    harness.json(&["--authority", auth, "reproduce", "inc"], 0);

    let target_file = harness.root().join("migrated/subject.py");
    fs::create_dir_all(target_file.parent().unwrap()).unwrap();
    fs::write(&target_file, INC_PROGRAM).unwrap();

    let gate = harness.json(&["--authority", auth, "gate", "inc"], 0);
    assert_eq!(gate["event"]["passed"], true);
    let report = read_report(harness.root(), &gate);
    assert_eq!(
        report["independence"]["copy_scan"]["status"],
        "not-applicable"
    );
    let too_small = report["independence"]["copy_scan"]["too_small_files"]
        .as_array()
        .expect("too_small_files must be reported for < 64-char original files");
    assert_eq!(too_small, &[Value::from("src/subject.py")]);
}
