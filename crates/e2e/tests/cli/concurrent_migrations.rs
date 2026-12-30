//! Two separate project folders running concurrent migrations under one shared authority directory.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Barrier},
    thread,
};

use ata_runtime::RuntimeConfig;
use ata_types::{
    api::StatusRequest,
    json::{parse_strict, serde_json::Value},
};
use tempfile::TempDir;

const ALPHA_OLD: &str = r#"import sys

def compute(raw):
    try:
        value = int(raw)
    except ValueError:
        sys.exit("alpha bad input")
    if value < 0:
        sys.exit("alpha negative")
    return value * 2

if len(sys.argv) < 2:
    sys.exit("alpha missing arg")
arg = sys.argv[1]
result = compute(arg)
with open("result.txt", "w") as handle:
    handle.write(f"alpha:{arg}\n")
print(f"alpha:{result}")
"#;

const ALPHA_NEW_RIGHT: &str = r#"from pathlib import Path
from sys import argv, stderr, exit

def double_text(text):
    try:
        number = int(text)
    except ValueError:
        print("alpha bad input", file=stderr)
        exit(1)
    if number < 0:
        print("alpha negative", file=stderr)
        exit(1)
    return number + number

if len(argv) < 2:
    print("alpha missing arg", file=stderr)
    exit(1)
token = argv[1]
doubled = double_text(token)
Path("result.txt").write_text(f"alpha:{token}\n")
print(f"alpha:{doubled}")
"#;

const BETA_OLD: &str = r#"import sys

def scale(raw):
    try:
        value = int(raw)
    except ValueError:
        sys.exit("beta bad input")
    if value < 0:
        sys.exit("beta negative")
    return value * 5

if len(sys.argv) < 2:
    sys.exit("beta missing arg")
arg = sys.argv[1]
result = scale(arg)
with open("result.txt", "w") as handle:
    handle.write(f"beta:{arg}\n")
print(f"beta:{result}")
"#;

const BETA_NEW_WRONG: &str = r#"from pathlib import Path
from sys import argv, stderr, exit

def quintuple_buggy(text):
    try:
        number = int(text)
    except ValueError:
        print("beta bad input", file=stderr)
        exit(1)
    if number < 0:
        print("beta negative", file=stderr)
        exit(1)
    return number * 5 + 1

if len(argv) < 2:
    print("beta missing arg", file=stderr)
    exit(1)
token = argv[1]
scaled = quintuple_buggy(token)
Path("result.txt").write_text(f"beta:{token}\n")
print(f"beta:{scaled}")
"#;

struct Spec {
    old_program: &'static str,
    new_program: &'static str,
    initial_inputs: &'static str,
    more_inputs: &'static str,
    diff_exit: i32,
    gate_exit: i32,
}

fn write_file(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn run_json(project: &Path, data_home: &Path, args: &[&str], expected_exit: i32) -> Value {
    let output = Command::new(ata_testkit::ata_bin())
        .current_dir(project)
        .env("XDG_DATA_HOME", data_home)
        .env_remove("ATA_AUTHORITY_DIR")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(expected_exit),
        "project={} args={args:?}\nstdout: {stdout}\nstderr: {stderr}",
        project.display()
    );
    let text = if stdout.is_empty() {
        stderr.as_ref()
    } else {
        stdout.as_ref()
    };
    parse_strict(text.trim()).unwrap_or_else(|err| panic!("{err}\n{text}"))
}

fn run_migration(
    root: PathBuf,
    data_home: PathBuf,
    barrier: Arc<Barrier>,
    spec: Spec,
) -> (Value, Value, Value, Value) {
    write_file(&root, "src/old.py", spec.old_program);
    write_file(&root, "port/new.py", spec.new_program);
    write_file(&root, "inputs.jsonl", spec.initial_inputs);
    write_file(&root, "more.jsonl", spec.more_inputs);

    barrier.wait();
    let started = run_json(
        &root,
        &data_home,
        &[
            "start",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/new.py",
            "--inputs",
            "inputs.jsonl",
        ],
        0,
    );

    barrier.wait();
    let added = run_json(&root, &data_home, &["add", "more.jsonl"], 0);

    barrier.wait();
    let diff = run_json(&root, &data_home, &["diff", "--extra", "0"], spec.diff_exit);

    barrier.wait();
    let gate = run_json(&root, &data_home, &["--final"], spec.gate_exit);

    (started, added, diff, gate)
}

