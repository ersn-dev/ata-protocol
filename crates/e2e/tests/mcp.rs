//! End-to-end tests of the real `ata-mcp` binary.
//!
//! Exercises the MCP protocol over stdio with an installed draft tool: protocol negotiation and
//! framing, delivery-log behavior, project enrollment and traversal checks, gate summary and
//! independence, and the record/gate flow with human handoffs. Tests that need the user channel
//! re-run this binary.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use ata_runtime::AGENT_RULES;
use ata_testkit::{INC_PROGRAM, fake_project, install_test_tool, mcp_bin};
use ata_types::json::serde_json::{self, Value as Json, json};
use ata_types::json::{canonical_json, digest};

const INIT_PROJECT_ENV: &str = "ATA_MCP_TEST_INIT_PROJECT";

struct Client {
    child: Child,
    stdin: ChildStdin,
    replies: Receiver<String>,
    next_id: u32,
}

impl Client {
    fn spawn(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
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

    fn send(&mut self, request: &Json) {
        writeln!(self.stdin, "{request}").unwrap();
    }

    fn receive(&self) -> Json {
        let response = self.replies.recv_timeout(Duration::from_secs(5)).unwrap();
        let response: Json = serde_json::from_str(&response).unwrap();
        assert_eq!(response["jsonrpc"], "2.0", "{response}");
        response
    }

    fn request(&mut self, method: &str, params: Json) -> Json {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}));
        let response = self.receive();
        assert_eq!(response["id"], id, "{response}");
        response
    }

    fn initialize(&mut self, requested: &str, expected: &str) {
        let response = self.request(
            "initialize",
            json!({
                "protocolVersion":requested,
                "capabilities":{},
                "clientInfo":{"name":"test-client", "version":"1"},
            }),
        );
        assert_eq!(
            response["result"]["protocolVersion"], expected,
            "{response}"
        );
        assert!(response["result"]["capabilities"]["tools"].is_object());
        assert_eq!(
            response["result"]["instructions"], AGENT_RULES,
            "{response}"
        );
        self.send(&json!({"jsonrpc":"2.0", "method":"notifications/initialized"}));
    }

    fn tool(&mut self, name: &str, arguments: Json, is_error: bool) -> Json {
        let response = self.request("tools/call", json!({"name":name, "arguments":arguments}));
        let result = &response["result"];
        assert_eq!(result["isError"], is_error, "{response}");
        assert_eq!(result["content"][0]["type"], "text");
        let text = result["content"][0]["text"].as_str().unwrap();
        let value = ata_types::json::parse_strict(text).unwrap();
        assert_eq!(text, canonical_json(&value).unwrap());
        value
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Every independence check of a gate answer that can hold without a configured checker does.
fn assert_independence_held(gate: &Json) {
    let statuses: Vec<&str> = gate["independence"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["status"].as_str().unwrap())
        .collect();
    assert_eq!(
        statuses,
        ["pass", "pass", "pass", "not-applicable"],
        "{gate}"
    );
    assert_eq!(
        gate["independence"]["not_checked"],
        "ATA did not check whether the program reaches the original another way."
    );
}

#[test]
fn negotiates_supported_and_fallback_protocol_versions() {
    for (requested, expected) in [
        ("2025-06-18", "2025-06-18"),
        ("2025-11-25", "2025-11-25"),
        ("2024-11-05", "2025-11-25"),
    ] {
        let mut client = Client::spawn(&mut Command::new(mcp_bin()));
        client.initialize(requested, expected);
        // If the initialization notification elicited a response, it would arrive before the ping.
        let response = client.request("ping", json!({}));
        assert_eq!(response["result"], json!({}));
        assert_eq!(
            client.request("unsupported", json!({}))["error"]["code"],
            -32601
        );
    }
}

#[test]
fn rejects_duplicate_json_members_without_losing_framing() {
    let mut client = Client::spawn(&mut Command::new(mcp_bin()));
    writeln!(
        client.stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"ping","method":"initialize"}}"#
    )
    .unwrap();
    let reply = client.receive();
    assert_eq!(reply["id"], Json::Null);
    assert_eq!(reply["error"]["code"], -32700);
    client.initialize("2025-11-25", "2025-11-25");
    assert_eq!(client.request("ping", json!({}))["result"], json!({}));
}

