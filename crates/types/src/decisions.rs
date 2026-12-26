//! Decision modes and the report of who accepted what (state-and-trust §6.4, verification §4.5).

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::api::ApiError;
use crate::state::{
    Action, ModeEvent, RecoveryReason, canonical, present, proposal_id, read, require, utc,
};

/// Who decides proposals; the user sets it once per project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DecisionMode {
    /// Every proposal waits for the user.
    #[default]
    Ask,
    /// Contract proposals take effect at once.
    Auto,
    /// Every proposal takes effect at once.
    Skip,
}

impl DecisionMode {
    /// Whether a proposal for `action` takes effect under this mode without the user.
    pub const fn covers(self, action: Action) -> bool {
        match self {
            Self::Ask => false,
            Self::Auto => matches!(action, Action::SetContract),
            Self::Skip => true,
        }
    }
}

/// Whose decision accepted a proposal or a difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AcceptedBy {
    /// The user's own approval.
    User,
    /// The decision mode `auto`.
    Auto,
    /// The decision mode `skip`.
    Skip,
    /// A default of the tool's manifest; only differences are accepted this way.
    Tool,
}

impl AcceptedBy {
    /// The decision mode that accepted, if one did.
    pub const fn mode(self) -> Option<DecisionMode> {
        match self {
            Self::Auto => Some(DecisionMode::Auto),
            Self::Skip => Some(DecisionMode::Skip),
            Self::User | Self::Tool => None,
        }
    }
}

impl From<Option<DecisionMode>> for AcceptedBy {
    /// Who approved, given the mode that the signed approval names.
    fn from(mode: Option<DecisionMode>) -> Self {
        match mode {
            None | Some(DecisionMode::Ask) => Self::User,
            Some(DecisionMode::Auto) => Self::Auto,
            Some(DecisionMode::Skip) => Self::Skip,
        }
    }
}

/// An accepted proposal as a report lists it. It stays listed for as long as its history is
/// trusted.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptedProposal {
    /// Proposal id.
    pub proposal: String,
    /// What it asked to permit.
    pub action: Action,
    /// Whose decision it was.
    pub accepted_by: AcceptedBy,
    /// RFC 3339 UTC time of the approval.
    pub at: String,
    /// The proposal's reason; the kernel wrote it for `re-record`.
    pub reason: String,
    /// What it changed, one line each. Absent exactly for `re-record`, whose reason says it.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub changes: Option<Vec<String>>,
}

/// A current proposal that nobody has decided; it has no effect.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UndecidedProposal {
    /// Proposal id.
    pub proposal: String,
    /// What it asks to permit.
    pub action: Action,
    /// The proposal's reason; the kernel wrote it for `re-record`.
    pub reason: String,
    /// What it would change, as in [`AcceptedProposal::changes`].
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub changes: Option<Vec<String>>,
    /// The proposal of the unit that the user rejected last. Since then no decision mode accepts
    /// anything for the unit, so this one waits for the user.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub rejected_before: Option<String>,
}

/// The decisions behind a unit's evidence, as every gate report and status names them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Decisions {
    /// The decision mode in force.
    pub mode: DecisionMode,
    /// Every change of mode in the trusted history, in log order.
    pub mode_changes: Vec<ModeEvent>,
    /// Why the trusted history starts with a recovery, if it does.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub recovered: Option<RecoveryReason>,
    /// Every accepted proposal of the unit in the trusted history, in log order.
    pub accepted: Vec<AcceptedProposal>,
    /// The unit's current undecided proposals, in log order.
    pub undecided: Vec<UndecidedProposal>,
    /// How many outcomes list an accepted difference, by who accepted it; gate only.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "present"
    )]
    pub differences: Option<BTreeMap<AcceptedBy, u64>>,
}

impl Decisions {
    /// Encode as canonical JSON.
    pub fn to_canonical(&self) -> String {
        canonical(self)
    }

    fn validate(&self) -> Result<(), ApiError> {
        require(
            self.mode_changes.iter().all(|change| utc(&change.at))
                && self.accepted.iter().all(|entry| utc(&entry.at)),
            "invalid UTC time",
        )?;
        require(
            self.mode_changes
                .last()
                .map(|change| change.mode)
                .unwrap_or_default()
                == self.mode,
            "the decision mode is not the one set last",
        )?;
        require(
            self.accepted.iter().all(|entry| {
                entry.accepted_by == AcceptedBy::User
                    || entry.accepted_by.mode().is_some_and(|mode| {
                        mode.covers(entry.action)
                            && self.mode_changes.iter().any(|change| change.mode == mode)
                    })
            }),
            "a proposal was accepted under a decision mode that was never set or does not cover it",
        )?;
        let mut ids = BTreeSet::new();
        let proposals = self
            .accepted
            .iter()
            .map(|entry| (&entry.proposal, entry.action, &entry.changes))
            .chain(
                self.undecided
                    .iter()
                    .map(|entry| (&entry.proposal, entry.action, &entry.changes)),
            );
        for (id, action, changes) in proposals {
            require(
                proposal_id(id) && ids.insert(id),
                "invalid or repeated proposal id",
            )?;
            require(
                match changes {
                    Some(lines) => {
                        action != Action::ReRecord && lines.iter().all(|line| !line.is_empty())
                    }
                    None => action == Action::ReRecord,
                },
                "every proposal but a re-record lists what it changes",
            )?;
        }
        let mut rejected = self.undecided.iter().flat_map(|p| &p.rejected_before);
        require(
            rejected.all(|id| proposal_id(id) && !ids.contains(id)),
            "a rejected proposal is not a proposal id, or is listed as accepted or undecided",
        )?;
        require(
            self.differences
                .iter()
                .flat_map(BTreeMap::values)
                .all(|count| *count > 0),
            "a count of accepted differences must be positive",
        )
    }
}

impl FromStr for Decisions {
    type Err = ApiError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let decisions: Self = read(text)?;
        decisions.validate()?;
        Ok(decisions)
    }
}
