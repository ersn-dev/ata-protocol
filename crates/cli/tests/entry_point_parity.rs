//! Permanent three-way parity guard across CLI (`ata`), MCP (`ata-mcp`), and
//! Orchestrator (`ata migrate`). Runs `record -> gate` on the exact same fixture
//! through all three entry points and asserts identical verification outcomes.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Output, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

use ata_testkit::{fake_project, install_test_tool, mcp_bin};
use ata_types::json::{
    parse_strict,
    serde_json::{Value, json},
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
        let mut command = Command::new(env!("CARGO_BIN_EXE_ata"));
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

    // 2. MCP entry point (`ata-mcp` over stdio: `ata_discover` -> `ata_record` -> `ata_gate`)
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
    let mcp_discover = mcp.call_tool("ata_discover", json!({}));
    assert_eq!(mcp_discover["units"][0]["id"], "inc");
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
