//! Hidden partition: unbiased sampling from store randomness, and the unit's persisted partition,
//! reused by every gate and agent view and changed as little as a new binding allows.

use std::collections::BTreeSet;

use ata_types::api::{ApiError, ErrorCode};
use ata_types::json::{
    canonical_json, digest, parse_strict, serde_json::Value as Json, serde_json::json,
};
use ata_types::scenario::Scenario;
use ata_types::state::StoreTransaction;

use crate::context::Baseline;
use crate::error;

fn sample_index(tx: &dyn StoreTransaction, bound: usize) -> Result<usize, ApiError> {
    if bound <= 1 {
        return Ok(0);
    }
    let bound = bound as u64;
    let limit = (u64::MAX / bound) * bound;
    loop {
        let bytes = tx.random_bytes(8)?;
        let arr: [u8; 8] = bytes.try_into().map_err(|_| {
            error(
                ErrorCode::StorageFailure,
                "random_bytes returned wrong length",
            )
        })?;
        let value = u64::from_le_bytes(arr);
        if value < limit {
            return Ok((value % bound) as usize);
        }
    }
}

fn sample_hidden(
    tx: &dyn StoreTransaction,
    eligible_ids: &[String],
    k: usize,
) -> Result<Vec<String>, ApiError> {
    let mut pool = eligible_ids.to_vec();
    let n = pool.len();
    for i in 0..k {
        let offset = sample_index(tx, n - i)?;
        pool.swap(i, i + offset);
    }
    pool.truncate(k);
    pool.sort();
    Ok(pool)
}

/// Distinct scenario ids in canonical order.
pub(super) fn distinct_ids(scenarios: &[Scenario]) -> Vec<String> {
    scenarios
        .iter()
        .map(|scenario| scenario.scenario_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Kernel-private key of the unit's hidden partition and the inputs that fix it.
///
/// The partition is fixed once per binding and reused by every later gate and agent view,
/// so neither repeated gating nor added inputs can expose a different visible complement.
fn partition_binding(
    unit: &str,
    policy: Option<&str>,
    contract: Option<&str>,
    baseline: Option<&Baseline>,
    k: u64,
) -> (String, Json) {
    let eligible_ids = eligible_ids(baseline);
    let eligible = digest(canonical_json(&json!(eligible_ids)).expect("ids are canonicalizable"));
    let binding = json!({
        "unit": unit,
        "policy": policy,
        "contract": contract,
        "root": baseline.map(|baseline| baseline.root),
        "eligible": eligible,
        "count": k,
    });
    (format!("hidden-{}", &digest(unit)[7..]), binding)
}

/// The scenarios a partition may hide; none without a baseline.
pub(super) fn eligible_ids(baseline: Option<&Baseline>) -> &[String] {
    baseline.map_or(&[], |baseline| &baseline.eligible)
}

/// The persisted partition, if it was fixed for this binding; a malformed record is a state
/// error, never a reason to draw again.
pub(crate) fn persisted_partition(
    tx: &dyn StoreTransaction,
    unit: &str,
    policy: Option<&str>,
    contract: Option<&str>,
    baseline: Option<&Baseline>,
    k: u64,
) -> Result<Option<BTreeSet<String>>, ApiError> {
    let (key, binding) = partition_binding(unit, policy, contract, baseline, k);
    Ok(
        match read_partition(tx, key, &binding, eligible_ids(baseline), k)? {
            Persisted::Current(ids) => Some(ids),
            Persisted::Former(_) => None,
        },
    )
}

enum Persisted {
    /// The partition of this binding.
    Current(BTreeSet<String>),
    /// What the unit's partition hid under its former binding; empty before the first draw.
    Former(BTreeSet<String>),
}

fn read_partition(
    tx: &dyn StoreTransaction,
    key: String,
    binding: &Json,
    eligible_ids: &[String],
    k: u64,
) -> Result<Persisted, ApiError> {
    let Some(text) = tx.get_private(key)? else {
        return Ok(Persisted::Former(BTreeSet::new()));
    };
    let malformed = || {
        error(
            ErrorCode::InvalidStateFile,
            "invalid hidden partition record",
        )
    };
    let record = parse_strict(&text).map_err(|_| malformed())?;
    let bound = record.get("binding").ok_or_else(malformed)?;
    if bound.get("unit") != binding.get("unit") {
        return Err(malformed());
    }
    let ids = record
        .get("hidden_ids")
        .and_then(Json::as_array)
        .ok_or_else(malformed)?;
    // A record from before the binding held the count is this partition if it has that many.
    let current = bound == binding
        || ids.len() as u64 == k && {
            let mut uncounted = binding.clone();
            if let Some(members) = uncounted.as_object_mut() {
                members.remove("count");
            }
            *bound == uncounted
        };
    let mut hidden = BTreeSet::new();
    for id in ids {
        let id = id.as_str().ok_or_else(malformed)?;
        let canonical_next = hidden.last().is_none_or(|last: &String| last.as_str() < id);
        if !canonical_next
            || current
                && eligible_ids
                    .binary_search_by(|e| e.as_str().cmp(id))
                    .is_err()
        {
            return Err(malformed());
        }
        hidden.insert(id.to_owned());
    }
    if !current {
        return Ok(Persisted::Former(hidden));
    }
    if hidden.len() as u64 != k {
        return Err(malformed());
    }
    Ok(Persisted::Current(hidden))
}

/// Reuse the partition persisted for these bound inputs, or fix it first: what the unit's last
/// partition hid stays hidden, and only what is missing or too many is drawn (verification §6.2).
pub(super) fn hidden_partition(
    tx: &mut dyn StoreTransaction,
    unit: &str,
    policy: Option<&str>,
    contract: Option<&str>,
    baseline: Option<&Baseline>,
    k: u64,
) -> Result<BTreeSet<String>, ApiError> {
    let (key, binding) = partition_binding(unit, policy, contract, baseline, k);
    let eligible_ids = eligible_ids(baseline);
    let former = match read_partition(tx, key.clone(), &binding, eligible_ids, k)? {
        Persisted::Current(ids) => return Ok(ids),
        Persisted::Former(ids) => ids,
    };
    let k = k as usize;
    let (mut ids, others): (Vec<String>, Vec<String>) = eligible_ids
        .iter()
        .cloned()
        .partition(|id| former.contains(id));
    if ids.len() > k {
        ids = sample_hidden(tx, &ids, k)?;
    } else {
        ids.extend(sample_hidden(tx, &others, k - ids.len())?);
        ids.sort();
    }
    let record = json!({"binding": binding, "hidden_ids": ids});
    tx.put_private(
        key,
        canonical_json(&record).expect("partition record is canonicalizable"),
    )?;
    Ok(ids.into_iter().collect())
}
