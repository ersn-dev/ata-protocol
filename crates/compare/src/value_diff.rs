//! Walks two values or observations and records their differences.

use std::collections::HashMap;
use std::fmt::Write as _;

use ata_types::compare::{Diff, DiffKind};
use ata_types::contract::{CompareSettings, Segment, Selected, push_segment};
use ata_types::scenario::{Observation, Outcome as Result_};
use ata_types::value::{Data, Value};

/// Compare the subtree at `path` of an expectation (or baseline) with the same subtree
/// of the target. An absent target subtree is a `missing` difference.
pub(super) fn subtree_diffs(
    settings: CompareSettings,
    expected: Option<&Selected>,
    actual: Option<&Selected>,
    path: &str,
) -> Vec<Diff> {
    let mut comparison = Comparison::new(settings, &[]);
    comparison.at(path);
    match (expected, actual) {
        (Some(expected), Some(actual)) => comparison.nodes(expected, actual),
        (Some(expected), None) => {
            let text = node_text(expected);
            comparison.diff(DiffKind::Missing, text, None);
        }
        (None, Some(actual)) => {
            let text = node_text(actual);
            comparison.diff(DiffKind::Extra, None, text);
        }
        (None, None) => {}
    }
    comparison.diffs
}

fn node_text(node: &Selected) -> Option<String> {
    match node {
        Selected::Root(observation) => Some(
            ata_types::json::canonical_json(&observation.to_json()).expect("canonical observation"),
        ),
        Selected::Outcome(outcome) => {
            Some(ata_types::json::canonical_json(&outcome.to_json()).expect("canonical outcome"))
        }
        Selected::Value(value) => Some(value.to_canonical_without_native()),
        Selected::Kind(kind) => Some(string(kind)),
        Selected::Native(native) => native.as_deref().map(string),
        Selected::Message(message) => message.as_deref().map(string),
    }
}

fn string(text: &str) -> String {
    Value {
        data: Data::String(text.to_owned()),
        native: None,
    }
    .to_canonical()
}

enum Work<'a> {
    Descend(Option<String>, Option<&'a Value>, Option<&'a Value>),
    Ascend(usize),
    LeaveAmbiguousMap,
}

pub(super) struct Comparison<'a, 'c> {
    settings: CompareSettings,
    covered: &'c [String],
    pub(super) exact: bool,
    pub(super) diffs: Vec<Diff>,
    path: String,
    work: Vec<Work<'a>>,
    ambiguous_map: Option<usize>,
}

impl<'a, 'c> Comparison<'a, 'c> {
    pub(super) fn new(settings: CompareSettings, covered: &'c [String]) -> Self {
        Self {
            settings,
            covered,
            exact: false,
            diffs: Vec::new(),
            path: String::new(),
            work: Vec::new(),
            ambiguous_map: None,
        }
    }

    fn at(&mut self, path: &str) {
        self.path.clear();
        self.path.push_str(path);
    }

    fn skip(&self) -> bool {
        self.ambiguous_map.is_none() && self.covered.contains(&self.path)
    }

    fn diff(&mut self, kind: DiffKind, expected: Option<String>, actual: Option<String>) {
        if let Some(len) = self.ambiguous_map {
            let parent = &self.path[..len];
            if !self.diffs.last().is_some_and(|diff| diff.path == parent) {
                self.diffs.push(Diff {
                    path: parent.to_owned(),
                    kind: DiffKind::Value,
                    expected: None,
                    actual: None,
                });
            }
            return;
        }
        self.diffs.push(Diff {
            path: self.path.clone(),
            kind,
            expected,
            actual,
        });
    }

