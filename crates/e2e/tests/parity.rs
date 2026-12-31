//! Parity across the entry points that drive the same verification.
//!
//! - Entry points: `ata` and `ata-mcp` run `start -> --final` on the same fixture and must produce
//!   identical verification outcomes.
//! - Runtime: `AgentRuntime` (the `ata-mcp` handle) verdicts, review guards and what is left to
//!   the person.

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
    api::{AgentKernelApi, GateEnvironment, ProposePolicyRequest, RecordRequest, StatusRequest},
    json::{
        canonical_json, parse_strict,
        serde_json::{Value, json},
    },
    policy::VerificationMode,
    state::Action,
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
            .env("ATA_MANIFEST_PATH", &self.tool_dir)
            .env("XDG_DATA_HOME", self.config.path())
            .env("ATA_AUTHORITY_DIR", self.config.path().join("authority"));
        command
    }

    fn ata_json(&self, args: &[&str], expected_exit: i32) -> Value {
        let output = self.ata().arg("--json").args(args).output().unwrap();
        assert_exit(&output, expected_exit);
        parse_strict(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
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
            .env("ATA_MANIFEST_PATH", &fixture.tool_dir)
            .env("XDG_DATA_HOME", fixture.config.path())
            .env("ATA_AUTHORITY_DIR", fixture.config.path().join("authority"))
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

/// The answer for the one unit without what differs between two runs of the same check.
fn outcome(report: &Value) -> Value {
    let mut unit = report["units"][0].clone();
    let members = unit.as_object_mut().unwrap();
    members.remove("event");
    members.remove("rerun_refused_at");
    unit
}

#[test]
fn cli_and_mcp_start_and_final_parity() {
    let cli_fixture = ParityFixture::new();
    let cli_start = cli_fixture.ata_json(
        &[
            "start",
            "--manifest",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        0,
    );
    assert_eq!(cli_start["recording"]["recorded"][0]["unit"], "inc");
    cli_fixture.write_target();
    let cli_final = cli_fixture.ata_json(&["--final"], 0);

    let mcp_fixture = ParityFixture::new();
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
    let mcp_start = mcp.call_tool(
        "ata_start",
        json!({"manifest": "inc-fixture", "workspace": "migrated"}),
    );
    assert_eq!(mcp_start["recording"]["recorded"][0]["unit"], "inc");
    mcp_fixture.write_target();
    let mcp_final = mcp.call_tool("ata_final", json!({}));

    let unit = outcome(&cli_final);
    assert_eq!(unit["passed"], true, "{unit}");
    assert_eq!(unit["outputs_not_run"], 0);
    assert_eq!(unit["outputs_matched"], unit["outputs_total"]);
    assert!(
        unit["outputs_total"].as_u64().unwrap() > 3,
        "expected visible (3) + sealed scenarios, got {unit}"
    );
    let statuses: Vec<&str> = unit["independence"]["checks"]
        .as_array()
        .expect("independence.checks")
        .iter()
        .map(|c| c["status"].as_str().expect("status"))
        .collect();
    assert_eq!(statuses, ["pass", "pass", "pass", "not-applicable"]);
    assert_eq!(
        outcome(&mcp_final),
        unit,
        "MCP entry point drifted from CLI verification outcome"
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

const CHANGED_ORIGINAL_REASON: &str = "the original changed since it was recorded; restoring it settles this, \
or, if the change is wanted, record it with `ata start --again`: the new baseline waits for the user while other work goes on";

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
        check_budget: std::time::Duration::ZERO,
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

fn agent_gate(agent: &mut ata_runtime::AgentRuntime) -> ata_types::api::GateResponse {
    let report = agent
        .final_check(
            vec!["inc".into()],
            GateEnvironment::Local,
            VerificationMode::Default,
            false,
        )
        .unwrap();
    report.units.into_iter().next().unwrap().gate
}

#[test]
fn agent_runtime_record_and_gate_passes_every_independence_check() {
    let (project, _tools, _auth, config) = setup_project();
    let mut rt = ata_runtime::open(project.path().to_path_buf(), config.clone()).unwrap();
    rt.discover().unwrap();
    let rec = rt.record(RecordRequest { units: None }).unwrap();
    assert_eq!(rec.recorded[0].unit, "inc");
    assert!(rec.pending.is_empty());
    drop(rt);

    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        CLEAN_TARGET_PROGRAM,
    )
    .unwrap();

    let mut agent = ata_runtime::open_agent(project.path().to_path_buf(), config).unwrap();
    let gate = agent_gate(&mut agent);
    assert!(gate.event.passed, "expected gate pass: {gate:?}");
    assert!(gate.event.reasons.is_empty());
    let statuses: Vec<&str> = gate
        .independence
        .checks
        .iter()
        .map(|c| c.status.as_str())
        .collect();
    assert_eq!(
        statuses,
        ["pass", "pass", "pass", "not-applicable"],
        "gate independence: {:?}",
        gate.independence
    );
}

#[test]
fn agent_runtime_copy_scan_failure_returns_safe_handoff_without_leaking_paths() {
    let (project, _tools, _auth, config) = setup_project();
    let mut rt = ata_runtime::open(project.path().to_path_buf(), config.clone()).unwrap();
    rt.discover().unwrap();
    rt.record(RecordRequest { units: None }).unwrap();
    drop(rt);

    // Write an identical copy of the original source to trigger copy-scan failure.
    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        LONG_ORIGINAL_PROGRAM,
    )
    .unwrap();

    let mut agent = ata_runtime::open_agent(project.path().to_path_buf(), config).unwrap();
    let report = agent
        .final_check(
            vec!["inc".into()],
            GateEnvironment::Local,
            VerificationMode::Default,
            false,
        )
        .unwrap();
    let gate = &report.units[0].gate;
    assert!(!gate.event.passed);
    // Only the person can allow the match, and the final report names the command.
    let next = report.units[0].next.as_deref().unwrap();
    assert!(
        next.contains("only the person can allow it: ata propose inc --policy <POLICY_FILE>"),
        "{next}"
    );
    let gate_reasons = gate.event.reasons.join(" ");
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
    let status_reasons = statuses[0].reasons.join(" ");
    assert!(
        !status_reasons.contains("src/subject.py")
            && !status_reasons.contains("_validate_positive_or_zero"),
        "status reasons must not leak raw paths or snippets: {:?}",
        statuses[0]
    );
}

#[test]
fn agent_runtime_names_a_changed_original_and_needs_no_person() {
    let (project, _tools, _auth, config) = setup_project();
    let mut rt = ata_runtime::open(project.path().to_path_buf(), config.clone()).unwrap();
    rt.discover().unwrap();
    rt.record(RecordRequest { units: None }).unwrap();
    drop(rt);

    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        CLEAN_TARGET_PROGRAM,
    )
    .unwrap();

    // Mutate original source to make the original revision stale.
    fs::write(
        project.path().join("src/subject.py"),
        format!("{LONG_ORIGINAL_PROGRAM}\n# changed\n"),
    )
    .unwrap();
    let mut agent = ata_runtime::open_agent(project.path().to_path_buf(), config).unwrap();
    let gate = agent_gate(&mut agent);
    assert!(!gate.event.passed);
    assert_eq!(gate.event.reasons, vec![CHANGED_ORIGINAL_REASON]);

    let statuses = agent
        .agent_status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert!(
        statuses[0]
            .reasons
            .iter()
            .any(|r| r == CHANGED_ORIGINAL_REASON)
    );
}

#[test]
fn agent_runtime_goes_on_with_a_waiting_policy_and_re_record() {
    let (project, _tools, _auth, config) = setup_project();
    let mut user_rt = ata_runtime::open(project.path().to_path_buf(), config.clone()).unwrap();

    // Auto-discover + record directly after init without prior discover.
    let rec = user_rt.record(RecordRequest { units: None }).unwrap();
    assert_eq!(rec.recorded[0].unit, "inc");
    assert!(rec.pending.is_empty());

    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        CLEAN_TARGET_PROGRAM,
    )
    .unwrap();

    // A pending re-record blocks nothing: the agent goes on, and restoring settles it.
    fs::write(
        project.path().join("src/subject.py"),
        format!("{LONG_ORIGINAL_PROGRAM}\n# changed\n"),
    )
    .unwrap();
    let staged = user_rt.record(RecordRequest { units: None }).unwrap();
    assert_eq!(staged.pending.len(), 1, "{staged:?}");
    drop(user_rt);

    let mut agent = ata_runtime::open_agent(project.path().to_path_buf(), config.clone()).unwrap();
    let gate = agent_gate(&mut agent);
    assert!(!gate.event.passed);
    fs::write(project.path().join("src/subject.py"), LONG_ORIGINAL_PROGRAM).unwrap();
    let gate = agent_gate(&mut agent);
    assert!(gate.event.passed, "{gate:?}");
    let passed_at = agent
        .agent_status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap()[0]
        .last_gate;
    drop(agent);

    // An undecided proposal stops no agent work.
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
            reason: "ask for a sealed batch".into(),
        })
        .unwrap();
    user_rt
        .record(RecordRequest {
            units: Some(vec!["inc".into()]),
        })
        .unwrap();
    drop(user_rt);

    let mut agent = ata_runtime::open_agent(project.path().to_path_buf(), config).unwrap();
    let gate = agent_gate(&mut agent);
    let statuses = agent
        .agent_status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    let undecided = &statuses[0].decisions.undecided;
    let actions: Vec<_> = undecided.iter().map(|entry| entry.action).collect();
    assert_eq!(actions, [Action::ReRecord, Action::SetPolicy]);
    assert_eq!(Some(gate.event.passed), passed_at);
    assert_eq!(statuses[0].last_gate, passed_at);
}
