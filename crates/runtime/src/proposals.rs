//! Contract proposals for saved `ata diff` options (`--ignore-file`, `--read-with`,
//! `--ignore-stderr`) and for values that change on every run: builds one combined
//! `set-contract` proposal per unit without duplicates.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use ata_kernel::Kernel;
use ata_types::{
    api::{
        AgentKernelApi as _, ApiError, ErrorCode, KernelApi as _, ProposeContractRequest,
        ProposeResponse, UnitRequest,
    },
    contract::{Category, Contract, Path as SelectorPath, Rule, Segment},
    decisions::DecisionMode,
    json::{
        digest, parse_strict,
        serde_json::{Map, Value as Json, json},
    },
    scenario::{PointObservation, is_name},
    sides::OriginalSide as _,
    state::Proposal,
    value::{Data, Value},
};

use crate::{
    Runtime,
    diff::{database_of, matches},
    tool_session,
    work::SavedDiff,
};

/// Default observation point for generated manifests and units without recorded observations yet.
const DEFAULT_POINT: &str = "end";

/// A `set-contract` proposal opened or waiting for saved `ata diff` options, or for values that
/// change on every run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionProposal {
    /// Unit the proposal belongs to.
    pub unit: String,
    /// Proposal id (`p-<n>`).
    pub proposal: String,
    /// Selector paths that this proposal excludes.
    pub paths: Vec<String>,
    /// Selector paths of which this proposal checks only the type of the value.
    pub match_type: Vec<String>,
    /// Whether this call opened the proposal (`false` if an undecided one already covered it).
    pub opened: bool,
    /// Decision mode that accepted the proposal at once, without the user (`None` if waiting).
    pub accepted_by: Option<DecisionMode>,
    /// Proposal of the unit that the user rejected last, so no decision mode accepted this one.
    pub rejected_before: Option<String>,
    /// Rules of other waiting proposals that did not fit into this one.
    pub(crate) left_out: Vec<LeftOut>,
}

/// A rule that waits in another proposal and does not fit into a new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeftOut {
    rule: String,
    proposal: String,
}

/// Which rules a new proposal leaves out, as the end of a sentence about it, and the proposals
/// that hold them. `None` when it leaves out none.
fn left_out_text(left_out: &[LeftOut]) -> Option<(String, String)> {
    if left_out.is_empty() {
        return None;
    }
    let rules: Vec<String> = left_out
        .iter()
        .map(|LeftOut { rule, proposal }| format!("rule {rule} of proposal {proposal}"))
        .collect();
    let proposals: BTreeSet<&str> = left_out.iter().map(|l| l.proposal.as_str()).collect();
    let proposals: Vec<&str> = proposals.into_iter().collect();
    Some((
        format!(
            "leaves out {}, which does not fit beside its rules",
            rules.join(", ")
        ),
        proposals.join(", "),
    ))
}

/// The reason of a new proposal, with what it leaves out. Accepting a contract ends every other
/// proposal for the unit's contract, so the user has to know before.
fn with_left_out(reason: String, left_out: &[LeftOut]) -> String {
    match left_out_text(left_out) {
        None => reason,
        Some((rules, proposals)) => {
            format!("{reason}. It {rules}. Accepting it makes {proposals} stale")
        }
    }
}

impl OptionProposal {
    /// What became of the proposal, for a refusal that comes after it.
    pub(crate) fn stays(&self) -> String {
        let mut does = Vec::new();
        if !self.match_type.is_empty() {
            let paths = describe_items(&self.match_type);
            does.push(format!("checks only the type at {paths}"));
        }
        if !self.paths.is_empty() {
            does.push(format!("excludes {}", describe_items(&self.paths)));
        }
        let state = match self.accepted_by {
            Some(mode) => format!(
                "is in force already, accepted under decision mode {} without the user",
                mode_name(mode)
            ),
            None => "still waits for ata decide".to_owned(),
        };
        format!(
            "Proposal {}, which {}, {state}",
            self.proposal,
            does.join(" and ")
        )
    }

    /// What to tell about the values that this call proposed to check by type only, and about
    /// the waiting rules that it left out.
    pub(crate) fn type_note(&self) -> Option<String> {
        if !self.opened {
            return None;
        }
        let Self { unit, proposal, .. } = self;
        let mut notes = Vec::new();
        if !self.match_type.is_empty() {
            notes.push(format!(
                "In {unit}, these values change on every run of the old program: {}.",
                describe_items(&self.match_type)
            ));
            notes.push(match self.accepted_by {
                Some(mode) => format!(
                    "Proposal {proposal} took effect at once under decision mode {}, without the user: the final check compares only their type.",
                    mode_name(mode)
                ),
                None => format!(
                    "Once you accept proposal {proposal} with ata decide, the final check compares only their type; until then it still compares the values."
                ),
            });
            if let Some(rejected) = &self.rejected_before {
                notes.push(format!(
                    "It waits because you rejected {rejected} in this unit."
                ));
            }
        }
        if let Some((rules, proposals)) = left_out_text(&self.left_out) {
            notes.push(format!("Proposal {proposal} {rules}."));
            notes.push(match self.accepted_by {
                Some(_) => format!("Accepting it made {proposals} stale."),
                None => format!("Accepting it makes {proposals} stale."),
            });
        }
        (!notes.is_empty()).then(|| notes.join(" "))
    }
}

const fn mode_name(mode: DecisionMode) -> &'static str {
    match mode {
        DecisionMode::Ask => "ask",
        DecisionMode::Auto => "auto",
        DecisionMode::Skip => "skip",
    }
}

/// Combine what was proposed for each unit earlier and later in one call:
/// - Proposals accepted under a decision mode already took effect and stay in the report even
///   when a later check finds them covered by the active contract.
/// - Of those that wait, the later one of a unit holds the rules of the earlier one.
/// - An `opened: true` stays `true` when the later check finds the same proposal waiting, and so
///   does what it left out.
pub(crate) fn merge_proposals(
    before: Vec<OptionProposal>,
    after: Vec<OptionProposal>,
) -> Vec<OptionProposal> {
    let mut merged = Vec::new();
    let mut opened_before = BTreeMap::new();
    for entry in before {
        if entry.accepted_by.is_some() {
            merged.push(entry);
        } else {
            if entry.opened {
                let key = (entry.unit.clone(), entry.proposal.clone());
                opened_before.insert(key, entry.left_out.clone());
            }
            if !after.iter().any(|later| later.unit == entry.unit) {
                merged.push(entry);
            }
        }
    }
    for mut entry in after {
        let key = (entry.unit.clone(), entry.proposal.clone());
        if let Some(left_out) = opened_before.remove(&key) {
            entry.opened = true;
            entry.left_out = left_out;
        }
        if !merged
            .iter()
            .any(|kept| kept.unit == entry.unit && kept.proposal == entry.proposal)
        {
            merged.push(entry);
        }
    }
    merged
}

