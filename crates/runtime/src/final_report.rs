//! Final verification report: groups visible and revealed sealed differences, summarizes
//! accepted differences and input coverage, and classifies each unit's end state and next step.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::{
    api::{AgentKernelApi as _, ApiError, GateEnvironment, GateResponse, UnitRequest},
    compare::{CompareReport, Diff, DiffKind, PointReport, Status},
    contract::{Category, Contract, Path as SelectorPath, Segment},
    decisions::AcceptedBy,
    json::parse_strict,
    policy::VerificationMode,
    sealed::RevealedBatch,
    state::{Action, Proposal, Store as _},
    value::{Data, Value},
};

use crate::{
    Runtime,
    diff::{ProgramInput, Tried},
    generator::{GeneratorIdentity, generator_identity, producer_name},
    open::store_for,
    start::GIVE_INPUTS,
    tool_log::ToolUse,
    work::SavedDiff,
};

/// Maximum characters shown in a plain-text value preview before truncating.
const MAX_PREVIEW_CHARS: usize = 200;

/// The next step when only stderr of runs that both failed differs: nothing in it waits for the
/// person but the decision.
pub(crate) fn propose_ignoring_stderr(unit: &str) -> String {
    format!(
        "propose it yourself, without asking: ata propose {unit} --ignore-stderr --reason \"crash stderr differs between languages\", then go on and run ata --final {unit}; only the decision is the person's"
    )
}

/// The step out of a history that cannot be authenticated.
pub(crate) const RECOVER: &str = "ata recover, which the person runs in a terminal";

/// Overall status of a unit or final check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndState {
    /// Behavior check passed; no more ATA checks are needed unless code changes.
    Done,
    /// Actionable failure or mismatch remains to fix or propose.
    Fix,
    /// Only undecided human proposals keep the gate from passing.
    WaitingForDecision,
}

impl EndState {
    /// Wire and display label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Fix => "fix",
            Self::WaitingForDecision => "waiting-for-decision",
        }
    }
}

/// Aggregated final check report across one or more units.
#[derive(Debug, Clone)]
pub struct FinalReport {
    /// Per-unit final reports in request order.
    pub units: Vec<FinalUnitReport>,
    /// Overall end state (`Fix` > `WaitingForDecision` > `Done`).
    pub end_state: EndState,
    /// Which tools were used, from the unprotected log; `None` when nothing is known.
    pub tool_use: Option<ToolUse>,
    /// One line on files that the old program names and that no program gets.
    pub not_shared: Option<String>,
}

/// Final check report for one unit.
#[derive(Debug, Clone)]
pub struct FinalUnitReport {
    /// Gate response (agent-redacted when run on the agent channel).
    pub gate: GateResponse,
    /// Unit end state.
    pub end_state: EndState,
    /// Actionable next step; `Some` only when `end_state == EndState::Fix`.
    pub next: Option<String>,
    /// Sorted distinct `pass_env` variable names configured on the tool driver (never values).
    pub pass_env: Vec<String>,
    /// Non-default `memory_mb` limit configured on the tool driver (`Some(0)` = off, `None` = default).
    pub memory_mb: Option<u64>,
    /// Grouped unaccepted differences and incomplete outcomes from visible and revealed sealed arms.
    pub differences: Vec<DifferenceGroup>,
    /// Grouped accepted differences from visible and revealed sealed arms.
    pub accepted_differences: Vec<AcceptedGroup>,
    /// Fields that visible and revealed sealed arms checked by type only, equal values included.
    pub checked_by_type: Vec<TypeOnlyField>,
    /// Whether `ata propose <unit> --ignore-stderr` is suggested for crash stderr differences.
    pub suggest_ignore_stderr: bool,
    /// Summary of checked inputs and untested dimensions from visible ATA data.
    pub coverage: CoverageSummary,
    /// Caller-chosen `fixed` positions on visible inputs (e.g. `args[1]`, `stdin`, `files["a.txt"]`, `env["FOO"]`).
    pub fixed_positions: Vec<String>,
    /// Registered custom generators for this unit, with their content digests.
    pub generators: Vec<GeneratorIdentity>,
    /// Whether hidden arm accepted-difference counts were omitted from `gate.decisions`.
    pub hidden_not_counted: bool,
}

/// Plain-text preview of a diff value alongside its original canonical JSON string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValuePreview {
    /// Plain human-readable rendering (decoded UTF-8 `$bytes` or concise value summary).
    pub text: String,
    /// Original canonical JSON text from the comparator.
    pub raw: String,
}

/// One representative difference example for a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffExample {
    /// Plain-words location (e.g. `"stdout"`, `"file out.txt"`, `"return value"`).
    pub location: String,
    /// Original selector path from the comparator.
    pub path: String,
    /// Plain-words difference kind.
    pub kind: String,
    /// Expected (baseline or requirement) value preview, when present.
    pub expected: Option<ValuePreview>,
    /// Actual (target) value preview, when present.
    pub actual: Option<ValuePreview>,
}

/// Classification of a grouped difference or incomplete outcome.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum DifferenceCause {
    /// Both sides exited non-zero and `stderr` differed.
    CrashStderr,
    /// Mismatch covered by an undecided `set-contract` proposal.
    WaitingDecision {
        /// Proposal id (`p-<n>`).
        proposal: String,
        /// Plain-words location.
        location: String,
    },
    /// Other behavioral mismatch grouped by plain location and diff kind.
    Mismatch {
        /// Plain-words location.
        location: String,
        /// Plain-words diff kind.
        kind: String,
    },
    /// Missing, not-run, unexpected, or failed scenario outcome.
    Incomplete {
        /// Plain reason.
        reason: String,
    },
}

/// One group of similar unaccepted differences across visible and revealed sealed arms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DifferenceGroup {
    /// Cause classification.
    pub cause: DifferenceCause,
    /// Total occurrences (`visible_count + sealed_count`).
    pub count: u64,
    /// Occurrences in the visible arm.
    pub visible_count: u64,
    /// Occurrences in the revealed sealed arm.
    pub sealed_count: u64,
    /// One representative diff example, when available.
    pub example: Option<DiffExample>,
}

/// One group of accepted differences across visible and revealed sealed arms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedGroup {
    /// Plain-words location.
    pub location: String,
    /// Plain-words category (`"ignored"`, `"allowed to differ"`, etc.).
    pub category: String,
    /// Contract rule id, when accepted by an explicit rule.
    pub rule_id: Option<String>,
    /// Who accepted the difference.
    pub accepted_by: AcceptedBy,
    /// Total occurrences (`visible_count + sealed_count`).
    pub count: u64,
    /// Occurrences in the visible arm.
    pub visible_count: u64,
    /// Occurrences in the revealed sealed arm.
    pub sealed_count: u64,
    /// One representative diff example, when available.
    pub example: Option<DiffExample>,
}

/// One field that a `match-type` rule checked by type only, never by value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeOnlyField {
    /// The full selector path of the rule.
    pub path: String,
    /// Contract rule id.
    pub rule_id: String,
    /// Total points where the type matched (`visible_count + sealed_count`).
    pub count: u64,
    /// Points in the visible arm.
    pub visible_count: u64,
    /// Points in the revealed sealed arm.
    pub sealed_count: u64,
}

/// Summary of what inputs were checked and what dimensions were never tried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverageSummary {
    /// Total inputs checked across origins.
    pub checked_inputs: u64,
    /// One concise plain-words summary line.
    pub short_line: String,
    /// Untested dimensions or coverage limits derived strictly from ATA's own data.
    pub never_tried: Vec<String>,
}

