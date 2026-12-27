//! The agent channel of `ata start`, `ata add` and `ata diff`: agents run them, so their answers
//! must not tell of hidden or unused sealed inputs.

use ata_types::api::{AgentKernelApi as _, ApiError, ErrorCode, StatusRequest, StatusResponse};

use crate::Runtime;

/// The runtime of a daily command, before it does anything.
pub(crate) fn daily(mut runtime: Runtime) -> Runtime {
    runtime.restrict_to_agent();
    runtime
}

impl Runtime {
    /// `status` as the answer of a daily command shows it.
    pub(crate) fn shown_status(
        &mut self,
        mut status: StatusResponse,
    ) -> Result<StatusResponse, ApiError> {
        for entry in &mut status.units {
            // The agent's status can build the target, so it is asked only for what it replaces.
            if !entry.reasons.is_empty() {
                let unit = Some(entry.unit.clone());
                let shown = self.kernel.agent_status(StatusRequest { unit })?;
                entry.reasons = shown.into_iter().flat_map(|state| state.reasons).collect();
            }
        }
        Ok(status)
    }

    /// The error of a recording that ran recorded inputs again. A tool can quote what it was
    /// given, so its words are left out when an input is hidden. Every other error stays as it
    /// is: the kernel names no hidden input on the agent channel.
    pub(crate) fn shown_error(&mut self, error: ApiError) -> ApiError {
        let quotes_inputs = error.code == ErrorCode::SideFailure
            && [
                "original.run_scenarios: ",
                "original.pool: ",
                "invalid pool: ",
            ]
            .iter()
            .any(|step| error.message.contains(step));
        if !quotes_inputs || !self.may_hide() {
            return error;
        }
        ApiError {
            code: error.code,
            message: "the old program could not be run on the recorded inputs. What the tool said is left out, because the policy hides some of these inputs. ata inputs lists the others: run the old program on one of them to see what is wrong".into(),
        }
    }

    /// Whether a recorded input is hidden or can become it. Before anything is recorded, nothing
    /// is.
    fn may_hide(&mut self) -> bool {
        let units = self.kernel.units_at_rest(StatusRequest { unit: None });
        units.map_or(true, |units| {
            units
                .iter()
                .any(|unit| unit.hidden_count > 0 && (unit.recorded || !unit.problems.is_empty()))
        })
    }
}
