//! Proposals and the user decisions that act on them.

use serde::{Deserialize, Serialize};

use super::{Event, present, proposal_id, require, utc};
use crate::api::ApiError;
use crate::json::{digest, is_digest};
use crate::value::MAX_SAFE_INT;

/// Action requested by a proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    /// Publish a staged candidate baseline set, replacing the cited record (or none).
    ReRecord,
    /// Activate a candidate migration contract.
    SetContract,
    /// Activate a candidate gate policy.
    SetPolicy,
}

/// A proposal; it confers no authority without a subsequent trusted approval.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    /// Log-local proposal id.
    pub id: String,
    /// RFC 3339 UTC time.
    pub at: String,
    /// The unit id.
    pub unit: String,
    /// What the proposal asks to permit.
    pub action: Action,
    /// `re-record`: digest of the staged candidate baseline set.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub candidate_digest: Option<String>,
    /// `re-record`: sequence of the trusted record event replaced, or null if none.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub replaces: Option<Option<u64>>,
    /// `set-contract`: digest of the candidate contract.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub contract_digest: Option<String>,
    /// `set-contract`: digest of the active contract when proposed, or null on first adoption.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub prior_contract_digest: Option<Option<String>>,
    /// `set-policy`: digest of the candidate gate policy.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub policy_digest: Option<String>,
    /// `set-policy`: digest of the active gate policy when proposed, or null on first adoption.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub prior_policy_digest: Option<Option<String>>,
    /// Explanation presented to the user.
    pub reason: String,
}

impl Proposal {
    /// Digest of the complete canonical proposal event body.
    pub fn digest(&self) -> String {
        digest(Event::Propose(self.clone()).to_canonical())
    }

    pub(super) fn validate(&self) -> Result<(), ApiError> {
        require(proposal_id(&self.id), "invalid proposal id")?;
        require(utc(&self.at), "invalid UTC time")?;
        require(
            match self.action {
                Action::ReRecord => {
                    self.candidate_digest.as_deref().is_some_and(is_digest)
                        && self
                            .replaces
                            .is_some_and(|seq| seq.is_none_or(|n| (1..=MAX_SAFE_INT).contains(&n)))
                        && self.contract_digest.is_none()
                        && self.prior_contract_digest.is_none()
                        && self.policy_digest.is_none()
                        && self.prior_policy_digest.is_none()
                }
                Action::SetContract => {
                    self.contract_digest.as_deref().is_some_and(is_digest)
                        && self
                            .prior_contract_digest
                            .as_ref()
                            .is_some_and(|prior| prior.as_deref().is_none_or(is_digest))
                        && self.candidate_digest.is_none()
                        && self.replaces.is_none()
                        && self.policy_digest.is_none()
                        && self.prior_policy_digest.is_none()
                }
                Action::SetPolicy => {
                    self.policy_digest.as_deref().is_some_and(is_digest)
                        && self
                            .prior_policy_digest
                            .as_ref()
                            .is_some_and(|prior| prior.as_deref().is_none_or(is_digest))
                        && self.candidate_digest.is_none()
                        && self.replaces.is_none()
                        && self.contract_digest.is_none()
                        && self.prior_contract_digest.is_none()
                }
            },
            "invalid fields for proposal action",
        )
    }

    /// The object the proposal stages: the candidate baseline set, contract, or gate policy.
    pub fn artifact(&self) -> &str {
        self.candidate_digest
            .as_deref()
            .or(self.contract_digest.as_deref())
            .or(self.policy_digest.as_deref())
            .expect("validated proposal stages an artifact")
    }
}

/// The body of a user approval or rejection.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    /// Proposal id.
    pub proposal: String,
    /// Digest of the exact proposal approved or rejected.
    pub proposal_digest: String,
    /// RFC 3339 UTC time.
    pub at: String,
}
