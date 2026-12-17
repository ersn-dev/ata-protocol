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