fn init_via_user_channel(project: &Path, tool: &Path, data_home: &Path) {
    let status = Command::new(env::current_exe().unwrap())
        .args(["--exact", "migrates_through_proposal_but_never_approves_it"])
        .env(INIT_PROJECT_ENV, project)
        .env("ATA_TOOL_PATH", tool)
        .env("XDG_DATA_HOME", data_home)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn migrates_through_proposal_but_never_approves_it() {
    // Only the isolated child re-exec reads environment overrides to initialize via the user channel.
    if let Some(project) = env::var_os(INIT_PROJECT_ENV) {
        ata_runtime::Runtime::init(
            PathBuf::from(project),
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
        return;
    }

    let project = fake_project(INC_PROGRAM);
    let environment = tempfile::tempdir().unwrap();
    let tool = install_test_tool(environment.path().join("inc-fixture"), &[1], &["result"]);
    let deliveries = environment.path().join("context.jsonl");
    let data_home = environment.path().join("data");
    let mut client = Client::spawn(
        Command::new(mcp_bin())
            .arg("--project")
            .arg(project.path())
            .current_dir(environment.path())
            .env("ATA_TOOL_PATH", &tool)
            .env("ATA_CONTEXT_DELIVERY_LOG", &deliveries)
            .env("XDG_DATA_HOME", &data_home),
    );
    client.initialize("2025-06-18", "2025-06-18");

    let list = client.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let mut names = Vec::new();
    for tool in tools {
        names.push(tool["name"].as_str().unwrap());
        assert_eq!(tool["inputSchema"]["type"], "object");
    }
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "ata_add_inputs",
            "ata_compare",
            "ata_context",
            "ata_discover",
            "ata_files",
            "ata_gate",
            "ata_propose_contract",
            "ata_propose_removal",
            "ata_record",
            "ata_status",
        ]
    );

    // Agents cannot initialize a session over MCP, and calling status before init creates no `.ata/`.
    let denied_init = client.request(
        "tools/call",
        json!({
            "name": "ata_init",
            "arguments": {
                "tool": "inc-fixture",
                "target": "target",
                "workspace": "migrated",
            },
        }),
    );
    assert_eq!(denied_init["error"]["code"], -32602, "{denied_init}");
    assert!(
        denied_init["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown tool")
    );

    let error = client.tool("ata_status", json!({}), true);
    assert_eq!(error["code"], "no_session");
    assert!(!project.path().join(".ata").exists());

    // Initialize via the local user channel in a clean child process.
    init_via_user_channel(project.path(), &tool, &data_home);

    let discovery = client.tool("ata_discover", json!({}), false);
    assert_eq!(discovery["units"][0]["id"], "inc");
    assert_eq!(discovery["units"][0]["source"], "original");
    let record = client.tool("ata_record", json!({}), false);
    assert_eq!(record["recorded"][0]["unit"], "inc");

    let files = client.tool("ata_files", json!({"unit":"inc"}), false);
    let target = project
        .path()
        .join("migrated")
        .join(files["files"][0].as_str().unwrap());
    assert!(target.is_file());
    fs::write(&target, "def inc(n):\n    return n + 2\n").unwrap();

    let compare = client.tool("ata_compare", json!({"unit":"inc"}), false);
    let mismatch = &compare["comparison"]["points"][0];
    let response = client.request(
        "tools/call",
        json!({"name":"ata_context", "arguments":{"unit":"inc"}}),
    );
    let result = &response["result"];
    assert_eq!(result["isError"], false, "{response}");
    let context = &result["structuredContent"];
    let text = result["content"][0]["text"].as_str().unwrap();
    assert_eq!(text, canonical_json(context).unwrap());
    assert_eq!(context["schema"], "urn:ata-protocol:schema:agent-context:0");
    assert_eq!(
        context["text"],
        json!([{"source":"tool:inc-fixture","body":"ata-context-fixture"}])
    );
    assert!(context["items"].as_array().unwrap().iter().any(|item| {
        item["location"]["scenario_id"] == mismatch["scenario_id"]
            && item["category"] == "ata/mismatch"
    }));
    // The ping orders the post-flush delivery record before reading it.
    client.request("ping", json!({}));
    let delivery = fs::read_to_string(&deliveries).unwrap();
    assert_eq!(
        serde_json::from_str::<Json>(&delivery).unwrap(),
        json!({
            "unit":"inc", "envelope_digest":digest(text),
            "protocol_version":"2025-06-18", "clientInfo":{"name":"test-client","version":"1"}
        })
    );
    let gate = client.tool("ata_gate", json!({"unit":"inc"}), false);
    assert_eq!(gate["passed"], false, "{gate}");
    assert_eq!(gate["summary"], "Failed.", "{gate}");
    assert_eq!(
        gate["reasons"],
        json!(["visible comparison has mismatches outside the approved contract"])
    );
    assert_eq!(mismatch["outcomes"][0]["status"], "mismatch");
    fs::write(&target, INC_PROGRAM).unwrap();
    let gate = client.tool("ata_gate", json!({"unit":"inc"}), false);
    assert_eq!(gate["passed"], true, "{gate}");
    assert_eq!(gate["summary"], "Passed.", "{gate}");
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1", "unit": "inc", "revision": 1,
        "compare": {"key_order": true, "messages": false},
        "rules": {"changed": {
            "category": "must-change",
            "selector": {"scenario": mismatch["scenario_id"], "path": "after-call:$.result.ok"},
            "expected": {"result": {"ok": 3}}
        }}
    });
    let proposal = client.tool(
        "ata_propose_contract",
        json!({
            "unit":"inc", "contract":contract.to_string(), "reason":"Review a changed result",
        }),
        false,
    );
    assert_eq!(proposal["proposal"]["action"], "set-contract");
    let proposal_id = proposal["proposal"]["id"].as_str().unwrap();

    for name in ["decide", "ata_decide", "ata_recover"] {
        let denied = client.request(
            "tools/call",
            json!({
                "name":name, "arguments":{"proposal":proposal_id, "approve":true},
            }),
        );
        assert_eq!(denied["error"]["code"], -32602, "{denied}");
        assert!(
            denied["error"]["message"]
                .as_str()
                .unwrap()
                .contains("unknown tool")
        );
    }

    // A waiting proposal stops no tool and changes nothing.
    assert_eq!(proposal["in_effect"], false, "{proposal}");
    let gate = client.tool("ata_gate", json!({"unit":"inc"}), false);
    assert_eq!(gate["passed"], true, "{gate}");
    assert_eq!(
        gate["decisions"]["undecided"][0]["proposal"], proposal_id,
        "{gate}"
    );
    let status = client.tool("ata_status", json!({"unit":"inc"}), false);
    let unit = &status["units"][0];
    assert_eq!(unit["status"], "verified", "{status}");
    assert_eq!(
        unit["decisions"]["undecided"][0]["proposal"], proposal_id,
        "{status}"
    );
    assert!(unit.get("requires_human").is_none(), "{status}");
}

