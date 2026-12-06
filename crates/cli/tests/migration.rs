//! Exercise the CLI and embedded runtime against installed, separate fake processes.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use ata_testkit::{fake_agent_bin, fake_repo, install_fake_plugin};
use ata_types::{
    api::{DecideRequest, ProposalRequest},
    json::{canonical_json, parse_strict, serde_json::Value},
};
use tempfile::TempDir;

const SOURCE: &str = r#"{
  "units": [{
    "id": "inc",
    "params": [{"name":"n","type":{"type":"int","bits":32,"signed":true}}],
    "returns": {"type":"int","bits":32,"signed":true},
    "cases": [
      {"args":[1],"result":{"ok":2}},
      {"args":[2],"result":{"ok":3}},
      {"args":[-1],"result":{"error":{"kind":"x-negative","message":"negative input"}}}
    ]
  }]
}"#;
const PORT: &str = r#"{
  "unit": "inc",
  "table": [
    {"args":[1],"observation":{"result":{"ok":2}}},
    {"args":[2],"observation":{"result":{"ok":3}}},
    {"args":[-1],"observation":{"result":{"error":{"kind":"x-negative","message":"negative input"}}}}
  ]
}"#;

struct Fixture {
    repo: TempDir,
    config: TempDir,
    plugin_dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let repo = fake_repo(SOURCE);
        let config = tempfile::tempdir().unwrap();
        let plugin_dir = install_fake_plugin(config.path().join("fake"));
        Self {
            repo,
            config,
            plugin_dir,
        }
    }

    fn root(&self) -> &Path {
        self.repo.path()
    }

    fn command(&self, path: impl AsRef<Path>) -> Command {
        let mut command = Command::new(path.as_ref());
        command
            .current_dir(self.root())
            .env("ATA_PLUGIN_PATH", &self.plugin_dir)
            .env("XDG_DATA_HOME", self.config.path());
        command
    }

    fn ata(&self) -> Command {
        self.command(env!("CARGO_BIN_EXE_ata"))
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
                "init",
                "--source",
                "fake:fake-src",
                "--target",
                "fake:fake-dst",
                "--out",
                "port",
            ],
            0,
        );
        assert_eq!(response["session"]["out"], "port");
    }

    fn scaffold(&self) -> PathBuf {
        let discovered = self.json(&["discover"], 0);
        assert_eq!(discovered["units"][0], "inc");
        let recorded = self.json(&["record"], 0);
        assert_eq!(recorded["recorded"][0]["unit"], "inc");
        let response = self.json(&["scaffold", "inc"], 0);
        self.root()
            .join("port")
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
    for (source, target, out, detail) in [
        ("../fake:fake-src", "fake:fake-dst", "port", "source plugin"),
        (
            "not-installed:fake-src",
            "fake:../fake-dst",
            "port",
            "target role",
        ),
        (
            "fake:fake-src",
            "fake:fake-dst",
            "port/../other",
            "repository-relative",
        ),
        ("fake:fake-src", "fake:fake-dst", ".", "outside .ata"),
        (
            "fake:fake-src",
            "fake:fake-dst",
            ".ata/attestations",
            "outside .ata",
        ),
        (
            "fake:fake-src",
            "fake:fake-dst",
            "fake/units.json",
            "not a directory",
        ),
    ] {
        let error = fixture.json(
            &["init", "--source", source, "--target", target, "--out", out],
            2,
        );
        assert_eq!(error["code"], "invalid_request");
        assert!(
            error["message"].as_str().unwrap().contains(detail),
            "{error}"
        );
    }
    assert!(!fixture.root().join(".ata/session.json").exists());

    fixture.init();
    let path = fixture.root().join(".ata/session.json");
    let mut session = parse_strict(&fs::read_to_string(&path).unwrap()).unwrap();
    session["target"]["role"] = Value::from("../fake-dst");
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
            &[
                "init",
                "--source",
                "fake:fake-src",
                "--target",
                "fake:fake-dst",
                "--out",
                path,
            ],
            code,
        )
    };
    assert_eq!(init(".ata/work", 2)["code"], "invalid_request");
    symlink(outside.path(), root.join("outside")).unwrap();
    symlink(outside.path().join("missing"), root.join("dangling")).unwrap();
    symlink(root.join(".ata"), root.join("state")).unwrap();
    for out in ["outside/nested", "dangling/nested", "state/nested"] {
        assert_eq!(init(out, 2)["code"], "invalid_request");
    }
    fs::create_dir(root.join("inside")).unwrap();
    symlink(root.join("inside"), root.join("port")).unwrap();
    init("port/new/work", 0);
    fixture.json(&["discover"], 0);
    let scaffold = fixture.json(&["scaffold", "inc"], 0);
    let file = scaffold["files"][0].as_str().unwrap();
    assert!(root.join("inside/new/work").join(file).is_file());

    // A saved session may become invalid without changing session.json itself.
    fs::remove_file(root.join("port")).unwrap();
    symlink(outside.path(), root.join("port")).unwrap();
    assert_eq!(
        fixture.json(&["scaffold", "inc"], 2)["code"],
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
        let mut runtime = ata_runtime::open(PathBuf::from(".")).unwrap();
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
    let port = fixture.scaffold();
    fs::write(port, PORT.replacen(r#""ok":2"#, r#""ok":8"#, 1)).unwrap();
    let verify = fixture.json(&["verify", "inc"], 1);
    let point = &verify["report"]["points"][0];
    assert_eq!(point["outcomes"][0]["status"], "mismatch");
    let contract = ata_types::json::serde_json::json!({
        "schema": "urn:ata-protocol:schema:contract:0",
        "scope": "inc",
        "version": 1,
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
fn automatic_mode_retries_and_reports_the_gate() {
    let fixture = Fixture::new();
    fixture.init();
    let agent = fake_agent_bin();
    let wrong = fixture
        .ata()
        .args(["run", "inc", "--attempts", "2", "--json", "--"])
        .arg(&agent)
        .arg("--wrong")
        .output()
        .unwrap();
    check_exit(&wrong, 1);
    let wrong = read_json(&wrong.stdout);
    assert_eq!(wrong["units"][0]["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(wrong["units"][0]["gate"]["passed"], false);

    let right = fixture
        .ata()
        .args(["run", "--json", "--"])
        .arg(&agent)
        .output()
        .unwrap();
    check_exit(&right, 0);
    let right = read_json(&right.stdout);
    assert_eq!(right["units"][0]["gate"]["counts"]["match"], 3);
    assert_eq!(
        fixture.json(&["status"], 0)["units"][0]["status"],
        "verified"
    );
}
