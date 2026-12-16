//! End-to-end parity and human-handoff tests for `AgentRuntime` (MCP) and `GuardedKernel` (`ata migrate`).

use std::fs;

use ata_runtime::{InitOptions, RuntimeConfig, ToolSource};
use ata_testkit::{fake_project, install_test_tool};
use ata_types::{
    api::{
        AgentKernelApi, DecideRequest, ErrorCode, ProposePolicyRequest, RecordRequest,
        StatusRequest, UnitRequest,
    },
    confidence::{ConfidenceRequest, IndependenceVerdict},
    json::{canonical_json, serde_json::json},
};

const LONG_ORIGINAL_PROGRAM: &str = "\
# Original implementation long enough to trigger copy-scan fingerprinting.
def _validate_positive_or_zero(value):
    if value < 0:
        raise ValueError('negative input')
    return value

def _apply_increment_step(checked):
    step = 1
    result = checked + step
    return result

def inc(n):
    checked = _validate_positive_or_zero(n)
    return _apply_increment_step(checked)
";

const CLEAN_TARGET_PROGRAM: &str = "\
# Independent reimplementation with different structure and identifiers.
def inc(x):
    if x < 0:
        raise ValueError('negative input')
    return x + 1
";

fn setup_project() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    RuntimeConfig,
) {
    let project = fake_project(LONG_ORIGINAL_PROGRAM);
    let tools_root = tempfile::tempdir().unwrap();
    install_test_tool(
        tools_root.path().join("inc-fixture"),
        &[1, 2, 3, -1],
        &["result"],
    );
    let authority = tempfile::tempdir().unwrap();
    let config = RuntimeConfig {
        tool_roots: vec![tools_root.path().to_path_buf()],
        allow_direct: false,
        key_dir: None,
        authority_dir: Some(authority.path().to_path_buf()),
    };
    ata_runtime::init_with_config(
        project.path().to_path_buf(),
        InitOptions {
            tool: ToolSource::Installed("inc-fixture".into()),
            source: None,
            target: None,
            workspace: "migrated".into(),
            snapshot: true,
        },
        config.clone(),
    )
    .unwrap();
    (project, tools_root, authority, config)
}

#[test]
fn agent_runtime_record_and_gate_achieves_independent_verdict_yes() {
    let (project, _tools, _auth, config) = setup_project();
    let mut agent =
        ata_runtime::open_agent_with_config(project.path().to_path_buf(), config).unwrap();

    agent.agent_discover().unwrap();
    let rec = agent.agent_record(RecordRequest { units: None }).unwrap();
    assert_eq!(rec.recorded, vec!["inc"]);
    assert!(rec.pending.is_empty());

    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        CLEAN_TARGET_PROGRAM,
    )
    .unwrap();

    let gate = agent
        .agent_gate(UnitRequest { unit: "inc".into() })
        .unwrap();
    assert!(gate.passed, "expected gate pass: {gate:?}");
    assert!(gate.reasons.is_empty());
    assert!(!gate.requires_human);
    assert!(gate.next_command.is_none());

    let conf = agent
        .agent_confidence(ConfidenceRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert_eq!(conf.units.len(), 1);
    assert_eq!(
        conf.units[0].ran_independently,
        IndependenceVerdict::Yes,
        "confidence summary: {:?}",
        conf.units[0]
    );
}

#[test]
fn guarded_kernel_record_and_gate_achieves_independent_verdict_yes() {
    let (project, _tools, _auth, config) = setup_project();
    let runtime = ata_runtime::open_with_config(project.path().to_path_buf(), config).unwrap();
    let mut api = runtime.into_api();

    api.discover().unwrap();
    let rec = api.record(RecordRequest { units: None }).unwrap();
    assert_eq!(rec.recorded.len(), 1);
    assert_eq!(rec.recorded[0].unit, "inc");

    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        CLEAN_TARGET_PROGRAM,
    )
    .unwrap();

    let gate = api.gate(UnitRequest { unit: "inc".into() }).unwrap();
    assert!(
        gate.event.passed,
        "expected gate pass: {:?}",
        gate.event.reasons
    );
    assert!(
        gate.event.revealed_digest.is_some(),
        "expected sealed scenarios to be drawn and revealed"
    );
    assert_eq!(
        gate.independence.verdict,
        IndependenceVerdict::Yes,
        "independence summary: {:?}",
        gate.independence
    );
}

#[test]
fn agent_runtime_copy_scan_failure_returns_safe_handoff_without_leaking_paths() {
    let (project, _tools, _auth, config) = setup_project();
    let mut agent =
        ata_runtime::open_agent_with_config(project.path().to_path_buf(), config).unwrap();

    agent.agent_discover().unwrap();
    agent.agent_record(RecordRequest { units: None }).unwrap();

    // Write an identical copy of the original source to trigger copy-scan failure.
    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        LONG_ORIGINAL_PROGRAM,
    )
    .unwrap();

    let gate = agent
        .agent_gate(UnitRequest { unit: "inc".into() })
        .unwrap();
    assert!(!gate.passed);
    assert!(gate.requires_human);
    assert_eq!(
        gate.next_command.as_deref(),
        Some(
            "ata propose inc --policy <POLICY_FILE> --reason \"allow justified copy_scan.ignore\""
        )
    );
    let gate_reasons = gate.reasons.join(" ");
    assert!(
        gate_reasons.contains("copy scan"),
        "expected copy scan reason: {gate:?}"
    );
    assert!(
        !gate_reasons.contains("src/subject.py")
            && !gate_reasons.contains("_validate_positive_or_zero"),
        "copy scan reason must not leak raw paths or code snippets: {gate:?}"
    );

    let statuses = agent
        .agent_status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert!(statuses[0].requires_human);
    assert_eq!(statuses[0].next_command, gate.next_command);
    let status_reasons = statuses[0].reasons.join(" ");
    assert!(
        !status_reasons.contains("src/subject.py")
            && !status_reasons.contains("_validate_positive_or_zero"),
        "status reasons must not leak raw paths or snippets: {:?}",
        statuses[0]
    );
}