/// Options from `ata start` that translate to `excluded` rules.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExclusionOptions<'a> {
    pub(crate) ignore_files: &'a [String],
    pub(crate) readers: &'a [String],
    pub(crate) ignore_stderr: bool,
}

/// Project-relative paths seen in `changed_files` across `observations`.
pub(crate) fn changed_files_in(observations: &[PointObservation]) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    for record in observations {
        collect_changed_files(record, &mut files);
    }
    files
}

fn collect_changed_files(record: &PointObservation, out: &mut BTreeSet<String>) {
    if let Some(value) = record.observation.values.get("changed_files")
        && let Data::Map(entries) = &value.data
    {
        for (key, _) in entries {
            if let Data::String(path) = &key.data {
                out.insert(path.clone());
            }
        }
    }
}

/// Build the selector path for `<point>:$.stderr`.
pub(crate) fn stderr_selector(point: &str) -> SelectorPath {
    SelectorPath {
        point: point.to_owned(),
        segments: vec![Segment::Component("stderr".into())],
    }
}

/// Build the selector path for `<point>:$.changed_files{"<escaped-file>"}`.
pub(crate) fn changed_file_selector(point: &str, file: &str) -> SelectorPath {
    let key = Value {
        data: Data::String(file.to_owned()),
        native: None,
    }
    .to_canonical();
    SelectorPath {
        point: point.to_owned(),
        segments: vec![
            Segment::Component("changed_files".into()),
            Segment::Key(key),
        ],
    }
}

/// Whether `--read-with` pattern `pattern` matches `file` (matching `Reader::is_for`).
fn reader_matches(pattern: &str, file: &str) -> bool {
    let pattern = pattern.trim_start_matches("./");
    let normalized = file.replace('\\', "/");
    let name = normalized.rsplit('/').next().unwrap_or(&normalized);
    let text = if pattern.contains('/') {
        normalized.as_str()
    } else {
        name
    };
    matches(pattern, text)
}

/// Whether `--read-with` pattern `pattern` covers `file` directly or as a SQLite companion file.
fn reader_covers_file(pattern: &str, file: &str) -> bool {
    if reader_matches(pattern, file) {
        return true;
    }
    database_of(Path::new(file))
        .and_then(|db| db.to_str().map(|db| reader_matches(pattern, db)))
        .unwrap_or(false)
}

/// Concrete paths in `observed` that match `ignore_files` or `readers`.
fn matched_observed_files(
    ignore_files: &[String],
    readers: &[String],
    observed: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut matched = BTreeSet::new();
    for file in observed {
        let by_ignore = ignore_files
            .iter()
            .any(|ignored| Path::new(file).starts_with(Path::new(ignored)));
        let by_reader = readers.iter().any(|reader| {
            reader
                .split_once('=')
                .map(|(pattern, _)| pattern.trim_start_matches("./"))
                .is_some_and(|pattern| !pattern.is_empty() && reader_covers_file(pattern, file))
        });
        if by_ignore || by_reader {
            matched.insert(file.clone());
        }
    }
    matched
}

/// Concrete paths that become `excluded` rules for `ignore_files` and `readers` given `observed`
/// changed files and the project directory `root`.
fn matched_files(
    root: &Path,
    ignore_files: &[String],
    readers: &[String],
    observed: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut matched = matched_observed_files(ignore_files, readers, observed);
    for ignored in ignore_files {
        let dir_prefix = format!("{ignored}/");
        let has_child = observed.iter().any(|path| path.starts_with(&dir_prefix));
        if !ignored.contains('*') && !root.join(ignored).is_dir() && !has_child {
            matched.insert(ignored.clone());
        }
    }
    for reader in readers {
        let Some((raw_pattern, _)) = reader.split_once('=') else {
            continue;
        };
        let pattern = raw_pattern.trim_start_matches("./");
        if pattern.is_empty() || pattern.contains('*') || root.join(pattern).is_dir() {
            continue;
        }
        let dir_prefix = format!("{pattern}/");
        let has_child = observed.iter().any(|path| path.starts_with(&dir_prefix));
        if has_child {
            continue;
        }
        let matched_any = observed
            .iter()
            .any(|file| reader_covers_file(pattern, file));
        if !matched_any || root.join(pattern).is_file() {
            matched.insert(pattern.to_owned());
        }
    }
    matched
}

/// Selector paths for `ata start` exclusion options against a generated manifest's default point,
/// used when pre-checking an updated `--old` command before recording.
pub(crate) fn option_exclusions_for_recording(
    root: &Path,
    ignore_stderr: bool,
    ignore_files: &[String],
    readers: &[String],
    observed: &BTreeSet<String>,
) -> Vec<SelectorPath> {
    let mut selectors = Vec::new();
    if ignore_stderr {
        selectors.push(stderr_selector(DEFAULT_POINT));
    }
    for file in matched_files(root, ignore_files, readers, observed) {
        selectors.push(changed_file_selector(DEFAULT_POINT, &file));
    }
    selectors
}

/// Whether `contract` already has a scenario-wide rule that makes an `excluded` one for `target`
/// needless.
fn covers_exclusion(contract: &Contract, target: &SelectorPath) -> bool {
    let exclusion = scenario_wide(String::new(), Category::Excluded, target.clone());
    contract
        .rules
        .iter()
        .any(|rule| makes_needless(rule, &exclusion))
}

/// Whether a permission or exclusion `new` adds nothing beside `old`. What is inside a
/// `match-type` value is not compared.
fn makes_needless(old: &Rule, new: &Rule) -> bool {
    (old.scenario.is_none() || old.scenario == new.scenario)
        && old.path.covers(&new.path)
        && match (old.category, new.category) {
            (Category::Excluded, Category::Excluded | Category::MatchType)
            | (Category::MatchType, Category::MatchType)
            | (Category::MayDiffer, Category::MayDiffer) => true,
            (Category::MatchType, Category::Excluded) => old.path != new.path,
            _ => false,
        }
}

