//! Migration contracts (ADR-020, ADR-027) and the shared `<point>:<path>` selector syntax.
//!
//! Supports `preserve` (implicit), `may-differ`, `match-type`, `excluded`, `must-change`, and
//! `new-requirement` (with optional baseline-free scenarios carried in `new_requirement_scenarios`).

use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde_json::Value as Json;

use crate::json::{self, array, is_digest, object, string};
use crate::scenario::fields;
use crate::scenario::{
    Component, OBSERVATION, Observation, Outcome, Scenario, is_component_name, is_name,
};
use crate::sides::is_extension_member;

use crate::json::{DecodeError, error};
use crate::value::{Data, MAX_SAFE_INT, Shape, Value, canonical_document, safe_uint};

/// Schema id of a migration contract document.
pub const SCHEMA: &str = "urn:ata-protocol:schema:contract:1";

const SCENARIO_BODY: Shape = Shape::Object(
    &[(
        "steps",
        Shape::Array(&Shape::Object(&[("input", Shape::Value)], &Shape::Plain)),
    )],
    &Shape::Plain,
);

const CONTRACT: Shape = Shape::Object(
    &[
        (
            "rules",
            Shape::Object(
                &[],
                &Shape::Object(&[("expected", OBSERVATION)], &Shape::Plain),
            ),
        ),
        (
            "new_requirement_scenarios",
            Shape::Array(&Shape::Object(&[("body", SCENARIO_BODY)], &Shape::Plain)),
        ),
    ],
    &Shape::Plain,
);

/// Comparison settings fixed by the approved contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompareSettings {
    /// Whether the relative order of paired map entries matters.
    pub key_order: bool,
    /// Whether error messages are compared.
    pub messages: bool,
    /// Whether `result.error.native` is compared.
    pub error_native: bool,
}

impl Default for CompareSettings {
    /// The settings used when a unit has no approved contract and the tool declares no
    /// combination comparison settings: the strictest ones (entry order, error native names,
    /// and error messages compared).
    fn default() -> Self {
        Self {
            key_order: true,
            messages: true,
            error_native: true,
        }
    }
}

impl CompareSettings {
    /// Parse comparison settings from a JSON object (`key_order`, `messages`, optional
    /// `error_native` defaulting to `true`, plus `x-` extensions).
    pub fn from_json(value: &Json) -> Result<Self, String> {
        let compare = value
            .as_object()
            .ok_or_else(|| "compare must be an object".to_owned())?;
        fields(compare, &["key_order", "messages", "error_native"], true)
            .map_err(|err| err.reason)?;
        let flag = |name: &str| {
            compare
                .get(name)
                .and_then(Json::as_bool)
                .ok_or_else(|| format!("{name} must be a boolean"))
        };
        let error_native = match compare.get("error_native") {
            None => true,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| "error_native must be a boolean".to_owned())?,
        };
        Ok(Self {
            key_order: flag("key_order")?,
            messages: flag("messages")?,
            error_native,
        })
    }

    /// Whether these settings equal the strictest built-in default.
    pub const fn is_exact(self) -> bool {
        self.key_order && self.messages && self.error_native
    }
}

/// A contract category (ADR-027).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    /// Compare against the baseline (implicit).
    Preserve,
    /// Permitted difference below the point root.
    MayDiffer,
    /// Any value of the baseline's type.
    MatchType,
    /// Excluded from comparison.
    Excluded,
    /// Compare against an approved expectation.
    MustChange,
    /// Baseline-free requirement on a point root.
    NewRequirement,
}

impl Category {
    /// The wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preserve => "preserve",
            Self::MayDiffer => "may-differ",
            Self::MatchType => "match-type",
            Self::Excluded => "excluded",
            Self::MustChange => "must-change",
            Self::NewRequirement => "new-requirement",
        }
    }
}

