//! The migration loop run by hand through the `ata` CLI against an installed draft tool.
//!
//! - Setup: selector and workspace checks at `init` and reopen.
//! - Loop: a wrong target, its correction, `verified`, and stale evidence after another edit.
//! - Review: `decide` refused without a terminal; the user decision runs in a re-run of this binary.
//! - Inspection: the checkers that `ata` lists for a check policy.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use ata_runtime::{Runtime, RuntimeConfig};
use ata_testkit::{INC_PROGRAM, fake_project, install_test_tool};
use ata_types::{
    api::{DecideRequest, ProposalRequest, StatusRequest, UnitStatus},
    json::{
        canonical_json, parse_strict,
        serde_json::{self, Value},
    },
    state::{Event, LogEvent},
};
use tempfile::TempDir;

struct Fixture {
    project: TempDir,
    config: TempDir,
    tool_dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_tool(&[1, 2, -1], &["result"])
    }

    fn with_tool(inputs: &[i64], components: &[&str]) -> Self {
        let project = fake_project(INC_PROGRAM);
        let config = tempfile::tempdir().unwrap();
        let tool_dir = install_test_tool(config.path().join("inc-fixture"), inputs, components);
        Self {
            project,
            config,
            tool_dir,
        }
    }

    fn root(&self) -> &Path {
        self.project.path()
    }

    fn command(&self, path: impl AsRef<Path>) -> Command {
        let mut command = Command::new(path.as_ref());
        command
            .current_dir(self.root())
            .env("ATA_MANIFEST_PATH", &self.tool_dir)
            .env("ATA_AUTHORITY_DIR", self.config.path().join("authority"));
        command
    }

    fn ata(&self) -> Command {
        self.command(ata_testkit::ata_bin())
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

    fn init(&self) {
        let response = self.json(
            &[
                "start",
                "--manifest",
                "inc-fixture",
                "--workspace",
                "migrated",
            ],
            0,
        );
        assert_eq!(response["session"]["workspace"], "migrated");
        assert_eq!(response["units"][0]["unit"], "inc");
        assert_eq!(response["units"][0]["source"], "original");
        assert_eq!(response["recording"]["recorded"][0]["unit"], "inc");
    }

    /// The one file of the new program that the draft tool asks for, in an existing folder.
    fn target(&self) -> PathBuf {
        let workspace = self.root().join("migrated");
        fs::create_dir_all(&workspace).unwrap();
        workspace.join("subject.py")
    }

    /// `ata --final inc` and what it says about the unit.
    fn final_inc(&self, exit: i32) -> Value {
        self.json(&["--final", "inc"], exit)["units"][0].clone()
    }

    /// The kernel's status of the unit. `ata` alone runs nothing, so it cannot tell whether a
    /// program that has to be prepared changed since the last check.
    fn status(&self) -> UnitStatus {
        let config = RuntimeConfig {
            tool_roots: vec![self.tool_dir.clone()],
            allow_direct: true,
            authority_dir: Some(self.config.path().join("authority")),
            ..RuntimeConfig::default()
        };
        let mut runtime = ata_runtime::open(self.root().to_owned(), config).unwrap();
        let status = runtime.api().status(StatusRequest { unit: None }).unwrap();
        status.units[0].status
    }
}

