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
        assert_eq!(discovered["idl"]["units"][0]["id"], "inc");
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
fn migrate_and_invalidate_evidence() {
    let fixture = Fixture::new();
    assert_eq!(fixture.json(&["status"], 2)["code"], "no_session");
    fixture.init();
    let port = fixture.scaffold();
    assert_eq!(
        fixture.json(&["verify", "unknown"], 2)["code"],
        "unknown_unit"
    );

    let mismatch = fixture.json(&["verify", "inc"], 1);
    let cases = mismatch["report"]["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 3);
    assert!(cases.iter().all(|case| case["status"] == "mismatch"));
    assert_eq!(cases[2]["diffs"][0]["kind"], "error_kind");

    fs::write(&port, PORT).unwrap();
    let comparison = fixture.json(&["verify", "inc"], 0);
    assert!(
        comparison["report"]["cases"]
            .as_array()
            .unwrap()
            .iter()
            .all(|case| case["status"] == "match")
    );
    let gate = fixture.json(&["gate", "inc"], 0);
    assert_eq!(gate["event"]["passed"], true);
    assert_eq!(gate["event"]["counts"]["matched"], 3);

    let status = fixture.ata().arg("status").output().unwrap();
    check_exit(&status, 0);
    assert!(
        String::from_utf8(status.stdout)
            .unwrap()
            .contains("verified")
    );
    fs::write(&port, PORT.replacen(r#""ok":2"#, r#""ok":8"#, 1)).unwrap();
    let status = fixture.json(&["status", "inc"], 0);
    assert_eq!(status["units"][0]["status"], "recorded");
    assert!(
        status["units"][0]["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason.as_str().unwrap().contains("target"))
    );

    // Isolate baseline tampering from the target change.
    fs::write(&port, PORT).unwrap();
    let trace_path = fs::read_dir(fixture.root().join(".ata/traces"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let trace = fs::read_to_string(&trace_path).unwrap();
    let edited = trace.replacen(r#""ok":2"#, r#""ok":8"#, 1);
    assert_ne!(trace, edited);
    fs::write(trace_path, edited).unwrap();
    let gate = fixture.json(&["gate", "inc"], 1);
    assert_eq!(gate["event"]["passed"], false);
    assert!(
        gate["event"]["reasons"][0]
            .as_str()
            .unwrap()
            .contains("does not match its audit event")
    );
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
    let case_id = verify["report"]["cases"][0]["case_id"].as_str().unwrap();
    let proposal = fixture.json(
        &[
            "propose",
            "inc",
            "--action",
            "accept",
            "--case-id",
            case_id,
            "--reason",
            "Intentional new value",
        ],
        0,
    );
    let id = proposal["proposal"]["id"].as_str().unwrap();
    let refused = fixture.json(&["decide", id, "--approve"], 2);
    assert_eq!(refused["code"], "invalid_request");
    assert!(refused["message"].as_str().unwrap().contains("terminals"));
    assert_eq!(
        fixture.json(&["gate", "inc"], 1)["event"]["counts"]["accepted"],
        0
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
    assert_eq!(gate["event"]["counts"]["accepted"], 1);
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
    assert_eq!(right["units"][0]["gate"]["counts"]["matched"], 3);
    assert_eq!(
        fixture.json(&["status"], 0)["units"][0]["status"],
        "verified"
    );
}
