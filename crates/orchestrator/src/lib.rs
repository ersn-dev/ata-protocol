//! Outer-loop driver. A client of the kernel API, never embedded in the kernel.
//!
//! - `agent`: agent invocation contract (tasks, outcomes, invoker trait).
//! - `Orchestrator`: migration loop over the kernel API with bounded attempts.
//! - tests (private): loop behavior against a scripted kernel and invoker.

mod agent;

use std::{error::Error, fmt};

use ata_types::{
    api::{
        ApiError, ErrorCode, KernelApi, RecordRequest, StatusRequest, ToolProvenance, UnitRequest,
        UnitStatus,
    },
    compare::{CompareReport, ComparisonInForce},
    state::GateEvent,
};

pub use agent::{
    AGENT_RULES, AgentError, AgentIdentity, AgentInvoker, AgentOutcome, AgentProvenance, AgentTask,
    InvocationResult, InvokeRequest, McpLaunch, invoke_request, parse_invoke_reply,
};

/// Automatic migration over the kernel API. Does not propose or decide.
pub struct Orchestrator {
    kernel: Box<dyn KernelApi>,
    agent: Box<dyn AgentInvoker>,
    workspace: String,
}

/// The completed attempts and evidence for one `ata migrate` run of a unit, including a gate that failed.
#[derive(Debug)]
pub struct MigrationReport {
    /// The migrated unit id.
    pub unit: String,
    /// The unit's source name, as attested by the gate.
    pub source: String,
    /// Provenance of the tool manifest used for the gate.
    pub tool: ToolProvenance,
    /// Agent output for each attempt, in invocation order.
    pub attempts: Vec<AgentOutcome>,
    /// The final verification, including unresolved case diffs and unexpected observations.
    pub comparison: CompareReport,
    /// Comparison settings in force for the gate and where they came from.
    pub comparison_in_force: ComparisonInForce,
    /// Number of compared error pairs checked by error kind only in the gate.
    pub errors_checked_by_kind_only: u64,
    /// The result committed to the signed log. Only the gate determines whether the target passed.
    pub gate: GateEvent,
}

/// A failure to perform a migration operation, distinct from a committed failed gate.
#[derive(Debug)]
pub enum MigrationError {
    /// The kernel could not perform an operation.
    Kernel(ApiError),
    /// The agent could not be invoked.
    Agent(AgentError),
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kernel(error) => error.fmt(f),
            Self::Agent(error) => error.fmt(f),
        }
    }
}

impl Error for MigrationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Kernel(error) => Some(error),
            Self::Agent(error) => Some(error),
        }
    }
}

impl From<ApiError> for MigrationError {
    fn from(error: ApiError) -> Self {
        Self::Kernel(error)
    }
}

impl From<AgentError> for MigrationError {
    fn from(error: AgentError) -> Self {
        Self::Agent(error)
    }
}

impl Orchestrator {
    /// Wire the initialized kernel and agent to the project-relative target workspace.
    pub fn new(
        kernel: Box<dyn KernelApi>,
        agent: Box<dyn AgentInvoker>,
        workspace: String,
    ) -> Self {
        Self {
            kernel,
            agent,
            workspace,
        }
    }

    /// Discover and migrate one unit. `max_attempts` must be positive.
    pub fn migrate_unit(
        &mut self,
        unit: String,
        max_attempts: usize,
    ) -> Result<MigrationReport, MigrationError> {
        validate_attempts(max_attempts)?;
        if !self.kernel.discover()?.units.iter().any(|u| u.id == unit) {
            return Err(ApiError {
                code: ErrorCode::UnknownUnit,
                message: format!("unknown unit {unit:?}"),
            }
            .into());
        }
        self.migrate_discovered(unit, max_attempts)
    }

    /// Discover and migrate every supported unit in discovery order. `max_attempts` applies to each unit.
    pub fn migrate_all(
        &mut self,
        max_attempts: usize,
    ) -> Result<Vec<MigrationReport>, MigrationError> {
        validate_attempts(max_attempts)?;
        self.kernel.discover()?;
        let supported: Vec<String> = self
            .kernel
            .status(StatusRequest { unit: None })?
            .units
            .into_iter()
            .filter(|entry| entry.status != UnitStatus::NotSupported)
            .map(|entry| entry.unit)
            .collect();
        supported
            .into_iter()
            .map(|unit| self.migrate_discovered(unit, max_attempts))
            .collect()
    }

    fn ensure_recorded(&mut self, unit: &str) -> Result<(), ApiError> {
        let request = || UnitRequest { unit: unit.into() };
        match self.kernel.baseline(request()) {
            Err(error) if error.code == ErrorCode::NotRecorded => {}
            result => return result.map(drop),
        }
        // A candidate that needs user approval stays pending; the baseline read then fails.
        self.kernel.record(RecordRequest {
            units: Some(vec![unit.into()]),
        })?;
        self.kernel.baseline(request()).map(drop)
    }

    fn migrate_discovered(
        &mut self,
        unit: String,
        max_attempts: usize,
    ) -> Result<MigrationReport, MigrationError> {
        let request = || UnitRequest { unit: unit.clone() };
        self.ensure_recorded(&unit)?;
        self.kernel.files(request())?;
        let mut attempts = Vec::new();
        let mut comparison = None;
        for _ in 0..max_attempts {
            attempts.push(self.agent.invoke(AgentTask {
                unit: unit.clone(),
                workspace: self.workspace.clone(),
            })?);
            let report = self.kernel.compare(request())?.comparison;
            let matched = report.complete() && report.no_mismatch();
            comparison = Some(report);
            if matched {
                break;
            }
        }
        let gate = self.kernel.gate(request())?;
        Ok(MigrationReport {
            unit,
            source: gate.source,
            tool: gate.tool,
            attempts,
            comparison: comparison.expect("positive attempt limit"),
            comparison_in_force: gate.comparison_in_force,
            errors_checked_by_kind_only: gate.errors_checked_by_kind_only,
            gate: gate.event,
        })
    }
}

fn validate_attempts(max_attempts: usize) -> Result<(), ApiError> {
    if max_attempts == 0 {
        return Err(ApiError {
            code: ErrorCode::InvalidRequest,
            message: "max_attempts must be positive".into(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
