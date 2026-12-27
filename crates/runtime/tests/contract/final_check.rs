//! Sealed inputs through the runtime: recording and adding make none, the gate makes and reveals
//! them, and what agents are told about additions.

use std::{collections::BTreeSet, fs, path::Path, time::Duration};

use ata_host::MANIFEST_FILE;
use ata_runtime::{Runtime, open, open_agent, response};
use ata_types::{
    api::{
        AddInputsRequest, AgentKernelApi, ProposeRemovalRequest, RecordRequest, StatusRequest,
        UnitInputs,
    },
    independence::GateSummaryRequest,
    json::{canonical_json, parse_strict, serde_json::json},
    scenario::Scenario,
    state::Action,
};

use crate::{Fixture, TARGET, TOOL, unit};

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

/// Make the original write one line to `log` for every call, with the function and its arguments.
fn log_calls(fixture: &Fixture, log: &Path) {
    let words = fixture.root.join("src/textkit/words.py");
    let source = fs::read_to_string(&words).unwrap();
    let wrapper = r#"
import functools


def _logged(function):
    @functools.wraps(function)
    def call(*args, **kwargs):
        with open(LOG, "a", encoding="utf-8") as log:
            log.write(ascii((function.__name__, args, kwargs)) + "\n")
        return function(*args, **kwargs)

    return call


slugify = _logged(slugify)
chunk = _logged(chunk)
"#;
    let path = json!(log.to_str().unwrap());
    fs::write(words, format!("{source}\nLOG = {path}\n{wrapper}")).unwrap();
}

/// The different calls that the original has answered.
fn calls(log: &Path) -> BTreeSet<String> {
    let text = fs::read_to_string(log).unwrap();
    text.lines().map(str::to_owned).collect()
}

/// Whether the kernel's private storage holds a file of sealed batches.
fn has_sealed_store(directory: &Path) -> bool {
    fs::read_dir(directory).unwrap().any(|entry| {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            has_sealed_store(&entry.path())
        } else {
            let name = entry.file_name();
            name.to_string_lossy().starts_with("sealed-batches-")
        }
    })
}

/// The number of sealed inputs that the latest gate of `textkit` ran and passed.
fn sealed_run(runtime: &mut Runtime) -> u64 {
    let summary = runtime
        .gate_summary(GateSummaryRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    let sealed = &summary.units[0].components.as_ref().unwrap().sealed;
    assert_eq!(sealed.status, "pass", "{sealed:?}");
    let in_batches: u64 = sealed.batches.iter().map(|batch| batch.count).sum();
    assert_eq!(in_batches, sealed.batch_size);
    sealed.batch_size
}

#[test]
fn recording_and_adding_run_only_the_given_inputs_and_seal_nothing() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let log = fixture.tools.with_file_name("calls.log");
    log_calls(&fixture, &log);
    let mut runtime = fixture.runtime();

    runtime.record(record()).unwrap();
    let recorded = calls(&log);
    assert_eq!(recorded.len(), 3, "{recorded:?}");

    runtime.add_inputs(inputs(&["first", "second"])).unwrap();
    let added = calls(&log);
    assert_eq!(added.len(), 5, "{added:?}");
    assert!(!has_sealed_store(&fixture.key));
}

#[test]
fn a_gate_makes_runs_and_reveals_sealed_inputs_on_both_channels() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    // The fixture's target is a copy of the original, which the copy scan would reject.
    let path = fixture.tools.join(TOOL).join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&path).unwrap()).unwrap();
    manifest["targets"][TARGET]["policy"] = json!({"copy_scan": {"enabled": false}});
    fs::write(path, canonical_json(&manifest).unwrap()).unwrap();
    // No time beyond the minimum, which keeps the test short.
    let mut config = fixture.config();
    config.check_budget = Duration::ZERO;
    fixture.runtime().record(record()).unwrap();

    let mut runtime = open(fixture.root.clone(), config.clone()).unwrap();
    runtime.begin_check();
    let gate = runtime.gate("textkit".into()).unwrap();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert!(gate.event.revealed_digest.is_some());
    assert!(sealed_run(&mut runtime) >= 30);
    assert!(has_sealed_store(&fixture.key));
    drop(runtime);

    let mut agent = open_agent(fixture.root.clone(), config).unwrap();
    let verdict = agent.agent_gate(unit("textkit")).unwrap();
    assert!(verdict.passed, "{:?}", verdict.reasons);
    let mut runtime = fixture.open();
    assert!(sealed_run(&mut runtime) >= 30);
}

#[test]
fn agent_adds_inputs_and_proposes_removal_without_evidence_or_a_stop() {
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let mut runtime = fixture.runtime();
    runtime.record(record()).unwrap();
    let recorded = runtime.api().baseline(unit("textkit")).unwrap().scenarios;
    drop(runtime);

    let mut agent = open_agent(fixture.root.clone(), fixture.config()).unwrap();
    let mut request = inputs(&["from the agent"]);
    request.units[0].scenarios.push(recorded[0].clone());
    let added = agent.agent_add_inputs(request).unwrap();
    // The digest of the new baseline stays out of the answer.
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