#[test]
fn unwritable_delivery_log_warns_without_aborting_server() {
    let project = fake_project(INC_PROGRAM);
    let environment = tempfile::tempdir().unwrap();
    let tool = install_test_tool(environment.path().join("inc-fixture"), &[1], &["result"]);
    let data_home = environment.path().join("data");
    init_via_user_channel(project.path(), &tool, &data_home);
    let mut client = Client::spawn(
        Command::new(mcp_bin())
            .arg("--project")
            .arg(project.path())
            .current_dir(environment.path())
            .env("ATA_TOOL_PATH", &tool)
            .env("ATA_CONTEXT_DELIVERY_LOG", environment.path())
            .env("XDG_DATA_HOME", &data_home),
    );
    client.initialize("2025-11-25", "2025-11-25");
    client.tool("ata_discover", json!({}), false);
    client.tool("ata_record", json!({}), false);

    let context = client.tool("ata_context", json!({"unit":"inc"}), false);
    assert_eq!(context["schema"], "urn:ata-protocol:schema:agent-context:0");

    let status = client.tool("ata_status", json!({"unit":"inc"}), false);
    assert_eq!(status["units"][0]["status"], "recorded");
}

#[test]
fn handles_unterminated_and_truncated_final_lines_at_eof() {
    // 1. Complete final request at EOF without a trailing newline is processed normally.
    let mut child = Command::new(mcp_bin())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "eof-test", "version": "1"},
                }
            })
        )
        .unwrap();
        // No trailing newline on the final request.
        write!(
            stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {}})
        )
        .unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let replies: Vec<Json> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 2, "{replies:?}");
    assert_eq!(replies[1]["id"], 2);
    assert_eq!(replies[1]["result"], json!({}));

    // 2. Truncated final line at EOF returns -32700 with id: null.
    let mut child = Command::new(mcp_bin())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        write!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"pi"#).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let replies: Vec<Json> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0]["id"], Json::Null);
    assert_eq!(replies[0]["error"]["code"], -32700);
}

