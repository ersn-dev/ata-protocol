//! `KernelApi` and `UserDecisionApi` implementations: the request/response surface of the
//! kernel, delegating to the gate, reproduce, plan, review and ledger modules.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::*;
use ata_types::baseline::BaselineSet;
use ata_types::confidence::{ConfidenceRequest, ConfidenceResponse};
use ata_types::contract::Contract;
use ata_types::json::digest;
use ata_types::policy::GatePolicy;
use ata_types::scenario::is_name;
use ata_types::sides::DiscoveredUnit;
use ata_types::state::{
    Action, Decision, DiscoverEvent, Event, Proposal, RecordEntry, RecordEvent, SessionConfig,
    SnapshotEvent, StagedObject,
};

use crate::context::sealed_pool_key;
use crate::ledger::Ledger;
use crate::plan::validate_contract_for_unit;
use crate::{Kernel, error, invalid, side_failure, unauthenticated_history, unknown};

impl KernelApi for Kernel {
    fn init(&mut self, request: InitRequest) -> Result<InitResponse, ApiError> {
        let mut tx = self.store.lock()?;
        if request.snapshot && request.initial_snapshot.is_none() {
            return Err(error(
                ErrorCode::InvalidRequest,
                "snapshotted session initialization requires initial snapshot objects",
            ));
        }
        if !request.snapshot && request.initial_snapshot.is_some() {
            return Err(error(
                ErrorCode::InvalidRequest,
                "non-snapshotted session initialization must not include initial snapshot objects",
            ));
        }
        let session = tx.initialize(SessionConfig {
            tool: request.tool,
            manifest: request.manifest,
            source: request.source,
            target: request.target,
            workspace: request.workspace,
            snapshot: request.snapshot,
        })?;
        if let Some(commit) = request.initial_snapshot {
            let event = SnapshotEvent {
                at: self.clock.now(),
                snapshot_digest: commit.snapshot_digest,
                replaces: None,
            };
            tx.commit(Event::Snapshot(event), commit.objects)?;
        }
        Ok(InitResponse { session })
    }

