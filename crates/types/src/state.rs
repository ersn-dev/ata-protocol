//! Repository state (ADR-019). Owned by the state slice.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::str::FromStr;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::Sha256;

use crate::api::{ApiError, ErrorCode};
use crate::json::{canonical_json, digest, parse_strict};

/// Session document schema id.
pub const SESSION_SCHEMA: &str = "urn:ata-protocol:schema:session:0";

/// Reference to one user-installed plugin role.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RoleBinding {
    /// Installed plugin name.
    pub plugin: String,
    /// Role id within the plugin.
    pub role: String,
}

/// Persistent configuration and repository identity.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    /// Session schema id.
    pub schema: String,
    /// Random repository id, 32 lowercase hexadecimal digits.
    pub repo_id: String,
    /// Source plugin and role.
    pub source: RoleBinding,
    /// Target plugin and role.
    pub target: RoleBinding,
    /// Slash-separated directory relative to the repository root.
    pub out: String,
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
        require(hex(&value.repo_id, 32), "invalid repository id")?;
        require(
            !value.source.plugin.is_empty()
                && !value.source.role.is_empty()
                && !value.target.plugin.is_empty()
                && !value.target.role.is_empty(),
            "empty plugin or role",
        )?;
        require(
            !value.out.contains(['\\', ':', '\0'])
                && value.out.split('/').all(|part| !matches!(part, "" | "..")),
            "out must be a repository-relative directory",
        )?;
        Ok(value)
    }
}

/// Action requested by a proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    /// Accept precisely one actual observation.
    Accept,
    /// Permit replacing the named baseline.
    ReRecord,
}

/// An unsigned proposal; it confers no authority on its own.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    /// Log-local proposal id.
    pub id: String,
    /// RFC 3339 UTC time.
    pub at: String,
    /// Unit id.
    pub unit: String,
    /// Baseline the proposal applies to.
    pub trace_hash: String,
    /// What the proposal asks to permit.
    pub action: Action,
    /// Required for `accept`, absent for `re-record`.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub case_id: Option<String>,
    /// Exact actual observation covered by an `accept`.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub observation_digest: Option<String>,
    /// Explanation presented to the user.
    pub reason: String,
}

impl Proposal {
    /// Digest of the complete canonical proposal event.
    pub fn digest(&self) -> String {
        digest(DecisionEvent::Propose(self.clone()).to_canonical())
    }

    fn validate(&self) -> Result<(), ApiError> {
        require(proposal_id(&self.id), "invalid proposal id")?;
        require(utc(&self.at), "invalid UTC time")?;
        require(is_digest(&self.trace_hash), "invalid trace digest")?;
        require(
            match self.action {
                Action::Accept => {
                    self.case_id.as_deref().is_some_and(is_digest)
                        && self.observation_digest.as_deref().is_some_and(is_digest)
                }
                Action::ReRecord => self.case_id.is_none() && self.observation_digest.is_none(),
            },
            "invalid fields for proposal action",
        )
    }
}

/// One user approval or rejection, whose signature is checked independently of parsing.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    /// Proposal id.
    pub proposal: String,
    /// Digest of the exact proposal approved or rejected.
    pub proposal_digest: String,
    /// RFC 3339 UTC time.
    pub at: String,
    /// HMAC-SHA256 signature; absence cannot confer authority.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub sig: Option<String>,
}

/// Decision log line.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum DecisionEvent {
    /// Proposal.
    Propose(Proposal),
    /// User approval.
    Approve(Decision),
    /// User rejection.
    Reject(Decision),
}

impl DecisionEvent {
    /// Encode as canonical JSON, without a line terminator.
    pub fn to_canonical(&self) -> String {
        canonical(self)
    }

    /// Sign an approval or a rejection. A proposal remains unsigned.
    pub fn sign(self, key: &SigningKey) -> Self {
        let signature = key.sign(&unsigned(&self));
        match self {
            Self::Approve(mut decision) => {
                decision.sig = Some(signature);
                Self::Approve(decision)
            }
            Self::Reject(mut decision) => {
                decision.sig = Some(signature);
                Self::Reject(decision)
            }
            proposal => proposal,
        }
    }

