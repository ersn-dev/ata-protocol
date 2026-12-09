use ata_types::compare::{CompareReport, CompareRequest};
use ata_types::json::{
    canonical_json, digest, parse_strict, serde_json::Value as Json, serde_json::json,
    validate_plain,
};
use ata_types::scenario::{ExecutionReply, PointObservation, canonical_observation};
use ata_types::state::{GateEvent, StagedObject};

use crate::context::Context;
use crate::scope::{combined_plan, combined_scenarios, validate_contract_in_scope};
use crate::{EVIDENCE_SCHEMA, Kernel, role};

impl Kernel {
    pub(super) fn gate_checks(&mut self, unit: &str, ctx: &Context, attempt: &mut Attempt) {
        let contract = match ctx.active_contract(unit) {
            Ok(contract) => contract,
            Err(err) => {
                attempt.checks.bindings = "fail";
                return attempt.reason(err.to_string());
            }
        };
        attempt.event.contract = contract.digest();
        let baseline = match ctx.ledger.record(unit) {
            Some((_, baseline_digest)) => match ctx.baseline_set(baseline_digest) {
                Ok(set) => {
                    attempt.event.baseline = Some(baseline_digest.to_owned());
                    Some(set)
                }
                Err(err) => return attempt.reason(err.to_string()),
            },
            None if ctx.ledger.untrusted_record(unit) => {
                return attempt
                    .reason("historical baseline is unauthenticated; restore or adopt it instead");
            }
            None if ctx.history.recovery.is_some() => {
                return attempt.reason(
                    "baseline-free verification requires explicit confirmation after recovery",
                );
            }
            None if contract.digest().is_some() && !contract.scenarios.is_empty() => None,
            None => {
                attempt.reason("no trusted baseline for this scope");
                return;
            }
        };
        if let Err(err) = validate_contract_in_scope(&contract, baseline.as_ref()) {
            attempt.checks.bindings = "fail";
            return attempt.reason(err.to_string());
        }
        let scenarios = combined_scenarios(baseline.as_ref(), &contract);
        if let Err(err) = self.check_observes(&scenarios) {
            attempt.checks.bindings = "fail";
            return attempt.reason(err.to_string());
        }
        let source_revision = if let Some(baseline) = &baseline {
            let source_revision = match self.source.revision(unit.to_owned()) {
                Ok(revision) => revision,
                Err(err) => return attempt.reason(role("source.revision", err).to_string()),
            };
            attempt.event.source_revision = Some(source_revision.clone());
            if source_revision != baseline.revision {
                attempt.checks.bindings = "fail";
                return attempt.reason("stale original revision");
            }
            attempt.checks.bindings = "pass";

            // Bind the same original inputs; only approved exclusions relax observation equality.
            let mut sets = match self.record_original(
                vec![unit.to_owned()],
                Some(&mut attempt.original_observations),
            ) {
                Ok(sets) => sets,
                Err(err) => {
                    attempt.checks.baseline_reproduction = "fail";
                    return attempt.reason(err.to_string());
                }
            };
            let original = sets.pop().expect("one recording for one unit");
            if original.scope != baseline.scope
                || original.revision != baseline.revision
                || !original
                    .scenarios
                    .iter()
                    .map(|scenario| &scenario.scenario_id)
                    .eq(baseline
                        .scenarios
                        .iter()
                        .map(|scenario| &scenario.scenario_id))
            {
                attempt.checks.baseline_reproduction = "fail";
                return attempt.reason("original recording does not reproduce the baseline");
            }
            let reproduced = self.comparator.reproduce(CompareRequest {
                plan: crate::scope::baseline_plan(baseline),
                contract: contract.clone(),
                reply: Some(ExecutionReply {
                    observations: original.observations,
                    failures: Vec::new(),
                }),
            });
            if !reproduced.complete() || !reproduced.no_mismatch() {
                attempt.checks.baseline_reproduction = "fail";
                attempt.warnings = reproduced.warnings;
                return attempt.reason("original recording does not reproduce the baseline");
            }
            attempt.checks.baseline_reproduction = "pass";
            Some(source_revision)
        } else {
            attempt.checks.bindings = "pass";
            attempt.checks.baseline_reproduction = "not-applicable";
            None
        };

        let plan_points = combined_plan(baseline.as_ref(), &contract);
        let plan = json!({"arms": [{"kind": "visible", "points": plan_points.iter().map(|p| json!({
            "scenario_id": p.scenario_id, "point": p.point, "components": p.components,
        })).collect::<Vec<_>>()}]});
        attempt.plan = Some(canonical_json(&plan).expect("plan is canonicalizable"));
        let revision = match self.target.prepare(unit.to_owned()) {
            Ok(revision) => revision,
            Err(err) => {
                // The plan is frozen: report every planned point as not-run.
                attempt.report = Some(self.comparator.compare(CompareRequest {
                    plan: plan_points,
                    contract,
                    reply: None,
                }));
                return attempt.reason(role("target.prepare", err).to_string());
            }
        };
        attempt.event.target_revision = Some(revision.clone());
        let (run, records, report) = self.replay(
            unit,
            revision.clone(),
            &scenarios,
            baseline.as_ref(),
            contract,
            true,
        );
        attempt.observations = Some(records.unwrap_or_else(|| "[]".into()));
        let reached = run.is_ok();
        if let Err(err) = run {
            attempt.reason(err);
        }
        if report.complete() {
            attempt.checks.completeness = "pass";
        } else {
            attempt.checks.completeness = "fail";
            attempt.reason(
                "port observations are incomplete: missing, unexpected or unusable records",
            );
        }
        attempt.checks.comparison = if !report.no_mismatch() {
            "fail"
        } else if reached {
            "pass"
        } else {
            "not-run"
        };
        if !report.no_mismatch() {
            attempt.reason("mismatches outside the approved contract");
        }
        if report.assertions() == 0 {
            attempt.reason("the report evaluates no behavioral assertion");
        }
        attempt.report = Some(report);
        if !attempt.reasons().is_empty() {
            return;
        }

        let mut required = self.target.identity().checks;
        match self.target.check(unit.to_owned(), revision.clone()) {
            Err(err) => return attempt.reason(role("target.check", err).to_string()),
            Ok(mut checks) => {
                required.sort_unstable();
                checks.sort_unstable_by(|left, right| left.id.cmp(&right.id));
                if required.windows(2).any(|pair| pair[0] == pair[1])
                    || !checks.iter().map(|check| &check.id).eq(required.iter())
                {
                    attempt.reason("target checks did not match the required check ids");
                } else {
                    for check in checks.into_iter().filter(|check| !check.passed) {
                        let detail = check
                            .detail
                            .as_deref()
                            .map_or_else(String::new, |detail| format!(": {detail}"));
                        attempt.reason(format!("check {:?} failed{detail}", check.id));
                    }
                }
            }
        }
        if !attempt.reasons().is_empty() {
            return;
        }
        if let Some(source_revision) = source_revision {
            match self.source.revision(unit.to_owned()) {
                Ok(after) if after == source_revision => {}
                Ok(_) => attempt.reason("original revision changed during gate"),
                Err(err) => attempt.reason(role("source.revision", err).to_string()),
            }
        }
        match self.target.revision(unit.to_owned()) {
            Ok(after) if after == revision => {}
            Ok(_) => attempt.reason("target revision changed during gate"),
            Err(err) => attempt.reason(role("target.revision", err).to_string()),
        }
    }
}