/// One parsed path segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    /// `.name`: a declared component.
    Component(String),
    /// `.ok` below `result`.
    Ok,
    /// `.error` below `result`.
    Error,
    /// `.kind` below `.error`.
    Kind,
    /// `.native` below `.error`.
    Native,
    /// `.message` below `.error`.
    Message,
    /// `[n]`: a list index.
    Index(u64),
    /// `{key}`: a map entry by canonical, note-free key text.
    Key(String),
}

/// A point-qualified path: `<point>:$` plus segments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    /// The point name.
    pub point: String,
    /// Segments below the point root.
    pub segments: Vec<Segment>,
}

impl Path {
    /// Parse one whole string with the single semantic parser for selectors and diagnostics.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (point, rest) = text
            .split_once(":$")
            .ok_or_else(|| format!("path {text:?} must start with <point>:$"))?;
        if !is_name(point) {
            return Err(format!("invalid point name in path {text:?}"));
        }
        let mut segments = Vec::new();
        let mut rest = rest;
        while !rest.is_empty() {
            let (segment, tail) = next_segment(&segments, rest)
                .map_err(|reason| format!("path {text:?}: {reason}"))?;
            segments.push(segment);
            rest = tail;
        }
        let path = Self {
            point: point.to_owned(),
            segments,
        };
        if path.render() != text {
            return Err(format!("path {text:?} is not canonical"));
        }
        Ok(path)
    }

    /// The canonical text.
    pub fn render(&self) -> String {
        let mut out = format!("{}:$", self.point);
        for segment in &self.segments {
            push_segment(&mut out, segment);
        }
        out
    }

    /// Whether the path names an ADR-015 value: neither the point root, nor a whole `result`,
    /// nor anything of an error.
    pub fn selects_value(&self) -> bool {
        match self.segments.as_slice() {
            [Segment::Component(name), rest @ ..] if name == "result" => {
                rest.first() == Some(&Segment::Ok)
            }
            [] => false,
            _ => true,
        }
    }

    /// Whether `self` is `other` or one of its ancestors.
    pub fn covers(&self, other: &Self) -> bool {
        self.point == other.point && other.segments.starts_with(&self.segments)
    }
}

/// Append one segment's canonical text.
pub fn push_segment(out: &mut String, segment: &Segment) {
    match segment {
        Segment::Component(name) => {
            out.push('.');
            out.push_str(name);
        }
        Segment::Ok => out.push_str(".ok"),
        Segment::Error => out.push_str(".error"),
        Segment::Kind => out.push_str(".kind"),
        Segment::Native => out.push_str(".native"),
        Segment::Message => out.push_str(".message"),
        Segment::Index(index) => write!(out, "[{index}]").expect("writing to a string"),
        Segment::Key(key) => {
            out.push('{');
            out.push_str(key);
            out.push('}');
        }
    }
}