#[test]
fn delivery_log_ignores_non_context_and_error_context_replies() {
    let project = fake_project(INC_PROGRAM);
    let environment = tempfile::tempdir().unwrap();
    let tool = install_test_tool(environment.path().join("inc-fixture"), &[1], &["result"]);
    let data_home = environment.path().join("data");
    let deliveries = environment.path().join("delivery.jsonl");
    init_via_user_channel(project.path(), &tool, &data_home);
    let mut client = Client::spawn(
        Command::new(mcp_bin())
            .arg("--project")
            .arg(project.path())
            .current_dir(environment.path())
            .env("ATA_TOOL_PATH", &tool)
            .env("ATA_CONTEXT_DELIVERY_LOG", &deliveries)
            .env("XDG_DATA_HOME", &data_home),
    );
    client.initialize("2025-11-25", "2025-11-25");
    client.tool("ata_discover", json!({}), false);
    client.tool("ata_status", json!({}), false);
    let err = client.tool("ata_context", json!({"unit": "missing"}), true);
    assert_eq!(err["code"], "unknown_unit");
    client.request("ping", json!({}));
    assert!(
        !deliveries.exists(),
        "only successful ata_context calls may write delivery records"
    );
}

#[test]
fn serves_multiple_enrolled_projects_without_pinned_flag() {
    let project_a = fake_project(INC_PROGRAM);
    let project_b = fake_project(INC_PROGRAM);
    let environment = tempfile::tempdir().unwrap();
    let tool = install_test_tool(environment.path().join("inc-fixture"), &[1], &["result"]);
    let data_home = environment.path().join("data");
    init_via_user_channel(project_a.path(), &tool, &data_home);
    init_via_user_channel(project_b.path(), &tool, &data_home);

    let mut client = Client::spawn(
        Command::new(mcp_bin())
            .current_dir(project_a.path())
            .env("ATA_TOOL_PATH", &tool)
            .env("XDG_DATA_HOME", &data_home),
    );
    client.initialize("2025-11-25", "2025-11-25");

    let list = client.request("tools/list", json!({}));
    for tool in list["result"]["tools"].as_array().unwrap() {
        assert_eq!(
            tool["inputSchema"]["properties"]["project"]["type"],
            "string"
        );
    }

    // Default CWD selects project_a.
    let disc_a = client.tool("ata_discover", json!({}), false);
    assert_eq!(disc_a["units"][0]["id"], "inc");

    // Explicit `project` selects project_b without restarting ata-mcp.
    let project_b_str = project_b.path().to_str().unwrap();
    let disc_b = client.tool("ata_discover", json!({"project": project_b_str}), false);
    assert_eq!(disc_b["units"][0]["id"], "inc");
    let rec_b = client.tool("ata_record", json!({"project": project_b_str}), false);
    assert_eq!(rec_b["recorded"][0]["unit"], "inc");

    // State remains strictly isolated per project.
    let status_a = client.tool("ata_status", json!({}), false);
    assert_eq!(status_a["units"][0]["status"], "discovered");
    let status_b = client.tool("ata_status", json!({"project": project_b_str}), false);
    assert_eq!(status_b["units"][0]["status"], "recorded");

    // Explicit path back to project_a works as well.
    let project_a_str = project_a.path().to_str().unwrap();
    let rec_a = client.tool("ata_record", json!({"project": project_a_str}), false);
    assert_eq!(rec_a["recorded"][0]["unit"], "inc");
    let status_a = client.tool("ata_status", json!({"project": project_a_str}), false);
    assert_eq!(status_a["units"][0]["status"], "recorded");
}

