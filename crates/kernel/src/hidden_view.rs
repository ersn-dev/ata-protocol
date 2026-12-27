//! The hidden inputs of the latest gate and their results, read back for the user from the bundle
//! that the gate kept in private storage.

use std::collections::BTreeSet;

use ata_types::api::{ApiError, GateResponse, UnitRequest};
use ata_types::compare::CompareReport;
use ata_types::json::{parse_strict, serde_json::Value as Json};
use ata_types::scenario::Scenario;

use crate::{Kernel, invalid};

/// What the latest gate of a unit hid. Only for the user, never for an agent.
#[derive(Debug, Clone)]
pub struct HiddenView {
    /// Unit id.
    pub unit: String,
    /// As in [`crate::LatestGate::stale_reasons`].
    pub stale_reasons: Vec<String>,
    /// As in [`crate::LatestGate::target_unknown`].
    pub target_unknown: bool,
    /// What there is to show.
    pub found: HiddenFound,
}

/// Whether the hidden part of a gate can be shown.
#[derive(Debug, Clone)]
pub enum HiddenFound {
    /// The unit has no trusted gate.
    NoGate,
    /// The policy of the gate hid no input.
    NothingHidden,
    /// Inputs were hidden, but the private bundle is not on this machine.
    NotHere,
    /// The hidden part of the gate.
    Part(HiddenPart),
}

/// The hidden part of one gate.
#[derive(Debug, Clone)]
pub struct HiddenPart {
    /// When the gate ended.
    pub at: String,
    /// Whether the whole gate passed.
    pub passed: bool,
    /// The hidden inputs, in recording order. Never an unused sealed input.
    pub scenarios: Vec<Scenario>,
    /// Their results with every point; `None` when the gate ended before it ran them.
    pub report: Option<CompareReport>,
}

impl Kernel {
    /// The hidden part of the latest trusted gate. Runs nothing and writes nothing.
    pub fn hidden_view(&mut self, request: UnitRequest) -> Result<HiddenView, ApiError> {
        self.require_user()?;
        let unit = request.unit.clone();
        let Some(latest) = self.latest_gate(request)? else {
            return Ok(HiddenView {
                unit,
                stale_reasons: Vec::new(),
                target_unknown: false,
                found: HiddenFound::NoGate,
            });
        };
        let found = self.hidden_found(latest.response)?;
        Ok(HiddenView {
            unit,
            stale_reasons: latest.stale_reasons,
            target_unknown: latest.target_unknown,
            found,
        })
    }

    /// Read the hidden part of `gate` from the bundle that it kept in private storage.
    fn hidden_found(&mut self, gate: GateResponse) -> Result<HiddenFound, ApiError> {
        let Some(arm) = gate.arms.iter().find(|arm| arm.kind == "hidden") else {
            return Ok(HiddenFound::NothingHidden);
        };
        let ran = arm.status != "not-run";
        let event = gate.event;
        let (Some(report_digest), Some(baseline_digest)) =
            (&event.report_digest, &event.baseline_digest)
        else {
            return Err(invalid("a gate that hid inputs does not address them"));
        };
        let ctx = self.open()?;
        let key = format!("gate-{}", report_digest.trim_start_matches("sha256:"));
        let Some(text) = ctx.tx.get_private(key)? else {
            return Ok(HiddenFound::NotHere);
        };
        let malformed = || invalid("invalid private gate bundle");
        let bundle = parse_strict(&text).map_err(|_| malformed())?;
        let ids = bundle
            .get("hidden_ids")
            .and_then(Json::as_array)
            .ok_or_else(malformed)?;
        let ids: BTreeSet<&str> = ids
            .iter()
            .map(|id| id.as_str().ok_or_else(malformed))
            .collect::<Result<_, _>>()?;
        let report = match ran {
            true => {
                let arms = bundle.get("full_report").and_then(|r| r.get("arms"));
                let arm = arms
                    .and_then(Json::as_array)
                    .and_then(|arms| {
                        arms.iter()
                            .find(|arm| arm.get("kind").and_then(Json::as_str) == Some("hidden"))
                    })
                    .ok_or_else(malformed)?;
                Some(CompareReport::from_json(arm).ok_or_else(malformed)?)
            }
            false => None,
        };
        let mut scenarios = ctx.baseline_set(baseline_digest)?.scenarios;
        scenarios.retain(|scenario| ids.contains(scenario.scenario_id.as_str()));
        if scenarios.len() != ids.len() {
            return Err(malformed());
        }
        Ok(HiddenFound::Part(HiddenPart {
            at: event.at,
            passed: event.passed,
            scenarios,
            report,
        }))
    }
}
