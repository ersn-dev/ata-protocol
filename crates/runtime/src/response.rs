//! JSON response shapes shared by the command-line and MCP front ends.

use std::collections::BTreeMap;

use ata_types::{
    api::{
        AddInputsResponse, AgentAddedInputs, AgentGateResponse, AgentProposalSummary,
        AgentRecordResponse, AgentUnitState, ApiError, BaselineResponse, CompareResponse,
        DecideResponse, DiscoverResponse, ErrorCode, FilesResponse, GateResponse, ProposalResponse,
        ProposeResponse, RecordResponse, RecoverResponse, ReproduceResponse, SetModeResponse,
        SnapshotResponse, StatusResponse, UnitStatus,
    },
    compare::CompareReport,
    decisions::{AcceptedBy, Decisions},
    json::serde_json,
    sides::ComponentIdentity,
    state::Session,
};
use serde_json::{Value, json};

use crate::{
    add::AddReport,
    diff::{Content, DiffReport, End, FileChange, ProgramOutput, text_or_bytes},
    final_report::{
        AcceptedGroup, DiffExample, DifferenceCause, DifferenceGroup, FinalReport, FinalUnitReport,
        ValuePreview,
    },
    proposals::OptionProposal,
    start::{AgentsLine, StartReport},
};

fn option_proposals(proposals: &[OptionProposal]) -> Vec<Value> {
    proposals
        .iter()
        .map(|entry| {
            let mut value = json!({
                "unit": entry.unit,
                "proposal": entry.proposal,
                "paths": entry.paths,
                "opened": entry.opened,
            });
            if let Some(mode) = entry.accepted_by {
                value["accepted_by"] = json!(mode);
            }
            if let Some(rejected) = &entry.rejected_before {
                value["rejected_before"] = json!(rejected);
            }
            value
        })
        .collect()
}

/// Encode the comparison of two programs. Not part of `api.schema.json`: the form may change.
pub fn diff(report: &DiffReport) -> Value {
    let input = |index: usize| {
        let input = &report.inputs[index];
        let mut value = json!({ "input": input.to_json() });
        if let Some(sample) = &input.sample {
            value["sample"] = json!(sample);
        }
        if report.is_generated(index) {
            value["generated"] = json!(true);
        } else if index >= report.given {
            value["made"] = json!(true);
        }
        value
    };
    let written = |content: &Content| match &content.bytes {
        Some(bytes) => text_or_bytes(bytes),
        None => json!({ "size": content.size, "digest": content.digest }),
    };
    let file = |change: &FileChange| match change {
        FileChange::Added(content) => json!({ "added": written(content) }),
        FileChange::Modified(content) => json!({ "modified": written(content) }),
        FileChange::Folder => json!("folder"),
        FileChange::Link(target) => json!({ "link": target.to_string_lossy() }),
        FileChange::Other => json!("other"),
        FileChange::Removed => json!("removed"),
    };
    let output = |output: &ProgramOutput| {
        let files = output.files.iter();
        let files: BTreeMap<_, _> = files
            .map(|(path, change)| (path.to_string_lossy(), file(change)))
            .collect();
        let mut value = json!({
            "exit": match output.end {
                End::Code(code) => json!(code),
                End::Signal(signal) => json!({ "signal": signal }),
                End::TimedOut(seconds) => json!({ "timed_out_seconds": seconds }),
            },
            "stdout": text_or_bytes(&output.stdout),
            "stderr": text_or_bytes(&output.stderr),
        });
        if !files.is_empty() {
            value["files"] = json!(files);
        }
        value
    };
    let groups: Vec<_> = report
        .groups
        .iter()
        .map(|group| {
            let mut example = match &group.smaller {
                Some(smaller) => json!({ "input": smaller.to_json(), "made": true }),
                None => input(group.example),
            };
            example["old"] = output(&group.old);
            example["new"] = output(&group.new);
            let differs: Vec<_> = group.differs.iter().map(|stream| stream.as_str()).collect();
            // A sample is named by its file alone, so its content is not repeated here.
            let members: Vec<_> = group
                .inputs
                .iter()
                .map(|&index| match &report.inputs[index].sample {
                    Some(sample) => json!({ "sample": sample }),
                    None => input(index),
                })
                .collect();
            json!({
                "count": members.len(),
                "differs": differs,
                "example": example,
                "stable": group.stable,
                "inputs": members,
            })
        })
        .collect();
    let not_checked: Vec<_> = report
        .not_checked
        .iter()
        .map(|(index, reason)| {
            let mut value = input(*index);
            value["reason"] = json!(reason);
            value
        })
        .collect();
    let mut value = json!({
        "part": report.part,
        "inputs": report.inputs.len(),
        "given": report.given,
        "generated": report.generated,
        "made": report.inputs.len() - report.given - report.generated,
        "skipped": report.skipped,
        "same": report.same,
        "different": report.different(),
        "tried": {
            "stdin": report.tried.stdin,
            "arguments": report.tried.arguments,
            "options": report.tried.options,
            "variables": report.tried.variables,
        },
        "never_changed": report.never_changed.iter().map(|&index| input(index)).collect::<Vec<_>>(),
        "changed_in_project": report.changed_in_project,
        "groups": groups,
        "not_checked": not_checked,
        "notes": report.notes(),
        "next": report.next(),
    });
    if let Some(count) = report.stderr_ignored {
        value["stderr_ignored"] = json!(count);
    }
    if !report.proposals.is_empty() {
        value["proposals"] = json!(option_proposals(&report.proposals));
    }
    value
}

