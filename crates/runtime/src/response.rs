//! JSON response shapes shared by the command-line and MCP front ends.

use std::collections::BTreeMap;

use ata_types::{
    api::{
        ApiError, DecideResponse, ProposeResponse, RecordResponse, RecoverResponse,
        ReproduceResponse, SetModeResponse, SnapshotResponse, StatusResponse, UnitStatus,
    },
    decisions::{AcceptedBy, Decisions},
    json::serde_json,
};
use serde_json::{Value, json};

use crate::{
    add::AddReport,
    diff::{Content, DiffReport, End, FileChange, ProgramOutput, RecordingDiff, text_or_bytes},
    final_report::{
        AcceptedGroup, DiffExample, DifferenceCause, DifferenceGroup, FinalReport, FinalUnitReport,
        TypeOnlyField, ValuePreview,
    },
    independence,
    proposals::OptionProposal,
    start::{AgentsLine, StartReport},
    tool_log,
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
            if !entry.match_type.is_empty() {
                value["match_type"] = json!(entry.match_type);
            }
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
    if let Some(recording) = &report.recording {
        return recording_diff(report, recording);
    }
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
                End::MemoryLimit(mb) => json!({ "memory_limit_mb": mb }),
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

/// A comparison with a recording. `input` is the scenario body, as `ata add` takes it.
fn recording_diff(report: &DiffReport, recording: &RecordingDiff) -> Value {
    let input = |index: usize| {
        let scenario = &recording.inputs[index];
        json!({ "input": scenario.body, "scenario_id": scenario.scenario_id })
    };
    let groups: Vec<_> = recording
        .groups
        .iter()
        .map(|group| {
            let mut value = difference_group_json(&group.difference);
            let example = &group.difference.example;
            let differs = match (&group.difference.cause, example) {
                (_, Some(example)) => example.location.as_str(),
                (DifferenceCause::Mismatch { location, .. }, None) => location.as_str(),
                (_, None) => "result",
            };
            let mut shown = input(group.inputs[0]);
            if let Some(example) = example {
                shown["difference"] = diff_example_json(example);
            }
            json!({
                "count": group.inputs.len(),
                "differs": [differs],
                "cause": value["cause"].take(),
                "example": shown,
                "inputs": group.inputs.iter().map(|&index| input(index)).collect::<Vec<_>>(),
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
    json!({
        "part": report.part,
        "compared_with": "recording",
        "inputs": recording.inputs.len(),
        "given": report.given,
        "same": report.same,
        "different": recording.different,
        "groups": groups,
        "accepted_differences": recording.accepted.iter().map(accepted_group_json).collect::<Vec<_>>(),
        "not_checked": not_checked,
        "notes": report.notes(),
        "next": report.next(),
    })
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
    if !report.proposals.is_empty() {
        value["proposals"] = json!(option_proposals(&report.proposals));
    }
    if report.removed {
        value["removed"] = json!(true);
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
            "memory_mb": saved.memory_mb,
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

/// Encode the published baselines, staged candidates and untouched units in request order.
fn record(response: &RecordResponse) -> Value {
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

fn type_only_json(field: &TypeOnlyField) -> Value {
    json!({
        "path": field.path,
        "rule_id": field.rule_id,
        "count": field.count,
        "visible_count": field.visible_count,
        "sealed_count": field.sealed_count,
    })
}

/// Encode one unit's final verification report. Never includes hidden points or unused sealed
/// inputs.
fn final_unit(unit: &FinalUnitReport) -> Value {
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
        "independence": independence::to_json(gate),
        "differences": unit.differences.iter().map(difference_group_json).collect::<Vec<_>>(),
        "accepted_differences": unit.accepted_differences.iter().map(accepted_group_json).collect::<Vec<_>>(),
        "suggest_ignore_stderr": unit.suggest_ignore_stderr,
        "decisions": gate.decisions,
        "hidden_not_counted": unit.hidden_not_counted,
        "event": gate.event,
        "tool": gate.tool,
    });
    if let Some(mb) = unit.memory_mb {
        obj["memory_mb"] = json!(mb);
    }
    if !unit.checked_by_type.is_empty() {
        let fields = unit.checked_by_type.iter().map(type_only_json);
        obj["checked_by_type"] = fields.collect();
    }
    if !unit.fixed_positions.is_empty() {
        obj["fixed_positions"] = json!(unit.fixed_positions);
    }
    if !unit.generators.is_empty() {
        obj["generators"] = json!(
            unit.generators
                .iter()
                .map(|entry| json!({ "command": entry.command, "digest": entry.digest }))
                .collect::<Vec<_>>()
        );
    }
    if let Some(next) = &unit.next {
        obj["next"] = json!(next);
    }
    obj
}

/// Encode an aggregated final verification report across one or more units.
pub fn final_report(report: &FinalReport) -> Value {
    let mut value = json!({
        "end_state": report.end_state.as_str(),
        "units": report.units.iter().map(final_unit).collect::<Vec<_>>(),
    });
    if let Some(tool_use) = &report.tool_use {
        value["tool_use"] = tool_log::to_json(tool_use);
    }
    if let Some(line) = &report.not_shared {
        value["not_shared"] = json!(line);
    }
    value
}

/// Encode computed progress and evidence in discovery order.
fn status(response: &StatusResponse) -> Value {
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

/// Stable name for a unit's migration progress.
const fn unit_status(status: UnitStatus) -> &'static str {
    match status {
        UnitStatus::Discovered => "discovered",
        UnitStatus::Recorded => "recorded",
        UnitStatus::Verified => "verified",
        UnitStatus::NotSupported => "not-supported",
    }
}

#[cfg(test)]
mod tests {
    use ata_types::{
        api::{
            ApiError, DecideResponse, ErrorCode, PendingUnit, ProposeResponse, RecordResponse,
            RecordedUnit, RecoverResponse, StatusEntry, StatusResponse, UnitStatus,
        },
        state::{Action, Decision, Proposal, RecoveryReason},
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

    #[test]
    fn wire_responses_conform_to_api_schema() {
        let validator = api_validator();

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
        let ok_cases = [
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
    }

    #[test]
    fn a_verdict_names_who_accepted_differences_and_what_is_not_counted() {
        let decisions = Decisions {
            differences: Some([(AcceptedBy::Auto, 2), (AcceptedBy::User, 1)].into()),
            ..Decisions::default()
        };
        assert_eq!(
            verdict(true, &decisions, true),
            "Passed. 1 difference was accepted by the user. 2 differences were accepted by the agent's decision (mode auto). Hidden results are not counted here."
        );
    }
}
