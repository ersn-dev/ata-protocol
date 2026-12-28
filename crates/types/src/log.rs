//! Signed event log: log events, the hash chain, history verification and the verification context.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::api::ApiError;
use crate::decisions::DecisionMode;
use crate::json::{canonical_json, digest, is_digest};
use crate::scenario::is_name;
use crate::sides::SideIdentity;
use crate::state::*;
use crate::value::MAX_SAFE_INT;

/// The transition body of a signed log line.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum Event {
    /// Unit id publication.
    Discover(DiscoverEvent),
    /// Baseline publication.
    Record(RecordEvent),
    /// A proposal for user review.
    Propose(Proposal),
    /// An approval by the user, or under a decision mode.
    Approve(Decision),
    /// A user rejection.
    Reject(Decision),
    /// The user set the decision mode.
    Mode(ModeEvent),
    /// Gate result.
    Gate(GateEvent),
    /// An agent asked for `--again` under `ask` mode while nothing bound had changed.
    RerunRefused(RerunRefusedEvent),
    /// Tool snapshot pin or replacement.
    Snapshot(SnapshotEvent),
    /// Baseline reproduction on the original side.
    Reproduce(ReproduceEvent),
    /// Start a new authenticated suffix after local authority was lost.
    Recover(RecoveryEvent),
}

impl Event {
    /// Encode the transition body, without chain metadata or a line terminator.
    pub fn to_canonical(&self) -> String {
        canonical(self)
    }

    fn validate(&self) -> Result<(), ApiError> {
        match self {
            Self::Discover(event) => {
                require(utc(&event.at), "invalid UTC time")?;
                let mut units = BTreeSet::new();
                require(
                    event.units.iter().all(|unit| {
                        !unit.id.is_empty()
                            && (unit.source.is_empty() || is_name(&unit.source))
                            && units.insert(&unit.id)
                    }),
                    "discovered unit ids must be distinct and nonempty with valid source names",
                )
            }
            Self::Record(event) => {
                require(utc(&event.at), "invalid UTC time")?;
                let mut units = BTreeSet::new();
                require(
                    !event.baselines.is_empty()
                        && event.baselines.iter().all(|entry| {
                            is_digest(&entry.baseline_digest)
                                && units.insert(&entry.unit)
                                && entry.source.as_deref().is_none_or(is_name)
                                && entry.approval.as_deref().is_none_or(proposal_id)
                                && entry.extends.as_ref().is_none_or(|extends| {
                                    // An approved entry can be a unit's first inputs, but it
                                    // never extends a baseline.
                                    extends.as_deref().is_none_or(|digest| {
                                        entry.approval.is_none() && is_digest(digest)
                                    })
                                })
                                && entry.extends.is_some() == entry.added.is_some()
                                && entry.added.as_ref().is_none_or(|ids| {
                                    let mut distinct = BTreeSet::new();
                                    !ids.is_empty()
                                        && ids.iter().all(|id| is_digest(id) && distinct.insert(id))
                                })
                        }),
                    "invalid or duplicate baseline publication",
                )
            }
            Self::Propose(p) => p.validate(),
            Self::Approve(d) | Self::Reject(d) => {
                require(proposal_id(&d.proposal), "invalid proposal id")?;
                require(is_digest(&d.proposal_digest), "invalid proposal digest")?;
                require(utc(&d.at), "invalid UTC time")?;
                require(
                    d.mode.is_none()
                        || matches!(self, Self::Approve(_)) && d.mode != Some(DecisionMode::Ask),
                    "only an approval can name a decision mode, and only `auto` or `skip`",
                )
            }
            Self::Mode(event) => require(utc(&event.at), "invalid UTC time"),
            Self::Gate(event) => event.validate(),
            Self::RerunRefused(event) => {
                require(utc(&event.at), "invalid UTC time")?;
                require(
                    event.mode == DecisionMode::Ask,
                    "rerun-refused applies only under decision mode `ask`",
                )
            }
            Self::Snapshot(event) => {
                require(utc(&event.at), "invalid UTC time")?;
                require(is_digest(&event.snapshot_digest), "invalid snapshot digest")?;
                require(
                    event.replaces.as_deref().is_none_or(is_digest),
                    "invalid prior snapshot digest",
                )
            }
            Self::Reproduce(event) => {
                require(utc(&event.at), "invalid UTC time")?;
                require(is_digest(&event.baseline_digest), "invalid baseline digest")?;
                require(
                    !event.original_revision.is_empty(),
                    "original revision must be non-empty",
                )?;
                require(
                    event.fingerprints_digest.as_deref().is_none_or(is_digest),
                    "invalid fingerprints digest",
                )?;
                require(
                    is_digest(&event.original_observations_digest),
                    "invalid original observations digest",
                )
            }
            Self::Recover(event) => {
                require(utc(&event.at), "invalid UTC time")?;
                if let Some(head) = &event.replaces {
                    head.validate()?;
                }
                Ok(())
            }
        }
    }
}

/// A position in the signed chain.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Head {
    /// One-based sequence number.
    pub seq: u64,
    /// Digest of the full canonical log line.
    pub digest: String,
}