/// Encode what `ata add` did. Not part of `api.schema.json` either.
pub fn add(report: &AddReport) -> Value {
    let mut value = json!({
        "part": report.part,
        "as": if report.inputs.is_some() { "inputs" } else { "generator" },
        "notes": report.notes,
        "next": report.next,
    });
    if let Some(inputs) = &report.inputs {
        value["added"] = json!(inputs.added);
        value["known"] = json!(inputs.known);
        value["repeated"] = json!(report.repeated);
    }
    value
}

/// Encode what `ata start` did. Not part of `api.schema.json` either.
pub fn start(report: &StartReport) -> Value {
    let folders = report.folders.as_ref();
    json!({
        "session": report.session,
        "created": report.created,
        "setup_changed": report.setup_changed,
        "setup_changes": report.status.tool.replacement_count,
        "folders": folders.map(|folders| json!({
            "old": folders.old,
            "new": folders.new,
            "shared": folders.shared,
        })),
        "variables": report.variables,
        "recording": record(&report.run.response),
        "repeated_inputs": report.repeated,
        "units": status(&report.status)["units"],
        "diff": report.saved.as_ref().map(|saved| json!({
            "old": saved.old,
            "new": saved.new,
            "timeout_seconds": saved.timeout_seconds,
            "ignore_files": saved.ignore_files,
            "read_with": saved.readers,
            "ignore_stderr": saved.ignore_stderr,
        })),
        "proposals": option_proposals(&report.proposals),
        "agents_line": match &report.agents_line {
            AgentsLine::Added => json!("added"),
            AgentsLine::Present => json!("present"),
            AgentsLine::NotWritten(reason) => json!({ "not_written": reason }),
        },
        "warnings": report.warnings,
        "guide": report.guide(),
        "next": report.next,
    })
}

/// Encode the new persistent configuration.
pub fn init(session: &Session) -> Value {
    json!({ "session": session })
}

/// Encode the committed unit ids.
pub fn discover(response: &DiscoverResponse) -> Value {
    json!({ "units": response.units })
}

/// Encode the published baselines, staged candidates and untouched units in request order.
pub fn record(response: &RecordResponse) -> Value {
    let recorded: Vec<_> = response
        .recorded
        .iter()
        .map(|unit| {
            let mut value = json!({ "unit": unit.unit, "baseline_digest": unit.baseline_digest });
            if let Some(added) = unit.added {
                value["added"] = json!(added);
            }
            if let Some(proposal) = &unit.proposal {
                value["proposal"] = json!(proposal);
            }
            value
        })
        .collect();
    let pending: Vec<_> = response
        .pending
        .iter()
        .map(|unit| {
            let mut value = json!({
                "unit": unit.unit,
                "proposal": unit.proposal,
                "candidate_digest": unit.candidate_digest,
                "reason": unit.reason,
            });
            if let Some(rejected) = &unit.rejected_before {
                value["rejected_before"] = json!(rejected);
            }
            value
        })
        .collect();
    json!({
        "recorded": recorded,
        "pending": pending,
        "unchanged": response.unchanged,
        "without_inputs": response.without_inputs,
    })
}