    fn discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        self.require_agent_work(&ctx, |_| true)?;
        let units = self
            .original
            .discover()
            .map_err(|err| side_failure("original.discover", err))?;
        let mut distinct = BTreeSet::new();
        if let Some(invalid_unit) = units
            .iter()
            .find(|unit| unit.id.is_empty() || !is_name(&unit.source) || !distinct.insert(&unit.id))
        {
            return Err(error(
                ErrorCode::SideFailure,
                format!(
                    "original.discover returned an invalid or repeated unit {:?}",
                    invalid_unit.id
                ),
            ));
        }
        let event = DiscoverEvent {
            at: self.clock.now(),
            units: units.clone(),
        };
        ctx.tx.commit(Event::Discover(event), Vec::new())?;
        Ok(DiscoverResponse { units })
    }

    fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let known = ctx.units(true);
        let units: Vec<DiscoveredUnit> = match request.units {
            None => known
                .into_iter()
                .filter(|unit| self.unsupported_reason(&ctx.session, unit).is_none())
                .collect(),
            Some(requested) => {
                let mut distinct = BTreeSet::new();
                if let Some(duplicate) = requested.iter().find(|unit| !distinct.insert(*unit)) {
                    return Err(error(
                        ErrorCode::InvalidRequest,
                        format!("duplicate requested unit {duplicate:?}"),
                    ));
                }
                let mut selected = Vec::with_capacity(requested.len());
                for id in requested {
                    let Some(unit) = known.iter().find(|u| u.id == id) else {
                        return Err(unknown(&id));
                    };
                    self.require_supported(&ctx.session, unit)?;
                    selected.push(unit.clone());
                }
                selected
            }
        };
        self.require_agent_work(&ctx, |pending| units.iter().any(|unit| unit.id == pending))?;
        let recovered = ctx.history.recovery.is_some();
        // Approved candidates are published as reviewed; others are recorded afresh.
        let mut approved = BTreeMap::new();
        let mut run = Vec::new();
        for unit in &units {
            let current = ctx.ledger.record(&unit.id).map(|(seq, _)| seq);
            if (current.is_some() || recovered)
                && let Some(proposal) = ctx.ledger.rerecord(&unit.id, current)
            {
                approved.insert(unit.id.clone(), proposal.clone());
                continue;
            }
            run.push(unit.clone());
        }
        let candidates = if run.is_empty() {
            Vec::new()
        } else {
            self.record_original(run.clone(), None)?.0
        };
        let mut fresh: BTreeMap<String, BaselineSet> =
            run.into_iter().map(|u| u.id).zip(candidates).collect();
        let mut entries = Vec::new();
        let mut contents = Vec::new();
        let mut recorded = Vec::new();
        let mut pending = Vec::new();
        for discovered in units {
            let unit = discovered.id;
            let source = discovered.source;
            if let Some(proposal) = approved.remove(&unit) {
                let candidate = proposal
                    .candidate_digest
                    .clone()
                    .expect("re-record has a candidate");
                let text = ctx.object(&candidate)?;
                text.parse::<BaselineSet>()
                    .map_err(|err| invalid(format!("staged candidate: {err}")))?;
                contents.push(StagedObject::text(candidate.clone(), text));
                entries.push(RecordEntry {
                    unit: unit.clone(),
                    source: Some(source),
                    baseline_digest: candidate.clone(),
                    approval: Some(proposal.id.clone()),
                });
                recorded.push(RecordedUnit {
                    unit,
                    baseline_digest: candidate,
                });
                continue;
            }
            let set = fresh.remove(&unit).expect("recorded unit");
            let text = set.to_canonical();
            let baseline = digest(&text);
            let current = ctx.ledger.record(&unit).map(|(seq, _)| seq);
            if current.is_none() && !recovered {
                contents.push(StagedObject::text(baseline.clone(), text));
                entries.push(RecordEntry {
                    unit: unit.clone(),
                    source: Some(source),
                    baseline_digest: baseline.clone(),
                    approval: None,
                });
                recorded.push(RecordedUnit {
                    unit,
                    baseline_digest: baseline,
                });
                continue;
            }
            // Replacement, or first publication after recovery: stage for approval.
            let proposal = match ctx.ledger.pending_rerecord(&unit, current, &baseline) {
                Some(existing) => existing.id.clone(),
                None => {
                    let proposal = Proposal {
                        id: ctx.ledger.next_id(),
                        at: self.clock.now(),
                        unit: unit.clone(),
                        action: Action::ReRecord,
                        candidate_digest: Some(baseline.clone()),
                        replaces: Some(current),
                        contract_digest: None,
                        prior_contract_digest: None,
                        policy_digest: None,
                        prior_policy_digest: None,
                        reason: if current.is_some() {
                            "replace the trusted baseline".into()
                        } else {
                            "first baseline publication in this unit after recovery".into()
                        },
                    };
                    let id = proposal.id.clone();
                    ctx.tx.commit(
                        Event::Propose(proposal),
                        vec![StagedObject::text(baseline.clone(), text)],
                    )?;
                    ctx.history = ctx.tx.history()?;
                    ctx.ledger = Ledger::read(&ctx.history)?;
                    id
                }
            };
            pending.push(PendingUnit {
                unit,
                proposal,
                candidate_digest: baseline,
            });
        }
        if !entries.is_empty() {
            let event = RecordEvent {
                at: self.clock.now(),
                baselines: entries,
            };
            ctx.tx.commit(Event::Record(event), contents)?;
        }
        Ok(RecordResponse { recorded, pending })
    }

    fn baseline(&mut self, request: UnitRequest) -> Result<BaselineSet, ApiError> {
        let ctx = self.open()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
        ctx.trusted_baseline(&request.unit)
    }

    fn files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError> {
        let ctx = self.open()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
        self.require_agent_work(&ctx, |unit| unit == request.unit)?;
        let files = self
            .target
            .files(request.unit)
            .map_err(|err| side_failure("target.files", err))?;
        Ok(FilesResponse { files })
    }

    fn compare(&mut self, request: UnitRequest) -> Result<CompareResponse, ApiError> {
        let ctx = self.open()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
        self.require_agent_work(&ctx, |unit| unit == request.unit)?;
        let filter_for_agent = self.agent_channel;
        let (
            (target_revision, baseline, contract),
            report,
            comparison_in_force,
            errors_checked_by_kind_only,
        ) = self.compare_in(
            &ctx,
            &discovered,
            filter_for_agent,
            |baseline_digest, contract, revision| {
                (
                    revision.to_owned(),
                    baseline_digest.map(str::to_owned),
                    contract.digest(),
                )
            },
        )?;
        Ok(CompareResponse {
            target_revision,
            baseline_digest: baseline,
            contract_digest: contract,
            comparison: report,
            comparison_in_force,
            errors_checked_by_kind_only,
        })
    }

    fn propose_contract(
        &mut self,
        request: ProposeContractRequest,
    ) -> Result<ProposeResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
        let candidate = Contract::parse(&request.contract).map_err(|err| {
            error(
                ErrorCode::InvalidRequest,
                format!("invalid contract: {err}"),
            )
        })?;
        if candidate.unit != request.unit {
            return Err(error(
                ErrorCode::InvalidRequest,
                "contract unit must equal the proposal unit",
            ));
        }
        let effective = match ctx.ledger.record(&request.unit) {
            Some(_) => Some(ctx.effective_baseline(&request.unit)?.3),
            None => None,
        };
        validate_contract_for_unit(&candidate, effective.as_ref())?;
        let prior = ctx
            .ledger
            .contract(&request.unit)
            .map(|(digest, _)| digest.clone());
        if let Some(prior) = &prior {
            let active = ctx.contract_object(prior)?;
            if candidate.revision != active.revision + 1 {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    format!("a revision must have revision {}", active.revision + 1),
                ));
            }
        }
        let contract_digest = candidate
            .digest()
            .expect("parsed candidate contract has a digest");
        let proposal = Proposal {
            id: ctx.ledger.next_id(),
            at: self.clock.now(),
            unit: request.unit,
            action: Action::SetContract,
            candidate_digest: None,
            replaces: None,
            contract_digest: Some(contract_digest.clone()),
            prior_contract_digest: Some(prior),
            policy_digest: None,
            prior_policy_digest: None,
            reason: request.reason,
        };
        ctx.tx.commit(
            Event::Propose(proposal.clone()),
            vec![StagedObject::text(
                contract_digest,
                candidate.to_canonical().to_owned(),
            )],
        )?;
        Ok(ProposeResponse { proposal })
    }

    fn propose_policy(
        &mut self,
        request: ProposePolicyRequest,
    ) -> Result<ProposeResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
        let candidate = GatePolicy::parse(&request.policy).map_err(|err| {
            error(
                ErrorCode::InvalidRequest,
                format!("invalid gate policy: {err}"),
            )
        })?;
        if candidate.unit != request.unit {
            return Err(error(
                ErrorCode::InvalidRequest,
                "gate policy unit must equal the proposal unit",
            ));
        }
        let active = ctx.active_policy(&request.unit)?;
        let prior = active.digest();
        if prior.is_some() && candidate.revision != active.revision + 1 {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!("a revision must have revision {}", active.revision + 1),
            ));
        }
        let policy_digest = candidate
            .digest()
            .expect("parsed candidate gate policy has a digest");
        let proposal = Proposal {
            id: ctx.ledger.next_id(),
            at: self.clock.now(),
            unit: request.unit,
            action: Action::SetPolicy,
            candidate_digest: None,
            replaces: None,
            contract_digest: None,
            prior_contract_digest: None,
            policy_digest: Some(policy_digest.clone()),
            prior_policy_digest: Some(prior),
            reason: request.reason,
        };
        ctx.tx.commit(
            Event::Propose(proposal.clone()),
            vec![StagedObject::text(
                policy_digest,
                candidate.to_canonical().to_owned(),
            )],
        )?;
        Ok(ProposeResponse { proposal })
    }

    fn proposal(&mut self, request: ProposalRequest) -> Result<ProposalResponse, ApiError> {
        let ctx = self.open()?;
        let state = ctx.ledger.proposal(&request.proposal)?;
        let proposal = state.proposal().clone();
        let mut review = Vec::new();
        if !ctx.history.trusts(state.seq()) {
            review.push("UNAUTHENTICATED: this proposal is not in trusted history".into());
        }
        match proposal.action {
            Action::SetContract => review.extend(self.contract_review(&ctx, &proposal)?),
            Action::SetPolicy => review.extend(self.policy_review(&ctx, &proposal)?),
            Action::ReRecord => review.extend(self.rerecord_review(&ctx, &proposal)?),
        }
        Ok(ProposalResponse {
            proposal_digest: proposal.digest(),
            proposal,
            review,
        })
    }

    fn gate(&mut self, request: UnitRequest) -> Result<GateResponse, ApiError> {
        self.gate_with_options(request.unit, GateOptions::default())
    }

    fn status(&mut self, request: StatusRequest) -> Result<StatusResponse, ApiError> {
        let ctx = self.open()?;
        let units = ctx.status_units(request)?;
        let units = units
            .into_iter()
            .map(|discovered| {
                let mut reasons = Vec::new();
                let status = self.unit_status(&ctx, &discovered, Some(&mut reasons));
                let unit = discovered.id;
                let source = discovered.source;
                let contract = ctx.ledger.contract(&unit).map(|(digest, _)| digest.clone());
                if status != UnitStatus::NotSupported
                    && contract.is_none()
                    && let Some(digest) = ctx.ledger.untrusted_contract(&unit)
                {
                    reasons.push(format!("historical contract {digest} is unauthenticated"));
                }
                let policy = ctx.ledger.policy(&unit).map(|(digest, _)| digest.clone());
                if status != UnitStatus::NotSupported
                    && policy.is_none()
                    && let Some(digest) = ctx.ledger.untrusted_policy(&unit)
                {
                    reasons.push(format!("historical policy {digest} is unauthenticated"));
                }
                StatusEntry {
                    status,
                    reasons,
                    unauthenticated_decisions: ctx.ledger.unauthenticated(&unit),
                    contract_digest: contract,
                    policy_digest: policy,
                    unit,
                    source,
                }
            })
            .collect();
        Ok(StatusResponse { units })
    }

    fn confidence(&mut self, request: ConfidenceRequest) -> Result<ConfidenceResponse, ApiError> {
        self.confidence_in(request)
    }
}