#[test]
fn rejects_uninitialized_traversal_and_pinned_project_override() {
    let workspace = tempfile::tempdir().unwrap();
    let enrolled_dir = workspace.path().join("enrolled");
    let other_enrolled_dir = workspace.path().join("other-enrolled");
    let uninit_dir = workspace.path().join("uninit-secret-name");
    fs::create_dir_all(&enrolled_dir).unwrap();
    fs::create_dir_all(&other_enrolled_dir).unwrap();
    fs::create_dir_all(&uninit_dir).unwrap();
    fs::write(enrolled_dir.join("inc.py"), INC_PROGRAM).unwrap();
    fs::write(other_enrolled_dir.join("inc.py"), INC_PROGRAM).unwrap();
    let tool = install_test_tool(workspace.path().join("inc-fixture"), &[1], &["result"]);
    let data_home = workspace.path().join("data");
    init_via_user_channel(&enrolled_dir, &tool, &data_home);
    init_via_user_channel(&other_enrolled_dir, &tool, &data_home);

    // 1. Dynamic mode negative controls.
    let mut dynamic = Client::spawn(
        Command::new(mcp_bin())
            .current_dir(&enrolled_dir)
            .env("ATA_TOOL_PATH", &tool)
            .env("XDG_DATA_HOME", &data_home),
    );
    dynamic.initialize("2025-11-25", "2025-11-25");

    let uninit_err = dynamic.tool(
        "ata_status",
        json!({"project": uninit_dir.to_str().unwrap()}),
        true,
    );
    assert_eq!(uninit_err["code"], "no_session");
    assert!(!uninit_dir.join(".ata").exists());
    assert!(
        !uninit_err["message"]
            .as_str()
            .unwrap()
            .contains("uninit-secret-name")
    );

    // Relative path traversal to existing unenrolled sibling.
    let sibling_err = dynamic.tool(
        "ata_status",
        json!({"project": "../uninit-secret-name"}),
        true,
    );
    assert_eq!(sibling_err["code"], "no_session");
    assert!(!uninit_dir.join(".ata").exists());
    assert!(
        !sibling_err["message"]
            .as_str()
            .unwrap()
            .contains("uninit-secret-name")
    );

    // Relative path traversal to nonexistent path.
    let missing_err = dynamic.tool(
        "ata_status",
        json!({"project": "../../ata-nonexistent-secret-target"}),
        true,
    );
    assert_eq!(missing_err["code"], "storage_failure");
    assert!(
        !missing_err["message"]
            .as_str()
            .unwrap()
            .contains("ata-nonexistent-secret-target")
    );

    // Empty project argument.
    let empty_err = dynamic.tool("ata_status", json!({"project": ""}), true);
    assert_eq!(empty_err["code"], "invalid_request");

    // 2. Pinned mode (`--project`) strictly refuses `project` overrides.
    let mut pinned = Client::spawn(
        Command::new(mcp_bin())
            .arg("--project")
            .arg(&enrolled_dir)
            .current_dir(workspace.path())
            .env("ATA_TOOL_PATH", &tool)
            .env("XDG_DATA_HOME", &data_home),
    );
    pinned.initialize("2025-11-25", "2025-11-25");

    let list = pinned.request("tools/list", json!({}));
    for tool in list["result"]["tools"].as_array().unwrap() {
        assert!(tool["inputSchema"]["properties"].get("project").is_none());
    }

    let override_err = pinned.tool(
        "ata_status",
        json!({"project": other_enrolled_dir.to_str().unwrap()}),
        true,
    );
    assert_eq!(override_err["code"], "invalid_request");
    let msg = override_err["message"].as_str().unwrap();
    assert!(!msg.contains(enrolled_dir.to_str().unwrap()), "{msg}");
    assert!(!msg.contains(other_enrolled_dir.to_str().unwrap()), "{msg}");

    // Without `project`, the pinned project continues to work normally.
    let status = pinned.tool("ata_status", json!({}), false);
    assert_eq!(status["units"], json!([]));
}

