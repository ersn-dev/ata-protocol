//! Parity across the entry points that drive the same verification.
//!
//! - Entry points: `ata`, `ata-mcp`, and `ata migrate` run `record -> gate` on the same fixture
//!   and must produce identical verification outcomes.
//! - Runtime: `AgentRuntime` (MCP) and `GuardedKernel` (`ata migrate`) parity and human handoff.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Output, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

use ata_runtime::{InitOptions, RuntimeConfig, ToolSource};
use ata_testkit::{fake_project, install_test_tool, mcp_bin};
use ata_types::{
    api::{
        AgentKernelApi, DecideRequest, ErrorCode, ProposePolicyRequest, RecordRequest,
        StatusRequest, UnitRequest,
    },
    confidence::{ConfidenceRequest, IndependenceVerdict},
    json::{
        canonical_json, parse_strict,
        serde_json::{Value, json},
    },
};
use tempfile::TempDir;

/// Non-trivial original Python source large enough for `copy_scan` to fingerprint and pass.
const ORIGINAL_PROGRAM: &str = "\
\"\"\"Legacy increment module used as the original source for entry-point parity tests.\"\"\"

_LEGACY_OFFSET = 1


def _validate_legacy_argument(raw_argument):
    if raw_argument < 0:
        raise ValueError('negative input')
    return raw_argument


def inc(n):
    checked = _validate_legacy_argument(n)
    accumulated = checked + _LEGACY_OFFSET
    return accumulated
";

/// Independent reimplementation with the same behavior and distinct source tokens so
/// `copy_scan` runs and reports `pass` (rather than `fail` or `not-applicable`).
const TARGET_PROGRAM: &str = "\
# Clean target implementation written independently for migrated workspace verification.

STEP_DELTA = int(True)


def compute_successor(candidate_value):
    boundary = 0
    if boundary > candidate_value:
        raise ValueError('negative input')
    shifted = STEP_DELTA + candidate_value
    return shifted


def inc(value):
    return compute_successor(value)
";

/// Minimal cross-platform Python launcher for `ata migrate` that writes `TARGET_PROGRAM`
/// into the requested workspace and emits a valid `urn:ata-protocol:schema:agent-invoke-result:0`.
const PARITY_LAUNCHER_PY: &str = r#"
import json, os, sys
from pathlib import Path

req = json.loads(sys.stdin.read())
assert req["schema"] == "urn:ata-protocol:schema:agent-invoke:0"
assert req["unit"] == "inc"
ws = Path(req["workspace"])
ws.mkdir(parents=True, exist_ok=True)
(ws / "subject.py").write_text(os.environ["ATA_PARITY_TARGET_CODE"], encoding="utf-8")
transcript = f"parity-launcher-{os.getpid()}.jsonl"
Path(transcript).write_text('{"unit":"inc"}\n', encoding="utf-8")
print(json.dumps({
    "schema": "urn:ata-protocol:schema:agent-invoke-result:0",
    "outcome": "finished",
    "agent": {"cli": "parity-launcher", "cli_version": "1.0", "model": "test"},
    "transcript": transcript,
}))
"#;

struct ParityFixture {
    project: TempDir,
    config: TempDir,
    tool_dir: PathBuf,
}

impl ParityFixture {
    fn new() -> Self {
        let project = fake_project(ORIGINAL_PROGRAM);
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
            .env("XDG_DATA_HOME", self.config.path())
            .env("ATA_MCP", mcp_bin());
        command
    }