impl UserDecisionApi for Kernel {
    fn decide(&mut self, request: DecideRequest) -> Result<DecideResponse, ApiError> {
        self.require_user()?;
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let state = ctx.ledger.proposal(&request.proposal)?;
        let proposal_digest = state.proposal().digest();
        if request.proposal_digest != proposal_digest {
            return Err(error(
                ErrorCode::ProposalChanged,
                format!("proposal {:?} changed; review it again", request.proposal),
            ));
        }
        if !ctx.history.trusts(state.seq()) {
            return Err(unauthenticated_history());
        }
        if state.is_decided() {
            return Err(error(
                ErrorCode::AlreadyDecided,
                format!("proposal {:?} already decided", request.proposal),
            ));
        }
        let proposal = state.proposal();
        if request.approve && !ctx.ledger.proposal_is_current(proposal) {
            return Err(error(
                ErrorCode::ProposalChanged,
                format!(
                    "proposal {:?} is stale: the state it replaces changed; propose again",
                    request.proposal
                ),
            ));
        }
        let decision = Decision {
            proposal_digest,
            proposal: request.proposal,
            at: self.clock.now(),
        };
        let event = if request.approve {
            Event::Approve(decision.clone())
        } else {
            Event::Reject(decision.clone())
        };
        ctx.tx.commit(event, Vec::new())?;
        Ok(DecideResponse { decision })
    }

