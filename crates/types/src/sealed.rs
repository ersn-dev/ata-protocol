//! Sealed scenario pools and revealed batches (ADR-030 / issue #74).

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::json::{self, array, is_digest, object, string};
use crate::json::{DecodeError, error};
use crate::scenario::{PointObservation, Scenario, fields, is_name};
use crate::value::MAX_SAFE_INT;

/// Schema id of a revealed sealed scenario batch.
pub const REVEALED_BATCH_SCHEMA: &str = "urn:ata-protocol:schema:revealed-batch:0";

/// How a sealed entry's original observations were established.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BaselineKind {
    /// Original observations can be reproduced by re-running the original side on the scenario.
    Reproduced,
    /// Original observations were captured once and cannot be re-executed on demand.
    Observed,
}

impl BaselineKind {
    /// The wire name (`"reproduced"` or `"observed"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reproduced => "reproduced",
            Self::Observed => "observed",
        }
    }
}

/// One pre-recorded sealed scenario and its original observations.
#[derive(Debug, Clone)]
pub struct SealedEntry {
    /// Content-addressed scenario (with optional provenance).
    pub scenario: Scenario,
    /// Whether the original observations are reproducible or one-shot observed.
    pub baseline_kind: BaselineKind,
    /// Original observations matching `scenario.points()` in point-name order.
    pub observations: Vec<PointObservation>,
}

impl SealedEntry {
    /// Validate and canonicalize a sealed entry, ordering observations by declared point name.
    pub fn validate_and_canonicalize(self) -> Result<Self, String> {
        let mut canonical_scenario =
            Scenario::from_body(self.scenario.body).map_err(|err| err.to_string())?;
        if canonical_scenario.scenario_id != self.scenario.scenario_id {
            return Err(format!(
                "scenario {} does not match its body digest {}",
                self.scenario.scenario_id, canonical_scenario.scenario_id
            ));
        }
        if let Some(provenance) = &self.scenario.provenance {
            if provenance.is_empty() {
                return Err("scenario provenance must not be empty".into());
            }
            for record in provenance {
                if !is_name(&record.producer.name)
                    || record.producer.version.is_empty()
                    || !is_digest(&record.producer.digest)
                {
                    return Err(
                        "producer needs a name, a nonempty version and a sha256 digest".into(),
                    );
                }
                if record.seed.is_some_and(|s| s > MAX_SAFE_INT) {
                    return Err("provenance seed must be a nonnegative safe integer".into());
                }
            }
        }
        canonical_scenario.provenance = self.scenario.provenance;
        let observations = canonical_entry_observations(&canonical_scenario, self.observations)?;
        Ok(Self {
            scenario: canonical_scenario,
            baseline_kind: self.baseline_kind,
            observations,
        })
    }

    /// Encode as JSON matching `schemas/revealed-batch.schema.json#/$defs/entry`.
    pub fn to_json(&self) -> Json {
        json!({
            "scenario": self.scenario.to_json(),
            "baseline_kind": self.baseline_kind,
            "observations": self
                .observations
                .iter()
                .map(PointObservation::embedded_json)
                .collect::<Vec<_>>(),
        })
    }

    /// Parse and validate a sealed entry from JSON.
    pub fn from_json(value: &Json) -> Result<Self, DecodeError> {
        let members = object(value)?;
        fields(
            members,
            &["scenario", "baseline_kind", "observations"],
            false,
        )?;
        let scenario = Scenario::from_json(
            members
                .get("scenario")
                .ok_or_else(|| error("$", "missing scenario"))?,
        )
        .map_err(|err| error(&format!("$.scenario{}", &err.path[1..]), err.reason))?;
        let baseline_kind = match string(members, "baseline_kind")? {
            "reproduced" => BaselineKind::Reproduced,
            "observed" => BaselineKind::Observed,
            other => {
                return Err(error(
                    "$.baseline_kind",
                    format!("invalid baseline_kind {other:?}"),
                ));
            }
        };
        let raw_observations = array(
            members
                .get("observations")
                .ok_or_else(|| error("$", "missing observations"))?,
        )?
        .iter()
        .map(|record| PointObservation::from_json(record, false))
        .collect::<Result<Vec<_>, _>>()?;
        let observations = canonical_entry_observations(&scenario, raw_observations)
            .map_err(|reason| error("$.observations", reason))?;
        Ok(Self {
            scenario,
            baseline_kind,
            observations,
        })
    }
}

