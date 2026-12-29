//! `ata diff [PART]`: compare the new program of the migration in a project with the old one, or with
//! what a manifest recorded, on the recorded inputs, and keep the answer in `.ata/work`.

use std::{path::PathBuf, time::Duration};

use ata_host::store::FsStore;
use ata_kernel::sanitize_agent_error;
use ata_types::{
    api::{AgentKernelApi, AgentUnitState, ApiError, StatusRequest, UnitRequest, UnitStatus},
    decisions::DecisionMode,
    json::serde_json::json,
    state::{Action, Store as _},
};

use super::{DiffReport, DiffRequest, ProgramInput, Verdict, diff, invalid, recording};
use crate::{
    Runtime, RuntimeConfig,
    add::choose,
    channel::daily,
    open::{open, project_root, store_for},
    response,
    start::{UNIT, nothing_set_up},
    tool_session,
    work::{NOT_SAVED, SavedDiff, verdict_name, write_last},
};

/// What this run adds to the commands and options that are saved, or uses instead of them. With a
/// manifest that ATA did not write only the part can be given.
#[derive(Debug, Default)]
pub struct SessionDiffRequest {
    /// The part of the migration; `None` for the only one.
    pub part: Option<String>,
    /// Bound on each run.
    pub timeout: Option<Duration>,
    /// Memory limit for each run, in MiB (`0` turns it off).
    pub memory_mb: Option<u64>,
    /// As in [`DiffRequest::extra`].
    pub extra: Option<usize>,
    /// Whether a difference in stderr alone counts as the same.
    pub ignore_stderr: bool,
    /// As in [`DiffRequest::jobs`].
    pub jobs: Option<usize>,
    /// More files and folders whose changes do not count.
    pub ignore_files: Vec<PathBuf>,
    /// More `PATTERN=COMMAND`; for the same file they take the place of the saved ones.
    pub readers: Vec<String>,
}

/// Build the new program and compare it with the old one on the recorded inputs that an agent may
/// see. The answer, or why there is none, is kept for later commands.
pub fn diff_session(
    project: PathBuf,
    request: SessionDiffRequest,
    config: RuntimeConfig,
) -> Result<DiffReport, ApiError> {
    let root = project_root(project)?;
    let store = store_for(root.clone(), &config);
    if store.peek_session()?.is_none() {
        let mut error = nothing_set_up();
        error
            .message
            .push_str(". To compare two programs without that: ata diff OLD NEW --inputs FILE");
        return Err(error);
    }
    let mut runtime = daily(open(root, config)?);
    if !runtime.is_generated() {
        recording::refuse_options(&request)?;
        let mut units = runtime
            .kernel
            .units_at_rest(StatusRequest { unit: None })
            .map_err(sanitize_agent_error)?;
        // A part that is not in this migration can still be named, to hear why it is not.
        if request.part.is_none() {
            units.retain(|unit| unit.unsupported.is_none());
        }
        let names: Vec<_> = units.iter().map(|unit| unit.unit.as_str()).collect();
        let index = choose(&names, request.part.as_deref(), "as in ata diff PART")?;
        let unit = units.swap_remove(index);
        if let Some(reason) = unit.unsupported {
            return Err(invalid(format!("{}: {reason}", unit.unit)));
        }
        let part = unit.unit.clone();
        return keep(&store, &part, runtime.diff_recording(unit));
    }
    let (saved, is_rebuilt) = SavedDiff::load(&store, &runtime.root)?;
    let units = runtime.kernel.agent_status(StatusRequest { unit: None })?;
    let name = request.part.as_deref().unwrap_or(UNIT);
    let Some(state) = units.iter().find(|state| state.unit == name) else {
        if units.is_empty() {
            return Err(nothing_recorded());
        }
        let names: Vec<_> = units.iter().map(|state| state.unit.as_str()).collect();
        return Err(invalid(format!(
            "there is no part {name:?} here, only {}. To compare two programs, name both: ata diff OLD NEW --inputs FILE",
            names.join(", ")
        )));
    };
    let answer = runtime.diff_part(&store, state, (saved, is_rebuilt), request);
    keep(&store, &state.unit, answer)
}

/// Keep `answer` for later commands and return it.
fn keep(
    store: &FsStore,
    part: &str,
    answer: Result<DiffReport, ApiError>,
) -> Result<DiffReport, ApiError> {
    let mut kept = json!({ "at": jiff::Timestamp::now().to_string(), "part": part });
    match &answer {
        Ok(report) => {
            kept["verdict"] = json!(verdict_name(report.verdict()));
            kept["result"] = response::diff(report);
        }
        // An older answer would say something about programs that were not compared now.
        Err(err) => kept["error"] = response::error(err),
    }
    let written = write_last(store, &kept);
    let report = answer?;
    written.map(|()| report)
}

/// Said when only a decision of the user is missing for a recording.
pub(super) fn waits_for_decision(part: &str, proposal: &str) -> ApiError {
    invalid(format!(
        "nothing is recorded for {part} until proposal {proposal} is decided, so nothing was compared. A person decides it: ata decide"
    ))
}

