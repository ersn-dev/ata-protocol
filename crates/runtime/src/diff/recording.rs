//! `ata diff [PART]` for a manifest that ATA did not write: runs the new program on the visible
//! recorded inputs and compares it with the recording by the rules in force.

use std::collections::{BTreeMap, BTreeSet};

use ata_kernel::{UnitAtRest, sanitize_agent_error};
use ata_types::{
    api::{AgentKernelApi as _, ApiError, ErrorCode, KernelApi as _, UnitRequest},
    compare::{CompareReport, Status},
    scenario::Scenario,
    state::Action,
};

use super::{
    DiffReport, SessionDiffRequest, Verdict, invalid, session::waits_for_decision, stderr_next,
};
use crate::{
    Runtime,
    final_report::{
        AcceptedGroup, DifferenceCause, DifferenceGroup, collect_accepted_differences,
        group_differences,
    },
};

/// The part of a [`DiffReport`] that says how a new program compares with a recording. The
/// indexes in the report then mean these inputs.
#[derive(Debug)]
pub struct RecordingDiff {
    /// The recorded inputs that were compared. Never a hidden or an unused sealed one.
    pub inputs: Vec<Scenario>,
    /// On how many of them something differs and no rule accepts it.
    pub different: usize,
    /// The differences that look alike, most frequent first.
    pub groups: Vec<RecordingGroup>,
    /// The differences that a rule or setting accepts.
    pub accepted: Vec<AcceptedGroup>,
    /// How many answers of the driver were for something that nobody asked for.
    pub unasked: usize,
    /// Whether the original is no longer the recorded one.
    pub original_changed: bool,
}

/// Differences that look alike.
#[derive(Debug)]
pub struct RecordingGroup {
    /// What they are, with an example from the first of the inputs.
    pub difference: DifferenceGroup,
    /// The inputs they were seen on, as indexes.
    pub inputs: Vec<usize>,
}

/// Refuse the options that only two commands can use.
pub(super) fn refuse_options(request: &SessionDiffRequest) -> Result<(), ApiError> {
    let given: Vec<_> = [
        ("--extra", request.extra.is_some()),
        ("--read-with", !request.readers.is_empty()),
        ("--ignore-file", !request.ignore_files.is_empty()),
        ("--ignore-stderr", request.ignore_stderr),
        ("--timeout-seconds", request.timeout.is_some()),
        ("--memory-mb", request.memory_mb.is_some()),
        ("--jobs", request.jobs.is_some()),
    ]
    .into_iter()
    .filter_map(|(name, is_given)| is_given.then_some(name))
    .collect();
    if given.is_empty() {
        return Ok(());
    }
    Err(invalid(format!(
        "{} can only be used with two commands: this migration has a manifest that ATA did not write, and ata diff runs the new program as the manifest says and compares it with the recording",
        given.join(", ")
    )))
}