/// What the visible recorded inputs of a unit cover, whether or not a check ran.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputCoverage {
    /// How many there are; `None` while they are withheld, because the hidden part is not drawn
    /// yet.
    pub recorded: Option<u64>,
    /// What none of them tried, in whole sentences.
    pub never_tried: Vec<String>,
    /// The same in a few words each, without what concerns the marks.
    pub short: Vec<&'static str>,
    /// Caller-chosen `fixed` positions on visible inputs.
    pub fixed_positions: Vec<String>,
}

/// Decode a canonical JSON value string from `Diff.expected` / `Diff.actual` into a plain-text
/// preview while preserving the original canonical JSON in `raw`.
pub fn preview_value(raw: &str) -> ValuePreview {
    let text = match parse_strict(raw)
        .ok()
        .and_then(|json| Value::from_json(&json).ok())
    {
        Some(value) => format_value(&value),
        None => truncate_text(raw, raw.len()),
    };
    ValuePreview {
        text,
        raw: raw.to_owned(),
    }
}

fn format_value(value: &Value) -> String {
    match &value.data {
        Data::Bytes(bytes) => {
            if !bytes.contains(&0)
                && let Ok(text) = std::str::from_utf8(bytes)
            {
                truncate_text(text, bytes.len())
            } else {
                format!("{} bytes (binary)", bytes.len())
            }
        }
        Data::String(s) => truncate_text(s, s.len()),
        Data::Null => "null".to_owned(),
        Data::Bool(b) => b.to_string(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => f.to_string(),
        Data::List(items) => {
            let rendered = format!(
                "[{}]",
                items
                    .iter()
                    .map(format_inline_value)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            truncate_text(&rendered, rendered.len())
        }
        Data::Map(entries) => {
            let rendered = format!(
                "{{{}}}",
                entries
                    .iter()
                    .map(|(k, v)| format!("{}: {}", format_inline_value(k), format_inline_value(v)))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            truncate_text(&rendered, rendered.len())
        }
        Data::Extension { tag, payload } => {
            let rendered = format!("{tag}({payload})");
            truncate_text(&rendered, rendered.len())
        }
    }
}

/// `value` on one line, with strings in quotes, cut when it is long.
pub fn format_inline_value(value: &Value) -> String {
    match &value.data {
        Data::String(s) => format!("{s:?}"),
        _ => format_value(value),
    }
}

fn truncate_text(text: &str, total_bytes: usize) -> String {
    if text.chars().count() <= MAX_PREVIEW_CHARS {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(MAX_PREVIEW_CHARS).collect();
    format!("{prefix}… ({total_bytes} bytes)")
}

/// Convert a selector path into plain words (e.g. `end:$.stdout` -> `"stdout"`).
pub fn plain_location(path: &str) -> String {
    let Ok(parsed) = SelectorPath::parse(path) else {
        return path.to_owned();
    };
    match parsed.segments.as_slice() {
        [Segment::Component(name)] if name == "stdout" => "stdout".to_owned(),
        [Segment::Component(name)] if name == "stderr" => "stderr".to_owned(),
        [Segment::Component(name)] if name == "exit_code" => "exit code".to_owned(),
        [Segment::Component(name), Segment::Key(key), ..]
            if name == "changed_files" || name == "files" =>
        {
            let decoded = parse_strict(key)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| key.clone());
            format!("file {decoded}")
        }
        [Segment::Component(name), Segment::Ok, ..] if name == "result" => {
            "return value".to_owned()
        }
        [Segment::Component(name), Segment::Error, Segment::Kind] if name == "result" => {
            "error kind".to_owned()
        }
        [Segment::Component(name), Segment::Error, Segment::Native] if name == "result" => {
            "native error type".to_owned()
        }
        [Segment::Component(name), Segment::Error, Segment::Message] if name == "result" => {
            "error message".to_owned()
        }
        [Segment::Component(name), Segment::Error] if name == "result" => "error".to_owned(),
        [Segment::Component(name)] if name == "result" => "result".to_owned(),
        [Segment::Component(other), ..] => other.clone(),
        _ => path.to_owned(),
    }
}

/// Convert a comparator diff kind into plain words.
pub const fn plain_diff_kind(kind: DiffKind) -> &'static str {
    match kind {
        DiffKind::Type => "different type",
        DiffKind::Value => "different value",
        DiffKind::Missing => "missing",
        DiffKind::Extra => "extra",
        DiffKind::Length => "different length",
        DiffKind::ErrorKind => "different error kind",
        DiffKind::Message => "different error message",
    }
}

/// Convert a contract category into plain words for accepted differences.
const fn plain_category(category: Category) -> &'static str {
    match category {
        Category::Excluded => "ignored",
        Category::MayDiffer => "allowed to differ",
        Category::MatchType => "checked by type only",
        Category::MustChange => "changed as required",
        Category::NewRequirement => "new requirement",
        Category::Preserve => "relaxed comparison",
    }
}

/// Where a difference of a rule of `category` is. A type check names one field, which the plain
/// words ("return value", "file db.json") would not tell apart from another, so it keeps the path.
fn location_of(category: Category, path: &str) -> String {
    if category == Category::MatchType {
        path.to_owned()
    } else {
        plain_location(path)
    }
}

fn diff_example(category: Category, diff: &Diff) -> DiffExample {
    DiffExample {
        location: location_of(category, &diff.path),
        path: diff.path.clone(),
        kind: plain_diff_kind(diff.kind).to_owned(),
        expected: diff.expected.as_deref().map(preview_value),
        actual: diff.actual.as_deref().map(preview_value),
    }
}

fn exited_nonzero(point: &PointReport) -> bool {
    let is_nonzero = |obs: Option<&ata_types::scenario::Observation>| {
        obs.and_then(|o| o.values.get("exit_code"))
            .is_some_and(|v| matches!(&v.data, Data::Int(code) if code.as_str() != "0"))
    };
    is_nonzero(point.baseline.as_ref()) && is_nonzero(point.target.as_ref())
}

fn is_stderr_path(path: &SelectorPath) -> bool {
    matches!(
        path.segments.as_slice(),
        [Segment::Component(name), ..] if name == "stderr"
    )
}

fn covering_pending_proposal(
    pending: &[(Proposal, Contract)],
    scenario_id: &str,
    diff_path: &SelectorPath,
) -> Option<(String, Category)> {
    for (proposal, contract) in pending.iter().rev() {
        let mut rules = contract.rules.iter();
        if let Some(rule) = rules.find(|rule| rule.covers(scenario_id, diff_path)) {
            return Some((proposal.id.clone(), rule.category));
        }
    }
    None
}

/// Group unaccepted differences and incomplete outcomes across visible and revealed sealed arms.
fn collect_differences(
    visible: Option<&CompareReport>,
    sealed: Option<&CompareReport>,
    pending: &[(Proposal, Contract)],
    agent_channel: bool,
) -> (Vec<DifferenceGroup>, bool) {
    let result: Vec<DifferenceGroup> = group_differences(visible, sealed, pending, agent_channel)
        .into_iter()
        .map(|(group, _)| group)
        .collect();
    let suggest_ignore_stderr = result
        .iter()
        .any(|group| matches!(group.cause, DifferenceCause::CrashStderr));
    (result, suggest_ignore_stderr)
}

/// The groups, most frequent first, each with the ids of the scenarios it was seen on. The example
/// of a group is from the first of them.
pub(crate) fn group_differences(
    visible: Option<&CompareReport>,
    sealed: Option<&CompareReport>,
    pending: &[(Proposal, Contract)],
    agent_channel: bool,
) -> Vec<(DifferenceGroup, Vec<String>)> {
    #[derive(Default)]
    struct Seen {
        visible: u64,
        sealed: u64,
        example: Option<DiffExample>,
        scenarios: Vec<String>,
    }
    let mut groups: BTreeMap<DifferenceCause, Seen> = BTreeMap::new();

    let mut record =
        |cause: DifferenceCause, is_sealed: bool, scenario: &str, example: Option<DiffExample>| {
            let entry = groups.entry(cause).or_default();
            if is_sealed {
                entry.sealed += 1;
            } else {
                entry.visible += 1;
            }
            if entry.example.is_none() {
                entry.example = example;
            }
            // A report lists the points of a scenario one after the other.
            if entry.scenarios.last().is_none_or(|last| last != scenario) {
                entry.scenarios.push(scenario.to_owned());
            }
        };

    for (report, is_sealed) in [(visible, false), (sealed, true)] {
        let Some(report) = report else { continue };
        for unexpected in &report.unexpected {
            record(
                DifferenceCause::Incomplete {
                    reason: format!("unexpected {} observation", unexpected.kind.as_str()),
                },
                is_sealed,
                &unexpected.scenario_id,
                None,
            );
        }
        for (scenario, reason) in &report.failures {
            let reason = if agent_channel {
                "scenario failed".to_owned()
            } else {
                format!("scenario failed: {reason}")
            };
            record(
                DifferenceCause::Incomplete { reason },
                is_sealed,
                scenario,
                None,
            );
        }
        for point in &report.points {
            let both_crashed = exited_nonzero(point);
            for outcome in &point.outcomes {
                match outcome.status {
                    Status::Missing => {
                        record(
                            DifferenceCause::Incomplete {
                                reason: "missing observation".to_owned(),
                            },
                            is_sealed,
                            &point.scenario_id,
                            None,
                        );
                    }
                    Status::NotRun => {
                        record(
                            DifferenceCause::Incomplete {
                                reason: "not run".to_owned(),
                            },
                            is_sealed,
                            &point.scenario_id,
                            None,
                        );
                    }
                    Status::Mismatch => {
                        if outcome.differences.is_empty() {
                            let location = outcome
                                .path
                                .as_deref()
                                .map(|path| location_of(outcome.category, path))
                                .unwrap_or_else(|| point.point.clone());
                            record(
                                DifferenceCause::Mismatch {
                                    location,
                                    kind: "mismatch".to_owned(),
                                },
                                is_sealed,
                                &point.scenario_id,
                                None,
                            );
                        }
                        for diff in &outcome.differences {
                            let parsed = SelectorPath::parse(&diff.path).ok();
                            let cause = if let Some(ref diff_path) = parsed
                                && let Some((proposal, waiting)) = covering_pending_proposal(
                                    pending,
                                    &point.scenario_id,
                                    diff_path,
                                ) {
                                let category = if waiting == Category::MatchType {
                                    waiting
                                } else {
                                    outcome.category
                                };
                                DifferenceCause::WaitingDecision {
                                    proposal,
                                    location: location_of(category, &diff.path),
                                }
                            } else if both_crashed && parsed.as_ref().is_some_and(is_stderr_path) {
                                DifferenceCause::CrashStderr
                            } else {
                                DifferenceCause::Mismatch {
                                    location: location_of(outcome.category, &diff.path),
                                    kind: plain_diff_kind(diff.kind).to_owned(),
                                }
                            };
                            record(
                                cause,
                                is_sealed,
                                &point.scenario_id,
                                Some(diff_example(outcome.category, diff)),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    let mut result: Vec<_> = groups
        .into_iter()
        .map(|(cause, seen)| {
            let group = DifferenceGroup {
                cause,
                count: seen.visible + seen.sealed,
                visible_count: seen.visible,
                sealed_count: seen.sealed,
                example: seen.example,
            };
            (group, seen.scenarios)
        })
        .collect();
    result.sort_by(|(a, _), (b, _)| b.count.cmp(&a.count).then_with(|| a.cause.cmp(&b.cause)));
    result
}

/// Group accepted differences across visible and revealed sealed arms (never hidden).
pub(crate) fn collect_accepted_differences(
    visible: Option<&CompareReport>,
    sealed: Option<&CompareReport>,
) -> Vec<AcceptedGroup> {
    type Key = (String, String, Option<String>, AcceptedBy);
    let mut groups: BTreeMap<Key, (u64, u64, Option<DiffExample>)> = BTreeMap::new();

    for (report, is_sealed) in [(visible, false), (sealed, true)] {
        let Some(report) = report else { continue };
        for point in &report.points {
            for outcome in &point.outcomes {
                if !outcome.accepts_difference() {
                    continue;
                }
                let path = outcome.path.as_deref();
                let path = path.or_else(|| outcome.differences.first().map(|d| d.path.as_str()));
                let location = path
                    .map(|path| location_of(outcome.category, path))
                    .unwrap_or_else(|| point.point.clone());
                let category = plain_category(outcome.category).to_owned();
                let rule_id = outcome.rule_id.clone();
                let accepted_by = outcome.accepted_by.unwrap_or(AcceptedBy::Tool);
                let key = (location, category, rule_id, accepted_by);
                let entry = groups.entry(key).or_insert((0, 0, None));
                if is_sealed {
                    entry.1 += 1;
                } else {
                    entry.0 += 1;
                }
                if entry.2.is_none() {
                    let first = outcome.differences.first();
                    entry.2 = first.map(|diff| diff_example(outcome.category, diff));
                }
            }
        }
    }

    let mut result: Vec<AcceptedGroup> = groups
        .into_iter()
        .map(
            |(
                (location, category, rule_id, accepted_by),
                (visible_count, sealed_count, example),
            )| {
                AcceptedGroup {
                    location,
                    category,
                    rule_id,
                    accepted_by,
                    count: visible_count + sealed_count,
                    visible_count,
                    sealed_count,
                    example,
                }
            },
        )
        .collect();
    result.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.location.cmp(&b.location))
            .then_with(|| a.category.cmp(&b.category))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
            .then_with(|| a.accepted_by.cmp(&b.accepted_by))
    });
    result
}

/// The fields that `match-type` rules checked in visible and revealed sealed arms (never hidden),
/// by path and rule. A point whose type differs is a difference and is not counted here.
fn collect_checked_by_type(
    visible: Option<&CompareReport>,
    sealed: Option<&CompareReport>,
) -> Vec<TypeOnlyField> {
    let mut fields: BTreeMap<(&str, &str), (u64, u64)> = BTreeMap::new();
    for (report, is_sealed) in [(visible, false), (sealed, true)] {
        let Some(report) = report else { continue };
        for outcome in report.points.iter().flat_map(|point| &point.outcomes) {
            if outcome.category != Category::MatchType
                || !matches!(outcome.status, Status::Match | Status::DiffersAsAllowed)
            {
                continue;
            }
            let (Some(path), Some(rule_id)) = (&outcome.path, &outcome.rule_id) else {
                continue;
            };
            let counts = fields.entry((path, rule_id)).or_default();
            if is_sealed {
                counts.1 += 1;
            } else {
                counts.0 += 1;
            }
        }
    }
    fields
        .into_iter()
        .map(
            |((path, rule_id), (visible_count, sealed_count))| TypeOnlyField {
                path: path.to_owned(),
                rule_id: rule_id.to_owned(),
                count: visible_count + sealed_count,
                visible_count,
                sealed_count,
            },
        )
        .collect()
}

fn build_coverage(gate: &GateResponse, inputs: InputCoverage) -> CoverageSummary {
    let origins = &gate.input_origins;
    let checked_inputs =
        origins.start + origins.added + origins.revealed + origins.sealed + origins.new_requirement;
    let mut never_tried = inputs.never_tried;

    if !gate.copy_scan.too_small_files.is_empty() {
        never_tried.push(format!(
            "original files too small for copy scan: {}",
            gate.copy_scan.too_small_files.join(", ")
        ));
    }

    if gate.sealed.status == "unavailable" {
        match gate.sealed.reason.as_deref().filter(|r| !r.is_empty()) {
            Some(reason) => never_tried.push(format!("sealed inputs unavailable: {reason}")),
            None => never_tried.push("sealed inputs were unavailable".to_owned()),
        }
    } else if gate
        .sealed
        .batches
        .iter()
        .any(|batch| !batch.exhausted && batch.count > 0)
    {
        never_tried.push("sealed inputs stopped before trying every possible variation".to_owned());
    }

    let noun = if checked_inputs == 1 {
        "input"
    } else {
        "inputs"
    };
    let short_line = if inputs.short.is_empty() {
        format!("Checked {checked_inputs} {noun}.")
    } else {
        format!(
            "Checked {checked_inputs} {noun} ({}).",
            inputs.short.join(", ")
        )
    };

    CoverageSummary {
        checked_inputs,
        short_line,
        never_tried,
    }
}

fn classify_end_state_and_next(
    gate: &GateResponse,
    raw_reasons: &[String],
    differences: &[DifferenceGroup],
    suggest_ignore_stderr: bool,
    is_generated: bool,
) -> (EndState, Option<String>) {
    if gate.event.passed {
        return (EndState::Done, None);
    }

    let unit = &gate.event.unit;
    let has_non_waiting_diff = differences
        .iter()
        .any(|group| !matches!(group.cause, DifferenceCause::WaitingDecision { .. }));
    let hidden_failed = gate
        .arms
        .iter()
        .any(|arm| arm.kind == "hidden" && arm.status == "fail");
    let sealed_failed = gate.sealed.status == "fail";
    let checker_failed = gate.checkers.iter().any(|checker| checker.failed > 0);
    let copy_scan_failed = gate.copy_scan.status == "fail";

    let has_undecided_contract = gate
        .decisions
        .undecided
        .iter()
        .any(|p| p.action == Action::SetContract);
    let has_undecided_rerecord = gate
        .decisions
        .undecided
        .iter()
        .any(|p| p.action == Action::ReRecord);

    let is_waiting_reason = |reason: &str| {
        if reason.contains("which nobody has decided") {
            return true;
        }
        if reason.contains("does not reproduce the baseline")
            && (has_undecided_contract || has_undecided_rerecord)
        {
            return true;
        }
        if (reason == "stale original revision"
            || reason.starts_with("the original changed since it was recorded"))
            && has_undecided_rerecord
        {
            return true;
        }
        if (reason == "mismatches outside the approved contract"
            || reason == "visible comparison has mismatches outside the approved contract")
            && has_undecided_contract
            && !differences.is_empty()
            && !has_non_waiting_diff
        {
            return true;
        }
        false
    };

    let only_waiting = !has_non_waiting_diff
        && !hidden_failed
        && !sealed_failed
        && !checker_failed
        && !copy_scan_failed
        && !raw_reasons.is_empty()
        && raw_reasons.iter().all(|r| is_waiting_reason(r));

    if only_waiting {
        return (EndState::WaitingForDecision, None);
    }
    if raw_reasons
        .iter()
        .any(|r| r == "no trusted baseline for this unit")
    {
        // Nothing ran, so the new program is not what is wrong.
        return if has_undecided_rerecord {
            (EndState::WaitingForDecision, Some("ata decide".into()))
        } else if is_generated {
            (EndState::Fix, Some(GIVE_INPUTS.into()))
        } else {
            (
                EndState::Fix,
                Some(format!("ata start --again --part {unit}")),
            )
        };
    }

    let only_crash_stderr = suggest_ignore_stderr
        && !differences.is_empty()
        && differences
            .iter()
            .all(|group| matches!(group.cause, DifferenceCause::CrashStderr))
        && !hidden_failed
        && !sealed_failed
        && !checker_failed
        && !copy_scan_failed
        && raw_reasons.iter().all(|r| {
            r == "mismatches outside the approved contract"
                || r == "visible comparison has mismatches outside the approved contract"
        });

    let next = if only_crash_stderr {
        propose_ignoring_stderr(unit)
    } else if raw_reasons.iter().any(|r| {
        r.starts_with("unauthenticated history:")
            || r.starts_with("historical baseline is unauthenticated")
            || r.starts_with("historical contract")
            || r.starts_with("historical policy")
            || r.contains("recovery is required")
    }) {
        RECOVER.to_owned()
    } else if raw_reasons
        .iter()
        .any(|r| r == "baseline-free verification requires explicit confirmation after recovery")
    {
        format!("ata start --again --part {unit}")
    } else if raw_reasons.iter().any(|r| {
        r == "gate policy requires --env separate"
            || r.starts_with("original sources are present in separate gate environment")
    }) {
        format!("ata --final {unit} --env separate")
    } else if raw_reasons.iter().any(|r| {
        r.starts_with("separate gate requires a trusted reproduce event")
            || r.contains("`ata reproduce`")
    }) {
        format!("ata reproduce {unit}")
    } else if copy_scan_failed
        || raw_reasons
            .iter()
            .any(|r| r.starts_with("copy scan detected") || r.starts_with("copy scan failed"))
    {
        format!(
            "replace the code that was copied; if it has to stay, only the person can allow it: ata propose {unit} --policy <POLICY_FILE> --reason \"allow justified copy_scan.ignore\", then ata decide"
        )
    } else if raw_reasons.iter().any(|r| {
        matches!(
            r.as_str(),
            "stale original revision"
                | "original revision changed during gate"
                | "original revision changed during baseline reproduction"
        ) || r.starts_with("the original changed since it was recorded")
    }) {
        format!(
            "restore the original files or run ata start --again --part {unit}, then run ata --final {unit}"
        )
    } else if raw_reasons
        .iter()
        .any(|r| r.starts_with("stale baseline: the scenario pool has inputs"))
    {
        format!("ata start, which records the new inputs, then run ata --final {unit}")
    } else if raw_reasons
        .iter()
        .any(|r| r.starts_with("stale baseline: ") || r.contains("does not reproduce the baseline"))
    {
        format!("ata start --again --part {unit}, then run ata --final {unit}")
    } else if raw_reasons.iter().any(|r| {
        r.contains("too few sealed inputs could be made")
            || r.contains("no recorded input can be varied")
            || r.contains("every possible sealed input was already tried")
    }) {
        format!(
            "add other inputs that the old program answers in the same way every time: ata add FILE --part {unit}, then run ata --final {unit}"
        )
    } else if raw_reasons.iter().any(|r| {
        r.starts_with("check \"")
            && (r.contains("\" pins checker ") || r.contains("\" references "))
            || r.starts_with("gate policy requires ") && r.contains(" hidden scenarios, but only ")
    }) {
        format!(
            "the check policy does not fit any more, and only the person can change it: ata propose {unit} --policy <POLICY_FILE> --reason \"...\", then ata decide"
        )
    } else if raw_reasons == ["the report evaluates no behavioral assertion"] {
        format!(
            "the approved rules leave nothing to check: add inputs with ata add FILE --part {unit}, or propose other rules with ata propose {unit} --contract FILE --reason \"...\""
        )
    } else if differences.is_empty() && raw_reasons.iter().any(|r| r.starts_with("check \"")) {
        format!("fix what the configured check reports, then run ata --final {unit}")
    } else {
        let mut next =
            format!("fix the target (use ata diff {unit} to inspect), then run ata --final {unit}");
        if has_non_waiting_diff {
            next.push_str(&format!(
                ". Where a difference is meant, propose it yourself, without asking: ata propose {unit} --contract FILE --reason \"...\", and go on; only the decision is the person's"
            ));
        }
        next
    };

    (EndState::Fix, Some(next))
}

/// Resolve generator identities for a final-check unit report, preferring digests bound in the
/// gate's published `revealed-batch:0` over live `.ata/work/diff.json` files so cached reuse and
/// `--env separate` always report the exact bound digests.
fn report_generators(
    store: &ata_host::store::FsStore,
    root: &std::path::Path,
    unit: &str,
    revealed_digest: Option<&str>,
) -> Vec<GeneratorIdentity> {
    let saved = SavedDiff::read(store)
        .ok()
        .flatten()
        .and_then(|mut saved| saved.generators.remove(unit))
        .unwrap_or_default();
    if let Some(digest) = revealed_digest
        && let Ok(tx) = store.lock()
        && let Ok(Some(raw)) = tx.object(digest.to_owned())
        && let Ok(batch) = raw.parse::<RevealedBatch>()
    {
        let mut from_revealed: Vec<GeneratorIdentity> = Vec::new();
        for entry in &batch.entries {
            for record in entry.scenario.provenance.iter().flatten() {
                if record.producer.version != "custom" {
                    continue;
                }
                if from_revealed
                    .iter()
                    .any(|seen| seen.digest == record.producer.digest)
                {
                    continue;
                }
                let command = saved
                    .iter()
                    .find(|cmd| {
                        generator_identity(cmd, root)
                            .is_ok_and(|id| id.digest == record.producer.digest)
                    })
                    .or_else(|| {
                        saved
                            .iter()
                            .find(|cmd| producer_name(cmd) == record.producer.name)
                    })
                    .cloned()
                    .unwrap_or_else(|| record.producer.name.clone());
                from_revealed.push(GeneratorIdentity {
                    command,
                    digest: record.producer.digest.clone(),
                });
            }
        }
        if !from_revealed.is_empty() {
            return from_revealed;
        }
    }
    saved
        .into_iter()
        .filter_map(|line| generator_identity(&line, root).ok())
        .collect()
}

/// The end state of several units together: `Fix`, then `WaitingForDecision`, then `Done`.
pub(crate) fn aggregate_end_state(units: impl Iterator<Item = EndState>) -> EndState {
    units
        .max_by_key(|state| match state {
            EndState::Done => 0,
            EndState::WaitingForDecision => 1,
            EndState::Fix => 2,
        })
        .unwrap_or(EndState::Done)
}

impl Runtime {
    /// Run the final verification check for `units`, sharing one sealed-input budget across all
    /// units, and return a grouped, plain-language [`FinalReport`].
    pub fn final_check(
        &mut self,
        units: Vec<String>,
        env: GateEnvironment,
        mode: VerificationMode,
        again: bool,
    ) -> Result<FinalReport, ApiError> {
        self.begin_check();
        let is_generated = self.is_generated();
        let mut reports = Vec::with_capacity(units.len());
        for unit in &units {
            let gate = self.gate_with_options(unit.clone(), env, mode, again)?;
            reports.push(self.unit_report(gate, is_generated)?);
        }
        Ok(FinalReport {
            end_state: aggregate_end_state(reports.iter().map(|unit| unit.end_state)),
            units: reports,
            tool_use: self.tool_use(&units),
            not_shared: self.unshared_line(),
        })
    }

    /// Describe one gate and say how it ended, for the final report and for `ata` alone. `gate`
    /// must be as the kernel answered it, because redacted reasons cannot be classified; on the
    /// agent channel the report holds the redacted form. It runs nothing, and it does not notice
    /// that a gate is stale.
    pub(crate) fn unit_report(
        &mut self,
        mut gate: GateResponse,
        is_generated: bool,
    ) -> Result<FinalUnitReport, ApiError> {
        let pending = self.kernel.pending_contract_proposals(&gate.event.unit)?;
        let pass_env = self.tool.driver_pass_env(Some(&gate.source));
        let memory_mb = self
            .tool
            .driver_memory_mb(Some(&gate.source))
            .filter(|&mb| mb != ata_host::DEFAULT_MEMORY_MB);

        let (differences, suggest_ignore_stderr) = collect_differences(
            gate.comparison.as_ref(),
            gate.sealed_comparison.as_ref(),
            &pending,
            self.agent_channel,
        );
        let accepted_differences =
            collect_accepted_differences(gate.comparison.as_ref(), gate.sealed_comparison.as_ref());
        let checked_by_type =
            collect_checked_by_type(gate.comparison.as_ref(), gate.sealed_comparison.as_ref());
        let (end_state, next) = classify_end_state_and_next(
            &gate,
            &gate.event.reasons,
            &differences,
            suggest_ignore_stderr,
            is_generated,
        );

        let mut hidden_not_counted = false;
        if self.agent_channel {
            let redacted = ata_kernel::agent_gate_response(&gate);
            gate.decisions = redacted.decisions;
            gate.event.reasons = redacted.reasons;
            gate.independence = redacted.independence;
            gate.sealed = redacted.sealed;
            hidden_not_counted = redacted.hidden_not_counted;
        }
        let inputs = self.input_coverage(&gate.event.unit)?;
        let fixed_positions = inputs.fixed_positions.clone();
        let store = store_for(self.root.clone(), &self.config);
        let generators = report_generators(
            &store,
            &self.root,
            &gate.event.unit,
            gate.event.revealed_digest.as_deref(),
        );
        Ok(FinalUnitReport {
            coverage: build_coverage(&gate, inputs),
            fixed_positions,
            generators,
            gate,
            end_state,
            next,
            pass_env,
            memory_mb,
            differences,
            accepted_differences,
            checked_by_type,
            suggest_ignore_stderr,
            hidden_not_counted,
        })
    }

    /// What the visible recorded inputs of `unit` cover.
    pub(crate) fn input_coverage(&mut self, unit: &str) -> Result<InputCoverage, ApiError> {
        let recorded = self.kernel.agent_inputs(UnitRequest {
            unit: unit.to_owned(),
        })?;
        if recorded.undrawn {
            return Ok(InputCoverage {
                never_tried: vec!["hidden inputs are not drawn yet".to_owned()],
                ..InputCoverage::default()
            });
        }
        let mut coverage = InputCoverage {
            recorded: Some(recorded.scenarios.len() as u64),
            ..InputCoverage::default()
        };
        let mut tried = Tried::default();
        let mut runs = Vec::new();
        for scenario in &recorded.scenarios {
            if let Some(input) = ProgramInput::from_scenario(scenario) {
                tried.add(&input);
                runs.push(scenario.scenario_id.as_str());
            }
        }
        if runs.is_empty() {
            return Ok(coverage);
        }
        for (was_tried, sentence, short) in [
            (tried.stdin, "no input sent data on stdin", "no stdin"),
            (
                tried.arguments,
                "no input passed positional arguments",
                "no positional arguments",
            ),
            (
                !tried.options.is_empty(),
                "no input passed command-line options",
                "no options",
            ),
            (
                !tried.variables.is_empty(),
                "no input set environment variables",
                "no environment variables",
            ),
        ] {
            if !was_tried {
                coverage.never_tried.push(sentence.to_owned());
                coverage.short.push(short);
            }
        }
        let store = store_for(self.root.clone(), &self.config);
        if let Ok(Some(saved)) = SavedDiff::read(&store) {
            let mut fixed = BTreeSet::new();
            for id in &runs {
                let Some(marks) = saved.marks.get(*id) else {
                    continue;
                };
                for &idx in &marks.fixed_args {
                    fixed.insert(format!("args[{idx}]"));
                }
                if marks.fixed_stdin {
                    fixed.insert("stdin".to_owned());
                }
                for path in &marks.fixed_files {
                    fixed.insert(format!("files[{path:?}]"));
                }
                for name in &marks.fixed_env {
                    fixed.insert(format!("env[{name:?}]"));
                }
            }
            coverage.fixed_positions = fixed.into_iter().collect();
        }
        Ok(coverage)
    }
}

impl crate::AgentRuntime {
    /// Run the final verification check on the agent channel with redaction applied.
    pub fn final_check(
        &mut self,
        units: Vec<String>,
        env: GateEnvironment,
        mode: VerificationMode,
        again: bool,
    ) -> Result<FinalReport, ApiError> {
        self.runtime
            .final_check(units, env, mode, again)
            .map_err(ata_kernel::sanitize_agent_error)
    }
}

#[cfg(test)]
mod tests {
    use ata_kernel::compare::BuiltinComparator;
    use ata_types::{
        api::{ExecutionIsolation, ToolOrigin, ToolProvenance},
        compare::{
            Comparator as _, CompareRequest, ComparisonInForce, Outcome as CompareOutcome,
            PlannedPoint,
        },
        decisions::{Decisions, UndecidedProposal},
        independence::{ArmAgreement, CopyScanSummary, InputOrigins, SealedSummary},
        json::serde_json::{Value as Json, json},
        policy::DefaultsProvenance,
        scenario::{ExecutionReply, Observation, PointObservation},
        state::GateEvent,
        value::Int,
    };

    use super::*;

    #[test]
    fn a_unit_without_a_recording_is_sent_to_the_recording_or_the_decision() {
        let mut gate = sample_gate(false, vec!["no trusted baseline for this unit".into()]);
        let next = |gate: &GateResponse, is_generated| {
            classify_end_state_and_next(gate, &gate.event.reasons, &[], false, is_generated)
        };
        assert_eq!(
            next(&gate, true),
            (EndState::Fix, Some("ata start --inputs FILE".into()))
        );
        assert_eq!(
            next(&gate, false),
            (EndState::Fix, Some("ata start --again --part app".into()))
        );
        gate.decisions.undecided.push(UndecidedProposal {
            proposal: "p-1".into(),
            action: Action::ReRecord,
            reason: "first baseline publication in this unit after recovery".into(),
            changes: None,
            rejected_before: None,
        });
        for is_generated in [true, false] {
            assert_eq!(
                next(&gate, is_generated),
                (EndState::WaitingForDecision, Some("ata decide".into()))
            );
        }
    }

    #[test]
    fn each_reason_has_one_right_next_step() {
        let next = |reasons: &[&str]| {
            let reasons = reasons.iter().map(|&reason| reason.to_owned()).collect();
            let gate = sample_gate(false, reasons);
            let (state, next) =
                classify_end_state_and_next(&gate, &gate.event.reasons, &[], false, true);
            assert_eq!(state, EndState::Fix, "{:?}", gate.event.reasons);
            next.unwrap()
        };
        let again = "ata start --again --part app";
        let policy = "only the person can change it: ata propose app --policy <POLICY_FILE>";
        let nothing_to_check = "the report evaluates no behavioral assertion";
        for (reason, step) in [
            (
                "gate policy requires sealed inputs, but no sealed input is stored, and none can be made here; run `ata reproduce` with the original",
                "ata reproduce app",
            ),
            (
                "separate gate requires a trusted reproduce event matching the current baseline and original revision",
                "ata reproduce app",
            ),
            (
                "gate policy requires --env separate",
                "ata --final app --env separate",
            ),
            (
                "historical baseline is unauthenticated; restore or adopt it instead",
                "ata recover",
            ),
            ("stale original revision", again),
            (
                "stale baseline: the scenario pool has inputs that are not recorded; `ata start` records them",
                "ata start, which records the new inputs",
            ),
            (
                "stale baseline: unit source changed from \"a\" to \"b\"",
                again,
            ),
            ("original recording does not reproduce the baseline", again),
            (
                "gate policy requires sealed inputs, but too few sealed inputs could be made: the original failed on 9",
                "ata add FILE --part app",
            ),
            (
                "copy scan detected match in new.py (from old.py): code",
                "only the person can allow it: ata propose app --policy <POLICY_FILE>",
            ),
            (
                "check \"lint\" pins checker \"lint\" at sha256:a, but the target declares sha256:b",
                policy,
            ),
            (
                "gate policy requires 9 hidden scenarios, but only 3 are eligible",
                policy,
            ),
            (
                "check \"lint\" failed: 2 warnings",
                "what the configured check reports",
            ),
            (nothing_to_check, "leave nothing to check"),
            (
                "mismatches outside the approved contract",
                "fix the target (use ata diff app to inspect), then run ata --final app",
            ),
        ] {
            let next = next(&[reason]);
            assert!(next.contains(step), "{reason}: {next}");
        }
        // A target that is wrong too comes first.
        let both = next(&[nothing_to_check, "mismatches outside the approved contract"]);
        assert!(both.starts_with("fix the target"), "{both}");
    }

    #[test]
    fn no_step_repeats_a_command_while_only_a_decision_helps() {
        let unstable = "original recording does not reproduce the baseline";
        let changed = "stale original revision";
        for (reason, action, decides) in [
            (unstable, Some(Action::SetContract), true),
            (unstable, Some(Action::ReRecord), true),
            (changed, Some(Action::ReRecord), true),
            // Neither decision would make the changed original the recorded one.
            (changed, Some(Action::SetContract), false),
            (changed, None, false),
        ] {
            let mut gate = sample_gate(false, vec![reason.into()]);
            gate.decisions
                .undecided
                .extend(action.map(|action| UndecidedProposal {
                    proposal: "p-1".into(),
                    action,
                    reason: "waits".into(),
                    changes: None,
                    rejected_before: None,
                }));
            let (state, next) =
                classify_end_state_and_next(&gate, &gate.event.reasons, &[], false, true);
            if decides {
                assert_eq!((state, next), (EndState::WaitingForDecision, None));
            } else {
                assert_eq!(state, EndState::Fix, "{reason}");
                assert!(next.unwrap().contains("--again"), "{reason}");
            }
        }
    }

    fn sample_gate(passed: bool, reasons: Vec<String>) -> GateResponse {
        GateResponse {
            event: GateEvent {
                unit: "app".into(),
                at: "2026-01-01T00:00:00Z".into(),
                passed,
                forced: false,
                inputs_digest: "sha256:".to_owned() + &"1".repeat(64),
                baseline_digest: None,
                contract_digest: None,
                policy_digest: None,
                original_revision: None,
                target_revision: None,
                plan_digest: None,
                observations_digest: None,
                report_digest: None,
                revealed_digest: None,
                counts: BTreeMap::new(),
                reasons,
            },
            cached: false,
            rerun_refused: false,
            runs: 1,
            forced_runs: 0,
            rerun_refused_at: Vec::new(),
            source: "old".into(),
            tool: ToolProvenance {
                origin: ToolOrigin::Manifest,
                reference: "ata/ata-manifest.json".into(),
                snapshotted: true,
                snapshot_digest: None,
                snapshot_replaced: false,
                replacement_count: 0,
            },
            comparison: None,
            sealed_comparison: None,
            comparison_in_force: ComparisonInForce::default(),
            errors_checked_by_kind_only: 0,
            outputs_matched: 0,
            outputs_total: 0,
            outputs_not_run: 0,
            independence: Default::default(),
            sealed: SealedSummary::not_run(),
            execution_isolation: ExecutionIsolation::default(),
            copy_scan: CopyScanSummary::not_run(),
            checkers: Vec::new(),
            arms: Vec::new(),
            input_origins: InputOrigins::default(),
            mode: VerificationMode::Default,
            defaults: DefaultsProvenance::default(),
            decisions: Decisions::default(),
            hidden_differences: None,
        }
    }

    #[test]
    fn preview_value_decodes_utf8_bytes_and_summarizes_binary() {
        let utf8 = Value {
            data: Data::Bytes(b"hello world\n".to_vec()),
            native: None,
        }
        .to_canonical();
        let preview = preview_value(&utf8);
        assert_eq!(preview.text, "hello world\n");
        assert_eq!(preview.raw, utf8);

        let long_text = "a".repeat(250);
        let long_bytes = Value {
            data: Data::Bytes(long_text.as_bytes().to_vec()),
            native: None,
        }
        .to_canonical();
        let long_preview = preview_value(&long_bytes);
        assert!(long_preview.text.ends_with("… (250 bytes)"));
        assert_eq!(long_preview.raw, long_bytes);

        let nul_bytes = Value {
            data: Data::Bytes(vec![b'a', 0, b'b']),
            native: None,
        }
        .to_canonical();
        assert_eq!(preview_value(&nul_bytes).text, "3 bytes (binary)");

        let invalid_utf8 = Value {
            data: Data::Bytes(vec![0xff, 0xfe, 0x01, 0x02]),
            native: None,
        }
        .to_canonical();
        assert_eq!(preview_value(&invalid_utf8).text, "4 bytes (binary)");

        let string_raw = Value {
            data: Data::String("plain".into()),
            native: None,
        }
        .to_canonical();
        assert_eq!(preview_value(&string_raw).text, "plain");
    }

    #[test]
    fn plain_location_formats_known_paths() {
        assert_eq!(plain_location("end:$.stdout"), "stdout");
        assert_eq!(plain_location("end:$.stderr"), "stderr");
        assert_eq!(plain_location("end:$.exit_code"), "exit code");
        assert_eq!(
            plain_location(r#"end:$.changed_files{"out.txt"}"#),
            "file out.txt"
        );
        assert_eq!(
            plain_location(r#"end:$.files{"logs/app.log"}"#),
            "file logs/app.log"
        );
        assert_eq!(plain_location("after-call:$.result.ok"), "return value");
        assert_eq!(
            plain_location("after-call:$.result.error.kind"),
            "error kind"
        );
        assert_eq!(
            plain_location("after-call:$.result.error.native"),
            "native error type"
        );
        assert_eq!(
            plain_location("after-call:$.result.error.message"),
            "error message"
        );
        assert_eq!(plain_location("after-call:$.result"), "result");
    }

    #[test]
    fn crash_stderr_detection_and_grouping() {
        let obs = |code: i64| Observation {
            result: None,
            values: BTreeMap::from([(
                "exit_code".into(),
                Value {
                    data: Data::Int(Int::from_i64(code)),
                    native: None,
                },
            )]),
        };
        let stderr_diff = Diff {
            path: "end:$.stderr".into(),
            kind: DiffKind::Value,
            expected: Some(
                Value {
                    data: Data::Bytes(b"Traceback: boom".to_vec()),
                    native: None,
                }
                .to_canonical(),
            ),
            actual: Some(
                Value {
                    data: Data::Bytes(b"Error: boom".to_vec()),
                    native: None,
                }
                .to_canonical(),
            ),
        };
        let visible = CompareReport {
            arm_kind: "visible".into(),
            points: vec![PointReport {
                scenario_id: "sha256:1".into(),
                point: "end".into(),
                outcomes: vec![CompareOutcome {
                    category: Category::Preserve,
                    rule_id: None,
                    path: None,
                    status: Status::Mismatch,
                    expectation: None,
                    differences: vec![stderr_diff.clone()],
                    accepted_by: None,
                }],
                baseline_kind: None,
                baseline: Some(obs(1)),
                target: Some(obs(2)),
            }],
            unexpected: Vec::new(),
            failures: Vec::new(),
            unapplied: Vec::new(),
            warnings: Vec::new(),
        };
        let sealed = CompareReport {
            arm_kind: "sealed".into(),
            points: vec![PointReport {
                scenario_id: "sha256:2".into(),
                point: "end".into(),
                outcomes: vec![CompareOutcome {
                    category: Category::Preserve,
                    rule_id: None,
                    path: None,
                    status: Status::Mismatch,
                    expectation: None,
                    differences: vec![stderr_diff],
                    accepted_by: None,
                }],
                baseline_kind: None,
                baseline: Some(obs(1)),
                target: Some(obs(1)),
            }],
            unexpected: Vec::new(),
            failures: Vec::new(),
            unapplied: Vec::new(),
            warnings: Vec::new(),
        };

        let (groups, suggest) = collect_differences(Some(&visible), Some(&sealed), &[], false);
        assert!(suggest);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].cause, DifferenceCause::CrashStderr);
        assert_eq!(groups[0].count, 2);
        assert_eq!(groups[0].visible_count, 1);
        assert_eq!(groups[0].sealed_count, 1);
        assert_eq!(
            groups[0]
                .example
                .as_ref()
                .unwrap()
                .expected
                .as_ref()
                .unwrap()
                .text,
            "Traceback: boom"
        );

        let gate = sample_gate(
            false,
            vec!["mismatches outside the approved contract".into()],
        );
        let (state, next) =
            classify_end_state_and_next(&gate, &gate.event.reasons, &groups, suggest, true);
        assert_eq!(state, EndState::Fix);
        let next = next.unwrap();
        assert!(next.contains("ata propose app --ignore-stderr"), "{next}");
        assert!(next.contains("ata --final app"), "{next}");
    }

    #[test]
    fn accepted_differences_grouped_across_visible_and_sealed() {
        let make_report = |arm: &str| CompareReport {
            arm_kind: arm.into(),
            points: vec![PointReport {
                scenario_id: "sha256:1".into(),
                point: "end".into(),
                outcomes: vec![CompareOutcome {
                    category: Category::Excluded,
                    rule_id: Some("ignore-stderr".into()),
                    path: Some("end:$.stderr".into()),
                    status: Status::Excluded,
                    expectation: None,
                    differences: vec![Diff {
                        path: "end:$.stderr".into(),
                        kind: DiffKind::Value,
                        expected: Some("\"a\"".into()),
                        actual: Some("\"b\"".into()),
                    }],
                    accepted_by: Some(AcceptedBy::User),
                }],
                baseline_kind: None,
                baseline: None,
                target: None,
            }],
            unexpected: Vec::new(),
            failures: Vec::new(),
            unapplied: Vec::new(),
            warnings: Vec::new(),
        };

        let accepted = collect_accepted_differences(
            Some(&make_report("visible")),
            Some(&make_report("sealed")),
        );
        assert_eq!(accepted.len(), 1);
        assert_eq!(accepted[0].location, "stderr");
        assert_eq!(accepted[0].category, "ignored");
        assert_eq!(accepted[0].rule_id.as_deref(), Some("ignore-stderr"));
        assert_eq!(accepted[0].accepted_by, AcceptedBy::User);
        assert_eq!(accepted[0].count, 2);
        assert_eq!(accepted[0].visible_count, 1);
        assert_eq!(accepted[0].sealed_count, 1);
    }

    /// The report of one arm on a scenario whose `db.json` has an id and a time, with `match-type`
    /// rules on both.
    fn type_checked(arm: &str, id: Json, at: Json) -> CompareReport {
        let contract = json!({
            "schema": "urn:ata-protocol:schema:contract:1",
            "unit": "app",
            "revision": 1,
            "compare": {"key_order": true, "messages": true},
            "rules": {
                "at": {"category": "match-type", "selector": {"path": "end:$.files{\"db.json\"}{\"at\"}"}},
                "id": {"category": "match-type", "selector": {"path": "end:$.files{\"db.json\"}{\"id\"}"}},
            }
        });
        let observation = |id: Json, at: Json| {
            let db = json!({"$map": [["id", id], ["at", at]]});
            let files = Value::from_json(&json!({"$map": [["db.json", db]]})).unwrap();
            Observation {
                result: None,
                values: BTreeMap::from([("files".to_owned(), files)]),
            }
        };
        let mut report = BuiltinComparator.compare(CompareRequest {
            plan: vec![PlannedPoint {
                scenario_id: "sha256:1".into(),
                point: "end".into(),
                components: vec!["files".into()],
                baseline: Some(observation(json!("a"), json!(1))),
            }],
            contract: Contract::from_json(&contract).unwrap(),
            reply: Some(ExecutionReply {
                observations: vec![PointObservation::new(
                    "sha256:1".into(),
                    "end".into(),
                    observation(id, at),
                )],
                failures: Vec::new(),
            }),
        });
        report.arm_kind = arm.into();
        report
    }

    const AT: &str = "end:$.files{\"db.json\"}{\"at\"}";
    const ID: &str = "end:$.files{\"db.json\"}{\"id\"}";

    fn counted(fields: &[TypeOnlyField]) -> Vec<(&str, u64, u64)> {
        let counts = |field: &TypeOnlyField| (field.visible_count, field.sealed_count);
        fields
            .iter()
            .map(|field| (field.path.as_str(), counts(field).0, counts(field).1))
            .collect()
    }

    #[test]
    fn fields_checked_by_type_are_listed_when_equal_and_when_accepted() {
        let visible = type_checked("visible", json!("a"), json!(1));
        let equal = collect_checked_by_type(Some(&visible), None);
        assert_eq!(counted(&equal), [(AT, 1, 0), (ID, 1, 0)]);
        assert!(collect_accepted_differences(Some(&visible), None).is_empty());

        let sealed = type_checked("sealed", json!("b"), json!(2));
        let both = collect_checked_by_type(Some(&visible), Some(&sealed));
        assert_eq!(counted(&both), [(AT, 1, 1), (ID, 1, 1)]);
        assert_eq!(both[0].rule_id, "at");
        assert_eq!(both[0].count, 2);
        let accepted = collect_accepted_differences(Some(&visible), Some(&sealed));
        let locations: Vec<&str> = accepted
            .iter()
            .map(|group| group.location.as_str())
            .collect();
        assert_eq!(locations, [AT, ID]);
    }

    #[test]
    fn another_type_is_a_difference_at_its_path_and_not_listed_as_checked() {
        let visible = type_checked("visible", json!(7), json!("noon"));
        assert!(collect_checked_by_type(Some(&visible), None).is_empty());
        let (groups, _) = collect_differences(Some(&visible), None, &[], false);
        let locations: Vec<&str> = groups
            .iter()
            .map(|group| match &group.cause {
                DifferenceCause::Mismatch { location, .. } => location.as_str(),
                other => panic!("unexpected cause {other:?}"),
            })
            .collect();
        assert_eq!(locations, [AT, ID]);
    }

    #[test]
    fn end_state_waiting_for_decision_vs_fix_vs_done() {
        // Done -> next is None.
        let done_gate = sample_gate(true, Vec::new());
        let (state, next) = classify_end_state_and_next(&done_gate, &[], &[], false, true);
        assert_eq!(state, EndState::Done);
        assert!(next.is_none());

        // Undecided exclusion covering the only mismatch -> WaitingForDecision, next is None.
        let mut waiting_gate = sample_gate(
            false,
            vec!["mismatches outside the approved contract".into()],
        );
        waiting_gate.decisions.undecided.push(UndecidedProposal {
            proposal: "p-1".into(),
            action: Action::SetContract,
            reason: "exclude stderr".into(),
            changes: Some(vec!["exclude end:$.stderr".into()]),
            rejected_before: None,
        });
        let waiting_groups = vec![DifferenceGroup {
            cause: DifferenceCause::WaitingDecision {
                proposal: "p-1".into(),
                location: "stderr".into(),
            },
            count: 1,
            visible_count: 1,
            sealed_count: 0,
            example: None,
        }];
        let (state, next) = classify_end_state_and_next(
            &waiting_gate,
            &waiting_gate.event.reasons,
            &waiting_groups,
            false,
            true,
        );
        assert_eq!(state, EndState::WaitingForDecision);
        assert!(next.is_none());

        // Real bug alongside undecided exclusion -> Fix with Some(next).
        let mixed_groups = vec![
            waiting_groups[0].clone(),
            DifferenceGroup {
                cause: DifferenceCause::Mismatch {
                    location: "stdout".into(),
                    kind: "different value".into(),
                },
                count: 1,
                visible_count: 1,
                sealed_count: 0,
                example: None,
            },
        ];
        let (state, next) = classify_end_state_and_next(
            &waiting_gate,
            &waiting_gate.event.reasons,
            &mixed_groups,
            false,
            true,
        );
        assert_eq!(state, EndState::Fix);
        assert!(next.is_some());

        // Hidden arm failure alongside undecided exclusion -> Fix.
        let mut hidden_fail_gate = waiting_gate.clone();
        hidden_fail_gate.arms.push(ArmAgreement {
            kind: "hidden".into(),
            matched: 0,
            total: 1,
            counts: BTreeMap::from([("mismatch".into(), 1)]),
            status: "fail".into(),
        });
        let (state, next) = classify_end_state_and_next(
            &hidden_fail_gate,
            &hidden_fail_gate.event.reasons,
            &waiting_groups,
            false,
            true,
        );
        assert_eq!(state, EndState::Fix);
        assert!(next.is_some());
    }
}
