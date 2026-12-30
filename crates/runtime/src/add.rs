//! `ata add`: record more inputs of a migration, or save a program that prints inputs for
//! `ata diff` and `ata --final`.

use std::{path::PathBuf, slice};

use ata_host::SourceDriverInfo;
use ata_types::{
    api::{
        AgentAddedInputs, AgentKernelApi, ApiError, KernelApi, StatusRequest, UnitRequest,
        UnitStatus,
    },
    state::Store as _,
};

use crate::{
    RuntimeConfig,
    channel::daily,
    diff::{check_generator, invalid},
    generator::generator_identity,
    open::{open, project_root, store_for},
    proposals::OptionProposal,
    start::{DEFAULT_TIMEOUT_SECONDS, Inputs, MARKS_DROPPED, nothing_set_up},
    unshared,
    work::{NOT_SAVED, SavedDiff},
};

/// What to add to a migration.
#[derive(Debug)]
pub struct AddRequest {
    /// The part it is for; `None` for the only one.
    pub part: Option<String>,
    /// What to add.
    pub what: Added,
    /// The files that the inputs were read from.
    pub files: Vec<PathBuf>,
}

/// What `ata add` takes.
#[derive(Debug)]
pub enum Added {
    /// Lines that hold one input each: as for `ata diff`, or a scenario body.
    Inputs(String),
    /// The command line of a program that prints such lines.
    Generator(String),
    /// The command line of a saved generator that must no longer run.
    RemovedGenerator(String),
}

/// What `ata add` did.
#[derive(Debug)]
pub struct AddReport {
    /// The part it was added to.
    pub part: String,
    /// How many inputs are new and how many were known; `None` for a generator.
    pub inputs: Option<AgentAddedInputs>,
    /// Whether the generator was removed instead of saved.
    pub removed: bool,
    /// How many of the given inputs were given more than once.
    pub repeated: usize,
    /// Contract proposals opened for values that change on every run.
    pub proposals: Vec<OptionProposal>,
    /// What to know, in whole sentences.
    pub notes: Vec<String>,
    /// What to do next.
    pub next: String,
}

/// Resolved migration context for `ata add --record`.
#[derive(Debug, Clone)]
pub struct RecordTarget {
    /// Canonical project root.
    pub root: PathBuf,
    /// Selected unit name.
    pub part: String,
    /// Whether the session uses a generated `--old`/`--new` CLI manifest.
    pub is_generated: bool,
    /// Saved `--old` command line (present when `is_generated` is true).
    pub old_command: Option<String>,
    /// Resolved original-side driver configuration from the manifest.
    pub driver: SourceDriverInfo,
}

/// Inspect the project's migration session and return the resolved unit and original-side driver
/// information needed by `ata add --record`.
pub fn inspect_record_target(
    project: PathBuf,
    part: Option<String>,
    config: RuntimeConfig,
) -> Result<RecordTarget, ApiError> {
    let root = project_root(project)?;
    let store = store_for(root.clone(), &config);
    if store.peek_session()?.is_none() {
        return Err(nothing_set_up());
    }
    let mut runtime = daily(open(root, config)?);
    let units = runtime.kernel.status(StatusRequest { unit: None })?.units;
    let names: Vec<_> = units.iter().map(|entry| entry.unit.as_str()).collect();
    let entry = &units[choose(&names, part.as_deref(), "with --part")?];
    let unit = entry.unit.clone();
    let is_generated = runtime.is_generated();
    let old_command = if is_generated {
        Some(SavedDiff::load(&store, &runtime.root)?.0.old)
    } else {
        None
    };
    let driver = runtime
        .tool
        .source_driver_info(&entry.source, &runtime.root)
        .map_err(|err| invalid(format!("cannot inspect original driver: {}", err.message)))?;
    Ok(RecordTarget {
        root: runtime.root,
        part: unit,
        is_generated,
        old_command,
        driver,
    })
}

