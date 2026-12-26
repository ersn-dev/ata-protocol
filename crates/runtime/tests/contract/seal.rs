//! Which recordings seal scenarios automatically, and what agents are told about additions.

use std::fs;

use ata_host::MANIFEST_FILE;
use ata_runtime::{DEFAULT_SEAL_BUDGET, RecordOptions, RecordRun, Runtime, open_agent, response};
use ata_types::{
    api::{
        AddInputsRequest, AgentKernelApi, DecideRequest, ProposalRequest, ProposeRemovalRequest,
        RecordRequest, StatusRequest, UnitInputs,
    },
    confidence::ConfidenceRequest,
    json::{canonical_json, parse_strict, serde_json::json},
    scenario::Scenario,
    state::Action,
};

use crate::{Fixture, TOOL, unit};

const SEAL_COUNT: usize = 3;

fn options() -> RecordOptions {
    RecordOptions {
        seal_count: SEAL_COUNT,
        seal_budget: DEFAULT_SEAL_BUDGET,
    }
}

fn record() -> RecordRequest {
    RecordRequest {
        units: Some(vec!["textkit".into()]),
    }
}

fn slugify(text: &str) -> Scenario {
    Scenario::from_body(json!({
        "steps": [{
            "action": "call",
            "input": {"$map": [["fn", "slugify"], ["args", [text]]]}
        }],
        "points": {
            "after-call": {
                "after_step": 0,
                "components": ["result", "args_after", "stdout", "x-kwargs-after"]
            }
        }
    }))
    .unwrap()
}

fn inputs(texts: &[&str]) -> AddInputsRequest {
    AddInputsRequest {
        units: vec![UnitInputs {
            unit: "textkit".into(),
            scenarios: texts.iter().map(|text| slugify(text)).collect(),
        }],
    }
}

/// Assert that the recording sealed its unit with the requested count.
fn assert_sealed(run: &RecordRun) {
    let [(sealed, Ok(report))] = run.seals.as_slice() else {
        panic!("expected one sealed unit: {run:?}");
    };
    assert_eq!(sealed, "textkit");
    assert_eq!(report.response.added, SEAL_COUNT as u64);
}

fn remaining(runtime: &mut Runtime) -> u64 {
    runtime.api().seal_info(unit("textkit")).unwrap().remaining
}

#[test]
fn additions_leave_the_sealed_pool_as_it_was() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let mut runtime = fixture.runtime();
    assert_sealed(&runtime.record_with_options(record(), options()).unwrap());

    let added = runtime.add_inputs(inputs(&["first added"])).unwrap();
    assert_eq!(added.units[0].added, 1);
    assert_eq!(remaining(&mut runtime), SEAL_COUNT as u64);

    // The same holds when `record` finds a new input in the pool.
    let pool = fixture.tools.join(TOOL).join("small.jsonl");
    let line = canonical_json(&slugify("from the pool").to_json()).unwrap();
    let grown = format!("{}\n{line}\n", fs::read_to_string(&pool).unwrap());
    fs::write(pool, grown).unwrap();
    let run = fixture
        .open()
        .record_with_options(record(), options())
        .unwrap();
    assert_eq!(run.response.recorded[0].added, Some(1));
    assert!(run.seals.is_empty(), "{run:?}");
    assert_eq!(remaining(&mut fixture.open()), SEAL_COUNT as u64);
}

#[test]
fn an_approved_replacement_seals_again() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let mut runtime = fixture.runtime();
    assert_sealed(&runtime.record_with_options(record(), options()).unwrap());

    let words = fixture.root.join("src/textkit/words.py");
    let original = fs::read_to_string(&words).unwrap();
    fs::write(words, format!("{original}\n# changed\n")).unwrap();
    let mut runtime = fixture.open();
    let staged = runtime.record_with_options(record(), options()).unwrap();
    assert!(staged.seals.is_empty(), "{staged:?}");
    let proposal = staged.response.pending[0].proposal.clone();
    let reviewed = runtime
        .api()
        .proposal(ProposalRequest {
            proposal: proposal.clone(),
        })
        .unwrap();
    runtime
        .api()
        .decide(DecideRequest {
            proposal,
            proposal_digest: reviewed.proposal_digest,
            approve: true,
        })
        .unwrap();

    assert_sealed(&runtime.record_with_options(record(), options()).unwrap());
    assert_eq!(remaining(&mut runtime), SEAL_COUNT as u64);
}

#[test]
fn a_unit_started_empty_has_no_sealed_scenarios_and_the_gate_says_so() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let directory = fixture.tools.join(TOOL);
    let path = directory.join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&path).unwrap()).unwrap();
    manifest["files"]["textkit-pool"] = json!("empty.jsonl");
    fs::write(directory.join("empty.jsonl"), "").unwrap();
    fs::write(path, canonical_json(&manifest).unwrap()).unwrap();

    let mut runtime = fixture.runtime();
    let run = runtime.record_with_options(record(), options()).unwrap();
    assert!(run.response.recorded.is_empty());
    assert_eq!(run.response.without_inputs, ["textkit"]);
    assert!(run.seals.is_empty(), "{:?}", run.seals);

    let added = runtime
        .add_inputs(inputs(&["Hello World", "a..b"]))
        .unwrap();
    assert_eq!(added.units[0].added, 2);
    assert_eq!(remaining(&mut runtime), 0);

    // The fixture's target is a copy of the original, so gate without the runtime's copy scan.
    let gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let confidence = runtime
        .confidence(ConfidenceRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    let sealed = &confidence.units[0].components.as_ref().unwrap().sealed;
    assert_eq!(
        (sealed.status.as_str(), sealed.batch_size),
        ("unavailable", 0)
    );
}

#[test]
fn agent_adds_inputs_and_proposes_removal_without_evidence_or_a_stop() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let mut runtime = fixture.runtime();
    runtime.record_with_options(record(), options()).unwrap();
    let recorded = runtime.api().baseline(unit("textkit")).unwrap().scenarios;
    drop(runtime);

    let mut agent = open_agent(fixture.root.clone(), fixture.config()).unwrap();
    let mut request = inputs(&["from the agent"]);
    request.units[0].scenarios.push(recorded[0].clone());
    let added = agent.agent_add_inputs(request).unwrap();
    // The digest of the new baseline and the sealed batch stay out of the answer.
    assert_eq!(
        response::agent_add_inputs(&added),
        json!({"units": [{"unit": "textkit", "added": 1, "known": 1}]})
    );

    let proposal = agent
        .agent_propose_removal(ProposeRemovalRequest {
            unit: "textkit".into(),
            scenario_ids: vec![recorded[0].scenario_id.clone()],
            reason: "not a real input".into(),
        })
        .unwrap();
    assert_eq!(proposal.action, Action::RemoveInputs);

    // Nothing waits for the decision.
    let more = agent.agent_add_inputs(inputs(&["still working"])).unwrap();
    assert_eq!(more[0].added, 1);
    assert_eq!(
        agent.agent_compare(unit("textkit")).unwrap().points.len(),
        5
    );
    let status = agent.agent_status(StatusRequest { unit: None }).unwrap();
    assert!(!status[0].requires_human, "{status:?}");
}
