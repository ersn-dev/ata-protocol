//! Values that change on every run of the original: finds them when a recording is refused for
//! them, proposes to check only their type, and records again.

use std::collections::{BTreeMap, BTreeSet};

use ata_kernel::compare::BuiltinComparator;
use ata_types::{
    api::ApiError,
    compare::{
        Comparator as _, CompareReport, CompareRequest, Diff, DiffKind, PlannedPoint, Status,
    },
    contract::{Contract, Path as SelectorPath, Segment},
    json::parse_strict,
    scenario::{ExecutionReply, Observation, Outcome, PointObservation, Scenario},
    sides::OriginalSide as _,
    value::{Data, Value},
};

use crate::{
    Runtime,
    proposals::{OptionProposal, describe_items, merge_proposals},
    tool_session,
};

/// How often to look for changing values in one unit. One that is equal in two runs by chance is
/// missed at first.
const ROUNDS: usize = 3;

/// How the kernel begins its refusal, after the unit, when two runs differ.
const UNSTABLE: &str = "two runs on the original gave different results";

/// What two runs of the original do not agree on, by rendered path.
#[derive(Default)]
struct Changing {
    /// Values that differ but keep a type that says something about them.
    values: BTreeMap<String, SelectorPath>,
    /// Every other difference. ATA proposes no rule for it.
    others: BTreeSet<String>,
}

impl Runtime {
    /// Record with `record`. When it is refused for one of `units` because values change on every
    /// run, propose to check only their type and record again. `given` are the inputs that
    /// `record` adds; `None` stands for those of the pools that no baseline holds yet.
    /// `proposals` are those that the same command made before; they come back with the new
    /// ones, and an error names them, since they stay.
    pub(crate) fn record_changing<T>(
        &mut self,
        units: &[String],
        given: Option<&[Scenario]>,
        mut proposals: Vec<OptionProposal>,
        mut record: impl FnMut(&mut Self) -> Result<T, ApiError>,
    ) -> Result<(T, Vec<OptionProposal>), ApiError> {
        let mut rounds: BTreeMap<&str, usize> = BTreeMap::new();
        loop {
            let refused = match record(self) {
                Ok(recorded) => return Ok((recorded, proposals)),
                Err(err) => err,
            };
            let Some(unit) = refused_unit(&refused, units) else {
                return Err(with_opened(refused, &proposals));
            };
            let round = rounds.entry(unit).or_default();
            let found = loop {
                if *round == ROUNDS {
                    return Err(with_opened(refused, &proposals));
                }
                *round += 1;
                let found = self.changing_values(unit, given);
                match found.map_err(|err| with_opened(err, &proposals))? {
                    None => return Err(with_opened(refused, &proposals)),
                    Some(found) if found.values.is_empty() && found.others.is_empty() => {}
                    Some(found) => break found,
                }
            };
            let opened = if found.others.is_empty() {
                self.propose_match_types(unit, found.values.into_values().collect())
                    .map_err(|err| with_opened(err, &proposals))?
            } else {
                let others: Vec<String> = found.others.into_iter().collect();
                Err(format!(
                    "ATA proposes no rule for what changes at {}, because more than a value changes there or its type alone would check nothing",
                    describe_items(&others)
                ))
            };
            match opened {
                Ok(proposal) => proposals = merge_proposals(proposals, vec![proposal]),
                Err(reason) => {
                    return Err(with_opened(extended(refused, &reason), &proposals));
                }
            }
        }
    }

    /// What changes between two runs of the original on the inputs that a recording of `unit`
    /// would add. `None` when that cannot be told. No input that a baseline holds runs here: it
    /// can be hidden, and the caller can be an agent.
    fn changing_values(
        &mut self,
        unit: &str,
        given: Option<&[Scenario]>,
    ) -> Result<Option<Changing>, ApiError> {
        // Without its baseline nobody can tell which inputs of the unit are recorded.
        let Ok(scenarios) = self
            .kernel
            .inputs_to_record(unit, given.map(<[Scenario]>::to_vec))
        else {
            return Ok(None);
        };
        if scenarios.is_empty() {
            return Ok(None);
        }
        let Some(source) = self.kernel.unit_source(unit)? else {
            return Ok(None);
        };
        let session = tool_session(
            &self.root,
            &self.workspace,
            &self.session.target,
            self.session.source.as_deref(),
        );
        let mut original = self.tool.original(session);
        // What a failed run says is not passed on: the kernel's refusal says enough.
        let mut run = || {
            original
                .run_scenarios(unit.to_owned(), source.clone(), scenarios.clone())
                .ok()
                .filter(|(_, reply)| reply.failures.is_empty())
        };
        let (Some((revision, first)), Some((again, second))) = (run(), run()) else {
            return Ok(None);
        };
        if revision != again {
            return Ok(None);
        }
        let contract = self.kernel.contract_for_recording(unit, Vec::new())?;
        let report = compare_runs(&scenarios, &first.observations, second, contract);
        Ok(report.filter(CompareReport::complete).map(changing_in))
    }
}