#[test]
fn an_agent_adds_inputs_repeatedly_without_any_user_step() {
    let project = fake_project(INC_PROGRAM);
    let config = tempfile::tempdir().unwrap();
    let tool = install_test_tool(config.path().join("inc-fixture"), &[1], &["result"]);
    let authority = tempfile::tempdir().unwrap();
    let runtime_config = ata_runtime::RuntimeConfig {
        tool_roots: vec![config.path().to_path_buf()],
        allow_direct: false,
        key_dir: None,
        authority_dir: Some(authority.path().to_path_buf()),
        separate: false,
        check_budget: std::time::Duration::ZERO,
    };
    ata_runtime::Runtime::init(
        project.path().to_path_buf(),
        ata_runtime::InitOptions {
            tool: ata_runtime::ToolSource::Installed("inc-fixture".into()),
            source: None,
            target: None,
            workspace: "migrated".into(),
            snapshot: true,
        },
        runtime_config.clone(),
    )
    .unwrap();

    let mut client = Client::spawn(
        Command::new(mcp_bin())
            .arg("--project")
            .arg(project.path())
            .env("ATA_TOOL_PATH", &tool)
            .env("XDG_DATA_HOME", config.path())
            .env("ATA_AUTHORITY_DIR", authority.path()),
    );
    client.initialize("2025-11-25", "2025-11-25");
    client.tool("ata_record", json!({}), false);

    let body = |n: i64| {
        json!({
            "steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [n]]]}}],
            "points": {"after-call": {"after_step": 0, "components": ["result"]}},
        })
    };
    let id = |n: i64| {
        ata_types::scenario::Scenario::from_body(body(n))
            .unwrap()
            .scenario_id
    };
    let recorded_ids = || {
        ata_runtime::open(project.path().to_path_buf(), runtime_config.clone())
            .unwrap()
            .api()
            .baseline(ata_types::api::UnitRequest { unit: "inc".into() })
            .unwrap()
            .scenarios
            .into_iter()
            .map(|scenario| scenario.scenario_id)
            .collect::<Vec<_>>()
    };
    let mut expected = vec![id(1)];
    for n in [2, 3, 4] {
        let added = client.tool(
            "ata_add_inputs",
            json!({"unit": "inc", "inputs": [body(n)]}),
            false,
        );
        assert_eq!(
            added,
            json!({"units": [{"unit": "inc", "added": 1, "known": 0}]})
        );
        expected.push(id(n));
        assert_eq!(recorded_ids(), expected);
    }

    // Asking for a removal tells the agent nothing to wait for, and the input keeps counting.
    let removal = client.tool(
        "ata_propose_removal",
        json!({"unit": "inc", "scenario_ids": [id(4)], "reason": "not a real input"}),
        false,
    );
    assert_eq!(removal["proposal"]["action"], "remove-inputs", "{removal}");
    assert_eq!(removal.get("requires_human"), None, "{removal}");
    assert_eq!(recorded_ids(), expected);
    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(project.path().join("migrated/subject.py"), INC_PROGRAM).unwrap();
    let gate = client.tool("ata_gate", json!({"unit": "inc"}), false);
    assert_eq!(gate["passed"], true, "{gate}");
    assert_eq!(
        gate["decisions"]["undecided"][0]["action"], "remove-inputs",
        "{gate}"
    );
}

