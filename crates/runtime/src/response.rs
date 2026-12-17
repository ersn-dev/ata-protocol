//! JSON response shapes shared by the command-line and MCP front ends.

use ata_types::{
    api::{
        AgentGateResponse, AgentProposalSummary, AgentRecordResponse, AgentUnitState, ApiError,
        BaselineResponse, CompareResponse, DecideResponse, DiscoverResponse, ErrorCode,
        FilesResponse, GateResponse, ProposalResponse, ProposeResponse, RecordResponse,
        RecoverResponse, ReproduceResponse, SealResponse, SnapshotResponse, StatusResponse,
        UnitStatus,
    },
    compare::CompareReport,
    json::serde_json,
    sides::ComponentIdentity,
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
        .map(|unit| json!({ "unit": unit.unit, "baseline_digest": unit.baseline_digest }))
        .collect();
    let pending: Vec<_> = response
        .pending
        .iter()
        .map(|unit| json!({ "unit": unit.unit, "proposal": unit.proposal, "candidate_digest": unit.candidate_digest }))
        .collect();
    json!({ "recorded": recorded, "pending": pending })
}

/// Encode the result of sealing fuzzed scenarios for one unit.
pub fn seal(
    response: &SealResponse,
    dropped_failures: u64,
    dropped_nondeterministic: u64,
    budget_reached: bool,
) -> Value {
    json!({
        "unit": response.unit,
        "baseline_digest": response.baseline_digest,
        "added": response.added,
        "skipped_duplicates": response.skipped_duplicates,
        "remaining": response.remaining,
        "dropped_failures": dropped_failures,
        "dropped_nondeterministic": dropped_nondeterministic,
        "budget_reached": budget_reached,
    })
}

/// Encode the target workspace's files paths.
pub fn files(response: &FilesResponse) -> Value {
    json!({ "files": response.files })
}

/// Encode the target's declared checker identities.
pub fn checkers(checkers: &[ComponentIdentity]) -> Value {
    json!({ "checkers": checkers })
}

/// Encode the target build revision and its point-keyed comparison.
pub fn compare(response: &CompareResponse) -> Value {
    json!({
        "target_revision": response.target_revision,
        "baseline_digest": response.baseline_digest,
        "contract_digest": response.contract_digest,
        "comparison": comparison(&response.comparison),
    })
}

/// Encode a trusted baseline set as its canonical JSON text.
pub fn baseline(response: &BaselineResponse) -> Value {
    json!({ "baseline_digest": response.baseline_digest, "text": response.text })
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
    json!({ "recovered": response.recovered })
}

/// Encode the snapshot replacement result.
pub fn snapshot(response: &SnapshotResponse) -> Value {
    json!({
        "snapshot_digest": response.snapshot_digest,
        "replaces": response.replaces,
        "replacement_count": response.replacement_count,
    })
}

/// Encode the signed baseline reproduction result.
pub fn reproduce(response: &ReproduceResponse) -> Value {
    let mut obj = json!({
        "unit": response.unit,
        "baseline_digest": response.baseline_digest,
        "original_revision": response.original_revision,
        "original_observations_digest": response.original_observations_digest,
        "event": response.event,
    });
    if let Some(fingerprints_digest) = &response.fingerprints_digest {
        obj["fingerprints_digest"] = json!(fingerprints_digest);
    }
    obj
}

/// Encode the signed gate result and the comparison it reached.
pub fn gate(response: &GateResponse) -> Value {
    json!({
        "event": response.event,
        "source": response.source,
        "tool": response.tool,
        "comparison": response.comparison.as_ref().map(comparison),
    })
}

/// Encode computed progress and evidence in discovery order.
pub fn status(response: &StatusResponse) -> Value {
    let units: Vec<_> = response
        .units
        .iter()
        .map(|entry| {
            let mut obj = json!({
                "unit": entry.unit,
                "source": entry.source,
                "status": unit_status(entry.status),
                "reasons": entry.reasons,
                "unauthenticated_decisions": entry.unauthenticated_decisions,
                "contract_digest": entry.contract_digest,
            });
            if let Some(policy) = &entry.policy_digest {
                obj["policy_digest"] = json!(policy);
            }
            obj
        })
        .collect();
    json!({ "units": units })
}

/// Encode deterministic v1 confidence summaries.
pub fn confidence(response: &ata_types::confidence::ConfidenceResponse) -> Value {
    serde_json::to_value(response).expect("confidence response serializes to JSON")
}

/// Encode a typed API error.
pub fn error(error: &ApiError) -> Value {
    json!({ "code": error.code.as_str(), "message": error.message })
}

/// Encode a typed API error for agent clients, adding human handoff guidance for user-only blocks.
pub fn agent_error(err: &ApiError) -> Value {
    let mut obj = error(err);
    let next_command = match err.code {
        ErrorCode::NoSession => Some("ata init --tool <TOOL> --workspace <DIR>"),
        ErrorCode::ReviewRequired => Some("ata decide <PROPOSAL> --approve"),
        ErrorCode::UnauthenticatedHistory => Some("ata recover"),
        _ => None,
    };
    if let Some(cmd) = next_command {
        obj["requires_human"] = json!(true);
        obj["next_command"] = json!(cmd);
    }
    obj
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
    let mut obj = json!({ "recorded": recorded, "pending": pending });
    if let Some(first) = response.pending.first() {
        obj["requires_human"] = json!(true);
        obj["next_command"] = json!(format!("ata decide {} --approve", first.proposal));
    }
    obj
}

/// Encode agent-redacted proposal summary.
pub fn agent_propose_contract(response: &AgentProposalSummary) -> Value {
    json!({
        "proposal": { "id": response.id, "action": response.action },
        "requires_human": true,
        "next_command": format!("ata decide {} --approve", response.id),
    })
}

/// Encode agent-redacted gate verdict.
pub fn agent_gate(response: &AgentGateResponse) -> Value {
    let mut obj = json!({ "passed": response.passed });
    if !response.reasons.is_empty() {
        obj["reasons"] = json!(response.reasons);
    }
    if response.requires_human {
        obj["requires_human"] = json!(true);
    }
    if let Some(cmd) = &response.next_command {
        obj["next_command"] = json!(cmd);
    }
    obj
}

/// Encode agent-facing unit status projections.
pub fn agent_status(states: &[AgentUnitState]) -> Value {
    let units: Vec<_> = states
        .iter()
        .map(|state| {
            let mut obj = json!({
                "unit": state.unit,
                "source": state.source,
                "status": unit_status(state.status),
                "phase": if state.review { "review" } else { "work" },
                "last_gate": state.last_gate,
            });
            if !state.reasons.is_empty() {
                obj["reasons"] = json!(state.reasons);
            }
            if let Some(proposal) = &state.pending_proposal {
                obj["pending_proposal"] = json!(proposal);
            }
            if state.requires_human {
                obj["requires_human"] = json!(true);
            }
            if let Some(cmd) = &state.next_command {
                obj["next_command"] = json!(cmd);
            }
            obj
        })
        .collect();
    json!({ "units": units })
}

/// Encode a comparison as an evidence arm.
pub fn comparison(report: &CompareReport) -> Value {
    report.to_json()
}

/// Stable name for a unit's migration progress.
pub const fn unit_status(status: UnitStatus) -> &'static str {
    match status {
        UnitStatus::Discovered => "discovered",
        UnitStatus::Recorded => "recorded",
        UnitStatus::Verified => "verified",
        UnitStatus::NotSupported => "not-supported",
    }
}

#[cfg(test)]
mod tests;