/// Kernel check statuses of one gate attempt.
struct Checks {
    bindings: &'static str,
    baseline_reproduction: &'static str,
    completeness: &'static str,
    comparison: &'static str,
}

pub(super) struct Attempt {
    event: GateEvent,
    checks: Checks,
    plan: Option<String>,
    observations: Option<String>,
    original_observations: Option<String>,
    contract_state: Json,
    warnings: Vec<String>,
    report: Option<CompareReport>,
}

impl Attempt {
    pub(super) fn new(event: GateEvent, contract_state: Json) -> Self {
        Self {
            event,
            checks: Checks {
                bindings: "not-run",
                baseline_reproduction: "not-run",
                completeness: "not-run",
                comparison: "not-run",
            },
            plan: None,
            observations: None,
            original_observations: None,
            contract_state,
            warnings: Vec::new(),
            report: None,
        }
    }

    fn reason(&mut self, reason: impl Into<String>) {
        self.event.reasons.push(reason.into());
    }

    fn reasons(&self) -> &[String] {
        &self.event.reasons
    }

    /// Seal the attempt: the evidence report addresses the plan and replay records.
    pub(super) fn finish(
        mut self,
        at: String,
    ) -> (GateEvent, Vec<StagedObject>, Option<CompareReport>) {
        let event = &mut self.event;
        event.passed = event.reasons.is_empty();
        event.at = at;
        event.plan = self.plan.as_deref().map(digest);
        event.observations = self.observations.as_deref().map(digest);
        let mut bound = serde_json_map();
        if let Some(baseline) = &event.baseline {
            bound.insert("baseline-set".into(), json!(baseline));
        }
        if let Some(contract) = &event.contract {
            bound.insert("contract".into(), json!(contract));
        }
        let checks = &self.checks;
        let mut report = json!({
            "schema": EVIDENCE_SCHEMA,
            "context": event.context,
            "passed": event.passed,
            "bound": bound,
            "contract": self.contract_state,
            "kernel_checks": {
                "bindings": checks.bindings,
                "baseline_reproduction": checks.baseline_reproduction,
                "completeness": checks.completeness,
                "comparison": checks.comparison,
            },
            "independence": {"fresh": false, "independent_generators": [], "execution_isolation": false},
            "items": [],
            "arms": self.report.iter().map(CompareReport::to_json).collect::<Vec<_>>(),
        });
        if let Some(plan) = &event.plan {
            report["arm_plan"] = json!(plan);
        }
        if let Some(observations) = &event.observations {
            report["port_observations"] = json!(observations);
        }
        let original_digest = self.original_observations.as_deref().map(digest);
        if let Some(digest) = &original_digest {
            report["original_observations"] = json!(digest);
        }
        if !event.reasons.is_empty() {
            report["reasons"] = json!(event.reasons);
        }
        if let Some(compare) = &self.report {
            event.counts = compare
                .counts()
                .into_iter()
                .map(|(status, n)| (status.to_owned(), n as u64))
                .collect();
        }
        if self.report.is_some() || !self.warnings.is_empty() {
            self.warnings
                .extend(self.report.iter().flat_map(|r| r.warnings.iter().cloned()));
            report["warnings"] = json!(self.warnings);
        }
        let report = canonical_json(&report).expect("report is canonicalizable");
        let report_digest = digest(&report);
        event.report = Some(report_digest.clone());
        let objects = [
            event.plan.clone().zip(self.plan),
            event.observations.clone().zip(self.observations),
            original_digest.zip(self.original_observations),
            Some((report_digest, report)),
        ]
        .into_iter()
        .flatten()
        .map(|(digest, text)| StagedObject { digest, text })
        .collect();
        (self.event, objects, self.report)
    }
}

