//! Sealed scenario batches, stored before a gate runs them and revealed after (ADR-030).

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::json::{self, DecodeError, array, error, is_digest, object, string};
use crate::scenario::{PointObservation, Scenario, fields, is_name};
use crate::sides::MadeFrom;
use crate::value::{MAX_SAFE_INT, safe_uint};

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

/// One sealed scenario and its original observations.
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
        let entries = items(members, "entries", SealedEntry::from_json)?;
        if entries.is_empty() {
            return Err(error("$.entries", "entries must not be empty"));
        }
        let mut seen = BTreeSet::new();
        for (index, entry) in entries.iter().enumerate() {
            if !seen.insert(&entry.scenario.scenario_id) {
                return Err(error(
                    &format!("$.entries[{index}]"),
                    format!("duplicate scenario {}", entry.scenario.scenario_id),
                ));
            }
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

/// One batch of sealed entries that no gate has revealed yet.
#[derive(Debug, Clone)]
pub struct SealedBatch {
    /// Which inputs the entries were made from.
    pub made_from: MadeFrom,
    /// Digest of the baseline set that was active when the batch was made.
    pub baseline_digest: String,
    /// How many inputs were dropped because the original failed on them.
    pub failed: u64,
    /// How many inputs were dropped because two runs on the original differed.
    pub changing: u64,
    /// Whether no more different inputs existed.
    pub exhausted: bool,
    /// The entries; none when no more could be made for a batch that had too few.
    pub entries: Vec<SealedEntry>,
}

impl SealedBatch {
    fn to_json(&self) -> Json {
        json!({
            "made_from": self.made_from,
            "baseline_digest": self.baseline_digest,
            "failed": self.failed,
            "changing": self.changing,
            "exhausted": self.exhausted,
            "entries": self.entries.iter().map(SealedEntry::to_json).collect::<Vec<_>>(),
        })
    }

    fn from_json(value: &Json) -> Result<Self, DecodeError> {
        let members = object(value)?;
        fields(
            members,
            &[
                "made_from",
                "baseline_digest",
                "failed",
                "changing",
                "exhausted",
                "entries",
            ],
            false,
        )?;
        let made_from = match string(members, "made_from")? {
            "start" => MadeFrom::Start,
            "added" => MadeFrom::Added,
            "generator" => MadeFrom::Generator,
            other => {
                return Err(error("$.made_from", format!("invalid made_from {other:?}")));
            }
        };
        let baseline_digest = string(members, "baseline_digest")?;
        if !is_digest(baseline_digest) {
            return Err(error("$.baseline_digest", "invalid baseline digest"));
        }
        let count = |name: &str| {
            members
                .get(name)
                .and_then(safe_uint)
                .ok_or_else(|| error(&format!("$.{name}"), "invalid count"))
        };
        Ok(Self {
            made_from,
            baseline_digest: baseline_digest.to_owned(),
            failed: count("failed")?,
            changing: count("changing")?,
            exhausted: members
                .get("exhausted")
                .and_then(Json::as_bool)
                .ok_or_else(|| error("$.exhausted", "invalid flag"))?,
            entries: items(members, "entries", SealedEntry::from_json)?,
        })
    }
}

/// A unit's stored sealed batches, kept via `tx.put_private` / `tx.get_private`.
#[derive(Debug, Clone)]
pub struct SealedStore {
    /// The opaque unit id.
    pub unit: String,
    /// Sequence of the record event that set the root of the baseline the batches are bound to.
    pub root: u64,
    /// The batches in the order they were made, with distinct scenario ids over all of them.
    pub batches: Vec<SealedBatch>,
}

impl SealedStore {
    /// A store without batches for `(unit, root)`.
    pub fn empty(unit: String, root: u64) -> Self {
        Self {
            unit,
            root,
            batches: Vec::new(),
        }
    }

    /// The entries of all batches.
    pub fn entries(&self) -> impl Iterator<Item = &SealedEntry> {
        self.batches.iter().flat_map(|batch| &batch.entries)
    }

    /// Canonical JSON text for private storage.
    pub fn to_canonical(&self) -> String {
        let json = json!({
            "unit": self.unit,
            "root": self.root,
            "batches": self.batches.iter().map(SealedBatch::to_json).collect::<Vec<_>>(),
        });
        json::canonical_json(&json).expect("a sealed store is canonicalizable")
    }
}

impl FromStr for SealedStore {
    type Err = DecodeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let json = json::parse_strict(text)?;
        let members = object(&json)?;
        fields(members, &["unit", "root", "batches"], false)?;
        let unit = string(members, "unit")?;
        if unit.is_empty() {
            return Err(error("$.unit", "unit must not be empty"));
        }
        let root = members
            .get("root")
            .and_then(Json::as_u64)
            .filter(|seq| (1..=MAX_SAFE_INT).contains(seq))
            .ok_or_else(|| error("$.root", "invalid root sequence"))?;
        let store = Self {
            unit: unit.to_owned(),
            root,
            batches: items(members, "batches", SealedBatch::from_json)?,
        };
        let mut seen = BTreeSet::new();
        for entry in store.entries() {
            if !seen.insert(&entry.scenario.scenario_id) {
                return Err(error(
                    "$.batches",
                    format!("duplicate scenario {}", entry.scenario.scenario_id),
                ));
            }
        }
        Ok(store)
    }
}

/// Decode the array member `name`, naming the item in an error.
fn items<T>(
    members: &Map<String, Json>,
    name: &str,
    decode: impl Fn(&Json) -> Result<T, DecodeError>,
) -> Result<Vec<T>, DecodeError> {
    let raw = members
        .get(name)
        .ok_or_else(|| error("$", format!("missing {name}")))?;
    array(raw)?
        .iter()
        .enumerate()
        .map(|(index, item)| {
            decode(item)
                .map_err(|err| error(&format!("$.{name}[{index}]{}", &err.path[1..]), err.reason))
        })
        .collect()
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
    fn revealed_batch_and_store_round_trip() {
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

        let made = SealedBatch {
            made_from: MadeFrom::Added,
            baseline_digest: b0,
            failed: 2,
            changing: 1,
            exhausted: false,
            entries: vec![entry],
        };
        let marker = SealedBatch {
            made_from: MadeFrom::Generator,
            exhausted: true,
            entries: Vec::new(),
            ..made.clone()
        };
        let mut store = SealedStore {
            unit: "calc".into(),
            root: 3,
            batches: vec![made.clone(), marker],
        };
        let text = store.to_canonical();
        let parsed: SealedStore = text.parse().unwrap();
        assert_eq!(parsed.to_canonical(), text);
        assert_eq!(parsed.root, 3);
        assert_eq!(parsed.batches[0].made_from, MadeFrom::Added);
        assert_eq!(parsed.batches[0].failed, 2);
        assert_eq!(parsed.batches[1].made_from, MadeFrom::Generator);
        assert!(parsed.batches[1].exhausted);
        assert_eq!(parsed.entries().count(), 1);

        // The same scenario in two batches would run and count twice.
        store.batches.push(made);
        assert!(store.to_canonical().parse::<SealedStore>().is_err());
    }
}
