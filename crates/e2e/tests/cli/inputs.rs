//! End-to-end tests for issue #162: adding inputs needs no approval, removing one or replacing a
//! recorded result needs the user, and no command waits for that decision.

use std::{
    fs,
    io::Write as _,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

use ata_runtime::{Runtime, RuntimeConfig};
use ata_testkit::{INC_PROGRAM, fake_project, install_test_tool, turn_sealed_inputs_off};
use ata_types::{
    api::{DecideRequest, ProposalRequest, SetModeRequest, UnitRequest},
    decisions::DecisionMode,
    json::{
        canonical_json, parse_strict,
        serde_json::{Value, json},
    },
    scenario::Scenario,
};
use tempfile::TempDir;

/// An enrolled `inc` project whose pool holds `inputs`.
struct Fixture {
    project: TempDir,
    config: TempDir,
    tool_dir: PathBuf,
}

impl Fixture {
    fn unstarted(original: &str, inputs: &[i64]) -> Self {
        let project = fake_project(original);
        let config = tempfile::tempdir().unwrap();
        let tool_dir = install_test_tool(config.path().join("inc-fixture"), inputs, &["result"]);
        turn_sealed_inputs_off(&tool_dir);
        Self {
            project,
            config,
            tool_dir,
        }
    }

    fn new(original: &str, inputs: &[i64], start_flags: &[&str]) -> Self {
        let fixture = Self::unstarted(original, inputs);
        let mut args = vec![
            "start",
            "--manifest",
            "inc-fixture",
            "--workspace",
            "migrated",
        ];
        args.extend(start_flags);
        fixture.json(&args, 0);
        fixture
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(ata_testkit::ata_bin());
        command
            .current_dir(self.project.path())
            .env("ATA_MANIFEST_PATH", &self.tool_dir)
            .env("ATA_AUTHORITY_DIR", self.config.path().join("authority"))
            .args(args);
        command
    }

    fn run(&self, args: &[&str], exit: i32) -> Output {
        check_exit(self.command(args).output().unwrap(), args, exit)
    }

    fn json(&self, args: &[&str], exit: i32) -> Value {
        let mut all = args.to_vec();
        all.push("--json");
        let output = self.run(&all, exit);
        let bytes = if output.stdout.is_empty() {
            &output.stderr
        } else {
            &output.stdout
        };
        parse_strict(std::str::from_utf8(bytes).unwrap().trim()).unwrap()
    }

    fn record_again(&self, exit: i32) -> Value {
        self.json(&["start", "--again"], exit)
    }

    fn add(&self, inputs: &[i64], exit: i32) -> Value {
        let bodies: String = inputs.iter().map(|&n| body_line(n)).collect();
        fs::write(self.project.path().join("bodies.jsonl"), bodies).unwrap();
        self.json(&["add", "bodies.jsonl", "--part", "inc"], exit)
    }

    fn write_target(&self, source: &str) {
        fs::create_dir_all(self.project.path().join("migrated")).unwrap();
        fs::write(self.project.path().join("migrated/subject.py"), source).unwrap();
    }

    fn baseline_digest(&self) -> String {
        let unit = "inc".to_owned();
        let set = self.user().api().baseline(UnitRequest { unit }).unwrap();
        set.digest()
    }

    /// The ids that `ata inputs` lists.
    fn input_ids(&self) -> Vec<String> {
        let reply = self.json(&["inputs", "inc"], 0);
        reply["units"][0]["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|input| input["scenario_id"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The one unit as `ata` alone answers about it.
    fn status(&self) -> Value {
        self.json(&[], 0)["units"][0].clone()
    }

    /// Run the final check and return the report of the unit.
    fn check(&self, passed: bool) -> Value {
        let reply = self.json(&["--final", "inc"], i32::from(!passed));
        let unit = reply["units"][0].clone();
        assert_eq!(unit["event"]["passed"], passed, "{reply}");
        unit
    }

    /// The user channel of the project, as an interactive command opens it.
    fn user(&self) -> Runtime {
        ata_runtime::open(
            self.project.path().to_path_buf(),
            RuntimeConfig {
                tool_roots: vec![self.config.path().to_path_buf()],
                allow_direct: false,
                key_dir: None,
                authority_dir: Some(self.config.path().join("authority")),
                separate: false,
                check_budget: std::time::Duration::ZERO,
            },
        )
        .unwrap()
    }

    /// Approve a proposal on the user channel.
    fn approve(&self, proposal: &str) {
        let mut runtime = self.user();
        let reviewed = runtime
            .api()
            .proposal(ProposalRequest {
                proposal: proposal.into(),
            })
            .unwrap();
        runtime
            .api()
            .decide(DecideRequest {
                proposal: proposal.into(),
                proposal_digest: reviewed.proposal_digest,
                approve: true,
            })
            .unwrap();
    }
}

fn check_exit(output: Output, args: &[&str], exit: i32) -> Output {
    assert_eq!(
        output.status.code(),
        Some(exit),
        "args={args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    output
}

/// Of `total` compared outputs, only the one of the input 2 differs.
fn assert_only_two_differs(report: &Value, total: u64) {
    assert_eq!(report["outputs_total"], total, "{report}");
    assert_eq!(report["outputs_matched"], total - 1, "{report}");
    let differences = report["differences"].as_array().unwrap();
    assert_eq!(differences.len(), 1, "{report}");
    assert_eq!(differences[0]["count"], 1, "{report}");
    let example = &differences[0]["example"];
    assert_eq!(example["expected"]["text"], "3", "{report}");
    assert_eq!(example["actual"]["text"], "0", "{report}");
}

fn body(n: i64) -> Value {
    json!({
        "steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [n]]]}}],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}},
    })
}

fn body_line(n: i64) -> String {
    format!("{}\n", canonical_json(&body(n)).unwrap())
}

fn id(n: i64) -> String {
    Scenario::from_body(body(n)).unwrap().scenario_id
}

const WRONG_FOR_TWO: &str = "def inc(n):\n    return 0 if n == 2 else n + 1\n";

#[test]
fn an_input_that_failed_a_check_keeps_failing_after_more_are_added() {
    let fixture = Fixture::new(INC_PROGRAM, &[1], &[]);
    fixture.add(&[2], 0);
    fixture.write_target(WRONG_FOR_TWO);
    assert_only_two_differs(&fixture.check(false), 2);

    fixture.add(&[3, 4], 0);
    assert_only_two_differs(&fixture.check(false), 4);

    fixture.write_target(INC_PROGRAM);
    assert_eq!(fixture.check(true)["outputs_matched"], 4);
}

#[test]
fn a_unit_without_inputs_gets_its_first_baseline_from_add_inputs() {
    let fixture = Fixture::unstarted(INC_PROGRAM, &[]);
    let output = fixture.run(
        &[
            "start",
            "--manifest",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        2,
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("inc: nothing is recorded yet"), "{text}");
    assert!(text.contains("Next: ata add FILE --part inc"), "{text}");
    let status = fixture.status();
    assert_eq!(status["state"], "not-checked", "{status}");
    assert_eq!(status["inputs"], 0, "{status}");

    let args = ["add", "-", "--part", "inc", "--json"];
    let mut child = fixture
        .command(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{}{}", body_line(1), body_line(2)).as_bytes())
        .unwrap();
    let output = check_exit(child.wait_with_output().unwrap(), &args, 0);
    let added = parse_strict(std::str::from_utf8(&output.stdout).unwrap().trim()).unwrap();
    assert_eq!(added["added"], 2, "{added}");

    assert_eq!(fixture.input_ids(), [id(1), id(2)]);
    fixture.write_target(INC_PROGRAM);
    assert_eq!(fixture.check(true)["outputs_total"], 2);
}

#[test]
fn only_an_approved_removal_takes_an_input_out() {
    // Without a snapshot the edited pool file is what every command reads.
    let fixture = Fixture::new(INC_PROGRAM, &[1, 2], &["--no-snapshot"]);
    fixture.write_target(INC_PROGRAM);
    fixture.check(true);
    let digest = fixture.baseline_digest();

    let pool = fixture.tool_dir.join("pool.jsonl");
    let full = fs::read_to_string(&pool).unwrap();
    let first = full.split_inclusive('\n').next().unwrap();
    fs::write(&pool, first).unwrap();
    let recorded = fixture.record_again(0);
    assert_eq!(
        recorded["recording"]["unchanged"],
        json!(["inc"]),
        "{recorded}"
    );
    assert_eq!(recorded["recording"]["pending"], json!([]), "{recorded}");
    assert_eq!(fixture.baseline_digest(), digest);
    fixture.write_target(WRONG_FOR_TWO);
    assert_only_two_differs(&fixture.check(false), 2);

    let removal = fixture.json(
        &["remove-inputs", "inc", &id(2), "--reason", "not wanted"],
        0,
    );
    assert_eq!(removal["proposal"]["action"], "remove-inputs", "{removal}");
    // Undecided: the input still counts, and the gate still runs.
    assert_eq!(fixture.baseline_digest(), digest);
    assert_only_two_differs(&fixture.check(false), 2);

    fixture.approve(removal["proposal"]["id"].as_str().unwrap());
    assert_eq!(fixture.input_ids(), [id(1)]);
    assert_eq!(fixture.check(true)["outputs_total"], 1);

    // A removed input stays removed although the pool lists it again.
    fs::write(&pool, full).unwrap();
    assert_eq!(
        fixture.record_again(0)["recording"]["unchanged"],
        json!(["inc"])
    );
    assert_eq!(fixture.input_ids(), [id(1)]);
}

#[test]
fn a_changed_original_keeps_the_baseline_until_it_is_restored() {
    let fixture = Fixture::new(INC_PROGRAM, &[1, 2], &[]);
    fixture.write_target(INC_PROGRAM);
    fixture.check(true);
    let digest = fixture.baseline_digest();

    let original = fixture.project.path().join("src/subject.py");
    fs::write(&original, "def inc(n):\n    return n + 5\n").unwrap();
    let recorded = fixture.record_again(2);
    assert_eq!(recorded["recording"]["recorded"], json!([]), "{recorded}");
    assert_eq!(
        recorded["recording"]["pending"][0]["unit"], "inc",
        "{recorded}"
    );
    assert_eq!(fixture.baseline_digest(), digest);

    // Work goes on against the old results; only the check cannot pass.
    let compared = fixture.json(&["diff", "inc"], 0);
    assert_eq!(compared["same"], 2, "{compared}");
    fixture.write_target(WRONG_FOR_TWO);
    let compared = fixture.json(&["diff", "inc"], 1);
    assert_eq!(compared["different"], 1, "{compared}");
    fixture.write_target(INC_PROGRAM);
    let checked = fixture.check(false);
    assert_eq!(checked["event"]["baseline_digest"], digest.as_str());

    let refused = fixture.add(&[3], 2);
    let message = refused["message"].as_str().unwrap();
    assert!(
        message.to_ascii_lowercase().contains("restore"),
        "{refused}"
    );
    assert_eq!(fixture.baseline_digest(), digest);

    fs::write(&original, INC_PROGRAM).unwrap();
    assert_eq!(fixture.add(&[3], 0)["added"], 1);
    assert_eq!(fixture.check(true)["outputs_total"], 3);
}

#[test]
fn an_input_with_unstable_output_is_refused_by_name() {
    let original =
        "import os\n\ndef inc(n):\n    return os.urandom(16).hex() if n == 7 else n + 1\n";
    let fixture = Fixture::new(original, &[1], &[]);
    let digest = fixture.baseline_digest();

    let refused = fixture.add(&[2, 7], 2);
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains(&id(7)), "{refused}");
    assert!(!message.contains(&id(2)), "{refused}");
    // All or nothing: the stable input of the same request is not published either.
    assert_eq!(fixture.baseline_digest(), digest);
    assert_eq!(fixture.input_ids(), [id(1)]);
}

/// Allows any result of `inc`.
fn propose_any_result(fixture: &Fixture) -> String {
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "inc",
        "revision": 1,
        "compare": {"key_order": true, "messages": true},
        "rules": {"any-result": {
            "category": "may-differ",
            "selector": {"path": "after-call:$.result.ok"},
        }},
    });
    fs::write(
        fixture.project.path().join("contract.json"),
        contract.to_string(),
    )
    .unwrap();
    let args = ["propose", "inc", "--contract", "contract.json"];
    let reply = fixture.json(&[&args[..], &["--reason", "new numbers"]].concat(), 0);
    reply["proposal"]["id"].as_str().unwrap().to_owned()
}

#[test]
fn a_migration_with_an_undecided_contract_reaches_a_report_without_any_decision() {
    let fixture = Fixture::new(INC_PROGRAM, &[1, 2], &[]);
    fixture.write_target(WRONG_FOR_TWO);
    let proposal = propose_any_result(&fixture);

    // The stricter rule still counts, and the report says what waits.
    let report = fixture.check(false);
    assert_eq!(report["end_state"], "waiting-for-decision", "{report}");
    assert_eq!(report["decisions"]["mode"], "ask", "{report}");
    assert_eq!(report["decisions"]["accepted"], json!([]), "{report}");
    assert_eq!(
        report["decisions"]["undecided"][0]["proposal"],
        proposal.as_str(),
        "{report}"
    );

    let text = String::from_utf8(fixture.run(&["--final", "inc"], 1).stdout).unwrap();
    let mode = text.find("decision mode: ask").expect(&text);
    let verdict = text.find("Failed.").expect(&text);
    let waiting = text.find(&proposal).expect(&text);
    assert!(mode < verdict && verdict < waiting, "{text}");
    fixture.write_target(INC_PROGRAM);
    fixture.check(true);
}

#[test]
fn what_a_mode_accepted_is_named_before_the_verdict() {
    let fixture = Fixture::new(INC_PROGRAM, &[1, 2], &[]);
    fixture.write_target(WRONG_FOR_TWO);
    fixture
        .user()
        .api()
        .set_mode(SetModeRequest {
            mode: DecisionMode::Auto,
        })
        .unwrap();
    let proposal = propose_any_result(&fixture);

    let text = String::from_utf8(fixture.run(&["--final", "inc"], 0).stdout).unwrap();
    let mode = text.find("decision mode: auto").expect(&text);
    let accepted = text
        .find(&format!("{proposal} rules change under auto"))
        .expect(&text);
    let verdict = text
        .find("1 difference was accepted by the agent (mode auto).")
        .expect(&text);
    assert!(mode < accepted && accepted < verdict, "{text}");

    let text = String::from_utf8(fixture.run(&[], 0).stdout).unwrap();
    assert!(text.contains("Decision mode: auto"), "{text}");
    assert!(text.contains("Accepted without the user:"), "{text}");
    assert!(
        text.contains(&format!("{proposal} rules change under auto")),
        "{text}"
    );
}

#[test]
fn a_review_surfaces_the_earlier_auto_must_change_expectation() {
    let fixture = Fixture::new(INC_PROGRAM, &[1, 2], &[]);
    let scenario_id = fixture.input_ids().remove(0);
    fixture
        .user()
        .api()
        .set_mode(SetModeRequest {
            mode: DecisionMode::Auto,
        })
        .unwrap();
    let rev1 = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "inc",
        "revision": 1,
        "compare": {"key_order": true, "messages": true},
        "rules": {
            "bad": {
                "category": "must-change",
                "selector": {"scenario": scenario_id, "path": "after-call:$.result.ok"},
                "expected": {"result": {"ok": 999999}}
            }
        }
    });
    let file = fixture.project.path().join("rev1.json");
    fs::write(&file, rev1.to_string()).unwrap();
    fixture.json(
        &[
            "propose",
            "inc",
            "--contract",
            file.to_str().unwrap(),
            "--reason",
            "auto change",
        ],
        0,
    );
    fixture
        .user()
        .api()
        .set_mode(SetModeRequest {
            mode: DecisionMode::Ask,
        })
        .unwrap();
    let mut rev2 = rev1;
    rev2["revision"] = json!(2);
    rev2["x-note"] = json!("tidy");
    let file2 = fixture.project.path().join("rev2.json");
    fs::write(&file2, rev2.to_string()).unwrap();
    let proposed = fixture.json(
        &[
            "propose",
            "inc",
            "--contract",
            file2.to_str().unwrap(),
            "--reason",
            "tidy",
        ],
        0,
    );
    let id = proposed["proposal"]["id"].as_str().unwrap();
    let proposal = id.to_owned();
    let reviewed = fixture.user().api().proposal(ProposalRequest { proposal });
    let shown = reviewed.unwrap().review.join("\n");
    assert!(
        shown.contains("accepted under auto") && shown.contains("999999"),
        "{shown}"
    );
}

#[test]
fn decide_refuses_without_a_terminal_and_records_nothing() {
    let fixture = Fixture::new(INC_PROGRAM, &[1], &[]);
    let proposal = propose_any_result(&fixture);
    for args in [
        &["decide"][..],
        &["decide", "--mode", "skip"],
        &["decide", &proposal, "--approve"],
    ] {
        let mut child = fixture
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // What a script would type does not count.
        let _ = child.stdin.take().unwrap().write_all(b"skip\napprove\n");
        let output = check_exit(child.wait_with_output().unwrap(), args, 2);
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(message.contains("terminal"), "{message}");
    }
    let status = fixture.status();
    assert_eq!(status["decisions"]["mode"], "ask", "{status}");
    assert_eq!(status["decisions"]["accepted"], json!([]), "{status}");
}
