//! Unit tests for the JSON response shapes.

use std::collections::BTreeMap;

use ata_types::{
    api::{
        AgentGateResponse, AgentPendingUnit, AgentProposalSummary, AgentRecordResponse,
        AgentUnitState, ApiError, BaselineResponse, CompareResponse, DecideResponse,
        DiscoverResponse, ErrorCode, FilesResponse, GateResponse, PendingUnit, ProposalResponse,
        ProposeResponse, RecordResponse, RecordedUnit, RecoverResponse, StatusEntry,
        StatusResponse, UnitStatus,
    },
    compare::{CompareReport, Outcome as CompareOutcome, PointReport, Status as CompareStatus},
    contract::Category,
    state::{Action, Decision, GateEvent, Proposal, RecoveryReason, SESSION_SCHEMA, Session},
};
use serde_json::{Value, json};

use super::*;

fn parse_json(text: &str) -> Value {
    serde_json::from_str(text).expect("valid schema JSON")
}

fn api_validator() -> jsonschema::Validator {
    let schemas = [
        (
            "session",
            include_str!("../../../../schemas/session.schema.json"),
        ),
        ("head", include_str!("../../../../schemas/head.schema.json")),
        ("log", include_str!("../../../../schemas/log.schema.json")),
        (
            "value",
            include_str!("../../../../schemas/value.schema.json"),
        ),
        (
            "scenario",
            include_str!("../../../../schemas/scenario.schema.json"),
        ),
        (
            "evidence",
            include_str!("../../../../schemas/evidence.schema.json"),
        ),
    ];
    let mut registry = jsonschema::Registry::new();
    for (name, text) in schemas {
        registry = registry
            .add(
                format!("urn:ata-protocol:schema:{name}:0"),
                parse_json(text),
            )
            .unwrap();
    }
    let registry = registry.prepare().unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&parse_json(include_str!(
            "../../../../schemas/api.schema.json"
        )))
        .unwrap()
}

fn assert_valid_exchange(validator: &jsonschema::Validator, name: &str, exchange: Value) {
    let errors: Vec<_> = validator
        .iter_errors(&exchange)
        .map(|err| err.to_string())
        .collect();
    assert!(errors.is_empty(), "{name}: {errors:?}");
}

fn digest(hex_char: char) -> String {
    format!("sha256:{}", hex_char.to_string().repeat(64))
}

fn sample_report() -> CompareReport {
    CompareReport {
        arm_kind: "visible".into(),
        points: vec![PointReport {
            scenario_id: digest('1'),
            point: "after-call".into(),
            outcomes: vec![CompareOutcome {
                category: Category::Preserve,
                rule_id: None,
                path: None,
                status: CompareStatus::Match,
                expectation: None,
                differences: Vec::new(),
            }],
            baseline_kind: None,
            baseline: None,
            target: None,
        }],
        unexpected: Vec::new(),
        failures: Vec::new(),
        unapplied: Vec::new(),
        warnings: Vec::new(),
    }
}