/// Compare two runs of the original as a baseline is reproduced. `None` when `first` lacks a
/// record that the scenarios declare.
pub(crate) fn compare_runs(
    scenarios: &[Scenario],
    first: &[PointObservation],
    second: ExecutionReply,
    contract: Contract,
) -> Option<CompareReport> {
    let records: BTreeMap<(&str, &str), &PointObservation> = first
        .iter()
        .map(|record| ((record.scenario_id.as_str(), record.point.as_str()), record))
        .collect();
    let mut plan = Vec::new();
    for scenario in scenarios {
        for declared in scenario.points() {
            let key = (scenario.scenario_id.as_str(), declared.name.as_str());
            let baseline = records.get(&key)?.observation.clone();
            plan.push(PlannedPoint {
                scenario_id: scenario.scenario_id.clone(),
                point: declared.name,
                components: declared.components,
                baseline: Some(baseline),
            });
        }
    }
    Some(BuiltinComparator.reproduce(CompareRequest {
        plan,
        contract,
        reply: Some(second),
    }))
}

fn changing_in(report: CompareReport) -> Changing {
    let mut changing = Changing::default();
    for point in report.points {
        let is_answer = point.baseline.as_ref().is_some_and(is_http_answer);
        let outcomes = point.outcomes.into_iter();
        for outcome in outcomes.filter(|outcome| outcome.status == Status::Mismatch) {
            for diff in outcome.differences {
                match changed_value(&diff, is_answer) {
                    Some(path) => {
                        changing.values.insert(diff.path, path);
                    }
                    None => {
                        changing.others.insert(diff.path);
                    }
                }
            }
        }
    }
    changing
}

/// Whether the result has the shape in which drivers report a whole HTTP answer. Its status and
/// its body are whole outputs, although they stand in a map: a rule for their type alone would
/// accept any error page.
fn is_http_answer(observation: &Observation) -> bool {
    let Some(Outcome::Ok(value)) = &observation.result else {
        return false;
    };
    let Data::Map(entries) = &value.data else {
        return false;
    };
    let has = |name: &str| {
        let mut keys = entries.iter().map(|(key, _)| &key.data);
        keys.any(|key| matches!(key, Data::String(key) if key == name))
    };
    entries.len() == 3 && ["status", "headers", "body"].into_iter().all(has)
}

/// The path of `diff` when a rule may be proposed for it: another value of the same type inside
/// a list or map. The type of a whole output says next to nothing, and neither does that of
/// bytes or of an extension value, whose content the check does not look at, so such a rule
/// would only hide the difference. A map is reported for the order of its keys, and a value
/// without text for its native type or an ambiguous key.
fn changed_value(diff: &Diff, is_http_answer: bool) -> Option<SelectorPath> {
    if diff.kind != DiffKind::Value {
        return None;
    }
    let path = SelectorPath::parse(&diff.path).ok()?;
    let is_inside = |segment: &Segment| matches!(segment, Segment::Index(_) | Segment::Key(_));
    let is_whole = match path.segments.as_slice() {
        [_, Segment::Ok, Segment::Key(key)] if is_http_answer => {
            matches!(key.as_str(), "\"status\"" | "\"body\"")
        }
        segments => !segments.iter().any(is_inside),
    };
    if is_whole {
        return None;
    }
    let value = Value::from_json(&parse_strict(diff.expected.as_ref()?).ok()?).ok()?;
    let says_little = matches!(
        value.data,
        Data::Map(_) | Data::Bytes(_) | Data::Extension { .. }
    );
    (!says_little).then_some(path)
}

/// Which of `units` the kernel refused to record because two runs differ.
fn refused_unit<'a>(refused: &ApiError, units: &'a [String]) -> Option<&'a str> {
    let is_refused = |unit: &&String| {
        refused
            .message
            .starts_with(&format!("unit {unit:?}: {UNSTABLE}"))
    };
    units.iter().find(is_refused).map(String::as_str)
}

fn extended(mut error: ApiError, reason: &str) -> ApiError {
    error.message.push_str(". ");
    error.message.push_str(reason);
    error
}

/// The error with the proposals that this command opened and that stay.
fn with_opened(error: ApiError, proposals: &[OptionProposal]) -> ApiError {
    proposals
        .iter()
        .filter(|proposal| proposal.opened)
        .fold(error, |error, proposal| extended(error, &proposal.stays()))
}