impl Head {
    /// Encode the local checkpoint as canonical JSON.
    pub fn to_canonical(&self) -> String {
        canonical(self)
    }

    fn validate(&self) -> Result<(), ApiError> {
        require(
            (1..=MAX_SAFE_INT).contains(&self.seq) && is_digest(&self.digest),
            "invalid log head",
        )
    }
}

impl FromStr for Head {
    type Err = ApiError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let head: Self = read(text)?;
        head.validate()?;
        Ok(head)
    }
}

/// Why a project needs a new locally authenticated suffix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecoveryReason {
    /// No key enrolled for this canonical project path.
    UnknownKey,
    /// Complete log prefix is shorter than the pinned head.
    Rollback,
    /// The log contains a different digest at the pinned sequence.
    Fork,
}

impl RecoveryReason {
    /// A status explanation for untrusted history.
    pub fn description(self) -> &'static str {
        match self {
            Self::UnknownKey => "unauthenticated history: unknown local signing key",
            Self::Rollback => "unauthenticated history: log rolled back before the pinned head",
            Self::Fork => "unauthenticated history: log forked from the pinned head",
        }
    }
}

/// The decision mode that the user set for the project.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModeEvent {
    /// RFC 3339 UTC time.
    pub at: String,
    /// The mode in force from here on.
    pub mode: DecisionMode,
}

/// An agent attempted `--again` under `ask` mode when nothing bound had changed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RerunRefusedEvent {
    /// Unit id.
    pub unit: String,
    /// RFC 3339 UTC time.
    pub at: String,
    /// Decision mode in force (`ask`).
    pub mode: DecisionMode,
}

/// A tool snapshot pin or replacement recorded in the signed log.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotEvent {
    /// RFC 3339 UTC time.
    pub at: String,
    /// Digest of the canonical `ToolSnapshot` descriptor in `.ata/objects`.
    pub snapshot_digest: String,
    /// Digest of the prior snapshot descriptor replaced, or null for the initial pin.
    #[serde(deserialize_with = "nullable")]
    pub replaces: Option<String>,
}

/// An authenticated boundary; earlier approvals and gates are permanently out of scope.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryEvent {
    /// RFC 3339 UTC time.
    pub at: String,
    /// Why recovery was needed.
    pub reason: RecoveryReason,
    /// The previous local pin, or null when there was no pin.
    #[serde(deserialize_with = "nullable")]
    pub replaces: Option<Head>,
}

/// A signed, hash-chained log line.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct LogEvent {
    /// One-based sequence number.
    pub seq: u64,
    /// Digest of the preceding canonical line; null for sequence one.
    #[serde(deserialize_with = "nullable")]
    pub prev_digest: Option<String>,
    /// The transition.
    #[serde(flatten)]
    pub event: Event,
    /// HMAC of the canonical line with this member removed.
    pub sig: String,
}

impl LogEvent {
    /// Sign one event to append to the given head.
    pub fn new(event: Event, previous: Option<Head>, key: &SigningKey) -> Result<Self, ApiError> {
        let (seq, prev_digest) = if let Some(head) = previous {
            head.validate()?;
            (head.seq + 1, Some(head.digest))
        } else {
            (1, None)
        };
        let mut log = Self {
            seq,
            prev_digest,
            event,
            sig: String::new(),
        };
        log.event.validate()?;
        require(
            seq <= MAX_SAFE_INT,
            "log sequence exceeds the interoperable integer range",
        )?;
        log.sig = key.sign(&unsigned(&log));
        Ok(log)
    }

    /// Canonical text of this signed log line, excluding LF.
    pub fn to_canonical(&self) -> String {
        canonical(self)
    }

    /// Sequence and digest of this signed line.
    pub fn head(&self) -> Head {
        Head {
            seq: self.seq,
            digest: digest(self.to_canonical()),
        }
    }

    /// Test the signature with a local project key.
    pub fn authenticates(&self, key: &SigningKey) -> bool {
        key.verifies(&unsigned(self), &self.sig)
    }
}

impl FromStr for LogEvent {
    type Err = ApiError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let line: Self = read(text)?;
        require(
            (1..=MAX_SAFE_INT).contains(&line.seq)
                && if line.seq == 1 {
                    line.prev_digest.is_none()
                } else {
                    line.prev_digest.as_deref().is_some_and(is_digest)
                },
            "invalid log position",
        )?;
        require(
            line.sig
                .strip_prefix("hmac-sha256:")
                .is_some_and(|tag| hex(tag, 64)),
            "invalid log signature encoding",
        )?;
        line.event.validate()?;
        Ok(line)
    }
}

/// A structurally valid history and the part authenticated by the local enrollment.
#[derive(Debug, Clone)]
pub struct History {
    /// All complete lines, including any unauthenticated prefix.
    pub events: Vec<LogEvent>,
    /// First authenticated sequence; absent when a recovery boundary is needed.
    pub trusted_from: Option<u64>,
    /// Why local recovery is needed, or why the current authenticated suffix was begun.
    pub recovery: Option<RecoveryReason>,
    /// The decision mode in force; `ask` unless the authenticated part sets another one.
    pub mode: DecisionMode,
}

