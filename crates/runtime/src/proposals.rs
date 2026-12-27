//! Contract proposals for saved `ata diff` options (`--ignore-file`, `--read-with`,
//! `--ignore-stderr`): builds one combined `set-contract` proposal per unit without duplicates.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use ata_types::{
    api::{
        AgentKernelApi as _, ApiError, ErrorCode, KernelApi as _, ProposeContractRequest,
        ProposeResponse, UnitRequest,
    },
    contract::{Category, Contract, Path as SelectorPath, Segment},
    decisions::DecisionMode,
    json::{
        digest, parse_strict,
        serde_json::{Map, json},
    },
    scenario::{PointObservation, is_name},
    sides::OriginalSide as _,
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

/// A `set-contract` proposal opened or waiting for saved `ata diff` options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionProposal {
    /// Unit the proposal belongs to.
    pub unit: String,
    /// Proposal id (`p-<n>`).
    pub proposal: String,
    /// Selector paths covered by this proposal for the saved options.
    pub paths: Vec<String>,
    /// Whether this call opened the proposal (`false` if an undecided one already covered it).
    pub opened: bool,
    /// Decision mode that accepted the proposal at once, without the user (`None` if waiting).
    pub accepted_by: Option<DecisionMode>,
    /// Proposal of the unit that the user rejected last, so no decision mode accepted this one.
    pub rejected_before: Option<String>,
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