#[test]
fn agent_runtime_exhausted_sealed_pool_and_stale_revision_return_human_handoffs() {
    let (project, _tools, _auth, config) = setup_project();
    let mut agent =
        ata_runtime::open_agent_with_config(project.path().to_path_buf(), config.clone()).unwrap();
    agent.agent_discover().unwrap();
    agent.agent_record(RecordRequest { units: None }).unwrap();

    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        CLEAN_TARGET_PROGRAM,
    )
    .unwrap();

    // 1. Approve a policy requiring more sealed scenarios than the auto-sealed pool contains.
    let mut user_rt =
        ata_runtime::open_with_config(project.path().to_path_buf(), config.clone()).unwrap();
    let policy_text = canonical_json(&json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "inc",
        "revision": 1,
        "sealed": { "batch_size": 500 }
    }))
    .unwrap();
    let prop = user_rt
        .api()
        .propose_policy(ProposePolicyRequest {
            unit: "inc".into(),
            policy: policy_text,
            reason: "require larger sealed batch".into(),
        })
        .unwrap();
    user_rt
        .api()
        .decide(DecideRequest {
            proposal: prop.proposal.id.clone(),
            proposal_digest: prop.proposal.digest(),
            approve: true,
        })
        .unwrap();
    drop(user_rt);

    let gate = agent
        .agent_gate(UnitRequest { unit: "inc".into() })
        .unwrap();
    assert!(!gate.passed);
    assert_eq!(gate.reasons, vec!["insufficient unspent sealed scenarios"]);
    assert!(gate.requires_human);
    assert_eq!(gate.next_command.as_deref(), Some("ata seal inc"));

    let statuses = agent
        .agent_status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert!(statuses[0].requires_human);
    assert_eq!(statuses[0].next_command.as_deref(), Some("ata seal inc"));
    assert!(
        statuses[0]
            .reasons
            .iter()
            .any(|r| r == "insufficient unspent sealed scenarios")
    );

    // 2. Mutate original source to make the original revision stale.
    fs::write(
        project.path().join("src/subject.py"),
        format!("{LONG_ORIGINAL_PROGRAM}\n# changed\n"),
    )
    .unwrap();
    let gate = agent
        .agent_gate(UnitRequest { unit: "inc".into() })
        .unwrap();
    assert!(!gate.passed);
    assert_eq!(gate.reasons, vec!["stale original revision"]);
    assert!(gate.requires_human);
    assert_eq!(gate.next_command.as_deref(), Some("ata record inc"));

    let statuses = agent
        .agent_status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert!(statuses[0].requires_human);
    assert_eq!(statuses[0].next_command.as_deref(), Some("ata record inc"));
    assert!(
        statuses[0]
            .reasons
            .iter()
            .any(|r| r == "stale original revision")
    );
}

#[test]
fn agent_runtime_record_auto_discovers_and_enforces_review_required_on_staged_gate() {
    let (project, _tools, _auth, config) = setup_project();
    let mut agent =
        ata_runtime::open_agent_with_config(project.path().to_path_buf(), config.clone()).unwrap();

    // Auto-discover + record + auto-seal directly after init without prior agent_discover.
    let rec = agent.agent_record(RecordRequest { units: None }).unwrap();
    assert_eq!(rec.recorded, vec!["inc"]);
    assert!(rec.pending.is_empty());

    fs::create_dir_all(project.path().join("migrated")).unwrap();
    fs::write(
        project.path().join("migrated/subject.py"),
        CLEAN_TARGET_PROGRAM,
    )
    .unwrap();

    // Create a pending proposal so the unit enters review.
    let mut user_rt =
        ata_runtime::open_with_config(project.path().to_path_buf(), config.clone()).unwrap();
    let policy_text = canonical_json(&json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "inc",
        "revision": 1,
        "sealed": { "batch_size": 10 }
    }))
    .unwrap();
    user_rt
        .api()
        .propose_policy(ProposePolicyRequest {
            unit: "inc".into(),
            policy: policy_text,
            reason: "enter review phase".into(),
        })
        .unwrap();
    drop(user_rt);

    // AgentRuntime::agent_gate must enforce ReviewRequired (with sanitized agent error)
    // and must not commit a gate event.
    let err = agent
        .agent_gate(UnitRequest { unit: "inc".into() })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ReviewRequired);
    assert!(
        err.message.contains("user decision"),
        "expected sanitized agent ReviewRequired message, got: {}",
        err.message
    );

    // AgentRuntime::agent_record must also enforce ReviewRequired while review is pending.
    let rec_err = agent
        .agent_record(RecordRequest {
            units: Some(vec!["inc".into()]),
        })
        .unwrap_err();
    assert_eq!(rec_err.code, ErrorCode::ReviewRequired);

    // GuardedKernel (Orchestrator) must equally enforce ReviewRequired on staged gate.
    let mut guarded = ata_runtime::open_with_config(project.path().to_path_buf(), config)
        .unwrap()
        .into_api();
    let guarded_err = guarded
        .gate(UnitRequest { unit: "inc".into() })
        .unwrap_err();
    assert_eq!(guarded_err.code, ErrorCode::ReviewRequired);

    // Confirm no gate event was committed while review was pending.
    let statuses = agent
        .agent_status(StatusRequest {
            unit: Some("inc".into()),
        })
        .unwrap();
    assert!(statuses[0].review);
    assert!(statuses[0].last_gate.is_none());
}