impl Runtime {
    /// Build the new program and compare it with the recording. Runs no sealed or hidden input
    /// and records nothing.
    pub(super) fn diff_recording(&mut self, unit: UnitAtRest) -> Result<DiffReport, ApiError> {
        let part = unit.unit;
        let request = || UnitRequest { unit: part.clone() };
        if !unit.recorded
            && let Some(waiting) = unit.decisions.undecided.first()
            && waiting.action == Action::ReRecord
        {
            return Err(waits_for_decision(&part, &waiting.proposal));
        }
        let shown = self.kernel.agent_inputs(request())?;
        if shown.undrawn {
            return Err(invalid(format!(
                "the policy of {part} hides some of the recorded inputs, and the first final check chooses which. Until then ATA cannot say which ones may be shown, so nothing was compared. Run ata --final {part} first"
            )));
        }
        // Approved requirements bring inputs of their own, which need no recording.
        let contract = self.kernel.active_contract(&part)?;
        if shown.scenarios.is_empty() && contract.scenarios.is_empty() {
            return Err(invalid(format!(
                "there is no recorded input to compare yet; add some: ata add FILE --part {part}"
            )));
        }
        let compared = self.kernel.compare(request());
        let compared = compared.map_err(|err| self.why_not_compared(&part, err))?;
        let report = compared.comparison;
        let pending = self.kernel.pending_contract_proposals(&part)?;

        let has_result: BTreeSet<&str> = report
            .points
            .iter()
            .map(|point| point.scenario_id.as_str())
            .collect();
        let inputs = shown.scenarios.into_iter().chain(contract.scenarios);
        let inputs: Vec<_> = inputs
            .filter(|input| has_result.contains(input.scenario_id.as_str()))
            .collect();
        let index: BTreeMap<&str, usize> = inputs
            .iter()
            .enumerate()
            .map(|(index, input)| (input.scenario_id.as_str(), index))
            .collect();

        let mut different: BTreeSet<usize> = BTreeSet::new();
        let mut groups = Vec::new();
        for (difference, scenarios) in group_differences(Some(&report), None, &pending, false) {
            if matches!(difference.cause, DifferenceCause::Incomplete { .. }) {
                continue;
            }
            let seen: BTreeSet<usize> = scenarios
                .iter()
                .filter_map(|id| index.get(id.as_str()).copied())
                .collect();
            different.extend(&seen);
            groups.push(RecordingGroup {
                difference,
                // The report lists the inputs in this order too, so the example stays first.
                inputs: seen.into_iter().collect(),
            });
        }
        let (mut not_checked, unasked) = without_result(&report, &index);
        // An exclusion is never a verified match, so an input with nothing else was not checked.
        let compared: BTreeSet<&str> = report
            .points
            .iter()
            .filter(|point| {
                let mut outcomes = point.outcomes.iter();
                outcomes.any(|outcome| outcome.status != Status::Excluded)
            })
            .map(|point| point.scenario_id.as_str())
            .collect();
        for (id, &input) in &index {
            if !compared.contains(id) {
                not_checked.entry(input).or_insert_with(|| {
                    "the rules in force exclude everything of it from the comparison".into()
                });
            }
        }
        not_checked.retain(|input, _| !different.contains(input));

        let original_changed = unit
            .problems
            .iter()
            .any(|problem| problem.starts_with("the original changed"));
        let mut remarks: Vec<_> = unit
            .problems
            .iter()
            .map(|problem| format!("Out of date: {problem}."))
            .collect();
        let mut answer = DiffReport {
            given: inputs.len(),
            same: inputs.len() - different.len() - not_checked.len(),
            not_checked: not_checked.into_iter().collect(),
            recording: Some(RecordingDiff {
                different: different.len(),
                groups,
                accepted: collect_accepted_differences(Some(&report), None),
                unasked,
                original_changed,
                inputs,
            }),
            ..DiffReport::default()
        };
        if answer.verdict() == Verdict::NoDifference
            && unit.gate.is_some_and(|gate| !gate.response.event.passed)
        {
            remarks.push("The last final check failed. If you changed nothing since then, the reason is something that ata diff does not run, such as an input that is kept secret; ata says more.".into());
        }
        answer.remarks = remarks;
        answer.part = Some(part);
        Ok(answer)
    }

    /// Say what stopped a comparison. Only visible inputs ran, so the words of the tool tell of no
    /// hidden one.
    fn why_not_compared(&self, part: &str, err: ApiError) -> ApiError {
        if err.code != ErrorCode::SideFailure {
            return sanitize_agent_error(err);
        }
        match err.message.strip_prefix("target.prepare: ") {
            Some(reason) => super::session::not_built(reason),
            None => invalid(format!(
                "the new program of {part} could not be run, so nothing was compared: {}. Fix it, then run ata diff again",
                err.message
                    .strip_prefix("target.run: ")
                    .unwrap_or(&err.message)
            )),
        }
    }
}

