//! How sealed inputs are made: what is kept, what is dropped and counted, and when it stops.

use std::{cell::RefCell, collections::BTreeSet, rc::Rc, thread, time::Duration};

use ata_runtime::{CheckBudget, InputMaker, MakeLimits};
use ata_types::{
    contract::Contract,
    json::serde_json::{Value as Json, json},
    scenario::{ExecutionReply, Failure, Observation, PointObservation, Scenario},
    sides::{
        DiscoveredUnit, MadeBatch, MadeFrom, MakeBatch, OriginalSide, SealedInputs as _, SideError,
        SideIdentity,
    },
};

const REVISION: &str = "original-1";

/// How long a slow original takes for one scenario, longer than [`SHORT`].
const PAUSE: Duration = Duration::from_millis(2);
const SHORT: Duration = Duration::from_millis(1);
const LONG: Duration = Duration::from_secs(3600);

/// What the fake original does with one scenario in run number `usize`, counted from 0.
type Answer = fn(&Scenario, usize) -> Reply;

enum Reply {
    Stdout(String),
    Failure,
    Nothing,
    Extra,
}

struct Fake {
    answer: Answer,
    /// Ids of every run, in order.
    runs: Rc<RefCell<Vec<Vec<String>>>>,
    revision: &'static str,
    /// The revision that each run reports; the last one repeats.
    run_revisions: &'static [&'static str],
    whole_runs_fail: bool,
    /// How long each scenario of a run takes.
    pause: Duration,
}

impl Fake {
    fn new(answer: Answer) -> Self {
        Self {
            answer,
            runs: Rc::default(),
            revision: REVISION,
            run_revisions: &[REVISION],
            whole_runs_fail: false,
            pause: Duration::ZERO,
        }
    }

    fn maker(self, budget: CheckBudget, limits: MakeLimits) -> InputMaker {
        InputMaker::new(Box::new(self), budget, limits)
    }
}

impl OriginalSide for Fake {
    fn identity_for(&self, _: &str) -> SideIdentity {
        unreachable!("making inputs needs no identity")
    }

    fn discover(&mut self) -> Result<Vec<DiscoveredUnit>, SideError> {
        unreachable!("making inputs discovers nothing")
    }

    fn revision(&mut self, _: String, _: String) -> Result<String, SideError> {
        Ok(self.revision.into())
    }

    fn pool(&mut self, _: String) -> Result<Vec<Scenario>, SideError> {
        unreachable!("making inputs reads no pool")
    }

    fn run_scenarios(
        &mut self,
        _: String,
        _: String,
        scenarios: Vec<Scenario>,
    ) -> Result<(String, ExecutionReply), SideError> {
        thread::sleep(self.pause * scenarios.len() as u32);
        let run = self.runs.borrow().len();
        let ids = scenarios.iter().map(|s| s.scenario_id.clone()).collect();
        self.runs.borrow_mut().push(ids);
        if self.whole_runs_fail {
            return Err(SideError {
                message: "crashed".into(),
            });
        }
        let mut reply = ExecutionReply::default();
        for scenario in scenarios {
            let id = scenario.scenario_id.clone();
            match (self.answer)(&scenario, run) {
                Reply::Stdout(text) => reply.observations.push(record(&id, "after", &text)),
                Reply::Failure => reply.failures.push(Failure {
                    scenario_id: id,
                    reason: "timeout".into(),
                }),
                Reply::Nothing => {}
                Reply::Extra => {
                    reply.observations.push(record(&id, "after", "same"));
                    reply.observations.push(record(&id, "undeclared", "same"));
                }
            }
        }
        let revision = self.run_revisions[run.min(self.run_revisions.len() - 1)];
        Ok((revision.into(), reply))
    }
}

fn record(id: &str, point: &str, stdout: &str) -> PointObservation {
    let observation = json!({"result": {"ok": 1}, "stdout": stdout});
    PointObservation::new(
        id.into(),
        point.into(),
        Observation::from_json(&observation).unwrap(),
    )
}

fn same(_: &Scenario, _: usize) -> Reply {
    Reply::Stdout("same".into())
}

fn changing(_: &Scenario, run: usize) -> Reply {
    Reply::Stdout(format!("run {run}"))
}

fn slow() -> Fake {
    Fake {
        pause: PAUSE,
        ..Fake::new(same)
    }
}

/// The last hex digit of the id decides, so that each kind of answer occurs.
fn mixed(scenario: &Scenario, run: usize) -> Reply {
    match scenario.scenario_id.as_bytes().last().unwrap() {
        b'0' => Reply::Failure,
        b'1' => Reply::Nothing,
        b'2' => Reply::Extra,
        b'3' if run % 2 == 1 => Reply::Failure,
        b'4'..=b'7' => changing(scenario, run),
        _ => same(scenario, run),
    }
}

fn input(function: &str, args: Json) -> Scenario {
    Scenario::from_body(json!({
        "steps": [{
            "action": "call",
            "input": {"$map": [["fn", function], ["args", args]]}
        }],
        "points": {"after": {"after_step": 0, "components": ["result", "stdout"]}}
    }))
    .unwrap()
}