#[test]
fn wire_responses_conform_to_api_schema() {
    let validator = api_validator();

    let session = Session {
        schema: SESSION_SCHEMA.into(),
        project_id: "0".repeat(32),
        tool: Some("calc".into()),
        manifest: None,
        source: None,
        target: "python".into(),
        workspace: "migrated".into(),
        snapshot: Some(true),
    };
    let prop = Proposal {
        id: "p-1".into(),
        at: "2026-01-01T00:00:00Z".into(),
        unit: "calc".into(),
        action: Action::ReRecord,
        candidate_digest: Some(digest('2')),
        replaces: Some(None),
        contract_digest: None,
        prior_contract_digest: None,
        policy_digest: None,
        prior_policy_digest: None,
        reason: "refresh baseline".into(),
    };
    let policy_prop = Proposal {
        id: "p-2".into(),
        at: "2026-01-01T00:00:00Z".into(),
        unit: "calc".into(),
        action: Action::SetPolicy,
        candidate_digest: None,
        replaces: None,
        contract_digest: None,
        prior_contract_digest: None,
        policy_digest: Some(digest('8')),
        prior_policy_digest: Some(None),
        reason: "adopt gate policy".into(),
    };
    let decision = Decision {
        proposal: "p-1".into(),
        proposal_digest: prop.digest(),
        at: "2026-01-01T00:00:01Z".into(),
    };
    let gate_event = GateEvent {
        unit: "calc".into(),
        at: "2026-01-01T00:00:02Z".into(),
        passed: true,
        inputs_digest: digest('3'),
        baseline_digest: Some(digest('2')),
        contract_digest: None,
        policy_digest: None,
        original_revision: Some("r1".into()),
        target_revision: Some("t1".into()),
        plan_digest: Some(digest('4')),
        observations_digest: Some(digest('5')),
        report_digest: Some(digest('6')),
        revealed_digest: None,
        counts: BTreeMap::from([("match".into(), 1)]),
        reasons: Vec::new(),
    };

    let ok_cases = [
        (
            "init",
            json!({
                "tool": "calc",
                "target": "python",
                "workspace": "migrated",
            }),
            init(&session),
        ),
        (
            "discover",
            json!({}),
            discover(&DiscoverResponse {
                units: vec![ata_types::sides::DiscoveredUnit {
                    id: "calc".into(),
                    source: "python".into(),
                }],
            }),
        ),
        (
            "record",
            json!({ "units": ["calc", "other"] }),
            record(&RecordResponse {
                recorded: vec![RecordedUnit {
                    unit: "calc".into(),
                    baseline_digest: digest('1'),
                }],
                pending: vec![PendingUnit {
                    unit: "other".into(),
                    proposal: "p-1".into(),
                    candidate_digest: digest('2'),
                }],
            }),
        ),
        (
            "baseline",
            json!({ "unit": "calc" }),
            baseline(&BaselineResponse {
                baseline_digest: digest('7'),
                text: "{}".into(),
            }),
        ),
        (
            "files",
            json!({ "unit": "calc" }),
            files(&FilesResponse {
                files: vec!["out/calc.rs".into()],
            }),
        ),
        (
            "compare",
            json!({ "unit": "calc" }),
            compare(&CompareResponse {
                target_revision: "t1".into(),
                baseline_digest: Some(digest('2')),
                contract_digest: None,
                comparison_in_force: ata_types::compare::ComparisonInForce::default(),
                errors_checked_by_kind_only: 0,
                comparison: sample_report(),
            }),
        ),
        (
            "propose_contract",
            json!({
                "unit": "calc",
                "contract": "{\"schema\":\"urn:ata-protocol:schema:contract:1\"}",
                "reason": "refresh baseline",
            }),
            propose(&ProposeResponse {
                proposal: prop.clone(),
            }),
        ),
        (
            "propose_policy",
            json!({
                "unit": "calc",
                "policy": "{\"schema\":\"urn:ata-protocol:schema:policy:1\",\"unit\":\"calc\",\"revision\":1}",
                "reason": "adopt gate policy",
            }),
            propose(&ProposeResponse {
                proposal: policy_prop,
            }),
        ),
        (
            "proposal",
            json!({ "proposal": "p-1" }),
            proposal(&ProposalResponse {
                proposal: prop.clone(),
                proposal_digest: prop.digest(),
                review: vec!["line".into()],
            }),
        ),
        (
            "decide",
            json!({
                "proposal": "p-1",
                "proposal_digest": prop.digest(),
                "approve": true,
            }),
            decide(&DecideResponse { decision }),
        ),
        (
            "recover",
            json!({}),
            recover(&RecoverResponse {
                recovered: RecoveryReason::UnknownKey,
            }),
        ),
        (
            "gate",
            json!({ "unit": "calc" }),
            gate(&GateResponse {
                event: gate_event,
                source: "python".into(),
                tool: ata_types::api::ToolProvenance {
                    origin: ata_types::api::ToolOrigin::Installed,
                    reference: "calc".into(),
                    snapshotted: true,
                    snapshot_digest: Some(digest('9')),
                    snapshot_replaced: false,
                    replacement_count: 0,
                },
                comparison_in_force: ata_types::compare::ComparisonInForce::default(),
                errors_checked_by_kind_only: 0,
                outputs_matched: 1,
                outputs_total: 1,
                outputs_not_run: 0,
                independence: ata_types::confidence::IndependenceSummary {
                    verdict: ata_types::confidence::IndependenceVerdict::Unknown,
                    evidence: Vec::new(),
                },
                mode: ata_types::policy::VerificationMode::Default,
                defaults: ata_types::policy::DefaultsProvenance::default(),
                comparison: Some(sample_report()),
            }),
        ),
        (
            "status",
            json!({}),
            status(&StatusResponse {
                units: vec![
                    StatusEntry {
                        unit: "calc".into(),
                        source: "python".into(),
                        status: UnitStatus::Verified,
                        reasons: Vec::new(),
                        unauthenticated_decisions: Vec::new(),
                        contract_digest: None,
                        policy_digest: None,
                    },
                    StatusEntry {
                        unit: "other".into(),
                        source: "python".into(),
                        status: UnitStatus::Recorded,
                        reasons: vec!["policy changed since gate".into()],
                        unauthenticated_decisions: Vec::new(),
                        contract_digest: None,
                        policy_digest: Some(digest('8')),
                    },
                ],
            }),
        ),
    ];

    for (operation, request, response) in ok_cases {
        assert_valid_exchange(
            &validator,
            operation,
            json!({
                "operation": operation,
                "request": request,
                "response": response,
            }),
        );
    }

    assert_valid_exchange(
        &validator,
        "error",
        json!({
            "operation": "status",
            "request": {},
            "error": error(&ApiError {
                code: ErrorCode::InvalidRequest,
                message: "bad request".into(),
            }),
        }),
    );

    assert_eq!(
        agent_record(&AgentRecordResponse {
            recorded: vec!["calc".into()],
            pending: vec![AgentPendingUnit {
                unit: "other".into(),
                proposal: "p-1".into(),
            }],
        }),
        json!({
            "recorded": [{"unit": "calc"}],
            "pending": [{"unit": "other", "proposal": "p-1"}],
            "requires_human": true,
            "next_command": "ata decide p-1 --approve",
        })
    );
    assert_eq!(
        agent_propose_contract(&AgentProposalSummary {
            id: "p-1".into(),
            action: Action::SetContract,
        }),
        json!({
            "proposal": { "id": "p-1", "action": "set-contract" },
            "requires_human": true,
            "next_command": "ata decide p-1 --approve",
        })
    );
    assert_eq!(
        agent_gate(&AgentGateResponse {
            passed: true,
            reasons: Vec::new(),
            requires_human: false,
            next_command: None,
        }),
        json!({ "passed": true })
    );
    assert_eq!(
        agent_gate(&AgentGateResponse {
            passed: false,
            reasons: vec!["insufficient unspent sealed scenarios".into()],
            requires_human: true,
            next_command: Some("ata seal calc".into()),
        }),
        json!({
            "passed": false,
            "reasons": ["insufficient unspent sealed scenarios"],
            "requires_human": true,
            "next_command": "ata seal calc",
        })
    );
    assert_eq!(
        agent_status(&[AgentUnitState {
            unit: "calc".into(),
            source: "python".into(),
            status: UnitStatus::Recorded,
            reasons: vec!["pending proposal p-1 awaits user decision".into()],
            review: true,
            pending_proposal: Some("p-1".into()),
            requires_human: true,
            next_command: Some("ata decide p-1 --approve".into()),
            last_gate: Some(false),
        }]),
        json!({
            "units": [{
                "unit": "calc",
                "source": "python",
                "status": "recorded",
                "phase": "review",
                "reasons": ["pending proposal p-1 awaits user decision"],
                "pending_proposal": "p-1",
                "requires_human": true,
                "next_command": "ata decide p-1 --approve",
                "last_gate": false,
            }]
        })
    );
    assert_eq!(
        agent_error(&ApiError {
            code: ErrorCode::NoSession,
            message: "Initialize a migration session first.".into(),
        }),
        json!({
            "code": "no_session",
            "message": "Initialize a migration session first.",
            "requires_human": true,
            "next_command": "ata init --tool <TOOL> --workspace <DIR>",
        })
    );
    assert_eq!(
        agent_error(&ApiError {
            code: ErrorCode::ReviewRequired,
            message: "A proposal awaits a user decision.".into(),
        }),
        json!({
            "code": "review_required",
            "message": "A proposal awaits a user decision.",
            "requires_human": true,
            "next_command": "ata decide <PROPOSAL> --approve",
        })
    );
    assert_eq!(
        agent_error(&ApiError {
            code: ErrorCode::UnauthenticatedHistory,
            message: "The migration history cannot be authenticated.".into(),
        }),
        json!({
            "code": "unauthenticated_history",
            "message": "The migration history cannot be authenticated.",
            "requires_human": true,
            "next_command": "ata recover",
        })
    );
    assert_eq!(
        agent_error(&ApiError {
            code: ErrorCode::UnknownUnit,
            message: "The unit has not been discovered.".into(),
        }),
        json!({
            "code": "unknown_unit",
            "message": "The unit has not been discovered.",
        })
    );
    assert_eq!(
        checkers(&[ComponentIdentity {
            name: "target-checker".into(),
            version: "1.0.0".into(),
            digest: digest('9'),
        }]),
        json!({
            "checkers": [{
                "name": "target-checker",
                "version": "1.0.0",
                "digest": digest('9'),
            }]
        })
    );
}
