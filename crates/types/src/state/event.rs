//! Log event bodies: record, reproduce, discover and gate.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{present, require, utc};
use crate::api::ApiError;
use crate::json::is_digest;
use crate::sides::DiscoveredUnit;

/// One baseline publication.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecordEntry {
    /// The unit id.
    pub unit: String,
    /// The source name used when recording the unit.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub source: Option<String>,
    /// Digest of the canonical baseline set.
    pub baseline_digest: String,
    /// The approved `re-record` proposal consumed by this publication, when required.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub approval: Option<String>,
}

/// One atomic batch of baseline publications with distinct units.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecordEvent {
    /// RFC 3339 UTC time.
    pub at: String,
    /// Publications in request order.
    pub baselines: Vec<RecordEntry>,
}

/// A signed baseline reproduction record for a unit, optionally capturing original fingerprints.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReproduceEvent {
    /// RFC 3339 UTC time.
    pub at: String,
    /// Unit id.
    pub unit: String,
    /// Digest of the reproduced canonical baseline set.
    pub baseline_digest: String,
    /// Original revision verified during reproduction.
    pub original_revision: String,
    /// Digest of the staged original fingerprint set, if captured.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub fingerprints_digest: Option<String>,
    /// Digest of the staged original replay observation records.
    pub original_observations_digest: String,
}

/// A discovery commit: the complete set of distinct opaque unit ids and their sources.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverEvent {
    /// RFC 3339 UTC time.
    pub at: String,
    /// Discovered units in discovery order.
    pub units: Vec<DiscoveredUnit>,
}

/// Evidence carried by a signed gate log line. The report object holds the details.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GateEvent {
    /// Unit id.
    pub unit: String,
    /// RFC 3339 UTC time.
    pub at: String,
    /// The kernel verdict.
    pub passed: bool,
    /// Digest of the gate inputs: the unit, session and side identities.
    pub inputs_digest: String,
    /// Trusted baseline set used, if resolved.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub baseline_digest: Option<String>,
    /// Active approved contract used; absent for the implicit all-preserve contract.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub contract_digest: Option<String>,
    /// Active approved gate policy used; absent for the implicit policy.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub policy_digest: Option<String>,
    /// Original revision at the start of the gate, if available.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub original_revision: Option<String>,
    /// Target revision prepared by the gate, if available.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub target_revision: Option<String>,
    /// The frozen plan, if built.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub plan_digest: Option<String>,
    /// The full target observation records in receipt order, if replay was reached.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub observations_digest: Option<String>,
    /// The evidence report.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub report_digest: Option<String>,
    /// Revealed sealed scenario batch published by this gate, if any.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub revealed_digest: Option<String>,
    /// Outcome counts by status.
    pub counts: BTreeMap<String, u64>,
    /// Failures, empty on a pass.
    pub reasons: Vec<String>,
}

impl GateEvent {
    pub(super) fn validate(&self) -> Result<(), ApiError> {
        require(utc(&self.at), "invalid UTC time")?;
        require(
            is_digest(&self.inputs_digest)
                && [
                    &self.baseline_digest,
                    &self.contract_digest,
                    &self.policy_digest,
                    &self.plan_digest,
                    &self.observations_digest,
                    &self.report_digest,
                    &self.revealed_digest,
                ]
                .into_iter()
                .all(|d| d.as_deref().is_none_or(is_digest)),
            "invalid gate digest",
        )?;
        require(
            self.counts.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "match"
                        | "differs-as-allowed"
                        | "excluded"
                        | "meets-new-expectation"
                        | "meets-requirement"
                        | "mismatch"
                        | "missing"
                        | "not-run"
                )
            }),
            "invalid gate count status",
        )?;
        require(
            if self.passed {
                self.reasons.is_empty()
                    && ((self.baseline_digest.is_some() && self.original_revision.is_some())
                        || (self.baseline_digest.is_none()
                            && self.original_revision.is_none()
                            && self.contract_digest.is_some()))
                    && self.target_revision.is_some()
                    && self.plan_digest.is_some()
                    && self.observations_digest.is_some()
                    && self.report_digest.is_some()
            } else {
                !self.reasons.is_empty()
            },
            "invalid fields for gate outcome",
        )
    }
}