/// Whether a contract cannot hold both rules.
fn overlap(one: &Rule, other: &Rule) -> bool {
    (one.scenario.is_none() || other.scenario.is_none() || one.scenario == other.scenario)
        && (one.path.covers(&other.path) || other.path.covers(&one.path))
}

/// Whether `new` may take the place of an overlapping `old` rule. Nothing takes the place of a
/// `must-change` or `new-requirement` rule. Only an exclusion that the user asks for with an
/// option takes the place of a wider `may-differ` permission: what else that one permits would
/// be lost unseen.
fn may_replace(new: &Rule, is_asked_for: bool, old: &Rule) -> bool {
    match old.category {
        Category::MayDiffer => {
            new.path.covers(&old.path) || (is_asked_for && new.category == Category::Excluded)
        }
        Category::MatchType => {
            matches!(new.category, Category::Excluded | Category::MatchType)
        }
        Category::Excluded => new.category == Category::Excluded,
        Category::Preserve | Category::MustChange | Category::NewRequirement => false,
    }
}

/// How a message names a rule.
fn shown_rule(rule: &Rule) -> String {
    format!(
        "{} ({} {})",
        rule.id,
        rule.category.as_str(),
        rule.path.render()
    )
}

fn scenario_wide(id: String, category: Category, path: SelectorPath) -> Rule {
    Rule {
        id,
        category,
        scenario: None,
        path,
        expected: None,
        expected_json: None,
    }
}

/// Rules for the next contract revision, which it takes all or none of.
struct Addition {
    /// Each rule with its document. Its id changes when the contract uses it for another rule.
    rules: Vec<(Rule, Json)>,
    /// The entry in `new_requirement_scenarios` that the rules are for.
    scenario: Option<Json>,
    /// The other proposal in which they wait. They are left out when they do not fit.
    waits_in: Option<String>,
    /// Whether they fit into no contract that ATA proposes now.
    is_unfit: bool,
}

impl Addition {
    fn new(id: String, category: Category, path: SelectorPath) -> Self {
        let json = json!({
            "category": category.as_str(),
            "selector": { "path": path.render() },
        });
        Self {
            rules: vec![(scenario_wide(id, category, path), json)],
            scenario: None,
            waits_in: None,
            is_unfit: false,
        }
    }

    /// The rule that a saved option asks for: about `file`, or about stderr.
    fn excluded(path: SelectorPath, file: Option<&str>) -> Self {
        let id = exclusion_id(&path, file);
        Self::new(id, Category::Excluded, path)
    }

    fn match_type(path: SelectorPath) -> Self {
        Self::new(match_type_id(&path), Category::MatchType, path)
    }

    fn waiting(rules: Vec<(Rule, Json)>, proposal: &Proposal, contracts: &Contracts) -> Self {
        let compare = contracts.active.compare;
        // The user said no to such a type check, and a rule for something that the active
        // settings do not compare is invalid.
        let is_unfit = rules.iter().any(|(rule, _)| {
            rule.category == Category::MatchType && contracts.rejects_type_check(&rule.path)
                || match rule.path.segments.last() {
                    Some(Segment::Message) => !compare.messages,
                    Some(Segment::Native) => !compare.error_native,
                    _ => false,
                }
        });
        Self {
            rules,
            scenario: None,
            waits_in: Some(proposal.id.clone()),
            is_unfit,
        }
    }
}

/// The contracts of a unit that a new one has to consider. Rules for inputs that are gone are
/// left out: an approved contract may still hold them, but no new one can.
struct Contracts {
    active: Contract,
    pending: Vec<(Proposal, Contract)>,
    rejected: Vec<Contract>,
}

impl Contracts {
    fn read(kernel: &mut Kernel, unit: &str) -> Result<Self, ApiError> {
        let mut active = kernel.active_contract(unit)?;
        let mut pending = kernel.pending_contract_proposals(unit)?;
        let known: BTreeSet<(String, String)> = kernel
            .known_inputs(unit)?
            .into_iter()
            .flat_map(|input| {
                let points = input.points().into_iter();
                points.map(move |point| (input.scenario_id.clone(), point.name))
            })
            .collect();
        for contract in pending.iter_mut().map(|(_, c)| c).chain([&mut active]) {
            let Contract {
                rules, scenarios, ..
            } = contract;
            rules.retain(|rule| {
                rule.scenario.as_ref().is_none_or(|id| {
                    known.contains(&(id.clone(), rule.path.point.clone()))
                        || scenarios.iter().any(|input| input.scenario_id == *id)
                })
            });
        }
        Ok(Self {
            active,
            pending,
            rejected: kernel.rejected_contract_proposals(unit)?,
        })
    }

    /// Whether the user rejected a proposal that checks `path` by type only.
    fn rejects_type_check(&self, path: &SelectorPath) -> bool {
        self.rejected
            .iter()
            .flat_map(|contract| &contract.rules)
            .any(|rule| rule.category == Category::MatchType && rule.path == *path)
    }

    /// The waiting rules, those of the latest proposal first: when two do not fit together, the
    /// later one counts.
    fn waiting(&self) -> Result<Vec<Addition>, ApiError> {
        let mut additions = Vec::new();
        for (proposal, contract) in self.pending.iter().rev() {
            let mut doc = stored_document(contract)?;
            let mut take = |rule: &Rule| (rule.clone(), doc["rules"][&rule.id].take());
            let mut required = Vec::new();
            for input in &contract.scenarios {
                let rules = contract.rules.iter();
                let rules = rules.filter(|r| r.scenario.as_ref() == Some(&input.scenario_id));
                required.push(rules.map(&mut take).collect::<Vec<_>>());
            }
            for rule in &contract.rules {
                let mut inputs = contract.scenarios.iter();
                if !inputs.any(|input| rule.scenario.as_ref() == Some(&input.scenario_id)) {
                    additions.push(Addition::waiting(vec![take(rule)], proposal, self));
                }
            }
            for (index, rules) in required.into_iter().enumerate() {
                additions.push(Addition {
                    scenario: Some(doc["new_requirement_scenarios"][index].take()),
                    ..Addition::waiting(rules, proposal, self)
                });
            }
        }
        Ok(additions)
    }

