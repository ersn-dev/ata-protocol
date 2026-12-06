//! The automatic loop using an installed fake plugin and the fake agent subprocess.

use std::{env, fs, path::PathBuf, process::Command, time::Duration};

use ata_orchestrator::{CommandAgent, Orchestrator};
use ata_testkit::{fake_agent_bin, fake_repo, install_fake_plugin};
use ata_types::{
    api::{InitRequest, StatusRequest, UnitStatus},
    compare::Status,
    json::{parse_strict, serde_json::json},
    state::{Event, LogEvent, RoleBinding},
};

const CHILD_AGENT: &str = "ATA_ORCHESTRATOR_E2E_AGENT";
const SOURCE: &str = include_str!("../../../conformance/protocol/units.json");

#[test]
fn gates_failed_and_corrected_fake_ports() {
    // Only the isolated subprocess reads environment overrides. Other tests and the
    // user's plugin installation and signing keys are untouched.
    if let Some(agent) = env::var_os(CHILD_AGENT) {
        exercise_runtime(agent.into());
        return;
    }
    let mut source = parse_strict(SOURCE).unwrap();
    source["units"][0]["cases"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "args": [10], "result": {"ok": 11}, "after": {"args": [10]},
            "channels": {"stdout": {"$bytes": ""}}
        }));
    let repo = fake_repo(source.to_string());
    let local = tempfile::tempdir().unwrap();
    let plugins = install_fake_plugin(local.path().join("plugins"));
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "gates_failed_and_corrected_fake_ports",
            "--nocapture",
        ])
        .current_dir(repo.path())
        .env("ATA_PLUGIN_PATH", plugins)
        .env("XDG_DATA_HOME", local.path().join("data"))
        .env(CHILD_AGENT, fake_agent_bin())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn exercise_runtime(agent: PathBuf) {
    let root = env::current_dir().unwrap();
    let runtime = ata_runtime::init(
        root.clone(),
        InitRequest {
            source: RoleBinding {
                plugin: "fake".into(),
                role: "fake-src".into(),
            },
            target: RoleBinding {
                plugin: "fake".into(),
                role: "fake-dst".into(),
            },
            out: "port".into(),
        },
    )
    .unwrap();
    let workspace = root.join(&runtime.session().out);
    let mut wrong = Orchestrator::new(
        runtime.into_api(),
        Box::new(CommandAgent::new(
            root.clone(),
            vec![agent.clone().into(), "--wrong".into()],
            Duration::from_secs(3),
        )),
        workspace.clone(),
    );
    let failed = wrong.port_unit("inc".into(), 1).unwrap();
    assert!(!failed.gate.passed);
    let [wrong_case, correct_case] = failed.comparison.points.as_slice() else {
        panic!("expected both baseline points")
    };
    assert_eq!(wrong_case.verdict(), Status::Mismatch);
    assert_eq!(correct_case.verdict(), Status::Match);
    let diff = &wrong_case.outcomes[0].differences[0];
    assert_eq!(diff.path, "after-call:$.result.ok");
    assert_eq!(diff.expected.as_deref(), Some("2"));
    assert_eq!(diff.actual.as_deref(), Some("null"));
    drop(wrong);

    let mut runtime = ata_runtime::open(root.clone()).unwrap();
    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Recorded);
    let mut correct = Orchestrator::new(
        runtime.into_api(),
        Box::new(CommandAgent::new(
            root.clone(),
            vec![agent.into()],
            Duration::from_secs(3),
        )),
        workspace,
    );
    let reports = correct.port_all(2).unwrap();
    let [passed] = reports.as_slice() else {
        panic!("expected the inc port")
    };
    assert!(passed.gate.passed, "{:?}", passed.gate.reasons);
    assert_eq!(passed.gate.counts["match"], 2);
    assert_eq!(passed.gate.baseline, failed.gate.baseline);
    drop(correct);

    let log = fs::read_to_string(root.join(".ata/log.jsonl")).unwrap();
    let mut gates = log
        .lines()
        .map(|line| line.parse::<LogEvent>().unwrap())
        .filter_map(|line| match line.event {
            Event::Gate(gate) => Some(gate),
            _ => None,
        });
    assert_eq!(gates.next(), Some(failed.gate));
    assert_eq!(gates.next().as_ref(), Some(&passed.gate));

    let status = ata_runtime::open(root)
        .unwrap()
        .api()
        .status(StatusRequest { unit: None })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Verified);
}
