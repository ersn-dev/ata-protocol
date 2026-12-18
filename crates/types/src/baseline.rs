//! Baseline sets: the original-only evidence of one unit (ADR-019).
//!
//! A baseline set binds the unit, the original side's opaque revision, the scenarios in
//! recording order and exactly one original observation per declared `(scenario_id, point)`,
//! ordered by scenario then point name. It contains no target or contract data.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use serde_json::{Value as Json, json};

use crate::json::{self, DecodeError, array, error, object, string};
use crate::scenario::fields;
use crate::scenario::{PointObservation, Scenario};

/// Schema id of a baseline set.
pub const SCHEMA: &str = "urn:ata-protocol:schema:baseline:1";

/// A validated baseline set.
#[derive(Debug, Clone)]
pub struct BaselineSet {
    /// The opaque unit id.
    pub unit: String,
    /// The source name used to record the unit, if recorded with per-unit source tracking.
    pub source: Option<String>,
    /// The original side's revision of everything the recording depends on.
    pub revision: String,
    /// The source's `required_commands` results at recording: each prerequisite name to the
    /// stdout its check printed (tool protocol §5.3). Empty when the source declares none.
    pub required_commands: BTreeMap<String, String>,
    /// Scenarios in recording order, distinct ids.
    pub scenarios: Vec<Scenario>,
    /// Original observations in canonical order.
    pub observations: Vec<PointObservation>,
}

impl BaselineSet {
    /// Canonical JSON text.
    pub fn to_canonical(&self) -> String {
        let mut json = json!({
            "schema": SCHEMA,
            "unit": self.unit,
            "revision": self.revision,
            "scenarios": self.scenarios.iter().map(Scenario::to_json).collect::<Vec<_>>(),
            "observations": self.observations.iter().map(PointObservation::embedded_json).collect::<Vec<_>>(),
        });
        if let Some(source) = &self.source {
            json["source"] = json!(source);
        }
        if !self.required_commands.is_empty() {
            json["required_commands"] = self
                .required_commands
                .iter()
                .map(|(name, stdout)| (name.clone(), json!({ "stdout": stdout })))
                .collect();
        }
        json::canonical_json(&json).expect("a baseline set is canonicalizable")
    }

    /// Digest of the canonical text.
    pub fn digest(&self) -> String {
        json::digest(self.to_canonical())
    }

    /// Whether the set declares this `(scenario, point)`.
    pub fn declares(&self, scenario_id: &str, point: &str) -> bool {
        self.observations
            .iter()
            .any(|o| o.scenario_id == scenario_id && o.point == point)
    }
}

fn canonical_observations(
    scenarios: &[Scenario],
    raw: Vec<PointObservation>,
) -> Result<Vec<PointObservation>, String> {
    if scenarios.is_empty() {
        return Err("a baseline set needs at least one scenario".into());
    }
    let mut received: BTreeMap<(String, String), PointObservation> = BTreeMap::new();
    for mut record in raw {
        record.restore_received().map_err(|err| err.to_string())?;
        let key = (record.scenario_id.clone(), record.point.clone());
        if received.insert(key, record).is_some() {
            return Err("baseline set repeats a (scenario, point) record".into());
        }
    }
    let mut observations = Vec::with_capacity(received.len());
    let mut ids = BTreeSet::new();
    for scenario in scenarios {
        if !ids.insert(scenario.scenario_id.as_str()) {
            return Err(format!("scenario {} is repeated", scenario.scenario_id));
        }
        for decl in scenario.points() {
            let record = received
                .remove(&(scenario.scenario_id.clone(), decl.name.clone()))
                .ok_or_else(|| {
                    format!(
                        "baseline set is missing {}:{}",
                        scenario.scenario_id, decl.name
                    )
                })?;
            if !record.observation.has_exactly(&decl.components) {
                return Err(format!(
                    "baseline observation at {}:{} does not have exactly the declared components",
                    scenario.scenario_id, decl.name
                ));
            }
            observations.push(record);
        }
    }
    if let Some(((id, point), _)) = received.into_iter().next() {
        return Err(format!(
            "baseline set has an unexpected record {id}:{point}"
        ));
    }
    Ok(observations)
}

impl FromStr for BaselineSet {
    type Err = DecodeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let json = json::parse_strict(text)?;
        let members = object(&json)?;
        fields(
            members,
            &[
                "schema",
                "unit",
                "source",
                "revision",
                "required_commands",
                "scenarios",
                "observations",
            ],
            false,
        )?;
        if members.get("schema").and_then(Json::as_str) != Some(SCHEMA) {
            return Err(error("$.schema", "not a baseline set"));
        }
        let unit = string(members, "unit")?;
        if unit.is_empty() {
            return Err(error("$.unit", "unit must not be empty"));
        }
        let source = if members.contains_key("source") {
            let source = string(members, "source")?;
            if !crate::scenario::is_name(source) {
                return Err(error("$.source", "invalid source name"));
            }
            Some(source.to_owned())
        } else {
            None
        };
        let revision = string(members, "revision")?;
        let mut required_commands = BTreeMap::new();
        if let Some(results) = members.get("required_commands") {
            let results = object(results)?;
            if results.is_empty() {
                return Err(error("$.required_commands", "must not be empty"));
            }
            for (name, result) in results {
                if !crate::scenario::is_name(name) {
                    return Err(error("$.required_commands", "invalid prerequisite name"));
                }
                let result = object(result)?;
                fields(result, &["stdout"], false)?;
                required_commands.insert(name.clone(), string(result, "stdout")?.to_owned());
            }
        }
        let scenarios = array(&json["scenarios"])?
            .iter()
            .map(Scenario::from_json)
            .collect::<Result<Vec<_>, _>>()?;
        let raw = array(&json["observations"])?
            .iter()
            .map(|record| PointObservation::from_json(record, false))
            .collect::<Result<Vec<_>, _>>()?;
        let observations =
            canonical_observations(&scenarios, raw).map_err(|reason| error("$", reason))?;
        let set = Self {
            unit: unit.to_owned(),
            source,
            revision: revision.to_owned(),
            required_commands,
            scenarios,
            observations,
        };
        if set.to_canonical() != text {
            return Err(error("$", "baseline set is not canonical"));
        }
        Ok(set)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_set_rejects_empty_unit() {
        let scenario = Scenario::from_body(json!({
            "steps": [{"action": "call"}],
            "points": {"after-call": {"after_step": 0, "components": ["result"]}}
        }))
        .unwrap();
        let raw = json!({
            "observations": [{
                "observation": {"result": {"ok": 1}},
                "point": "after-call",
                "scenario_id": scenario.scenario_id,
            }],
            "revision": "r1",
            "scenarios": [scenario.to_json()],
            "schema": SCHEMA,
            "unit": "",
        });
        let canonical = json::canonical_json(&raw).unwrap();
        let err = canonical.parse::<BaselineSet>().unwrap_err();
        assert_eq!(err.path, "$.unit");
    }
}