    /// The waiting `match-type` rules, which a proposal for other rules has to keep: once it is
    /// accepted, the proposals before it no longer count.
    fn waiting_type_checks(&self) -> Result<Vec<Addition>, ApiError> {
        let mut additions = self.waiting()?;
        additions.retain(|addition| {
            let mut rules = addition.rules.iter();
            rules.any(|(rule, _)| rule.category == Category::MatchType)
        });
        Ok(additions)
    }
}

fn stored_document(contract: &Contract) -> Result<Json, ApiError> {
    parse_strict(contract.to_canonical()).map_err(|err| ApiError {
        code: ErrorCode::InvalidStateFile,
        message: format!("stored contract cannot be parsed: {err}"),
    })
}

/// The paths of the rules of `category` that `candidate` has and `active` lacks.
fn added_paths(candidate: &Contract, active: &Contract, category: Category) -> Vec<String> {
    let is_new = |rule: &&Rule| {
        rule.category == category
            && !active.rules.iter().any(|old| {
                old.category == category && old.scenario == rule.scenario && old.path == rule.path
            })
    };
    let paths = candidate.rules.iter().filter(is_new);
    let paths: BTreeSet<String> = paths.map(|rule| rule.path.render()).collect();
    paths.into_iter().collect()
}

/// Whether an exclusion selector belongs to the saved options (used to carry forward still-pending
/// rules when a newer proposal supersedes an undecided one).
fn matches_saved_options(saved: &SavedDiff, selector: &SelectorPath) -> Option<Option<String>> {
    match selector.segments.as_slice() {
        [Segment::Component(name)] if name == "stderr" && saved.ignore_stderr => Some(None),
        [Segment::Component(name), Segment::Key(key)] if name == "changed_files" => {
            let parsed = parse_strict(key).ok()?;
            let file = parsed.as_str()?;
            let matches_ignore = saved
                .ignore_files
                .iter()
                .any(|ignored| Path::new(file).starts_with(Path::new(ignored)));
            let matches_reader = saved.readers.iter().any(|reader| {
                reader
                    .split_once('=')
                    .map(|(pattern, _)| pattern.trim_start_matches("./"))
                    .is_some_and(|pattern| !pattern.is_empty() && reader_covers_file(pattern, file))
            });
            (matches_ignore || matches_reader).then(|| Some(file.to_owned()))
        }
        _ => None,
    }
}

/// Deterministic, readable, valid rule id (`is_name`) for an exclusion.
fn exclusion_id(selector: &SelectorPath, file: Option<&str>) -> String {
    let point_prefix = if selector.point == DEFAULT_POINT {
        String::new()
    } else {
        format!("{}-", selector.point)
    };
    match file {
        None => format!("{point_prefix}ignore-stderr"),
        Some(file) if file.len() <= 48 && is_name(file) => {
            format!("{point_prefix}ignore-file-{file}")
        }
        Some(file) => format!("{point_prefix}ignore-file-{}", hashed_slug(file)),
    }
}

/// The same for a rule that checks only the type at `path`.
fn match_type_id(path: &SelectorPath) -> String {
    let text = path.render();
    let short = text
        .strip_prefix(DEFAULT_POINT)
        .and_then(|text| text.strip_prefix(":$."));
    match short {
        Some(short) if slugify(short) == short => format!("match-type-{short}"),
        _ => format!("match-type-{}", hashed_slug(&text)),
    }
}

fn hashed_slug(text: &str) -> String {
    let slug = slugify(text);
    let hash = &digest(text)[7..15];
    match slug.is_empty() {
        true => hash.to_owned(),
        false => format!("{slug}-{hash}"),
    }
}

/// `id`, with a number when `rules` has it already.
fn unused_id(id: &str, rules: &Map<String, Json>) -> String {
    if !rules.contains_key(id) {
        return id.to_owned();
    }
    (2..)
        .map(|n| format!("{id}-{n}"))
        .find(|candidate| !rules.contains_key(candidate))
        .expect("finite rule set cannot exhaust suffixes")
}

fn slugify(text: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in text.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || matches!(lower, '.' | '_') {
            slug.push(lower);
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 36 {
            break;
        }
    }
    let trimmed = slug.trim_matches(|c| matches!(c, '-' | '.'));
    trimmed.to_owned()
}

