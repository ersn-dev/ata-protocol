//! End-to-end tests for issue #74: sealed fuzzed scenarios, recorded-answer port detection,
//! permanent visibility after reveal, agent confidentiality, `ata seal`, `--authority`, and
//! `ata fuzzer default`.

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use ata_testkit::{INC_PROGRAM, fake_project, install_test_tool};
use ata_types::{
    json::{parse_strict, serde_json::Value},
    sealed::REVEALED_BATCH_SCHEMA,
};
use tempfile::TempDir;

struct Fixture {
    project: TempDir,
    config: TempDir,
    tool_dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let project = fake_project(INC_PROGRAM);
        let config = tempfile::tempdir().unwrap();
        let tool_dir =
            install_test_tool(config.path().join("inc-fixture"), &[1, 2, -1], &["result"]);
        Self {
            project,
            config,
            tool_dir,
        }
    }

    fn root(&self) -> &Path {
        self.project.path()
    }

    fn ata(&self) -> Command {
        let mut command = Command::new(ata_testkit::ata_bin());
        command
            .current_dir(self.root())
            .env("ATA_TOOL_PATH", &self.tool_dir)
            .env("XDG_DATA_HOME", self.config.path());
        command
    }

    fn json(&self, args: &[&str], exit: i32) -> Value {
        let output = self.ata().arg("--json").args(args).output().unwrap();
        check_exit(&output, exit);
        read_json(if exit == 2 {
            &output.stderr
        } else {
            &output.stdout
        })
    }

    fn write_target(&self, source: &str) {
        let target = self.root().join("migrated/subject.py");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, source).unwrap();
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