    /// The default preserve remainder: result first, then declared components in order.
    pub(super) fn observation(
        &mut self,
        prefix: &str,
        components: &[String],
        expected: &'a Observation,
        actual: &'a Observation,
    ) {
        let order = components
            .iter()
            .filter(|c| *c == "result")
            .chain(components.iter().filter(|c| *c != "result"));
        for component in order {
            self.at(prefix);
            push_segment(&mut self.path, &Segment::Component(component.clone()));
            if self.skip() {
                continue;
            }
            if component == "result" {
                match (&expected.result, &actual.result) {
                    (Some(e), Some(a)) => self.outcome(e, a),
                    _ => {
                        unreachable!("planned and usable observations have the declared components")
                    }
                }
            } else {
                match (expected.values.get(component), actual.values.get(component)) {
                    (Some(e), Some(a)) => {
                        self.value(Some(e), Some(a));
                        self.walk();
                    }
                    _ => {
                        unreachable!("planned and usable observations have the declared components")
                    }
                }
            }
        }
    }

    fn nodes(&mut self, expected: &'a Selected, actual: &'a Selected) {
        match (expected, actual) {
            (Selected::Outcome(e), Selected::Outcome(a)) => self.outcome(e, a),
            (Selected::Value(e), Selected::Value(a)) => {
                self.value(Some(e), Some(a));
                self.walk();
            }
            (Selected::Kind(e), Selected::Kind(a)) if e != a => {
                self.diff(DiffKind::ErrorKind, Some(string(e)), Some(string(a)));
            }
            (Selected::Native(e), Selected::Native(a)) if e != a => {
                self.diff(
                    DiffKind::ErrorKind,
                    e.as_deref().map(string),
                    a.as_deref().map(string),
                );
            }
            (Selected::Message(e), Selected::Message(a)) if e != a => {
                self.diff(
                    DiffKind::Message,
                    e.as_deref().map(string),
                    a.as_deref().map(string),
                );
            }
            (Selected::Root(e), Selected::Root(a)) => {
                // A root expectation asserts exactly its components (checked at proposal).
                let prefix = self.path.clone();
                match (&e.result, &a.result) {
                    (Some(x), Some(y)) => {
                        self.at(&prefix);
                        self.path.push_str(".result");
                        self.outcome(x, y);
                    }
                    (Some(x), None) => {
                        self.at(&prefix);
                        self.path.push_str(".result");
                        let text = ata_types::json::canonical_json(&x.to_json()).ok();
                        self.diff(DiffKind::Missing, text, None);
                    }
                    (None, Some(y)) => {
                        self.at(&prefix);
                        self.path.push_str(".result");
                        let text = ata_types::json::canonical_json(&y.to_json()).ok();
                        self.diff(DiffKind::Extra, None, text);
                    }
                    (None, None) => {}
                }
                for (name, x) in &e.values {
                    self.at(&prefix);
                    push_segment(&mut self.path, &Segment::Component(name.clone()));
                    self.value(Some(x), a.values.get(name));
                    self.walk();
                }
                for (name, y) in a.values.iter().filter(|(n, _)| !e.values.contains_key(*n)) {
                    self.at(&prefix);
                    push_segment(&mut self.path, &Segment::Component(name.clone()));
                    self.value(None, Some(y));
                }
            }
            _ => {}
        }
    }

    fn outcome(&mut self, expected: &'a Result_, actual: &'a Result_) {
        let base = self.path.clone();
        match (expected, actual) {
            (Result_::Ok(expected), Result_::Ok(actual)) => {
                self.path.push_str(".ok");
                if !self.skip() {
                    self.value(Some(expected), Some(actual));
                    self.walk();
                }
            }
            (Result_::Error(expected), Result_::Error(actual)) => {
                self.path.push_str(".error");
                if self.skip() {
                    return;
                }
                let error = self.path.clone();
                if expected.kind != actual.kind {
                    self.path.push_str(".kind");
                    if !self.skip() {
                        self.diff(
                            DiffKind::ErrorKind,
                            Some(string(&expected.kind)),
                            Some(string(&actual.kind)),
                        );
                    }
                }
                self.at(&error);
                if self.settings.error_native && expected.native != actual.native {
                    self.path.push_str(".native");
                    if !self.skip() {
                        self.diff(
                            DiffKind::ErrorKind,
                            expected.native.as_deref().map(string),
                            actual.native.as_deref().map(string),
                        );
                    }
                }
                self.at(&error);
                if self.settings.messages && expected.message != actual.message {
                    self.path.push_str(".message");
                    if !self.skip() {
                        self.diff(
                            DiffKind::Message,
                            expected.message.as_deref().map(string),
                            actual.message.as_deref().map(string),
                        );
                    }
                }
            }
            (expected, actual) => {
                let kind = |result: &Result_| match result {
                    Result_::Ok(_) => "ok",
                    Result_::Error(_) => "error",
                };
                self.diff(
                    DiffKind::ErrorKind,
                    Some(string(kind(expected))),
                    Some(string(kind(actual))),
                );
            }
        }
        self.at(&base);
    }

