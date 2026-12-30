//! `ata` alone: how the migration in a project stands and what to do next. It runs no program and
//! changes no state.

use std::path::PathBuf;

use ata_host::store::FsStore;
use ata_kernel::{LatestGate, UnitAtRest, sanitize_agent_error};
use ata_types::{
    api::{ApiError, StatusRequest},
    decisions::{DecisionMode, Decisions},
    json::serde_json::{Value as Json, json},
    sides::ComponentIdentity,
    state::{Action, Store},
};

use crate::{
    Runtime, RuntimeConfig,
    final_report::{EndState, RECOVER, aggregate_end_state},
    independence::one_line,
    open::{agent_open_error, open_at_rest, project_root, store_for},
    response,
    work::{LastDiff, SavedDiff},
};

/// What `ata` alone answers.
#[derive(Debug, Clone)]
pub enum ProjectStatus {
    /// There is no session; the answer names `ata start`.
    NothingSetUp,
    /// The migration in the project.
    Migration(Box<MigrationStatus>),
}

/// How a migration stands.
#[derive(Debug, Clone)]
pub struct MigrationStatus {
    /// The manifest or the installed tool that it was set up from.
    pub tool: String,
    /// The folder of the new program.
    pub workspace: String,
    /// Whether ATA wrote the manifest, for two commands.
    pub is_generated: bool,
    /// The note of the manifest for the agent. It is text from the manifest, not from ATA.
    pub note: Option<String>,
    /// Who decides proposals.
    pub mode: DecisionMode,
    /// How often the pinned manifest was replaced.
    pub setup_changes: u64,
    /// The checkers that the target declares, as a gate policy names them.
    pub checkers: Vec<ComponentIdentity>,
    /// Every unit in discovery order.
    pub units: Vec<UnitOverview>,
    /// The state of the units together, without those that are not supported.
    pub state: CheckState,
    /// The one next step, if there is one.
    pub next: Option<String>,
    /// One line on files that the old program names and that no program gets.
    pub not_shared: Option<String>,
}

/// Where a unit is on the way to a finished check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    /// No final check describes the present state: there was none, it is stale, or ATA cannot
    /// tell without running something.
    NotChecked,
    /// The latest final check is current and ended like this.
    Checked(EndState),
}

impl CheckState {
    /// Wire and display label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotChecked => "not-checked",
            Self::Checked(end) => end.as_str(),
        }
    }
}

/// How one unit stands.
#[derive(Debug, Clone)]
pub struct UnitOverview {
    /// Unit id.
    pub unit: String,
    /// Why the unit is not part of this migration, if it is not.
    pub unsupported: Option<String>,
    /// Where it is on the way to a finished check.
    pub state: CheckState,
    /// The next step for this unit.
    pub next: Option<String>,
    /// What is broken or out of date.
    pub problems: Vec<String>,
    /// How many visible inputs are recorded; `None` while they are withheld, because the hidden
    /// part is not drawn yet.
    pub inputs: Option<u64>,
    /// What no visible input ever tried, short.
    pub never_tried: Vec<String>,
    /// The saved generators that `ata diff` and `ata --final` run.
    pub generators: Vec<String>,
    /// The latest final check, current or not.
    pub last_check: Option<LastCheck>,
    /// The last answer of `ata diff` for this unit: a working result, no evidence.
    pub last_diff: Option<LastDiff>,
    /// Whether the policy hides inputs; then the last difference is shown as counts only.
    pub hides_inputs: bool,
    /// What was accepted without the user, and what waits for a decision.
    pub decisions: Decisions,
}

/// The latest final check of a unit.
#[derive(Debug, Clone)]
pub struct LastCheck {
    /// When it ended.
    pub at: String,
    /// Whether it passed.
    pub passed: bool,
    /// The verdict as one sentence, which names the differences that were accepted.
    pub verdict: String,
    /// How many final checks there were.
    pub runs: u64,
    /// How many of them were forced.
    pub forced_runs: u64,
    /// Why it says nothing about the present state.
    pub stale_reasons: Vec<String>,
    /// Whether only a build could tell if the new program changed since.
    pub target_unknown: bool,
    /// The independence facts in one line.
    pub independence: String,
}

/// How the migration in `project` stands, on the agent channel.
pub fn status(project: PathBuf, config: RuntimeConfig) -> Result<ProjectStatus, ApiError> {
    let store = store_for(project_root(project.clone())?, &config);
    if store.peek_session()?.is_none() {
        return Ok(ProjectStatus::NothingSetUp);
    }
    let mut runtime = open_at_rest(project, config).map_err(agent_open_error)?;
    runtime.restrict_to_agent();
    let migration = runtime.overview(&store).map_err(sanitize_agent_error)?;
    Ok(ProjectStatus::Migration(Box::new(migration)))
}

