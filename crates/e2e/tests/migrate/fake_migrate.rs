//! The migration loop using a draft tool and the fake launcher subprocess.

use std::{env, fs, num::NonZeroU32, path::PathBuf, process::Command};

use ata_runtime::{CommandAgent, launcher::McpLaunch, migrate::Orchestrator};
use ata_testkit::{INC_PROGRAM, fake_launcher_bin, fake_project, install_test_tool};
use ata_types::{
    api::{StatusRequest, UnitStatus},
    compare::Status,
    state::{Event, LogEvent},
};

const CHILD_AGENT: &str = "ATA_ORCHESTRATOR_E2E_AGENT";

#[test]
fn gates_failed_and_corrected_fake_targets() {
    // Only the isolated subprocess reads environment overrides. Other tests and the
    // user's tool installation and signing keys are untouched.
    if let Some(agent) = env::var_os(CHILD_AGENT) {
        exercise_runtime(agent.into());
        return;
    }
    let project = fake_project(INC_PROGRAM);
    let local = tempfile::tempdir().unwrap();
    let tool = install_test_tool(
        local.path().join("inc-fixture"),
        &[1, 10],
        &["result", "args_after", "stdout"],
    );
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "fake_migrate::gates_failed_and_corrected_fake_targets",
            "--nocapture",
        ])
        .current_dir(project.path())
        .env("ATA_TOOL_PATH", tool)
        .env("XDG_DATA_HOME", local.path().join("data"))
        .env(CHILD_AGENT, fake_launcher_bin())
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
    let runtime = ata_runtime::Runtime::init(
        root.clone(),
        ata_runtime::InitOptions {
            tool: ata_runtime::ToolSource::Installed("inc-fixture".into()),
            source: None,
            target: None,
            workspace: "migrated".into(),
            snapshot: true,
        },
        ata_runtime::RuntimeConfig::from_env(),
    )
    .unwrap();
    let workspace = runtime.session().workspace.clone();
    let mcp = || McpLaunch {
        command: vec![root.join("ata-mcp").to_str().unwrap().into()],
        env: Default::default(),
    };
    let mut wrong = Orchestrator::new(
        runtime.into_api(),
        Box::new(CommandAgent::new(
            root.clone(),
            vec![agent.clone().into(), "--wrong".into()],
            NonZeroU32::new(3).unwrap(),
            mcp(),
        )),
        workspace.clone(),
    );
    let failed = wrong.migrate_unit("inc".into(), 1).unwrap();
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

    let mut runtime =
        ata_runtime::open(root.clone(), ata_runtime::RuntimeConfig::from_env()).unwrap();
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
            NonZeroU32::new(3).unwrap(),
            mcp(),
        )),
        workspace,
    );
    let reports = correct.migrate_all(2).unwrap();
    let [passed] = reports.as_slice() else {
        panic!("expected the inc target")
    };
    assert!(passed.gate.passed, "{:?}", passed.gate.reasons);
    // 2 visible baseline points + 10 auto-sealed scenarios drawn during the passing gate.
    assert_eq!(passed.gate.counts["match"], 12);
    assert!(passed.gate.revealed_digest.is_some());
    assert_eq!(passed.gate.baseline_digest, failed.gate.baseline_digest);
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

    let status = ata_runtime::open(root, ata_runtime::RuntimeConfig::from_env())
        .unwrap()
        .api()
        .status(StatusRequest { unit: None })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Verified);
}