fn request(inputs: Vec<Scenario>, minimum: u64) -> MakeBatch {
    MakeBatch {
        unit: "unit".into(),
        source: "source".into(),
        revision: REVISION.into(),
        made_from: MadeFrom::Start,
        inputs,
        known_ids: BTreeSet::new(),
        contract: Contract::implicit("unit"),
        minimum,
    }
}

/// A request whose input has practically endless variations.
fn text(minimum: u64) -> MakeBatch {
    request(vec![input("f", json!(["hello", 7]))], minimum)
}

/// Make one batch that stops at the minimum.
fn make(fake: Fake, request: MakeBatch) -> Result<MadeBatch, SideError> {
    fake.maker(CheckBudget::new(Duration::ZERO), MakeLimits::default())
        .make(request)
}

fn ids(batch: &MadeBatch) -> BTreeSet<String> {
    batch
        .entries
        .iter()
        .map(|entry| entry.scenario.scenario_id.clone())
        .collect()
}

/// A contract with one rule for `stdout` that names no scenario.
fn stdout_rule(category: &str) -> Contract {
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "unit",
        "revision": 1,
        "compare": {"key_order": true, "messages": true, "error_native": true},
        "rules": {"output": {"category": category, "selector": {"path": "after:$.stdout"}}}
    });
    Contract::from_json(&contract).unwrap()
}

#[test]
fn equal_answers_are_kept_up_to_the_minimum_when_the_budget_is_spent() {
    let batch = make(Fake::new(same), text(30)).unwrap();
    assert_eq!(ids(&batch).len(), 30);
    assert_eq!(batch.entries.len(), 30);
    assert_eq!((batch.failed, batch.changing), (0, 0));
    assert!(!batch.exhausted);
    for entry in batch.entries {
        entry.validate_and_canonicalize().unwrap();
    }
}

#[test]
fn failing_and_changing_answers_are_dropped_and_counted() {
    let fake = Fake::new(mixed);
    let runs = Rc::clone(&fake.runs);
    let batch = make(fake, text(30)).unwrap();
    assert_eq!(batch.entries.len(), 30);

    let tried: BTreeSet<String> = runs.borrow().iter().flatten().cloned().collect();
    let count = |digits: &str| {
        let ends = |id: &&String| digits.contains(id.chars().last().unwrap());
        tried.iter().filter(ends).count() as u64
    };
    assert_eq!(batch.failed, count("0123"));
    assert_eq!(batch.changing, count("4567"));
    assert!(ids(&batch).iter().all(|id| !id.ends_with(|c| c < '8')));
}

#[test]
fn an_excluded_location_may_change() {
    let mut request = text(30);
    request.contract = stdout_rule("excluded");
    let batch = make(Fake::new(changing), request).unwrap();
    assert_eq!((batch.entries.len(), batch.changing), (30, 0));
}

#[test]
fn a_value_checked_by_type_may_change() {
    let mut request = text(30);
    request.contract = stdout_rule("match-type");
    let batch = make(Fake::new(changing), request).unwrap();
    assert_eq!((batch.entries.len(), batch.changing), (30, 0));
}

#[test]
fn no_other_rule_lets_an_answer_change() {
    let mut request = text(2);
    request.contract = stdout_rule("may-differ");
    let batch = make(Fake::new(changing), request).unwrap();
    assert_eq!((batch.entries.len(), batch.changing), (0, 20));
}

#[test]
fn a_large_budget_reaches_the_maximum() {
    let mut maker = Fake::new(same).maker(CheckBudget::new(LONG), MakeLimits::default());
    assert_eq!(maker.make(text(30)).unwrap().entries.len(), 200);
    assert_eq!(maker.make(text(210)).unwrap().entries.len(), 210);
}

/// How many inputs beyond a minimum of 5 the maker keeps.
fn beyond_minimum(maker: &mut InputMaker) -> usize {
    maker.make(text(5)).unwrap().entries.len() - 5
}

#[test]
fn rounds_beyond_the_minimum_fit_into_the_budget() {
    // Two runs take at least 2 * PAUSE for each input, so a full round of 20 never fits.
    for fitting in [0, 10] {
        let budget = CheckBudget::new(PAUSE * 2 * fitting + SHORT);
        let mut maker = slow().maker(budget, MakeLimits::default());
        assert!(beyond_minimum(&mut maker) <= fitting as usize);
    }
}

#[test]
fn units_of_one_check_share_the_budget() {
    let budget = CheckBudget::new(PAUSE * 2 * 10);
    let mut first = slow().maker(budget.clone(), MakeLimits::default());
    let mut second = slow().maker(budget, MakeLimits::default());
    assert!(beyond_minimum(&mut first) + beyond_minimum(&mut second) <= 10);
}

#[test]
fn making_the_minimum_leaves_the_budget_alone() {
    // The minimum of the first unit alone takes longer than the whole budget.
    let budget = CheckBudget::new(PAUSE * 2 * 50);
    let only_minimum = MakeLimits {
        maximum: 50,
        ..MakeLimits::default()
    };
    let mut first = slow().maker(budget.clone(), only_minimum);
    let mut second = Fake::new(same).maker(budget, MakeLimits::default());
    assert_eq!(first.make(text(50)).unwrap().entries.len(), 50);
    assert!(beyond_minimum(&mut second) > 0);
}

