//! Project state: session, proposals, gate events, signing keys and the store interfaces (ADR-019).

use std::collections::BTreeMap;
use std::str::FromStr;

use hmac::{Hmac, KeyInit as _, Mac};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::Sha256;

use crate::api::{ApiError, ErrorCode};
use crate::decisions::DecisionMode;
use crate::json::{canonical_json, digest, is_digest, parse_strict, prefixed_hex};
use crate::scenario::is_name;
use crate::sides::DiscoveredUnit;
use crate::value::MAX_SAFE_INT;

pub use crate::log::*;

/// Session document schema id.
pub const SESSION_SCHEMA: &str = "urn:ata-protocol:schema:session:1";

/// Manifest snapshot descriptor schema id.
pub const MANIFEST_SNAPSHOT_SCHEMA: &str = "urn:ata-protocol:schema:manifest-snapshot:0";

/// Persistent configuration and project identity.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    /// Session schema id.
    pub schema: String,
    /// Random project id, 32 lowercase hexadecimal digits.
    pub project_id: String,
    /// Shared manifest name looked up in manifest search roots; mutually exclusive with `manifest`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_name: Option<String>,
    /// Project-relative slash path to a manifest; mutually exclusive with `manifest_name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<String>,
    /// Optional source pin restricting the session to one declared source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// One of the target names the tool's manifest declares; a session pins exactly one.
    pub target: String,
    /// Target workspace: a slash-separated directory relative to the project root.
    pub workspace: String,
    /// Whether the tool manifest and its bound files are snapshotted into `.ata/objects`
    /// (`None` in legacy sessions defaults to `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<bool>,
}

impl Session {
    /// Encode as canonical JSON, without a line terminator.
    pub fn to_canonical(&self) -> String {
        canonical(self)
    }

    /// Whether this session runs the tool from a pinned snapshot (defaults to `true` when omitted).
    pub fn is_snapshotted(&self) -> bool {
        self.snapshot.unwrap_or(true)
    }

    /// Human-readable manifest reference: the shared manifest name or the project-relative manifest path.
    pub fn tool_reference(&self) -> &str {
        self.manifest_name
            .as_deref()
            .or(self.manifest.as_deref())
            .expect("validated session specifies manifest_name or manifest")
    }
}

/// Parameters required to initialize a new persistent session in a store transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConfig {
    /// Shared manifest name, mutually exclusive with `manifest`.
    pub manifest_name: Option<String>,
    /// Project-relative slash path to a manifest, mutually exclusive with `manifest_name`.
    pub manifest: Option<String>,
    /// Optional source pin.
    pub source: Option<String>,
    /// Resolved target name.
    pub target: String,
    /// Project-relative target workspace directory.
    pub workspace: String,
    /// Whether the tool manifest and bound files are snapshotted.
    pub snapshot: bool,
}

/// One bound file captured in a tool snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotFileEntry {
    /// Manifest-relative portable slash path (may contain leading `..` segments).
    pub path: String,
    /// Content digest (`sha256:`) of the file bytes in `.ata/objects`.
    pub digest: String,
    /// Whether the file had executable permission when snapshotted.
    pub executable: bool,
}

/// Content-addressed snapshot of a manifest and its bound files.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSnapshot {
    /// Snapshot descriptor schema id (`urn:ata-protocol:schema:manifest-snapshot:0`).
    pub schema: String,
    /// Content digest (`sha256:`) of the raw manifest bytes in `.ata/objects`.
    pub manifest: String,
    /// Every file bound by the manifest, sorted by `path` and deduplicated.
    pub files: Vec<SnapshotFileEntry>,
}

impl ToolSnapshot {
    /// Encode as canonical JSON, without a line terminator.
    pub fn to_canonical(&self) -> String {
        canonical(self)
    }
}

impl FromStr for ToolSnapshot {
    type Err = ApiError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let value: Self = read(text)?;
        require(
            value.schema == MANIFEST_SNAPSHOT_SCHEMA,
            "unknown manifest snapshot schema",
        )?;
        require(is_digest(&value.manifest), "invalid manifest digest")?;
        let mut prev_path: Option<&str> = None;
        for file in &value.files {
            require(
                is_snapshot_rel_path(&file.path),
                "invalid snapshot file relative path",
            )?;
            require(is_digest(&file.digest), "invalid snapshot file digest")?;
            if let Some(prev) = prev_path {
                require(
                    prev < file.path.as_str(),
                    "snapshot files must be sorted and unique by path",
                )?;
            }
            prev_path = Some(&file.path);
        }
        Ok(value)
    }
}

fn is_project_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':', '\0'])
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn is_snapshot_rel_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':', '\0'])
        && path.split('/').all(|part| !matches!(part, "" | "."))
}