    /// Check a decision's signature and binding to the exact proposal.
    pub fn authenticates(&self, key: &SigningKey, proposal: &Proposal) -> bool {
        match self {
            Self::Approve(d) | Self::Reject(d) => {
                d.proposal == proposal.id
                    && d.proposal_digest == proposal.digest()
                    && d.sig
                        .as_deref()
                        .is_some_and(|sig| key.verifies(&unsigned(self), sig))
            }
            Self::Propose(_) => false,
        }
    }
}

impl FromStr for DecisionEvent {
    type Err = ApiError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let value: Self = read(text)?;
        match &value {
            Self::Propose(p) => p.validate()?,
            Self::Approve(d) | Self::Reject(d) => {
                require(proposal_id(&d.proposal), "invalid proposal id")?;
                require(is_digest(&d.proposal_digest), "invalid proposal digest")?;
                require(utc(&d.at), "invalid UTC time")?;
            }
        }
        Ok(value)
    }
}

/// Evidence for one committed baseline.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecordEntry {
    /// Unit id.
    pub unit: String,
    /// Canonical trace digest.
    pub trace_hash: String,
}

/// One atomic recording commit, possibly containing multiple baselines.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecordEvent {
    /// RFC 3339 UTC time.
    pub at: String,
    /// Traces committed together, in request order.
    pub traces: Vec<RecordEntry>,
}

/// A discovery commit.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverEvent {
    /// RFC 3339 UTC time.
    pub at: String,
    /// Canonical IDL digest.
    pub idl_hash: String,
}

/// Gate comparison counts; unavailable results count as neither matched nor accepted.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GateCounts {
    /// Number of baseline cases.
    pub cases: usize,
    /// Cases whose observations matched.
    pub matched: usize,
    /// Mismatches covered by an approval.
    pub accepted: usize,
}

/// Signed evidence of a gate attempt.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GateEvent {
    /// Unit id.
    pub unit: String,
    /// RFC 3339 UTC time.
    pub at: String,
    /// Whether all gate steps passed.
    pub passed: bool,
    /// Committed baseline digest, if there was one.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub trace_hash: Option<String>,
    /// Source revision observed at the start of the gate, if available.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub source_revision: Option<String>,
    /// Target revision built by the gate, if available.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub target_revision: Option<String>,
    /// Digest of the canonical sorted array of distinct proposal digests used by the gate.
    pub approvals_digest: String,
    /// Cases recorded, matched, and accepted.
    pub counts: GateCounts,
    /// Failures, empty on a pass.
    pub reasons: Vec<String>,
    /// HMAC-SHA256 signature; absence cannot confer authority.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub sig: Option<String>,
}

impl GateEvent {
    /// Sign this gate event, replacing any previous signature.
    pub fn sign(mut self, key: &SigningKey) -> Self {
        self.sig = Some(key.sign(&unsigned(&AuditEvent::Gate(self.clone()))));
        self
    }

    /// Check this gate's signature.
    pub fn authenticates(&self, key: &SigningKey) -> bool {
        self.sig
            .as_deref()
            .is_some_and(|sig| key.verifies(&unsigned(&AuditEvent::Gate(self.clone())), sig))
    }

    /// Digest the canonical sorted array of distinct proposal digests actually used.
    pub fn approvals_digest(digests: BTreeSet<String>) -> String {
        digest(canonical(&digests))
    }

    fn validate(&self) -> Result<(), ApiError> {
        require(utc(&self.at), "invalid UTC time")?;
        require(
            self.trace_hash.as_deref().is_none_or(is_digest) && is_digest(&self.approvals_digest),
            "invalid gate digest",
        )?;
        let checked = self.counts.matched.checked_add(self.counts.accepted);
        require(
            checked.is_some_and(|n| n <= self.counts.cases),
            "invalid gate counts",
        )?;
        require(
            if self.passed {
                self.reasons.is_empty()
                    && self.trace_hash.is_some()
                    && self.source_revision.is_some()
                    && self.target_revision.is_some()
                    && self.counts.cases > 0
                    && checked == Some(self.counts.cases)
            } else {
                !self.reasons.is_empty()
            },
            "invalid fields for gate outcome",
        )
    }
}

/// Audit log line, including artifact commit events.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum AuditEvent {
    /// IDL publication.
    Discover(DiscoverEvent),
    /// Trace publication.
    Record(RecordEvent),
    /// Gate result.
    Gate(GateEvent),
}

