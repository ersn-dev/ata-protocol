//! Kernel tests for sealed fuzzed scenarios (ADR-030 / issue #74).

use ata_types::api::*;
use ata_types::json::serde_json::{self, Value as Json, json};
use ata_types::policy::POLICY_SCHEMA;
use ata_types::sealed::{BaselineKind, RevealedBatch};

use crate::support::{Calc, UNIT, id, sealed_entry};

fn schema_validators() -> (jsonschema::Validator, jsonschema::Validator) {
    let value_schema: Json =
        serde_json::from_str(include_str!("../../../../../schemas/value.schema.json")).unwrap();
    let scenario_schema: Json =
        serde_json::from_str(include_str!("../../../../../schemas/scenario.schema.json")).unwrap();
    let evidence_schema: Json =
        serde_json::from_str(include_str!("../../../../../schemas/evidence.schema.json")).unwrap();
    let batch_schema: Json = serde_json::from_str(include_str!(
        "../../../../../schemas/revealed-batch.schema.json"
    ))
    .unwrap();
    let registry = jsonschema::Registry::new()
        .add("urn:ata-protocol:schema:value:0", value_schema)
        .unwrap()
        .add("urn:ata-protocol:schema:scenario:0", scenario_schema)
        .unwrap()
        .prepare()
        .unwrap();
    let evidence = jsonschema::options()
        .with_registry(&registry)
        .build(&evidence_schema)
        .unwrap();
    let batch = jsonschema::options()
        .with_registry(&registry)
        .build(&batch_schema)
        .unwrap();
    (evidence, batch)
}

