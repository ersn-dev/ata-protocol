//! JSON response shapes shared by the command-line and MCP front ends.

use ata_types::{
    api::{
        AgentGateResponse, AgentProposalSummary, AgentRecordResponse, AgentUnitState, ApiError,
        DecideResponse, DiscoverResponse, GateResponse, ProposalResponse, ProposeResponse,
        RecordResponse, RecoverResponse, ScaffoldResponse, StatusResponse, UnitStatus,
        VerifyResponse,
    },
    baseline::BaselineSet,
    compare::CompareReport,
    json::serde_json,
    state::Session,
};
use serde_json::{Value, json};

/// Encode the new persistent configuration.
pub fn init(session: &Session) -> Value {
    json!({ "session": session })
}

/// Encode the committed unit ids.
pub fn discover(response: &DiscoverResponse) -> Value {
    json!({ "units": response.units })
}

/// Encode the published baselines and staged candidates in request order.
pub fn record(response: &RecordResponse) -> Value {
    let recorded: Vec<_> = response
        .recorded
        .iter()
        .map(|unit| json!({ "unit": unit.unit, "baseline": unit.baseline }))
        .collect();
    let pending: Vec<_> = response
        .pending
        .iter()
        .map(|unit| json!({ "unit": unit.unit, "proposal": unit.proposal, "candidate": unit.candidate }))
        .collect();
    json!({ "recorded": recorded, "pending": pending })
}

/// Encode the target workspace's scaffold paths.
pub fn scaffold(response: &ScaffoldResponse) -> Value {
    json!({ "files": response.files })
}

/// Encode the target build revision and its point-keyed comparison.
pub fn verify(response: &VerifyResponse) -> Value {
    json!({
        "target_revision": response.target_revision,
        "baseline": response.baseline,
        "contract": response.contract,
        "report": comparison(&response.report),
    })
}

/// Encode a trusted baseline set as its canonical JSON text.
pub fn baseline(set: &BaselineSet) -> Value {
    json!({ "baseline": set.digest(), "text": set.to_canonical() })
}

/// Encode a recorded proposal with the digest a user decision must bind to.
pub fn proposal(response: &ProposalResponse) -> Value {
    json!({ "proposal": response.proposal, "proposal_digest": response.proposal_digest, "review": response.review })
}

/// Encode the recorded proposal.
pub fn propose(response: &ProposeResponse) -> Value {
    json!({ "proposal": response.proposal })
}

/// Encode the signed decision.
pub fn decide(response: &DecideResponse) -> Value {
    json!({ "decision": response.decision })
}

/// Encode the authorized recovery.
pub fn recover(response: &RecoverResponse) -> Value {
    json!({ "recovered": response.reason })
}

/// Encode the signed gate result and the comparison it reached.
pub fn gate(response: &GateResponse) -> Value {
    json!({ "event": response.event, "report": response.report.as_ref().map(comparison) })
}

/// Encode computed progress and evidence in discovery order.
pub fn status(response: &StatusResponse) -> Value {
    let units: Vec<_> = response
        .units
        .iter()
        .map(|entry| {
            json!({
                "unit": entry.unit,
                "status": unit_status(entry.status),
                "reasons": entry.reasons,
                "unverifiable_decisions": entry.unverifiable_decisions,
                "contract": entry.contract,
            })
        })
        .collect();
    json!({ "units": units })
}

/// Encode a typed API error.
pub fn error(error: &ApiError) -> Value {
    json!({ "code": error.code.as_str(), "message": error.message })
}

/// Encode agent-redacted record summary without evidence digests.
pub fn agent_record(response: &AgentRecordResponse) -> Value {
    let recorded: Vec<_> = response
        .recorded
        .iter()
        .map(|unit| json!({ "unit": unit }))
        .collect();
    let pending: Vec<_> = response
        .pending
        .iter()
        .map(|entry| json!({ "unit": entry.unit, "proposal": entry.proposal }))
        .collect();
    json!({ "recorded": recorded, "pending": pending })
}

/// Encode agent-redacted proposal summary.
pub fn agent_propose(response: &AgentProposalSummary) -> Value {
    json!({ "proposal": { "id": response.id, "action": response.action } })
}

/// Encode agent-redacted gate verdict.
pub fn agent_gate(response: &AgentGateResponse) -> Value {
    json!({ "passed": response.passed })
}

/// Encode agent-facing unit status projections.
pub fn agent_status(states: &[AgentUnitState]) -> Value {
    let units: Vec<_> = states
        .iter()
        .map(|state| {
            json!({
                "unit": state.unit,
                "status": unit_status(state.status),
                "phase": if state.review { "review" } else { "work" },
                "last_gate": state.last_gate,
            })
        })
        .collect();
    json!({ "units": units })
}

/// Encode a comparison as an evidence arm with warnings.
pub fn comparison(report: &CompareReport) -> Value {
    let mut arm = report.to_json();
    arm["warnings"] = json!(report.warnings);
    arm
}

/// Stable name for a unit's migration progress.
pub const fn unit_status(status: UnitStatus) -> &'static str {
    match status {
        UnitStatus::Discovered => "discovered",
        UnitStatus::Recorded => "recorded",
        UnitStatus::Verified => "verified",
    }
}