/// Whether `contract` already has a scenario-wide `excluded` rule covering `target`.
fn covers_exclusion(contract: &Contract, target: &SelectorPath) -> bool {
    contract.rules.iter().any(|rule| {
        rule.category == Category::Excluded && rule.scenario.is_none() && rule.path.covers(target)
    })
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

/// Deterministic, readable, valid rule id (`is_name`) that does not collide with `used`.
fn rule_id_for(selector: &SelectorPath, file: Option<&str>, used: &BTreeSet<String>) -> String {
    let point_prefix = if selector.point == DEFAULT_POINT {
        String::new()
    } else {
        format!("{}-", selector.point)
    };
    let base = match file {
        None => format!("{point_prefix}ignore-stderr"),
        Some(file) => {
            if file.len() <= 48 && is_name(file) {
                format!("{point_prefix}ignore-file-{file}")
            } else {
                let slug = slugify(file);
                let hash = &digest(file)[7..15];
                if slug.is_empty() {
                    format!("{point_prefix}ignore-file-{hash}")
                } else {
                    format!("{point_prefix}ignore-file-{slug}-{hash}")
                }
            }
        }
    };
    if !used.contains(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|candidate| !used.contains(candidate))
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

/// Build the next contract revision for `unit`, preserving `active` and adding scenario-wide
/// `excluded` rules for each selector in `exclusions` not already covered by `active`.
fn build_candidate_contract(
    unit: &str,
    active: &Contract,
    exclusions: &[(SelectorPath, Option<String>)],
) -> Result<Contract, ApiError> {
    let mut doc = if !active.is_implicit() {
        let mut parsed = parse_strict(active.to_canonical()).map_err(|err| ApiError {
            code: ErrorCode::InvalidStateFile,
            message: format!("stored contract cannot be parsed: {err}"),
        })?;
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
    let mut used: BTreeSet<String> = rules_map.keys().cloned().collect();

    for (selector, file) in exclusions {
        if covers_exclusion(active, selector) {
            continue;
        }
        // Replace overlapping narrower exclusions or may-differ permissions so the new
        // scenario-wide exclusion stays valid; never drop must-change or new-requirement rules.
        let replaced: Vec<String> = active
            .rules
            .iter()
            .filter(|existing| {
                matches!(existing.category, Category::Excluded | Category::MayDiffer)
                    && (selector.covers(&existing.path) || existing.path.covers(selector))
            })
            .map(|existing| existing.id.clone())
            .collect();
        for id in replaced {
            rules_map.remove(&id);
            used.remove(&id);
        }
        let id = rule_id_for(selector, file.as_deref(), &used);
        used.insert(id.clone());
        rules_map.insert(
            id,
            json!({
                "category": "excluded",
                "selector": { "path": selector.render() },
            }),
        );
    }

    Contract::from_json(&doc).map_err(|err| ApiError {
        code: ErrorCode::InvalidRequest,
        message: format!("invalid generated contract: {err}"),
    })
}

fn describe_items(items: &[String]) -> String {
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

        let active = self.kernel.active_contract(unit)?;
        let needed: Vec<(SelectorPath, Option<String>)> = stderr_points
            .into_iter()
            .map(|point| (stderr_selector(&point), None))
            .filter(|(selector, _)| !covers_exclusion(&active, selector))
            .collect();
        if needed.is_empty() {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!(
                    "stderr is already excluded by the active contract for unit {unit:?}"
                ),
            });
        }

        let candidate = build_candidate_contract(unit, &active, &needed)?;
        self.kernel.propose_contract(ProposeContractRequest {
            unit: unit.to_owned(),
            contract: candidate.to_canonical().to_owned(),
            reason: reason.to_owned(),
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

        let active = self.kernel.active_contract(unit)?;
        let pending = self.kernel.pending_contract_proposals(unit)?;
        let rejected = self.kernel.rejected_contract_proposals(unit)?;

        let mut needed: Vec<(SelectorPath, Option<String>)> = Vec::new();
        for (_, (selector, file, is_explicit)) in desired {
            if covers_exclusion(&active, &selector) {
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

        if let Some((existing, _)) = pending.iter().rev().find(|(_, contract)| {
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
                opened: false,
                accepted_by: None,
                rejected_before,
            }));
        }

        // Carry forward still-pending exclusions that match saved options so superseding a
        // pending proposal never drops paths previously seen in `ata diff`.
        let mut combined: BTreeMap<String, (SelectorPath, Option<String>)> = needed
            .iter()
            .map(|(selector, file)| (selector.render(), (selector.clone(), file.clone())))
            .collect();
        for (_, contract) in &pending {
            for rule in &contract.rules {
                if rule.category == Category::Excluded
                    && rule.scenario.is_none()
                    && !covers_exclusion(&active, &rule.path)
                    && let Some(file) = matches_saved_options(saved, &rule.path)
                {
                    combined
                        .entry(rule.path.render())
                        .or_insert_with(|| (rule.path.clone(), file));
                }
            }
        }
        let exclusions: Vec<(SelectorPath, Option<String>)> = combined.into_values().collect();
        let candidate = build_candidate_contract(unit, &active, &exclusions)?;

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
                opened: false,
                accepted_by: None,
                rejected_before,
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
            reason,
        })?;
        let accepted_by = proposed.decision.and_then(|decision| decision.mode);
        let paths = exclusions.iter().map(|(s, _)| s.render()).collect();
        Ok(Some(OptionProposal {
            unit: unit.to_owned(),
            proposal: proposed.proposal.id,
            paths,
            opened: true,
            accepted_by,
            rejected_before: proposed.rejected_before,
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

        let active = self.kernel.active_contract(unit)?;
        let pending = self.kernel.pending_contract_proposals(unit)?;
        let rejected = self.kernel.rejected_contract_proposals(unit)?;

        let mut new_files = Vec::new();
        let mut combined: BTreeMap<String, (SelectorPath, Option<String>)> = BTreeMap::new();
        for file in matched {
            let selector = changed_file_selector(DEFAULT_POINT, &file);
            if covers_exclusion(&active, &selector)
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
        for (_, contract) in &pending {
            for rule in &contract.rules {
                if rule.category == Category::Excluded
                    && rule.scenario.is_none()
                    && !covers_exclusion(&active, &rule.path)
                    && let Some(file) = matches_saved_options(saved, &rule.path)
                {
                    combined
                        .entry(rule.path.render())
                        .or_insert_with(|| (rule.path.clone(), file));
                }
            }
        }

        let exclusions: Vec<(SelectorPath, Option<String>)> = combined.into_values().collect();
        let candidate = build_candidate_contract(unit, &active, &exclusions)?;
        let reason = format!(
            "Exclude {} seen during ata diff (matched saved options)",
            describe_items(&new_files)
        );
        let proposed = self.kernel.propose_contract(ProposeContractRequest {
            unit: unit.to_owned(),
            contract: candidate.to_canonical().to_owned(),
            reason,
        })?;
        let accepted_by = proposed.decision.and_then(|decision| decision.mode);
        let paths = exclusions.iter().map(|(s, _)| s.render()).collect();
        Ok(Some((
            OptionProposal {
                unit: unit.to_owned(),
                proposal: proposed.proposal.id,
                paths,
                opened: true,
                accepted_by,
                rejected_before: proposed.rejected_before,
            },
            new_files,
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ata_types::contract::{CompareSettings, Rule};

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
        let mut used = BTreeSet::new();
        let stderr = stderr_selector("end");
        let id1 = rule_id_for(&stderr, None, &used);
        assert_eq!(id1, "ignore-stderr");
        assert!(is_name(&id1));
        used.insert(id1.clone());
        let id1_dup = rule_id_for(&stderr, None, &used);
        assert_eq!(id1_dup, "ignore-stderr-2");
        assert!(is_name(&id1_dup));

        let plain = changed_file_selector("end", "changing.log");
        assert_eq!(
            rule_id_for(&plain, Some("changing.log"), &used),
            "ignore-file-changing.log"
        );

        let slash = changed_file_selector("end", "logs/a.log");
        let dash = changed_file_selector("end", "logs-a.log");
        let slash_id = rule_id_for(&slash, Some("logs/a.log"), &used);
        let dash_id = rule_id_for(&dash, Some("logs-a.log"), &used);
        assert!(is_name(&slash_id) && is_name(&dash_id));
        assert_ne!(slash_id, dash_id);

        let symbols = changed_file_selector("end", "!!!");
        let sym_id = rule_id_for(&symbols, Some("!!!"), &used);
        assert!(is_name(&sym_id), "{sym_id}");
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

        let exclusions = vec![
            (stderr_selector("end"), None),
            (
                changed_file_selector("end", "changing.log"),
                Some("changing.log".into()),
            ),
            (
                changed_file_selector("end", "logs/a.log"),
                Some("logs/a.log".into()),
            ),
        ];
        let next = build_candidate_contract("main", &base, &exclusions).unwrap();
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
        let rev1 =
            build_candidate_contract("main", &implicit, &[(stderr_selector("end"), None)]).unwrap();
        assert_eq!(rev1.revision, 1);
        assert_eq!(rev1.rules.len(), 1);
        assert_eq!(rev1.rules[0].category, Category::Excluded);
        assert!(!rev1.compare.messages);
    }
}