fn check_exit(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn read_json(output: &[u8]) -> Value {
    let output = std::str::from_utf8(output).unwrap();
    let value = parse_strict(output).unwrap_or_else(|err| panic!("{err}: {output}"));
    assert_eq!(output, format!("{}\n", canonical_json(&value).unwrap()));
    value
}

#[test]
fn rejects_invalid_selectors_and_workspaces() {
    let fixture = Fixture::new();
    assert_eq!(fixture.json(&["--final"], 2)["code"], "no_session");
    for (tool, target, workspace, code, detail) in [
        (
            "../inc-fixture",
            None,
            "migrated",
            "invalid_request",
            "../inc-fixture",
        ),
        (
            "Bad_Name",
            None,
            "migrated",
            "invalid_request",
            "\"Bad_Name\"",
        ),
        (
            "not-installed",
            Some("../target"),
            "migrated",
            "invalid_request",
            "\"../target\"",
        ),
        (
            "inc-fixture",
            None,
            "migrated/../other",
            "invalid_request",
            "project-relative",
        ),
        ("inc-fixture", None, ".", "invalid_request", "outside .ata"),
        (
            "inc-fixture",
            None,
            ".ata/attestations",
            "invalid_request",
            "outside .ata",
        ),
        (
            "inc-fixture",
            None,
            "src/subject.py",
            "invalid_request",
            "not a directory",
        ),
        (
            "not-installed",
            None,
            "migrated",
            "side_failure",
            "is not installed",
        ),
        (
            "inc-fixture",
            Some("go"),
            "migrated",
            "side_failure",
            "target \"go\" is not declared; declared targets: target",
        ),
    ] {
        let mut args = vec!["start", "--manifest", tool, "--workspace", workspace];
        if let Some(target) = target {
            args.extend(["--target", target]);
        }
        let error = fixture.json(&args, 2);
        assert_eq!(error["code"], code, "{error}");
        assert!(
            error["message"].as_str().unwrap().contains(detail),
            "{error}"
        );
    }
    assert!(!fixture.root().join(".ata/session.json").exists());

    fixture.init();
    let path = fixture.root().join(".ata/session.json");
    let mut session = parse_strict(&fs::read_to_string(&path).unwrap()).unwrap();
    session["target"] = Value::from("../target");
    fs::write(path, canonical_json(&session).unwrap()).unwrap();
    assert_eq!(fixture.json(&[], 2)["code"], "invalid_state_file");
}

#[cfg(unix)]
#[test]
fn resolves_symlinks_at_init_and_reopen() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let root = fixture.root();
    let outside = tempfile::tempdir().unwrap();
    let init = |path, code| {
        fixture.json(
            &["start", "--manifest", "inc-fixture", "--workspace", path],
            code,
        )
    };
    assert_eq!(init(".ata/work", 2)["code"], "invalid_request");
    symlink(outside.path(), root.join("outside")).unwrap();
    symlink(outside.path().join("missing"), root.join("dangling")).unwrap();
    symlink(root.join(".ata"), root.join("state")).unwrap();
    for workspace in ["outside/nested", "dangling/nested", "state/nested"] {
        assert_eq!(init(workspace, 2)["code"], "invalid_request");
    }
    fs::create_dir(root.join("inside")).unwrap();
    symlink(root.join("inside"), root.join("migrated")).unwrap();
    init("migrated/new/work", 0);
    // A program written in the real folder is the one that the check runs.
    fs::create_dir_all(root.join("inside/new/work")).unwrap();
    fs::write(root.join("inside/new/work/subject.py"), INC_PROGRAM).unwrap();
    fixture.final_inc(0);

    // A saved session may become invalid without changing session.json itself.
    fs::remove_file(root.join("migrated")).unwrap();
    symlink(outside.path(), root.join("migrated")).unwrap();
    assert_eq!(
        fixture.json(&["--final", "inc"], 2)["code"],
        "invalid_state_file"
    );
    assert!(!outside.path().join("new").exists());
}

#[test]
fn refuse_noninteractive_decision_and_accept_through_runtime() {
    // This same harness is invoked with child-only process settings so the kernel API can
    // be exercised directly without mutating the parent test process's global environment.
    const DECIDE: &str = "ATA_CLI_TEST_DECIDE_PROPOSAL";
    if let Ok(proposal) = env::var(DECIDE) {
        let mut runtime =
            ata_runtime::open(PathBuf::from("."), ata_runtime::RuntimeConfig::from_env()).unwrap();
        let api = runtime.api();
        let reviewed = api
            .proposal(ProposalRequest {
                proposal: proposal.clone(),
            })
            .unwrap();
        api.decide(DecideRequest {
            proposal,
            proposal_digest: reviewed.proposal_digest,
            approve: true,
        })
        .unwrap();
        return;
    }

    let fixture = Fixture::new();
    fixture.init();
    fs::write(
        fixture.target(),
        INC_PROGRAM.replace("return n + 1", "return 8 if n == 1 else n + 1"),
    )
    .unwrap();
    let diff = fixture.json(&["diff", "inc"], 1);
    assert_eq!(diff["different"], 1, "{diff}");
    let listed = fixture.json(&["inputs", "inc"], 0);
    let failing = listed["units"][0]["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|input| input.to_string().contains(r#"["args",[1]]"#))
        .unwrap_or_else(|| panic!("no input 1: {listed}"));
    let contract = ata_types::json::serde_json::json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "inc",
        "revision": 1,
        "compare": {"key_order": true, "messages": false},
        "rules": {"new-value": {
            "category": "must-change",
            "selector": {"scenario": failing["scenario_id"], "path": "after-call:$.result.ok"},
            "expected": {"result": {"ok": 8}}
        }}
    });
    let contract_file = fixture.root().join("contract.json");
    fs::write(&contract_file, contract.to_string()).unwrap();
    let proposal = fixture.json(
        &[
            "propose",
            "inc",
            "--contract",
            contract_file.to_str().unwrap(),
            "--reason",
            "Intentional new value",
        ],
        0,
    );
    let id = proposal["proposal"]["id"].as_str().unwrap();
    let refused = fixture.json(&["decide", id, "--approve"], 2);
    assert_eq!(refused["code"], "invalid_request");
    assert!(refused["message"].as_str().unwrap().contains("terminals"));
    // A proposal alone changes nothing: the check still fails on the mismatch.
    assert_eq!(fixture.final_inc(1)["event"]["counts"]["mismatch"], 1);

    let output = fixture
        .command(env::current_exe().unwrap())
        .args([
            "--exact",
            "refuse_noninteractive_decision_and_accept_through_runtime",
        ])
        .env(DECIDE, id)
        .output()
        .unwrap();
    check_exit(&output, 0);
    let gate = fixture.final_inc(0);
    assert_eq!(gate["event"]["passed"], true);
    assert_eq!(gate["event"]["counts"]["meets-new-expectation"], 1);
    assert_eq!(fixture.status(), UnitStatus::Verified);
}

