//! The tool-use log in `.ata/work/tools.jsonl`: which daily commands ran and how they ended, and its
//! summary for the final report. It is a working record that nobody protects, and no evidence.

use std::{collections::BTreeMap, fs, path::Path};

use ata_host::store::FsStore;
use ata_types::{
    api::ApiError,
    json::{
        canonical_json, parse_strict,
        serde_json::{Value as Json, json},
    },
    state::Store as _,
};

use crate::{
    Runtime, RuntimeConfig, open::store_for, snapshot::active_snapshot_manifest, work::SavedDiff,
};

const LOG: &str = "tools.jsonl";

/// A command that is logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LoggedCommand {
    /// `ata` alone.
    Status,
    /// `ata start`.
    Start,
    /// `ata add`.
    Add,
    /// `ata diff`.
    Diff,
    /// `ata inputs`.
    Inputs,
    /// `ata --final`.
    Final,
}

impl LoggedCommand {
    const ALL: [Self; 6] = [
        Self::Status,
        Self::Start,
        Self::Add,
        Self::Diff,
        Self::Inputs,
        Self::Final,
    ];

    /// The command as it is typed and written to the log.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Status => "ata",
            Self::Start => "ata start",
            Self::Add => "ata add",
            Self::Diff => "ata diff",
            Self::Inputs => "ata inputs",
            Self::Final => "ata --final",
        }
    }
}

/// How a logged command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Outcome {
    /// It did what it is for, and a comparison found nothing.
    Ok,
    /// A comparison or the final check found something to fix.
    Failed,
    /// Only a decision of the person is missing.
    Waiting,
    /// It ended, but something is left to do or could not be checked.
    Incomplete,
    /// It stopped with an error.
    Error,
}

impl Outcome {
    /// The word in the log.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Waiting => "waiting",
            Self::Incomplete => "incomplete",
            Self::Error => "error",
        }
    }
}

/// What the final report says about the tools that were used.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolUse {
    /// How often each command ran, in the order of [`LoggedCommand`].
    pub commands: Vec<CommandUse>,
    /// What came after each failed final check, oldest first.
    pub after_failed_checks: Vec<AfterFailedCheck>,
    /// What may have been written for this migration. ATA cannot know by whom, so the report says
    /// "added to this project".
    pub added: Vec<AddedTool>,
}

/// How often one command ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandUse {
    /// The command.
    pub command: LoggedCommand,
    /// How often it ran, with every outcome.
    pub runs: u64,
    /// How often it ended with [`Outcome::Failed`].
    pub failed: u64,
    /// How often it ended with [`Outcome::Error`].
    pub errors: u64,
}

/// What came after one failed final check, until the next one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterFailedCheck {
    /// When the check ended.
    pub at: String,
    /// The unit, when the check was for one.
    pub unit: Option<String>,
    /// The commands that followed, each with how often it ran.
    pub then: Vec<(LoggedCommand, u64)>,
}

/// A program that was added to the project for this migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedTool {
    /// What it is.
    pub kind: AddedKind,
    /// The command line of a generator, or the name of a checker or driver in the manifest.
    pub name: String,
}

/// The kinds of [`AddedTool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddedKind {
    /// A generator that `ata add` saved.
    Generator,
    /// A checker that the manifest binds as files.
    Checker,
    /// A driver that the manifest binds as files.
    Driver,
}

impl AddedKind {
    /// Wire and display label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Generator => "generator",
            Self::Checker => "checker",
            Self::Driver => "driver",
        }
    }
}

/// Add one line for a finished command. Does nothing where no migration is set up. `unit` is a unit
/// that ATA found, never text that was typed.
pub fn record(
    project: &Path,
    config: &RuntimeConfig,
    command: LoggedCommand,
    unit: Option<&str>,
    outcome: Outcome,
) -> Result<(), ApiError> {
    let store = store_for(project.to_path_buf(), config);
    if store.peek_session()?.is_none() {
        return Ok(());
    }
    let line = json!({
        "at": format!("{:.0}", jiff::Timestamp::now()),
        "command": command.as_str(),
        "unit": unit,
        "outcome": outcome.as_str(),
    });
    let mut line = canonical_json(&line).map_err(crate::storage_failure)?;
    line.push('\n');
    store.append_work(LOG, &line)
}

impl Runtime {
    /// What the report says about the tools that were used for `units`; `None` when nothing is
    /// known. A log that cannot be read holds nothing.
    pub(crate) fn tool_use(&mut self, units: &[String]) -> Option<ToolUse> {
        let store = store_for(self.root.clone(), &self.config);
        let log = store.read_work(LOG).ok().flatten().unwrap_or_default();
        let mut tool_use = summary(&log, units);
        tool_use.added = self.added_tools(&store, units);
        (tool_use != ToolUse::default()).then_some(tool_use)
    }