impl History {
    /// Verify chain links, the local pin, and in the locally authenticated suffix every HMAC and
    /// every approval made under a decision mode.
    pub fn verify(
        events: Vec<LogEvent>,
        key: Option<&SigningKey>,
        pin: Option<Head>,
    ) -> Result<Self, ApiError> {
        let mut previous: Option<Head> = None;
        let mut reached = pin.is_none();
        for line in &events {
            let seq = previous.as_ref().map_or(1, |head| head.seq + 1);
            require(
                line.seq == seq
                    && line.prev_digest.as_ref() == previous.as_ref().map(|head| &head.digest),
                "broken log chain",
            )?;
            let head = line.head();
            reached |= pin.as_ref() == Some(&head);
            previous = Some(head);
        }
        let Some(key) = key else {
            return Ok(Self {
                events,
                trusted_from: None,
                recovery: Some(RecoveryReason::UnknownKey),
                mode: DecisionMode::default(),
            });
        };
        let mut unresolved = if reached {
            None
        } else {
            let pin = pin.as_ref().expect("an unreached pin exists");
            Some(if previous.as_ref().is_none_or(|head| head.seq < pin.seq) {
                RecoveryReason::Rollback
            } else {
                RecoveryReason::Fork
            })
        };
        let mut boundary = None;
        if let Some(pin) = &pin
            && reached
        {
            boundary = events.iter().rev().find(|line| {
                line.seq <= pin.seq
                    && matches!(line.event, Event::Recover(_))
                    && line.authenticates(key)
            });
        }
        // An interrupted writer can leave a signed recovery line durable before the pin advances.
        // Accept it only if it names the pin that is still enrolled outside the checkout.
        if !reached || pin.is_none() {
            if let Some(line) = events.iter().rev().find(|line| {
                matches!(&line.event, Event::Recover(event) if event.replaces == pin)
                    && line.authenticates(key)
            }) {
                boundary = Some(line);
                unresolved = None;
            } else if pin.is_none() && events.first().is_some_and(|line| !line.authenticates(key)) {
                unresolved = Some(RecoveryReason::UnknownKey);
            }
        }
        let (trusted_from, recovery, mode) = if let Some(reason) = unresolved {
            (None, Some(reason), DecisionMode::default())
        } else {
            let start = boundary.map_or(1, |line| line.seq);
            let recovery = boundary.and_then(|line| match &line.event {
                Event::Recover(event) => Some(event.reason),
                _ => None,
            });
            for line in events.iter().filter(|line| line.seq >= start) {
                require(
                    line.authenticates(key),
                    "invalid signature in authenticated log",
                )?;
                require(
                    line.seq == start || !matches!(line.event, Event::Recover(_)),
                    "unexpected recovery boundary",
                )?;
            }
            let mode = verify_modes(events.iter().filter(|line| line.seq >= start))?;
            (Some(start), recovery, mode)
        };
        Ok(Self {
            events,
            trusted_from,
            recovery,
            mode,
        })
    }

    /// Whether a sequence belongs to the locally authenticated suffix.
    pub fn trusts(&self, seq: u64) -> bool {
        self.trusted_from.is_some_and(|start| seq >= start)
    }

    /// The complete log head, even when local authentication was lost.
    pub fn head(&self) -> Option<Head> {
        self.events.last().map(LogEvent::head)
    }
}

/// The decision mode in force after these authenticated lines. An approval that names a mode is
/// valid only while that mode is in force and covers the proposal (state-and-trust §6.4).
fn verify_modes<'a>(trusted: impl Iterator<Item = &'a LogEvent>) -> Result<DecisionMode, ApiError> {
    let mut mode = DecisionMode::default();
    let mut actions = BTreeMap::new();
    for line in trusted {
        match &line.event {
            Event::Mode(event) => mode = event.mode,
            Event::Propose(proposal) => {
                actions.insert(proposal.id.as_str(), proposal.action);
            }
            Event::Approve(decision) if decision.mode.is_some() => require(
                decision.mode == Some(mode)
                    && actions
                        .get(decision.proposal.as_str())
                        .is_some_and(|action| mode.covers(*action)),
                "an approval names a decision mode that was not in force or does not cover it",
            )?,
            _ => {}
        }
    }
    Ok(mode)
}

fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(deserializer)
}

/// Bind gate evidence to the exact unit, session, and negotiated sides.
pub fn verification_context(
    unit: &str,
    session: &Session,
    original: SideIdentity,
    target: SideIdentity,
) -> String {
    fn side(mut identity: SideIdentity) -> serde_json::Value {
        identity.observations.sort_unstable();
        identity.observations.dedup();
        serde_json::json!({
            "tool": identity.tool, "version": identity.version, "name": identity.name,
            "observations": identity.observations,
        })
    }
    let json = serde_json::json!({
        "unit": unit,
        "session": session,
        "original": side(original),
        "target": side(target),
    });
    digest(canonical_json(&json).expect("verification context is canonicalizable"))
}