impl FromStr for Session {
    type Err = ApiError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let value: Self = read(text)?;
        require(value.schema == SESSION_SCHEMA, "unknown session schema")?;
        require(hex(&value.project_id, 32), "invalid project id")?;
        match (&value.manifest_name, &value.manifest) {
            (Some(name), None) => require(is_name(name), "invalid manifest_name")?,
            (None, Some(manifest)) => require(
                is_project_relative_path(manifest),
                "manifest must be a project-relative slash path",
            )?,
            _ => {
                return Err(invalid(
                    "session must specify exactly one of manifest_name or manifest".into(),
                ));
            }
        }
        if let Some(source) = &value.source {
            require(is_name(source), "invalid source name")?;
        }
        require(is_name(&value.target), "invalid target name")?;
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
    /// Take recorded inputs out of the active baseline.
    RemoveInputs,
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
    /// `remove-inputs`: the sorted, distinct scenario ids to remove.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub scenario_ids: Option<Vec<String>>,
    /// `remove-inputs`: sequence of the record event that set the active baseline's root.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub root: Option<u64>,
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

    pub(crate) fn validate(&self) -> Result<(), ApiError> {
        require(proposal_id(&self.id), "invalid proposal id")?;
        require(utc(&self.at), "invalid UTC time")?;
        require(
            self.action == Action::RemoveInputs
                || (self.scenario_ids.is_none() && self.root.is_none()),
            "invalid fields for proposal action",
        )?;
        require(
            match self.action {
                Action::RemoveInputs => {
                    self.scenario_ids.as_ref().is_some_and(|ids| {
                        !ids.is_empty()
                            && ids.iter().all(|id| is_digest(id))
                            && ids.is_sorted_by(|a, b| a < b)
                    }) && self
                        .root
                        .is_some_and(|seq| (1..=MAX_SAFE_INT).contains(&seq))
                        && self.candidate_digest.is_none()
                        && self.replaces.is_none()
                        && self.contract_digest.is_none()
                        && self.prior_contract_digest.is_none()
                        && self.policy_digest.is_none()
                        && self.prior_policy_digest.is_none()
                }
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
    /// `None` for `remove-inputs`, which stages no object.
    pub fn artifact(&self) -> Option<&str> {
        self.candidate_digest
            .as_deref()
            .or(self.contract_digest.as_deref())
            .or(self.policy_digest.as_deref())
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
    /// The decision mode an approval was made under, `auto` or `skip`; absent when the user
    /// decided. A rejection never has it.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub mode: Option<DecisionMode>,
}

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
    /// The approved `re-record` or `remove-inputs` proposal consumed by this publication, when
    /// required.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub approval: Option<String>,
    /// For an addition, the digest of the baseline it extends, or null when `add_inputs`
    /// records a unit's first inputs. Never together with `approval`.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub extends: Option<Option<String>>,
    /// The distinct scenario ids an addition recorded as new, in recording order; present
    /// exactly when `extends` is.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub added: Option<Vec<String>>,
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
    /// Whether this gate run was forced with `--again` when no bound input had changed.
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        deserialize_with = "true_only"
    )]
    pub forced: bool,
    /// Outcome counts by status.
    pub counts: BTreeMap<String, u64>,
    /// Failures, empty on a pass.
    pub reasons: Vec<String>,
}

impl GateEvent {
    pub(crate) fn validate(&self) -> Result<(), ApiError> {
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

/// A private project-local HMAC key, intentionally not printable.
pub struct SigningKey([u8; 32]);

impl SigningKey {
    /// Wrap 32 octets of private key material.
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub(crate) fn mac(&self, text: &str) -> Hmac<Sha256> {
        let mut mac = Hmac::new_from_slice(&self.0).expect("HMAC accepts keys of any length");
        mac.update(text.as_bytes());
        mac
    }

    pub(crate) fn sign(&self, text: &str) -> String {
        prefixed_hex("hmac-sha256:", &self.mac(text).finalize().into_bytes())
    }

    pub(crate) fn verifies(&self, text: &str, signature: &str) -> bool {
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
    /// Expected `sha256:` digest of `bytes`.
    pub digest: String,
    /// Raw bytes whose SHA-256 equals `digest`.
    pub bytes: Vec<u8>,
}

impl StagedObject {
    /// Stage UTF-8 text under its `sha256:` digest.
    pub fn text(digest: String, text: String) -> Self {
        Self {
            digest,
            bytes: text.into_bytes(),
        }
    }

    /// Stage raw bytes under their `sha256:` digest.
    pub fn bytes(digest: String, bytes: Vec<u8>) -> Self {
        Self { digest, bytes }
    }
}

/// Persistent operations performed while an exclusive lock is held. Dropping it releases the lock.
pub trait StoreTransaction {
    /// Read the session, if initialized.
    fn session(&self) -> Result<Option<Session>, ApiError>;
    /// Generate a project id and key, and persist the session.
    fn initialize(&mut self, config: SessionConfig) -> Result<Session, ApiError>;
    /// Read an immutable UTF-8 object by its expected `sha256:` digest.
    fn object(&self, digest: String) -> Result<Option<String>, ApiError>;
    /// Read an immutable raw byte object by its expected `sha256:` digest.
    fn object_bytes(&self, digest: String) -> Result<Option<Vec<u8>>, ApiError>;
    /// Load the complete log and verify the chain against the local pin.
    fn history(&mut self) -> Result<History, ApiError>;
    /// Begin a locally authenticated suffix if authentication was lost.
    fn recover(&mut self, at: String) -> Result<(), ApiError>;
    /// Install immutable objects durably, replacing damaged ones. Without an event that names
    /// it, an object has no authority.
    fn store_objects(&mut self, objects: Vec<StagedObject>) -> Result<(), ApiError>;
    /// Install objects durably, append the signed event, then advance the local pin.
    fn commit(&mut self, event: Event, objects: Vec<StagedObject>) -> Result<LogEvent, ApiError>;
    /// Generate `len` cryptographically secure random bytes.
    fn random_bytes(&self, len: usize) -> Result<Vec<u8>, ApiError>;
    /// Store a private artifact outside `.ata/` under `key`.
    fn put_private(&mut self, key: String, content: String) -> Result<(), ApiError>;
    /// Read a private artifact stored outside `.ata/` under `key`, if present.
    fn get_private(&self, key: String) -> Result<Option<String>, ApiError>;
}

pub(crate) fn read<T: DeserializeOwned>(text: &str) -> Result<T, ApiError> {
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

pub(crate) fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

pub(crate) fn true_only<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<bool, D::Error> {
    if bool::deserialize(deserializer)? {
        Ok(true)
    } else {
        Err(serde::de::Error::custom("expected true"))
    }
}

pub(crate) fn canonical(value: &impl Serialize) -> String {
    let json = serde_json::to_value(value).expect("state events serialize");
    canonical_json(&json).expect("state events contain finite JSON numbers")
}

pub(crate) fn unsigned(event: &impl Serialize) -> String {
    let mut json = serde_json::to_value(event).expect("state events serialize");
    json.as_object_mut()
        .expect("event is an object")
        .remove("sig");
    canonical_json(&json).expect("state events contain finite JSON numbers")
}

pub(crate) fn invalid(message: String) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidStateFile,
        message,
    }
}

pub(crate) fn require(condition: bool, message: &str) -> Result<(), ApiError> {
    if condition {
        Ok(())
    } else {
        Err(invalid(message.into()))
    }
}

pub(crate) fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn proposal_id(s: &str) -> bool {
    s.strip_prefix("p-").is_some_and(|n| {
        !n.starts_with('0') && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
    })
}

pub(crate) fn utc(s: &str) -> bool {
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
mod tests {
    use super::*;
    use serde_json::Value as Json;

    fn fixture() -> Json {
        parse_strict(include_str!("../../../conformance/state/cases.json")).unwrap()
    }

    fn key() -> SigningKey {
        let hex = fixture()["key_hex"].as_str().unwrap().to_owned();
        let mut key = [0; 32];
        for (byte, pair) in key.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
        }
        SigningKey::new(key)
    }

    #[test]
    fn signatures_bind_the_whole_canonical_line() {
        let key = key();
        let other = SigningKey::new([255; 32]);
        for vector in fixture()["hmac"].as_array().unwrap() {
            let name = vector["name"].as_str().unwrap();
            let input = vector["signing_input"].as_str().unwrap();
            assert_eq!(
                key.sign(input),
                vector["signature"].as_str().unwrap(),
                "{name}"
            );
            let line: LogEvent = vector["line"].as_str().unwrap().parse().unwrap();
            assert_eq!(
                line.to_canonical(),
                vector["line"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(
                line.head().to_canonical(),
                vector["head"].as_str().unwrap(),
                "{name}"
            );
            assert!(line.authenticates(&key), "{name}");
            assert!(!line.authenticates(&other), "{name}");
            let previous = Head {
                seq: line.seq - 1,
                digest: line.prev_digest.clone().unwrap(),
            };
            assert_eq!(
                LogEvent::new(line.event.clone(), Some(previous), &key).unwrap(),
                line
            );
            let mut changed = line.clone();
            changed.seq += 1;
            assert!(!changed.authenticates(&key), "{name}: sequence is signed");
        }
    }
}