    /// The saved generators, and the checkers and drivers that a manifest of this project binds as
    /// files. What cannot be read is left out: the report must not fail for it.
    fn added_tools(&self, store: &FsStore, units: &[String]) -> Vec<AddedTool> {
        let mut added = Vec::new();
        let mut add = |kind, name: &str| {
            let tool = AddedTool {
                kind,
                name: name.to_owned(),
            };
            if !added.contains(&tool) {
                added.push(tool);
            }
        };
        if let Ok(Some(saved)) = SavedDiff::read(store) {
            let generators = units.iter().filter_map(|unit| saved.generators.get(unit));
            for line in generators.flatten() {
                add(AddedKind::Generator, line);
            }
        }
        // An installed tool was not written for this project.
        let Some(path) = &self.session.manifest else {
            return added;
        };
        let manifest = active_snapshot_manifest(store).ok().flatten().or_else(|| {
            let text = fs::read_to_string(self.root.join(path)).ok()?;
            parse_strict(&text).ok()
        });
        let Some(manifest) = manifest else {
            return added;
        };
        let binds_files =
            |entry: &Json| matches!(entry["files"].as_array(), Some(files) if !files.is_empty());
        let target = &manifest["targets"][&self.session.target];
        let sources = manifest["sources"].as_object().into_iter().flatten();
        let sources = sources.map(|(_, source)| &source["driver"]);
        for driver in sources.chain([&target["driver"]]) {
            if let Some(name) = driver["name"].as_str().filter(|_| binds_files(driver)) {
                add(AddedKind::Driver, name);
            }
        }
        for (name, checker) in target["checkers"].as_object().into_iter().flatten() {
            if binds_files(checker) {
                add(AddedKind::Checker, name);
            }
        }
        added
    }
}

/// Count the lines of `log` that are for `units` or for no single unit. A line that is not one of
/// ATA is skipped.
fn summary(log: &str, units: &[String]) -> ToolUse {
    let mut commands = BTreeMap::new();
    let mut after_failed_checks: Vec<AfterFailedCheck> = Vec::new();
    let mut then = BTreeMap::new();
    let close = |checks: &mut Vec<AfterFailedCheck>, then: &mut BTreeMap<_, _>| {
        if let Some(check) = checks.last_mut() {
            check.then = std::mem::take(then).into_iter().collect();
        }
    };
    for line in log.lines() {
        let Ok(line) = parse_strict(line) else {
            continue;
        };
        let command = LoggedCommand::ALL
            .into_iter()
            .find(|command| line["command"] == command.as_str());
        let (Some(command), Some(at), Some(outcome)) =
            (command, line["at"].as_str(), line["outcome"].as_str())
        else {
            continue;
        };
        let unit = line["unit"].as_str();
        if unit.is_some_and(|unit| !units.iter().any(|wanted| wanted == unit)) {
            continue;
        }
        let entry = commands.entry(command).or_insert(CommandUse {
            command,
            runs: 0,
            failed: 0,
            errors: 0,
        });
        entry.runs += 1;
        entry.failed += u64::from(outcome == Outcome::Failed.as_str());
        entry.errors += u64::from(outcome == Outcome::Error.as_str());
        if command == LoggedCommand::Final && outcome == Outcome::Failed.as_str() {
            close(&mut after_failed_checks, &mut then);
            // What ran before the first failed check came after none.
            then.clear();
            after_failed_checks.push(AfterFailedCheck {
                at: at.to_owned(),
                unit: unit.map(str::to_owned),
                then: Vec::new(),
            });
        } else if !after_failed_checks.is_empty() {
            *then.entry(command).or_insert(0) += 1;
        }
    }
    close(&mut after_failed_checks, &mut then);
    ToolUse {
        commands: commands.into_values().collect(),
        after_failed_checks,
        added: Vec::new(),
    }
}

/// The member `tool_use` of a final report.
pub(crate) fn to_json(tool_use: &ToolUse) -> Json {
    let commands = tool_use.commands.iter().map(|entry| {
        json!({
            "command": entry.command.as_str(),
            "runs": entry.runs,
            "failed": entry.failed,
            "errors": entry.errors,
        })
    });
    let after = tool_use.after_failed_checks.iter().map(|entry| {
        let then = entry.then.iter();
        let then = then.map(|(command, runs)| json!({"command": command.as_str(), "runs": runs}));
        json!({
            "at": entry.at,
            "unit": entry.unit,
            "then": then.collect::<Vec<_>>(),
        })
    });
    let added = tool_use.added.iter();
    let added = added.map(|tool| json!({ "kind": tool.kind.as_str(), "name": tool.name }));
    json!({
        "protected": false,
        "commands": commands.collect::<Vec<_>>(),
        "after_failed_checks": after.collect::<Vec<_>>(),
        "added": added.collect::<Vec<_>>(),
    })
}