impl AuditEvent {
    /// Encode as canonical JSON, without a line terminator.
    pub fn to_canonical(&self) -> String {
        canonical(self)
    }

    /// Extract artifacts this event commits and their expected canonical digests.
    pub fn into_artifact_commits(self) -> Vec<ArtifactCommit> {
        match self {
            Self::Discover(event) => vec![ArtifactCommit {
                artifact: Artifact::Idl,
                digest: event.idl_hash,
            }],
            Self::Record(event) => event
                .traces
                .into_iter()
                .map(|entry| ArtifactCommit {
                    artifact: Artifact::Trace(entry.unit),
                    digest: entry.trace_hash,
                })
                .collect(),
            Self::Gate(_) => Vec::new(),
        }
    }
}

impl FromStr for AuditEvent {
    type Err = ApiError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let value: Self = read(text)?;
        match &value {
            Self::Discover(event) => {
                require(utc(&event.at), "invalid UTC time")?;
                require(is_digest(&event.idl_hash), "invalid IDL digest")?;
            }
            Self::Record(event) => {
                require(utc(&event.at), "invalid UTC time")?;
                let mut units = BTreeSet::new();
                require(
                    !event.traces.is_empty()
                        && event
                            .traces
                            .iter()
                            .all(|entry| is_digest(&entry.trace_hash) && units.insert(&entry.unit)),
                    "invalid or duplicate trace commit",
                )?;
            }
            Self::Gate(event) => event.validate()?,
        }
        Ok(value)
    }
}

/// Artifact identity, independent of the storage layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Artifact {
    /// Discovered IDL.
    Idl,
    /// Baseline of the named unit.
    Trace(String),
}

/// Identity and expected canonical digest of a committed artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactCommit {
    /// Artifact to publish.
    pub artifact: Artifact,
    /// Digest named by its audit event.
    pub digest: String,
}

/// A private repository-local HMAC key, intentionally not printable.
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

/// Repository store; operations must be serialized even across independent handles.
pub trait Store {
    /// Try to acquire an exclusive transaction. Contention returns `locked` without waiting.
    fn lock(&self) -> Result<Box<dyn StoreTransaction>, ApiError>;
}

/// Persistent operations performed while an exclusive lock is held. Dropping it releases the lock.
pub trait StoreTransaction {
    /// Read the session, if initialized.
    fn session(&self) -> Result<Option<Session>, ApiError>;
    /// Generate a repository id and key, and persist the session.
    fn initialize(
        &mut self,
        source: RoleBinding,
        target: RoleBinding,
        out: String,
    ) -> Result<Session, ApiError>;
    /// Read an artifact's content. The kernel independently checks its commit and digest.
    fn artifact(&self, artifact: Artifact) -> Result<Option<String>, ApiError>;
    /// Read decision events in append order, including unauthenticated events.
    fn decisions(&self) -> Result<Vec<DecisionEvent>, ApiError>;
    /// Read audit events in append order, including unauthenticated gate events.
    fn audit(&self) -> Result<Vec<AuditEvent>, ApiError>;
    /// Append a decision event.
    fn append_decision(&mut self, event: DecisionEvent) -> Result<(), ApiError>;
    /// Write all named artifacts in event order, then append the commit event. A failed commit
    /// must not expose partial replacements to the next transaction.
    fn commit(&mut self, event: AuditEvent, contents: Vec<String>) -> Result<(), ApiError>;
    /// Read the local repository key; a repository copied from elsewhere may not have one.
    fn verification_key(&self, repo_id: String) -> Result<Option<SigningKey>, ApiError>;
    /// Get or create a local key to sign new evidence, without trusting earlier foreign evidence.
    fn signing_key(&mut self, repo_id: String) -> Result<SigningKey, ApiError>;
}