    fn values(&mut self, kind: DiffKind, expected: Option<&Value>, actual: Option<&Value>) {
        if self.ambiguous_map.is_some() {
            return self.diff(kind, None, None);
        }
        self.diff(
            kind,
            expected.map(Value::to_canonical_without_native),
            actual.map(Value::to_canonical_without_native),
        );
    }

    fn walk(&mut self) {
        while let Some(item) = self.work.pop() {
            match item {
                Work::Ascend(len) => self.path.truncate(len),
                Work::LeaveAmbiguousMap => self.ambiguous_map = None,
                Work::Descend(segment, expected, actual) => {
                    self.work.push(Work::Ascend(self.path.len()));
                    if let Some(segment) = segment {
                        self.path.push_str(&segment);
                    } else if self.ambiguous_map.is_none() {
                        self.ambiguous_map = Some(self.path.len());
                        self.work.push(Work::LeaveAmbiguousMap);
                    }
                    if !self.skip() {
                        self.value(expected, actual);
                    }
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
        if self.exact && expected.native != actual.native {
            self.diff(DiffKind::Value, None, None);
        }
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
                    let mut segment = String::new();
                    write!(segment, "[{index}]").expect("writing to a string cannot fail");
                    Work::Descend(Some(segment), Some(expected), Some(actual))
                },
            ));
    }

    /// Queue paired values and one-sided entries; return whether the shared keys moved.
    fn map(&mut self, expected: &'a [(Value, Value)], actual: &'a [(Value, Value)]) -> bool {
        #[derive(Default)]
        struct Entries {
            first: Option<usize>,
            expected_seen: bool,
            ambiguous: bool,
        }

        let expected_keys: Vec<_> = expected
            .iter()
            .map(|(key, _)| key.to_canonical_without_native())
            .collect();
        let actual_keys: Vec<_> = actual
            .iter()
            .map(|(key, _)| key.to_canonical_without_native())
            .collect();
        let mut positions: HashMap<&str, Entries> = HashMap::with_capacity(actual.len());
        let mut next = vec![None; actual.len()];
        for (i, key) in actual_keys.iter().enumerate().rev() {
            let entries = positions.entry(key).or_default();
            next[i] = entries.first.replace(i);
            entries.ambiguous |= next[i].is_some();
        }
        for key in &expected_keys {
            let entries = positions.entry(key).or_default();
            entries.ambiguous |= std::mem::replace(&mut entries.expected_seen, true);
        }
        let before = self.work.len();
        let mut reordered = false;
        let mut previous = None;
        for (key, (expected_key, expected)) in expected_keys.iter().zip(expected) {
            let entries = positions.get_mut(key.as_str()).expect("indexed key");
            let matched = entries.first.take().map(|i| {
                entries.first = next[i];
                next[i] = Some(i);
                if self.settings.key_order {
                    reordered |= previous.is_some_and(|previous| previous > i);
                    previous = Some(i);
                }
                reordered |=
                    self.exact && expected_key.to_canonical() != actual[i].0.to_canonical();
                &actual[i].1
            });
            let segment = (!entries.ambiguous).then(|| format!("{{{key}}}"));
            self.work
                .push(Work::Descend(segment, Some(expected), matched));
        }
        for (i, (key, (_, actual))) in actual_keys.iter().zip(actual).enumerate() {
            if next[i] != Some(i) {
                let segment = (!positions[key.as_str()].ambiguous).then(|| format!("{{{key}}}"));
                self.work.push(Work::Descend(segment, None, Some(actual)));
            }
        }
        self.work[before..].reverse();
        reordered
    }
}