    fn ata_json(&self, args: &[&str], expected_exit: i32) -> Value {
        let output = self.ata().arg("--json").args(args).output().unwrap();
        assert_exit(&output, expected_exit);
        parse_strict(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
    }

    fn init(&self) {
        let init = self.ata_json(
            &["init", "--tool", "inc-fixture", "--workspace", "migrated"],
            0,
        );
        assert_eq!(init["session"]["workspace"], "migrated");
    }

    fn write_target(&self) {
        let migrated = self.root().join("migrated");
        fs::create_dir_all(&migrated).unwrap();
        fs::write(migrated.join("subject.py"), TARGET_PROGRAM).unwrap();
    }
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    replies: Receiver<String>,
    next_id: u32,
}

impl McpClient {
    fn spawn(fixture: &ParityFixture) -> Self {
        let mut command = Command::new(mcp_bin());
        command
            .arg("--project")
            .arg(fixture.root())
            .current_dir(fixture.root())
            .env("ATA_TOOL_PATH", &fixture.tool_dir)
            .env("XDG_DATA_HOME", fixture.config.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, replies) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if send.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            replies,
            next_id: 1,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.stdin, "{payload}").unwrap();
        let line = self.replies.recv_timeout(Duration::from_secs(60)).unwrap();
        let response: Value = parse_strict(&line).unwrap();
        assert_eq!(response["id"], id, "{response}");
        response
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        let result = &response["result"];
        assert_eq!(result["isError"], false, "{name} failed: {response}");
        let text = result["content"][0]["text"].as_str().unwrap();
        parse_strict(text).unwrap()
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn assert_exit(output: &Output, expected: i32) {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[derive(Debug, PartialEq, Eq)]
struct ParityOutcome {
    gate_passed: bool,
    outputs_matched: u64,
    outputs_total: u64,
    outputs_not_run: u64,
    ran_independently: String,
    independence_evidence: Vec<String>,
    level: String,
    sealed_status: String,
    sealed_batch_size: u64,
    copy_scan_status: String,
}

fn extract_outcome(confidence_json: &Value, label: &str) -> ParityOutcome {
    let unit = &confidence_json["units"][0];
    assert_eq!(unit["unit"], "inc", "{label}: {confidence_json}");
    let sealed = &unit["components"]["sealed"];
    let remaining = sealed["remaining"].as_u64().expect("sealed.remaining");
    assert!(
        remaining > 0,
        "{label}: expected remaining sealed scenarios > 0, got {confidence_json}"
    );
    ParityOutcome {
        gate_passed: unit["gate_passed"].as_bool().expect("gate_passed"),
        outputs_matched: unit["outputs_matched"].as_u64().expect("outputs_matched"),
        outputs_total: unit["outputs_total"].as_u64().expect("outputs_total"),
        outputs_not_run: unit["outputs_not_run"].as_u64().unwrap_or(0),
        ran_independently: unit["ran_independently"]
            .as_str()
            .expect("ran_independently")
            .to_owned(),
        independence_evidence: unit["independence_evidence"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|v| v.as_str().unwrap().to_owned())
                    .collect()
            })
            .unwrap_or_default(),
        level: unit["level"].as_str().expect("level").to_owned(),
        sealed_status: sealed["status"].as_str().expect("sealed.status").to_owned(),
        sealed_batch_size: sealed["batch_size"].as_u64().expect("sealed.batch_size"),
        copy_scan_status: unit["components"]["copy_scan"]["status"]
            .as_str()
            .expect("copy_scan.status")
            .to_owned(),
    }
}

#[test]
fn cli_mcp_and_orchestrator_record_and_gate_parity() {
    // 1. CLI entry point (`ata record` -> `ata gate`)
    let cli_fixture = ParityFixture::new();
    cli_fixture.init();
    let cli_record = cli_fixture.ata_json(&["record"], 0);
    assert_eq!(cli_record["recorded"][0]["unit"], "inc");
    cli_fixture.write_target();
    let cli_gate = cli_fixture.ata_json(&["gate", "inc"], 0);
    assert_eq!(cli_gate["event"]["passed"], true);
    let cli_confidence = cli_fixture.ata_json(&["confidence", "inc"], 0);
    let cli_outcome = extract_outcome(&cli_confidence, "CLI");

    // 2. MCP entry point (`ata-mcp` over stdio: `ata_record` [auto-discover + auto-seal] -> `ata_gate`)
    let mcp_fixture = ParityFixture::new();
    mcp_fixture.init();
    let mut mcp = McpClient::spawn(&mcp_fixture);
    let init_reply = mcp.request(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "parity-test", "version": "1"},
        }),
    );
    assert_eq!(init_reply["result"]["protocolVersion"], "2025-06-18");
    let mcp_record = mcp.call_tool("ata_record", json!({}));
    assert_eq!(mcp_record["recorded"][0]["unit"], "inc");
    mcp_fixture.write_target();
    let mcp_gate = mcp.call_tool("ata_gate", json!({"unit": "inc"}));
    assert_eq!(mcp_gate["passed"], true);
    let mcp_confidence = mcp.call_tool("ata_confidence", json!({"unit": "inc"}));
    let mcp_outcome = extract_outcome(&mcp_confidence, "MCP");

    // 3. Orchestrator entry point (`ata migrate` -> auto-record + auto-seal + temp-dir gate)
    let orch_fixture = ParityFixture::new();
    orch_fixture.init();
    let launcher = orch_fixture.config.path().join("parity_launcher.py");
    fs::write(&launcher, PARITY_LAUNCHER_PY).unwrap();
    let python = if cfg!(windows) { "python" } else { "python3" };
    let migrate_output = orch_fixture
        .ata()
        .env("ATA_PARITY_TARGET_CODE", TARGET_PROGRAM)
        .args([
            "migrate",
            "inc",
            "--attempts",
            "1",
            "--deadline-seconds",
            "30",
            "--json",
            "--",
            python,
        ])
        .arg(&launcher)
        .output()
        .unwrap();
    assert_exit(&migrate_output, 0);
    let migrate_json = parse_strict(std::str::from_utf8(&migrate_output.stdout).unwrap()).unwrap();
    assert_eq!(migrate_json["units"][0]["gate"]["passed"], true);
    let orch_confidence = orch_fixture.ata_json(&["confidence", "inc"], 0);
    let orch_outcome = extract_outcome(&orch_confidence, "Orchestrator");

    // Verify absolute verification guarantees on the baseline CLI outcome:
    assert!(cli_outcome.gate_passed);
    assert_eq!(cli_outcome.outputs_not_run, 0);
    assert_eq!(cli_outcome.outputs_matched, cli_outcome.outputs_total);
    assert!(
        cli_outcome.outputs_total > 3,
        "expected visible (3) + sealed scenarios, got {cli_outcome:?}"
    );
    assert_eq!(cli_outcome.ran_independently, "yes");
    assert!(cli_outcome.independence_evidence.is_empty());
    assert_eq!(cli_outcome.sealed_status, "pass");
    assert!(cli_outcome.sealed_batch_size > 0);
    assert_eq!(cli_outcome.copy_scan_status, "pass");

    // Enforce strict three-way parity across CLI, MCP, and Orchestrator:
    assert_eq!(
        mcp_outcome, cli_outcome,
        "MCP entry point drifted from CLI verification outcome"
    );
    assert_eq!(
        orch_outcome, cli_outcome,
        "Orchestrator (`ata migrate`) entry point drifted from CLI verification outcome"
    );
}