/// Build the next contract revision for `unit`: `active` with each of `additions` that it does
/// not make needless, and the waiting rules that did not fit. A new rule replaces overlapping
/// permissions of `active`, never a `must-change` or `new-requirement` rule.
fn build_candidate_contract(
    unit: &str,
    active: &Contract,
    additions: &[Addition],
) -> Result<(Contract, Vec<LeftOut>), ApiError> {
    let mut doc = if !active.is_implicit() {
        let mut parsed = stored_document(active)?;
        parsed["revision"] = json!(active.revision + 1);
        parsed
    } else {
        let mut rules = Map::new();
        for rule in &active.rules {
            rules.insert(
                rule.id.clone(),
                json!({
                    "category": rule.category.as_str(),
                    "selector": { "path": rule.path.render() },
                }),
            );
        }
        json!({
            "schema": ata_types::contract::SCHEMA,
            "unit": unit,
            "revision": 1,
            "compare": {
                "key_order": active.compare.key_order,
                "messages": active.compare.messages,
                "error_native": active.compare.error_native,
            },
            "rules": rules,
        })
    };

    let rules_map = doc["rules"].as_object_mut().ok_or_else(|| ApiError {
        code: ErrorCode::InvalidStateFile,
        message: "contract rules must be an object".into(),
    })?;
    // Proposed contracts repeat the active rules; those are not theirs.
    let active_rules = rules_map.clone();
    rules_map.retain(|id, _| active.rules.iter().any(|rule| rule.id == *id));
    let mut scenarios = Vec::new();
    let mut left_out = Vec::new();
    // The rules so far with their ids; only those of the active contract can be replaced.
    let mut kept: Vec<(String, &Rule, bool)> = active
        .rules
        .iter()
        .map(|rule| (rule.id.clone(), rule, true))
        .collect();
    for addition in additions {
        let is_there = |(rule, json): &(Rule, Json)| {
            kept.iter().any(|(_, old, _)| makes_needless(old, rule))
                || active_rules
                    .values()
                    .chain(rules_map.values())
                    .any(|known| known == json)
        };
        if addition.rules.iter().all(is_there) {
            continue;
        }
        let is_asked_for = addition.waits_in.is_none();
        let gives_way = |old: &Rule, is_active: bool, new: &Rule| {
            is_active && may_replace(new, is_asked_for, old)
        };
        // A rule that has to be there stays, so that the contract is refused with the reason.
        if let Some(proposal) = &addition.waits_in {
            let fits = addition.rules.iter().all(|(new, _)| {
                kept.iter().all(|(_, old, is_active)| {
                    !overlap(old, new) || gives_way(old, *is_active, new)
                })
            });
            if addition.is_unfit || !fits {
                left_out.extend(addition.rules.iter().map(|(rule, _)| LeftOut {
                    rule: shown_rule(rule),
                    proposal: proposal.clone(),
                }));
                continue;
            }
        }
        for (rule, json) in &addition.rules {
            kept.retain(|(id, old, is_active)| {
                let is_replaced = overlap(old, rule) && gives_way(old, *is_active, rule);
                if is_replaced {
                    rules_map.remove(id);
                }
                !is_replaced
            });
            let id = unused_id(&rule.id, rules_map);
            rules_map.insert(id.clone(), json.clone());
            kept.push((id, rule, false));
        }
        scenarios.extend(addition.scenario.clone());
    }
    if !scenarios.is_empty() {
        match doc.get_mut("new_requirement_scenarios") {
            Some(Json::Array(known)) => known.append(&mut scenarios),
            _ => doc["new_requirement_scenarios"] = Json::Array(scenarios),
        }
    }

    let contract = Contract::from_json(&doc).map_err(|err| ApiError {
        code: ErrorCode::InvalidRequest,
        message: format!("invalid generated contract: {err}"),
    })?;
    Ok((contract, left_out))
}

pub(crate) fn describe_items(items: &[String]) -> String {
    const MAX_NAMED: usize = 5;
    if items.len() <= MAX_NAMED {
        return items.join(", ");
    }
    let head: Vec<&str> = items.iter().take(MAX_NAMED).map(String::as_str).collect();
    format!("{} and {} more", head.join(", "), items.len() - MAX_NAMED)
}

#[derive(Default)]
struct VisibleBaseline {
    files: BTreeSet<String>,
    stderr_points: BTreeSet<String>,
    file_points: BTreeSet<String>,
}

/// Visible recorded observations' `changed_files` paths and observed point names declaring
/// `stderr` / `changed_files` for `unit`. Never inspects hidden or unspent sealed scenarios.
/// For a non-generated manifest whose unit has no recorded baseline yet, inspects its scenario
/// pool declarations so proposals target the unit's actual points and components.
fn visible_baseline_info(
    runtime: &mut Runtime,
    unit: &str,
    is_generated: bool,
) -> Result<VisibleBaseline, ApiError> {
    let shown = runtime.kernel.agent_inputs(UnitRequest {
        unit: unit.to_owned(),
    })?;
    if shown.undrawn {
        return Ok(VisibleBaseline::default());
    }
    if shown.scenarios.is_empty() {
        let mut info = VisibleBaseline::default();
        if !is_generated {
            let session = tool_session(
                &runtime.root,
                &runtime.workspace,
                &runtime.session.target,
                runtime.session.source.as_deref(),
            );
            if let Ok(pool) = runtime.tool.original(session).pool(unit.to_owned()) {
                for scenario in pool {
                    for decl in scenario.points() {
                        if decl.components.iter().any(|c| c == "stderr") {
                            info.stderr_points.insert(decl.name.clone());
                        }
                        if decl.components.iter().any(|c| c == "changed_files") {
                            info.file_points.insert(decl.name.clone());
                        }
                    }
                }
            }
        }
        return Ok(info);
    }
    let visible: BTreeSet<&str> = shown
        .scenarios
        .iter()
        .map(|scenario| scenario.scenario_id.as_str())
        .collect();
    let baseline = match runtime.kernel.baseline(UnitRequest {
        unit: unit.to_owned(),
    }) {
        Ok(set) => set,
        Err(err) if err.code == ErrorCode::NotRecorded => return Ok(VisibleBaseline::default()),
        Err(err) => return Err(err),
    };
    let mut info = VisibleBaseline::default();
    for record in &baseline.observations {
        if !visible.contains(record.scenario_id.as_str()) {
            continue;
        }
        if record.observation.values.contains_key("stderr") {
            info.stderr_points.insert(record.point.clone());
        }
        if record.observation.values.contains_key("changed_files") {
            info.file_points.insert(record.point.clone());
            collect_changed_files(record, &mut info.files);
        }
    }
    Ok(info)
}