fn canonical_entry_observations(
    scenario: &Scenario,
    raw: Vec<PointObservation>,
) -> Result<Vec<PointObservation>, String> {
    let mut received: BTreeMap<(String, String), PointObservation> = BTreeMap::new();
    for mut record in raw {
        record.restore_received().map_err(|err| err.to_string())?;
        if record.scenario_id != scenario.scenario_id {
            return Err(format!(
                "observation scenario {} does not match entry scenario {}",
                record.scenario_id, scenario.scenario_id
            ));
        }
        let key = (record.scenario_id.clone(), record.point.clone());
        if received.insert(key, record).is_some() {
            return Err("sealed entry repeats a (scenario, point) record".into());
        }
    }
    let points = scenario.points();
    let mut observations = Vec::with_capacity(points.len());
    for decl in points {
        let record = received
            .remove(&(scenario.scenario_id.clone(), decl.name.clone()))
            .ok_or_else(|| {
                format!(
                    "sealed entry is missing {}:{}",
                    scenario.scenario_id, decl.name
                )
            })?;
        if !record.observation.has_exactly(&decl.components) {
            return Err(format!(
                "sealed observation at {}:{} does not have exactly the declared components",
                scenario.scenario_id, decl.name
            ));
        }
        observations.push(record);
    }
    if let Some(((id, point), _)) = received.into_iter().next() {
        return Err(format!(
            "sealed entry has an unexpected record {id}:{point}"
        ));
    }
    Ok(observations)
}

/// Immutable batch of sealed scenarios revealed by a gate event (stored in `.ata/objects/`).
#[derive(Debug, Clone)]
pub struct RevealedBatch {
    /// The opaque unit id.
    pub unit: String,
    /// Digest of the active `B0` baseline set this batch extends.
    pub baseline_digest: String,
    /// Non-empty list of revealed entries with distinct scenario ids.
    pub entries: Vec<SealedEntry>,
}

impl RevealedBatch {
    /// Canonical JSON text.
    pub fn to_canonical(&self) -> String {
        let json = json!({
            "schema": REVEALED_BATCH_SCHEMA,
            "unit": self.unit,
            "baseline_digest": self.baseline_digest,
            "entries": self.entries.iter().map(SealedEntry::to_json).collect::<Vec<_>>(),
        });
        json::canonical_json(&json).expect("a revealed batch is canonicalizable")
    }

    /// Digest of the canonical text.
    pub fn digest(&self) -> String {
        json::digest(self.to_canonical())
    }
}

impl FromStr for RevealedBatch {
    type Err = DecodeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let json = json::parse_strict(text)?;
        let members = object(&json)?;
        fields(
            members,
            &["schema", "unit", "baseline_digest", "entries"],
            false,
        )?;
        if members.get("schema").and_then(Json::as_str) != Some(REVEALED_BATCH_SCHEMA) {
            return Err(error("$.schema", "not a revealed batch"));
        }
        let unit = string(members, "unit")?;
        if unit.is_empty() {
            return Err(error("$.unit", "unit must not be empty"));
        }
        let baseline_digest = string(members, "baseline_digest")?;
        if !is_digest(baseline_digest) {
            return Err(error("$.baseline_digest", "invalid baseline digest"));
        }
        let raw_entries = array(
            members
                .get("entries")
                .ok_or_else(|| error("$", "missing entries"))?,
        )?;
        if raw_entries.is_empty() {
            return Err(error("$.entries", "entries must not be empty"));
        }
        let mut entries = Vec::with_capacity(raw_entries.len());
        let mut seen = BTreeSet::new();
        for (index, raw) in raw_entries.iter().enumerate() {
            let entry = SealedEntry::from_json(raw).map_err(|err| {
                error(&format!("$.entries[{index}]{}", &err.path[1..]), err.reason)
            })?;
            if !seen.insert(entry.scenario.scenario_id.clone()) {
                return Err(error(
                    &format!("$.entries[{index}]"),
                    format!("duplicate scenario {}", entry.scenario.scenario_id),
                ));
            }
            entries.push(entry);
        }
        let batch = Self {
            unit: unit.to_owned(),
            baseline_digest: baseline_digest.to_owned(),
            entries,
        };
        if batch.to_canonical() != text {
            return Err(error("$", "revealed batch is not canonical"));
        }
        Ok(batch)
    }
}

/// Private sealed scenario pool stored via `tx.put_private` / `tx.get_private`.
#[derive(Debug, Clone)]
pub struct SealedPool {
    /// The opaque unit id.
    pub unit: String,
    /// Digest of the active `B0` baseline set this pool is bound to.
    pub baseline_digest: String,
    /// Unspent sealed entries waiting to be drawn at future gates.
    pub unspent: Vec<SealedEntry>,
    /// Scenario ids already drawn and revealed (or permanently spent) for this pool.
    pub spent_ids: BTreeSet<String>,
}

impl SealedPool {
    /// Create an empty sealed pool for `(unit, baseline_digest)`.
    pub fn empty(unit: String, baseline_digest: String) -> Self {
        Self {
            unit,
            baseline_digest,
            unspent: Vec::new(),
            spent_ids: BTreeSet::new(),
        }
    }

    /// Canonical JSON text for private storage.
    pub fn to_canonical(&self) -> String {
        let spent: Vec<&str> = self.spent_ids.iter().map(String::as_str).collect();
        let json = json!({
            "unit": self.unit,
            "baseline_digest": self.baseline_digest,
            "unspent": self.unspent.iter().map(SealedEntry::to_json).collect::<Vec<_>>(),
            "spent_ids": spent,
        });
        json::canonical_json(&json).expect("a sealed pool is canonicalizable")
    }
}