fn read<T: DeserializeOwned>(text: &str) -> Result<T, ApiError> {
    let value = parse_strict(text).map_err(|err| invalid(err.to_string()))?;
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

fn is_digest(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(|tail| hex(tail, 64))
}

fn proposal_id(s: &str) -> bool {
    s.strip_prefix("d-").is_some_and(|n| {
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
mod tests {
    use super::*;
    use serde_json::Value as Json;

    fn fixture() -> Json {
        parse_strict(include_str!("../../../conformance/state/cases.json")).unwrap()
    }

    fn schema(text: &str) -> jsonschema::Validator {
        jsonschema::validator_for(&parse_strict(text).unwrap()).unwrap()
    }

    #[test]
    fn state_files_conform_to_the_readers_and_schemas() {
        let session = schema(include_str!("../../../schemas/session.schema.json"));
        let decision = schema(include_str!("../../../schemas/decision.schema.json"));
        let audit = schema(include_str!("../../../schemas/audit.schema.json"));

        for case in fixture()["cases"].as_array().unwrap() {
            let input = case["input"].as_str().unwrap();
            let name = case["name"].as_str().unwrap();
            let (schema, canonical) = match case["format"].as_str().unwrap() {
                "session" => (&session, input.parse::<Session>().map(|v| v.to_canonical())),
                "decision" => (
                    &decision,
                    input.parse::<DecisionEvent>().map(|v| v.to_canonical()),
                ),
                "audit" => (
                    &audit,
                    input.parse::<AuditEvent>().map(|v| v.to_canonical()),
                ),
                other => panic!("unknown state format {other}"),
            };
            // Unlike the reader, a schema cannot see duplicate members of its input.
            let json: Json = serde_json::from_str(input).unwrap();
            match case["rejected_by"].as_str() {
                Some("schema") => {
                    assert!(!schema.is_valid(&json), "schema accepted {name}");
                    assert_eq!(
                        canonical.unwrap_err().code,
                        ErrorCode::InvalidStateFile,
                        "{name}"
                    );
                }
                Some("reader") => {
                    assert!(schema.is_valid(&json), "schema rejected {name}");
                    assert_eq!(
                        canonical.unwrap_err().code,
                        ErrorCode::InvalidStateFile,
                        "{name}"
                    );
                }
                None if case["valid"] == true => {
                    schema
                        .validate(&json)
                        .unwrap_or_else(|err| panic!("{name}: {err}"));
                    assert_eq!(
                        canonical.unwrap(),
                        case["canonical"].as_str().unwrap(),
                        "{name}"
                    );
                }
                _ => panic!("invalid fixture {name}"),
            }
        }
    }

    #[test]
    fn independent_signing_vectors_bind_the_entire_event() {
        let fixture = fixture();
        let mut key = [0; 32];
        for (byte, text) in key.iter_mut().zip(
            fixture["key_hex"]
                .as_str()
                .unwrap()
                .as_bytes()
                .as_chunks::<2>()
                .0,
        ) {
            *byte = u8::from_str_radix(std::str::from_utf8(text).unwrap(), 16).unwrap();
        }
        let key = SigningKey::new(key);
        let other_key = SigningKey::new([255; 32]);
        for vector in fixture["hmac"].as_array().unwrap() {
            let input = vector["signing_input"].as_str().unwrap();
            let expected = vector["signed_event"].as_str().unwrap();
            assert_eq!(key.sign(input), vector["signature"].as_str().unwrap());
            if vector["format"] == "decision" {
                let DecisionEvent::Propose(mut proposal) =
                    vector["proposal"].as_str().unwrap().parse().unwrap()
                else {
                    panic!("expected proposal")
                };
                assert_eq!(
                    proposal.digest(),
                    vector["proposal_digest"].as_str().unwrap()
                );
                let unsigned: DecisionEvent = input.parse().unwrap();
                assert!(!unsigned.authenticates(&key, &proposal));
                assert_eq!(unsigned.sign(&key).to_canonical(), expected);
                let signed: DecisionEvent = expected.parse().unwrap();
                assert!(signed.authenticates(&key, &proposal));
                assert!(!signed.authenticates(&other_key, &proposal));
                proposal.reason.push('!');
                assert!(!signed.authenticates(&key, &proposal));
            } else {
                let AuditEvent::Gate(unsigned) = input.parse().unwrap() else {
                    panic!("expected gate")
                };
                assert!(!unsigned.authenticates(&key));
                assert_eq!(
                    AuditEvent::Gate(unsigned.sign(&key)).to_canonical(),
                    expected
                );
                let AuditEvent::Gate(mut signed) = expected.parse().unwrap() else {
                    panic!("expected gate")
                };
                assert!(signed.authenticates(&key));
                assert!(!signed.authenticates(&other_key));
                signed.unit.push('!');
                assert!(!signed.authenticates(&key));
            }
        }
    }
}
