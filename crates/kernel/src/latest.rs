//! How the units and their latest gates stand, read from the stored state and the files as they are:
//! nothing here runs a program or writes anything.

use ata_types::api::{ApiError, GateResponse, StatusRequest, UnitRequest};
use ata_types::decisions::Decisions;
use ata_types::json::{parse_strict, serde_json::Value as Json};
use ata_types::policy::VerificationMode;
use ata_types::sides::DiscoveredUnit;

use crate::Kernel;
use crate::agent::agent_reason;
use crate::context::Context;

/// The latest trusted gate of a unit.
#[derive(Debug, Clone)]
pub struct LatestGate {
    /// What the gate answered, from its stored report. Not redacted: see
    /// [`crate::agent_gate_response`].
    pub response: GateResponse,
    /// Why it says nothing about the present state; empty when nothing is known to have changed.
    pub stale_reasons: Vec<String>,
    /// Whether the target may have changed all the same: only its build step, or a command of the
    /// tool, could tell. Such a gate must never be shown as current.
    pub target_unknown: bool,
}

impl LatestGate {
    /// Whether the gate certainly describes the present state.
    pub fn is_current(&self) -> bool {
        self.stale_reasons.is_empty() && !self.target_unknown
    }
}

/// How a unit stands. The texts are safe for an agent on the agent channel, except in `gate`.
#[derive(Debug, Clone)]
pub struct UnitAtRest {
    /// Unit id.
    pub unit: String,
    /// The unit's source name.
    pub source: String,
    /// Why the unit is not part of this migration, if it is not.
    pub unsupported: Option<String>,
    /// Whether there is a trusted recording that can be read.
    pub recorded: bool,
    /// What is broken or out of date about the history and the recording.
    pub problems: Vec<String>,
    /// How many recorded inputs the policy in force hides.
    pub hidden_count: u64,
    /// Who accepted what, and what waits for a decision.
    pub decisions: Decisions,
    /// The latest trusted gate, if there is one.
    pub gate: Option<LatestGate>,
}

impl Kernel {
    /// How the selected units stand, in discovery order. Runs nothing and writes nothing, unlike
    /// a status, which can build the target to see whether it changed.
    pub fn units_at_rest(&mut self, request: StatusRequest) -> Result<Vec<UnitAtRest>, ApiError> {
        let ctx = self.open()?;
        let units = ctx.status_units(request)?;
        units
            .into_iter()
            .map(|unit| self.unit_at_rest(&ctx, unit))
            .collect()
    }

    /// The latest trusted gate of a unit; `None` when there is none. Runs nothing and writes
    /// nothing.
    pub fn latest_gate(&mut self, request: UnitRequest) -> Result<Option<LatestGate>, ApiError> {
        let ctx = self.open()?;
        let discovered = ctx.unit(&request.unit)?;
        self.latest_gate_in(&ctx, &discovered)
    }

    fn unit_at_rest(
        &mut self,
        ctx: &Context,
        discovered: DiscoveredUnit,
    ) -> Result<UnitAtRest, ApiError> {
        let unsupported = self.unsupported_reason(&ctx.session, &discovered);
        let is_supported = unsupported.is_none();
        let (recorded, problems) = match is_supported {
            true => self.recording_at_rest(ctx, &discovered),
            false => (false, Vec::new()),
        };
        let policy = ctx.active_policy(&discovered.id)?;
        let hidden_count = match policy.is_implicit() {
            true => {
                let policy = self.target.default_policy(&discovered.source);
                policy.and_then(|policy| policy.hidden_count).unwrap_or(0)
            }
            false => policy.hidden_count,
        };
        Ok(UnitAtRest {
            recorded,
            problems,
            hidden_count,
            decisions: self.decisions(ctx, &discovered)?,
            gate: match is_supported {
                true => self.latest_gate_in(ctx, &discovered)?,
                false => None,
            },
            unsupported,
            unit: discovered.id,
            source: discovered.source,
        })
    }

    /// Whether the unit has a trusted recording, and what is wrong with it.
    fn recording_at_rest(
        &mut self,
        ctx: &Context,
        discovered: &DiscoveredUnit,
    ) -> (bool, Vec<String>) {
        let unit = discovered.id.as_str();
        let mut problems = Vec::new();
        if ctx.history.trusted_from.is_none()
            && let Some(recovery) = ctx.history.recovery
        {
            problems.push(recovery.description().to_owned());
        }
        if ctx.ledger.active(unit).is_none() {
            if ctx.awaits_recovery(unit) {
                problems.push(self.reason_shown(unit, "historical baseline is unauthenticated"));
            }
            return (false, problems);
        }
        let trusted = match ctx.baseline(unit) {
            Ok(trusted) => trusted,
            Err(err) => {
                problems.push(self.error_shown(err, "baseline could not be verified"));
                return (false, problems);
            }
        };
        let recorded_source = trusted.set.source.as_ref();
        if let Some(source) = recorded_source.filter(|source| **source != discovered.source) {
            problems.push(format!(
                "stale baseline: unit source changed from {source:?} to {:?}",
                discovered.source
            ));
            return (true, problems);
        }
        let source = discovered.source.clone();
        match self.original.revision(unit.to_owned(), source) {
            Ok(revision) if revision == trusted.set.revision => {
                match self.unrecorded_inputs(ctx, &trusted) {
                    Ok(None) => {}
                    Ok(Some(reason)) => problems.push(reason),
                    Err(err) => {
                        problems.push(self.error_shown(err, "scenario pool could not be verified"));
                    }
                }
            }
            Ok(_) => problems.push(self.reason_shown(unit, "stale original revision")),
            Err(err) => {
                let err = crate::side_failure("original.revision", err);
                problems.push(self.error_shown(err, "original revision could not be verified"));
            }
        }
        (true, problems)
    }

    fn reason_shown(&self, unit: &str, reason: &str) -> String {
        match self.agent_channel {
            true => agent_reason(unit, reason),
            false => reason.to_owned(),
        }
    }

    fn error_shown(&self, err: ApiError, to_agent: &str) -> String {
        match self.agent_channel {
            true => to_agent.to_owned(),
            false => err.to_string(),
        }
    }

    fn latest_gate_in(
        &mut self,
        ctx: &Context,
        discovered: &DiscoveredUnit,
    ) -> Result<Option<LatestGate>, ApiError> {
        let unit = discovered.id.as_str();
        let Some((seq, gate)) = ctx.ledger.gate(unit) else {
            return Ok(None);
        };
        let Some(report_digest) = gate.report_digest.as_deref() else {
            return Err(crate::invalid("gate event does not address its report"));
        };
        let report = parse_strict(&ctx.object(report_digest)?)
            .map_err(|err| crate::invalid(format!("invalid gate report {report_digest}: {err}")))?;
        let mode = match report.get("mode").and_then(Json::as_str) {
            Some("strict") => VerificationMode::Strict,
            _ => VerificationMode::Default,
        };
        let response = self.cached_gate_response(
            ctx,
            discovered,
            gate,
            &report,
            mode,
            false,
            ctx.ledger.rerun_refused(unit).to_vec(),
        )?;
        let isolation = response.execution_isolation.method;
        let mut stale_reasons =
            self.staleness_besides_target(ctx, discovered, seq, gate, isolation);
        let at_rest = self.target.revision_at_rest(unit.to_owned()).transpose();
        let target_unknown = at_rest.is_none();
        stale_reasons.extend(at_rest.and_then(|revision| self.target_staleness(gate, revision)));
        Ok(Some(LatestGate {
            response,
            stale_reasons,
            target_unknown,
        }))
    }
}
