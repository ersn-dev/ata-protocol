use super::*;
use crate::protocol::RoleIdentity;
use crate::scenario::OBSERVATION;
use crate::value::{Shape, canonical_document};

const REPORT: Shape = Shape::Object(
    &[(
        "arms",
        Shape::Array(&Shape::Object(
            &[(
                "points",
                Shape::Array(&Shape::Object(
                    &[
                        ("baseline", OBSERVATION),
                        ("port", OBSERVATION),
                        (
                            "outcomes",
                            Shape::Array(&Shape::Object(
                                &[("expectation", OBSERVATION)],
                                &Shape::Plain,
                            )),
                        ),
                    ],
                    &Shape::Plain,
                )),
            )],
            &Shape::Plain,
        )),
    )],
    &Shape::Plain,
);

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
    /// A user approval.
    Approve(Decision),
    /// A user rejection.
    Reject(Decision),
    /// Gate result.
    Gate(GateEvent),
    /// Start a new authenticated suffix after local authority was lost.
    Recover(RecoveryEvent),
}

impl Event {
    /// Encode the transition body, without chain metadata or a line terminator.
    pub fn to_canonical(&self) -> String {
        canonical(self)
    }

    /// Digests of objects to install before committing this event. For gates, the last
    /// object is the report, which can itself address the original replay records.
    pub fn artifact_digests(&self, contents: &[String]) -> Result<Vec<String>, ApiError> {
        Ok(match self {
            Self::Record(event) => event
                .baselines
                .iter()
                .map(|entry| entry.baseline.clone())
                .collect(),
            Self::Propose(proposal) => vec![proposal.artifact().to_owned()],
            Self::Gate(gate) => {
                let mut addresses: Vec<_> = [&gate.plan, &gate.observations]
                    .into_iter()
                    .flatten()
                    .cloned()
                    .collect();
                if let Some(report) = &gate.report {
                    let contents = contents
                        .last()
                        .ok_or_else(|| invalid("missing gate report".into()))?;
                    addresses.extend(original_observations(contents)?);
                    addresses.push(report.clone());
                }
                addresses
            }
            _ => Vec::new(),
        })
    }

    fn validate(&self) -> Result<(), ApiError> {
        match self {
            Self::Discover(event) => {
                require(utc(&event.at), "invalid UTC time")?;
                let mut units = BTreeSet::new();
                require(
                    event
                        .units
                        .iter()
                        .all(|unit| !unit.is_empty() && units.insert(unit)),
                    "discovered unit ids must be distinct and nonempty",
                )
            }
            Self::Record(event) => {
                require(utc(&event.at), "invalid UTC time")?;
                let mut units = BTreeSet::new();
                require(
                    !event.baselines.is_empty()
                        && event.baselines.iter().all(|entry| {
                            is_digest(&entry.baseline)
                                && units.insert(&entry.unit)
                                && entry.approval.as_deref().is_none_or(proposal_id)
                        }),
                    "invalid or duplicate baseline publication",
                )
            }
            Self::Propose(p) => p.validate(),
            Self::Approve(d) | Self::Reject(d) => {
                require(proposal_id(&d.proposal), "invalid proposal id")?;
                require(is_digest(&d.proposal_digest), "invalid proposal digest")?;
                require(utc(&d.at), "invalid UTC time")
            }
            Self::Gate(event) => event.validate(),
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

/// Reads the original replay address from an evidence report, when collected.
pub fn original_observations(report: &str) -> Result<Option<String>, ApiError> {
    let text = report;
    let report = parse_strict(text).map_err(|err| invalid(err.to_string()))?;
    let canonical = canonical_document(&report, &REPORT).map_err(invalid)?;
    require(canonical == text, "gate report is not canonical")?;
    report
        .get("original_observations")
        .map(|value| {
            value
                .as_str()
                .filter(|address| is_digest(address))
                .map(str::to_owned)
                .ok_or_else(|| invalid("invalid original observations digest".into()))
        })
        .transpose()
}

const MAX_SAFE_SEQ: u64 = 9_007_199_254_740_991;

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
            (1..=MAX_SAFE_SEQ).contains(&self.seq) && is_digest(&self.digest),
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

/// Why a repository needs a new locally authenticated suffix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryReason {
    /// No key enrolled for this canonical repository path.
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
            Self::UnknownKey => "unverifiable history: unknown local signing key",
            Self::Rollback => "unverifiable history: log rolled back before the pinned head",
            Self::Fork => "unverifiable history: log forked from the pinned head",
        }
    }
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
    pub prev: Option<String>,
    /// The transition.
    #[serde(flatten)]
    pub event: Event,
    /// HMAC of the canonical line with this member removed.
    pub sig: String,
}

impl LogEvent {
    /// Sign one event to append to the given head.
    pub fn new(event: Event, previous: Option<Head>, key: &SigningKey) -> Result<Self, ApiError> {
        let (seq, prev) = if let Some(head) = previous {
            head.validate()?;
            (head.seq + 1, Some(head.digest))
        } else {
            (1, None)
        };
        let mut log = Self {
            seq,
            prev,
            event,
            sig: String::new(),
        };
        log.event.validate()?;
        require(
            seq <= MAX_SAFE_SEQ,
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

    /// Test the signature with a local repository key.
    pub fn authenticates(&self, key: &SigningKey) -> bool {
        key.verifies(&unsigned(self), &self.sig)
    }
}

impl FromStr for LogEvent {
    type Err = ApiError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let line: Self = read(text)?;
        require(
            (1..=MAX_SAFE_SEQ).contains(&line.seq)
                && if line.seq == 1 {
                    line.prev.is_none()
                } else {
                    line.prev.as_deref().is_some_and(is_digest)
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
}

impl History {
    /// Verify chain links, the local pin and every HMAC in the locally authenticated suffix.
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
                line.seq == seq && line.prev.as_ref() == previous.as_ref().map(|head| &head.digest),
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
        let (trusted_from, recovery) = if let Some(reason) = unresolved {
            (None, Some(reason))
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
            (Some(start), recovery)
        };
        Ok(Self {
            events,
            trusted_from,
            recovery,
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

fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(deserializer)
}

/// Bind gate evidence to the exact scope, session, and negotiated roles.
pub fn verification_context(
    unit: &str,
    session: &Session,
    source: RoleIdentity,
    target: RoleIdentity,
) -> String {
    fn role(mut identity: RoleIdentity, target: bool) -> serde_json::Value {
        identity.observes.sort_unstable();
        identity.observes.dedup();
        let mut json = serde_json::json!({
            "plugin": identity.plugin, "version": identity.version, "role": identity.role,
            "observes": identity.observes,
        });
        if target {
            identity.checks.sort_unstable();
            identity.checks.dedup();
            json["checks"] = serde_json::json!(identity.checks);
        }
        json
    }
    let json = serde_json::json!({
        "unit": unit,
        "session": session,
        "source": role(source, false),
        "target": role(target, true),
    });
    digest(canonical_json(&json).expect("verification context is canonicalizable"))
}