fn canonicalize_observation(value: &mut Json) -> Result<(), String> {
    *value = canonical_observation(value)?;
    Ok(())
}

fn canonicalize_report_arms(arms: &mut Json) -> Result<(), String> {
    let arms = arms.as_array_mut().ok_or("expected an array")?;
    for arm in arms {
        let members = arm.as_object_mut().ok_or("expected an object")?;
        for (key, value) in members {
            if key == "points" {
                let points = value.as_array_mut().ok_or("expected an array")?;
                for point in points {
                    let point_members = point.as_object_mut().ok_or("expected an object")?;
                    for (pkey, pvalue) in point_members {
                        match pkey.as_str() {
                            "baseline" | "port" => canonicalize_observation(pvalue)?,
                            "outcomes" => {
                                let outcomes = pvalue.as_array_mut().ok_or("expected an array")?;
                                for outcome in outcomes {
                                    let outcome_members =
                                        outcome.as_object_mut().ok_or("expected an object")?;
                                    for (okey, ovalue) in outcome_members {
                                        if okey == "expectation" {
                                            canonicalize_observation(ovalue)?;
                                        } else {
                                            validate_plain(ovalue)?;
                                        }
                                    }
                                }
                            }
                            _ => validate_plain(pvalue)?,
                        }
                    }
                }
            } else {
                validate_plain(value)?;
            }
        }
    }
    Ok(())
}

pub(super) fn original_observations(report: &str) -> Result<Option<String>, String> {
    let mut report_json = parse_strict(report).map_err(|err| err.to_string())?;
    let members = report_json.as_object_mut().ok_or("expected an object")?;
    for (key, value) in members {
        if key == "arms" {
            canonicalize_report_arms(value)?;
        } else {
            validate_plain(value)?;
        }
    }
    let canonical = canonical_json(&report_json)?;
    if canonical != report {
        return Err("gate report is not canonical".into());
    }
    report_json
        .get("original_observations")
        .map(|value| {
            value
                .as_str()
                .filter(|address| {
                    address.strip_prefix("sha256:").is_some_and(|hex| {
                        hex.len() == 64
                            && hex
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    })
                })
                .map(str::to_owned)
                .ok_or_else(|| "invalid original observations digest".to_owned())
        })
        .transpose()
}

pub(super) fn record_text(
    reply: &mut ExecutionReply,
) -> Result<String, ata_types::value::DecodeError> {
    let mut text = String::from("[");
    for (index, record) in reply.observations.iter_mut().enumerate() {
        if index != 0 {
            text.push(',');
        }
        text.push_str(&record.take_received_canonical()?);
    }
    text.push(']');
    Ok(text)
}

pub(super) fn validate_replay_records(text: &str) -> Result<(), String> {
    let json = parse_strict(text).map_err(|err| err.to_string())?;
    let records = json.as_array().ok_or("replay records must be an array")?;
    let mut canonical = String::from("[");
    for (index, record) in records.iter().enumerate() {
        let decoded = match record.get("schema") {
            // The host vetted any prototype schema alias on receipt.
            Some(schema) => PointObservation::from_json_with_schema(
                record,
                schema.as_str().ok_or("record schema must be a string")?,
            ),
            None => PointObservation::from_json(record, false),
        };
        if index != 0 {
            canonical.push(',');
        }
        canonical.push_str(
            &decoded
                .and_then(|mut record| record.take_received_canonical())
                .map_err(|err| err.to_string())?,
        );
    }
    canonical.push(']');
    if canonical != text {
        return Err("replay records are not canonical".into());
    }
    Ok(())
}

fn serde_json_map() -> ata_types::json::serde_json::Map<String, Json> {
    ata_types::json::serde_json::Map::new()
}