#[test]
fn seal_deduplicates_checks_revision_and_blocks_agents() {
    let h = Calc::new(&[1, 2]);
    let mut user = h.kernel();
    let mut agent = h.agent_kernel();

    // Agent cannot call seal or seal_info.
    assert_eq!(
        agent
            .seal_info(UnitRequest { unit: UNIT.into() })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        agent
            .seal(SealRequest {
                unit: UNIT.into(),
                entries: vec![sealed_entry(10, 100, BaselineKind::Reproduced)],
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    let info = user.seal_info(UnitRequest { unit: UNIT.into() }).unwrap();
    assert_eq!(info.scenarios.len(), 2);
    assert_eq!(info.known_ids.len(), 2);
    assert_eq!(info.remaining, 0);

    // Seal with one B0 duplicate, one new entry, and one intra-request duplicate.
    let log_len_before = h.store.0.borrow().log.len();
    let resp = user
        .seal(SealRequest {
            unit: UNIT.into(),
            entries: vec![
                sealed_entry(1, 10, BaselineKind::Reproduced), // duplicate of B0
                sealed_entry(10, 100, BaselineKind::Reproduced),
                sealed_entry(10, 100, BaselineKind::Reproduced), // duplicate in batch
            ],
        })
        .unwrap();
    assert_eq!(resp.added, 1);
    assert_eq!(resp.skipped_duplicates, 2);
    assert_eq!(resp.remaining, 1);
    // Sealing does not write log events.
    assert_eq!(h.store.0.borrow().log.len(), log_len_before);

    // Original revision mismatch is rejected.
    *h.orig_rev.borrow_mut() = "orig-2".into();
    let err = user
        .seal(SealRequest {
            unit: UNIT.into(),
            entries: vec![sealed_entry(11, 110, BaselineKind::Reproduced)],
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
}

#[test]
fn two_phase_gate_reveals_on_failure_and_subsequent_gate_reproduces_and_verifies() {
    let (evidence_schema, batch_schema) = schema_validators();
    let h = Calc::new(&[1, 2]);
    let mut user = h.kernel();

    // Seal 2 entries: entry 10 (Reproduced, target will mismatch initially) and entry 20 (Observed, target matches).
    let e10 = sealed_entry(10, 100, BaselineKind::Reproduced);
    let e20 = sealed_entry(20, 200, BaselineKind::Observed);
    h.orig_out
        .borrow_mut()
        .insert(e10.scenario.scenario_id.clone(), 100);
    h.target_out
        .borrow_mut()
        .insert(e10.scenario.scenario_id.clone(), 999); // mismatch!
    h.target_out
        .borrow_mut()
        .insert(e20.scenario.scenario_id.clone(), 200);

    user.seal(SealRequest {
        unit: UNIT.into(),
        entries: vec![e10.clone(), e20.clone()],
    })
    .unwrap();

    // Configure policy sealed.batch_size = 1 so gate 1 draws only e10.
    let policy_doc = json!({
        "schema": POLICY_SCHEMA,
        "unit": UNIT,
        "revision": 1,
        "sealed": {"batch_size": 1}
    });
    let prop = user
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: policy_doc.to_string(),
            reason: "require 1 sealed scenario per gate".into(),
        })
        .unwrap();
    user.decide(DecideRequest {
        proposal: prop.proposal.id.clone(),
        proposal_digest: prop.proposal.digest(),
        approve: true,
    })
    .unwrap();

    // Phase 1 failure: break B0 scenario 1 -> Phase 2 must NOT draw from sealed pool!
    h.target_out.borrow_mut().insert(id(1), -1);
    let g0 = user.gate(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(!g0.event.passed);
    assert!(g0.event.revealed_digest.is_none());
    let r0 = h.report_json(&g0.event);
    evidence_schema.validate(&r0).unwrap();
    assert_eq!(r0["independence"]["sealed"]["status"], "not-run");
    assert_eq!(r0["independence"]["sealed"]["batch_size"], 0);
    assert_eq!(r0["independence"]["sealed"]["remaining"], 2);

    // Fix B0 scenario 1 -> Phase 1 passes, Phase 2 draws e10 and FAILS comparison, revealing e10!
    h.target_out.borrow_mut().insert(id(1), 10);
    let g1 = user.gate(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(!g1.event.passed);
    let revealed_digest = g1.event.revealed_digest.as_ref().expect("revealed batch");
    let r1 = h.report_json(&g1.event);
    evidence_schema.validate(&r1).unwrap();
    assert_eq!(r1["independence"]["sealed"]["status"], "fail");
    assert_eq!(r1["independence"]["sealed"]["batch_size"], 1);
    assert_eq!(r1["independence"]["sealed"]["remaining"], 1);
    assert_eq!(
        r1["independence"]["sealed"]["revealed_digest"],
        revealed_digest.as_str()
    );
    // Validate the revealed batch object against revealed-batch.schema.json.
    let batch_text = h
        .store
        .0
        .borrow()
        .objects
        .get(revealed_digest)
        .unwrap()
        .clone();
    let batch_json: Json = serde_json::from_str(&batch_text).unwrap();
    batch_schema.validate(&batch_json).unwrap();
    let parsed_batch: RevealedBatch = batch_text.parse().unwrap();
    assert_eq!(parsed_batch.entries.len(), 1);
    assert_eq!(
        parsed_batch.entries[0].scenario.scenario_id,
        e10.scenario.scenario_id
    );

    // Now compare sees e10 (revealed) and NEVER sees e20 (unspent).
    let cmp = user.compare(UnitRequest { unit: UNIT.into() }).unwrap();
    let cmp_ids: Vec<&str> = cmp
        .comparison
        .points
        .iter()
        .map(|p| p.scenario_id.as_str())
        .collect();
    assert!(cmp_ids.contains(&e10.scenario.scenario_id.as_str()));
    assert!(!cmp_ids.contains(&e20.scenario.scenario_id.as_str()));

    // Fix e10 on target -> Gate 2 reproduces B0 + e10 in one run, passes Phase 1,
    // draws e20 (Observed) in Phase 2, passes!
    h.target_out
        .borrow_mut()
        .insert(e10.scenario.scenario_id.clone(), 100);
    *h.target_rev.borrow_mut() = "tgt-2".into();
    h.original_runs.borrow_mut().clear();
    let g2 = user.gate(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(g2.event.passed, "reasons: {:?}", g2.event.reasons);
    assert_eq!(
        *h.original_runs.borrow(),
        [vec![id(1), id(2), e10.scenario.scenario_id.clone()]]
    );
    let r2 = h.report_json(&g2.event);
    evidence_schema.validate(&r2).unwrap();
    assert_eq!(r2["independence"]["sealed"]["status"], "pass");
    assert_eq!(r2["independence"]["sealed"]["batch_size"], 1);
    assert_eq!(r2["independence"]["sealed"]["remaining"], 0);
    // Verify sealed arm carries baseline_kind = "observed" for e20.
    let sealed_arm = r2["arms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "sealed")
        .unwrap();
    assert_eq!(sealed_arm["points"][0]["baseline_kind"], "observed");

    // Status stays Verified after passing gate that published a revealed batch!
    let st = user
        .status(StatusRequest {
            unit: Some(UNIT.into()),
        })
        .unwrap();
    assert_eq!(st.units[0].status, UnitStatus::Verified);
    assert!(st.units[0].reasons.is_empty());

    // Gate 3 with 0 remaining unspent and policy.sealed.batch_size = 1 MUST fail with unavailable.
    let g3 = user.gate(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(!g3.event.passed);
    let r3 = h.report_json(&g3.event);
    evidence_schema.validate(&r3).unwrap();
    assert_eq!(r3["independence"]["sealed"]["status"], "unavailable");
    assert_eq!(r3["independence"]["sealed"]["batch_size"], 0);
    assert_eq!(r3["independence"]["sealed"]["remaining"], 0);
}

#[test]
fn static_hidden_partition_is_never_redrawn_when_sealed_batch_is_revealed() {
    let h = Calc::new(&[1, 2, 3, 4]);
    let mut user = h.kernel();

    // Policy with hidden_count = 1 and sealed.batch_size = 1.
    let policy_doc = json!({
        "schema": POLICY_SCHEMA,
        "unit": UNIT,
        "revision": 1,
        "hidden_count": 1,
        "sealed": {"batch_size": 1}
    });
    let prop = user
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: policy_doc.to_string(),
            reason: "1 hidden + 1 sealed".into(),
        })
        .unwrap();
    user.decide(DecideRequest {
        proposal: prop.proposal.id.clone(),
        proposal_digest: prop.proposal.digest(),
        approve: true,
    })
    .unwrap();

    let e10 = sealed_entry(10, 100, BaselineKind::Observed);
    let e20 = sealed_entry(20, 200, BaselineKind::Observed);
    h.target_out
        .borrow_mut()
        .insert(e10.scenario.scenario_id.clone(), 100);
    h.target_out
        .borrow_mut()
        .insert(e20.scenario.scenario_id.clone(), 200);
    user.seal(SealRequest {
        unit: UNIT.into(),
        entries: vec![e10.clone(), e20.clone()],
    })
    .unwrap();

    let g1 = user.gate(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(g1.event.passed);
    let r1 = h.report_json(&g1.event);
    let commitment1 = r1["independence"]["hidden"]["commitment_digest"]
        .as_str()
        .unwrap()
        .to_owned();

    // Gate 2 now has e10 revealed in Phase 1 visible arm, plus draws e20 in Phase 2.
    // The static hidden partition commitment must stay identical!
    let g2 = user.gate(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(g2.event.passed);
    let r2 = h.report_json(&g2.event);
    let commitment2 = r2["independence"]["hidden"]["commitment_digest"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(commitment1, commitment2);

    // Agent compare sees e10 (revealed) in visible arm and never sees e20 (already revealed now) before reveal.
    let mut agent = h.agent_kernel();
    let cmp = agent
        .agent_compare(UnitRequest { unit: UNIT.into() })
        .unwrap();
    assert!(
        cmp.points
            .iter()
            .any(|p| p.scenario_id == e10.scenario.scenario_id)
    );
    assert!(
        cmp.points
            .iter()
            .any(|p| p.scenario_id == e20.scenario.scenario_id)
    );
}
