use ata_types::api::{ApiError, ErrorCode, StatusRequest};
use ata_types::baseline::BaselineSet;
use ata_types::compare::ComparisonSource;
use ata_types::contract::{CompareSettings, Contract};
use ata_types::json::{canonical_json, parse_strict, validate_plain};
use ata_types::policy::GatePolicy;
use ata_types::sides::DiscoveredUnit;
use ata_types::state::{Event, GateEvent, History, Session, StoreTransaction};

use crate::gate::{original_observations, validate_replay_records};
use crate::ledger::Ledger;
use crate::{error, invalid, unauthenticated_history, unknown};

pub(super) struct Context {
    pub(super) tx: Box<dyn StoreTransaction>,
    pub(super) session: Session,
    pub(super) history: History,
    pub(super) ledger: Ledger,
}

impl Context {
    pub(super) fn require_trusted(&self) -> Result<(), ApiError> {
        self.history
            .trusted_from
            .map(|_| ())
            .ok_or_else(unauthenticated_history)
    }

    /// Units of the latest trusted discovery. Read-only callers may fall back to the latest
    /// discovery in unauthenticated history (labelled through status reasons).
    pub(super) fn units(&self, trusted_only: bool) -> Vec<DiscoveredUnit> {
        self.history
            .events
            .iter()
            .rev()
            .find_map(|line| match &line.event {
                Event::Discover(event)
                    if self.history.trusts(line.seq)
                        || (!trusted_only && self.history.trusted_from.is_none()) =>
                {
                    Some(event.units.clone())
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    pub(super) fn unit(&self, id: &str) -> Result<DiscoveredUnit, ApiError> {
        self.units(false)
            .into_iter()
            .find(|unit| unit.id == id)
            .ok_or_else(|| unknown(id))
    }

    pub(super) fn status_units(
        &self,
        request: StatusRequest,
    ) -> Result<Vec<DiscoveredUnit>, ApiError> {
        match request.unit {
            Some(id) => Ok(vec![self.unit(&id)?]),
            None => Ok(self.units(false)),
        }
    }

    pub(super) fn object(&self, address: &str) -> Result<String, ApiError> {
        self.tx
            .object(address.to_owned())?
            .ok_or_else(|| invalid(format!("committed object {address} is missing")))
    }

    pub(super) fn baseline_set(&self, address: &str) -> Result<BaselineSet, ApiError> {
        let set: BaselineSet = self
            .object(address)?
            .parse()
            .map_err(|err| invalid(format!("invalid baseline set {address}: {err}")))?;
        Ok(set)
    }

    pub(super) fn contract_object(&self, address: &str) -> Result<Contract, ApiError> {
        let text = self.object(address)?;
        let contract = Contract::parse(&text)
            .map_err(|err| invalid(format!("invalid stored contract {address}: {err}")))?;
        if contract.to_canonical() != text {
            return Err(invalid(format!(
                "stored contract {address} is not canonical"
            )));
        }
        Ok(contract)
    }

    pub(super) fn policy_object(&self, address: &str) -> Result<GatePolicy, ApiError> {
        let text = self.object(address)?;
        let policy = GatePolicy::parse(&text)
            .map_err(|err| invalid(format!("invalid stored policy {address}: {err}")))?;
        if policy.to_canonical() != text {
            return Err(invalid(format!("stored policy {address} is not canonical")));
        }
        Ok(policy)
    }

    /// Resolve the remaining evidence after status has checked the baseline.
    pub(super) fn gate_evidence(&self, gate: &GateEvent) -> Result<(), String> {
        fn address(address: &Option<String>) -> Result<&str, String> {
            address
                .as_deref()
                .ok_or_else(|| "a passing gate does not address all of its evidence".into())
        }
        let object = |address: &str| {
            self.object(address)
                .map_err(|err| format!("gate evidence {address} cannot be resolved: {err}"))
        };
        if let Some(contract) = &gate.contract_digest {
            self.contract_object(contract)
                .map_err(|err| err.to_string())?;
        }
        if let Some(policy) = &gate.policy_digest {
            self.policy_object(policy).map_err(|err| err.to_string())?;
        }
        let plan = object(address(&gate.plan_digest)?)?;
        let json = parse_strict(&plan).map_err(|err| err.to_string())?;
        validate_plain(&json)?;
        if canonical_json(&json)? != plan {
            return Err("gate plan is not canonical".into());
        }
        validate_replay_records(&object(address(&gate.observations_digest)?)?)?;
        let report = gate
            .report_digest
            .as_deref()
            .ok_or("a passing gate does not address its report")?;
        let text = object(report)?;
        let original = original_observations(&text)?;
        if gate.baseline_digest.is_some() {
            let original =
                original.ok_or("a passing gate does not address its original replay records")?;
            validate_replay_records(&object(&original)?)?;
        } else {
            if gate.contract_digest.is_none() {
                return Err("a baseline-free passing gate must bind an approved contract".into());
            }
            if original.is_some() {
                return Err(
                    "a baseline-free passing gate must not address original replay records".into(),
                );
            }
        }
        Ok(())
    }

    pub(super) fn is_baseline_free_eligible(&self, unit: &str) -> bool {
        self.history.trusted_from.is_some()
            && self.history.recovery.is_none()
            && self.ledger.record(unit).is_none()
            && !self.ledger.untrusted_record(unit)
            && self
                .active_contract(unit, None)
                .is_ok_and(|(c, _)| c.digest().is_some() && !c.scenarios.is_empty())
    }

    pub(super) fn trusted_baseline(&self, unit: &str) -> Result<BaselineSet, ApiError> {
        match self.ledger.record(unit) {
            Some((_, digest)) => {
                let set = self.baseline_set(digest)?;
                if set.unit != unit {
                    return Err(invalid("baseline set unit disagrees with its record event"));
                }
                Ok(set)
            }
            None if self.ledger.untrusted_record(unit) => Err(unauthenticated_history()),
            None => Err(error(
                ErrorCode::NotRecorded,
                format!("no trusted baseline for {unit:?}"),
            )),
        }
    }

    pub(super) fn active_contract(
        &self,
        unit: &str,
        tool_compare: Option<CompareSettings>,
    ) -> Result<(Contract, ComparisonSource), ApiError> {
        match self.ledger.contract(unit) {
            None => match tool_compare {
                Some(settings) => Ok((
                    Contract::implicit_with(unit, settings),
                    ComparisonSource::Tool,
                )),
                None => Ok((Contract::implicit(unit), ComparisonSource::Default)),
            },
            Some((address, _)) => {
                let contract = self.contract_object(address)?;
                if contract.unit != unit {
                    return Err(invalid(
                        "approved contract unit disagrees with its proposal",
                    ));
                }
                Ok((contract, ComparisonSource::Contract))
            }
        }
    }

    pub(super) fn active_policy(&self, unit: &str) -> Result<GatePolicy, ApiError> {
        match self.ledger.policy(unit) {
            None => Ok(GatePolicy::implicit(unit)),
            Some((address, _)) => {
                let policy = self.policy_object(address)?;
                if policy.unit != unit {
                    return Err(invalid("approved policy unit disagrees with its proposal"));
                }
                Ok(policy)
            }
        }
    }
}
