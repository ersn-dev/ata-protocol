//! `ata start` and `ata add` with an original whose values change on every run: which rules they
//! propose, what they refuse, and how often the original runs.

use std::{fs, path::PathBuf};

use ata_host::{MANIFEST_FILE, store::FsStore};
use ata_runtime::{
    InitOptions, Runtime, RuntimeConfig, ToolSource,
    add::{AddRequest, Added, add},
    open, open_agent, response,
    start::{Inputs, StartFrom, StartRequest, start},
};
use ata_types::{
    api::{
        AgentKernelApi as _, ApiError, DecideRequest, GateEnvironment, ProposalRequest,
        ProposeContractRequest, ProposeRemovalRequest, SetModeRequest, StatusRequest, UnitRequest,
    },
    decisions::DecisionMode,
    json::{
        canonical_json, parse_strict,
        serde_json::{Value as Json, json},
    },
    policy::VerificationMode,
    scenario::Scenario,
    state::Store as _,
};

const OPERATION: &str = r#"
import json, sys
request = json.load(sys.stdin)
if request["operation"] == "discover":
    print(json.dumps({"ok": {"units": ["inc"]}}))
else:
    print(json.dumps({"ok": {"artifacts": {"port": "subject.py"}}}))
"#;

/// Every function gets the number of the run that it is in, one process for each run.
const PROGRAM: &str = r#"
import functools

def counted(function):
    @functools.wraps(function)
    def call(n):
        with open(LOG, "a+", encoding="utf-8") as log:
            log.write(f"{function.__name__} {n}\n")
            log.seek(0)
            run = log.read().count(f"{function.__name__} {n}\n")
        return function(n, run)
    return call

@counted
def stable(n, run):
    return {"n": n}

@counted
def token(n, run):
    return {"id": f"token-{run}", "n": n}

@counted
def moment(n, run):
    return {"at": run / 7, "n": n}

@counted
def grows(n, run):
    return {"id": f"token-{run}", "items": [0] * run}

@counted
def retypes(n, run):
    return {"id": f"token-{run}", "kind": run if run % 2 else str(run)}

@counted
def fails(n, run):
    raise ValueError(f"token-{run}")

@counted
def prints(n, run):
    print(f"token-{run}")
    return {"id": f"token-{run}"}

@counted
def respond(n, run):
    return {"status": 200 if run % 2 else 503, "headers": {}, "body": "same"}

@counted
def answer(n, run):
    return {"status": 200, "headers": {}, "body": f"token-{run}"}

@counted
def fields(n, run):
    return {"status": 200, "headers": {"x-id": f"token-{run}"}, "body": {"id": f"token-{run}"}}

@counted
def report(n, run):
    return {"status": f"token-{run}", "body": "same"}

@counted
def group(n, run):
    return {"tags": set(range(run))}

@counted
def plain(n, run):
    return f"token-{run}"

@counted
def writes(n, run):
    return {"logs/a.log": f"token-{run}".encode(), "logs/b.json": {"id": f"token-{run}"}}

@counted
def late(n, run):
    return {"id": f"token-{run}", "slow": max(run, 5)}

@counted
def later(n, run):
    return {name: max(run, 1 + 4 * index) for index, name in enumerate("abcde")}
"#;

const ID: &str = "end:$.result.ok{\"id\"}";
const AT: &str = "end:$.result.ok{\"at\"}";
const STDERR: &str = "end:$.stderr";
const LOG_FILE: &str = "end:$.changed_files{\"logs/a.log\"}";

struct Project {
    temp: tempfile::TempDir,
}

fn call(function: &str, n: i64) -> String {
    let components = match function {
        "prints" => &["result", "stdout"][..],
        "writes" => &["changed_files"],
        _ => &["result", "stderr", "changed_files"],
    };
    let scenario = Scenario::from_body(json!({
        "steps": [{"action": "call", "input": {"$map": [["fn", function], ["args", [n]]]}}],
        "points": {"end": {"after_step": 0, "components": components}},
    }));
    canonical_json(&scenario.unwrap().body).unwrap()
}

