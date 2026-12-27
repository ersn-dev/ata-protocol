//! `ata add`: record more inputs of a migration, or save a program that prints inputs for
//! `ata diff`.

use std::path::PathBuf;

use ata_types::{
    api::{
        AddInputsRequest, AgentAddedInputs, AgentKernelApi, ApiError, KernelApi, StatusEntry,
        StatusRequest, UnitInputs, UnitRequest, UnitStatus,
    },
    json::parse_strict,
    scenario::Scenario,
    state::Store as _,
};

use crate::{
    RuntimeConfig,
    channel::daily,
    diff::{check_generator, invalid, read_input},
    open::{open, project_root, store_for},
    start::{Inputs, MARKS_DROPPED, nothing_set_up},
    work::{NOT_SAVED, SavedDiff},
};

/// What to add to a migration.
#[derive(Debug)]
pub struct AddRequest {
    /// The part it is for; `None` for the only one.
    pub part: Option<String>,
    /// What to add.
    pub what: Added,
}

/// What `ata add` takes.
#[derive(Debug)]
pub enum Added {
    /// Lines that hold one input each: as for `ata diff`, or a scenario body.
    Inputs(String),
    /// The command line of a program that prints such lines.
    Generator(String),
    /// The command line of a saved generator that `ata diff` must no longer run.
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
    /// What to know, in whole sentences.
    pub notes: Vec<String>,
    /// What to do next.
    pub next: String,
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
    let entry = choose(&units, request.part.as_deref())?;
    let part = entry.unit.clone();
    let is_generated = runtime.is_generated();
    let mut notes = Vec::new();

    let text = match request.what {
        Added::Inputs(text) => text,
        Added::Generator(line) => {
            if !is_generated {
                return Err(invalid(
                    "a generator is only for ata diff, which works with a migration set up with ata start --old and --new",
                ));
            }
            check_generator(&line, &runtime.root)?;
            let (mut saved, is_rebuilt) = SavedDiff::load(&store, &runtime.root)?;
            notes.extend(is_rebuilt.then(|| NOT_SAVED.to_owned()));
            let generators = saved.generators.entry(part.clone()).or_default();
            if !generators.contains(&line) {
                generators.push(line);
                saved.write(&store)?;
            }
            return Ok(AddReport {
                part,
                inputs: None,
                removed: false,
                repeated: 0,
                notes,
                next: "ata diff".into(),
            });
        }
        Added::RemovedGenerator(line) => {
            let mut saved = SavedDiff::read(&store)?.unwrap_or_default();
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
            return Ok(AddReport {
                part,
                inputs: None,
                removed: true,
                repeated: 0,
                notes,
                next: "ata diff".into(),
            });
        }
    };

    let inputs = read(&text)?;
    if !is_generated && !inputs.plain.is_empty() {
        return Err(invalid(
            "this migration was set up with a manifest that ATA did not write, so ATA cannot know how its driver takes args and stdin. Write each input as a scenario body; ata scenarios encode --help shows one",
        ));
    }
    let saved = match inputs.marks.is_empty() {
        true => None,
        false => Some(SavedDiff::load(&store, &runtime.root)?),
    };
    let is_first = entry.status == UnitStatus::Discovered;
    if !is_first {
        runtime.require_same_original(entry)?;
    }
    let units = vec![UnitInputs {
        unit: part.clone(),
        scenarios: inputs.scenarios.clone(),
    }];
    // Only the new inputs run, so an error of the old program tells of no hidden one.
    let added = runtime.kernel.add_inputs(AddInputsRequest { units });
    let mut added = added.map_err(|err| inputs.explained(err))?;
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
    Ok(AddReport {
        inputs: added.units.pop().map(|entry| AgentAddedInputs {
            unit: entry.unit,
            added: entry.added,
            known: entry.known,
        }),
        removed: false,
        repeated: inputs.repeated,
        notes,
        next: match is_generated {
            true => "ata diff".into(),
            false => format!("ata compare {part}"),
        },
        part,
    })
}

fn choose<'a>(units: &'a [StatusEntry], part: Option<&str>) -> Result<&'a StatusEntry, ApiError> {
    let names = || {
        let names: Vec<_> = units.iter().map(|entry| entry.unit.as_str()).collect();
        names.join(", ")
    };
    match (part, units) {
        (_, []) => Err(invalid(
            "this migration has no parts yet; run ata start first",
        )),
        (None, [only]) => Ok(only),
        (None, _) => Err(invalid(format!(
            "this migration has several parts; name one with --part: {}",
            names()
        ))),
        (Some(part), _) => units
            .iter()
            .find(|entry| entry.unit == part)
            .ok_or_else(|| invalid(format!("there is no part {part:?} here, only {}", names()))),
    }
}

fn read(text: &str) -> Result<Inputs, ApiError> {
    let mut inputs = Inputs::default();
    for (line, number) in text.lines().zip(1..) {
        let failed = |err: String| invalid(format!("inputs line {number}: {err}"));
        let body = parse_strict(line)
            .ok()
            .filter(|json| json.get("steps").is_some());
        match body {
            Some(body) => {
                let scenario = Scenario::from_body(body).map_err(|err| failed(err.to_string()))?;
                inputs.add_scenario(scenario);
            }
            None => inputs.add(read_input(line).map_err(failed)?)?,
        }
    }
    if inputs.scenarios.is_empty() {
        return Err(invalid("the inputs are empty"));
    }
    Ok(inputs)
}