impl Runtime {
    /// Propose a scenario-wide `excluded` rule for `stderr` on every point of `unit` that
    /// observes `stderr`, for both generated (`ata start`) and custom (`--manifest` / `--tool`)
    /// migrations.
    pub fn propose_ignore_stderr(
        &mut self,
        unit: &str,
        reason: &str,
    ) -> Result<ProposeResponse, ApiError> {
        let is_generated = self.is_generated();
        let baseline_info = visible_baseline_info(self, unit, is_generated)?;
        let mut stderr_points: Vec<String> = if is_generated {
            if baseline_info.stderr_points.is_empty() {
                vec![DEFAULT_POINT.to_owned()]
            } else {
                baseline_info.stderr_points.into_iter().collect()
            }
        } else {
            baseline_info.stderr_points.into_iter().collect()
        };
        if stderr_points.is_empty() && !is_generated {
            // Fallback for custom manifests with undrawn hidden inputs: inspect declared pool
            // points without touching hidden observations.
            let session = tool_session(
                &self.root,
                &self.workspace,
                &self.session.target,
                self.session.source.as_deref(),
            );
            if let Ok(pool) = self.tool.original(session).pool(unit.to_owned()) {
                let mut points = BTreeSet::new();
                for scenario in pool {
                    for decl in scenario.points() {
                        if decl.components.iter().any(|c| c == "stderr") {
                            points.insert(decl.name);
                        }
                    }
                }
                stderr_points = points.into_iter().collect();
            }
        }
        if stderr_points.is_empty() {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!("unit {unit:?} does not observe stderr at any point"),
            });
        }

        let contracts = Contracts::read(&mut self.kernel, unit)?;
        let active = &contracts.active;
        let needed: Vec<SelectorPath> = stderr_points
            .into_iter()
            .map(|point| stderr_selector(&point))
            .filter(|selector| !covers_exclusion(active, selector))
            .collect();
        if needed.is_empty() {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!(
                    "stderr is already excluded by the active contract for unit {unit:?}"
                ),
            });
        }

        let mut additions: Vec<Addition> = needed
            .into_iter()
            .map(|selector| Addition::excluded(selector, None))
            .collect();
        additions.extend(contracts.waiting_type_checks()?);
        let (candidate, left_out) = build_candidate_contract(unit, active, &additions)?;
        self.kernel.propose_contract(ProposeContractRequest {
            unit: unit.to_owned(),
            contract: candidate.to_canonical().to_owned(),
            reason: with_left_out(reason.to_owned(), &left_out),
        })
    }

    /// Synchronize saved `ata diff` options with `set-contract` proposals for `unit` during
    /// `ata start`. Opens at most one combined proposal when uncovered exclusions are needed,
    /// and never duplicates an already-waiting proposal.
    pub(crate) fn sync_start_proposals(
        &mut self,
        unit: &str,
        saved: &SavedDiff,
        explicit: &ExclusionOptions<'_>,
        trial_files: &BTreeSet<String>,
        is_generated: bool,
    ) -> Result<Option<OptionProposal>, ApiError> {
        if !saved.ignore_stderr && saved.ignore_files.is_empty() && saved.readers.is_empty() {
            return Ok(None);
        }
        let baseline_info = visible_baseline_info(self, unit, is_generated)?;
        let mut observed = trial_files.clone();
        observed.extend(baseline_info.files);

        let all_files = matched_files(&self.root, &saved.ignore_files, &saved.readers, &observed);
        let explicit_files = matched_files(
            &self.root,
            explicit.ignore_files,
            explicit.readers,
            &observed,
        );

        let stderr_point_list: Vec<String> = if is_generated {
            vec![DEFAULT_POINT.to_owned()]
        } else {
            baseline_info.stderr_points.into_iter().collect()
        };
        let file_point_list: Vec<String> = if is_generated {
            vec![DEFAULT_POINT.to_owned()]
        } else {
            baseline_info.file_points.into_iter().collect()
        };

        // Ordered deterministically by rendered selector path.
        let mut desired: BTreeMap<String, (SelectorPath, Option<String>, bool)> = BTreeMap::new();
        if saved.ignore_stderr {
            for point in &stderr_point_list {
                let selector = stderr_selector(point);
                desired.insert(selector.render(), (selector, None, explicit.ignore_stderr));
            }
        }
        for file in all_files {
            let is_explicit = explicit_files.contains(&file);
            for point in &file_point_list {
                let selector = changed_file_selector(point, &file);
                desired.insert(
                    selector.render(),
                    (selector, Some(file.clone()), is_explicit),
                );
            }
        }
        if desired.is_empty() {
            return Ok(None);
        }

        let contracts = Contracts::read(&mut self.kernel, unit)?;
        let Contracts {
            active,
            pending,
            rejected,
        } = &contracts;

        let mut needed: Vec<(SelectorPath, Option<String>)> = Vec::new();
        for (_, (selector, file, is_explicit)) in desired {
            if covers_exclusion(active, &selector) {
                continue;
            }
            let covered_pending = pending
                .iter()
                .any(|(_, contract)| covers_exclusion(contract, &selector));
            let was_rejected = rejected
                .iter()
                .any(|contract| covers_exclusion(contract, &selector));
            if !is_explicit && !covered_pending && was_rejected {
                continue;
            }
            needed.push((selector, file));
        }
        if needed.is_empty() {
            return Ok(None);
        }

        if let Some((existing, contract)) = pending.iter().rev().find(|(_, contract)| {
            needed
                .iter()
                .all(|(selector, _)| covers_exclusion(contract, selector))
        }) {
            let paths = needed.iter().map(|(s, _)| s.render()).collect();
            let rejected_before = self.kernel.last_rejected_proposal(unit)?;
            return Ok(Some(OptionProposal {
                unit: unit.to_owned(),
                proposal: existing.id.clone(),
                paths,
                match_type: added_paths(contract, active, Category::MatchType),
                opened: false,
                accepted_by: None,
                rejected_before,
                left_out: Vec::new(),
            }));
        }

        // Carry forward still-pending exclusions that match saved options so superseding a
        // pending proposal never drops paths previously seen in `ata diff`.
        let mut combined: BTreeMap<String, (SelectorPath, Option<String>)> = needed
            .iter()
            .map(|(selector, file)| (selector.render(), (selector.clone(), file.clone())))
            .collect();
        for (_, contract) in pending {
            for rule in &contract.rules {
                if rule.category == Category::Excluded
                    && rule.scenario.is_none()
                    && !covers_exclusion(active, &rule.path)
                    && let Some(file) = matches_saved_options(saved, &rule.path)
                {
                    combined
                        .entry(rule.path.render())
                        .or_insert_with(|| (rule.path.clone(), file));
                }
            }
        }
        let exclusions: Vec<(SelectorPath, Option<String>)> = combined.into_values().collect();
        let mut additions: Vec<Addition> = exclusions
            .iter()
            .map(|(selector, file)| Addition::excluded(selector.clone(), file.as_deref()))
            .collect();
        additions.extend(contracts.waiting_type_checks()?);
        let (candidate, left_out) = build_candidate_contract(unit, active, &additions)?;

        if let Some((existing, _)) = pending
            .iter()
            .rev()
            .find(|(_, contract)| contract.digest() == candidate.digest())
        {
            let paths = exclusions.iter().map(|(s, _)| s.render()).collect();
            let rejected_before = self.kernel.last_rejected_proposal(unit)?;
            return Ok(Some(OptionProposal {
                unit: unit.to_owned(),
                proposal: existing.id.clone(),
                paths,
                match_type: added_paths(&candidate, active, Category::MatchType),
                opened: false,
                accepted_by: None,
                rejected_before,
                left_out: Vec::new(),
            }));
        }

        let mut seen_items = BTreeSet::new();
        let mut items = Vec::new();
        for (_, file) in &exclusions {
            let label = file.clone().unwrap_or_else(|| "stderr".to_owned());
            if seen_items.insert(label.clone()) {
                items.push(label);
            }
        }
        let reason = format!(
            "Exclude {} from the final check (from ata start options)",
            describe_items(&items)
        );
        let proposed = self.kernel.propose_contract(ProposeContractRequest {
            unit: unit.to_owned(),
            contract: candidate.to_canonical().to_owned(),
            reason: with_left_out(reason, &left_out),
        })?;
        let accepted_by = proposed.decision.and_then(|decision| decision.mode);
        let paths = exclusions.iter().map(|(s, _)| s.render()).collect();
        Ok(Some(OptionProposal {
            unit: unit.to_owned(),
            proposal: proposed.proposal.id,
            paths,
            match_type: added_paths(&candidate, active, Category::MatchType),
            opened: true,
            accepted_by,
            rejected_before: proposed.rejected_before,
            left_out,
        }))
    }

    /// Propose to check only the type of the values at `paths`, which no rule covers yet, in one
    /// contract with the rules that wait for a decision and fit. The inner error says why no such
    /// contract can be proposed.
    pub(crate) fn propose_match_types(
        &mut self,
        unit: &str,
        paths: Vec<SelectorPath>,
    ) -> Result<Result<OptionProposal, String>, ApiError> {
        let contracts = Contracts::read(&mut self.kernel, unit)?;
        let active = &contracts.active;

        let refused: Vec<String> = paths
            .iter()
            .filter(|path| contracts.rejects_type_check(path))
            .map(SelectorPath::render)
            .collect();
        if !refused.is_empty() {
            return Ok(Err(format!(
                "You rejected a proposal to check only the type at {}, so ATA does not propose it again",
                describe_items(&refused)
            )));
        }
        // An approved rule stays, and a contract cannot hold both.
        let mut refused = Vec::new();
        let mut because = BTreeSet::new();
        for path in &paths {
            let new = scenario_wide(String::new(), Category::MatchType, path.clone());
            let rules = active.rules.iter();
            let mut stay = rules
                .filter(|old| overlap(old, &new) && !may_replace(&new, true, old))
                .peekable();
            if stay.peek().is_some() {
                refused.push(path.render());
                because.extend(stay.map(shown_rule));
            }
        }
        if !refused.is_empty() {
            let because: Vec<String> = because.into_iter().collect();
            return Ok(Err(format!(
                "ATA cannot propose to check only the type at {}, because the active contract has another rule there: {}",
                describe_items(&refused),
                describe_items(&because)
            )));
        }

        let items: Vec<String> = paths.iter().map(SelectorPath::render).collect();
        let reason = format!(
            "Check only the type at {}, because the value changes on every run of the original",
            describe_items(&items)
        );
        let mut additions: Vec<Addition> = paths.into_iter().map(Addition::match_type).collect();
        additions.extend(contracts.waiting()?);
        let (candidate, left_out) = build_candidate_contract(unit, active, &additions)?;
        let proposed = self.kernel.propose_contract(ProposeContractRequest {
            unit: unit.to_owned(),
            contract: candidate.to_canonical().to_owned(),
            reason: with_left_out(reason, &left_out),
        })?;
        Ok(Ok(OptionProposal {
            unit: unit.to_owned(),
            proposal: proposed.proposal.id,
            paths: added_paths(&candidate, active, Category::Excluded),
            match_type: added_paths(&candidate, active, Category::MatchType),
            opened: true,
            accepted_by: proposed.decision.and_then(|decision| decision.mode),
            rejected_before: proposed.rejected_before,
            left_out,
        }))
    }

    /// Check changed file paths observed during `ata diff` against *saved* `ignore_files` and
    /// `readers` (never CLI-only flags). Opens a new `set-contract` proposal when a newly seen
    /// matching path is not yet covered by the active contract or an undecided/rejected proposal.
    pub(crate) fn sync_diff_proposals(
        &mut self,
        unit: &str,
        saved: &SavedDiff,
        diff_files: &BTreeSet<String>,
    ) -> Result<Option<(OptionProposal, Vec<String>)>, ApiError> {
        if (saved.ignore_files.is_empty() && saved.readers.is_empty()) || diff_files.is_empty() {
            return Ok(None);
        }
        let matched = matched_observed_files(&saved.ignore_files, &saved.readers, diff_files);
        if matched.is_empty() {
            return Ok(None);
        }

        let contracts = Contracts::read(&mut self.kernel, unit)?;
        let Contracts {
            active,
            pending,
            rejected,
        } = &contracts;

        let mut new_files = Vec::new();
        let mut combined: BTreeMap<String, (SelectorPath, Option<String>)> = BTreeMap::new();
        for file in matched {
            let selector = changed_file_selector(DEFAULT_POINT, &file);
            if covers_exclusion(active, &selector)
                || pending
                    .iter()
                    .any(|(_, contract)| covers_exclusion(contract, &selector))
                || rejected
                    .iter()
                    .any(|contract| covers_exclusion(contract, &selector))
            {
                continue;
            }
            new_files.push(file.clone());
            combined.insert(selector.render(), (selector, Some(file)));
        }
        if new_files.is_empty() {
            return Ok(None);
        }

        // Preserve any still-pending exclusions matching saved options so the new proposal
        // supersedes them cleanly without dropping earlier pending rules.
        for (_, contract) in pending {
            for rule in &contract.rules {
                if rule.category == Category::Excluded
                    && rule.scenario.is_none()
                    && !covers_exclusion(active, &rule.path)
                    && let Some(file) = matches_saved_options(saved, &rule.path)
                {
                    combined
                        .entry(rule.path.render())
                        .or_insert_with(|| (rule.path.clone(), file));
                }
            }
        }

        let exclusions: Vec<(SelectorPath, Option<String>)> = combined.into_values().collect();
        let mut additions: Vec<Addition> = exclusions
            .iter()
            .map(|(selector, file)| Addition::excluded(selector.clone(), file.as_deref()))
            .collect();
        additions.extend(contracts.waiting_type_checks()?);
        let (candidate, left_out) = build_candidate_contract(unit, active, &additions)?;
        let reason = format!(
            "Exclude {} seen during ata diff (matched saved options)",
            describe_items(&new_files)
        );
        let proposed = self.kernel.propose_contract(ProposeContractRequest {
            unit: unit.to_owned(),
            contract: candidate.to_canonical().to_owned(),
            reason: with_left_out(reason, &left_out),
        })?;
        let accepted_by = proposed.decision.and_then(|decision| decision.mode);
        let paths = exclusions.iter().map(|(s, _)| s.render()).collect();
        Ok(Some((
            OptionProposal {
                unit: unit.to_owned(),
                proposal: proposed.proposal.id,
                paths,
                match_type: added_paths(&candidate, active, Category::MatchType),
                opened: true,
                accepted_by,
                rejected_before: proposed.rejected_before,
                left_out,
            },
            new_files,
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ata_types::contract::CompareSettings;

    use super::*;

    #[test]
    fn selectors_escape_special_paths_and_round_trip() {
        let stderr = stderr_selector("end");
        assert_eq!(stderr.render(), "end:$.stderr");
        assert_eq!(SelectorPath::parse(&stderr.render()).unwrap(), stderr);

        for path in [
            "changing.log",
            "logs/first.log",
            "weird \"quote\"\\slash.log",
            "space name/é.db",
            "brace}key.txt",
        ] {
            let selector = changed_file_selector("end", path);
            let rendered = selector.render();
            assert!(rendered.starts_with("end:$.changed_files{"), "{rendered}");
            assert_eq!(SelectorPath::parse(&rendered).unwrap(), selector, "{path}");
        }
    }

    #[test]
    fn rule_ids_are_valid_deterministic_and_collision_free() {
        let id1 = exclusion_id(&stderr_selector("end"), None);
        assert_eq!(id1, "ignore-stderr");
        assert!(is_name(&id1));
        let mut used = Map::new();
        used.insert(id1.clone(), Json::Null);
        let id1_dup = unused_id(&id1, &used);
        assert_eq!(id1_dup, "ignore-stderr-2");
        assert!(is_name(&id1_dup));

        let id = |file: &str| exclusion_id(&changed_file_selector("end", file), Some(file));
        assert_eq!(id("changing.log"), "ignore-file-changing.log");
        let (slash_id, dash_id) = (id("logs/a.log"), id("logs-a.log"));
        assert!(is_name(&slash_id) && is_name(&dash_id));
        assert_ne!(slash_id, dash_id);
        let sym_id = id("!!!");
        assert!(is_name(&sym_id), "{sym_id}");

        let id = |path: &str| match_type_id(&SelectorPath::parse(path).unwrap());
        assert_eq!(id("end:$.stdout"), "match-type-stdout");
        let ids = [
            id("end:$.result.ok{\"a b\"}"),
            id("end:$.result.ok{\"a-b\"}"),
            id("end:$.result.ok{\"\u{e9}\"}"),
            id("done:$.stdout"),
        ];
        assert!(ids.iter().all(|id| is_name(id)), "{ids:?}");
        assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
    }

    #[test]
    fn matching_handles_literal_files_folders_patterns_and_sqlite_companions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("logs")).unwrap();
        fs::write(root.join("existing.txt"), "").unwrap();

        let observed: BTreeSet<String> = [
            "logs/first.log",
            "cache/a.tmp",
            "data/app.db",
            "data/app.db-wal",
            "out.txt",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let ignore_files = vec!["changing.log".into(), "logs".into(), "cache".into()];
        let readers = vec![
            "*.db=sqlite3 {} .dump".into(),
            "missing.json=jq -S . {}".into(),
        ];
        let matched = matched_files(root, &ignore_files, &readers, &observed);
        let expected: BTreeSet<String> = [
            "changing.log",
            "logs/first.log",
            "cache/a.tmp",
            "data/app.db",
            "data/app.db-wal",
            "missing.json",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(matched, expected);
        // Folder names themselves are not added when on disk or with observed children.
        assert!(!matched.contains("logs"));
        assert!(!matched.contains("cache"));
    }

    #[test]
    fn candidate_contract_preserves_existing_settings_rules_and_metadata() {
        let base = Contract::from_json(&json!({
            "schema": ata_types::contract::SCHEMA,
            "unit": "main",
            "revision": 2,
            "x-note": "keep-me",
            "compare": {
                "key_order": false,
                "messages": true,
                "error_native": false,
            },
            "rules": {
                "keep-stderr": {
                    "category": "excluded",
                    "selector": { "path": "end:$.stderr" },
                },
                "allow-log": {
                    "category": "may-differ",
                    "selector": { "path": "end:$.changed_files{\"changing.log\"}" },
                },
            },
        }))
        .unwrap();

        let file = |file: &str| Addition::excluded(changed_file_selector("end", file), Some(file));
        let exclusions = [
            Addition::excluded(stderr_selector("end"), None),
            file("changing.log"),
            file("logs/a.log"),
        ];
        let (next, _) = build_candidate_contract("main", &base, &exclusions).unwrap();
        assert_eq!(next.revision, 3);
        assert_eq!(
            next.compare,
            CompareSettings {
                key_order: false,
                messages: true,
                error_native: false,
            }
        );
        assert!(next.to_canonical().contains("\"x-note\":\"keep-me\""));
        // Existing excluded rule kept once; overlapping may-differ replaced by excluded; new file added.
        assert_eq!(next.rules.len(), 3);
        assert!(covers_exclusion(&next, &stderr_selector("end")));
        assert!(covers_exclusion(
            &next,
            &changed_file_selector("end", "changing.log")
        ));
        assert!(covers_exclusion(
            &next,
            &changed_file_selector("end", "logs/a.log")
        ));

        // Implicit contract with tool-default may-differ also works cleanly.
        let implicit = Contract::implicit_with_rules(
            "main",
            CompareSettings {
                key_order: true,
                messages: false,
                error_native: true,
            },
            vec![Rule::may_differ("tool-stderr", stderr_selector("end"))],
        );
        let stderr = [Addition::excluded(stderr_selector("end"), None)];
        let (rev1, _) = build_candidate_contract("main", &implicit, &stderr).unwrap();
        assert_eq!(rev1.revision, 1);
        assert_eq!(rev1.rules.len(), 1);
        assert_eq!(rev1.rules[0].category, Category::Excluded);
        assert!(!rev1.compare.messages);
    }
}
