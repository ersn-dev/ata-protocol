//! Outer-loop driver. A client of the kernel API, never embedded in the kernel.

mod agent;

use std::{error::Error, fmt, path::PathBuf};

use ata_types::{
    api::{ApiError, ErrorCode, KernelApi, RecordRequest, UnitRequest},
    baseline::BaselineSet,
    compare::CompareReport,
    state::GateEvent,
};

pub use agent::{AgentError, AgentInvoker, AgentOutcome, AgentTask, CommandAgent};

const BASELINE_EXAMPLES: usize = 3;

/// Automatic porting over the kernel API. Does not propose or decide.
pub struct Orchestrator {
    kernel: Box<dyn KernelApi>,
    agent: Box<dyn AgentInvoker>,
    workspace: PathBuf,
}

/// The completed attempts and evidence for one port, including a gate that failed.
#[derive(Debug)]
pub struct PortReport {
    /// The ported unit id.
    pub unit: String,
    /// Agent output for each attempt, in invocation order.
    pub attempts: Vec<AgentOutcome>,
    /// The final verification, including unresolved case diffs and unexpected observations.
    pub comparison: CompareReport,
    /// The result committed to the signed log. Only the gate determines whether the port passed.
    pub gate: GateEvent,
}

/// A failure to perform a porting operation, distinct from a committed failed gate.
#[derive(Debug)]
pub enum PortError {
    /// The kernel could not perform an operation.
    Kernel(ApiError),
    /// The agent could not be invoked.
    Agent(AgentError),
}

impl fmt::Display for PortError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kernel(error) => error.fmt(f),
            Self::Agent(error) => error.fmt(f),
        }
    }
}

impl Error for PortError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Kernel(error) => Some(error),
            Self::Agent(error) => Some(error),
        }
    }
}

impl From<ApiError> for PortError {
    fn from(error: ApiError) -> Self {
        Self::Kernel(error)
    }
}

impl From<AgentError> for PortError {
    fn from(error: AgentError) -> Self {
        Self::Agent(error)
    }
}

impl Orchestrator {
    /// Wire the initialized kernel and agent to the absolute target workspace.
    pub fn new(
        kernel: Box<dyn KernelApi>,
        agent: Box<dyn AgentInvoker>,
        workspace: PathBuf,
    ) -> Self {
        Self {
            kernel,
            agent,
            workspace,
        }
    }

    /// Discover and port one unit. `max_attempts` must be positive.
    pub fn port_unit(
        &mut self,
        unit: String,
        max_attempts: usize,
    ) -> Result<PortReport, PortError> {
        validate_attempts(max_attempts)?;
        if !self.kernel.discover()?.units.contains(&unit) {
            return Err(ApiError {
                code: ErrorCode::UnknownUnit,
                message: format!("unknown unit {unit:?}"),
            }
            .into());
        }
        self.port_discovered(unit, max_attempts)
    }

    /// Discover and port every unit in discovery order. `max_attempts` applies to each unit.
    pub fn port_all(&mut self, max_attempts: usize) -> Result<Vec<PortReport>, PortError> {
        validate_attempts(max_attempts)?;
        self.kernel
            .discover()?
            .units
            .into_iter()
            .map(|unit| self.port_discovered(unit, max_attempts))
            .collect()
    }

    fn baseline(&mut self, unit: &str) -> Result<BaselineSet, ApiError> {
        let request = || UnitRequest { unit: unit.into() };
        match self.kernel.baseline(request()) {
            Err(error) if error.code == ErrorCode::NotRecorded => {}
            result => return result,
        }
        // A candidate that needs user approval stays pending; the baseline read then fails.
        self.kernel.record(RecordRequest {
            units: Some(vec![unit.into()]),
        })?;
        self.kernel.baseline(request())
    }

    fn port_discovered(
        &mut self,
        unit: String,
        max_attempts: usize,
    ) -> Result<PortReport, PortError> {
        let request = || UnitRequest { unit: unit.clone() };
        let baseline = self.baseline(&unit)?;
        let scenarios: Vec<_> = baseline
            .scenarios
            .into_iter()
            .take(BASELINE_EXAMPLES)
            .collect();
        let examples = baseline
            .observations
            .into_iter()
            .filter(|o| scenarios.iter().any(|s| s.scenario_id == o.scenario_id))
            .collect::<Vec<_>>();
        self.kernel.scaffold(request())?;
        let mut attempts = Vec::new();
        let mut comparison = None;
        for _ in 0..max_attempts {
            attempts.push(self.agent.invoke(AgentTask {
                unit: unit.clone(),
                workspace: self.workspace.clone(),
                scenarios: scenarios.clone(),
                baseline: examples.clone(),
                previous_comparison: comparison,
            })?);
            let report = self.kernel.verify(request())?.report;
            let matched = report.complete() && report.no_mismatch();
            comparison = Some(report);
            if matched {
                break;
            }
        }
        let gate = self.kernel.gate(request())?.event;
        Ok(PortReport {
            unit,
            attempts,
            comparison: comparison.expect("positive attempt limit"),
            gate,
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
