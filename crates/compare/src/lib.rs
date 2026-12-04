//! Built-in comparison of trace observations (ADR-020).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use ata_types::compare::{
    CaseReport, Comparator, CompareReport, CompareRequest, Diff, DiffKind, Status,
};
use ata_types::trace::{CompareSettings, Header, Observation, Observed, Outcome};
use ata_types::value::{Data, Value};

/// The language-neutral comparator defined by ADR-020.
#[derive(Debug, Default)]
pub struct BuiltinComparator;

impl Comparator for BuiltinComparator {
    fn compare(&self, request: CompareRequest) -> CompareReport {
        let CompareRequest {
            trace,
            observed,
            accepted,
        } = request;
        let ids: Vec<_> = trace
            .cases
            .iter()
            .map(ata_types::trace::Case::case_id)
            .collect();
        let index: HashMap<_, _> = ids.iter().map(String::as_str).zip(0..).collect();
        let mut actual = Vec::with_capacity(ids.len());
        actual.resize_with(ids.len(), || None);
        let mut unexpected = Vec::new();
        for Observed {
            case_id: id,
            observation,
        } in observed
        {
            if let Some(&i) = index.get(id.as_str())
                && actual[i].is_none()
            {
                actual[i] = Some(observation);
            } else {
                unexpected.push(id);
            }
        }
        drop(index);

        let mut approvals: HashMap<_, HashSet<_>> = HashMap::new();
        for acceptance in &accepted {
            approvals
                .entry(acceptance.case_id.as_str())
                .or_default()
                .insert(acceptance.observation_digest.as_str());
        }
        let mut stale_accepts = Vec::new();
        let cases = ids
            .into_iter()
            .zip(&trace.cases)
            .zip(&actual)
            .map(|((case_id, case), actual)| {
                let approvals = approvals.get(case_id.as_str());
                let (status, diffs) = if let Some(actual) = actual {
                    let diffs = differences(&trace.header, &case.observation, actual);
                    let status = if diffs.is_empty() {
                        if approvals.is_some() {
                            stale_accepts.push(case_id.clone());
                        }
                        Status::Match
                    } else if approvals
                        .is_some_and(|digests| digests.contains(actual.digest().as_str()))
                    {
                        Status::Accepted
                    } else {
                        Status::Mismatch
                    };
                    (status, diffs)
                } else {
                    (
                        Status::Mismatch,
                        vec![Diff {
                            path: "$".to_owned(),
                            kind: DiffKind::Missing,
                            expected: None,
                            actual: None,
                        }],
                    )
                };
                CaseReport {
                    case_id,
                    status,
                    diffs,
                }
            })
            .collect();

        CompareReport {
            cases,
            unexpected,
            stale_accepts,
        }
    }
}

fn differences(header: &Header, expected: &Observation, actual: &Observation) -> Vec<Diff> {
    let mut comparison = Comparison {
        settings: header.compare,
        diffs: Vec::new(),
        path: String::new(),
        work: Vec::new(),
    };

    match (&expected.result, &actual.result) {
        (Outcome::Ok(expected), Outcome::Ok(actual)) => {
            comparison.at("$.result.ok");
            comparison.value(Some(expected), Some(actual));
            comparison.walk();
        }
        (Outcome::Error(expected), Outcome::Error(actual)) => {
            if expected.kind != actual.kind {
                comparison.at("$.result.error.kind");
                comparison.strings(
                    DiffKind::ErrorKind,
                    Some(&expected.kind),
                    Some(&actual.kind),
                );
            }
            if header.compare.messages && expected.message != actual.message {
                comparison.at("$.result.error.message");
                comparison.strings(
                    DiffKind::Message,
                    expected.message.as_deref(),
                    actual.message.as_deref(),
                );
            }
        }
        (expected, actual) => {
            let kind = |result: &Outcome| match result {
                Outcome::Ok(_) => "ok",
                Outcome::Error(_) => "error",
            };
            comparison.at("$.result");
            comparison.strings(
                DiffKind::ErrorKind,
                Some(kind(expected)),
                Some(kind(actual)),
            );
        }
    }

    for name in &header.observes {
        if name == "args_after" {
            comparison.at("$.after.args");
            match (&expected.after_args, &actual.after_args) {
                (Some(expected), Some(actual)) => {
                    comparison.list(expected, actual);
                    comparison.walk();
                }
                (expected, actual) if expected.is_some() || actual.is_some() => {
                    comparison.diff(
                        if expected.is_some() {
                            DiffKind::Missing
                        } else {
                            DiffKind::Extra
                        },
                        expected.as_deref().map(canonical_args),
                        actual.as_deref().map(canonical_args),
                    );
                }
                _ => {}
            }
        } else {
            comparison.at("$.channels.");
            comparison.path.push_str(name);
            comparison.value(expected.channels.get(name), actual.channels.get(name));
            comparison.walk();
        }
    }
    comparison.diffs
}

fn canonical_args(args: &[Value]) -> String {
    let mut text = String::from("[");
    for (index, value) in args.iter().enumerate() {
        if index != 0 {
            text.push(',');
        }
        text.push_str(&value.to_canonical_without_native());
    }
    text.push(']');
    text
}

enum Segment {
    Index(usize),
    Key(String),
}

enum Step<'a> {
    Descend(Segment, Option<&'a Value>, Option<&'a Value>),
    Ascend(usize),
}

