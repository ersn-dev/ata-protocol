//! Assertions that hidden-partition data never leaks into public output.

use ata_types::api::*;
use ata_types::json::serde_json;
use ata_types::state::*;

use crate::harness::*;
use crate::scripted_sides::*;

pub(crate) fn hidden_ids(bundle: &serde_json::Value) -> Vec<String> {
    bundle["hidden_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

pub(crate) fn single_id() -> String {
    scenarios()[1].scenario_id.clone()
}

pub(crate) fn public_report_json(h: &Harness, gate: &GateEvent) -> serde_json::Value {
    let digest_str = gate.report_digest.as_deref().unwrap();
    let raw = h.store.0.borrow().objects.get(digest_str).unwrap().clone();
    serde_json::from_str(&raw).unwrap()
}

pub(crate) fn assert_zero_hidden_leak(
    h: &mut Harness,
    baseline_digest: &str,
    contract_digest: Option<&str>,
    gate_resp: &GateResponse,
    secret_needles: &[&str],
) {
    let report_digest = gate_resp.event.report_digest.as_deref().unwrap();
    let private_key = format!("gate-{}", &report_digest[7..]);
    let bundle = h.private_bundle(&gate_resp.event);
    let hidden_ids: Vec<String> = bundle["hidden_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert!(!hidden_ids.is_empty());

    let mut forbidden: Vec<String> = hidden_ids;
    forbidden.extend(secret_needles.iter().map(|s| (*s).to_owned()));
    forbidden.push(private_key.clone());

    let data = h.store.0.borrow();
    for (obj_digest, text) in &data.objects {
        if obj_digest == baseline_digest || contract_digest == Some(obj_digest.as_str()) {
            continue;
        }
        for needle in &forbidden {
            assert!(
                !text.contains(needle),
                "public object {obj_digest} leaked {needle:?}: {text}"
            );
        }
    }
    for entry in &data.log {
        let line = entry.to_canonical();
        for needle in &forbidden {
            assert!(
                !line.contains(needle),
                "log entry {} leaked {needle:?}: {line}",
                entry.seq
            );
        }
    }
    drop(data);

    let gate_resp_text = format!(
        "{:?} {:?}",
        gate_resp.event,
        gate_resp.comparison.as_ref().map(|r| r.to_json())
    );
    for needle in &forbidden {
        assert!(
            !gate_resp_text.contains(needle),
            "GateResponse leaked {needle:?}: {gate_resp_text}"
        );
    }

    let agent_st = format!("{:?}", h.agent_status());
    for needle in &forbidden {
        assert!(
            !agent_st.contains(needle),
            "agent_status leaked {needle:?}: {agent_st}"
        );
    }

    let agent_snap = h
        .kernel
        .agent_snapshot(UnitRequest { unit: UNIT.into() })
        .unwrap();
    let snap_text = format!(
        "{:?} {:?}",
        agent_snap.state,
        agent_snap
            .comparison
            .as_ref()
            .map(|res| res.as_ref().map(|r| r.to_json()))
    );
    for needle in &forbidden {
        assert!(
            !snap_text.contains(needle),
            "agent_snapshot leaked {needle:?}: {snap_text}"
        );
    }

    let agent_ver = h.kernel.agent_compare(request()).unwrap();
    let ver_text = agent_ver.to_json().to_string();
    for needle in &forbidden {
        assert!(
            !ver_text.contains(needle),
            "agent_compare leaked {needle:?}: {ver_text}"
        );
    }
}