/// Said when the build step of the new program failed.
pub(super) fn not_built(reason: &str) -> ApiError {
    invalid(format!(
        "the new program could not be built, so nothing was compared: {reason}. Fix it, then run ata diff again"
    ))
}

fn nothing_recorded() -> ApiError {
    invalid("there is no recorded input to compare yet; add some: ata start --inputs FILE")
}

impl Runtime {
    fn diff_part(
        &mut self,
        store: &FsStore,
        state: &AgentUnitState,
        (mut saved, is_rebuilt): (SavedDiff, bool),
        request: SessionDiffRequest,
    ) -> Result<DiffReport, ApiError> {
        let part = &state.unit;
        // Never the baseline itself: it holds hidden inputs too.
        let recorded = self
            .kernel
            .agent_inputs(UnitRequest { unit: part.clone() })?;
        // Without a recording nothing is hidden, and the marks are for the one that comes.
        if state.status == UnitStatus::Discovered {
            return Err(match state.decisions.undecided.first() {
                Some(waiting) if waiting.action == Action::ReRecord => {
                    waits_for_decision(part, &waiting.proposal)
                }
                _ => nothing_recorded(),
            });
        }
        if saved.keep_shown(&recorded) && !is_rebuilt {
            saved.write(store)?;
        }
        if recorded.undrawn {
            return Err(invalid(format!(
                "the policy of {part} hides some of the recorded inputs, and the first final check chooses which. Until then ATA cannot say which ones may be shown, so nothing was compared. Run ata --final {part} first, or compare inputs of your own: ata diff OLD NEW --inputs FILE"
            )));
        }
        if recorded.scenarios.is_empty() {
            return Err(nothing_recorded());
        }
        let inputs = recorded.scenarios.iter();
        let inputs: Vec<ProgramInput> = inputs.filter_map(|input| saved.input(input)).collect();
        let skipped = recorded.scenarios.len() - inputs.len();
        if inputs.is_empty() {
            return Err(invalid(format!(
                "none of the recorded inputs of {part} is one run of a program, so ata diff cannot run them. The final check runs them: ata --final {part}"
            )));
        }
        let session = tool_session(
            &self.root,
            &self.workspace,
            &self.session.target,
            self.session.source.as_deref(),
        );
        let mut target = self.tool.target(session);
        target
            .prepare_once_for_gate(part.clone())
            .map_err(|err| not_built(&err.message))?;

        // The first reader for a file counts.
        let mut readers = request.readers;
        readers.extend(saved.readers.iter().cloned());
        let mut ignore_files = request.ignore_files;
        ignore_files.extend(saved.ignore_files.iter().map(PathBuf::from));
        let mut report = diff(DiffRequest {
            old: saved.old.clone(),
            new: saved.new.clone(),
            directory: self.root.clone(),
            inputs,
            timeout: request
                .timeout
                .unwrap_or(Duration::from_secs(saved.timeout_seconds)),
            memory_mb: request.memory_mb.unwrap_or(saved.memory_mb),
            generators: saved.generators.remove(part).unwrap_or_default(),
            extra: request.extra,
            ignore_stderr: request.ignore_stderr || saved.ignore_stderr,
            jobs: request.jobs,
            ignore_files,
            readers,
        })?;
        report.part = Some(part.clone());
        report.skipped = skipped;
        if let Some((proposal, new_files)) =
            self.sync_diff_proposals(part, &saved, &report.observed_files)?
        {
            let id = proposal.proposal.clone();
            let noun = if new_files.len() == 1 {
                "New path"
            } else {
                "New paths"
            };
            let remark = if let Some(mode) = proposal.accepted_by {
                format!(
                    "{noun} matching saved options: {}. Proposal {id} took effect at once under decision mode {}, without the user.",
                    new_files.join(", "),
                    mode_name(mode),
                )
            } else if let Some(rejected) = &proposal.rejected_before {
                format!(
                    "{noun} matching saved options: {}. Opened proposal {id}; it waits because you rejected {rejected} in this unit, and the final check still counts those bytes until you decide it with ata decide.",
                    new_files.join(", "),
                )
            } else {
                format!(
                    "{noun} matching saved options: {}. Opened proposal {id}; the final check still counts those bytes until you decide it with ata decide.",
                    new_files.join(", "),
                )
            };
            report.remarks.push(remark);
            report.proposals.push(proposal);
        }
        if is_rebuilt {
            report.remarks.push(NOT_SAVED.into());
        }
        if report.verdict() == Verdict::NoDifference {
            report.remarks.push("Here both programs get your whole environment. In the final check they get only PATH and the variables that ata start was given with --pass-env.".into());
            if state.last_gate == Some(false) {
                report.remarks.push("The last final check failed. If you changed nothing since then, the reason is something that ata diff does not see, such as a variable or an input that is kept secret; ata says more.".into());
            }
        }
        Ok(report)
    }
}

const fn mode_name(mode: DecisionMode) -> &'static str {
    match mode {
        DecisionMode::Ask => "ask",
        DecisionMode::Auto => "auto",
        DecisionMode::Skip => "skip",
    }
}
