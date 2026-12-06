//! Exercise the real MCP binary over stdio, with the real fake plugin for the migration loop.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use ata_testkit::{fake_repo, install_fake_plugin};
use ata_types::json::canonical_json;
use serde_json::{Value as Json, json};

const BIN: &str = env!("CARGO_BIN_EXE_ata-mcp");
const UNITS: &str = include_str!("../../../conformance/protocol/units.json");
const PORT: &str = include_str!("../../../conformance/protocol/port.json");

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

#[test]
fn negotiates_supported_and_fallback_protocol_versions() {
    for (requested, expected) in [
        ("2025-06-18", "2025-06-18"),
        ("2025-11-25", "2025-11-25"),
        ("2024-11-05", "2025-11-25"),
    ] {
        let mut client = Client::spawn(&mut Command::new(BIN));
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
    let mut client = Client::spawn(&mut Command::new(BIN));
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

#[test]
fn migrates_through_proposal_but_never_approves_it() {
    let repo = fake_repo(UNITS);
    let environment = tempfile::tempdir().unwrap();
    let plugins = install_fake_plugin(environment.path().join("plugins"));
    let mut client = Client::spawn(
        Command::new(BIN)
            .arg("--repo")
            .arg(repo.path())
            .current_dir(environment.path())
            .env("ATA_PLUGIN_PATH", plugins)
            .env("XDG_DATA_HOME", environment.path().join("data")),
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
            "ata_discover",
            "ata_gate",
            "ata_init",
            "ata_propose",
            "ata_record",
            "ata_scaffold",
            "ata_status",
            "ata_verify",
        ]
    );

    let error = client.tool("ata_status", json!({}), true);
    assert_eq!(error["code"], "no_session");
    let init = client.tool(
        "ata_init",
        json!({
            "source":{"plugin":"fake", "role":"fake-src"},
            "target":{"plugin":"fake", "role":"fake-dst"},
            "out":"port",
        }),
        false,
    );
    assert_eq!(init["session"]["out"], "port");
    let discovery = client.tool("ata_discover", json!({}), false);
    assert_eq!(discovery["units"][0], "inc");
    let record = client.tool("ata_record", json!({}), false);
    assert_eq!(record["recorded"][0]["unit"], "inc");

    let scaffold = client.tool("ata_scaffold", json!({"unit":"inc"}), false);
    let target = repo
        .path()
        .join("port")
        .join(scaffold["files"][0].as_str().unwrap());
    assert!(target.is_file());
    let mut port: Json = serde_json::from_str(PORT).unwrap();
    port["table"][0]["observation"]["result"]["ok"] = json!(3);
    fs::write(target, canonical_json(&port).unwrap()).unwrap();

    let verify = client.tool("ata_verify", json!({"unit":"inc"}), false);
    let mismatch = &verify["report"]["points"][0];
    assert_eq!(mismatch["outcomes"][0]["status"], "mismatch");
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:0", "scope": "inc", "version": 1,
        "compare": {"key_order": true, "messages": false},
        "rules": {"changed": {
            "category": "must-change",
            "selector": {"scenario": mismatch["scenario_id"], "path": "after-call:$.result.ok"},
            "expected": {"result": {"ok": 3}}
        }}
    });
    let proposal = client.tool(
        "ata_propose",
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

    let gate = client.tool("ata_gate", json!({"unit":"inc"}), false);
    assert_eq!(gate["event"]["passed"], false);
    // The proposed contract has no authority until the user approves it locally.
    assert_eq!(gate["event"]["counts"]["mismatch"], 1);
    assert_eq!(
        gate["event"]["reasons"],
        json!(["mismatches outside the approved contract"])
    );
    let status = client.tool("ata_status", json!({"unit":"inc"}), false);
    assert_eq!(status["units"][0]["status"], "recorded");
}
