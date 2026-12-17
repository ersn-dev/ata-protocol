use ata_types::{
    api::{
        AgentGateResponse, AgentPendingUnit, AgentProposalSummary, AgentRecordResponse,
        AgentSnapshot, AgentUnitState, DiscoverResponse, FilesResponse, UnitStatus,
    },
    compare::CompareReport,
    state::Action,
};

use super::*;

struct FakeAgentKernel;

impl AgentKernelApi for FakeAgentKernel {
    fn agent_discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        Ok(DiscoverResponse {
            units: vec![ata_types::sides::DiscoveredUnit {
                id: "u".into(),
                source: "src".into(),
            }],
        })
    }

    fn agent_record(&mut self, _: RecordRequest) -> Result<AgentRecordResponse, ApiError> {
        Ok(AgentRecordResponse {
            recorded: vec!["u".into()],
            pending: vec![AgentPendingUnit {
                unit: "u".into(),
                proposal: "p-1".into(),
            }],
        })
    }

    fn agent_files(&mut self, _: UnitRequest) -> Result<FilesResponse, ApiError> {
        Ok(FilesResponse {
            files: vec!["u.py".into()],
        })
    }

    fn agent_compare(&mut self, _: UnitRequest) -> Result<CompareReport, ApiError> {
        Err(ApiError {
            code: ErrorCode::SideFailure,
            message: "A tool operation failed. See the user-facing ATA diagnostics.".into(),
        })
    }

    fn agent_snapshot(&mut self, _: UnitRequest) -> Result<AgentSnapshot, ApiError> {
        unreachable!()
    }

    fn agent_propose_contract(
        &mut self,
        _: ProposeContractRequest,
    ) -> Result<AgentProposalSummary, ApiError> {
        Ok(AgentProposalSummary {
            id: "p-2".into(),
            action: Action::SetContract,
        })
    }

    fn agent_gate(&mut self, _: UnitRequest) -> Result<AgentGateResponse, ApiError> {
        Ok(AgentGateResponse {
            passed: true,
            reasons: Vec::new(),
            requires_human: false,
            next_command: None,
        })
    }

    fn agent_status(&mut self, _: StatusRequest) -> Result<Vec<AgentUnitState>, ApiError> {
        Ok(vec![AgentUnitState {
            unit: "u".into(),
            source: "src".into(),
            status: UnitStatus::Recorded,
            reasons: vec!["pending proposal p-1 awaits user decision".into()],
            review: true,
            pending_proposal: Some("p-1".into()),
            requires_human: true,
            next_command: Some("ata decide p-1 --approve".into()),
            last_gate: Some(false),
        }])
    }

    fn agent_confidence(
        &mut self,
        _: ConfidenceRequest,
    ) -> Result<ata_types::confidence::ConfidenceResponse, ApiError> {
        Ok(ata_types::confidence::ConfidenceResponse {
            units: vec![ata_types::confidence::ConfidenceSummary {
                version: ata_types::confidence::CONFIDENCE_VERSION.into(),
                unit: "u".into(),
                level: ata_types::confidence::ConfidenceLevel::None,
                gate_passed: None,
                outputs_matched: 0,
                outputs_total: 0,
                outputs_not_run: 0,
                ran_independently: ata_types::confidence::IndependenceVerdict::Unknown,
                independence_evidence: Vec::new(),
                components: None,
            }],
        })
    }
}

#[test]
fn mcp_tool_list_omits_user_only_operations() {
    let pinned = list(&ProjectMode::Pinned(PathBuf::from(".")));
    let names: Vec<_> = pinned["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            assert!(t["inputSchema"]["properties"].get("project").is_none());
            t["name"].as_str().unwrap()
        })
        .collect();
    assert!(!names.contains(&"ata_init"));
    assert!(!names.contains(&"ata_decide"));
    assert!(!names.contains(&"ata_recover"));
    assert!(!names.contains(&"ata_snapshot"));
    assert!(names.contains(&"ata_confidence"));
    assert_eq!(names.len(), 9);

    let dynamic = list(&ProjectMode::Dynamic(PathBuf::from(".")));
    for tool in dynamic["tools"].as_array().unwrap() {
        assert_eq!(
            tool["inputSchema"]["properties"]["project"]["type"],
            "string"
        );
        assert!(
            !tool["inputSchema"]["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "project")
        );
    }
}

#[test]
fn execute_dispatches_redacted_responses_and_pre_sanitized_errors() {
    let mut api = FakeAgentKernel;
    assert_eq!(
        execute(&mut api, Request::Record(RecordRequest { units: None })).unwrap(),
        json!({
            "recorded": [{"unit": "u"}],
            "pending": [{"unit": "u", "proposal": "p-1"}],
            "requires_human": true,
            "next_command": "ata decide p-1 --approve",
        })
    );
    assert_eq!(
        execute(&mut api, Request::Gate(UnitRequest { unit: "u".into() })).unwrap(),
        json!({"passed": true})
    );
    assert_eq!(
        execute(&mut api, Request::Status(StatusRequest { unit: None })).unwrap(),
        json!({
            "units": [{
                "unit": "u",
                "source": "src",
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
    let err = execute(&mut api, Request::Compare(UnitRequest { unit: "u".into() })).unwrap_err();
    assert_eq!(err.code, ErrorCode::SideFailure);
    assert_eq!(
        err.message,
        "A tool operation failed. See the user-facing ATA diagnostics."
    );
}