#[test]
fn concurrent_two_folder_migrations_stay_isolated_under_one_authority() {
    let shared_data_home = TempDir::new().unwrap();
    let right_dir = TempDir::new().unwrap();
    let wrong_dir = TempDir::new().unwrap();
    let barrier = Arc::new(Barrier::new(2));

    let right_root = right_dir.path().to_path_buf();
    let wrong_root = wrong_dir.path().to_path_buf();
    let data_home = shared_data_home.path().to_path_buf();

    let t_right = {
        let root = right_root.clone();
        let data = data_home.clone();
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            run_migration(
                root,
                data,
                barrier,
                Spec {
                    old_program: ALPHA_OLD,
                    new_program: ALPHA_NEW_RIGHT,
                    initial_inputs: "{\"args\":[\"12345\"]}\n{\"args\":[\"12346\"]}\n",
                    more_inputs: "{\"args\":[\"12347\"]}\n",
                    diff_exit: 0,
                    gate_exit: 0,
                },
            )
        })
    };

    let t_wrong = {
        let root = wrong_root.clone();
        let data = data_home.clone();
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            run_migration(
                root,
                data,
                barrier,
                Spec {
                    old_program: BETA_OLD,
                    new_program: BETA_NEW_WRONG,
                    initial_inputs: "{\"args\":[\"87651\"]}\n{\"args\":[\"87652\"]}\n",
                    more_inputs: "{\"args\":[\"87653\"]}\n",
                    diff_exit: 1,
                    gate_exit: 1,
                },
            )
        })
    };

    let (right_start, right_add, right_diff, right_gate) = t_right.join().unwrap();
    let (wrong_start, wrong_add, wrong_diff, wrong_gate) = t_wrong.join().unwrap();

    // Both started and added inputs cleanly under the same unit name `main`.
    assert_eq!(right_start["recording"]["recorded"][0]["unit"], "main");
    assert_eq!(wrong_start["recording"]["recorded"][0]["unit"], "main");
    assert_eq!(right_add["added"], 1);
    assert_eq!(wrong_add["added"], 1);

    // Distinct project_ids in `.ata/session.json`.
    let right_session: Value =
        parse_strict(&fs::read_to_string(right_root.join(".ata/session.json")).unwrap()).unwrap();
    let wrong_session: Value =
        parse_strict(&fs::read_to_string(wrong_root.join(".ata/session.json")).unwrap()).unwrap();
    assert_ne!(
        right_session["project_id"], wrong_session["project_id"],
        "two project folders must have distinct project_id values"
    );

    // Each folder lists only its own inputs.
    let listed = |root: &Path| run_json(root, &data_home, &["inputs", "main"], 0).to_string();
    let (right_listed, wrong_listed) = (listed(&right_root), listed(&wrong_root));
    assert!(right_listed.contains("\"12345\"") && right_listed.contains("\"12347\""));
    assert!(!right_listed.contains("\"87651\"") && !right_listed.contains("\"87653\""));
    assert!(wrong_listed.contains("\"87651\"") && wrong_listed.contains("\"87653\""));
    assert!(!wrong_listed.contains("\"12345\"") && !wrong_listed.contains("\"12347\""));

    // Each recorded baseline holds only its own inputs and observations (no cross-talk).
    let baseline = |root: &Path, report: &Value| {
        let digest = report["units"][0]["event"]["baseline_digest"]
            .as_str()
            .unwrap();
        let object = root.join(".ata/objects").join(&digest["sha256:".len()..]);
        (digest.to_owned(), fs::read_to_string(object).unwrap())
    };
    let (right_digest, right_text) = baseline(&right_root, &right_gate);
    let (wrong_digest, wrong_text) = baseline(&wrong_root, &wrong_gate);
    assert_ne!(right_digest, wrong_digest);
    let right_doc = parse_strict(&right_text).unwrap();
    let wrong_doc = parse_strict(&wrong_text).unwrap();
    assert_eq!(right_doc["scenarios"].as_array().unwrap().len(), 3);
    assert_eq!(wrong_doc["scenarios"].as_array().unwrap().len(), 3);
    // Observations in each baseline contain only its own prefix (`alpha:` vs `beta:`).
    let right_obs = right_doc["observations"].to_string();
    let wrong_obs = wrong_doc["observations"].to_string();
    // Base64 of "alpha:" starts with "YWxwaGE6"; "beta:" starts with "YmV0YTo".
    assert!(right_obs.contains("YWxwaGE6"), "{right_obs}");
    assert!(!right_obs.contains("YmV0YTo"), "{right_obs}");
    assert!(wrong_obs.contains("YmV0YTo"), "{wrong_obs}");
    assert!(!wrong_obs.contains("YWxwaGE6"), "{wrong_obs}");

    // Each `.ata/work/last-diff.json` belongs to its own folder and matches its verdict.
    let right_last: Value =
        parse_strict(&fs::read_to_string(right_root.join(".ata/work/last-diff.json")).unwrap())
            .unwrap();
    let wrong_last: Value =
        parse_strict(&fs::read_to_string(wrong_root.join(".ata/work/last-diff.json")).unwrap())
            .unwrap();
    assert_eq!(right_last["part"], "main");
    assert_eq!(right_last["result"], right_diff);
    assert_eq!(right_last["result"]["same"], 3);
    assert_eq!(right_last["result"]["different"], 0);
    assert_eq!(wrong_last["part"], "main");
    assert_eq!(wrong_last["result"], wrong_diff);
    assert_eq!(wrong_last["result"]["same"], 0);
    assert_eq!(wrong_last["result"]["different"], 3);
    let wrong_last_text = wrong_last.to_string();
    assert!(wrong_last_text.contains("beta:"), "{wrong_last_text}");
    assert!(!wrong_last_text.contains("alpha:"), "{wrong_last_text}");

    // Right port passes the final check; wrong port fails it.
    assert_eq!(
        right_gate["units"][0]["event"]["passed"], true,
        "{right_gate}"
    );
    assert_eq!(
        wrong_gate["units"][0]["event"]["passed"], false,
        "{wrong_gate}"
    );

    // Both histories verify cleanly with zero corruption.
    let state = |root: &Path, expected: &str| {
        let status = run_json(root, &data_home, &[], 0);
        assert_eq!(status["units"][0]["state"], expected, "{status}");
        assert_eq!(
            status["units"][0]["problems"]
                .as_array()
                .unwrap()
                .is_empty(),
            expected == "done",
            "{status}"
        );
    };
    state(&right_root, "done");
    state(&wrong_root, "fix");
    for root in [&right_root, &wrong_root] {
        let config = RuntimeConfig {
            key_dir: Some(data_home.join("ata/keys")),
            ..RuntimeConfig::default()
        };
        let status = ata_runtime::open(root.clone(), config)
            .unwrap()
            .api()
            .status(StatusRequest { unit: None })
            .unwrap();
        assert!(status.units[0].unauthenticated_decisions.is_empty());
    }
}