const LONG_ORIGINAL_PROGRAM: &str = "\
# Original implementation long enough to trigger copy-scan fingerprinting.
def _validate_positive_or_zero(value):
    if value < 0:
        raise ValueError('negative input')
    return value

def _apply_increment_step(checked):
    step = 1
    result = checked + step
    return result

def inc(n):
    checked = _validate_positive_or_zero(n)
    return _apply_increment_step(checked)
";

const CLEAN_TARGET_PROGRAM: &str = "\
# Independent reimplementation with different structure and identifiers.
def inc(x):
    if x < 0:
        raise ValueError('negative input')
    return x + 1
";

fn setup_project() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    RuntimeConfig,
) {
    let project = fake_project(LONG_ORIGINAL_PROGRAM);
    let tools_root = tempfile::tempdir().unwrap();
    install_test_tool(
        tools_root.path().join("inc-fixture"),
        &[1, 2, 3, -1],
        &["result"],
    );
    let authority = tempfile::tempdir().unwrap();
    let config = RuntimeConfig {
        tool_roots: vec![tools_root.path().to_path_buf()],
        allow_direct: false,
        key_dir: None,
        authority_dir: Some(authority.path().to_path_buf()),
        separate: false,
    };
    ata_runtime::Runtime::init(
        project.path().to_path_buf(),
        InitOptions {
            tool: ToolSource::Installed("inc-fixture".into()),
            source: None,
            target: None,
            workspace: "migrated".into(),
            snapshot: true,
        },
        config.clone(),
    )
    .unwrap();
    (project, tools_root, authority, config)
}