impl FromStr for SealedPool {
    type Err = DecodeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let json = json::parse_strict(text)?;
        let members = object(&json)?;
        fields(
            members,
            &["unit", "baseline_digest", "unspent", "spent_ids"],
            false,
        )?;
        let unit = string(members, "unit")?;
        if unit.is_empty() {
            return Err(error("$.unit", "unit must not be empty"));
        }
        let baseline_digest = string(members, "baseline_digest")?;
        if !is_digest(baseline_digest) {
            return Err(error("$.baseline_digest", "invalid baseline digest"));
        }
        let raw_unspent = array(
            members
                .get("unspent")
                .ok_or_else(|| error("$", "missing unspent"))?,
        )?;
        let mut unspent = Vec::with_capacity(raw_unspent.len());
        let mut unspent_ids = BTreeSet::new();
        for (index, raw) in raw_unspent.iter().enumerate() {
            let entry = SealedEntry::from_json(raw).map_err(|err| {
                error(&format!("$.unspent[{index}]{}", &err.path[1..]), err.reason)
            })?;
            if !unspent_ids.insert(entry.scenario.scenario_id.clone()) {
                return Err(error(
                    &format!("$.unspent[{index}]"),
                    format!("duplicate unspent scenario {}", entry.scenario.scenario_id),
                ));
            }
            unspent.push(entry);
        }
        let raw_spent = array(
            members
                .get("spent_ids")
                .ok_or_else(|| error("$", "missing spent_ids"))?,
        )?;
        let mut spent_ids = BTreeSet::new();
        for (index, raw) in raw_spent.iter().enumerate() {
            let id = raw
                .as_str()
                .filter(|s| is_digest(s))
                .ok_or_else(|| error(&format!("$.spent_ids[{index}]"), "invalid scenario id"))?;
            if !spent_ids.insert(id.to_owned()) {
                return Err(error(
                    &format!("$.spent_ids[{index}]"),
                    format!("duplicate spent scenario {id}"),
                ));
            }
            if unspent_ids.contains(id) {
                return Err(error(
                    &format!("$.spent_ids[{index}]"),
                    format!("scenario {id} appears in both unspent and spent_ids"),
                ));
            }
        }
        Ok(Self {
            unit: unit.to_owned(),
            baseline_digest: baseline_digest.to_owned(),
            unspent,
            spent_ids,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::{Observation, Outcome, ProducerIdentity, ProvenanceRecord};
    use crate::value::{Data, Value};

    fn sample_entry(input_val: i64) -> SealedEntry {
        let mut scenario = Scenario::from_body(json!({
            "steps": [{"action": "call", "input": {"$map": [["fn", "f"], ["args", [input_val]]]}}],
            "points": {"after-call": {"after_step": 0, "components": ["result"]}}
        }))
        .unwrap();
        scenario.provenance = Some(vec![ProvenanceRecord {
            producer: ProducerIdentity {
                name: "default".into(),
                version: "0.1.0".into(),
                digest: format!("sha256:{}", "a".repeat(64)),
            },
            seed: Some(42),
        }]);
        let obs = PointObservation::new(
            scenario.scenario_id.clone(),
            "after-call".into(),
            Observation {
                result: Some(Outcome::Ok(Value {
                    data: Data::Bool(true),
                    native: None,
                })),
                values: BTreeMap::new(),
            },
        );
        SealedEntry {
            scenario,
            baseline_kind: BaselineKind::Reproduced,
            observations: vec![obs],
        }
        .validate_and_canonicalize()
        .unwrap()
    }

    #[test]
    fn revealed_batch_and_pool_round_trip() {
        let entry = sample_entry(1);
        let b0 = format!("sha256:{}", "b".repeat(64));
        let batch = RevealedBatch {
            unit: "calc".into(),
            baseline_digest: b0.clone(),
            entries: vec![entry.clone()],
        };
        let text = batch.to_canonical();
        let parsed: RevealedBatch = text.parse().unwrap();
        assert_eq!(parsed.unit, "calc");
        assert_eq!(parsed.baseline_digest, b0);
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].baseline_kind, BaselineKind::Reproduced);
        assert_eq!(
            parsed.entries[0].scenario.provenance.as_ref().unwrap()[0].seed,
            Some(42)
        );
        assert_eq!(parsed.digest(), batch.digest());

        let pool = SealedPool {
            unit: "calc".into(),
            baseline_digest: b0,
            unspent: vec![entry],
            spent_ids: BTreeSet::from([format!("sha256:{}", "c".repeat(64))]),
        };
        let pool_text = pool.to_canonical();
        let parsed_pool: SealedPool = pool_text.parse().unwrap();
        assert_eq!(parsed_pool.unspent.len(), 1);
        assert_eq!(parsed_pool.spent_ids.len(), 1);
    }
}