const DECIDE: &str =
    "the person decides the waiting proposals: ata decide, which they run in a terminal";

/// What every unit's overview needs of the project.
struct Project {
    is_generated: bool,
    needs_recovery: bool,
    saved: Option<SavedDiff>,
    /// Why the saved commands and generators, or the checkers, cannot be read.
    setup_problems: Vec<String>,
    last_diff: Option<LastDiff>,
}

impl Runtime {
    fn overview(&mut self, store: &FsStore) -> Result<MigrationStatus, ApiError> {
        let history = store.lock()?.history()?;
        let setup_changes = self.kernel.snapshot_replacements()?;
        let (saved, saved_problem) = match SavedDiff::read(store) {
            Ok(saved) => (saved, None),
            Err(err) => (None, Some(err.message)),
        };
        let checkers = self.kernel.checkers();
        let checkers_problem = checkers.is_err().then(|| {
            "the checkers of the manifest cannot be read; one of their files is missing or changed"
                .to_owned()
        });
        let mut project = Project {
            is_generated: self.is_generated(),
            needs_recovery: history.trusted_from.is_none() && history.recovery.is_some(),
            saved,
            setup_problems: saved_problem.into_iter().chain(checkers_problem).collect(),
            last_diff: LastDiff::read(store),
        };
        let at_rest = self.kernel.units_at_rest(StatusRequest { unit: None })?;
        let units = at_rest
            .into_iter()
            .map(|unit| self.unit_overview(&mut project, unit))
            .collect::<Result<Vec<_>, _>>()?;

        let supported = || units.iter().filter(|unit| unit.unsupported.is_none());
        let ends: Vec<_> = supported()
            .filter_map(|unit| match unit.state {
                CheckState::Checked(end) => Some(end),
                CheckState::NotChecked => None,
            })
            .collect();
        let is_complete = !ends.is_empty() && ends.len() == supported().count();
        let state = match aggregate_end_state(ends.into_iter()) {
            EndState::Fix if supported().any(|u| u.state == CheckState::Checked(EndState::Fix)) => {
                CheckState::Checked(EndState::Fix)
            }
            end if is_complete => CheckState::Checked(end),
            _ => CheckState::NotChecked,
        };
        let next = if project.needs_recovery {
            Some(RECOVER.to_owned())
        } else if units.is_empty() {
            Some(start_command(project.is_generated).to_owned())
        } else {
            supported()
                .filter(|unit| unit.state == state)
                .find_map(|unit| unit.next.clone())
        };
        Ok(MigrationStatus {
            tool: self.session.tool_reference().to_owned(),
            workspace: self.session.workspace.clone(),
            is_generated: project.is_generated,
            note: self
                .tool
                .note()
                .filter(|note| !note.is_empty())
                .map(str::to_owned),
            mode: history.mode,
            setup_changes,
            checkers: checkers.unwrap_or_default(),
            units,
            state,
            next,
            not_shared: self.unshared_line(),
        })
    }