impl Project {
    /// A project whose scenario pool calls each of `functions` once.
    fn new(functions: &[&str]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let project = Self { temp };
        ata_testkit::install_python_driver(&project.path("tool"));
        // The fixture driver observes neither of these two; what it says of them stays the same.
        let mut driver = fs::read_to_string(project.path("tool/driver.py")).unwrap();
        for (old, new) in [
            (
                r#""x-kwargs-after", "stdout")"#,
                r#""x-kwargs-after", "stdout", "stderr", "changed_files")"#,
            ),
            (
                "            if name == \"args_after\":\n",
                "            if name == \"changed_files\":\n                \
                 wrote = isinstance(outcome, dict) and \"logs/a.log\" in outcome\n                \
                 return codec.to_value(outcome if wrote else {\"logs/a.log\": \"x\"})\n            \
                 if name == \"args_after\":\n",
            ),
        ] {
            assert_eq!(driver.matches(old).count(), 1, "{old}");
            driver = driver.replace(old, new);
        }
        project.write("tool/driver.py", &driver);
        // A set becomes an extension value, whose content the type check does not look at.
        let codec = fs::read_to_string(project.path("tool/codecs/default.py")).unwrap();
        let old = "    def encode_other(self, obj, stack):\n";
        assert_eq!(codec.matches(old).count(), 1);
        let new = format!(
            "{old}        if isinstance(obj, set):\n            \
             return {{\"$x-python/set\": sorted(obj)}}\n"
        );
        project.write("tool/codecs/default.py", &codec.replace(old, &new));
        project.write("tool/operation.py", OPERATION);
        let pool: String = functions
            .iter()
            .map(|function| {
                let body = parse_strict(&call(function, 1)).unwrap();
                let scenario = Scenario::from_body(body).unwrap().to_json();
                canonical_json(&scenario).unwrap() + "\n"
            })
            .collect();
        project.write("tool/pool.jsonl", &pool);
        let log = json!(project.temp.path().join("runs.log").to_str().unwrap());
        project.write("src/subject.py", &format!("LOG = {log}\n{PROGRAM}"));
        project.write("migrated/subject.py", "");
        fs::create_dir(project.path("logs")).unwrap();

        let manifest = include_str!("../../../testkit/fixtures/inc/ata-manifest.json");
        let mut manifest = parse_strict(manifest).unwrap();
        for side in ["/sources/original", "/targets/target"] {
            manifest.pointer_mut(side).unwrap()["driver"]["slots"]["observations"] =
                json!(["result", "stdout", "stderr", "changed_files"]);
        }
        let text = canonical_json(&manifest).unwrap();
        project.write(&format!("tool/{MANIFEST_FILE}"), &text);
        project
    }

