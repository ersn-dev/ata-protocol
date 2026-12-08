//! Baseline sets: the source-only original evidence of one scope (ADR-019, provisional format).
//!
//! A baseline set binds the scope, the original side's opaque revision, the scenarios in
//! recording order and exactly one original observation per declared `(scenario_id, point)`,
//! ordered by scenario then point name. It contains no target, port or contract data.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use serde_json::{Value as Json, json};

use crate::compare::PlannedPoint;
use crate::json::{self, array, object, string};
use crate::scenario::fields;
use crate::scenario::{ExecutionReply, PointObservation, Scenario};
use crate::value::{DecodeError, error};

/// Schema id of a baseline set.
pub const SCHEMA: &str = "urn:ata-protocol:schema:baseline:0";

/// A validated baseline set.
#[derive(Debug, Clone)]
pub struct BaselineSet {
    /// The opaque unit scope.
    pub scope: String,
    /// The original side's revision of everything the recording depends on.
    pub revision: String,
    /// Scenarios in recording order, distinct ids.
    pub scenarios: Vec<Scenario>,
    /// Original observations in canonical order.
    pub observations: Vec<PointObservation>,
}

impl BaselineSet {
    /// Build from an original capture stream, requiring exactly one usable record per
    /// declared point with exactly its declared components and no failures.
    pub fn build(
        scope: String,
        revision: String,
        scenarios: Vec<Scenario>,
        reply: ExecutionReply,
    ) -> Result<Self, String> {
        if let Some(failure) = reply.failures.first() {
            return Err(format!(
                "original scenario {} failed: {}",
                failure.scenario_id, failure.reason
            ));
        }
        let mut received: BTreeMap<(String, String), PointObservation> = BTreeMap::new();
        for mut record in reply.observations {
            record.restore_received().map_err(|err| err.to_string())?;
            let key = (record.scenario_id.clone(), record.point.clone());
            if received.insert(key, record).is_some() {
                return Err("original capture repeats a (scenario, point) record".into());
            }
        }
        let mut observations = Vec::with_capacity(received.len());
        let mut ids = BTreeSet::new();
        for scenario in &scenarios {
            if !ids.insert(scenario.scenario_id.as_str()) {
                return Err(format!("scenario {} is repeated", scenario.scenario_id));
            }
            for decl in scenario.points() {
                let record = received
                    .remove(&(scenario.scenario_id.clone(), decl.name.clone()))
                    .ok_or_else(|| {
                        format!(
                            "original capture is missing {}:{}",
                            scenario.scenario_id, decl.name
                        )
                    })?;
                if !record.observation.has_exactly(&decl.components) {
                    return Err(format!(
                        "original capture at {}:{} does not have exactly the declared components",
                        scenario.scenario_id, decl.name
                    ));
                }
                observations.push(record);
            }
        }
        if let Some(((id, point), _)) = received.into_iter().next() {
            return Err(format!(
                "original capture has an unexpected record {id}:{point}"
            ));
        }
        if scenarios.is_empty() {
            return Err("a baseline set needs at least one scenario".into());
        }
        Ok(Self {
            scope,
            revision,
            scenarios,
            observations,
        })
    }

    /// Canonical JSON text.
    pub fn to_canonical(&self) -> String {
        let json = json!({
            "schema": SCHEMA,
            "scope": self.scope,
            "revision": self.revision,
            "scenarios": self.scenarios.iter().map(Scenario::to_json).collect::<Vec<_>>(),
            "observations": self.observations.iter().map(PointObservation::embedded_json).collect::<Vec<_>>(),
        });
        json::canonical_json(&json).expect("a baseline set is canonicalizable")
    }

    /// Digest of the canonical text.
    pub fn digest(&self) -> String {
        json::digest(self.to_canonical())
    }

    /// The comparison plan: every declared point in canonical order, with its baseline.
    pub fn plan(&self) -> Vec<PlannedPoint> {
        let mut components = BTreeMap::new();
        for scenario in &self.scenarios {
            for decl in scenario.points() {
                components.insert((scenario.scenario_id.as_str(), decl.name), decl.components);
            }
        }
        self.observations
            .iter()
            .map(|record| PlannedPoint {
                scenario_id: record.scenario_id.clone(),
                point: record.point.clone(),
                components: components[&(record.scenario_id.as_str(), record.point.clone())]
                    .clone(),
                baseline: Some(record.observation.clone()),
            })
            .collect()
    }

    /// Whether the set declares this `(scenario, point)`.
    pub fn declares(&self, scenario_id: &str, point: &str) -> bool {
        self.observations
            .iter()
            .any(|o| o.scenario_id == scenario_id && o.point == point)
    }
}

impl FromStr for BaselineSet {
    type Err = DecodeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let json = json::parse_strict(text)?;
        let members = object(&json)?;
        fields(
            members,
            &["schema", "scope", "revision", "scenarios", "observations"],
            false,
        )?;
        if members.get("schema").and_then(Json::as_str) != Some(SCHEMA) {
            return Err(error("$.schema", "not a baseline set"));
        }
        let scenarios = array(&json["scenarios"])?
            .iter()
            .map(Scenario::from_json)
            .collect::<Result<Vec<_>, _>>()?;
        let observations = array(&json["observations"])?
            .iter()
            .map(|record| PointObservation::from_json(record, false))
            .collect::<Result<Vec<_>, _>>()?;
        let set = Self::build(
            string(members, "scope")?.to_owned(),
            string(members, "revision")?.to_owned(),
            scenarios,
            ExecutionReply {
                observations,
                failures: Vec::new(),
            },
        )
        .map_err(|reason| error("$", reason))?;
        if set.to_canonical() != text {
            return Err(error("$", "baseline set is not canonical"));
        }
        Ok(set)
    }
}