    fn unit_overview(
        &mut self,
        project: &mut Project,
        at_rest: UnitAtRest,
    ) -> Result<UnitOverview, ApiError> {
        let UnitAtRest {
            unit,
            unsupported,
            recorded,
            mut problems,
            hidden_count,
            decisions,
            gate,
            ..
        } = at_rest;
        let coverage = match recorded {
            true => Some(self.input_coverage(&unit)?),
            false => None,
        };
        // A check without the original looks neither at it nor at the pool again, but the
        // recording does. Only the environment of such a check has no original to read.
        let is_recording_current = problems
            .iter()
            .all(|problem| problem == "original revision could not be verified");
        // Kernel reasons: the one of the recording, and the one of the gate.
        let original_changed = problems
            .iter()
            .any(|problem| problem.starts_with("the original changed"));
        let mut state = CheckState::NotChecked;
        let mut fix = None;
        let mut failed_and_unknown = false;
        let mut original_stale = original_changed;
        let mut unknown_after_pass = false;
        let last_check = match gate {
            None => None,
            Some(latest) => {
                let is_current = latest.is_current();
                let LatestGate {
                    mut response,
                    stale_reasons,
                    target_unknown,
                } = latest;
                let passed = response.event.passed;
                if stale_reasons.is_empty() {
                    let report = self.unit_report(response, project.is_generated)?;
                    response = report.gate;
                    for reason in &response.event.reasons {
                        if !passed && !problems.contains(reason) {
                            problems.push(reason.clone());
                        }
                    }
                    if is_current && is_recording_current {
                        state = CheckState::Checked(report.end_state);
                        fix = report.next;
                    } else if is_recording_current {
                        unknown_after_pass = passed;
                        failed_and_unknown = !passed;
                    }
                }
                for reason in &stale_reasons {
                    let is_original = reason == "stale original revision";
                    original_stale |= is_original;
                    if !(is_original && original_changed) && !problems.contains(reason) {
                        problems.push(reason.clone());
                    }
                }
                Some(LastCheck {
                    independence: one_line(&response),
                    verdict: response::verdict(passed, &response.decisions, hidden_count > 0),
                    at: response.event.at,
                    passed,
                    runs: response.runs,
                    forced_runs: response.forced_runs,
                    stale_reasons,
                    target_unknown,
                })
            }
        };
        let rerecord_waits = decisions
            .undecided
            .iter()
            .any(|proposal| proposal.action == Action::ReRecord);
        let next = if unsupported.is_some() || state == CheckState::Checked(EndState::Done) {
            None
        } else if project.needs_recovery {
            Some(RECOVER.into())
        } else if state == CheckState::Checked(EndState::WaitingForDecision) || rerecord_waits {
            Some(DECIDE.into())
        } else if state == CheckState::Checked(EndState::Fix) {
            fix
        } else if original_stale {
            Some(format!(
                "restore the original files or run ata start --again --part {unit}"
            ))
        } else if !recorded && self.kernel.active_contract(&unit)?.scenarios.is_empty() {
            Some(start_command(project.is_generated).into())
        } else if unknown_after_pass || !recorded {
            // New requirements alone are checked without a recording.
            Some(format!("ata --final {unit}"))
        } else if failed_and_unknown {
            Some(format!(
                "fix the new program, check with ata diff {unit}, then run ata --final {unit}"
            ))
        } else {
            Some(format!(
                "ata diff {unit} while you write the new program, then ata --final {unit}"
            ))
        };

        problems.extend(project.setup_problems.iter().cloned());
        let generators = project
            .saved
            .as_mut()
            .and_then(|saved| saved.generators.remove(&unit))
            .unwrap_or_default();
        let (inputs, never_tried) = match coverage {
            Some(coverage) => (
                coverage.recorded,
                coverage.short.into_iter().map(str::to_owned).collect(),
            ),
            None => (Some(0), Vec::new()),
        };
        Ok(UnitOverview {
            last_diff: project.last_diff.take_if(|diff| diff.part == unit),
            unit,
            unsupported,
            state,
            next,
            problems,
            inputs,
            never_tried,
            generators,
            last_check,
            hides_inputs: hidden_count > 0,
            decisions,
        })
    }
}

/// The command that records the first inputs.
fn start_command(is_generated: bool) -> &'static str {
    match is_generated {
        true => "ata start --inputs FILE",
        false => "ata start",
    }
}

/// Encode the answer. Not part of `api.schema.json`: the form may change.
pub fn to_json(status: &ProjectStatus) -> Json {
    let ProjectStatus::Migration(migration) = status else {
        return json!({ "session": false, "next": "ata start" });
    };
    let units: Vec<_> = migration.units.iter().map(unit_json).collect();
    let mut value = json!({
        "session": true,
        "tool": migration.tool,
        "workspace": migration.workspace,
        "mode": migration.mode,
        "setup_changes": migration.setup_changes,
        "checkers": migration.checkers,
        "state": migration.state.as_str(),
        "units": units,
    });
    if let Some(note) = &migration.note {
        value["manifest_note"] = json!(note);
    }
    if let Some(next) = &migration.next {
        value["next"] = json!(next);
    }
    if let Some(line) = &migration.not_shared {
        value["not_shared"] = json!(line);
    }
    value
}

fn unit_json(unit: &UnitOverview) -> Json {
    let mut value = json!({
        "unit": unit.unit,
        "state": unit.state.as_str(),
        "problems": unit.problems,
        "inputs": unit.inputs,
        "never_tried": unit.never_tried,
        "generators": unit.generators,
        "decisions": unit.decisions,
    });
    if let Some(reason) = &unit.unsupported {
        value["unsupported"] = json!(reason);
    }
    if let Some(next) = &unit.next {
        value["next"] = json!(next);
    }
    value["last_check"] = json!(unit.last_check.as_ref().map(|check| json!({
        "at": check.at,
        "passed": check.passed,
        "verdict": check.verdict,
        "runs": check.runs,
        "forced_runs": check.forced_runs,
        "stale_reasons": check.stale_reasons,
        "target_unknown": check.target_unknown,
        "independence": check.independence,
    })));
    if let Some(diff) = &unit.last_diff {
        value["last_diff"] = diff.to_json(unit.hides_inputs);
    }
    value
}