fn next_segment<'a>(before: &[Segment], rest: &'a str) -> Result<(Segment, &'a str), String> {
    let in_value = matches!(
        before.last(),
        Some(Segment::Ok | Segment::Index(_) | Segment::Key(_))
    ) || matches!(before, [Segment::Component(name)] if name != "result");
    if let Some(tail) = rest.strip_prefix('.') {
        return match before {
            [] => {
                let end = if tail.starts_with("x-") {
                    tail.find(['[', '{']).unwrap_or(tail.len())
                } else {
                    tail.find(['.', '[', '{']).unwrap_or(tail.len())
                };
                let name = &tail[..end];
                if !is_component_name(name) {
                    return Err(format!("unknown component {name:?}"));
                }
                Ok((Segment::Component(name.to_owned()), &tail[end..]))
            }
            [Segment::Component(result)] if result == "result" => {
                let end = tail.find(['.', '[', '{']).unwrap_or(tail.len());
                match &tail[..end] {
                    "ok" => Ok((Segment::Ok, &tail[end..])),
                    "error" => Ok((Segment::Error, &tail[end..])),
                    other => Err(format!("result has no branch {other:?}")),
                }
            }
            [_, Segment::Error] => {
                let end = tail.find(['.', '[', '{']).unwrap_or(tail.len());
                match &tail[..end] {
                    "kind" => Ok((Segment::Kind, &tail[end..])),
                    "native" => Ok((Segment::Native, &tail[end..])),
                    "message" => Ok((Segment::Message, &tail[end..])),
                    other => Err(format!("error has no member {other:?}")),
                }
            }
            _ => Err("unexpected '.' segment".into()),
        };
    }
    if !in_value {
        return Err("value segments are only allowed inside a value".into());
    }
    if let Some(tail) = rest.strip_prefix('[') {
        let end = tail.find(']').ok_or("unterminated index")?;
        let digits = &tail[..end];
        if digits.is_empty()
            || !digits.bytes().all(|b| b.is_ascii_digit())
            || (digits.len() > 1 && digits.starts_with('0'))
        {
            return Err(format!("invalid list index {digits:?}"));
        }
        let index = digits
            .parse::<u64>()
            .ok()
            .filter(|&n| n <= MAX_SAFE_INT)
            .ok_or("list index exceeds the safe integer range")?;
        return Ok((Segment::Index(index), &tail[end + 1..]));
    }
    if let Some(tail) = rest.strip_prefix('{') {
        let (key, rest) =
            json::parse_prefix(tail).map_err(|err| format!("invalid map key: {err}"))?;
        let text = &tail[..tail.len() - rest.len()];
        let value = Value::from_json(&key).map_err(|err| format!("invalid map key: {err}"))?;
        // Any ADR-015 value can be a key; a path names it by its canonical, note-free text.
        if value.to_canonical() != text || value.to_canonical_without_native() != text {
            return Err(format!("map key {text:?} is not canonical and note-free"));
        }
        let after = rest.strip_prefix('}').ok_or("unterminated map key")?;
        return Ok((Segment::Key(text.to_owned()), after));
    }
    Err(format!("unexpected text {rest:?}"))
}