/// Encode the additions per unit.
pub fn add_inputs(response: &AddInputsResponse) -> Value {
    let units: Vec<_> = response
        .units
        .iter()
        .map(|entry| {
            json!({
                "unit": entry.unit,
                "baseline_digest": entry.baseline_digest,
                "added": entry.added,
                "known": entry.known,
            })
        })
        .collect();
    json!({ "units": units })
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

/// Encode the recorded proposal, and its approval when a decision mode accepted it at once.
pub fn propose(response: &ProposeResponse) -> Value {
    let mut obj = json!({ "proposal": response.proposal });
    if let Some(decision) = &response.decision {
        obj["decision"] = json!(decision);
    }
    if let Some(rejected) = &response.rejected_before {
        obj["rejected_before"] = json!(rejected);
    }
    obj
}

/// Encode the signed decision.
pub fn decide(response: &DecideResponse) -> Value {
    json!({ "decision": response.decision })
}

/// Encode the decision mode in force and the approvals it gave at once.
pub fn set_mode(response: &SetModeResponse) -> Value {
    json!({ "mode": response.mode, "accepted": response.accepted })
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
    if let Some(reason) = &response.sealed_unavailable {
        obj["sealed_unavailable"] = json!(reason);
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
        "decisions": response.decisions,
    })
}

fn value_preview_json(preview: &ValuePreview) -> Value {
    json!({
        "text": preview.text,
        "raw": preview.raw,
    })
}

fn diff_example_json(example: &DiffExample) -> Value {
    let mut obj = json!({
        "location": example.location,
        "path": example.path,
        "kind": example.kind,
    });
    if let Some(expected) = &example.expected {
        obj["expected"] = value_preview_json(expected);
    }
    if let Some(actual) = &example.actual {
        obj["actual"] = value_preview_json(actual);
    }
    obj
}

fn difference_group_json(group: &DifferenceGroup) -> Value {
    let cause = match &group.cause {
        DifferenceCause::CrashStderr => json!({ "kind": "crash-stderr" }),
        DifferenceCause::WaitingDecision { proposal, location } => json!({
            "kind": "waiting-decision",
            "proposal": proposal,
            "location": location,
        }),
        DifferenceCause::Mismatch { location, kind } => json!({
            "kind": "mismatch",
            "location": location,
            "diff_kind": kind,
        }),
        DifferenceCause::Incomplete { reason } => json!({
            "kind": "incomplete",
            "reason": reason,
        }),
    };
    let mut obj = json!({
        "cause": cause,
        "count": group.count,
        "visible_count": group.visible_count,
        "sealed_count": group.sealed_count,
    });
    if let Some(example) = &group.example {
        obj["example"] = diff_example_json(example);
    }
    obj
}

fn accepted_group_json(group: &AcceptedGroup) -> Value {
    let mut obj = json!({
        "location": group.location,
        "category": group.category,
        "accepted_by": group.accepted_by,
        "count": group.count,
        "visible_count": group.visible_count,
        "sealed_count": group.sealed_count,
    });
    if let Some(rule_id) = &group.rule_id {
        obj["rule_id"] = json!(rule_id);
    }
    if let Some(example) = &group.example {
        obj["example"] = diff_example_json(example);
    }
    obj
}

