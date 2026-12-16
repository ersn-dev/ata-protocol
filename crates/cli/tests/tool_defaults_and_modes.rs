//! End-to-end tests for issue #126: out-of-the-box manifest tool defaults at `ata init`,
//! zero-prompt snapshot locking, honest independence reporting under `--no-snapshot` or
//! disabled/relaxed layers, and `default` vs `--strict` verification modes (with display-only
//! `--verbose`).

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use ata_testkit::{fake_project, install_test_tool};
use ata_types::json::{
    canonical_json, parse_strict,
    serde_json::{Value, json},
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
    print('orig-log')
    return computed_successor
";

const TARGET_WITH_DIFFERENT_STDOUT: &str = "\
def inc(x):
    if x < 0:
        raise ValueError('negative input')
    print('migrated-log')
    return x + 1
";

const WRONG_VALUE_TARGET: &str = "\
def inc(x):
    if x < 0:
        raise ValueError('negative input')
    print('migrated-log')
    return x + 99
";

const CLEAN_TARGET_NO_STDOUT: &str = "\
def inc(x):
    if x < 0:
        raise ValueError('negative input')
    print('orig-log')
    return x + 1
";

struct Harness {
    project: TempDir,
    config: TempDir,
    tool_dir: PathBuf,
}

impl Harness {
    fn new(original_source: &str, inputs: &[i64], observations: &[&str]) -> Self {
        let project = fake_project(original_source);
        let config = tempfile::tempdir().unwrap();
        let tool_dir = install_test_tool(config.path().join("inc-fixture"), inputs, observations);
        Self {
            project,
            config,
            tool_dir,
        }
    }

    fn root(&self) -> &Path {
        self.project.path()
    }

    fn run_raw(&self, args: &[&str], exit: i32) -> Output {
        let output = Command::new(env!("CARGO_BIN_EXE_ata"))
            .current_dir(self.root())
            .env("ATA_TOOL_PATH", &self.tool_dir)
            .env("XDG_DATA_HOME", self.config.path())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(exit),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn human(&self, args: &[&str], exit: i32) -> String {
        String::from_utf8(self.run_raw(args, exit).stdout).unwrap()
    }

    fn json(&self, args: &[&str], exit: i32) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        let output = self.run_raw(&full, exit);
        let text = String::from_utf8(if exit == 2 {
            output.stderr
        } else {
            output.stdout
        })
        .unwrap();
        parse_strict(&text).unwrap_or_else(|err| panic!("invalid json ({err}):\n{text}"))
    }

    fn read_object(&self, digest: &str) -> Value {
        let hex = digest.strip_prefix("sha256:").expect("sha256 digest");
        let path = self.root().join(".ata/objects").join(hex);
        let text = fs::read_to_string(&path).expect("stored object");
        parse_strict(&text).expect("valid object json")
    }
}

fn write_checker_script(path: &Path, marker: &str, claim_pass: &str, claim_fail: &str) {
    let script = format!(
        "import json, pathlib, sys\n\
req = json.loads(sys.stdin.read())\n\
target = pathlib.Path(req['bindings']['artifacts']['subject']).read_text()\n\
if {marker:?} in target:\n\
\x20\x20\x20\x20out = {{'ok': {{'claim': {claim_fail:?}, 'status': 'fail'}}}}\n\
else:\n\
\x20\x20\x20\x20out = {{'ok': {{'claim': {claim_pass:?}, 'status': 'pass'}}}}\n\
sys.stdout.write(json.dumps(out) + '\\n')\n"
    );
    fs::write(path, script).unwrap();
}

#[test]
fn init_activates_manifest_defaults_and_strict_vs_verbose_modes() {
    let harness = Harness::new(LONG_ORIGINAL, &[1, 2, 3, 4], &["result", "stdout"]);
    let authority = tempfile::tempdir().unwrap();
    let auth = authority.path().to_str().unwrap();

    // Write two checkers into the tool directory: one non-optional (default-enabled) and one optional (--strict).
    write_checker_script(
        &harness.tool_dir.join("fast_lint.py"),
        "FAIL_FAST_LINT",
        "fast lint passed",
        "fast lint failed",
    );
    write_checker_script(
        &harness.tool_dir.join("deep_audit.py"),
        "FAIL_DEEP_AUDIT",
        "deep audit passed",
        "deep audit failed",
    );

    let manifest_path = harness.tool_dir.join("ata-tool.json");
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["targets"]["target"]["files"]["fast_lint_py"] = json!("fast_lint.py");
    manifest["targets"]["target"]["files"]["deep_audit_py"] = json!("deep_audit.py");
    manifest["targets"]["target"]["checkers"] = json!({
        "fast_lint": {
            "version": "1",
            "command": ["python3", {"file": "fast_lint_py"}],
            "files": ["fast_lint_py"],
            "inputs": {"artifacts": ["subject"]}
        },
        "deep_audit": {
            "version": "1",
            "kind": "x-deep-audit",
            "optional": true,
            "command": ["python3", {"file": "deep_audit_py"}],
            "files": ["deep_audit_py"],
            "inputs": {"artifacts": ["subject"]}
        }
    });
    manifest["targets"]["target"]["policy"] = json!({
        "hidden_count": 1,
        "sealed": {
            "batch_size": 4,
            "strict_batch_size": 8
        },
        "copy_scan": {
            "enabled": true,
            "ignore": ["boilerplate.py"]
        }
    });
    manifest["targets"]["target"]["sources"] = json!({
        "original": {
            "compare": {
                "key_order": true,
                "messages": false,
                "error_native": true
            },
            "may_differ": {
                "stdout-note": "after-call:$.stdout"
            }
        }
    });
    fs::write(&manifest_path, canonical_json(&manifest).unwrap()).unwrap();

    // 1. `ata init` prints every non-default/relaxed setting transparently with no prompt.
    let init_out = harness.human(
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
    assert!(
        init_out.contains("Tool snapshot: pinned (sha256:"),
        "{init_out}"
    );
    assert!(init_out.contains("may-differ"), "{init_out}");
    assert!(init_out.contains("stdout-note"), "{init_out}");
    assert!(init_out.contains("fast_lint"), "{init_out}");
    assert!(init_out.contains("x-fast_lint"), "{init_out}");
    assert!(init_out.contains("deep_audit"), "{init_out}");
    assert!(init_out.contains("optional"), "{init_out}");
    assert!(init_out.contains("hidden_count: 1"), "{init_out}");
    assert!(init_out.contains("batch_size=4"), "{init_out}");
    assert!(init_out.contains("strict_batch_size=8"), "{init_out}");
    assert!(init_out.contains("boilerplate.py"), "{init_out}");

    harness.json(&["--authority", auth, "discover"], 0);
    harness.json(
        &["--authority", auth, "record", "inc", "--seal-count", "20"],
        0,
    );
    harness.json(&["--authority", auth, "reproduce", "inc"], 0);

    // Write migrated target whose stdout differs (allowed by tool may_differ) and has a
    // boilerplate file matching original (allowed by tool copy_scan.ignore).
    let target_file = harness.root().join("migrated/subject.py");
    fs::create_dir_all(target_file.parent().unwrap()).unwrap();
    fs::write(&target_file, TARGET_WITH_DIFFERENT_STDOUT).unwrap();
    fs::write(
        harness.root().join("migrated/boilerplate.py"),
        LONG_ORIGINAL,
    )
    .unwrap();

    // 2. Default mode gate passes out of the box (no hand-written policy.json or contract.json).
    let gate_default = harness.human(&["--authority", auth, "gate", "inc"], 0);
    assert!(gate_default.contains("mode: default"), "{gate_default}");
    assert!(
        gate_default.contains("defaults: contract=tool, policy=tool, checkers=tool"),
        "{gate_default}"
    );
    assert!(
        gate_default.contains("ran independently: yes"),
        "{gate_default}"
    );

    let gate_default_json = harness.json(&["--authority", auth, "gate", "inc"], 0);
    let report_default = harness.read_object(
        gate_default_json["event"]["report_digest"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(
        report_default["schema"],
        "urn:ata-protocol:schema:evidence:1"
    );
    assert_eq!(report_default["mode"], "default");
    assert_eq!(report_default["defaults"]["contract"], "tool");
    assert_eq!(report_default["defaults"]["policy"], "tool");
    assert_eq!(report_default["defaults"]["checkers"], "tool");
    assert_eq!(report_default["independence"]["sealed"]["batch_size"], 4);
    assert_eq!(report_default["independence"]["hidden"]["status"], "used");
    let items_default = report_default["items"].as_array().unwrap();
    assert_eq!(items_default.len(), 1);
    assert_eq!(items_default[0]["kind"], "x-fast_lint");

    // 3. `--verbose` is display-only and never changes mode, verdict, or inputs_digest.
    let gate_verbose_json = harness.json(&["--authority", auth, "gate", "inc", "--verbose"], 0);
    assert_eq!(
        gate_verbose_json["event"]["inputs_digest"],
        gate_default_json["event"]["inputs_digest"]
    );
    let report_verbose = harness.read_object(
        gate_verbose_json["event"]["report_digest"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(report_verbose["mode"], "default");
    assert_eq!(report_verbose["items"].as_array().unwrap().len(), 1);
    assert_eq!(report_verbose["independence"]["sealed"]["batch_size"], 4);

    // 4. `--strict` enables `optional: true` checkers and uses `strict_batch_size` (8).
    let gate_strict_human = harness.human(&["--authority", auth, "gate", "inc", "--strict"], 0);
    assert!(
        gate_strict_human.contains("mode: strict"),
        "{gate_strict_human}"
    );

    let conf = harness.json(&["--authority", auth, "confidence", "inc"], 0);
    let unit_conf = &conf["units"][0];
    assert_eq!(unit_conf["components"]["mode"], "strict");
    assert_eq!(unit_conf["components"]["defaults"]["contract"], "tool");
    assert_eq!(unit_conf["components"]["defaults"]["policy"], "tool");
    assert_eq!(unit_conf["components"]["defaults"]["checkers"], "tool");
    assert_eq!(unit_conf["components"]["sealed"]["batch_size"], 8);
    assert_eq!(
        unit_conf["components"]["checkers"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Optional checker failure is caught in `--strict` even when `default` passes.
    fs::write(
        &target_file,
        format!("# FAIL_DEEP_AUDIT\n{TARGET_WITH_DIFFERENT_STDOUT}"),
    )
    .unwrap();
    harness.human(&["--authority", auth, "gate", "inc"], 0);
    let strict_fail = harness.human(&["--authority", auth, "gate", "inc", "--strict"], 1);
    assert!(
        strict_fail.contains("deep_audit") && strict_fail.contains("failed"),
        "{strict_fail}"
    );

    // 5. Unexpected behavioral diff (outside `may_differ`) still fails loudly.
    fs::write(&target_file, WRONG_VALUE_TARGET).unwrap();
    let wrong_fail = harness.human(&["--authority", auth, "gate", "inc"], 1);
    assert!(
        wrong_fail.contains("mismatches outside the approved contract"),
        "{wrong_fail}"
    );
}

#[test]
fn unpinned_or_disabled_layers_never_report_ran_independently_yes() {
    // Case A: `--no-snapshot` -> tool defaults run, but reports `tool: unpinned` and `ran independently: unknown`.
    {
        let harness = Harness::new(LONG_ORIGINAL, &[1, 2, 3], &["result", "stdout"]);
        let authority = tempfile::tempdir().unwrap();
        let auth = authority.path().to_str().unwrap();

        let init_out = harness.human(
            &[
                "--authority",
                auth,
                "init",
                "--tool",
                "inc-fixture",
                "--workspace",
                "migrated",
                "--no-snapshot",
            ],
            0,
        );
        assert!(init_out.contains("unpinned (--no-snapshot)"), "{init_out}");

        harness.json(&["--authority", auth, "discover"], 0);
        harness.json(
            &["--authority", auth, "record", "inc", "--seal-count", "10"],
            0,
        );
        harness.json(&["--authority", auth, "reproduce", "inc"], 0);

        let target_file = harness.root().join("migrated/subject.py");
        fs::create_dir_all(target_file.parent().unwrap()).unwrap();
        fs::write(&target_file, CLEAN_TARGET_NO_STDOUT).unwrap();

        let gate_out = harness.human(&["--authority", auth, "gate", "inc"], 0);
        assert!(gate_out.contains("tool: unpinned"), "{gate_out}");
        assert!(
            gate_out.contains("ran independently: unknown"),
            "{gate_out}"
        );
        assert!(!gate_out.contains("ran independently: yes"), "{gate_out}");

        let conf_human = harness.human(&["--authority", auth, "confidence", "inc"], 0);
        assert!(conf_human.contains("tool: unpinned"), "{conf_human}");
        assert!(
            conf_human.contains("ran independently: unknown"),
            "{conf_human}"
        );

        let conf_json = harness.json(&["--authority", auth, "confidence", "inc"], 0);
        assert_eq!(conf_json["units"][0]["ran_independently"], "unknown");
        assert_eq!(conf_json["units"][0]["level"], "low");
    }

    // Case B: `copy_scan.enabled: false` in manifest policy -> copy_scan not-run -> ran independently: unknown.
    {
        let harness = Harness::new(LONG_ORIGINAL, &[1, 2, 3], &["result", "stdout"]);
        let authority = tempfile::tempdir().unwrap();
        let auth = authority.path().to_str().unwrap();

        let manifest_path = harness.tool_dir.join("ata-tool.json");
        let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["targets"]["target"]["policy"] = json!({
            "copy_scan": { "enabled": false }
        });
        fs::write(&manifest_path, canonical_json(&manifest).unwrap()).unwrap();

        let init_out = harness.human(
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
        assert!(init_out.contains("copy_scan: disabled"), "{init_out}");

        harness.json(&["--authority", auth, "discover"], 0);
        harness.json(
            &["--authority", auth, "record", "inc", "--seal-count", "10"],
            0,
        );
        harness.json(&["--authority", auth, "reproduce", "inc"], 0);

        let target_file = harness.root().join("migrated/subject.py");
        fs::create_dir_all(target_file.parent().unwrap()).unwrap();
        fs::write(&target_file, CLEAN_TARGET_NO_STDOUT).unwrap();

        let gate_out = harness.human(&["--authority", auth, "gate", "inc"], 0);
        assert!(
            gate_out.contains("ran independently: unknown"),
            "{gate_out}"
        );
        let conf_json = harness.json(&["--authority", auth, "confidence", "inc"], 0);
        assert_eq!(conf_json["units"][0]["ran_independently"], "unknown");
        assert_eq!(
            conf_json["units"][0]["components"]["copy_scan"]["status"],
            "not-run"
        );
    }

    // Case C: `sealed.batch_size: 0` in manifest policy -> sealed not-run -> ran independently: unknown.
    {
        let harness = Harness::new(LONG_ORIGINAL, &[1, 2, 3], &["result", "stdout"]);
        let authority = tempfile::tempdir().unwrap();
        let auth = authority.path().to_str().unwrap();

        let manifest_path = harness.tool_dir.join("ata-tool.json");
        let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["targets"]["target"]["policy"] = json!({
            "sealed": { "batch_size": 0 }
        });
        fs::write(&manifest_path, canonical_json(&manifest).unwrap()).unwrap();

        harness.human(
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
        harness.json(
            &["--authority", auth, "record", "inc", "--seal-count", "10"],
            0,
        );
        harness.json(&["--authority", auth, "reproduce", "inc"], 0);

        let target_file = harness.root().join("migrated/subject.py");
        fs::create_dir_all(target_file.parent().unwrap()).unwrap();
        fs::write(&target_file, CLEAN_TARGET_NO_STDOUT).unwrap();

        let gate_out = harness.human(&["--authority", auth, "gate", "inc"], 0);
        assert!(
            gate_out.contains("ran independently: unknown"),
            "{gate_out}"
        );
        let conf_json = harness.json(&["--authority", auth, "confidence", "inc"], 0);
        assert_eq!(conf_json["units"][0]["ran_independently"], "unknown");
        assert_eq!(
            conf_json["units"][0]["components"]["sealed"]["status"],
            "not-run"
        );
    }
}