#[test]
fn ata_gate_matches_response_shape_and_hides_hidden_details() {
    let project = fake_project(
        "\
# Long original source so copy scan is applicable.
def _check_val(val):
    if val < 0:
        raise ValueError('negative input')
    return val

def inc(n):
    checked = _check_val(n)
    return checked + 1
",
    );
    let config = tempfile::tempdir().unwrap();
    let tool = install_test_tool(
        config.path().join("inc-fixture"),
        &[1, 2, 3, -1],
        &["result"],
    );
    let authority = tempfile::tempdir().unwrap();

    // Set up project via runtime (local user channel) with hidden_count: 1 and gate it.
    let mut rt = ata_runtime::Runtime::init(
        project.path().to_path_buf(),
        ata_runtime::InitOptions {
            tool: ata_runtime::ToolSource::Installed("inc-fixture".into()),
            source: None,
            target: None,
            workspace: "migrated".into(),
            snapshot: true,
        },
        ata_runtime::RuntimeConfig {
            tool_roots: vec![config.path().to_path_buf()],
            allow_direct: false,
            key_dir: None,
            authority_dir: Some(authority.path().to_path_buf()),
            separate: false,
            check_budget: std::time::Duration::ZERO,
        },
    )
    .unwrap();
    rt.api().discover().unwrap();
    rt.api()
        .record(ata_types::api::RecordRequest {
            units: Some(vec!["inc".into()]),
        })
        .unwrap();
    let policy_text = ata_types::json::canonical_json(&json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "inc",
        "revision": 1,
        "hidden_count": 1
    }))
    .unwrap();
    let prop = rt
        .api()
        .propose_policy(ata_types::api::ProposePolicyRequest {
            unit: "inc".into(),
            policy: policy_text,
            reason: "hide one scenario".into(),
        })
        .unwrap();
    rt.api()
        .decide(ata_types::api::DecideRequest {
            proposal: prop.proposal.id.clone(),
            proposal_digest: prop.proposal.digest(),
            approve: true,
        })
        .unwrap();
    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        "def inc(x):\n    if x < 0:\n        raise ValueError('negative input')\n    return x + 1\n",
    )
    .unwrap();
    rt.gate_with_env("inc".into(), ata_types::api::GateEnvironment::Local)
        .unwrap();

    let gate_summary = rt
        .gate_summary(ata_types::independence::GateSummaryRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    let summary_json = ata_types::json::serde_json::to_value(&gate_summary.units[0]).unwrap();
    let arms = summary_json["components"]["arms"].as_array().unwrap();
    let hidden = arms.iter().find(|a| a["kind"] == "hidden").unwrap();
    assert_eq!(hidden["matched"], 1);
    assert_eq!(hidden["total"], 1);
    let summary_rendered = ata_types::json::canonical_json(&summary_json).unwrap();
    assert!(
        !summary_rendered.contains("scenario_id"),
        "{summary_rendered}"
    );
    assert!(
        !summary_rendered.contains("\"points\""),
        "{summary_rendered}"
    );

    let runtime_config = ata_runtime::RuntimeConfig {
        tool_roots: vec![config.path().to_path_buf()],
        allow_direct: false,
        key_dir: None,
        authority_dir: Some(authority.path().to_path_buf()),
        separate: false,
        check_budget: std::time::Duration::ZERO,
    };
    let mut client = Client::spawn(
        Command::new(mcp_bin())
            .arg("--project")
            .arg(project.path())
            .env("ATA_TOOL_PATH", &tool)
            .env("XDG_DATA_HOME", config.path())
            .env("ATA_AUTHORITY_DIR", authority.path()),
    );
    client.initialize("2025-06-18", "2025-06-18");

    let mcp_gate = client.tool("ata_gate", json!({"unit": "inc"}), false);
    assert_eq!(mcp_gate["passed"], true, "{mcp_gate}");
    assert_eq!(mcp_gate["cached"], true, "{mcp_gate}");
    assert_eq!(mcp_gate["runs"], 1, "{mcp_gate}");
    assert_independence_held(&mcp_gate);
    assert_eq!(mcp_gate["sealed"]["status"], "pass", "{mcp_gate}");
    assert!(
        mcp_gate["summary"]
            .as_str()
            .unwrap()
            .contains("Hidden results are not counted here."),
        "{mcp_gate}"
    );

    let mut agent_rt =
        ata_runtime::open_agent(project.path().to_path_buf(), runtime_config).unwrap();
    let expected_gate = ata_runtime::response::agent_gate(
        &ata_types::api::AgentKernelApi::agent_gate(
            &mut agent_rt,
            ata_types::api::UnitRequest { unit: "inc".into() },
        )
        .unwrap(),
    );
    assert_eq!(mcp_gate, expected_gate);

    let rendered = ata_types::json::canonical_json(&mcp_gate).unwrap();
    assert!(!rendered.contains("scenario_id"), "{rendered}");
    assert!(!rendered.contains("\"points\""), "{rendered}");
}

