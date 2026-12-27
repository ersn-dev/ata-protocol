//! One gate attempt: kernel check statuses, evidence sealing, and the visible/hidden arm
//! split of plans, replies and comparison reports.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::{CopyScanReport, CopyScanStatus, ExecutionIsolation, ToolProvenance};
use ata_types::compare::{CompareReport, CompareRequest, ComparisonInForce, PlannedPoint};
use ata_types::contract::{Contract, Rule};
use ata_types::decisions::{AcceptedBy, Decisions};
use ata_types::independence::{
    ArmAgreement, CheckerKindSummary, CopyScanSummary, IndependenceFacts, SealedSummary,
};
use ata_types::json::{
    canonical_json, digest, parse_strict, serde_json::Value as Json, serde_json::json,
};
use ata_types::policy::{CheckPolicy, DefaultsProvenance, VerificationMode};
use ata_types::scenario::ExecutionReply;
use ata_types::sides::EvidenceItem;
use ata_types::state::{GateEvent, StagedObject};

use crate::decisions::Acceptance;
use crate::{EVIDENCE_SCHEMA, Kernel};

/// Kernel check statuses of one gate attempt.
pub(super) struct Checks {
    pub(super) bindings: &'static str,
    pub(super) baseline_reproduction: &'static str,
    pub(super) completeness: &'static str,
    pub(super) comparison: &'static str,
}

pub(crate) struct Attempt {
    pub(super) event: GateEvent,
    pub(super) source: String,
    /// The session target's prerequisite results; set only when every check passed.
    pub(super) required_commands: BTreeMap<String, String>,
    pub(super) tool: ToolProvenance,
    pub(super) checks: Checks,
    /// The configured checks of this gate and the inputs they select, until they are reported.
    pub(super) pending_checks: Option<(BTreeMap<String, CheckPolicy>, Vec<String>)>,
    pub(super) plan: Option<String>,
    pub(super) full_plan: Option<String>,
    pub(super) observations: Option<String>,
    pub(super) full_observations: Option<String>,
    pub(super) original_observations: Option<String>,
    pub(super) full_original_observations: Option<String>,
    pub(super) contract_state: Json,
    pub(super) warnings: Vec<String>,
    pub(super) report: Option<CompareReport>,
    pub(super) hidden_report: Option<CompareReport>,
    pub(super) hidden_reason: Option<String>,
    pub(super) hidden_ids: BTreeSet<String>,
    pub(super) hidden_commitment: Option<String>,
    pub(super) hidden_status: &'static str,
    pub(super) sealed_report: Option<CompareReport>,
    pub(super) sealed: SealedSummary,
    pub(super) revealed_batch: Option<(String, String)>,
    /// Private key and content that replace the sealed batches once the event is committed.
    pub(super) spent_store: Option<(String, String)>,
    pub(super) public_items: Vec<EvidenceItem>,
    pub(super) full_items: Vec<EvidenceItem>,
    pub(super) full_reasons: Vec<String>,
    pub(super) comparison_in_force: ComparisonInForce,
    pub(super) errors_checked_by_kind_only: u64,
    pub(super) mode: VerificationMode,
    pub(super) defaults: DefaultsProvenance,
    pub(super) isolation: ExecutionIsolation,
    pub(super) copy_scan: Option<CopyScanReport>,
}

/// Sealed outputs of a completed gate attempt.
pub(crate) struct FinishedAttempt {
    pub(crate) event: GateEvent,
    pub(crate) objects: Vec<StagedObject>,
    pub(crate) report: Option<CompareReport>,
    pub(crate) sealed_report: Option<CompareReport>,
    pub(crate) private_bundle: Option<String>,
    pub(crate) spent_store: Option<(String, String)>,
    pub(crate) comparison_in_force: ComparisonInForce,
    pub(crate) errors_checked_by_kind_only: u64,
    pub(crate) independence: IndependenceFacts,
    pub(crate) sealed: SealedSummary,
    pub(crate) isolation: ExecutionIsolation,
    pub(crate) copy_scan: CopyScanSummary,
    pub(crate) checkers: Vec<CheckerKindSummary>,
    pub(crate) arms: Vec<ArmAgreement>,
    pub(crate) defaults: DefaultsProvenance,
    pub(crate) decisions: Decisions,
    pub(crate) hidden_differences: Option<BTreeMap<AcceptedBy, u64>>,
}

