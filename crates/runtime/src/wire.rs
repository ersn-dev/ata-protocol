//! JSON response shapes shared by the command-line and MCP front ends.

use ata_types::{
    api::{
        ApiError, DecideResponse, DiscoverResponse, GateResponse, ProposalResponse,
        ProposeResponse, RecordResponse, ScaffoldResponse, StatusResponse, UnitStatus,
        VerifyResponse,
    },
    compare::{CompareReport, DiffKind, Status},
    json::{parse_strict, serde_json},
    state::Session,
    trace::Trace,
};
use serde_json::{Value, json};

/// Encode the new persistent configuration.
pub fn init(session: &Session) -> Value {
    json!({ "session": session })
}

/// Encode the committed IDL without dropping extension fields.
pub fn discover(response: &DiscoverResponse) -> Value {
    json!({ "idl": parse_strict(&response.idl.to_canonical()).expect("encoded IDL is valid JSON") })
}

/// Encode the newly committed recordings in request order.
pub fn record(response: &RecordResponse) -> Value {
    let recorded: Vec<_> = response
        .recorded
        .iter()
        .map(|unit| json!({ "unit": unit.unit, "trace_hash": unit.trace_hash }))
        .collect();
    json!({ "recorded": recorded })
}

/// Encode the target workspace's scaffold paths.
pub fn scaffold(response: &ScaffoldResponse) -> Value {
    json!({ "files": response.files })
}

/// Encode the target build revision and its comparison report.
pub fn verify(response: &VerifyResponse) -> Value {
    json!({
        "target_revision": response.target_revision,
        "baseline_authenticated": response.baseline_authenticated,
        "report": comparison(&response.report),
    })
}

/// Encode a committed baseline as its canonical JSONL text.
pub fn baseline(trace: &Trace) -> Value {
    json!({ "trace": trace.to_canonical() })
}

/// Encode a recorded proposal with the digest a user decision must bind to.
pub fn proposal(response: &ProposalResponse) -> Value {
    json!({ "proposal": response.proposal, "proposal_digest": response.proposal_digest })
}

/// Encode the recorded proposal.
pub fn propose(response: &ProposeResponse) -> Value {
    json!({ "proposal": response.proposal })
}

/// Encode the signed decision.
pub fn decide(response: &DecideResponse) -> Value {
    json!({ "decision": response.decision })
}

/// Encode the signed gate result.
pub fn gate(response: &GateResponse) -> Value {
    json!({ "event": response.event })
}

/// Encode computed progress and evidence in IDL order.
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
            })
        })
        .collect();
    json!({ "units": units })
}

/// Encode a typed API error.
pub fn error(error: &ApiError) -> Value {
    json!({ "code": error.code.as_str(), "message": error.message })
}

/// Encode case statuses and differences using the comparison conformance format.
pub fn comparison(report: &CompareReport) -> Value {
    let cases: Vec<_> = report
        .cases
        .iter()
        .map(|case| {
            let diffs: Vec<_> = case
                .diffs
                .iter()
                .map(|diff| {
                    let mut value = json!({ "path": diff.path, "kind": diff_kind(diff.kind) });
                    if let Some(expected) = &diff.expected {
                        value["expected"] = json!(expected);
                    }
                    if let Some(actual) = &diff.actual {
                        value["actual"] = json!(actual);
                    }
                    value
                })
                .collect();
            json!({ "case_id": case.case_id, "status": case_status(case.status), "diffs": diffs })
        })
        .collect();
    json!({ "cases": cases, "unexpected": report.unexpected, "stale_accepts": report.stale_accepts })
}

/// Stable name for a unit's migration progress.
pub const fn unit_status(status: UnitStatus) -> &'static str {
    match status {
        UnitStatus::Discovered => "discovered",
        UnitStatus::Recorded => "recorded",
        UnitStatus::Verified => "verified",
    }
}

/// Stable name for a case comparison.
pub const fn case_status(status: Status) -> &'static str {
    match status {
        Status::Match => "match",
        Status::Mismatch => "mismatch",
        Status::Accepted => "accepted",
    }
}

/// Stable name for a kind of comparison difference.
pub const fn diff_kind(kind: DiffKind) -> &'static str {
    match kind {
        DiffKind::Type => "type",
        DiffKind::Value => "value",
        DiffKind::Missing => "missing",
        DiffKind::Extra => "extra",
        DiffKind::Length => "length",
        DiffKind::ErrorKind => "error_kind",
        DiffKind::Message => "message",
    }
}