/// A node an observation path resolves to (borrowed; internal).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Node<'a> {
    /// The whole observation (point root).
    Root(&'a Observation),
    /// The `result` component.
    Outcome(&'a Outcome),
    /// A value (component, branch or subtree).
    Value(&'a Value),
    /// An error kind.
    Kind(&'a str),
    /// A native error name, possibly absent on that error.
    Native(Option<&'a str>),
    /// An error message, possibly absent on that error.
    Message(Option<&'a str>),
}

/// An owned copy of the node a path selects in an observation.
#[derive(Debug, Clone)]
pub enum Selected {
    /// The whole observation (point root).
    Root(Observation),
    /// The `result` component, or its error branch as the whole outcome.
    Outcome(Outcome),
    /// A value (component, branch or subtree).
    Value(Value),
    /// An error kind.
    Kind(String),
    /// A native error name; `None` when that error has no `native` field.
    Native(Option<String>),
    /// An error message; `None` when that error has no message (absent, not empty).
    Message(Option<String>),
}

/// Why a path cannot select a unique node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ambiguous {
    /// Zero-based index of the ambiguous segment; the preceding path names its containing map.
    pub segment: usize,
}

/// Select the node at `segments`: `Ok(None)` if the path does not exist, `Err` if a map
/// key along it occurs more than once once native notes are removed (ADR-020 requires
/// unique resolution; an ambiguous path is never treated as absent).
pub fn select(
    observation: &Observation,
    segments: &[Segment],
) -> Result<Option<Selected>, Ambiguous> {
    check_unique(observation, segments)?;
    Ok(resolve(observation, segments).map(|node| match node {
        Node::Root(obs) => Selected::Root(obs.clone()),
        Node::Outcome(outcome) => Selected::Outcome(outcome.clone()),
        Node::Value(value) => Selected::Value(value.clone()),
        Node::Kind(kind) => Selected::Kind(kind.to_owned()),
        Node::Native(native) => Selected::Native(native.map(str::to_owned)),
        Node::Message(message) => Selected::Message(message.map(str::to_owned)),
    }))
}

/// Whether every map key along the path matches at most one entry.
fn check_unique(observation: &Observation, segments: &[Segment]) -> Result<(), Ambiguous> {
    for end in 1..=segments.len() {
        if let Segment::Key(key) = &segments[end - 1]
            && let Some(Node::Value(value)) = resolve(observation, &segments[..end - 1])
            && let Data::Map(entries) = &value.data
            && entries
                .iter()
                .filter(|(k, _)| k.to_canonical_without_native() == *key)
                .count()
                > 1
        {
            return Err(Ambiguous { segment: end - 1 });
        }
    }
    Ok(())
}

/// Resolve segments in an observation; `None` if the path does not exist there.
/// `.result.error` resolves to the whole outcome; `.message` may resolve to an absent message.
pub(crate) fn resolve<'a>(observation: &'a Observation, segments: &[Segment]) -> Option<Node<'a>> {
    if let [Segment::Component(result), Segment::Error, rest @ ..] = segments
        && result == "result"
    {
        let outcome = observation.result.as_ref()?;
        let Outcome::Error(info) = outcome else {
            return None;
        };
        return match rest {
            [] => Some(Node::Outcome(outcome)),
            [Segment::Kind] => Some(Node::Kind(&info.kind)),
            [Segment::Native] => Some(Node::Native(info.native.as_deref())),
            [Segment::Message] => Some(Node::Message(info.message.as_deref())),
            _ => None,
        };
    }
    let mut node = Node::Root(observation);
    for segment in segments {
        node = match (node, segment) {
            (Node::Root(obs), Segment::Component(name)) => match obs.get(name)? {
                Component::Result(outcome) => Node::Outcome(outcome),
                Component::Value(value) => Node::Value(value),
            },
            (Node::Outcome(Outcome::Ok(value)), Segment::Ok) => Node::Value(value),
            (Node::Value(value), Segment::Index(index)) => match &value.data {
                Data::List(items) => Node::Value(items.get(usize::try_from(*index).ok()?)?),
                _ => return None,
            },
            (Node::Value(value), Segment::Key(key)) => match &value.data {
                Data::Map(entries) => Node::Value(
                    &entries
                        .iter()
                        .find(|(k, _)| k.to_canonical_without_native() == *key)?
                        .1,
                ),
                _ => return None,
            },
            _ => return None,
        };
    }
    Some(node)
}

/// One contract rule.
#[derive(Debug, Clone)]
pub struct Rule {
    /// Stable rule id.
    pub id: String,
    /// `may-differ`, `match-type`, `excluded`, `must-change` or `new-requirement`.
    pub category: Category,
    /// Exact scenario, when selected.
    pub scenario: Option<String>,
    /// Parsed selector path.
    pub path: Path,
    /// The approved expectation for `must-change` or `new-requirement`.
    pub expected: Option<Observation>,
    /// The canonical expectation, including metadata, for reports.
    pub expected_json: Option<Json>,
}

impl Rule {
    /// Construct a scenario-wide `may-differ` rule (used for tool-level `may_differ` defaults).
    pub fn may_differ(id: impl Into<String>, path: Path) -> Self {
        Self {
            id: id.into(),
            category: Category::MayDiffer,
            scenario: None,
            path,
            expected: None,
            expected_json: None,
        }
    }

    /// Whether this rule applies to the point of a selected scenario.
    pub fn applies(&self, scenario_id: &str, point: &str) -> bool {
        self.path.point == point && self.scenario.as_deref().is_none_or(|id| id == scenario_id)
    }

    /// Whether this rule selects `path`, or a value around it, in the scenario.
    pub fn covers(&self, scenario_id: &str, path: &Path) -> bool {
        self.applies(scenario_id, &path.point) && self.path.covers(path)
    }
}

/// A validated contract document.
#[derive(Debug, Clone)]
pub struct Contract {
    /// The opaque unit id.
    pub unit: String,
    /// Positive revision number.
    pub revision: u64,
    /// Comparison settings.
    pub compare: CompareSettings,
    /// Rules in id order.
    pub rules: Vec<Rule>,
    /// Optional baseline-free scenarios declared in `new_requirement_scenarios`.
    pub scenarios: Vec<Scenario>,
    canonical: String,
}

impl Contract {
    /// The implicit all-preserve contract used when a unit has no approved contract.
    pub fn implicit(unit: &str) -> Self {
        Self::implicit_with(unit, CompareSettings::default())
    }

    /// The implicit all-preserve contract with explicit comparison settings.
    fn implicit_with(unit: impl Into<String>, compare: CompareSettings) -> Self {
        Self::implicit_with_rules(unit, compare, Vec::new())
    }

    /// The implicit contract with explicit comparison settings and tool-default rules.
    pub fn implicit_with_rules(
        unit: impl Into<String>,
        compare: CompareSettings,
        rules: Vec<Rule>,
    ) -> Self {
        Self {
            unit: unit.into(),
            revision: 0,
            compare,
            rules,
            scenarios: Vec::new(),
            canonical: String::new(),
        }
    }

    /// Whether this is the implicit contract rather than an approved document.
    pub fn is_implicit(&self) -> bool {
        self.canonical.is_empty()
    }

    /// Canonical document text (empty for the implicit contract).
    pub fn to_canonical(&self) -> &str {
        &self.canonical
    }

    /// Digest of the canonical document, metadata included.
    pub fn digest(&self) -> Option<String> {
        (!self.is_implicit()).then(|| json::digest(&self.canonical))
    }

    /// Parse and validate a document's shape and rule consistency.
    pub fn parse(text: &str) -> Result<Self, DecodeError> {
        let json = json::parse_strict(text)?;
        Self::from_json(&json)
    }

    /// Validate a document.
    pub fn from_json(json: &Json) -> Result<Self, DecodeError> {
        let members = object(json)?;
        fields(
            members,
            &[
                "schema",
                "unit",
                "revision",
                "compare",
                "rules",
                "new_requirement_scenarios",
            ],
            true,
        )?;
        if members.get("schema").and_then(Json::as_str) != Some(SCHEMA) {
            return Err(error("$.schema", "not an ADR-020 contract"));
        }
        let unit = string(members, "unit")?;
        if unit.is_empty() {
            return Err(error("$.unit", "unit must not be empty"));
        }
        let revision = members
            .get("revision")
            .and_then(safe_uint)
            .filter(|&n| n > 0)
            .ok_or_else(|| error("$.revision", "revision must be a positive safe integer"))?;
        let compare = CompareSettings::from_json(
            members
                .get("compare")
                .ok_or_else(|| error("$", "missing compare"))?,
        )
        .map_err(|reason| error("$.compare", reason))?;
        let mut rules = Vec::new();
        for (id, rule) in object(
            members
                .get("rules")
                .ok_or_else(|| error("$", "missing rules"))?,
        )? {
            let at = format!("$.rules.{id}");
            if !is_name(id) {
                return Err(error("$.rules", format!("invalid rule id {id:?}")));
            }
            rules.push(read_rule(id, rule, compare).map_err(|reason| error(&at, reason))?);
        }
        for (i, left) in rules.iter().enumerate() {
            for right in &rules[i + 1..] {
                let scenarios_overlap = match (&left.scenario, &right.scenario) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                };
                if scenarios_overlap
                    && (left.path.covers(&right.path) || right.path.covers(&left.path))
                {
                    return Err(error(
                        "$.rules",
                        format!("rules {:?} and {:?} overlap", left.id, right.id),
                    ));
                }
            }
        }
        let mut scenarios = Vec::new();
        if let Some(entries) = members.get("new_requirement_scenarios") {
            let list =
                array(entries).map_err(|err| error("$.new_requirement_scenarios", err.reason))?;
            let mut seen = BTreeSet::new();
            for (index, entry) in list.iter().enumerate() {
                let at = format!("$.new_requirement_scenarios[{index}]");
                let scenario = Scenario::from_json(entry).map_err(|err| error(&at, err.reason))?;
                if !seen.insert(scenario.scenario_id.clone()) {
                    return Err(error(
                        &at,
                        format!("duplicate scenario {}", scenario.scenario_id),
                    ));
                }
                scenarios.push(scenario);
            }
        }
        let canonical = canonical_document(json, &CONTRACT).map_err(|reason| error("$", reason))?;
        if rules.iter().any(|rule| rule.expected.is_some()) {
            let mut document = json::parse(&canonical)?;
            for rule in &mut rules {
                if rule.expected.is_some() {
                    rule.expected_json = Some(document["rules"][&rule.id]["expected"].take());
                }
            }
        }
        Ok(Self {
            unit: unit.to_owned(),
            revision,
            compare,
            rules,
            scenarios,
            canonical,
        })
    }
}

fn read_rule(id: &str, json: &Json, settings: CompareSettings) -> Result<Rule, String> {
    let members = json.as_object().ok_or("a rule must be an object")?;
    for name in members.keys() {
        if !matches!(name.as_str(), "category" | "selector" | "expected")
            && !is_extension_member(name)
        {
            return Err(format!("unexpected member {name:?}"));
        }
    }
    let category = match members.get("category").and_then(Json::as_str) {
        Some("may-differ") => Category::MayDiffer,
        Some("match-type") => Category::MatchType,
        Some("excluded") => Category::Excluded,
        Some("must-change") => Category::MustChange,
        Some("new-requirement") => Category::NewRequirement,
        Some("preserve") => return Err("preserve is implicit and cannot be a rule".into()),
        _ => return Err("unknown or missing category".into()),
    };
    let selector = members
        .get("selector")
        .and_then(Json::as_object)
        .ok_or("selector must be an object")?;
    for name in selector.keys() {
        if !matches!(name.as_str(), "scenario" | "path") && !is_extension_member(name) {
            return Err(format!("unexpected selector member {name:?}"));
        }
    }
    let scenario = match selector.get("scenario") {
        None => None,
        Some(Json::String(id)) if is_digest(id) => Some(id.clone()),
        Some(_) => return Err("selector scenario must be a scenario id".into()),
    };
    let path = Path::parse(
        selector
            .get("path")
            .and_then(Json::as_str)
            .ok_or("selector path must be a string")?,
    )?;
    if path.segments.last() == Some(&Segment::Message) && !settings.messages {
        return Err("a message selector is invalid while messages are not compared".into());
    }
    if path.segments.last() == Some(&Segment::Native) && !settings.error_native {
        return Err("a native selector is invalid while error_native is not compared".into());
    }
    if category == Category::MayDiffer && path.segments.is_empty() {
        return Err("may-differ cannot select a whole point root".into());
    }
    if category == Category::MatchType && !path.selects_value() {
        return Err("match-type must select a value".into());
    }
    if category == Category::NewRequirement && !path.segments.is_empty() {
        return Err("new-requirement must select a whole point root".into());
    }
    let expected = match (category, members.get("expected")) {
        (Category::MustChange | Category::NewRequirement, Some(expected)) => {
            if scenario.is_none() {
                return Err(format!("{} requires an exact scenario", category.as_str()));
            }
            let observation = Observation::from_json(expected).map_err(|err| err.to_string())?;
            if observation.result.is_none() && observation.values.is_empty() {
                return Err("expected observation must not be empty".into());
            }
            match select(&observation, &path.segments) {
                Ok(Some(Selected::Native(None) | Selected::Message(None))) | Ok(None) => {
                    return Err("the asserted path does not resolve in expected".into());
                }
                Err(ambiguous) => {
                    return Err(format!(
                        "the asserted path is ambiguous in expected at key {}",
                        match &path.segments[ambiguous.segment] {
                            Segment::Key(key) => key,
                            _ => unreachable!("only map-key segments can be ambiguous"),
                        }
                    ));
                }
                Ok(Some(_)) => {}
            }
            Some(observation)
        }
        (Category::MustChange | Category::NewRequirement, None) => {
            return Err(format!("{} requires expected", category.as_str()));
        }
        (_, Some(_)) => {
            return Err("only must-change and new-requirement rules carry expected".into());
        }
        (_, None) => None,
    };
    Ok(Rule {
        id: id.to_owned(),
        category,
        scenario,
        path,
        expected,
        expected_json: None,
    })
}