/// Encode one unit's final verification report. Never includes hidden points or unused sealed
/// inputs.
pub fn final_unit(unit: &FinalUnitReport) -> Value {
    let gate = &unit.gate;
    let mut obj = json!({
        "end_state": unit.end_state.as_str(),
        "unit": gate.event.unit,
        "passed": gate.event.passed,
        "cached": gate.cached,
        "rerun_refused": gate.rerun_refused,
        "runs": gate.runs,
        "forced_runs": gate.forced_runs,
        "rerun_refused_at": gate.rerun_refused_at,
        "outputs_matched": gate.outputs_matched,
        "outputs_total": gate.outputs_total,
        "outputs_not_run": gate.outputs_not_run,
        "input_origins": gate.input_origins,
        "coverage": {
            "checked_inputs": unit.coverage.checked_inputs,
            "short_line": unit.coverage.short_line,
        },
        "never_tried": unit.coverage.never_tried,
        "pass_env": unit.pass_env,
        "independence": {
            "verdict": gate.independence.verdict,
            "evidence": gate.independence.evidence,
            "sealed": gate.sealed,
            "execution_isolation": gate.execution_isolation,
            "copy_scan": gate.copy_scan,
            "checkers": gate.checkers,
            "arms": gate.arms,
        },
        "differences": unit.differences.iter().map(difference_group_json).collect::<Vec<_>>(),
        "accepted_differences": unit.accepted_differences.iter().map(accepted_group_json).collect::<Vec<_>>(),
        "suggest_ignore_stderr": unit.suggest_ignore_stderr,
        "decisions": gate.decisions,
        "hidden_not_counted": unit.hidden_not_counted,
        "event": gate.event,
        "tool": gate.tool,
    });
    if let Some(next) = &unit.next {
        obj["next"] = json!(next);
    }
    obj
}

/// Encode an aggregated final verification report across one or more units.
pub fn final_report(report: &FinalReport) -> Value {
    json!({
        "end_state": report.end_state.as_str(),
        "units": report.units.iter().map(final_unit).collect::<Vec<_>>(),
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
                "decisions": entry.decisions,
            });
            if let Some(policy) = &entry.policy_digest {
                obj["policy_digest"] = json!(policy);
            }
            obj
        })
        .collect();
    let mut obj = json!({ "units": units });
    if response.tool.snapshot_replaced {
        obj["tool"] = json!(response.tool);
    }
    obj
}

/// Encode a typed API error.
pub fn error(error: &ApiError) -> Value {
    json!({ "code": error.code.as_str(), "message": error.message })
}

/// Encode a typed API error for agent clients, adding human handoff guidance for user-only blocks.
pub fn agent_error(err: &ApiError) -> Value {
    let mut obj = error(err);
    let next_command = match err.code {
        ErrorCode::NoSession => Some("ata start --tool <TOOL> --workspace <DIR>"),
        ErrorCode::UnauthenticatedHistory => Some("ata recover"),
        _ => None,
    };
    if let Some(cmd) = next_command {
        obj["requires_human"] = json!(true);
        obj["next_command"] = json!(cmd);
    }
    obj
}

/// Encode agent-redacted record summary without evidence digests. A staged replacement carries
/// its reason but no handoff: restoring the original settles it without a decision.
pub fn agent_record(response: &AgentRecordResponse) -> Value {
    let recorded: Vec<_> = response
        .recorded
        .iter()
        .map(|entry| {
            let mut obj = json!({ "unit": entry.unit });
            if let Some(proposal) = &entry.proposal {
                obj["proposal"] = json!(proposal);
            }
            obj
        })
        .collect();
    let pending: Vec<_> = response
        .pending
        .iter()
        .map(|entry| {
            let mut obj = json!({
                "unit": entry.unit, "proposal": entry.proposal, "reason": entry.reason,
            });
            if let Some(rejected) = &entry.rejected_before {
                obj["rejected_before"] = json!(rejected);
            }
            obj
        })
        .collect();
    json!({
        "recorded": recorded,
        "pending": pending,
        "unchanged": response.unchanged,
        "without_inputs": response.without_inputs,
    })
}

/// Encode agent-redacted additions without evidence digests.
pub fn agent_add_inputs(units: &[AgentAddedInputs]) -> Value {
    let units: Vec<_> = units
        .iter()
        .map(|entry| json!({ "unit": entry.unit, "added": entry.added, "known": entry.known }))
        .collect();
    json!({ "units": units })
}

/// Encode an agent-redacted proposal and whether it is in effect. No work waits for it.
pub fn agent_propose(response: &AgentProposalSummary) -> Value {
    let mut obj = json!({
        "proposal": { "id": response.id, "action": response.action },
        "in_effect": response.mode.is_some(),
    });
    if let Some(mode) = response.mode {
        obj["accepted_by"] = json!(mode);
    }
    if let Some(rejected) = &response.rejected_before {
        obj["rejected_before"] = json!(rejected);
    }
    obj
}

