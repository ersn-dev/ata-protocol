//! `ata inputs`: the recorded inputs that an agent may see, with what their author marked.

use std::path::PathBuf;

use ata_types::{
    api::{AgentKernelApi as _, ApiError, StatusRequest, UnitRequest},
    json::serde_json::{Value as Json, json},
    scenario::Scenario,
    state::Store as _,
};

use crate::{
    RuntimeConfig,
    channel::daily,
    diff::{ProgramInput, invalid},
    open::{open, project_root, store_for},
    start::nothing_set_up,
    work::SavedDiff,
};

/// The visible recorded inputs of one unit.
#[derive(Debug, Clone)]
pub struct UnitInputList {
    /// Unit id.
    pub unit: String,
    /// Whether nothing is listed because the policy hides inputs and no final check has chosen
    /// them yet.
    pub withheld: bool,
    /// The inputs in recording order.
    pub inputs: Vec<RecordedInput>,
}

/// One recorded input.
#[derive(Debug, Clone)]
pub struct RecordedInput {
    /// The full id, as `ata remove-inputs` takes it.
    pub scenario_id: String,
    /// What the programs are given.
    pub input: InputBody,
}

/// What the programs are given for one recorded input.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum InputBody {
    /// One run of a program, with its marks.
    Program(ProgramInput),
    /// Anything else, as its scenario body.
    Scenario(Json),
}

impl InputBody {
    /// The input of a recorded scenario, without marks.
    pub fn of(scenario: &Scenario) -> Self {
        match ProgramInput::from_scenario(scenario) {
            Some(input) => Self::Program(input),
            None => Self::Scenario(scenario.body.clone()),
        }
    }

    /// The members that say it in an answer: `input`, with `sample` when it has one, or `body`.
    pub fn to_json(&self) -> Json {
        match self {
            Self::Program(input) => {
                let mut value = json!({ "input": input.to_json() });
                if let Some(sample) = &input.sample {
                    value["sample"] = json!(sample);
                }
                value
            }
            Self::Scenario(body) => json!({ "body": body }),
        }
    }
}

/// The visible inputs of `unit`, or of every supported unit, on the agent channel.
pub fn inputs(
    project: PathBuf,
    unit: Option<String>,
    config: RuntimeConfig,
) -> Result<Vec<UnitInputList>, ApiError> {
    let root = project_root(project)?;
    let store = store_for(root.clone(), &config);
    if store.peek_session()?.is_none() {
        return Err(nothing_set_up());
    }
    let mut runtime = daily(open(root, config)?);
    let mut units = runtime.kernel.units_at_rest(StatusRequest { unit: None })?;
    if let Some(name) = unit {
        if !units.iter().any(|known| known.unit == name) {
            let names: Vec<_> = units.iter().map(|known| known.unit.as_str()).collect();
            return Err(invalid(match names.is_empty() {
                true => "this migration has no parts yet; run ata start first".to_owned(),
                false => format!("there is no part {name:?} here, only {}", names.join(", ")),
            }));
        }
        units.retain(|known| known.unit == name);
        if let Some(reason) = units.iter().find_map(|known| known.unsupported.as_ref()) {
            return Err(invalid(format!("{name}: {reason}")));
        }
    }
    let saved = SavedDiff::read(&store)?.unwrap_or_default();
    let units = units.into_iter().filter(|unit| unit.unsupported.is_none());
    units
        .map(|unit| {
            let unit = unit.unit;
            let request = UnitRequest { unit: unit.clone() };
            let recorded = runtime.kernel.agent_inputs(request)?;
            let inputs = recorded
                .scenarios
                .into_iter()
                .map(|scenario| RecordedInput {
                    input: match saved.input(&scenario) {
                        Some(input) => InputBody::Program(input),
                        None => InputBody::Scenario(scenario.body),
                    },
                    scenario_id: scenario.scenario_id,
                });
            Ok(UnitInputList {
                unit,
                withheld: recorded.undrawn,
                inputs: inputs.collect(),
            })
        })
        .collect()
}

/// Encode the answer. Not part of `api.schema.json`: the form may change.
pub fn to_json(units: &[UnitInputList]) -> Json {
    let units = units.iter().map(|list| {
        let inputs = list.inputs.iter().map(|recorded| {
            let mut value = recorded.input.to_json();
            value["scenario_id"] = json!(recorded.scenario_id);
            value
        });
        json!({
            "unit": list.unit,
            "withheld": list.withheld,
            "inputs": inputs.collect::<Vec<_>>(),
        })
    });
    json!({ "units": units.collect::<Vec<_>>() })
}