#[test]
fn recorded_answer_port_fails_sealed_batch_and_reveals_permanently() {
    let fixture = Fixture::new();
    let authority = tempfile::tempdir().unwrap();
    let auth = authority.path().to_str().unwrap();

    fixture.json(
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
    fixture.json(&["--authority", auth, "discover"], 0);
    // Default `ata record` auto-seals fuzzed scenarios into kernel-private storage outside `.ata/`.
    let recorded = fixture.json(&["--authority", auth, "record", "inc"], 0);
    assert_eq!(recorded["recorded"][0]["unit"], "inc");

    // Unspent sealed data must never appear in `.ata/objects`.
    let objects_dir = fixture.root().join(".ata/objects");
    for entry in fs::read_dir(&objects_dir).unwrap() {
        let content = fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(
            !content.contains(REVEALED_BATCH_SCHEMA),
            "unspent sealed batch must not exist in .ata/objects before gating"
        );
    }

    // Write a lookup-table port that returns recorded answers for [1, 2, -1] only.
    fixture.write_target(
        "def inc(n):\n    if n == 1:\n        return 2\n    if n == 2:\n        return 3\n    if n == -1:\n        raise ValueError('negative input')\n    return -999999\n",
    );

    // Static compare passes (3/3) and never touches the unspent sealed pool.
    let cmp_before = fixture.json(&["--authority", auth, "compare", "inc"], 0);
    assert_eq!(cmp_before["comparison"]["counts"]["match"], 3);
    assert_eq!(
        cmp_before["comparison"]["points"].as_array().unwrap().len(),
        3
    );

    // Gate runs Phase 1 (passes) -> Phase 2 draws a sealed batch -> lookup-table port FAILS!
    let failed_gate = fixture.json(&["--authority", auth, "gate", "inc"], 1);
    assert_eq!(failed_gate["event"]["passed"], false);
    let revealed_digest = failed_gate["event"]["revealed_digest"]
        .as_str()
        .expect("failed Phase 2 gate must publish revealed_digest");
    let revealed_hex = revealed_digest.strip_prefix("sha256:").unwrap();
    let revealed_text = fs::read_to_string(objects_dir.join(revealed_hex)).unwrap();
    let revealed_json = parse_strict(&revealed_text).unwrap();
    assert_eq!(revealed_json["schema"], REVEALED_BATCH_SCHEMA);
    let revealed_count = revealed_json["entries"].as_array().unwrap().len();
    assert!(revealed_count > 0);

    // After reveal, those failing sealed scenarios are permanently visible in `ata compare`.
    let cmp_after = fixture.json(&["--authority", auth, "compare", "inc"], 1);
    assert_eq!(
        cmp_after["comparison"]["points"].as_array().unwrap().len(),
        3 + revealed_count
    );

    // Fix the port to actually compute `n + 1` (matching `INC_PROGRAM`).
    fixture.write_target(INC_PROGRAM);

    // Gate now passes (visible + previously revealed + next sealed batch).
    let passed_gate = fixture.json(&["--authority", auth, "gate", "inc"], 0);
    assert_eq!(passed_gate["event"]["passed"], true);
    assert!(passed_gate["event"]["revealed_digest"].is_string());

    // Passing gate's own `revealed_digest` must not invalidate `ata status` freshness.
    let status = fixture.json(&["--authority", auth, "status", "inc"], 0);
    assert_eq!(status["units"][0]["status"], "verified");
}

#[test]
fn ata_seal_refills_with_authority_flag() {
    let fixture = Fixture::new();
    let authority = tempfile::tempdir().unwrap();
    let auth = authority.path().to_str().unwrap();

    fixture.json(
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
    fixture.json(&["--authority", auth, "discover"], 0);
    fixture.json(&["--authority", auth, "record", "inc", "--no-seal"], 0);

    // Refill via `ata seal` with explicit count.
    let sealed = fixture.json(&["--authority", auth, "seal", "inc", "--count", "15"], 0);
    assert_eq!(sealed["unit"], "inc");
    assert_eq!(sealed["added"], 15, "full seal response: {sealed}");
    assert_eq!(sealed["remaining"], 15);

    fixture.write_target(INC_PROGRAM);
    let gate = fixture.json(&["--authority", auth, "gate", "inc"], 0);
    assert_eq!(gate["event"]["passed"], true);
    // A revealed scenario must not carry the seed: the unspent ones could be computed from it.
    let revealed = gate["event"]["revealed_digest"].as_str().unwrap();
    let object = fixture.root().join(".ata/objects").join(&revealed[7..]);
    let batch = parse_strict(&fs::read_to_string(object).unwrap()).unwrap();
    let entries = batch["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 10);
    for entry in entries {
        let provenance = &entry["scenario"]["provenance"][0];
        assert_eq!(provenance["producer"]["name"], "default");
        assert!(provenance["seed"].is_null(), "{provenance}");
    }

    // After the passing gate (which spent 10 of 15), `ata compare` sees 3 static + 10 revealed
    // = 13 points (never the 5 remaining unspent sealed scenarios).
    let cmp_after = fixture.json(&["--authority", auth, "compare", "inc"], 0);
    assert_eq!(
        cmp_after["comparison"]["points"].as_array().unwrap().len(),
        13
    );
}

/// Write the executable `tool` script printing `stdout` into `bin`.
#[cfg(unix)]
fn write_tool_script(bin: &Path, stdout: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let path = bin.join("tool");
    fs::write(&path, format!("#!/bin/sh\necho {stdout}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn ata_seal_refuses_when_a_source_prerequisite_drifts_from_the_baseline() {
    let fixture = Fixture::new();
    let authority = tempfile::tempdir().unwrap();
    let auth = authority.path().to_str().unwrap();

    // The source declares `tool` (no identity); the script lives on the driver's `env` PATH,
    // which is not a bound file, so changing it never changes the original revision.
    let bin = fixture.config.path().join("bin");
    fs::create_dir(&bin).unwrap();
    write_tool_script(&bin, "v1");
    let manifest_path = fixture.tool_dir.join("ata-tool.json");
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    let path = std::env::join_paths(
        std::iter::once(bin.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    manifest["sources"]["original"]["driver"]["env"]["PATH"] =
        ata_types::json::serde_json::json!(path.to_str().unwrap());
    manifest["sources"]["original"]["required_commands"] =
        ata_types::json::serde_json::json!({"tool": {"check": ["tool"]}});
    fs::write(&manifest_path, manifest.to_string()).unwrap();

    fixture.json(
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
    fixture.json(&["--authority", auth, "discover"], 0);
    fixture.json(&["--authority", auth, "record", "inc", "--no-seal"], 0);

    let seal_args = ["--authority", auth, "seal", "inc", "--count", "15"];
    write_tool_script(&bin, "v2");
    let refused = fixture.json(&seal_args, 2);
    let message = refused["message"].as_str().unwrap();
    assert!(
        message.contains("source prerequisite \"tool\""),
        "unexpected refusal: {refused}"
    );

    // The refusal sealed nothing; restoring the recorded stdout lets sealing proceed.
    write_tool_script(&bin, "v1");
    let sealed = fixture.json(&seal_args, 0);
    assert_eq!(sealed["added"], 15, "full seal response: {sealed}");
    assert_eq!(sealed["remaining"], 15);
}

#[test]
fn ata_fuzzer_default_cli_is_deterministic_and_needs_no_session() {
    let dir = tempfile::tempdir().unwrap();
    let scenario = ata_types::scenario::Scenario::from_body(ata_types::json::serde_json::json!({
        "steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [1]]]}}],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap();
    let input_line = format!(
        "{}\n",
        ata_types::json::canonical_json(&scenario.to_json()).unwrap()
    );

    let run = || {
        let mut child = Command::new(ata_testkit::ata_bin())
            .current_dir(dir.path())
            .args(["fuzzer", "default", "--count", "5", "--seed", "123"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input_line.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        check_exit(&out, 0);
        String::from_utf8(out.stdout).unwrap()
    };

    let out1 = run();
    let out2 = run();
    assert_eq!(out1, out2);
    let lines: Vec<&str> = out1.lines().collect();
    assert_eq!(lines.len(), 5);
    for line in lines {
        let parsed = parse_strict(line).unwrap();
        assert!(parsed["provenance"].is_array());
        assert_eq!(parsed["provenance"][0]["producer"]["name"], "default");
    }
}
