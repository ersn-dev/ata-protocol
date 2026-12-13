//! Project state (ADR-019). Owned by the state slice.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::str::FromStr;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::Sha256;

use crate::api::{ApiError, ErrorCode};
use crate::json::{canonical_json, digest, is_digest, parse_strict};
use crate::sides::is_identifier;
use crate::value::MAX_SAFE_INT;

mod log;
pub use log::*;

/// Session document schema id.
pub const SESSION_SCHEMA: &str = "urn:ata-protocol:schema:session:1";

/// One session side: the installed tool that serves it and the side's opaque ID.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SideBinding {
    /// Installed tool whose manifest serves this side.
    pub tool: String,
    /// Opaque side ID pinned at enrollment; never compared to a fixed value.
    pub side: String,
}

/// Persistent configuration and project identity.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    /// Session schema id.
    pub schema: String,
    /// Random project id, 32 lowercase hexadecimal digits.
    pub project_id: String,
    /// Original side binding.
    pub original: SideBinding,
    /// Target side binding; a session pins exactly one target.
    pub target: SideBinding,
    /// Target workspace: a slash-separated directory relative to the project root.
    pub workspace: String,
}

impl Session {
    /// Encode as canonical JSON, without a line terminator.
    pub fn to_canonical(&self) -> String {
        canonical(self)
    }
}

impl FromStr for Session {
    type Err = ApiError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let value: Self = read(text)?;
        require(value.schema == SESSION_SCHEMA, "unknown session schema")?;
        require(hex(&value.project_id, 32), "invalid project id")?;
        require(
            [
                &value.original.tool,
                &value.original.side,
                &value.target.tool,
                &value.target.side,
            ]
            .into_iter()
            .all(|name| is_identifier(name)),
            "invalid tool or side identifier",
        )?;
        require(
            !value.workspace.contains(['\\', ':', '\0'])
                && value
                    .workspace
                    .split('/')
                    .all(|part| !matches!(part, "" | "..")),
            "workspace must be a project-relative directory",
        )?;
        Ok(value)
    }
}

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

    fn validate(&self) -> Result<(), ApiError> {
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

/// One baseline publication.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecordEntry {
    /// The unit id.
    pub unit: String,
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

/// A discovery commit: the complete set of distinct opaque unit ids.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverEvent {
    /// RFC 3339 UTC time.
    pub at: String,
    /// Unit ids in discovery order.
    pub units: Vec<String>,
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
    /// Outcome counts by status.
    pub counts: BTreeMap<String, u64>,
    /// Failures, empty on a pass.
    pub reasons: Vec<String>,
}

impl GateEvent {
    fn validate(&self) -> Result<(), ApiError> {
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

/// A private project-local HMAC key, intentionally not printable.
pub struct SigningKey([u8; 32]);

impl SigningKey {
    /// Wrap 32 octets of private key material.
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    fn mac(&self, text: &str) -> Hmac<Sha256> {
        let mut mac = Hmac::new_from_slice(&self.0).expect("HMAC accepts keys of any length");
        mac.update(text.as_bytes());
        mac
    }

    fn sign(&self, text: &str) -> String {
        let mut signature = String::with_capacity(76);
        signature.push_str("hmac-sha256:");
        for byte in self.mac(text).finalize().into_bytes() {
            write!(signature, "{byte:02x}").expect("writing to a string");
        }
        signature
    }

    fn verifies(&self, text: &str, signature: &str) -> bool {
        let Some(hex_value) = signature.strip_prefix("hmac-sha256:") else {
            return false;
        };
        if !hex(hex_value, 64) {
            return false;
        }
        let mut tag = [0; 32];
        for (i, byte) in tag.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex_value[2 * i..2 * i + 2], 16).expect("validated hex");
        }
        self.mac(text).verify_slice(&tag).is_ok()
    }
}

/// Project store; operations must be serialized even across independent handles.
pub trait Store {
    /// Read the persisted session without creating `.ata/` or `.ata/lock`.
    fn peek_session(&self) -> Result<Option<Session>, ApiError>;
    /// Try to acquire an exclusive transaction. Contention returns `locked` without waiting.
    fn lock(&self) -> Result<Box<dyn StoreTransaction>, ApiError>;
}