    fn recover(&mut self) -> Result<RecoverResponse, ApiError> {
        self.require_user()?;
        let mut ctx = self.open()?;
        let Some(reason) = ctx
            .history
            .recovery
            .filter(|_| ctx.history.trusted_from.is_none())
        else {
            return Err(error(
                ErrorCode::InvalidRequest,
                "local history is trusted; recovery is not needed",
            ));
        };
        ctx.tx.recover(self.clock.now())?;
        Ok(RecoverResponse { recovered: reason })
    }

    fn replace_snapshot(&mut self, request: SnapshotRequest) -> Result<SnapshotResponse, ApiError> {
        self.require_user()?;
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        if !ctx.session.is_snapshotted() {
            return Err(error(
                ErrorCode::InvalidRequest,
                "session was initialized with --no-snapshot; snapshot replacement is not applicable",
            ));
        }
        let Some(prior) = ctx.ledger.current_snapshot().map(str::to_owned) else {
            return Err(invalid(
                "snapshotted session has no active snapshot in history",
            ));
        };
        let replacement_count = ctx.ledger.snapshot_replacements() + 1;
        let event = SnapshotEvent {
            at: self.clock.now(),
            snapshot_digest: request.commit.snapshot_digest.clone(),
            replaces: Some(prior.clone()),
        };
        ctx.tx
            .commit(Event::Snapshot(event), request.commit.objects)?;
        Ok(SnapshotResponse {
            snapshot_digest: request.commit.snapshot_digest,
            replaces: prior,
            replacement_count,
        })
    }

