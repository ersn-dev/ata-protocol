//! End-to-end tests of the real `ata-mcp` binary.
//!
//! Exercises the MCP protocol over stdio: negotiation and framing, the seven tools and that each
//! answers like `ata --json`, what only the person can do, hidden inputs and project selection.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

use ata_runtime::{AGENT_RULES, RuntimeConfig};
use ata_testkit::{INC_PROGRAM, ata_bin, fake_project, install_test_tool, mcp_bin};
use ata_types::{
    api::{DecideRequest, ProposePolicyRequest},
    json::{
        canonical_json, parse_strict,
        serde_json::{self, Value as Json, json},
    },
};
use tempfile::TempDir;

const TOOLS: [&str; 7] = [
    "ata_add",
    "ata_diff",
    "ata_final",
    "ata_inputs",
    "ata_propose",
    "ata_start",
    "ata_status",
];

/// Words that no chance digest or time can hold.
const WORDS: [&str; 3] = ["alpha-kiwi", "bravo-lime", "charlie-fig"];

const OLD: &str = "import sys\nprint('got ' + sys.argv[1])\n";
const WRONG: &str = "import sys\nprint('saw ' + sys.argv[1])\n";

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
        let response = self.replies.recv_timeout(Duration::from_secs(60)).unwrap();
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
        let value = parse_strict(text).unwrap();
        assert_eq!(text, canonical_json(&value).unwrap());
        value
    }

    fn tools(&mut self) -> Vec<Json> {
        let list = self.request("tools/list", json!({}));
        list["result"]["tools"].as_array().unwrap().clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A project with an old and a new program, and the person's own folders.
struct Project {
    folder: TempDir,
    config: TempDir,
}

impl Project {
    fn new() -> Self {
        let project = Self {
            folder: tempfile::tempdir().unwrap(),
            config: tempfile::tempdir().unwrap(),
        };
        project.write("src/old.py", OLD);
        project.write("port/new.py", OLD);
        project
    }

    /// A project that `ata start` has set up with one input per word.
    fn started() -> Self {
        let project = Self::new();
        let lines: String = WORDS
            .iter()
            .map(|word| format!("{}\n", json!({"args":[word]})))
            .collect();
        project.write("inputs.jsonl", &lines);
        project.ata(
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
        project
    }

    fn path(&self) -> &Path {
        self.folder.path()
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn tool(&self) -> PathBuf {
        self.config.path().join("inc-fixture")
    }

    fn authority(&self) -> PathBuf {
        self.config.path().join("authority")
    }

    fn command(&self, binary: PathBuf, authority: &Path) -> Command {
        let mut command = Command::new(binary);
        command
            .current_dir(self.path())
            .env("XDG_DATA_HOME", self.config.path())
            .env("XDG_CONFIG_HOME", self.config.path())
            .env("ATA_MANIFEST_PATH", self.tool())
            .env("ATA_AUTHORITY_DIR", authority);
        command
    }

    /// The answer of `ata --json`, on stdout or, for an error, on stderr.
    fn ata(&self, args: &[&str], exit: i32) -> Json {
        let mut command = self.command(ata_bin(), &self.authority());
        let output = command.arg("--json").args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(exit), "{args:?}: {output:?}");
        let text = match output.stdout.is_empty() {
            true => output.stderr,
            false => output.stdout,
        };
        parse_strict(std::str::from_utf8(&text).unwrap().trim_end()).unwrap()
    }

    fn client_with_authority(&self, authority: &Path) -> Client {
        let mut command = self.command(mcp_bin(), authority);
        command.arg("--project").arg(self.path());
        let mut client = Client::spawn(&mut command);
        client.initialize("2025-11-25", "2025-11-25");
        client
    }

    fn client(&self) -> Client {
        self.client_with_authority(&self.authority())
    }

    /// The person approves a policy that hides one of the inputs of `unit`.
    fn hide_one_input(&self, unit: &str) {
        let mut runtime = ata_runtime::open(
            self.path().to_path_buf(),
            RuntimeConfig {
                tool_roots: vec![self.config.path().to_path_buf()],
                authority_dir: Some(self.authority()),
                ..RuntimeConfig::default()
            },
        )
        .unwrap();
        let policy = canonical_json(&json!({
            "schema": "urn:ata-protocol:schema:policy:1",
            "unit": unit,
            "revision": 1,
            "hidden_count": 1
        }))
        .unwrap();
        let proposed = runtime
            .api()
            .propose_policy(ProposePolicyRequest {
                unit: unit.into(),
                policy,
                reason: "hide one input".into(),
            })
            .unwrap();
        runtime
            .api()
            .decide(DecideRequest {
                proposal: proposed.proposal.id.clone(),
                proposal_digest: proposed.proposal.digest(),
                approve: true,
            })
            .unwrap();
    }
}

/// Leave out what differs between two runs or two copies of a project.
fn without_run_details(mut value: Json) -> Json {
    match &mut value {
        Json::Object(members) => {
            for name in ["at", "created_at", "project_id", "root", "tool_use"] {
                members.remove(name);
            }
            for member in members.values_mut() {
                *member = without_run_details(member.take());
            }
        }
        Json::Array(items) => {
            for item in items {
                *item = without_run_details(item.take());
            }
        }
        _ => {}
    }
    value
}

fn assert_same(mcp: Json, cli: Json) {
    assert_eq!(without_run_details(mcp), without_run_details(cli));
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

#[test]
fn handles_unterminated_and_truncated_final_lines_at_eof() {
    let replies = |input: &str| {
        let mut child = Command::new(mcp_bin())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect::<Vec<Json>>()
    };
    // A complete last request without a newline is answered.
    let complete = format!(
        "{}\n{}",
        json!({"jsonrpc":"2.0", "id":1, "method":"ping"}),
        json!({"jsonrpc":"2.0", "id":2, "method":"ping"}),
    );
    let answered = replies(&complete);
    assert_eq!(answered.len(), 2, "{answered:?}");
    assert_eq!(answered[1]["id"], 2);
    // A truncated one is a parse error.
    let truncated = replies(r#"{"jsonrpc":"2.0","id":1,"method":"pi"#);
    assert_eq!(truncated.len(), 1, "{truncated:?}");
    assert_eq!(truncated[0]["id"], Json::Null);
    assert_eq!(truncated[0]["error"]["code"], -32700);
}

#[test]
fn there_are_seven_tools_and_none_does_what_only_the_person_may() {
    let project = Project::started();
    let mut client = project.client();
    let tools = client.tools();
    let mut names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(names, TOOLS);

    for name in [
        "ata_decide",
        "ata_recover",
        "ata_mode",
        "ata_snapshot",
        "ata_show_hidden",
        "ata_init",
    ] {
        let denied = client.request("tools/call", json!({"name":name, "arguments":{}}));
        assert_eq!(denied["error"]["code"], -32602, "{denied}");
    }
    // No argument of a tool stands for one of these either.
    for (tool, argument) in [
        ("ata_propose", "policy"),
        ("ata_propose", "approve"),
        ("ata_propose", "mode"),
        ("ata_start", "mode"),
        ("ata_start", "no_snapshot"),
        ("ata_final", "mode"),
        ("ata_inputs", "show_hidden"),
    ] {
        let mut arguments = json!({argument: true});
        if tool == "ata_propose" {
            arguments["unit"] = json!("main");
            arguments["reason"] = json!("try it");
            arguments["remove"] = json!(["x"]);
        }
        let refused = client.tool(tool, arguments, true);
        assert_eq!(refused["code"], "invalid_request", "{tool} {argument}");
        assert!(refused["message"].as_str().unwrap().contains(argument));
    }
    for (name, arguments) in [
        ("ata_propose", json!({"unit":"main", "reason":"nothing"})),
        ("ata_propose", json!({"unit":"main", "remove":["x"]})),
        ("ata_add", json!({})),
    ] {
        let refused = client.tool(name, arguments, true);
        assert_eq!(refused["code"], "invalid_request", "{refused}");
    }
}

#[test]
fn the_default_key_place_is_refused_as_an_authority_directory() {
    let project = Project::new();
    project.write("inputs.jsonl", "{\"args\":[\"a\"]}\n");
    // Set up with the key in its default place, under XDG_DATA_HOME.
    let output = project
        .command(ata_bin(), &project.authority())
        .env_remove("ATA_AUTHORITY_DIR")
        .args(["start", "--old", "python3 src/old.py"])
        .args(["--new", "python3 port/new.py", "--inputs", "inputs.jsonl"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let mut client = project.client_with_authority(&project.config.path().join("ata"));
    let refused = client.tool("ata_status", json!({}), true);
    assert_eq!(refused["code"], "invalid_request", "{refused}");
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("ATA_AUTHORITY_DIR unset"), "{refused}");
}

#[test]
fn start_status_diff_inputs_and_final_answer_like_the_command_line() {
    let cli = Project::new();
    let mcp = Project::new();
    let mut client = mcp.client();
    assert_same(client.tool("ata_status", json!({}), false), cli.ata(&[], 0));

    cli.write(
        "inputs.jsonl",
        "{\"args\":[\"one\"]}\n{\"args\":[\"two\"]}\n",
    );
    let started = client.tool(
        "ata_start",
        json!({
            "old":"python3 src/old.py",
            "new":"python3 port/new.py",
            "inputs":[{"args":["one"]}, {"args":["two"]}],
        }),
        false,
    );
    assert_same(
        started,
        cli.ata(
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
        ),
    );

    mcp.write("port/new.py", WRONG);
    let diff = client.tool("ata_diff", json!({}), false);
    assert_eq!(diff["given"], 2, "{diff}");
    assert_eq!(diff["made"], 100, "{diff}");
    assert_eq!(diff["different"], 102, "{diff}");
    assert_same(diff, mcp.ata(&["diff"], 1));
    assert_same(client.tool("ata_status", json!({}), false), mcp.ata(&[], 0));
    assert_same(
        client.tool("ata_inputs", json!({}), false),
        mcp.ata(&["inputs"], 0),
    );
    assert_same(
        client.tool("ata_inputs", json!({"unit":"nope"}), true),
        mcp.ata(&["inputs", "nope"], 2),
    );

    mcp.write("port/new.py", OLD);
    let first = client.tool("ata_final", json!({}), false);
    assert_eq!(first["end_state"], "done", "{first}");
    let again = client.tool("ata_final", json!({}), false);
    assert_same(again, mcp.ata(&["--final"], 0));
}

#[test]
fn add_and_propose_answer_like_the_command_line() {
    let cli = Project::started();
    let mcp = Project::started();
    let mut client = mcp.client();

    cli.write("more.jsonl", "{\"args\":[\"three\"]}\n");
    assert_same(
        client.tool("ata_add", json!({"inputs":[{"args":["three"]}]}), false),
        cli.ata(&["add", "more.jsonl"], 0),
    );
    assert_same(
        client.tool("ata_add", json!({"generator":"python3 src/old.py"}), false),
        cli.ata(&["add", "python3 src/old.py", "--as", "generator"], 0),
    );
    assert_same(
        client.tool(
            "ata_add",
            json!({"generator":"python3 src/old.py", "remove":true}),
            false,
        ),
        cli.ata(
            &["add", "python3 src/old.py", "--as", "generator", "--remove"],
            0,
        ),
    );

    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "main",
        "revision": 1,
        "compare": {"key_order": true, "messages": false},
        "rules": {}
    })
    .to_string();
    cli.write("contract.json", &contract);
    let proposed = client.tool(
        "ata_propose",
        json!({"unit":"main", "contract":contract, "reason":"messages differ"}),
        false,
    );
    // Nothing is decided: the proposal waits.
    assert_eq!(proposed.get("decision"), None, "{proposed}");
    assert_same(
        proposed,
        cli.ata(
            &[
                "propose",
                "main",
                "--contract",
                "contract.json",
                "--reason",
                "messages differ",
            ],
            0,
        ),
    );

    let inputs = client.tool("ata_inputs", json!({}), false);
    let id = inputs["units"][0]["inputs"][0]["scenario_id"]
        .as_str()
        .unwrap();
    let removal = client.tool(
        "ata_propose",
        json!({"unit":"main", "remove":[id], "reason":"not a real input"}),
        false,
    );
    assert_eq!(removal.get("decision"), None, "{removal}");
    assert_same(
        removal,
        cli.ata(
            &["remove-inputs", "main", id, "--reason", "not a real input"],
            0,
        ),
    );
    // It counts until the person approves.
    let after = client.tool("ata_inputs", json!({}), false);
    assert_eq!(after, inputs);
    let status = client.tool("ata_status", json!({}), false);
    let undecided = status["units"][0]["decisions"]["undecided"]
        .as_array()
        .unwrap();
    assert_eq!(undecided.len(), 2, "{status}");
    assert_eq!(status["mode"], "ask");
}

#[test]
fn under_ask_the_agent_cannot_force_a_second_run_and_cannot_recover() {
    let project = Project::started();
    let mut client = project.client();
    let first = client.tool("ata_final", json!({}), false);
    let forced = client.tool("ata_final", json!({"again":true}), false);
    let unit = &forced["units"][0];
    assert_eq!(unit["rerun_refused"], true, "{forced}");
    assert_eq!(unit["runs"], first["units"][0]["runs"], "{forced}");

    // The person's key is gone: only they can start a new trusted history.
    let empty = tempfile::tempdir().unwrap();
    let mut client = project.client_with_authority(empty.path());
    let status = client.tool("ata_status", json!({}), false);
    assert!(
        status["next"].as_str().unwrap().contains("ata recover"),
        "{status}"
    );
    for (name, arguments) in [
        ("ata_final", json!({})),
        ("ata_start", json!({})),
        ("ata_diff", json!({})),
        (
            "ata_propose",
            json!({"unit":"main", "remove":["x"], "reason":"try it"}),
        ),
    ] {
        let refused = client.tool(name, arguments, true);
        assert_eq!(refused["code"], "unauthenticated_history", "{refused}");
    }
}

/// Whether `text` holds `number` as a whole value: not within a longer number or a negated one.
fn holds(text: &str, number: i64) -> bool {
    let number = number.to_string();
    text.match_indices(&number).any(|(start, found)| {
        let before = text[..start].chars().next_back();
        let after = text[start + found.len()..].chars().next();
        !before.is_some_and(|c| c == '-' || c.is_ascii_alphanumeric())
            && !after.is_some_and(|c| c.is_ascii_alphanumeric())
    })
}

#[test]
fn no_tool_shows_a_hidden_input() {
    // Only inputs of a scenario pool can become hidden.
    const NUMBERS: [i64; 3] = [710_113, 820_227, 930_341];
    let project = Project {
        folder: fake_project(INC_PROGRAM),
        config: tempfile::tempdir().unwrap(),
    };
    install_test_tool(project.tool(), &NUMBERS, &["result"]);
    let mut client = project.client();
    client.tool(
        "ata_start",
        json!({"manifest":"inc-fixture", "workspace":"migrated"}),
        false,
    );
    project.hide_one_input("inc");
    project.write("migrated/subject.py", INC_PROGRAM);

    // Before the first final check draws the hidden one, none may be shown.
    for (name, is_error) in [("ata_inputs", false), ("ata_diff", true)] {
        let answer = client.tool(name, json!({}), is_error).to_string();
        for number in NUMBERS {
            assert!(!holds(&answer, number), "{name}: {answer}");
        }
    }

    let checked = client.tool("ata_final", json!({}), false);
    assert_eq!(checked["end_state"], "done", "{checked}");
    let inputs = client.tool("ata_inputs", json!({}), false);
    let shown = inputs.to_string();
    let hidden: Vec<_> = NUMBERS
        .iter()
        .filter(|number| !holds(&shown, **number))
        .collect();
    let [&hidden] = hidden[..] else {
        panic!("one input must be hidden: {inputs}");
    };

    project.write(
        "migrated/subject.py",
        &INC_PROGRAM.replace("n + 1", "n + 2"),
    );
    let answers = [
        checked,
        client.tool("ata_final", json!({}), false),
        client.tool("ata_status", json!({}), false),
        client.tool("ata_diff", json!({}), false),
        client.tool("ata_start", json!({}), false),
        client.tool(
            "ata_propose",
            json!({"unit":"inc", "remove":["sha256:0"], "reason":"try it"}),
            true,
        ),
    ];
    for answer in answers {
        let answer = answer.to_string();
        assert!(!holds(&answer, hidden), "{hidden}: {answer}");
    }
}

#[test]
fn serves_each_project_that_a_call_names() {
    let a = Project::started();
    let b = Project::new();
    let mut client = Client::spawn(&mut a.command(mcp_bin(), &a.authority()));
    client.initialize("2025-11-25", "2025-11-25");
    for tool in client.tools() {
        assert_eq!(
            tool["inputSchema"]["properties"]["project"]["type"],
            "string"
        );
    }
    let b_path = b.path().to_str().unwrap();
    let started = client.tool(
        "ata_start",
        json!({
            "project":b_path,
            "old":"python3 src/old.py",
            "new":"python3 port/new.py",
            "inputs":[{"args":["only-b"]}],
        }),
        false,
    );
    assert_eq!(started["created"], true, "{started}");

    // Without `project` the working directory counts, and each keeps its own inputs.
    let in_a = client.tool("ata_inputs", json!({}), false).to_string();
    assert!(
        in_a.contains(WORDS[0]) && !in_a.contains("only-b"),
        "{in_a}"
    );
    let in_b = client.tool("ata_inputs", json!({"project":b_path}), false);
    let in_b = in_b.to_string();
    assert!(
        in_b.contains("only-b") && !in_b.contains(WORDS[0]),
        "{in_b}"
    );
}

#[test]
fn a_named_folder_is_not_set_up_or_repeated_and_a_pinned_project_stays() {
    let project = Project::started();
    let around = tempfile::tempdir().unwrap();
    let empty = around.path().join("uninit-secret-name");
    fs::create_dir(&empty).unwrap();
    let mut dynamic = Client::spawn(&mut project.command(mcp_bin(), &project.authority()));
    dynamic.initialize("2025-11-25", "2025-11-25");

    let status = dynamic.tool("ata_status", json!({"project":empty.to_str()}), false);
    assert_eq!(status["session"], false, "{status}");
    for name in ["ata_diff", "ata_inputs", "ata_final"] {
        let refused = dynamic.tool(name, json!({"project":empty.to_str()}), true);
        assert_eq!(refused["code"], "no_session", "{refused}");
        assert!(!refused.to_string().contains("uninit-secret-name"));
    }
    assert!(!empty.join(".ata").exists());

    let missing = dynamic.tool(
        "ata_status",
        json!({"project":"../../ata-nonexistent-secret-target"}),
        true,
    );
    assert_eq!(missing["code"], "storage_failure");
    assert!(!missing.to_string().contains("secret-target"), "{missing}");
    let blank = dynamic.tool("ata_status", json!({"project":""}), true);
    assert_eq!(blank["code"], "invalid_request");

    let mut pinned = project.client();
    for tool in pinned.tools() {
        assert!(tool["inputSchema"]["properties"].get("project").is_none());
    }
    let refused = pinned.tool("ata_status", json!({"project":empty.to_str()}), true);
    assert_eq!(refused["code"], "invalid_request");
    let message = refused["message"].as_str().unwrap();
    assert!(
        !message.contains(project.path().to_str().unwrap()),
        "{message}"
    );
    assert!(!message.contains("uninit-secret-name"), "{message}");
}

#[test]
fn samples_given_through_mcp_are_left_out_of_the_unshared_files_hint() {
    let project = Project::new();
    let program = "\
import sys
# names both a sample file (samples/first.txt) and a data file (stock.json)
print(sys.stdin.read().strip())
";
    project.write("src/old.py", program);
    project.write("port/new.py", program);
    project.write("samples/first.txt", "hello\n");
    project.write("stock.json", "{\"apple\": 1}\n");

    let mut client = project.client();
    let started = client.tool(
        "ata_start",
        json!({
            "old": "python3 src/old.py",
            "new": "python3 port/new.py",
            "samples": "samples",
        }),
        false,
    );
    let warnings = started["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{started}");
    let warning = warnings[0].as_str().unwrap();
    assert!(warning.contains("do not get stock.json,"), "{warning}");
    assert!(!warning.contains("first.txt"), "{warning}");
    assert!(!warning.contains("samples"), "{warning}");

    let status = client.tool("ata_status", json!({}), false);
    let line = status["not_shared"].as_str().unwrap();
    assert!(line.contains("stock.json"), "{line}");
    assert!(!line.contains("first.txt"), "{line}");
    assert!(!line.contains("samples"), "{line}");
}