/// The verdict of a gate as one sentence, which never hides an accepted difference.
pub fn verdict(passed: bool, decisions: &Decisions, hidden_not_counted: bool) -> String {
    let mut text = if passed { "Passed." } else { "Failed." }.to_owned();
    for (by, count) in decisions.differences.iter().flatten() {
        let (noun, verb) = match count {
            1 => ("difference", "was"),
            _ => ("differences", "were"),
        };
        let who = match by {
            AcceptedBy::User => "the user".to_owned(),
            AcceptedBy::Tool => "the tool's defaults".to_owned(),
            AcceptedBy::Auto => "the agent's decision (mode auto)".to_owned(),
            AcceptedBy::Skip => "the agent's decision (mode skip)".to_owned(),
        };
        text.push_str(&format!(" {count} {noun} {verb} accepted by {who}."));
    }
    let accepted = decisions.accepted.iter();
    let unseen = accepted.filter(|entry| entry.accepted_by.mode().is_some());
    match unseen.count() {
        0 => {}
        1 => text.push_str(" 1 proposal took effect without the user."),
        n => text.push_str(&format!(" {n} proposals took effect without the user.")),
    }
    if hidden_not_counted {
        text.push_str(" Hidden results are not counted here.");
    }
    text
}

/// Encode agent-redacted gate verdict.
pub fn agent_gate(response: &AgentGateResponse) -> Value {
    let mut obj = json!({
        "passed": response.passed,
        "cached": response.cached,
        "rerun_refused": response.rerun_refused,
        "runs": response.runs,
        "forced_runs": response.forced_runs,
        "rerun_refused_at": response.rerun_refused_at,
        "outputs_matched": response.outputs_matched,
        "outputs_total": response.outputs_total,
        "outputs_not_run": response.outputs_not_run,
        "independence": response.independence,
        "sealed": response.sealed,
        "summary": verdict(response.passed, &response.decisions, response.hidden_not_counted),
        "decisions": response.decisions,
    });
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
                "last_gate": state.last_gate,
                "decisions": state.decisions,
            });
            if !state.reasons.is_empty() {
                obj["reasons"] = json!(state.reasons);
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
mod tests {
    use std::collections::BTreeMap;

    use ata_types::{
        api::{
            AddInputsResponse, AddedInputs, AgentAddedInputs, AgentGateResponse, AgentPendingUnit,
            AgentProposalSummary, AgentRecordResponse, AgentUnitState, ApiError, BaselineResponse,
            CompareResponse, DecideResponse, DiscoverResponse, ErrorCode, FilesResponse,
            GateResponse, PendingUnit, ProposalResponse, ProposeResponse, RecordResponse,
            RecordedUnit, RecoverResponse, StatusEntry, StatusResponse, UnitStatus,
        },
        compare::{CompareReport, Outcome as CompareOutcome, PointReport, Status as CompareStatus},
        contract::Category,
        scenario::Scenario,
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
                include_str!("../../../schemas/session.schema.json"),
            ),
            ("head", include_str!("../../../schemas/head.schema.json")),
            ("log", include_str!("../../../schemas/log.schema.json")),
            ("value", include_str!("../../../schemas/value.schema.json")),
            (
                "scenario",
                include_str!("../../../schemas/scenario.schema.json"),
            ),
            (
                "evidence",
                include_str!("../../../schemas/evidence.schema.json"),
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
                "../../../schemas/api.schema.json"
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
                    accepted_by: None,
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
            scenario_ids: None,
            root: None,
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
            scenario_ids: None,
            root: None,
            reason: "adopt gate policy".into(),
        };
        let removal_prop = Proposal {
            id: "p-3".into(),
            action: Action::RemoveInputs,
            candidate_digest: None,
            replaces: None,
            scenario_ids: Some(vec![digest('4'), digest('5')]),
            root: Some(3),
            reason: "not a real input".into(),
            ..prop.clone()
        };
        let decision = Decision {
            proposal: "p-1".into(),
            proposal_digest: prop.digest(),
            at: "2026-01-01T00:00:01Z".into(),
            mode: None,
        };
        let gate_event = GateEvent {
            unit: "calc".into(),
            at: "2026-01-01T00:00:02Z".into(),
            passed: true,
            forced: false,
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
                json!({ "units": ["calc", "grown", "other", "same", "empty"] }),
                record(&RecordResponse {
                    recorded: vec![
                        RecordedUnit {
                            unit: "calc".into(),
                            baseline_digest: digest('1'),
                            added: None,
                            proposal: Some("p-2".into()),
                        },
                        RecordedUnit {
                            unit: "grown".into(),
                            baseline_digest: digest('3'),
                            added: Some(2),
                            proposal: None,
                        },
                    ],
                    pending: vec![PendingUnit {
                        rejected_before: None,
                        unit: "other".into(),
                        proposal: "p-1".into(),
                        candidate_digest: digest('2'),
                        reason: "the original revision changed".into(),
                    }],
                    unchanged: vec!["same".into()],
                    without_inputs: vec!["empty".into()],
                }),
            ),
            (
                "add_inputs",
                json!({ "units": [{
                    "unit": "calc",
                    "scenarios": [Scenario::from_body(json!({
                        "steps": [{ "action": "call", "input": 1 }],
                        "points": { "p": { "after_step": 0, "components": ["result"] } },
                    }))
                    .unwrap()
                    .to_json()],
                }] }),
                add_inputs(&AddInputsResponse {
                    units: vec![AddedInputs {
                        unit: "calc".into(),
                        baseline_digest: digest('1'),
                        added: 1,
                        known: 0,
                    }],
                }),
            ),
            (
                "propose_removal",
                json!({
                    "unit": "calc",
                    "scenario_ids": [digest('5'), digest('4')],
                    "reason": "not a real input",
                }),
                propose(&ProposeResponse {
                    rejected_before: None,
                    proposal: removal_prop,
                    decision: None,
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
                    rejected_before: None,
                    proposal: prop.clone(),
                    decision: Some(Decision {
                        mode: Some(ata_types::decisions::DecisionMode::Skip),
                        ..decision.clone()
                    }),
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
                    rejected_before: None,
                    proposal: policy_prop,
                    decision: None,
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
                "set_mode",
                json!({ "mode": "auto" }),
                set_mode(&SetModeResponse {
                    mode: ata_types::decisions::DecisionMode::Auto,
                    accepted: Vec::new(),
                }),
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
                    cached: false,
                    rerun_refused: false,
                    runs: 1,
                    forced_runs: 0,
                    rerun_refused_at: Vec::new(),
                    source: "python".into(),
                    tool: ata_types::api::ToolProvenance {
                        origin: ata_types::api::ToolOrigin::Installed,
                        reference: "calc".into(),
                        snapshotted: true,
                        snapshot_digest: Some(digest('9')),
                        snapshot_replaced: true,
                        replacement_count: 1,
                    },
                    comparison_in_force: ata_types::compare::ComparisonInForce::default(),
                    errors_checked_by_kind_only: 0,
                    outputs_matched: 1,
                    outputs_total: 1,
                    outputs_not_run: 0,
                    independence: ata_types::independence::IndependenceSummary {
                        verdict: ata_types::independence::IndependenceVerdict::Unknown,
                        evidence: Vec::new(),
                    },
                    sealed: ata_types::independence::SealedSummary::not_run(),
                    execution_isolation: ata_types::api::ExecutionIsolation::default(),
                    copy_scan: ata_types::independence::CopyScanSummary::not_run(),
                    checkers: Vec::new(),
                    arms: Vec::new(),
                    input_origins: ata_types::independence::InputOrigins::default(),
                    mode: ata_types::policy::VerificationMode::Default,
                    defaults: ata_types::policy::DefaultsProvenance::default(),
                    decisions: Decisions::default(),
                    hidden_differences: None,
                    comparison: Some(sample_report()),
                    sealed_comparison: None,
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
                            decisions: Decisions::default(),
                        },
                        StatusEntry {
                            unit: "other".into(),
                            source: "python".into(),
                            status: UnitStatus::Recorded,
                            reasons: vec!["policy changed since gate".into()],
                            unauthenticated_decisions: Vec::new(),
                            contract_digest: None,
                            policy_digest: Some(digest('8')),
                            decisions: Decisions::default(),
                        },
                    ],
                    tool: ata_types::api::ToolProvenance {
                        origin: ata_types::api::ToolOrigin::Installed,
                        reference: "calc".into(),
                        snapshotted: true,
                        snapshot_digest: Some(digest('9')),
                        snapshot_replaced: true,
                        replacement_count: 1,
                    },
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
                recorded: vec![ata_types::api::AgentRecordedUnit {
                    unit: "calc".into(),
                    proposal: Some("p-2".into()),
                }],
                pending: vec![AgentPendingUnit {
                    rejected_before: None,
                    unit: "other".into(),
                    proposal: "p-1".into(),
                    reason: "the original revision changed".into(),
                }],
                unchanged: vec!["same".into()],
                without_inputs: vec!["empty".into()],
            }),
            json!({
                "recorded": [{"unit": "calc", "proposal": "p-2"}],
                "pending": [{
                    "unit": "other",
                    "proposal": "p-1",
                    "reason": "the original revision changed",
                }],
                "unchanged": ["same"],
                "without_inputs": ["empty"],
            })
        );
        assert_eq!(
            agent_add_inputs(&[AgentAddedInputs {
                unit: "calc".into(),
                added: 2,
                known: 1,
            }]),
            json!({ "units": [{"unit": "calc", "added": 2, "known": 1}] })
        );
        let ask = json!({"mode": "ask", "mode_changes": [], "accepted": [], "undecided": []});
        assert_eq!(
            agent_propose(&AgentProposalSummary {
                rejected_before: None,
                id: "p-3".into(),
                action: Action::RemoveInputs,
                mode: None,
            }),
            json!({ "proposal": { "id": "p-3", "action": "remove-inputs" }, "in_effect": false })
        );
        assert_eq!(
            agent_propose(&AgentProposalSummary {
                rejected_before: None,
                id: "p-1".into(),
                action: Action::SetContract,
                mode: Some(ata_types::decisions::DecisionMode::Auto),
            }),
            json!({
                "proposal": { "id": "p-1", "action": "set-contract" },
                "in_effect": true,
                "accepted_by": "auto",
            })
        );
        let mut decisions = Decisions {
            differences: Some([(AcceptedBy::Auto, 2), (AcceptedBy::User, 1)].into()),
            ..Decisions::default()
        };
        assert_eq!(
            verdict(true, &decisions, true),
            "Passed. 1 difference was accepted by the user. 2 differences were accepted by the agent's decision (mode auto). Hidden results are not counted here."
        );
        decisions.differences = None;
        assert_eq!(
            agent_gate(&AgentGateResponse {
                passed: false,
                cached: false,
                rerun_refused: false,
                runs: 1,
                forced_runs: 0,
                rerun_refused_at: Vec::new(),
                outputs_matched: 0,
                outputs_total: 0,
                outputs_not_run: 0,
                independence: ata_types::independence::IndependenceSummary {
                    verdict: ata_types::independence::IndependenceVerdict::Unknown,
                    evidence: Vec::new(),
                },
                sealed: ata_types::independence::SealedSummary::not_run(),
                reasons: vec!["no sealed input is stored; run `ata reproduce`".into()],
                requires_human: true,
                next_command: Some("ata reproduce calc".into()),
                decisions,
                hidden_not_counted: false,
            }),
            json!({
                "passed": false,
                "cached": false,
                "rerun_refused": false,
                "runs": 1,
                "forced_runs": 0,
                "rerun_refused_at": [],
                "outputs_matched": 0,
                "outputs_total": 0,
                "outputs_not_run": 0,
                "independence": { "verdict": "unknown" },
                "sealed": { "status": "not-run", "batch_size": 0 },
                "summary": "Failed.",
                "decisions": ask,
                "reasons": ["no sealed input is stored; run `ata reproduce`"],
                "requires_human": true,
                "next_command": "ata reproduce calc",
            })
        );
        assert_eq!(
            agent_status(&[AgentUnitState {
                unit: "calc".into(),
                source: "python".into(),
                status: UnitStatus::Recorded,
                reasons: vec!["no sealed input is stored; run `ata reproduce`".into()],
                decisions: Decisions::default(),
                requires_human: true,
                next_command: Some("ata reproduce calc".into()),
                last_gate: Some(false),
            }]),
            json!({
                "units": [{
                    "unit": "calc",
                    "source": "python",
                    "status": "recorded",
                    "reasons": ["no sealed input is stored; run `ata reproduce`"],
                    "decisions": ask,
                    "requires_human": true,
                    "next_command": "ata reproduce calc",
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
                "next_command": "ata start --tool <TOOL> --workspace <DIR>",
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
}
