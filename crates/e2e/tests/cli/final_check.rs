//! End-to-end tests for `ata --final` reports, end states, caching/`--again`, PTY audience,
//! and `ata propose --ignore-stderr`.

use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

use ata_runtime::RuntimeConfig;
use ata_types::{
    api::SetModeRequest,
    decisions::DecisionMode,
    json::{parse_strict, serde_json::Value},
};
use tempfile::TempDir;

const DONE_LINE: &str = "Behavior check done. Do not run it again. Finish anything else the person asked for, then report.";
const WAITING_LINE: &str =
    "Nothing left for the agent to fix; the person needs to decide waiting proposals.";

struct Project {
    folder: TempDir,
    authority: TempDir,
}

impl Project {
    fn new() -> Self {
        Self {
            folder: tempfile::tempdir().unwrap(),
            authority: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.folder.path().join(rel)
    }

    fn write(&self, rel: &str, text: &str) {
        let full = self.path(rel);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(ata_testkit::ata_bin());
        cmd.args(args)
            .current_dir(self.folder.path())
            .env("ATA_AUTHORITY_DIR", self.authority.path());
        cmd
    }

    fn run_human(&self, args: &[&str], envs: &[(&str, &str)], expected_exit: i32) -> String {
        let mut cmd = self.command(args);
        cmd.envs(envs.iter().copied());
        let output = cmd.output().unwrap();
        assert_exit(&output, args, expected_exit);
        String::from_utf8(output.stdout).unwrap()
    }

    fn run_json(&self, args: &[&str], envs: &[(&str, &str)], expected_exit: i32) -> Value {
        let mut cmd = self.command(args);
        cmd.arg("--json").envs(envs.iter().copied());
        let output = cmd.output().unwrap();
        assert_exit(&output, args, expected_exit);
        let stream = if output.stdout.is_empty() {
            &output.stderr
        } else {
            &output.stdout
        };
        parse_strict(String::from_utf8_lossy(stream).trim()).unwrap()
    }

    fn set_mode(&self, mode: DecisionMode) {
        let config = RuntimeConfig {
            authority_dir: Some(self.authority.path().to_path_buf()),
            ..RuntimeConfig::default()
        };
        let mut runtime = ata_runtime::open(self.folder.path().into(), config).unwrap();
        runtime.api().set_mode(SetModeRequest { mode }).unwrap();
    }
}

fn assert_exit(output: &Output, args: &[&str], expected: i32) {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "args={args:?}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn has_full_sha256_digest(text: &str) -> bool {
    let mut rest = text;
    while let Some(idx) = rest.find("sha256:") {
        let after = &rest[idx + "sha256:".len()..];
        let hex_len = after.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
        if hex_len == 64 {
            return true;
        }
        rest = after;
    }
    false
}

fn assert_plain_words(text: &str) {
    for banned in ["set-contract", "excluded", "points:", "arm ", "$bytes"] {
        assert!(
            !text.contains(banned),
            "found banned token {banned:?} in:\n{text}"
        );
    }
    assert!(
        !has_full_sha256_digest(text),
        "found full 64-char sha256 digest in:\n{text}"
    );
}

fn old_program(factor_expr: &str) -> String {
    format!(
        r#"import os
import sys

def parse_arg(values):
    if len(values) < 2:
        sys.exit("missing argument")
    try:
        return int(values[1])
    except ValueError:
        sys.exit("not a number")

number = parse_arg(sys.argv)
if number < -1000 or number > 1000:
    sys.exit("out of range")
multiplier = {factor_expr}
handle = open("out.txt", "w")
handle.write(str(number) + "\n")
handle.close()
print(number * multiplier)
"#
    )
}

fn new_program(factor_expr: &str) -> String {
    format!(
        r#"import os, sys

raw = sys.argv[1] if len(sys.argv) > 1 else ""
if not raw.lstrip("-").isdigit():
    raise SystemExit("not a number")
qty = int(raw)
if abs(qty) > 1000:
    raise SystemExit("out of range")
scale = {factor_expr}
with open("out.txt", "w", encoding="utf-8") as target:
    target.write(f"{{qty}}\n")
sys.stdout.write(f"{{qty * scale}}\n")
"#
    )
}

#[test]
fn final_done_state_cache_and_again_modes() {
    let project = Project::new();
    project.write(
        "src/old.py",
        &old_program("int(os.environ['TEST_RATE']) + int(open('data/base.txt').read())"),
    );
    project.write(
        "port/new.py",
        &new_program("int(open('data/base.txt').read()) + int(os.environ['TEST_RATE'])"),
    );
    project.write("data/base.txt", "2");
    project.write("inputs.jsonl", "{\"args\":[\"2\"]}\n{\"args\":[\"5\"]}\n");

    let env = [("TEST_RATE", "3")];
    project.run_json(
        &[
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
            "TEST_RATE",
        ],
        &env,
        0,
    );

    // First non-TTY agent call prints concise Done output with no Next, no --again, and no full
    // `What was never tried:` section.
    let agent_text = project.run_human(&["--final"], &env, 0);
    assert_plain_words(&agent_text);
    assert!(agent_text.contains(DONE_LINE), "{agent_text}");
    assert!(agent_text.contains("Checked "), "{agent_text}");
    assert!(!agent_text.contains("Next:"), "{agent_text}");
    assert!(!agent_text.contains("--again"), "{agent_text}");
    assert!(
        !agent_text.contains("What was never tried:"),
        "{agent_text}"
    );

    // JSON call hits cache and reports run counts, pass_env, input_origins, and never_tried.
    let cached = project.run_json(&["--final"], &env, 0);
    assert_eq!(cached["end_state"], "done", "{cached}");
    let unit = &cached["units"][0];
    assert_eq!(unit["cached"], true, "{unit}");
    assert_eq!(unit["runs"], 1, "{unit}");
    assert_eq!(unit["forced_runs"], 0, "{unit}");
    assert!(unit.get("next").is_none(), "{unit}");
    assert!(
        unit["pass_env"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "TEST_RATE"),
        "{unit}"
    );
    assert!(
        unit["input_origins"]["start"].as_u64().unwrap() > 0,
        "{unit}"
    );
    assert!(
        unit["never_tried"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        "{unit}"
    );

    // Non-TTY agent `--again` under `ask` is refused and returns cached result with timestamp.
    let refused = project.run_json(&["--final", "--again"], &env, 0);
    let refused_unit = &refused["units"][0];
    assert_eq!(refused_unit["cached"], true, "{refused_unit}");
    assert_eq!(refused_unit["rerun_refused"], true, "{refused_unit}");
    assert_eq!(
        refused_unit["rerun_refused_at"].as_array().unwrap().len(),
        1,
        "{refused_unit}"
    );
    assert_eq!(refused_unit["runs"], 1, "{refused_unit}");

    // Switching to `auto` lets the non-TTY agent force a fresh run with `--again`.
    project.set_mode(DecisionMode::Auto);
    let forced = project.run_json(&["--final", "--again"], &env, 0);
    let forced_unit = &forced["units"][0];
    assert_eq!(forced_unit["cached"], false, "{forced_unit}");
    assert_eq!(forced_unit["event"]["forced"], true, "{forced_unit}");
    assert_eq!(forced_unit["runs"], 2, "{forced_unit}");
    assert_eq!(forced_unit["forced_runs"], 1, "{forced_unit}");
}

#[test]
fn final_undecided_exclusion_waiting_vs_fix() {
    let project = Project::new();
    let old_prog = "\
import os, sys
open('run.log', 'w').write(os.environ['LOG_VAL'])
n = int(sys.argv[1])
if abs(n) > 1000:
    sys.exit('out of range')
print(n + 1)
";
    let new_prog = "\
import sys
open('run.log', 'w').write('first')
n = int(sys.argv[1])
if abs(n) > 1000:
    sys.exit('out of range')
print(n + 1)
";
    project.write("src/old.py", old_prog);
    project.write("port/new.py", new_prog);
    project.write("data/seed.txt", "1");
    project.write("inputs.jsonl", "{\"args\":[\"1\"]}\n{\"args\":[\"2\"]}\n");

    project.run_json(
        &[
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
            "LOG_VAL",
        ],
        &[("LOG_VAL", "first")],
        0,
    );
    let ignore = project.run_json(
        &["start", "--ignore-file", "run.log"],
        &[("LOG_VAL", "first")],
        0,
    );
    assert_eq!(ignore["proposals"][0]["opened"], true, "{ignore}");

    // With stdout and exit_code matching and only the undecided `run.log` exclusion failing
    // reproduction, end state is `waiting-for-decision` with outputs compared and no `Next:`.
    let waiting_text = project.run_human(&["--final"], &[("LOG_VAL", "second")], 1);
    assert_plain_words(&waiting_text);
    assert!(waiting_text.contains(WAITING_LINE), "{waiting_text}");
    assert!(!waiting_text.contains("Next:"), "{waiting_text}");
    assert!(!waiting_text.contains("0/0"), "{waiting_text}");

    let waiting_json = project.run_json(&["--final"], &[("LOG_VAL", "second")], 1);
    assert_eq!(
        waiting_json["end_state"], "waiting-for-decision",
        "{waiting_json}"
    );
    let waiting_unit = &waiting_json["units"][0];
    assert!(
        waiting_unit["outputs_total"].as_u64().unwrap() > 0,
        "{waiting_unit}"
    );
    assert!(waiting_unit.get("next").is_none(), "{waiting_unit}");

    // Introducing a real stdout bug alongside a `run.log` mismatch transitions to `fix`,
    // groups both differences, and prints `Next:`.
    let buggy_new = "\
import sys
open('run.log', 'w').write('other')
n = int(sys.argv[1])
if abs(n) > 1000:
    sys.exit('out of range')
print(n + 2)
";
    project.write("port/new.py", buggy_new);
    let fix_text = project.run_human(&["--final"], &[("LOG_VAL", "second")], 1);
    assert_plain_words(&fix_text);
    assert!(fix_text.contains("Next:"), "{fix_text}");

    let fix_json = project.run_json(&["--final"], &[("LOG_VAL", "second")], 1);
    assert_eq!(fix_json["end_state"], "fix", "{fix_json}");
    let fix_unit = &fix_json["units"][0];
    assert!(fix_unit["next"].is_string(), "{fix_unit}");
    let diffs = fix_unit["differences"].as_array().unwrap();
    assert!(
        diffs
            .iter()
            .any(|d| d["cause"]["kind"] == "waiting-decision"),
        "expected waiting-decision group in {diffs:?}"
    );
    assert!(
        diffs.iter().any(|d| d["cause"]["kind"] == "mismatch"),
        "expected mismatch group in {diffs:?}"
    );
}

#[test]
fn final_crash_stderr_propose_ignore_stderr_and_accepted_sealed_differences() {
    let project = Project::new();
    let old_prog = r#"import sys

def compute(items):
    if len(items) < 2:
        sys.stderr.write("old traceback: missing value\n")
        return 1
    try:
        amount = int(items[1])
    except ValueError:
        sys.stderr.write("old traceback: invalid number\n")
        return 1
    if amount < 0 or amount > 100:
        sys.stderr.write(f"old traceback: value {amount} rejected\n")
        return 1
    sys.stdout.write(f"{amount * 2}\n")
    return 0

sys.exit(compute(sys.argv))
"#;
    let new_prog = r#"import sys

def handle_request():
    token = sys.argv[1] if len(sys.argv) > 1 else ""
    if not token or not token.lstrip("-").isdigit():
        print("new panic: bad input", file=sys.stderr)
        raise SystemExit(1)
    val = int(token)
    if val < 0 or val > 100:
        print(f"new panic: out of bounds ({val})", file=sys.stderr)
        raise SystemExit(1)
    doubled = val + val
    print(doubled)

handle_request()
"#;
    project.write("src/old.py", old_prog);
    project.write("port/new.py", new_prog);
    project.write("data/seed.txt", "1");
    project.write(
        "inputs.jsonl",
        "{\"args\":[{\"vary\":\"5\"}]}\n{\"args\":[\"-1\"]}\n",
    );

    project.run_json(
        &[
            "start",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/new.py",
            "--shared",
            "data",
            "--inputs",
            "inputs.jsonl",
        ],
        &[],
        0,
    );

    // First `ata --final` fails on crash stderr (visible and sealed, revealing the failed sealed
    // batch) and suggests `ata propose main --ignore-stderr --reason`.
    let fail_text = project.run_human(&["--final"], &[], 1);
    assert_plain_words(&fail_text);
    assert!(
        fail_text.contains("ata propose main --ignore-stderr --reason"),
        "{fail_text}"
    );
    let fail_json = project.run_json(&["--final"], &[], 1);
    assert_eq!(fail_json["end_state"], "fix", "{fail_json}");
    assert_eq!(
        fail_json["units"][0]["suggest_ignore_stderr"], true,
        "{fail_json}"
    );

    // Under `auto`, proposing `--ignore-stderr` takes effect at once.
    project.set_mode(DecisionMode::Auto);
    let proposed = project.run_json(
        &[
            "propose",
            "main",
            "--ignore-stderr",
            "--reason",
            "tracebacks differ",
        ],
        &[],
        0,
    );
    assert_eq!(proposed["proposal"]["action"], "set-contract", "{proposed}");

    // Next `ata --final` passes; accepted_differences groups visible + revealed sealed diffs
    // with decoded plain text (not raw base64 / `$bytes`).
    let pass_text = project.run_human(&["--final"], &[], 0);
    assert_plain_words(&pass_text);
    assert!(pass_text.contains(DONE_LINE), "{pass_text}");

    let pass_json = project.run_json(&["--final"], &[], 0);
    assert_eq!(pass_json["end_state"], "done", "{pass_json}");
    let accepted = pass_json["units"][0]["accepted_differences"]
        .as_array()
        .unwrap();
    assert!(!accepted.is_empty(), "{pass_json}");
    let stderr_group = accepted
        .iter()
        .find(|g| g["location"] == "stderr")
        .unwrap_or_else(|| panic!("missing stderr accepted group in {accepted:?}"));
    let visible = stderr_group["visible_count"].as_u64().unwrap();
    let sealed = stderr_group["sealed_count"].as_u64().unwrap();
    let total = stderr_group["count"].as_u64().unwrap();
    assert!(
        visible >= 1,
        "expected visible accepted diffs: {stderr_group}"
    );
    assert!(
        sealed >= 1,
        "expected revealed sealed accepted diffs: {stderr_group}"
    );
    assert_eq!(total, visible + sealed, "{stderr_group}");

    let example = &stderr_group["example"];
    let exp_text = example["expected"]["text"].as_str().unwrap();
    let act_text = example["actual"]["text"].as_str().unwrap();
    assert!(exp_text.contains("old traceback"), "{example}");
    assert!(act_text.contains("new panic"), "{example}");
    assert!(!exp_text.contains("$bytes"), "{example}");
    assert!(!act_text.contains("$bytes"), "{example}");
    assert!(
        example["expected"]["raw"]
            .as_str()
            .unwrap()
            .contains("$bytes"),
        "{example}"
    );

    // `--verbose` includes technical digests and details.
    let verbose_text = project.run_human(&["--final", "--verbose"], &[], 0);
    assert!(
        verbose_text.contains("Technical details:"),
        "{verbose_text}"
    );
    assert!(has_full_sha256_digest(&verbose_text), "{verbose_text}");
}

#[cfg(unix)]
fn run_in_pty(
    project: &Project,
    args: &[&str],
    envs: &[(&str, &str)],
    expected_exit: i32,
) -> String {
    let script = r#"
import errno, os, pty, select, subprocess, sys
master, slave = pty.openpty()
cmd = sys.argv[1:]
proc = subprocess.Popen(cmd, stdin=slave, stdout=slave, stderr=slave, close_fds=True)
os.close(slave)
chunks = []
while True:
    try:
        data = os.read(master, 4096)
    except OSError as err:
        if err.errno == errno.EIO:
            break
        raise
    if not data:
        break
    chunks.append(data)
os.close(master)
code = proc.wait()
sys.stdout.buffer.write(b"".join(chunks))
sys.exit(code)
"#;
    let bin = ata_testkit::ata_bin();
    let mut cmd = Command::new("python3");
    cmd.arg("-c")
        .arg(script)
        .arg(&bin)
        .args(args)
        .current_dir(project.folder.path())
        .env("ATA_AUTHORITY_DIR", project.authority.path())
        .envs(envs.iter().copied());
    let output = cmd.output().unwrap();
    assert_exit(&output, args, expected_exit);
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

#[cfg(unix)]
#[test]
fn final_tty_person_report_and_ask_again() {
    let project = Project::new();
    project.write("src/old.py", &old_program("int(os.environ['PERSON_RATE'])"));
    project.write(
        "port/new.py",
        &new_program("int(os.environ['PERSON_RATE'])"),
    );
    project.write("data/seed.txt", "1");
    project.write("inputs.jsonl", "{\"args\":[\"2\"]}\n{\"args\":[\"5\"]}\n");

    let env = [("PERSON_RATE", "4")];
    project.run_json(
        &[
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
            "PERSON_RATE",
        ],
        &env,
        0,
    );

    // Real PTY triggers the person report with full plain-word sections.
    let person_text = run_in_pty(&project, &["--final"], &env, 0);
    assert_plain_words(&person_text);
    assert!(person_text.contains(DONE_LINE), "{person_text}");
    assert!(
        person_text.contains("What was never tried:"),
        "{person_text}"
    );
    assert!(person_text.contains("final check runs:"), "{person_text}");
    assert!(
        person_text.contains("environment variables passed:"),
        "{person_text}"
    );
    assert!(person_text.contains("PERSON_RATE"), "{person_text}");
    assert!(person_text.contains("ran independently:"), "{person_text}");

    // Under `ask`, a TTY person IS allowed to force a rerun with `--again`.
    let rerun_text = run_in_pty(&project, &["--final", "--again"], &env, 0);
    assert_plain_words(&rerun_text);
    assert!(
        rerun_text.contains("final check runs: 2, 1 forced"),
        "{rerun_text}"
    );
    assert!(
        !rerun_text.contains("refused"),
        "TTY person --again under ask must succeed:\n{rerun_text}"
    );

    // Confirm persisted run counts and no refusal log via non-TTY JSON.
    let after = project.run_json(&["--final"], &env, 0);
    let unit = &after["units"][0];
    assert_eq!(unit["runs"], 2, "{unit}");
    assert_eq!(unit["forced_runs"], 1, "{unit}");
    assert_eq!(
        unit["rerun_refused_at"].as_array().unwrap().len(),
        0,
        "{unit}"
    );
}