impl Attempt {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        event: GateEvent,
        source: String,
        tool: ToolProvenance,
        contract_state: Json,
        comparison_in_force: ComparisonInForce,
        mode: VerificationMode,
        isolation: ExecutionIsolation,
        copy_scan: Option<CopyScanReport>,
    ) -> Self {
        Self {
            event,
            source,
            required_commands: BTreeMap::new(),
            tool,
            checks: Checks {
                bindings: "not-run",
                baseline_reproduction: "not-run",
                completeness: "not-run",
                comparison: "not-run",
            },
            pending_checks: None,
            plan: None,
            full_plan: None,
            observations: None,
            full_observations: None,
            original_observations: None,
            full_original_observations: None,
            contract_state,
            warnings: Vec::new(),
            report: None,
            hidden_report: None,
            hidden_reason: None,
            hidden_ids: BTreeSet::new(),
            hidden_commitment: None,
            hidden_status: "not-run",
            sealed_report: None,
            sealed: SealedSummary::not_run(),
            revealed_batch: None,
            spent_store: None,
            public_items: Vec::new(),
            full_items: Vec::new(),
            full_reasons: Vec::new(),
            comparison_in_force,
            errors_checked_by_kind_only: 0,
            mode,
            defaults: DefaultsProvenance::default(),
            isolation,
            copy_scan,
        }
    }

    pub(super) fn reason(&mut self, reason: impl Into<String>) {
        let reason = reason.into();
        self.full_reasons.push(reason.clone());
        self.event.reasons.push(reason);
    }

    pub(super) fn reason_split(
        &mut self,
        public_reason: impl Into<String>,
        full_reason: impl Into<String>,
    ) {
        self.event.reasons.push(public_reason.into());
        self.full_reasons.push(full_reason.into());
    }

    pub(super) fn reasons(&self) -> &[String] {
        &self.event.reasons
    }

    /// Report that no sealed input runs. Whether the gate fails for it is up to the caller.
    pub(super) fn sealed_unavailable(&mut self, reason: String) {
        self.sealed.status = "unavailable".into();
        self.sealed.reason = Some(reason);
    }

    /// Seal the attempt: the evidence report addresses the plan and replay records, and names
    /// who accepted what it shows.
    pub(crate) fn finish(
        mut self,
        at: String,
        mut decisions: Decisions,
        acceptance: &Acceptance,
    ) -> FinishedAttempt {
        for report in [
            &mut self.report,
            &mut self.hidden_report,
            &mut self.sealed_report,
        ]
        .into_iter()
        .flatten()
        {
            acceptance.stamp(report);
            report.count_accepted(decisions.differences.get_or_insert_default());
        }
        let hidden_differences = self.hidden_report.as_ref().map(|hidden| {
            let mut counts = BTreeMap::new();
            hidden.count_accepted(&mut counts);
            counts
        });
        let event = &mut self.event;
        event.passed = event.reasons.is_empty();
        event.at = at;
        event.plan_digest = self.plan.as_deref().map(digest);
        event.observations_digest = self.observations.as_deref().map(digest);
        let mut bound = serde_json_map();
        if let Some(baseline) = &event.baseline_digest {
            bound.insert("baseline-set".into(), json!(baseline));
        }
        if let Some(contract) = &event.contract_digest {
            bound.insert("contract".into(), json!(contract));
        }
        if let Some(policy) = &event.policy_digest {
            bound.insert("policy".into(), json!(policy));
        }
        let mut sealed = json!(self.sealed);
        if let Some(revealed_digest) = &event.revealed_digest {
            sealed["revealed_digest"] = json!(revealed_digest);
        }
        let mut independence = json!({
            "sealed": sealed,
            "execution_isolation": {
                "method": self.isolation.method.as_str(),
                "original_absent_checked": self.isolation.original_absent_checked,
            },
        });
        if let Some(commitment) = &self.hidden_commitment {
            independence["hidden"] = json!({
                "commitment_digest": commitment,
                "status": self.hidden_status,
            });
        }
        let status = self
            .copy_scan
            .as_ref()
            .map_or(CopyScanStatus::NotRun, |scan| scan.status);
        let mut scan_obj = json!({ "status": status.as_str() });
        if let Some(scan) = &self.copy_scan {
            if let Some(fp_digest) = &scan.fingerprints_digest {
                scan_obj["fingerprints_digest"] = json!(fp_digest);
            }
            if let Some(reason) = &scan.reason {
                scan_obj["reason"] = json!(reason);
            }
            if !scan.matches.is_empty() {
                scan_obj["matches"] = json!(
                    scan.matches
                        .iter()
                        .map(|m| {
                            json!({
                                "target_path": m.target_path,
                                "original_path": m.original_path,
                                "snippet": m.snippet,
                                "kind": m.kind.as_str(),
                            })
                        })
                        .collect::<Vec<_>>()
                );
            }
            if !scan.too_small_files.is_empty() {
                scan_obj["too_small_files"] = json!(scan.too_small_files);
            }
        }
        independence["copy_scan"] = scan_obj;
        let mut arms = Vec::new();
        if let Some(visible) = &self.report {
            arms.push(visible.to_json());
        }
        if let Some(hidden) = &self.hidden_report {
            let mut hidden_arm = json!({
                "kind": "hidden",
                "counts": hidden.counts(),
                "points": [],
                "unapplied": [],
            });
            if let Some(reason) = &self.hidden_reason {
                hidden_arm["reason"] = json!(reason);
            }
            arms.push(hidden_arm);
        }
        if let Some(sealed) = &self.sealed_report {
            arms.push(sealed.to_json());
        }
        let defaults_json = json!({
            "contract": self.defaults.contract.as_str(),
            "policy": self.defaults.policy.as_str(),
            "checkers": self.defaults.checkers.as_str(),
        });
        let checks = &self.checks;
        let mut report = json!({
            "schema": EVIDENCE_SCHEMA,
            "inputs_digest": event.inputs_digest,
            "source": self.source,
            "tool": self.tool,
            "mode": self.mode.as_str(),
            "defaults": defaults_json.clone(),
            "decisions": decisions,
            "passed": event.passed,
            "bound": bound,
            "contract": self.contract_state,
            "kernel_checks": {
                "bindings": checks.bindings,
                "baseline_reproduction": checks.baseline_reproduction,
                "completeness": checks.completeness,
                "comparison": checks.comparison,
            },
            "independence": independence.clone(),
            "items": self.public_items.iter().map(EvidenceItem::to_json).collect::<Vec<_>>(),
            "arms": arms,
        });
        let required_commands = (!self.required_commands.is_empty()).then(|| {
            Json::Object(
                self.required_commands
                    .iter()
                    .map(|(name, stdout)| (name.clone(), json!({ "stdout": stdout })))
                    .collect(),
            )
        });
        if let Some(results) = &required_commands {
            report["required_commands"] = results.clone();
        }
        if let Some(plan) = &event.plan_digest {
            report["arm_plan_digest"] = json!(plan);
        }
        if let Some(observations) = &event.observations_digest {
            report["target_observations_digest"] = json!(observations);
        }
        let original_digest = self.original_observations.as_deref().map(digest);
        if let Some(digest) = &original_digest {
            report["original_observations_digest"] = json!(digest);
        }
        if !event.reasons.is_empty() {
            report["reasons"] = json!(event.reasons);
        }
        if event.forced {
            report["forced"] = json!(true);
        }
        if self.report.is_some() || self.hidden_report.is_some() || self.sealed_report.is_some() {
            let mut combined: BTreeMap<String, u64> = BTreeMap::new();
            for arm in self
                .report
                .iter()
                .chain(self.hidden_report.iter())
                .chain(self.sealed_report.iter())
            {
                for (status, n) in arm.counts() {
                    *combined.entry(status.to_owned()).or_default() += n as u64;
                }
            }
            event.counts = combined;
        }
        let mut public_warnings = self.warnings.clone();
        if self.report.is_some() || self.sealed_report.is_some() || !public_warnings.is_empty() {
            public_warnings.extend(
                self.report
                    .iter()
                    .chain(self.sealed_report.iter())
                    .flat_map(|r| r.warnings.iter().cloned()),
            );
            report["warnings"] = json!(public_warnings);
        }

        let private_bundle = self.full_plan.as_ref().map(|full_plan| {
            let mut full_arms = Vec::new();
            if let Some(visible) = &self.report {
                full_arms.push(visible.to_json());
            }
            if let Some(hidden) = &self.hidden_report {
                full_arms.push(hidden.to_json());
            }
            if let Some(sealed) = &self.sealed_report {
                full_arms.push(sealed.to_json());
            }
            let mut full_report = json!({
                "schema": EVIDENCE_SCHEMA,
                "inputs_digest": event.inputs_digest,
                "source": self.source,
                "tool": self.tool,
                "mode": self.mode.as_str(),
                "defaults": defaults_json,
                "decisions": decisions,
                "passed": event.passed,
                "bound": bound,
                "contract": self.contract_state,
                "kernel_checks": {
                    "bindings": checks.bindings,
                    "baseline_reproduction": checks.baseline_reproduction,
                    "completeness": checks.completeness,
                    "comparison": checks.comparison,
                },
                "independence": independence,
                "items": self.full_items.iter().map(EvidenceItem::to_json).collect::<Vec<_>>(),
                "arms": full_arms,
                "arm_plan_digest": digest(full_plan),
            });
            if let Some(results) = required_commands {
                full_report["required_commands"] = results;
            }
            if let Some(full_obs) = &self.full_observations {
                full_report["target_observations_digest"] = json!(digest(full_obs));
            }
            if let Some(full_orig) = &self.full_original_observations {
                full_report["original_observations_digest"] = json!(digest(full_orig));
            }
            if !self.full_reasons.is_empty() {
                full_report["reasons"] = json!(self.full_reasons);
            }
            if event.forced {
                full_report["forced"] = json!(true);
            }
            let mut full_warnings = self.warnings;
            if self.report.is_some()
                || self.hidden_report.is_some()
                || self.sealed_report.is_some()
                || !full_warnings.is_empty()
            {
                full_warnings.extend(
                    self.report
                        .iter()
                        .chain(self.hidden_report.iter())
                        .chain(self.sealed_report.iter())
                        .flat_map(|r| r.warnings.iter().cloned()),
                );
                full_report["warnings"] = json!(full_warnings);
            }
            let hidden_list: Vec<&str> = self.hidden_ids.iter().map(String::as_str).collect();
            let bundle = json!({
                "hidden_commitment": self.hidden_commitment,
                "hidden_ids": hidden_list,
                "full_plan": parse_strict(full_plan).expect("full plan is valid JSON"),
                "full_target_observations": self.full_observations.as_deref().map(|s| parse_strict(s).expect("full target observations are valid JSON")),
                "full_original_observations": self.full_original_observations.as_deref().map(|s| parse_strict(s).expect("full original observations are valid JSON")),
                "full_report": full_report,
            });
            canonical_json(&bundle).expect("private bundle is canonicalizable")
        });

        let layers = crate::independence::gate_layers_from_report(&report, event.passed);
        let report = canonical_json(&report).expect("report is canonicalizable");
        let report_digest = digest(&report);
        event.report_digest = Some(report_digest.clone());
        let objects = [
            event.plan_digest.clone().zip(self.plan),
            event.observations_digest.clone().zip(self.observations),
            original_digest.zip(self.original_observations),
            self.revealed_batch,
            Some((report_digest, report)),
        ]
        .into_iter()
        .flatten()
        .map(|(digest, text)| StagedObject::text(digest, text))
        .collect();
        FinishedAttempt {
            event: self.event,
            objects,
            report: self.report,
            sealed_report: self.sealed_report,
            private_bundle,
            spent_store: self.spent_store,
            comparison_in_force: self.comparison_in_force,
            errors_checked_by_kind_only: self.errors_checked_by_kind_only,
            independence: layers.independence,
            sealed: layers.sealed,
            isolation: layers.execution_isolation,
            copy_scan: layers.copy_scan,
            checkers: layers.checkers,
            arms: layers.arms,
            defaults: self.defaults,
            decisions,
            hidden_differences,
        }
    }
}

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

pub(crate) fn split_reply(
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

fn serde_json_map() -> ata_types::json::serde_json::Map<String, Json> {
    ata_types::json::serde_json::Map::new()
}