/// A content-addressed object staged for durable publication alongside a log event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedObject {
    /// Expected `sha256:` canonical digest.
    pub digest: String,
    /// Canonical text whose SHA-256 equals `digest`.
    pub text: String,
}

/// Persistent operations performed while an exclusive lock is held. Dropping it releases the lock.
pub trait StoreTransaction {
    /// Read the session, if initialized.
    fn session(&self) -> Result<Option<Session>, ApiError>;
    /// Generate a project id and key, and persist the session.
    fn initialize(
        &mut self,
        original: SideBinding,
        target: SideBinding,
        workspace: String,
    ) -> Result<Session, ApiError>;
    /// Read an immutable object by its expected `sha256:` digest.
    fn object(&self, digest: String) -> Result<Option<String>, ApiError>;
    /// Load the complete log and verify the chain against the local pin.
    fn history(&mut self) -> Result<History, ApiError>;
    /// Begin a locally authenticated suffix if authentication was lost.
    fn recover(&mut self, at: String) -> Result<(), ApiError>;
    /// Install objects durably, append the signed event, then advance the local pin.
    fn commit(&mut self, event: Event, objects: Vec<StagedObject>) -> Result<LogEvent, ApiError>;
    /// Generate `len` cryptographically secure random bytes.
    fn random_bytes(&self, len: usize) -> Result<Vec<u8>, ApiError>;
    /// Store a private artifact outside `.ata/` under `key`.
    fn put_private(&mut self, key: String, content: String) -> Result<(), ApiError>;
    /// Read a private artifact stored outside `.ata/` under `key`, if present.
    fn get_private(&self, key: String) -> Result<Option<String>, ApiError>;
}

fn read<T: DeserializeOwned>(text: &str) -> Result<T, ApiError> {
    let mut value = parse_strict(text).map_err(|err| invalid(err.to_string()))?;
    let mut pending = vec![&mut value];
    while let Some(value) = pending.pop() {
        match value {
            serde_json::Value::Number(_) => {
                // All numeric members of the state formats are unsigned integers.
                if let Some(n) = crate::value::safe_uint(value) {
                    *value = n.into();
                } else {
                    return Err(invalid("expected a nonnegative safe integer".into()));
                }
            }
            serde_json::Value::Array(items) => pending.extend(items),
            serde_json::Value::Object(members) => pending.extend(members.values_mut()),
            _ => {}
        }
    }
    T::deserialize(value).map_err(|err| invalid(err.to_string()))
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

fn canonical(value: &impl Serialize) -> String {
    let json = serde_json::to_value(value).expect("state events serialize");
    canonical_json(&json).expect("state events contain finite JSON numbers")
}

fn unsigned(event: &impl Serialize) -> String {
    let mut json = serde_json::to_value(event).expect("state events serialize");
    json.as_object_mut()
        .expect("event is an object")
        .remove("sig");
    canonical_json(&json).expect("state events contain finite JSON numbers")
}

fn invalid(message: String) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidStateFile,
        message,
    }
}

fn require(condition: bool, message: &str) -> Result<(), ApiError> {
    if condition {
        Ok(())
    } else {
        Err(invalid(message.into()))
    }
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn proposal_id(s: &str) -> bool {
    s.strip_prefix("p-").is_some_and(|n| {
        !n.starts_with('0') && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
    })
}

fn utc(s: &str) -> bool {
    let b = s.as_bytes();
    let numeric = |start: usize, len: usize| {
        b.get(start..start + len)?.iter().try_fold(0u32, |n, &b| {
            b.is_ascii_digit().then(|| n * 10 + u32::from(b - b'0'))
        })
    };
    let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) = (
        numeric(0, 4),
        numeric(5, 2),
        numeric(8, 2),
        numeric(11, 2),
        numeric(14, 2),
        numeric(17, 2),
    ) else {
        return false;
    };
    let days = match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    if b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
        || !(1..=days).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
        || second == 60 && (hour != 23 || minute != 59 || day != days)
    {
        return false;
    }
    let suffix = &s[19..];
    let suffix = if let Some(fraction) = suffix.strip_prefix('.') {
        let end = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if end == 0 {
            return false;
        }
        &fraction[end..]
    } else {
        suffix
    };
    matches!(suffix, "Z" | "z" | "+00:00")
}

#[cfg(test)]
mod tests;