/// Why inputs have no complete result, by index, and how many answers were for no known input.
fn without_result(
    report: &CompareReport,
    index: &BTreeMap<&str, usize>,
) -> (BTreeMap<usize, String>, usize) {
    let mut reasons = BTreeMap::new();
    let mut unasked = 0;
    for (id, reason) in &report.failures {
        if let Some(&input) = index.get(id.as_str()) {
            reasons.insert(input, format!("the new program gave no result: {reason}"));
        }
    }
    for unexpected in &report.unexpected {
        match index.get(unexpected.scenario_id.as_str()) {
            Some(&input) => {
                let kind = unexpected.kind.as_str();
                reasons
                    .entry(input)
                    .or_insert_with(|| format!("the driver gave an answer that is {kind}"));
            }
            None => unasked += 1,
        }
    }
    for point in &report.points {
        let is_missing = point
            .outcomes
            .iter()
            .any(|outcome| matches!(outcome.status, Status::Missing | Status::NotRun));
        if let Some(&input) = index.get(point.scenario_id.as_str()).filter(|_| is_missing) {
            reasons
                .entry(input)
                .or_insert_with(|| format!("there is no result for {}", point.point));
        }
    }
    (reasons, unasked)
}

impl RecordingDiff {
    /// What this comparison does not say.
    pub(super) fn notes(&self) -> Vec<String> {
        let mut notes = vec![
            "Only these recorded inputs were compared, and only what the manifest observes. This is a working result, not the final check.".to_owned(),
        ];
        let accepted: u64 = self.accepted.iter().map(|group| group.count).sum();
        if accepted > 0 {
            notes.push(format!(
                "{accepted} more differences were not counted, because the rules in force accept them."
            ));
        }
        if self.unasked > 0 {
            notes.push(format!(
                "The driver of the new program gave {} answers for something that it was not asked.",
                self.unasked
            ));
        }
        notes
    }

    /// Whether only a decision of the user is missing for every difference.
    fn waits(&self) -> bool {
        let waits = |group: &RecordingGroup| {
            matches!(
                group.difference.cause,
                DifferenceCause::WaitingDecision { .. }
            )
        };
        !self.groups.is_empty() && self.groups.iter().all(waits)
    }

    /// Whether every difference is in stderr of runs that both failed, or waits for a decision.
    fn is_crash_stderr(&self) -> bool {
        let explains = |group: &RecordingGroup| {
            matches!(
                group.difference.cause,
                DifferenceCause::CrashStderr | DifferenceCause::WaitingDecision { .. }
            )
        };
        self.groups.iter().all(explains)
    }

    /// What to do next.
    pub(super) fn next(&self, part: &str, verdict: Verdict) -> String {
        match verdict {
            Verdict::Difference if self.waits() => format!(
                "only differences that waiting proposals cover are left; run the final check: ata --final {part}"
            ),
            Verdict::Difference if self.is_crash_stderr() => stderr_next(part),
            Verdict::Difference => format!(
                "fix the new program, then run the same command again. If a difference has to stay, propose it yourself, without asking, and go on: ata propose {part} --contract FILE --reason TEXT; only the decision is the person's"
            ),
            Verdict::NotChecked => {
                "change what kept these inputs from being checked, then run the same command again"
                    .into()
            }
            Verdict::NoDifference if self.original_changed => format!(
                "restore the original files; or, if the change is wanted, run ata start --again --part {part}"
            ),
            Verdict::NoDifference => format!(
                "add other inputs with ata add FILE, or run the final check: ata --final {part}"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuse_options_rejects_memory_mb_on_hand_written_manifest() {
        assert!(refuse_options(&SessionDiffRequest::default()).is_ok());
        for mb in [0u64, 2048] {
            let err = refuse_options(&SessionDiffRequest {
                memory_mb: Some(mb),
                ..SessionDiffRequest::default()
            })
            .unwrap_err();
            assert!(err.message.contains("--memory-mb"), "{}", err.message);
        }
    }
}