#[test]
fn agent_runtime_record_and_gate_achieves_independent_verdict_yes() {
    let (project, _tools, _auth, config) = setup_project();
    let mut agent = ata_runtime::open_agent(project.path().to_path_buf(), config).unwrap();

    agent.agent_discover().unwrap();
    let rec = agent.agent_record(RecordRequest { units: None }).unwrap();
    assert_eq!(rec.recorded, vec!["inc"]);
    assert!(rec.pending.is_empty());

    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        CLEAN_TARGET_PROGRAM,
    )
    .unwrap();

    let gate = agent
        .agent_gate(UnitRequest { unit: "inc".into() })
        .unwrap();
    assert!(gate.passed, "expected gate pass: {gate:?}");
    assert!(gate.reasons.is_empty());
    assert!(!gate.requires_human);
    assert!(gate.next_command.is_none());

    let conf = agent
        .agent_confidence(ConfidenceRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert_eq!(conf.units.len(), 1);
    assert_eq!(
        conf.units[0].ran_independently,
        IndependenceVerdict::Yes,
        "confidence summary: {:?}",
        conf.units[0]
    );
}

#[test]
fn guarded_kernel_record_and_gate_achieves_independent_verdict_yes() {
    let (project, _tools, _auth, config) = setup_project();
    let runtime = ata_runtime::open(project.path().to_path_buf(), config).unwrap();
    let mut api = runtime.into_api();

    api.discover().unwrap();
    let rec = api.record(RecordRequest { units: None }).unwrap();
    assert_eq!(rec.recorded.len(), 1);
    assert_eq!(rec.recorded[0].unit, "inc");

    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        CLEAN_TARGET_PROGRAM,
    )
    .unwrap();

    let gate = api.gate(UnitRequest { unit: "inc".into() }).unwrap();
    assert!(
        gate.event.passed,
        "expected gate pass: {:?}",
        gate.event.reasons
    );
    assert!(
        gate.event.revealed_digest.is_some(),
        "expected sealed scenarios to be drawn and revealed"
    );
    assert_eq!(
        gate.independence.verdict,
        IndependenceVerdict::Yes,
        "independence summary: {:?}",
        gate.independence
    );
}

#[test]
fn agent_runtime_copy_scan_failure_returns_safe_handoff_without_leaking_paths() {
    let (project, _tools, _auth, config) = setup_project();
    let mut agent = ata_runtime::open_agent(project.path().to_path_buf(), config).unwrap();

    agent.agent_discover().unwrap();
    agent.agent_record(RecordRequest { units: None }).unwrap();

    // Write an identical copy of the original source to trigger copy-scan failure.
    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        LONG_ORIGINAL_PROGRAM,
    )
    .unwrap();

    let gate = agent
        .agent_gate(UnitRequest { unit: "inc".into() })
        .unwrap();
    assert!(!gate.passed);
    assert!(gate.requires_human);
    assert_eq!(
        gate.next_command.as_deref(),
        Some(
            "ata propose inc --policy <POLICY_FILE> --reason \"allow justified copy_scan.ignore\""
        )
    );
    let gate_reasons = gate.reasons.join(" ");
    assert!(
        gate_reasons.contains("copy scan"),
        "expected copy scan reason: {gate:?}"
    );
    assert!(
        !gate_reasons.contains("src/subject.py")
            && !gate_reasons.contains("_validate_positive_or_zero"),
        "copy scan reason must not leak raw paths or code snippets: {gate:?}"
    );

    let statuses = agent
        .agent_status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert!(statuses[0].requires_human);
    assert_eq!(statuses[0].next_command, gate.next_command);
    let status_reasons = statuses[0].reasons.join(" ");
    assert!(
        !status_reasons.contains("src/subject.py")
            && !status_reasons.contains("_validate_positive_or_zero"),
        "status reasons must not leak raw paths or snippets: {:?}",
        statuses[0]
    );
}