/// Add inputs or a generator to the migration in `project`. Whatever can be checked is checked
/// before the old program runs.
pub fn add(
    project: PathBuf,
    request: AddRequest,
    config: RuntimeConfig,
) -> Result<AddReport, ApiError> {
    let root = project_root(project)?;
    let store = store_for(root.clone(), &config);
    if store.peek_session()?.is_none() {
        return Err(nothing_set_up());
    }
    let mut runtime = daily(open(root, config)?);
    let units = runtime.kernel.status(StatusRequest { unit: None })?.units;
    let names: Vec<_> = units.iter().map(|entry| entry.unit.as_str()).collect();
    let entry = &units[choose(&names, request.part.as_deref(), "with --part")?];
    let part = entry.unit.clone();
    let is_generated = runtime.is_generated();
    let mut notes = Vec::new();

    let text = match request.what {
        Added::Inputs(text) => text,
        Added::Generator(line) => {
            check_generator(&line, &runtime.root)?;
            generator_identity(&line, &runtime.root)?;
            let mut saved = if is_generated {
                let (saved, is_rebuilt) = SavedDiff::load(&store, &runtime.root)?;
                notes.extend(is_rebuilt.then(|| NOT_SAVED.to_owned()));
                saved
            } else {
                SavedDiff::read(&store)?.unwrap_or_else(|| SavedDiff {
                    timeout_seconds: DEFAULT_TIMEOUT_SECONDS.into(),
                    ..SavedDiff::default()
                })
            };
            let generators = saved.generators.entry(part.clone()).or_default();
            if !generators.contains(&line) {
                generators.push(line);
                saved.write(&store)?;
            }
            let next = match is_generated {
                true => "ata diff".into(),
                false => format!("ata --final {part}"),
            };
            return Ok(AddReport {
                part,
                inputs: None,
                removed: false,
                repeated: 0,
                proposals: Vec::new(),
                notes,
                next,
            });
        }
        Added::RemovedGenerator(line) => {
            let mut saved = SavedDiff::read(&store)?.unwrap_or_else(|| SavedDiff {
                timeout_seconds: DEFAULT_TIMEOUT_SECONDS.into(),
                ..SavedDiff::default()
            });
            let generators = saved.generators.entry(part.clone()).or_default();
            let Some(index) = generators.iter().position(|known| *known == line) else {
                return Err(invalid(match generators.is_empty() {
                    true => format!("no generator is saved for {part}"),
                    false => format!(
                        "{line} is not a saved generator of {part}. Saved: {}",
                        generators.join("; ")
                    ),
                }));
            };
            generators.remove(index);
            if generators.is_empty() {
                saved.generators.remove(&part);
            }
            saved.write(&store)?;
            let next = match is_generated {
                true => "ata diff".into(),
                false => format!("ata --final {part}"),
            };
            return Ok(AddReport {
                part,
                inputs: None,
                removed: true,
                repeated: 0,
                proposals: Vec::new(),
                notes,
                next,
            });
        }
    };

    let inputs = Inputs::new(Vec::new(), Some(&text))?;
    if !is_generated && !inputs.plain.is_empty() {
        return Err(bodies_only());
    }
    let saved = match inputs.marks.is_empty() {
        true => None,
        false => Some(SavedDiff::load(&store, &runtime.root)?),
    };
    let is_first = entry.status == UnitStatus::Discovered;
    if !is_first {
        runtime.require_same_original(entry)?;
    }
    // Only the new inputs run, so an error of the old program tells of no hidden one.
    let given = Some(inputs.scenarios.as_slice());
    let units = slice::from_ref(&part);
    let added = runtime.record_changing(units, given, Vec::new(), |runtime| {
        runtime.kernel.add_inputs(inputs.request(&part))
    });
    let (mut added, proposals) = added.map_err(|err| inputs.explained(err))?;
    notes.extend(proposals.iter().filter_map(OptionProposal::type_note));
    if let Some((mut saved, is_rebuilt)) = saved {
        saved.marks.extend(inputs.marks);
        let unit = part.clone();
        let shown = runtime.kernel.agent_inputs(UnitRequest { unit })?;
        if saved.keep_shown(&shown) && shown.undrawn {
            notes.push(MARKS_DROPPED.into());
        }
        saved.write(&store)?;
        notes.extend(is_rebuilt.then(|| NOT_SAVED.to_owned()));
    }
    if is_generated {
        unshared::keep_inputs(&runtime.root, &store, &request.files)?;
    }
    Ok(AddReport {
        inputs: added.units.pop().map(|entry| AgentAddedInputs {
            unit: entry.unit,
            added: entry.added,
            known: entry.known,
        }),
        removed: false,
        repeated: inputs.repeated,
        proposals,
        notes,
        next: match is_generated {
            true => "ata diff".into(),
            false => format!("ata diff {part}"),
        },
        part,
    })
}

/// The index in `names` of the part that is meant: the named one, or the only one. `how` says how
/// to name one.
pub(crate) fn choose(names: &[&str], part: Option<&str>, how: &str) -> Result<usize, ApiError> {
    match (part, names) {
        (_, []) => Err(invalid(
            "this migration has no parts yet; run ata start first",
        )),
        (None, [_]) => Ok(0),
        (None, _) => Err(invalid(format!(
            "this migration has several parts; name one {how}: {}",
            names.join(", ")
        ))),
        (Some(part), _) => names.iter().position(|name| *name == part).ok_or_else(|| {
            invalid(format!(
                "there is no part {part:?} here, only {}",
                names.join(", ")
            ))
        }),
    }
}

/// Said when an args line is given to a migration whose driver ATA does not know.
pub(crate) fn bodies_only() -> ApiError {
    invalid(
        "this migration has a manifest that ATA did not write, so ATA cannot know how its driver takes args and stdin. Write each input as a scenario body; ata add --help shows some",
    )
}
