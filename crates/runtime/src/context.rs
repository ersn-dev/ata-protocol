//! Agent context envelope construction and tool-contribution merging.

use ata_types::{
    api::{AgentUnitState, ApiError, ErrorCode, UnitStatus},
    compare::{CompareReport, Status},
    contract::Category,
    json::serde_json::{Value as Json, json},
    sides::ComponentIdentity,
    state::Session,
};

/// Build the ATA agent context envelope for a unit from its sanitized state,
/// optional comparison outcome, and declared target checkers.
pub fn envelope(
    session: Session,
    tool_name: String,
    state: AgentUnitState,
    comparison: Option<Result<CompareReport, ApiError>>,
    checkers: Vec<ComponentIdentity>,
) -> Result<Json, ApiError> {
    let mut items = match comparison {
        None => Vec::new(),
        Some(Ok(report)) => findings(report),
        Some(Err(err))
            if matches!(
                err.code,
                ErrorCode::SideFailure | ErrorCode::UnsupportedObservation
            ) =>
        {
            vec![json!({
                "severity": "error", "category": "ata/stale",
                "message": "Verification could not run for the current target workspace."
            })]
        }
        Some(Err(err)) => return Err(err),
    };
    items.sort_by_key(|item| item["severity"] != "error");
    for (index, item) in items.iter_mut().enumerate() {
        item["id"] = json!(format!("ata:{}", index + 1));
        item["source"] = json!("ata");
    }
    let status = match state.status {
        UnitStatus::Discovered => "discovered",
        UnitStatus::Recorded => "recorded",
        UnitStatus::Verified => "verified",
        UnitStatus::NotSupported => "not-supported",
    };
    let mut ata = json!({"workspace":session.workspace});
    if let Some(last_gate) = state.last_gate {
        ata["last_gate"] = json!(last_gate);
    }
    if !checkers.is_empty() {
        ata["checkers"] = json!(checkers);
    }
    let mut envelope = json!({
        "schema": "urn:ata-protocol:schema:agent-context:0",
        "unit": state.unit,
        "source": state.source,
        "tool": tool_name,
        "target": session.target,
        "status": status,
        "items": [],
        "text": [],
        "data": {},
    });
    envelope["items"] = Json::Array(items);
    envelope["data"]["ata"] = ata;
    Ok(envelope)
}

fn findings(mut report: CompareReport) -> Vec<Json> {
    let mut items = Vec::new();
    for point in report.points {
        for mut outcome in point.outcomes {
            if !matches!(outcome.status, Status::Mismatch | Status::DiffersAsAllowed) {
                // Accepted under another status: the comparison itself lists these.
                outcome.differences.clear();
            }
            let (severity, category, result, message) = match outcome.status {
                Status::Match if outcome.category == Category::MayDiffer => (
                    "info",
                    "ata/contract",
                    "match",
                    "Target matches the baseline under the allowed rule.",
                ),
                Status::Match | Status::Excluded => continue,
                Status::DiffersAsAllowed => (
                    "info",
                    "ata/contract",
                    "differs-as-allowed",
                    "Target differs within the allowed rule.",
                ),
                Status::MeetsNewExpectation => (
                    "info",
                    "ata/contract",
                    "meets-new-expectation",
                    "Target meets the approved expectation.",
                ),
                Status::MeetsRequirement => (
                    "info",
                    "ata/contract",
                    "meets-requirement",
                    "Target meets the approved requirement.",
                ),
                Status::Mismatch => (
                    "error",
                    "ata/mismatch",
                    "mismatch",
                    "Target differs from the expected observation.",
                ),
                Status::Missing => (
                    "error",
                    "ata/contract",
                    "mismatch",
                    "Target observation is missing.",
                ),
                Status::NotRun => (
                    "error",
                    "ata/contract",
                    "mismatch",
                    "Point was not verified.",
                ),
            };
            let contract = json!({"category":outcome.category.as_str(), "result":result});
            let location = |path: &str| json!({"scenario_id":point.scenario_id, "point":point.point, "path":path});
            if outcome.differences.is_empty() {
                let root;
                let path = match outcome.path.as_deref() {
                    Some(path) => path,
                    None => {
                        root = format!("{}:$", point.point);
                        &root
                    }
                };
                items.push(json!({
                    "severity":severity, "category":category, "contract":contract,
                    "location":location(path), "message":message,
                }));
            }
            for difference in outcome.differences {
                let expected_kind = if matches!(
                    outcome.category,
                    Category::MustChange | Category::NewRequirement
                ) {
                    "expectation"
                } else {
                    "baseline"
                };
                let diff_message = if outcome.status == Status::DiffersAsAllowed {
                    format!("Target differs as allowed: {}.", difference.kind.as_str())
                } else {
                    format!(
                        "Target comparison difference: {}.",
                        difference.kind.as_str()
                    )
                };
                let mut item = json!({
                    "severity":severity, "category":category, "contract":contract,
                    "location":location(&difference.path),
                    "message":diff_message,
                });
                let evidence = [
                    (expected_kind, difference.expected),
                    ("target", difference.actual),
                ]
                .into_iter()
                .filter_map(|(kind, value)| value.map(|value| json!({"kind":kind, "value":value})))
                .collect::<Vec<_>>();
                if !evidence.is_empty() {
                    item["evidence"] = Json::Array(evidence);
                }
                items.push(item);
            }
        }
    }
    // Receipt order can differ without changing which records were usable.
    report.unexpected.sort_unstable_by(|a, b| {
        (&a.scenario_id, &a.point, a.kind.as_str()).cmp(&(
            &b.scenario_id,
            &b.point,
            b.kind.as_str(),
        ))
    });
    for unexpected in report.unexpected {
        let mut item = json!({
            "severity":"error", "category":"ata/unexpected-observation",
            "message":format!("Unexpected verification record: {}.", unexpected.kind.as_str()),
        });
        if !unexpected.scenario_id.is_empty() {
            let mut location = json!({"scenario_id":unexpected.scenario_id});
            if let Some(point) = unexpected.point {
                location["path"] = json!(format!("{point}:$"));
                location["point"] = json!(point);
            }
            item["location"] = location;
        }
        items.push(item);
    }
    items
}

/// Merge a tool's stamped context contribution into the ATA envelope.
pub fn merge(mut envelope: Json, mut contribution: Json) -> Json {
    for key in ["items", "text"] {
        envelope[key]
            .as_array_mut()
            .expect("envelope array")
            .append(contribution[key].as_array_mut().expect("stamped array"));
    }
    envelope["data"]
        .as_object_mut()
        .expect("envelope data")
        .append(contribution["data"].as_object_mut().expect("stamped data"));
    envelope
}