struct Comparison<'a> {
    settings: CompareSettings,
    diffs: Vec<Diff>,
    path: String,
    work: Vec<Step<'a>>,
}

impl<'a> Comparison<'a> {
    fn at(&mut self, path: &str) {
        self.path.clear();
        self.path.push_str(path);
    }

    fn diff(&mut self, kind: DiffKind, expected: Option<String>, actual: Option<String>) {
        self.diffs.push(Diff {
            path: self.path.clone(),
            kind,
            expected,
            actual,
        });
    }

    fn strings(&mut self, kind: DiffKind, expected: Option<&str>, actual: Option<&str>) {
        let canonical = |text: &str| {
            Value {
                data: Data::String(text.to_owned()),
                native: None,
            }
            .to_canonical()
        };
        self.diff(kind, expected.map(canonical), actual.map(canonical));
    }

    fn values(&mut self, kind: DiffKind, expected: Option<&Value>, actual: Option<&Value>) {
        self.diff(
            kind,
            expected.map(Value::to_canonical_without_native),
            actual.map(Value::to_canonical_without_native),
        );
    }

    fn walk(&mut self) {
        while let Some(step) = self.work.pop() {
            match step {
                Step::Ascend(len) => self.path.truncate(len),
                Step::Descend(segment, expected, actual) => {
                    self.work.push(Step::Ascend(self.path.len()));
                    match segment {
                        Segment::Index(index) => {
                            write!(self.path, "[{index}]")
                                .expect("writing to a string cannot fail");
                        }
                        Segment::Key(key) => {
                            self.path.push('{');
                            self.path.push_str(&key);
                            self.path.push('}');
                        }
                    }
                    self.value(expected, actual);
                }
            }
        }
    }

    fn value(&mut self, expected: Option<&'a Value>, actual: Option<&'a Value>) {
        let (expected, actual) = match (expected, actual) {
            (Some(expected), Some(actual)) => (expected, actual),
            (Some(expected), None) => return self.values(DiffKind::Missing, Some(expected), None),
            (None, Some(actual)) => return self.values(DiffKind::Extra, None, Some(actual)),
            (None, None) => return,
        };

        let kind = match (&expected.data, &actual.data) {
            (Data::List(left), Data::List(right)) => return self.list(left, right),
            (Data::Map(left), Data::Map(right)) => {
                if !self.map(left, right) {
                    return;
                }
                DiffKind::Value
            }
            (Data::Null, Data::Null) => return,
            (Data::Bool(left), Data::Bool(right)) if left == right => return,
            (Data::Int(left), Data::Int(right)) if left == right => return,
            (Data::Float(left), Data::Float(right))
                if left.to_bits() == right.to_bits() || (left.is_nan() && right.is_nan()) =>
            {
                return;
            }
            (Data::String(left), Data::String(right)) if left == right => return,
            (Data::Bytes(left), Data::Bytes(right)) if left == right => return,
            (Data::Extension { tag: left, .. }, Data::Extension { tag: right, .. })
                if left != right =>
            {
                DiffKind::Type
            }
            (Data::Extension { payload: left, .. }, Data::Extension { payload: right, .. })
                if left == right =>
            {
                return;
            }
            (left, right) if std::mem::discriminant(left) == std::mem::discriminant(right) => {
                DiffKind::Value
            }
            _ => DiffKind::Type,
        };
        self.values(kind, Some(expected), Some(actual));
    }

    fn list(&mut self, expected: &'a [Value], actual: &'a [Value]) {
        if expected.len() != actual.len() {
            self.diff(
                DiffKind::Length,
                Some(expected.len().to_string()),
                Some(actual.len().to_string()),
            );
        }
        self.work
            .extend(expected.iter().zip(actual).enumerate().rev().map(
                |(index, (expected, actual))| {
                    Step::Descend(Segment::Index(index), Some(expected), Some(actual))
                },
            ));
    }

    /// Queue paired values and one-sided entries; return whether the shared keys moved.
    fn map(&mut self, expected: &'a [(Value, Value)], actual: &'a [(Value, Value)]) -> bool {
        let keys: Vec<_> = actual
            .iter()
            .map(|(key, _)| key.to_canonical_without_native())
            .collect();
        let mut positions = HashMap::with_capacity(keys.len());
        let mut next = vec![None; keys.len()];
        for (i, key) in keys.iter().enumerate().rev() {
            // Distinct annotated keys can collapse to the same identity. Pair their
            // occurrences in entry order instead of silently discarding an entry.
            next[i] = positions.insert(key.as_str(), Some(i)).flatten();
        }
        let before = self.work.len();
        let mut reordered = false;
        let mut previous = None;
        for (key, expected) in expected {
            let key = key.to_canonical_without_native();
            let matched = positions.get_mut(key.as_str()).and_then(|slot| {
                let i = slot.take()?;
                *slot = next[i];
                next[i] = Some(i);
                if self.settings.key_order {
                    reordered |= previous.is_some_and(|previous| previous > i);
                    previous = Some(i);
                }
                Some(&actual[i].1)
            });
            self.work
                .push(Step::Descend(Segment::Key(key), Some(expected), matched));
        }
        drop(positions);
        for (i, (key, (_, actual))) in keys.into_iter().zip(actual).enumerate() {
            if next[i] != Some(i) {
                self.work
                    .push(Step::Descend(Segment::Key(key), None, Some(actual)));
            }
        }
        self.work[before..].reverse();
        reordered
    }
}