#[test]
fn correcting_a_wrong_target_verifies_the_unit_until_the_next_edit() {
    let fixture = Fixture::with_tool(&[1, 10], &["result", "args_after", "stdout"]);
    fixture.init();
    let target = fixture.target();
    let wrong_program = format!(
        "{INC_PROGRAM}\n_original = inc\ndef inc(n):\n    return None if n == 1 else _original(n)\n"
    );

    fs::write(&target, &wrong_program).unwrap();
    let compare = fixture.json(&["diff", "inc"], 1);
    assert_eq!(
        (&compare["same"], &compare["different"]),
        (&Value::from(1), &Value::from(1)),
        "{compare}"
    );
    let diff = &compare["groups"][0]["example"]["difference"];
    assert_eq!(diff["path"], "after-call:$.result.ok");
    assert_eq!(diff["expected"]["text"], "2");
    assert_eq!(diff["actual"]["text"], "null");
    let failed = fixture.final_inc(1)["event"].clone();
    assert_eq!(failed["passed"], false);
    assert_eq!(fixture.status(), UnitStatus::Recorded);

    // Without unit arguments the final check runs every supported discovered unit.
    fs::write(&target, INC_PROGRAM).unwrap();
    let gates = fixture.json(&["--final"], 0);
    assert_eq!(gates["units"].as_array().unwrap().len(), 1);
    let passed = gates["units"][0]["event"].clone();
    assert_eq!(passed["passed"], true);
    // 2 visible baseline points + 30 sealed inputs made during the passing check.
    assert_eq!(passed["counts"]["match"], 32);
    assert!(passed["revealed_digest"].is_string());
    assert_eq!(passed["baseline_digest"], failed["baseline_digest"]);
    assert_eq!(fixture.status(), UnitStatus::Verified);

    let log = fs::read_to_string(fixture.root().join(".ata/log.jsonl")).unwrap();
    let logged: Vec<_> = log
        .lines()
        .filter_map(|line| match line.parse::<LogEvent>().unwrap().event {
            Event::Gate(gate) => Some(serde_json::to_value(gate).unwrap()),
            _ => None,
        })
        .collect();
    // The report for an agent words the reasons differently from the logged event.
    let without_reasons = |mut event: Value| {
        event.as_object_mut().unwrap().remove("reasons");
        event
    };
    let logged: Vec<_> = logged.into_iter().map(without_reasons).collect();
    assert_eq!(logged, [failed, passed].map(without_reasons));

    // Editing the target afterwards makes the passing evidence stale.
    fs::write(&target, &wrong_program).unwrap();
    assert_eq!(fixture.status(), UnitStatus::Recorded);
}

#[test]
fn ata_lists_empty_and_declared_checkers() {
    let fixture = Fixture::new();
    fixture.init();

    let checkers = || fixture.json(&[], 0)["checkers"].clone();
    let shown = || {
        let output = fixture.ata().output().unwrap();
        check_exit(&output, 0);
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(checkers(), ata_types::json::serde_json::json!([]));
    assert!(!shown().contains("Checkers"), "{}", shown());

    // Add a checker to the installed tool manifest and verify both outputs.
    fs::write(
        fixture.tool_dir.join("checker.py"),
        "import json, sys\nsys.stdin.read()\nprint(json.dumps({'ok': {'claim': 'ok', 'status': 'pass'}}))\n",
    )
    .unwrap();
    let manifest_path = fixture.tool_dir.join("ata-manifest.json");
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["targets"]["target"]["files"]["checker"] =
        ata_types::json::serde_json::json!("checker.py");
    manifest["targets"]["target"]["checkers"] = ata_types::json::serde_json::json!({
        "lint": {
            "version": "1.2.3",
            "command": ["python3", "checker.py"],
            "files": ["checker"]
        }
    });
    fs::write(&manifest_path, canonical_json(&manifest).unwrap()).unwrap();

    // Because init snapshots the tool by default, editing the source manifest changes nothing
    // until the user explicitly replaces the snapshot on the local channel.
    assert_eq!(checkers(), ata_types::json::serde_json::json!([]));

    let config = RuntimeConfig {
        tool_roots: vec![fixture.tool_dir.clone()],
        allow_direct: true,
        authority_dir: Some(fixture.config.path().join("authority")),
        ..RuntimeConfig::default()
    };
    let replaced = Runtime::replace_snapshot(fixture.root().to_owned(), config).unwrap();
    assert!(replaced.replaces.unwrap().starts_with("sha256:"));
    assert!(replaced.snapshot_digest.starts_with("sha256:"));

    let listed = checkers();
    let checkers = listed.as_array().unwrap();
    assert_eq!(checkers.len(), 1);
    assert_eq!(checkers[0]["name"], "lint");
    assert_eq!(checkers[0]["version"], "1.2.3");
    let digest = checkers[0]["digest"].as_str().unwrap();
    assert!(digest.starts_with("sha256:"));

    let line = format!("  lint  version 1.2.3  {digest}\n");
    assert!(shown().contains(&line), "{}", shown());
}