#[test]
fn mcp_record_and_gate_pass_every_independence_check_and_surface_human_handoffs() {
    let long_original = "\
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
    let clean_target = "\
# Independent reimplementation with different structure and identifiers.
def inc(x):
    if x < 0:
        raise ValueError('negative input')
    return x + 1
";
    let project = fake_project(long_original);
    let config_dir = tempfile::tempdir().unwrap();
    let tool = install_test_tool(
        config_dir.path().join("inc-fixture"),
        &[1, 2, 3, -1],
        &["result"],
    );
    let authority = tempfile::tempdir().unwrap();

    // 1. Before start, MCP returns no_session with requires_human + ata start next_command.
    let mut client = Client::spawn(
        Command::new(mcp_bin())
            .arg("--project")
            .arg(project.path())
            .env("ATA_TOOL_PATH", &tool)
            .env("XDG_DATA_HOME", config_dir.path())
            .env("ATA_AUTHORITY_DIR", authority.path()),
    );
    client.initialize("2025-11-25", "2025-11-25");

    let no_session = client.tool("ata_status", json!({}), true);
    assert_eq!(no_session["code"], "no_session");
    assert_eq!(no_session["requires_human"], true);
    assert_eq!(
        no_session["next_command"],
        "ata start --tool <TOOL> --workspace <DIR>"
    );

    // 2. Initialize via user channel, then discover, record, and gate via MCP.
    ata_runtime::Runtime::init(
        project.path().to_path_buf(),
        ata_runtime::InitOptions {
            tool: ata_runtime::ToolSource::Installed("inc-fixture".into()),
            source: None,
            target: None,
            workspace: "migrated".into(),
            snapshot: true,
        },
        ata_runtime::RuntimeConfig {
            tool_roots: vec![config_dir.path().to_path_buf()],
            allow_direct: false,
            key_dir: None,
            authority_dir: Some(authority.path().to_path_buf()),
            separate: false,
            check_budget: std::time::Duration::ZERO,
        },
    )
    .unwrap();

    client.tool("ata_discover", json!({}), false);
    client.tool("ata_record", json!({}), false);

    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(project.path().join("migrated/subject.py"), clean_target).unwrap();

    let gate = client.tool("ata_gate", json!({"unit": "inc"}), false);
    assert_eq!(gate["passed"], true, "{gate}");
    assert_independence_held(&gate);

    // 3. Hidden arm failure returns safe generic reason with zero hidden details.
    let mut user_rt = ata_runtime::open(
        project.path().to_path_buf(),
        ata_runtime::RuntimeConfig {
            tool_roots: vec![config_dir.path().to_path_buf()],
            allow_direct: false,
            key_dir: None,
            authority_dir: Some(authority.path().to_path_buf()),
            separate: false,
            check_budget: std::time::Duration::ZERO,
        },
    )
    .unwrap();
    let policy_text = ata_types::json::canonical_json(&json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "inc",
        "revision": 1,
        "hidden_count": 4
    }))
    .unwrap();
    let prop = user_rt
        .api()
        .propose_policy(ata_types::api::ProposePolicyRequest {
            unit: "inc".into(),
            policy: policy_text,
            reason: "hide all scenarios".into(),
        })
        .unwrap();
    user_rt
        .api()
        .decide(ata_types::api::DecideRequest {
            proposal: prop.proposal.id.clone(),
            proposal_digest: prop.proposal.digest(),
            approve: true,
        })
        .unwrap();
    drop(user_rt);

    fs::write(
        project.path().join("migrated/subject.py"),
        "def inc(x):\n    return x + 999\n",
    )
    .unwrap();
    let mut hidden_fail = client.tool("ata_gate", json!({"unit": "inc"}), false);
    assert_eq!(hidden_fail["passed"], false);
    assert!(
        hidden_fail["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "hidden verification failed"),
        "{hidden_fail}"
    );
    // The digits of a time can hold 999 by chance.
    for accepted in hidden_fail["decisions"]["accepted"].as_array_mut().unwrap() {
        accepted["at"].take();
    }
    let hidden_rendered = ata_types::json::canonical_json(&hidden_fail).unwrap();
    assert!(!hidden_rendered.contains("999"), "{hidden_rendered}");
    assert!(!hidden_rendered.contains("after-call"), "{hidden_rendered}");
    assert!(
        !hidden_rendered.contains("negative input"),
        "{hidden_rendered}"
    );

    // 4. A contract proposal hands nothing to the user: the agent goes on working.
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "inc",
        "revision": 1,
        "compare": {"key_order": true, "messages": false},
        "rules": {}
    });
    let proposed = client.tool(
        "ata_propose_contract",
        json!({
            "unit": "inc",
            "contract": contract.to_string(),
            "reason": "test review handoff",
        }),
        false,
    );
    assert_eq!(proposed["in_effect"], false, "{proposed}");
    assert!(proposed.get("requires_human").is_none(), "{proposed}");
    assert!(proposed.get("next_command").is_none(), "{proposed}");

    // 5. Removing local authority triggers unauthenticated_history with ata recover handoff.
    let empty_authority = tempfile::tempdir().unwrap();
    let mut unauth_client = Client::spawn(
        Command::new(mcp_bin())
            .arg("--project")
            .arg(project.path())
            .env("ATA_TOOL_PATH", &tool)
            .env("XDG_DATA_HOME", config_dir.path())
            .env("ATA_AUTHORITY_DIR", empty_authority.path()),
    );
    unauth_client.initialize("2025-11-25", "2025-11-25");

    let unauth_err = unauth_client.tool("ata_gate", json!({"unit": "inc"}), true);
    assert_eq!(unauth_err["code"], "unauthenticated_history");
    assert_eq!(unauth_err["requires_human"], true);
    assert_eq!(unauth_err["next_command"], "ata recover");

    let unauth_status = unauth_client.tool("ata_status", json!({"unit": "inc"}), false);
    assert_eq!(unauth_status["units"][0]["requires_human"], true);
    assert_eq!(unauth_status["units"][0]["next_command"], "ata recover");
}
