//! Visible/hidden arm planning and comparison.

use std::collections::BTreeSet;

use ata_types::compare::{CompareReport, CompareRequest, PlannedPoint};
use ata_types::contract::{Contract, Rule};
use ata_types::json::{canonical_json, serde_json::json};
use ata_types::scenario::ExecutionReply;

use crate::Kernel;

pub(super) fn build_arm_plans(
    plan_points: &[PlannedPoint],
    hidden_ids: &BTreeSet<String>,
    commitment: Option<&str>,
) -> (String, Option<String>) {
    let point_json = |p: &PlannedPoint| {
        json!({
            "scenario_id": p.scenario_id,
            "point": p.point,
            "components": p.components,
        })
    };
    let Some(commitment) = commitment else {
        let plan = json!({
            "arms": [{
                "kind": "visible",
                "points": plan_points.iter().map(point_json).collect::<Vec<_>>(),
            }]
        });
        return (
            canonical_json(&plan).expect("plan is canonicalizable"),
            None,
        );
    };
    let mut visible_points = Vec::new();
    let mut hidden_points = Vec::new();
    for point in plan_points {
        if hidden_ids.contains(&point.scenario_id) {
            hidden_points.push(point_json(point));
        } else {
            visible_points.push(point_json(point));
        }
    }
    let hidden_count = hidden_points.len();
    let full_plan = json!({
        "arms": [
            {"kind": "visible", "points": visible_points},
            {"kind": "hidden", "points": hidden_points},
        ]
    });
    let public_plan = json!({
        "arms": [
            {"kind": "visible", "points": visible_points},
            {"kind": "hidden", "commitment_digest": commitment, "count": hidden_count},
        ]
    });
    (
        canonical_json(&public_plan).expect("public plan is canonicalizable"),
        Some(canonical_json(&full_plan).expect("full plan is canonicalizable")),
    )
}

impl Kernel {
    pub(super) fn compare_arm(
        &self,
        plan: Vec<PlannedPoint>,
        contract: &Contract,
        reply: Option<ExecutionReply>,
        arm_kind: &str,
        omit_rule: impl Fn(&Rule) -> bool,
    ) -> CompareReport {
        let mut report = self.comparator.compare(CompareRequest {
            plan,
            contract: contract.clone(),
            reply,
        });
        report.arm_kind = arm_kind.to_owned();
        let omit: BTreeSet<&str> = contract
            .rules
            .iter()
            .filter(|rule| omit_rule(rule))
            .map(|rule| rule.id.as_str())
            .collect();
        report.unapplied.retain(|id| !omit.contains(id.as_str()));
        report
    }

    pub(crate) fn compare_arms(
        &self,
        plan: Vec<PlannedPoint>,
        contract: &Contract,
        reply: Option<ExecutionReply>,
        hidden_ids: &BTreeSet<String>,
    ) -> (CompareReport, CompareReport) {
        let mut visible_plan = Vec::new();
        let mut hidden_plan = Vec::new();
        for point in plan {
            if hidden_ids.contains(&point.scenario_id) {
                hidden_plan.push(point);
            } else {
                visible_plan.push(point);
            }
        }
        let (visible_reply, hidden_reply) = match reply {
            Some(reply) => {
                let (v, h) = split_reply(reply, hidden_ids);
                (Some(v), Some(h))
            }
            None => (None, None),
        };
        let mut visible_report =
            self.compare_arm(visible_plan, contract, visible_reply, "visible", |rule| {
                rule.scenario
                    .as_ref()
                    .is_some_and(|id| hidden_ids.contains(id))
            });
        visible_report
            .warnings
            .retain(|warning| !hidden_ids.iter().any(|id| warning.contains(id.as_str())));
        let hidden_report =
            self.compare_arm(hidden_plan, contract, hidden_reply, "hidden", |rule| {
                rule.scenario
                    .as_ref()
                    .is_some_and(|id| !hidden_ids.contains(id))
            });
        (visible_report, hidden_report)
    }
}

fn split_reply(
    reply: ExecutionReply,
    hidden_ids: &BTreeSet<String>,
) -> (ExecutionReply, ExecutionReply) {
    let mut visible = ExecutionReply::default();
    let mut hidden = ExecutionReply::default();
    for obs in reply.observations {
        if hidden_ids.contains(&obs.scenario_id) {
            hidden.observations.push(obs);
        } else {
            visible.observations.push(obs);
        }
    }
    for failure in reply.failures {
        if hidden_ids.contains(&failure.scenario_id) {
            hidden.failures.push(failure);
        } else {
            visible.failures.push(failure);
        }
    }
    (visible, hidden)
}