#[test]
fn agent_runtime_exhausted_sealed_pool_and_stale_revision_return_human_handoffs() {
    let (project, _tools, _auth, config) = setup_project();
    let mut agent = ata_runtime::open_agent(project.path().to_path_buf(), config.clone()).unwrap();
    agent.agent_discover().unwrap();
    agent.agent_record(RecordRequest { units: None }).unwrap();

    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        CLEAN_TARGET_PROGRAM,
    )
    .unwrap();

    // 1. Approve a policy requiring more sealed scenarios than the auto-sealed pool contains.
    let mut user_rt = ata_runtime::open(project.path().to_path_buf(), config.clone()).unwrap();
    let policy_text = canonical_json(&json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "inc",
        "revision": 1,
        "sealed": { "batch_size": 500 }
    }))
    .unwrap();
    let prop = user_rt
        .api()
        .propose_policy(ProposePolicyRequest {
            unit: "inc".into(),
            policy: policy_text,
            reason: "require larger sealed batch".into(),
        })
        .unwrap();
    user_rt
        .api()
        .decide(DecideRequest {
            proposal: prop.proposal.id.clone(),
            proposal_digest: prop.proposal.digest(),
            approve: true,
        })
        .unwrap();
    drop(user_rt);

    let gate = agent
        .agent_gate(UnitRequest { unit: "inc".into() })
        .unwrap();
    assert!(!gate.passed);
    assert_eq!(gate.reasons, vec!["insufficient unspent sealed scenarios"]);
    assert!(gate.requires_human);
    assert_eq!(gate.next_command.as_deref(), Some("ata seal inc"));

    let statuses = agent
        .agent_status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert!(statuses[0].requires_human);
    assert_eq!(statuses[0].next_command.as_deref(), Some("ata seal inc"));
    assert!(
        statuses[0]
            .reasons
            .iter()
            .any(|r| r == "insufficient unspent sealed scenarios")
    );

    // 2. Mutate original source to make the original revision stale.
    fs::write(
        project.path().join("src/subject.py"),
        format!("{LONG_ORIGINAL_PROGRAM}\n# changed\n"),
    )
    .unwrap();
    let gate = agent
        .agent_gate(UnitRequest { unit: "inc".into() })
        .unwrap();
    assert!(!gate.passed);
    assert_eq!(gate.reasons, vec!["stale original revision"]);
    assert!(gate.requires_human);
    assert_eq!(gate.next_command.as_deref(), Some("ata record inc"));

    let statuses = agent
        .agent_status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert!(statuses[0].requires_human);
    assert_eq!(statuses[0].next_command.as_deref(), Some("ata record inc"));
    assert!(
        statuses[0]
            .reasons
            .iter()
            .any(|r| r == "stale original revision")
    );
}

#[test]
fn agent_runtime_record_auto_discovers_and_enforces_review_required_on_staged_gate() {
    let (project, _tools, _auth, config) = setup_project();
    let mut agent = ata_runtime::open_agent(project.path().to_path_buf(), config.clone()).unwrap();

    // Auto-discover + record + auto-seal directly after init without prior agent_discover.
    let rec = agent.agent_record(RecordRequest { units: None }).unwrap();
    assert_eq!(rec.recorded, vec!["inc"]);
    assert!(rec.pending.is_empty());

    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        CLEAN_TARGET_PROGRAM,
    )
    .unwrap();

    // Create a pending proposal so the unit enters review.
    let mut user_rt = ata_runtime::open(project.path().to_path_buf(), config.clone()).unwrap();
    let policy_text = canonical_json(&json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "inc",
        "revision": 1,
        "sealed": { "batch_size": 10 }
    }))
    .unwrap();
    user_rt
        .api()
        .propose_policy(ProposePolicyRequest {
            unit: "inc".into(),
            policy: policy_text,
            reason: "enter review phase".into(),
        })
        .unwrap();
    drop(user_rt);

    // AgentRuntime::agent_gate must enforce ReviewRequired (with sanitized agent error)
    // and must not commit a gate event.
    let err = agent
        .agent_gate(UnitRequest { unit: "inc".into() })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ReviewRequired);
    assert!(
        err.message.contains("user decision"),
        "expected sanitized agent ReviewRequired message, got: {}",
        err.message
    );

    // AgentRuntime::agent_record must also enforce ReviewRequired while review is pending.
    let rec_err = agent
        .agent_record(RecordRequest {
            units: Some(vec!["inc".into()]),
        })
        .unwrap_err();
    assert_eq!(rec_err.code, ErrorCode::ReviewRequired);

    // GuardedKernel (Orchestrator) must equally enforce ReviewRequired on staged gate.
    let mut guarded = ata_runtime::open(project.path().to_path_buf(), config)
        .unwrap()
        .into_api();
    let guarded_err = guarded
        .gate(UnitRequest { unit: "inc".into() })
        .unwrap_err();
    assert_eq!(guarded_err.code, ErrorCode::ReviewRequired);

    // Confirm no gate event was committed while review was pending.
    let statuses = agent
        .agent_status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert!(statuses[0].review);
    assert!(statuses[0].last_gate.is_none());
}