    fn path(&self, path: &str) -> PathBuf {
        self.temp.path().join("project").join(path)
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn config(&self) -> RuntimeConfig {
        RuntimeConfig {
            key_dir: Some(self.temp.path().join("keys")),
            ..RuntimeConfig::default()
        }
    }

    fn tool(&self) -> InitOptions {
        InitOptions {
            tool: ToolSource::Manifest(format!("tool/{MANIFEST_FILE}").into()),
            source: None,
            target: None,
            workspace: "migrated".into(),
            snapshot: true,
        }
    }

    /// `ata start` with `change` made to the request, as it answers with `--json`.
    fn start_with(&self, change: impl FnOnce(&mut StartRequest)) -> Result<Json, ApiError> {
        let mut request = StartRequest {
            from: StartFrom::Tool(self.tool()),
            inputs: Inputs::default(),
            ignore_files: Vec::new(),
            readers: Vec::new(),
            ignore_stderr: false,
            again: false,
            part: None,
        };
        change(&mut request);
        start(self.path(""), request, self.config()).map(|report| response::start(&report))
    }

    fn start(&self) -> Result<Json, ApiError> {
        self.start_with(|_| ())
    }

    fn add(&self, lines: &str) -> Result<Json, ApiError> {
        let request = AddRequest {
            part: None,
            what: Added::Inputs(lines.to_owned()),
            files: Vec::new(),
        };
        add(self.path(""), request, self.config()).map(|report| response::add(&report))
    }

    fn accept_at_once(&self) {
        let mode = DecisionMode::Auto;
        let mut runtime = self.open();
        runtime.api().set_mode(SetModeRequest { mode }).unwrap();
    }

    /// The id of the first recorded input.
    fn first_input(&self) -> String {
        let unit = "inc".into();
        let mut baseline = self.open().api().baseline(UnitRequest { unit }).unwrap();
        baseline.scenarios.remove(0).scenario_id
    }

    fn reason(&self, proposal: &str) -> String {
        let proposal = proposal.to_owned();
        let request = ProposalRequest { proposal };
        let found = self.open().api().proposal(request).unwrap();
        found.proposal.reason
    }

    fn open(&self) -> Runtime {
        open(self.path(""), self.config()).unwrap()
    }

    fn propose(&self, rules: Json) -> String {
        self.propose_with(rules, &[])
    }

    /// Propose `rules` with the inputs that have no recorded result.
    fn propose_with(&self, rules: Json, scenarios: &[Scenario]) -> String {
        let mut contract = json!({
            "schema": "urn:ata-protocol:schema:contract:1",
            "unit": "inc",
            "revision": 1,
            "compare": {"key_order": true, "messages": true, "error_native": true},
            "rules": rules,
        });
        if !scenarios.is_empty() {
            let scenarios: Vec<Json> = scenarios.iter().map(Scenario::to_json).collect();
            contract["new_requirement_scenarios"] = json!(scenarios);
        }
        let request = ProposeContractRequest {
            unit: "inc".into(),
            contract: contract.to_string(),
            reason: "test".into(),
        };
        let proposed = self.open().propose_contract(request).unwrap();
        proposed.proposal.id
    }

    fn decide(&self, proposal: &str, approve: bool) {
        let mut runtime = self.open();
        let proposal = proposal.to_owned();
        let request = ProposalRequest {
            proposal: proposal.clone(),
        };
        let reviewed = runtime.api().proposal(request).unwrap();
        let request = DecideRequest {
            proposal,
            proposal_digest: reviewed.proposal_digest,
            approve,
        };
        runtime.api().decide(request).unwrap();
    }

    /// The rules of a proposal as sorted `category path` lines.
    fn rules(&self, proposal: &str) -> Vec<String> {
        let proposal = proposal.to_owned();
        let request = ProposalRequest { proposal };
        let found = self.open().api().proposal(request).unwrap().proposal;
        let store = FsStore::with_key_dir(self.path(""), self.temp.path().join("keys"));
        let digest = found.contract_digest.unwrap();
        let text = store.lock().unwrap().object(digest).unwrap().unwrap();
        let contract = parse_strict(&text).unwrap();
        let rules = contract["rules"].as_object().unwrap().values();
        let mut rules: Vec<String> = rules
            .map(|rule| {
                let text = |value: &Json| value.as_str().unwrap().to_owned();
                format!(
                    "{} {}",
                    text(&rule["category"]),
                    text(&rule["selector"]["path"])
                )
            })
            .collect();
        rules.sort();
        rules
    }

    fn waiting(&self) -> Vec<String> {
        let waiting = self.open().waiting_proposals().unwrap();
        waiting.into_iter().map(|entry| entry.proposal).collect()
    }

    fn recorded(&self) -> usize {
        let unit = "inc".into();
        let baseline = self.open().api().baseline(UnitRequest { unit });
        baseline.map_or(0, |set| set.scenarios.len())
    }

    /// How often the original ran `function`.
    fn runs(&self, function: &str) -> usize {
        let log = fs::read_to_string(self.temp.path().join("runs.log")).unwrap_or_default();
        let lines = log.lines();
        lines.filter(|line| line.starts_with(function)).count()
    }
}

#[test]
fn a_value_that_changes_on_every_run_is_proposed_and_recorded() {
    let project = Project::new(&["token"]);
    let report = project.start().unwrap();
    let proposal = json!({
        "unit": "inc", "proposal": "p-1", "paths": [], "match_type": [ID], "opened": true,
    });
    assert_eq!(report["proposals"], json!([proposal]), "{report}");
    let warning = report["warnings"][0].as_str().unwrap();
    for part in [ID, "p-1", "type", "ata decide"] {
        assert!(warning.contains(part), "{warning}");
    }
    assert_eq!(project.rules("p-1"), [format!("match-type {ID}")]);
    assert_eq!((project.recorded(), project.runs("token")), (1, 6));

    // The same command again has nothing to record, and nothing to propose.
    let again = project.start().unwrap();
    assert_eq!(again["proposals"], json!([]), "{again}");
    assert_eq!(project.waiting(), ["p-1"]);

    // The rule that waits counts when the original is recorded again.
    project.start_with(|request| request.again = true).unwrap();
    assert_eq!(project.waiting(), ["p-1"]);
}

#[test]
fn a_program_that_answers_the_same_runs_only_as_often_as_a_recording_needs() {
    let project = Project::new(&["stable"]);
    let report = project.start().unwrap();
    assert_eq!(report["proposals"], json!([]), "{report}");
    let added = project.add(&call("stable", 2)).unwrap();
    assert!(added.get("proposals").is_none(), "{added}");
    assert_eq!((project.recorded(), project.runs("stable")), (2, 4));
}

#[test]
fn an_added_input_with_another_changing_value_keeps_the_rule_that_waits() {
    let project = Project::new(&["token"]);
    project.start().unwrap();
    // Only the new input may run: a recorded one can be hidden.
    let before = project.runs("token");
    let lines = [call("token", 1), call("moment", 1)].join("\n");
    let added = project.add(&lines).unwrap();
    assert_eq!(project.runs("token"), before);
    assert_eq!(
        (&added["added"], &added["known"]),
        (&json!(1), &json!(1)),
        "{added}"
    );
    assert_eq!(added["proposals"][0]["proposal"], "p-2", "{added}");
    assert_eq!(added["proposals"][0]["match_type"], json!([AT, ID]));
    let note = added["notes"][0].as_str().unwrap();
    assert!(note.contains(AT) && note.contains("p-2"), "{note}");
    let rules = [format!("match-type {AT}"), format!("match-type {ID}")];
    assert_eq!(project.rules("p-2"), rules);
    assert_eq!(project.recorded(), 2);

    // Approving the later one settles both.
    project.decide("p-2", true);
    assert!(project.waiting().is_empty());
}

#[test]
fn what_no_rule_can_cover_is_refused_with_its_path_and_no_value() {
    for (function, path) in [
        ("grows", "end:$.result.ok{\"items\"}"),
        ("retypes", "end:$.result.ok{\"kind\"}"),
        ("fails", "end:$.result.error.message"),
    ] {
        let project = Project::new(&[function]);
        let refused = project.start().unwrap_err().message;
        assert!(
            refused.contains("two runs on the original gave different results"),
            "{refused}"
        );
        assert!(refused.contains(path), "{refused}");
        assert!(!refused.contains("token-"), "{refused}");
        assert!(!refused.contains(ID), "{refused}");
        assert!(project.waiting().is_empty(), "{function}");
        assert_eq!((project.recorded(), project.runs(function)), (0, 4));
    }
}

#[test]
fn a_value_whose_type_says_nothing_is_never_proposed() {
    // `prints` and `writes` also change a field that a rule could cover.
    for (function, path) in [
        ("prints", "end:$.stdout"),
        ("plain", "end:$.result.ok"),
        ("writes", LOG_FILE),
        ("group", "end:$.result.ok{\"tags\"}"),
        // What the HTTP driver answers for a whole response.
        ("respond", "end:$.result.ok{\"status\"}"),
        ("answer", "end:$.result.ok{\"body\"}"),
    ] {
        for mode in [DecisionMode::Ask, DecisionMode::Auto] {
            let project = Project::new(&["stable"]);
            project.start().unwrap();
            let mut runtime = project.open();
            runtime.api().set_mode(SetModeRequest { mode }).unwrap();
            drop(runtime);
            let refused = project.add(&call(function, 1)).unwrap_err().message;
            assert!(refused.contains("gave different results"), "{refused}");
            assert!(refused.contains(path), "{refused}");
            assert!(!refused.contains("token-"), "{refused}");
            assert!(project.waiting().is_empty(), "{function}");
            let status = project.open().api().status(StatusRequest { unit: None });
            let unit = status.unwrap().units.remove(0);
            assert!(unit.decisions.accepted.is_empty(), "{function}");
            assert_eq!((project.recorded(), project.runs(function)), (1, 4));
        }
    }
}

#[test]
fn a_rejected_path_is_not_proposed_again() {
    let project = Project::new(&["stable"]);
    project.start().unwrap();
    project.add(&call("token", 1)).unwrap();
    project.decide("p-1", false);
    let refused = project.add(&call("token", 2)).unwrap_err().message;
    assert!(refused.contains("rejected"), "{refused}");
    assert!(refused.contains(ID), "{refused}");
    assert!(project.waiting().is_empty());

    // Another value is still proposed, and waits for the user since the rejection.
    let added = project.add(&call("moment", 1)).unwrap();
    assert_eq!(added["proposals"][0]["match_type"], json!([AT]), "{added}");
    assert_eq!(added["proposals"][0]["rejected_before"], "p-1", "{added}");
}

#[test]
fn option_rules_and_type_rules_stay_together_in_the_last_proposal() {
    let project = Project::new(&["token"]);
    let report = project
        .start_with(|request| request.ignore_stderr = true)
        .unwrap();
    // The proposal for the option came first; the one that waits last holds both rules.
    let both = [format!("excluded {STDERR}"), format!("match-type {ID}")];
    assert_eq!(project.rules("p-2"), both);
    let proposal = json!({
        "unit": "inc", "proposal": "p-2", "paths": [STDERR], "match_type": [ID], "opened": true,
    });
    assert_eq!(report["proposals"], json!([proposal]), "{report}");

    // A file that the recording showed first makes the check after it open one more.
    let project = Project::new(&["token"]);
    let report = project
        .start_with(|request| {
            request.ignore_stderr = true;
            request.ignore_files = vec!["logs".into()];
        })
        .unwrap();
    let last = report["proposals"].as_array().unwrap().last().unwrap();
    let last = last["proposal"].as_str().unwrap();
    let all = [
        format!("excluded {LOG_FILE}"),
        format!("excluded {STDERR}"),
        format!("match-type {ID}"),
    ];
    assert_eq!(project.rules(last), all, "{report}");
    assert_eq!(project.waiting().last().unwrap(), last);
}

#[test]
fn a_value_that_was_equal_by_chance_is_found_in_another_round() {
    let project = Project::new(&["late"]);
    let report = project.start().unwrap();
    let slow = "end:$.result.ok{\"slow\"}";
    assert_eq!(report["proposals"][0]["match_type"], json!([ID, slow]));
    assert_eq!(report["proposals"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!((project.recorded(), project.runs("late")), (1, 10));

    // One more value in each round: after the third the refusal stands.
    let project = Project::new(&["later"]);
    let refused = project.start().unwrap_err().message;
    assert!(refused.contains("gave different results"), "{refused}");
    assert!(refused.contains("p-3"), "{refused}");
    assert_eq!((project.recorded(), project.runs("later")), (0, 14));
}

#[test]
fn a_proposal_keeps_waiting_rules_and_replaces_only_permissions() {
    let project = Project::new(&["stable"]);
    project.start().unwrap();
    let id = project
        .open()
        .api()
        .baseline(UnitRequest { unit: "inc".into() });
    let id = &id.unwrap().scenarios[0].scenario_id;
    let n = "end:$.result.ok{\"n\"}";
    let expected = json!({"result": {"ok": {"$map": [["n", 9]]}}});
    project.propose(json!({
        "new-n": {
            "category": "must-change",
            "selector": {"scenario": id, "path": n},
            "expected": expected,
        },
        "loose-id": {"category": "may-differ", "selector": {"path": ID}},
    }));
    let added = project.add(&call("token", 1)).unwrap();
    let last = added["proposals"][0]["proposal"].as_str().unwrap();
    let rules = [format!("match-type {ID}"), format!("must-change {n}")];
    assert_eq!(project.rules(last), rules, "{added}");

    // Where the active contract demands a result, no permission can stand beside it.
    let project = Project::new(&["stable"]);
    project.start().unwrap();
    let whole = "end:$.result.ok";
    let demand = project.propose(json!({
        "new-n": {
            "category": "must-change",
            "selector": {"scenario": id, "path": whole},
            "expected": expected,
        },
    }));
    project.decide(&demand, true);
    let refused = project.add(&call("token", 1)).unwrap_err().message;
    assert!(refused.contains(ID), "{refused}");
    assert!(project.waiting().is_empty());
}

#[test]
fn a_waiting_requirement_is_kept_with_its_input_or_left_in_its_own_proposal() {
    // A rule for every input cannot stand beside a requirement for a whole point.
    for (point, is_kept) in [("other", true), ("end", false)] {
        let project = Project::new(&["stable"]);
        project.start().unwrap();
        let required = Scenario::from_body(json!({
            "steps": [{"action": "call", "input": {"$map": [["fn", "stable"], ["args", [9]]]}}],
            "points": {point: {"after_step": 0, "components": ["result"]}},
        }))
        .unwrap();
        let rules = json!({"new": {
            "category": "new-requirement",
            "selector": {"scenario": required.scenario_id, "path": format!("{point}:$")},
            "expected": {"result": {"ok": 9}},
        }});
        project.propose_with(rules, &[required]);
        let added = project.add(&call("token", 1)).unwrap();
        let mut rules = vec![format!("match-type {ID}")];
        rules.extend(is_kept.then(|| format!("new-requirement {point}:$")));
        assert_eq!(project.rules("p-2"), rules);
        assert_eq!(project.waiting(), ["p-1", "p-2"]);
        assert_eq!(project.recorded(), 2);
        let note = added["notes"][0].as_str().unwrap();
        for text in [note, &project.reason("p-2")] {
            assert_eq!(text.contains("leaves out rule new"), !is_kept, "{text}");
            assert_eq!(text.contains("makes p-1 stale"), !is_kept, "{text}");
        }
    }
}

#[test]
fn a_field_of_an_answer_is_proposed_and_so_is_a_status_of_another_shape() {
    for (function, paths) in [
        (
            "fields",
            &[
                "end:$.result.ok{\"body\"}{\"id\"}",
                "end:$.result.ok{\"headers\"}{\"x-id\"}",
            ][..],
        ),
        ("report", &["end:$.result.ok{\"status\"}"]),
    ] {
        let project = Project::new(&[function]);
        let report = project.start().unwrap();
        assert_eq!(report["proposals"][0]["match_type"], json!(paths));
    }
}

#[test]
fn a_wider_approved_permission_is_never_replaced() {
    for (path, is_wider) in [("end:$.result.ok", true), (ID, false)] {
        let project = Project::new(&["stable"]);
        project.start().unwrap();
        let loose = json!({"loose": {"category": "may-differ", "selector": {"path": path}}});
        let loose = project.propose(loose);
        project.decide(&loose, true);
        project.accept_at_once();
        let added = project.add(&call("token", 1));
        if is_wider {
            let refused = added.unwrap_err().message;
            for part in ["gave different results", ID, "loose", path] {
                assert!(refused.contains(part), "{refused}");
            }
            let unit = project.open().api().status(StatusRequest { unit: None });
            let accepted = unit.unwrap().units.remove(0).decisions.accepted;
            assert_eq!(accepted.len(), 1, "{accepted:?}");
        } else {
            added.unwrap();
            assert_eq!(project.rules("p-2"), [format!("match-type {ID}")]);
        }
    }
}

#[test]
fn a_waiting_rule_that_does_not_fit_is_named_and_stops_nothing() {
    let project = Project::new(&["stable"]);
    project.start().unwrap();
    project.propose(json!({"whole": {
        "category": "must-change",
        "selector": {"scenario": project.first_input(), "path": "end:$.result.ok"},
        "expected": {"result": {"ok": {"$map": [["n", 9]]}}},
    }}));
    let added = project.add(&call("token", 1)).unwrap();
    assert_eq!(project.rules("p-2"), [format!("match-type {ID}")]);
    let note = added["notes"][0].as_str().unwrap();
    for text in [note, &project.reason("p-2")] {
        for part in ["whole", "must-change end:$.result.ok", "makes p-1 stale"] {
            assert!(text.contains(part), "{text}");
        }
    }
    assert_eq!(project.waiting(), ["p-1", "p-2"]);

    // The next proposal names it as well, but not what it took over.
    let added = project.add(&call("moment", 1)).unwrap();
    let note = added["notes"][0].as_str().unwrap();
    assert!(note.contains("makes p-1 stale"), "{note}");
}

#[test]
fn ignoring_stderr_keeps_the_type_rules_that_wait() {
    let project = Project::new(&["token"]);
    project.start().unwrap();
    let mut runtime = project.open();
    let proposed = runtime.propose_ignore_stderr("inc", "wording").unwrap();
    drop(runtime);
    let id = proposed.proposal.id;
    let both = [format!("excluded {STDERR}"), format!("match-type {ID}")];
    assert_eq!(project.rules(&id), both);
    project.decide(&id, true);
    project.start_with(|request| request.again = true).unwrap();
}

#[test]
fn a_rule_for_an_input_that_was_removed_stops_no_proposal() {
    // Approved, and only waiting, when the input goes.
    for is_approved in [true, false] {
        let project = Project::new(&["stable"]);
        project.start().unwrap();
        project.add(&call("stable", 2)).unwrap();
        let gone = project.first_input();
        let rule = project.propose(json!({"one": {
            "category": "may-differ",
            "selector": {"scenario": gone, "path": "end:$.result.ok{\"n\"}"},
        }}));
        if is_approved {
            project.decide(&rule, true);
        }
        let removal = ProposeRemovalRequest {
            unit: "inc".into(),
            scenario_ids: vec![gone],
            reason: "test".into(),
        };
        let removal = project.open().api().propose_removal(removal).unwrap();
        project.decide(&removal.proposal.id, true);
        let added = project.add(&call("token", 1)).unwrap();
        let last = added["proposals"][0]["proposal"].as_str().unwrap();
        assert_eq!(project.rules(last), [format!("match-type {ID}")]);
    }
}

#[test]
fn a_waiting_exclusion_counts_before_a_type_rule_inside_it() {
    let type_rule = json!({"kind": {
        "category": "match-type",
        "selector": {"path": "end:$.result.ok{\"kind\"}"},
    }});
    let exclusion = json!({"all": {
        "category": "excluded",
        "selector": {"path": "end:$.result.ok"},
    }});
    for rules in [[&type_rule, &exclusion], [&exclusion, &type_rule]] {
        let project = Project::new(&["stable"]);
        project.start().unwrap();
        for rule in rules {
            project.propose(rule.clone());
        }
        project.add(&call("retypes", 1)).unwrap();
        // The original ran no more than for a recording, so ATA found nothing to look for.
        assert_eq!((project.recorded(), project.runs("retypes")), (2, 2));
    }
}

#[test]
fn a_refusal_says_what_became_of_earlier_proposals() {
    for mode in [DecisionMode::Ask, DecisionMode::Auto] {
        let project = Project::new(&["stable"]);
        project.start().unwrap();
        let mut runtime = project.open();
        runtime.api().set_mode(SetModeRequest { mode }).unwrap();
        drop(runtime);
        let refused = project.add(&call("later", 1)).unwrap_err().message;
        let is_in_force = mode == DecisionMode::Auto;
        assert_eq!(refused.contains("decision mode auto"), is_in_force);
        assert_eq!(refused.contains("waits for ata decide"), !is_in_force);
        // Only the last one waits, but each one that a mode accepted is in force.
        assert_eq!(refused.contains("p-1"), is_in_force, "{refused}");
        assert!(refused.contains("p-3"), "{refused}");
    }

    // The pool is recorded before the given inputs, by one command.
    let project = Project::new(&["token"]);
    let refused = project.start_with(|request| {
        request.inputs = Inputs::new(Vec::new(), Some(&call("plain", 1))).unwrap();
    });
    let refused = refused.unwrap_err().message;
    assert!(refused.contains("p-1") && refused.contains(ID), "{refused}");
}

#[test]
fn an_input_that_a_final_check_revealed_does_not_run_again() {
    let project = Project::new(&["stable"]);
    project.write(
        "migrated/subject.py",
        "def stable(n):\n    return {\"n\": n}\n",
    );
    project.start().unwrap();
    let mut runtime = project.open();
    let (env, mode) = (GateEnvironment::Local, VerificationMode::Default);
    let gate = runtime.gate_with_options("inc".into(), env, mode, false);
    assert!(gate.unwrap().event.revealed_digest.is_some());
    let unit = || UnitRequest { unit: "inc".into() };
    let recorded = runtime.api().baseline(unit()).unwrap().scenarios;
    drop(runtime);
    let mut agent = open_agent(project.path(""), project.config()).unwrap();
    let shown = agent.agent_inputs(unit()).unwrap().scenarios;
    drop(agent);
    let revealed = shown
        .iter()
        .find(|input| recorded.iter().all(|r| r.scenario_id != input.scenario_id))
        .unwrap();
    let before = project.runs("stable");
    let lines = [canonical_json(&revealed.body).unwrap(), call("token", 1)].join("\n");
    project.add(&lines).unwrap();
    assert_eq!(project.runs("stable"), before);
}

#[test]
fn a_decision_mode_that_accepts_at_once_is_reported() {
    let project = Project::new(&["stable"]);
    project.start().unwrap();
    project.accept_at_once();
    let added = project.add(&call("token", 1)).unwrap();
    assert_eq!(added["proposals"][0]["accepted_by"], "auto", "{added}");
    let note = added["notes"][0].as_str().unwrap();
    assert!(note.contains("auto") && note.contains("without the user"));
    assert!(project.waiting().is_empty());
}