#[test]
fn too_few_possible_inputs_are_all_made() {
    let batch = make(
        Fake::new(same),
        request(vec![input("f", json!([true, true]))], 30),
    )
    .unwrap();
    assert_eq!(batch.entries.len(), 2);
    assert!(batch.exhausted);
}

#[test]
fn inputs_that_cannot_be_varied_give_an_empty_exhausted_batch() {
    for inputs in [Vec::new(), vec![input("f", json!([]))]] {
        let fake = Fake::new(same);
        let runs = Rc::clone(&fake.runs);
        let batch = make(fake, request(inputs, 30)).unwrap();
        assert!(batch.entries.is_empty() && batch.exhausted);
        assert_eq!((batch.failed, batch.changing), (0, 0));
        assert!(runs.borrow().is_empty());
    }
}

#[test]
fn the_only_input_that_varies_is_found_among_many() {
    let mut inputs: Vec<Scenario> = (0..400)
        .map(|n| input(&format!("f{n}"), json!([])))
        .collect();
    inputs.push(input("f", json!([true])));
    let batch = make(Fake::new(same), request(inputs, 1)).unwrap();
    assert_eq!(batch.entries.len(), 1);
}

#[test]
fn input_maker_respects_fixed_marks_on_run_scenarios() {
    use std::collections::BTreeMap;

    use ata_host::multiply::RunMarks;
    use ata_types::value::{Data, Value};

    let seed = Scenario::from_body(json!({
        "steps": [{
            "action": "run",
            "input": {
                "$map": [
                    ["args", ["fixed-arg", "42"]]
                ]
            }
        }],
        "points": {"after": {"after_step": 0, "components": ["result", "stdout"]}}
    }))
    .unwrap();
    let mut marks = BTreeMap::new();
    marks.insert(
        seed.scenario_id.clone(),
        RunMarks {
            fixed_args: BTreeSet::from([0]),
            ..RunMarks::default()
        },
    );
    let mut maker = Fake::new(same)
        .maker(CheckBudget::new(Duration::ZERO), MakeLimits::default())
        .with_marks(marks);
    let batch = maker.make(request(vec![seed], 10)).unwrap();
    assert_eq!(batch.entries.len(), 10);
    for entry in &batch.entries {
        let val = Value::from_json(&entry.scenario.body["steps"][0]["input"]).unwrap();
        let Data::Map(entries) = val.data else {
            panic!("map");
        };
        let Data::List(args) = &entries[0].1.data else {
            panic!("args");
        };
        assert!(matches!(&args[0].data, Data::String(s) if s == "fixed-arg"));
        assert!(matches!(&args[1].data, Data::String(s) if s != "42"));
    }
}

#[test]
fn an_original_that_always_fails_ends_at_the_attempt_limit() {
    for whole_runs_fail in [true, false] {
        let mut fake = Fake::new(|_, _| Reply::Failure);
        fake.whole_runs_fail = whole_runs_fail;
        let batch = make(fake, text(5)).unwrap();
        assert!(batch.entries.is_empty() && !batch.exhausted);
        assert_eq!((batch.failed, batch.changing), (50, 0));
    }
}

#[test]
fn the_hard_stop_ends_a_batch_below_the_minimum() {
    let limits = MakeLimits {
        hard_stop: SHORT,
        ..MakeLimits::default()
    };
    let batch = slow()
        .maker(CheckBudget::new(LONG), limits)
        .make(text(30))
        .unwrap();
    assert!(batch.entries.len() < 30 && !batch.exhausted);
}

#[test]
fn a_changed_original_is_an_error() {
    let mut before = Fake::new(same);
    before.revision = "original-2";
    let mut first_run = Fake::new(same);
    first_run.run_revisions = &["original-2"];
    let mut second_run = Fake::new(same);
    second_run.run_revisions = &[REVISION, "original-2"];
    for fake in [before, first_run, second_run] {
        let err = make(fake, text(5)).unwrap_err();
        assert!(err.message.contains("original-2"), "{}", err.message);
    }
}

#[test]
fn known_inputs_are_not_made_again() {
    let request = request(vec![input("f", json!([true, true]))], 30);
    let all = ids(&make(Fake::new(same), request.clone()).unwrap());
    let known = all.first().unwrap().clone();
    let mut again = request;
    again.known_ids.insert(known.clone());
    let mut rest = ids(&make(Fake::new(same), again).unwrap());
    assert!(rest.insert(known), "a known input was made again");
    assert_eq!(rest, all);
}

#[test]
fn no_entry_carries_a_seed() {
    let batch = make(Fake::new(same), text(5)).unwrap();
    for entry in batch.entries {
        let provenance = entry.scenario.provenance.expect("provenance");
        assert!(!provenance.is_empty());
        assert!(provenance.iter().all(|record| record.seed.is_none()));
    }
}
