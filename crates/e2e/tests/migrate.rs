//! End-to-end migration loops against an installed draft tool and the fake launcher.
//!
//! - CLI and embedded runtime: selector and workspace checks, interactive decisions through a
//!   re-run of this binary, retries, checkers, and baseline/proposal/context output.
//! - Orchestrator: the migration loop with a fake launcher subprocess, also via a binary re-run.

use std::{
    env, fs,
    num::NonZeroU32,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use ata_runtime::{CommandAgent, launcher::McpLaunch, migrate::Orchestrator};
use ata_testkit::{INC_PROGRAM, fake_launcher_bin, fake_project, install_test_tool};
use ata_types::{
    api::{DecideRequest, ProposalRequest, StatusRequest, UnitStatus},
    compare::Status,
    json::{canonical_json, parse_strict, serde_json::Value},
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

    fn command(&self, path: impl AsRef<Path>) -> Command {
        let mut command = Command::new(path.as_ref());
        command
            .current_dir(self.root())
            .env("ATA_TOOL_PATH", &self.tool_dir)
            .env("XDG_DATA_HOME", self.config.path());
        command
    }

    fn ata(&self) -> Command {
        ata_testkit::mcp_bin(); // `ata migrate` finds `ata-mcp` beside `ata`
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
            &["init", "--tool", "inc-fixture", "--workspace", "migrated"],
            0,
        );
        assert_eq!(response["session"]["workspace"], "migrated");
    }

    fn files(&self) -> PathBuf {
        let discovered = self.json(&["discover"], 0);
        assert_eq!(discovered["units"][0]["id"], "inc");
        assert_eq!(discovered["units"][0]["source"], "original");
        let recorded = self.json(&["record"], 0);
        assert_eq!(recorded["recorded"][0]["unit"], "inc");
        let response = self.json(&["show", "files", "inc"], 0);
        self.root()
            .join("migrated")
            .join(response["files"][0].as_str().unwrap())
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
    assert_eq!(fixture.json(&["status"], 2)["code"], "no_session");
    for (tool, target, workspace, code, detail) in [
        (
            "../inc-fixture",
            None,
            "migrated",
            "invalid_request",
            "\"../inc-fixture\"",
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
        let mut args = vec!["init", "--tool", tool, "--workspace", workspace];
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
    assert_eq!(fixture.json(&["status"], 2)["code"], "invalid_state_file");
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
            &["init", "--tool", "inc-fixture", "--workspace", path],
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
    fixture.json(&["discover"], 0);
    let files = fixture.json(&["show", "files", "inc"], 0);
    let file = files["files"][0].as_str().unwrap();
    assert!(root.join("inside/new/work").join(file).is_file());

    // A saved session may become invalid without changing session.json itself.
    fs::remove_file(root.join("migrated")).unwrap();
    symlink(outside.path(), root.join("migrated")).unwrap();
    assert_eq!(
        fixture.json(&["show", "files", "inc"], 2)["code"],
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
    let target = fixture.files();
    fs::write(
        target,
        INC_PROGRAM.replace("return n + 1", "return 8 if n == 1 else n + 1"),
    )
    .unwrap();
    let compare = fixture.json(&["compare", "inc"], 1);
    let point = &compare["comparison"]["points"][0];
    assert_eq!(point["outcomes"][0]["status"], "mismatch");
    let contract = ata_types::json::serde_json::json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "inc",
        "revision": 1,
        "compare": {"key_order": true, "messages": false},
        "rules": {"new-value": {
            "category": "must-change",
            "selector": {"scenario": point["scenario_id"], "path": "after-call:$.result.ok"},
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
    // A proposal alone changes nothing: the gate still fails on the mismatch.
    assert_eq!(
        fixture.json(&["gate", "inc"], 1)["event"]["counts"]["mismatch"],
        1
    );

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
    let gate = fixture.json(&["gate", "inc"], 0);
    assert_eq!(gate["event"]["passed"], true);
    assert_eq!(gate["event"]["counts"]["meets-new-expectation"], 1);
    assert_eq!(
        fixture.json(&["status"], 0)["units"][0]["status"],
        "verified"
    );
}

#[test]
fn migrate_retries_and_reports_the_gate() {
    let fixture = Fixture::new();
    fixture.init();
    let agent = fake_launcher_bin();
    let wrong = fixture
        .ata()
        .args([
            "migrate",
            "inc",
            "--attempts",
            "2",
            "--deadline-seconds",
            "5",
            "--json",
            "--",
        ])
        .arg(&agent)
        .arg("--wrong")
        .output()
        .unwrap();
    check_exit(&wrong, 1);
    let wrong = read_json(&wrong.stdout);
    assert_eq!(wrong["units"][0]["attempts"].as_array().unwrap().len(), 2);
    for attempt in wrong["units"][0]["attempts"].as_array().unwrap() {
        assert_eq!(attempt["outcome"], "finished");
        assert_eq!(attempt["agent"]["cli"], "ata-fake-launcher");
        assert!(attempt["transcript"].as_str().unwrap().ends_with(".jsonl"));
    }
    assert_eq!(wrong["units"][0]["gate"]["passed"], false);

    let right = fixture
        .ata()
        .args(["migrate", "--json", "--"])
        .arg(&agent)
        .output()
        .unwrap();
    check_exit(&right, 0);
    let right = read_json(&right.stdout);
    assert!(
        right["units"][0]["gate"]["counts"]["match"]
            .as_u64()
            .unwrap_or(0)
            >= 3
    );
    assert_eq!(
        fixture.json(&["status"], 0)["units"][0]["status"],
        "verified"
    );
}

#[test]
fn checkers_command_lists_empty_and_declared_checkers() {
    let fixture = Fixture::new();
    fixture.init();

    // Without declared checkers: human output prints `(no checkers)` and JSON returns empty array.
    let empty_human = fixture.ata().args(["show", "checkers"]).output().unwrap();
    check_exit(&empty_human, 0);
    assert_eq!(
        String::from_utf8_lossy(&empty_human.stdout),
        "(no checkers)\n"
    );
    let empty_json = fixture.json(&["show", "checkers"], 0);
    assert_eq!(
        empty_json,
        ata_types::json::serde_json::json!({"checkers": []})
    );

    // Add a checker to the installed tool manifest and verify both outputs.
    fs::write(
        fixture.tool_dir.join("checker.py"),
        "import json, sys\nsys.stdin.read()\nprint(json.dumps({'ok': {'claim': 'ok', 'status': 'pass'}}))\n",
    )
    .unwrap();
    let manifest_path = fixture.tool_dir.join("ata-tool.json");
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
    let still_empty = fixture.json(&["show", "checkers"], 0);
    assert_eq!(still_empty["checkers"].as_array().unwrap().len(), 0);

    let replaced = fixture.json(&["snapshot"], 0);
    assert!(
        replaced["replaces"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    assert!(
        replaced["snapshot_digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );

    let json = fixture.json(&["show", "checkers"], 0);
    let checkers = json["checkers"].as_array().unwrap();
    assert_eq!(checkers.len(), 1);
    assert_eq!(checkers[0]["name"], "lint");
    assert_eq!(checkers[0]["version"], "1.2.3");
    let digest = checkers[0]["digest"].as_str().unwrap();
    assert!(digest.starts_with("sha256:"));

    let human = fixture.ata().args(["show", "checkers"]).output().unwrap();
    check_exit(&human, 0);
    assert_eq!(
        String::from_utf8_lossy(&human.stdout),
        format!("lint  v1.2.3  {digest}\n")
    );
}

#[test]
fn baseline_proposal_and_context_commands_emit_json_and_human_output() {
    let fixture = Fixture::new();
    fixture.init();
    let _target = fixture.files();

    // 1. `ata show baseline <unit>` in JSON and plain-text modes.
    let baseline_json = fixture.json(&["show", "baseline", "inc"], 0);
    let baseline_digest = baseline_json["baseline_digest"].as_str().unwrap();
    assert!(baseline_digest.starts_with("sha256:"));
    let baseline_doc = parse_strict(baseline_json["text"].as_str().unwrap()).unwrap();
    assert_eq!(baseline_doc["schema"], "urn:ata-protocol:schema:baseline:1");
    assert_eq!(baseline_doc["unit"], "inc");
    assert_eq!(baseline_doc["source"], "original");
    assert_eq!(baseline_doc["scenarios"].as_array().unwrap().len(), 3);
    assert_eq!(baseline_doc["observations"].as_array().unwrap().len(), 3);

    let baseline_human = fixture
        .ata()
        .args(["show", "baseline", "inc"])
        .output()
        .unwrap();
    check_exit(&baseline_human, 0);
    let baseline_text = String::from_utf8_lossy(&baseline_human.stdout);
    assert!(
        baseline_text.contains("Baseline for \"inc\" (original)"),
        "{baseline_text}"
    );
    assert!(baseline_text.contains(baseline_digest), "{baseline_text}");
    assert!(baseline_text.contains("revision:"), "{baseline_text}");
    assert!(
        baseline_text.contains("scenarios: 3 (3 observations)"),
        "{baseline_text}"
    );

    // 2. `ata show proposal <id>` in JSON and plain-text modes.
    let contract = ata_types::json::serde_json::json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "inc",
        "revision": 1,
        "compare": {"key_order": true, "messages": false},
        "rules": {}
    });
    let contract_file = fixture.root().join("contract.json");
    fs::write(&contract_file, contract.to_string()).unwrap();
    let proposed = fixture.json(
        &[
            "propose",
            "inc",
            "--contract",
            contract_file.to_str().unwrap(),
            "--reason",
            "Relax error messages",
        ],
        0,
    );
    let proposal_id = proposed["proposal"]["id"].as_str().unwrap();

    let proposal_json = fixture.json(&["show", "proposal", proposal_id], 0);
    assert_eq!(proposal_json["proposal"]["id"], proposal_id);
    assert_eq!(proposal_json["proposal"]["unit"], "inc");
    assert_eq!(proposal_json["proposal"]["action"], "set-contract");
    assert_eq!(proposal_json["proposal"]["reason"], "Relax error messages");
    let proposal_digest = proposal_json["proposal_digest"].as_str().unwrap();
    assert!(proposal_digest.starts_with("sha256:"));
    assert!(proposal_json["review"].is_array());

    let proposal_human = fixture
        .ata()
        .args(["show", "proposal", proposal_id])
        .output()
        .unwrap();
    check_exit(&proposal_human, 0);
    let proposal_text = String::from_utf8_lossy(&proposal_human.stdout);
    assert!(
        proposal_text.contains(&format!("Proposal {proposal_id}: set-contract for \"inc\"")),
        "{proposal_text}"
    );
    assert!(proposal_text.contains(proposal_digest), "{proposal_text}");
    assert!(
        proposal_text.contains("reason: \"Relax error messages\""),
        "{proposal_text}"
    );

    // 3. `ata show context <unit>` in JSON and plain-text modes.
    let context_json = fixture.json(&["show", "context", "inc"], 0);
    assert_eq!(
        context_json["schema"],
        "urn:ata-protocol:schema:agent-context:0"
    );
    assert_eq!(context_json["unit"], "inc");
    assert_eq!(context_json["source"], "original");
    assert_eq!(context_json["tool"], "inc-fixture");
    assert_eq!(context_json["target"], "target");
    assert_eq!(context_json["phase"], "review");
    assert_eq!(context_json["status"], "recorded");
    assert!(context_json["items"].is_array());
    assert!(context_json["text"].is_array());

    let context_human = fixture
        .ata()
        .args(["show", "context", "inc"])
        .output()
        .unwrap();
    check_exit(&context_human, 0);
    let context_text = String::from_utf8_lossy(&context_human.stdout);
    assert!(
        context_text.contains("Context for \"inc\" (original -> target, tool \"inc-fixture\")"),
        "{context_text}"
    );
    assert!(context_text.contains("phase: review"), "{context_text}");
    assert!(context_text.contains("status: recorded"), "{context_text}");
    assert!(context_text.contains("items:"), "{context_text}");
}

const CHILD_AGENT: &str = "ATA_ORCHESTRATOR_E2E_AGENT";

#[test]
fn gates_failed_and_corrected_fake_targets() {
    // Only the isolated subprocess reads environment overrides. Other tests and the
    // user's tool installation and signing keys are untouched.
    if let Some(agent) = env::var_os(CHILD_AGENT) {
        exercise_runtime(agent.into());
        return;
    }
    let project = fake_project(INC_PROGRAM);
    let local = tempfile::tempdir().unwrap();
    let tool = install_test_tool(
        local.path().join("inc-fixture"),
        &[1, 10],
        &["result", "args_after", "stdout"],
    );
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "gates_failed_and_corrected_fake_targets",
            "--nocapture",
        ])
        .current_dir(project.path())
        .env("ATA_TOOL_PATH", tool)
        .env("XDG_DATA_HOME", local.path().join("data"))
        .env(CHILD_AGENT, fake_launcher_bin())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn exercise_runtime(agent: PathBuf) {
    let root = env::current_dir().unwrap();
    let runtime = ata_runtime::Runtime::init(
        root.clone(),
        ata_runtime::InitOptions {
            tool: ata_runtime::ToolSource::Installed("inc-fixture".into()),
            source: None,
            target: None,
            workspace: "migrated".into(),
            snapshot: true,
        },
        ata_runtime::RuntimeConfig::from_env(),
    )
    .unwrap();
    let workspace = runtime.session().workspace.clone();
    let mcp = || McpLaunch {
        command: vec![root.join("ata-mcp").to_str().unwrap().into()],
        env: Default::default(),
    };
    let mut wrong = Orchestrator::new(
        runtime.into_api(),
        Box::new(CommandAgent::new(
            root.clone(),
            vec![agent.clone().into(), "--wrong".into()],
            NonZeroU32::new(3).unwrap(),
            mcp(),
        )),
        workspace.clone(),
    );
    let failed = wrong.migrate_unit("inc".into(), 1).unwrap();
    assert!(!failed.gate.passed);
    let [wrong_case, correct_case] = failed.comparison.points.as_slice() else {
        panic!("expected both baseline points")
    };
    assert_eq!(wrong_case.verdict(), Status::Mismatch);
    assert_eq!(correct_case.verdict(), Status::Match);
    let diff = &wrong_case.outcomes[0].differences[0];
    assert_eq!(diff.path, "after-call:$.result.ok");
    assert_eq!(diff.expected.as_deref(), Some("2"));
    assert_eq!(diff.actual.as_deref(), Some("null"));
    drop(wrong);

    let mut runtime =
        ata_runtime::open(root.clone(), ata_runtime::RuntimeConfig::from_env()).unwrap();
    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Recorded);
    let mut correct = Orchestrator::new(
        runtime.into_api(),
        Box::new(CommandAgent::new(
            root.clone(),
            vec![agent.into()],
            NonZeroU32::new(3).unwrap(),
            mcp(),
        )),
        workspace,
    );
    let reports = correct.migrate_all(2).unwrap();
    let [passed] = reports.as_slice() else {
        panic!("expected the inc target")
    };
    assert!(passed.gate.passed, "{:?}", passed.gate.reasons);
    // 2 visible baseline points + 10 auto-sealed scenarios drawn during the passing gate.
    assert_eq!(passed.gate.counts["match"], 12);
    assert!(passed.gate.revealed_digest.is_some());
    assert_eq!(passed.gate.baseline_digest, failed.gate.baseline_digest);
    drop(correct);

    let log = fs::read_to_string(root.join(".ata/log.jsonl")).unwrap();
    let mut gates = log
        .lines()
        .map(|line| line.parse::<LogEvent>().unwrap())
        .filter_map(|line| match line.event {
            Event::Gate(gate) => Some(gate),
            _ => None,
        });
    assert_eq!(gates.next(), Some(failed.gate));
    assert_eq!(gates.next().as_ref(), Some(&passed.gate));

    let status = ata_runtime::open(root, ata_runtime::RuntimeConfig::from_env())
        .unwrap()
        .api()
        .status(StatusRequest { unit: None })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Verified);
}