    fn seal(&mut self, request: SealRequest) -> Result<SealResponse, ApiError> {
        self.require_user()?;
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let discovered = ctx.unit(&request.unit)?;
        let (b0, b0_digest, revealed, _) = ctx.effective_baseline(&request.unit)?;
        let current_revision = self
            .original
            .revision(request.unit.clone(), discovered.source.clone())
            .map_err(|err| side_failure("original.revision", err))?;
        if current_revision != b0.revision {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "original revision {current_revision:?} does not match active baseline revision {:?}",
                    b0.revision
                ),
            ));
        }
        let mut pool = ctx.sealed_pool(&request.unit, &b0_digest)?;
        let mut known_ids: BTreeSet<String> = b0
            .scenarios
            .iter()
            .map(|s| s.scenario_id.clone())
            .chain(revealed.iter().map(|e| e.scenario.scenario_id.clone()))
            .chain(pool.unspent.iter().map(|e| e.scenario.scenario_id.clone()))
            .chain(pool.spent_ids.iter().cloned())
            .collect();
        let mut added = 0u64;
        let mut skipped_duplicates = 0u64;
        for entry in request.entries {
            let entry = entry.validate_and_canonicalize().map_err(|err| {
                error(
                    ErrorCode::InvalidRequest,
                    format!("invalid sealed entry: {err}"),
                )
            })?;
            self.check_observations(std::slice::from_ref(&entry.scenario))?;
            if known_ids.insert(entry.scenario.scenario_id.clone()) {
                pool.unspent.push(entry);
                added += 1;
            } else {
                skipped_duplicates += 1;
            }
        }
        if added > 0 {
            ctx.tx.put_private(
                sealed_pool_key(&request.unit, &b0_digest),
                pool.to_canonical(),
            )?;
        }
        Ok(SealResponse {
            unit: request.unit,
            baseline_digest: b0_digest,
            added,
            skipped_duplicates,
            remaining: pool.unspent.len() as u64,
        })
    }

    fn seal_info(&mut self, request: UnitRequest) -> Result<SealedPoolInfo, ApiError> {
        self.require_user()?;
        let ctx = self.open()?;
        ctx.require_trusted()?;
        let discovered = ctx.unit(&request.unit)?;
        let (b0, b0_digest, revealed, _) = ctx.effective_baseline(&request.unit)?;
        let pool = ctx.sealed_pool(&request.unit, &b0_digest)?;
        let known_ids: BTreeSet<String> = b0
            .scenarios
            .iter()
            .map(|s| s.scenario_id.clone())
            .chain(revealed.iter().map(|e| e.scenario.scenario_id.clone()))
            .chain(pool.unspent.iter().map(|e| e.scenario.scenario_id.clone()))
            .chain(pool.spent_ids.iter().cloned())
            .collect();
        Ok(SealedPoolInfo {
            unit: request.unit,
            source: discovered.source,
            baseline_digest: b0_digest,
            revision: b0.revision,
            required_commands: b0.required_commands,
            scenarios: b0.scenarios,
            known_ids,
            remaining: pool.unspent.len() as u64,
        })
    }
}
