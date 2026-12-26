//! `KernelApi` and `UserDecisionApi` implementations: the request/response surface of the
//! kernel, delegating to the record, gate, plan, review and ledger modules.

use std::collections::BTreeSet;

use ata_types::api::*;
use ata_types::baseline::BaselineSet;
use ata_types::confidence::{ConfidenceRequest, ConfidenceResponse};
use ata_types::contract::Contract;
use ata_types::policy::GatePolicy;
use ata_types::scenario::is_name;
use ata_types::state::{
    Action, Decision, DiscoverEvent, Event, ModeEvent, Proposal, SessionConfig, SnapshotEvent,
    StagedObject,
};

use crate::plan::{validate_contract_for_unit, validate_selectors};
use crate::review::lost_review;
use crate::{Kernel, error, invalid, side_failure, unauthenticated_history};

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
        self.record_in(request)
    }

    fn add_inputs(&mut self, request: AddInputsRequest) -> Result<AddInputsResponse, ApiError> {
        self.add_inputs_in(request)
    }

    fn propose_removal(
        &mut self,
        request: ProposeRemovalRequest,
    ) -> Result<ProposeResponse, ApiError> {
        self.propose_removal_in(request)
    }

    fn baseline(&mut self, request: UnitRequest) -> Result<BaselineSet, ApiError> {
        let ctx = self.open()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
        Ok(ctx.baseline(&request.unit)?.set)
    }

    fn files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError> {
        let ctx = self.open()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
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
        self.finish_interrupted(&mut ctx, &request.unit)?;
        let effective = ctx
            .active_baseline(&request.unit)?
            .map(|baseline| baseline.effective());
        validate_contract_for_unit(&candidate, effective.as_ref())?;
        validate_selectors(&candidate, effective.as_ref())?;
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
            scenario_ids: None,
            root: None,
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
        self.accept_new(&mut ctx, proposal)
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
        self.finish_interrupted(&mut ctx, &request.unit)?;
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
            scenario_ids: None,
            root: None,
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
        self.accept_new(&mut ctx, proposal)
    }

    fn proposal(&mut self, request: ProposalRequest) -> Result<ProposalResponse, ApiError> {
        let mut ctx = self.open()?;
        let state = ctx.ledger.proposal(&request.proposal)?;
        let proposal = state.proposal().clone();
        let mut review = Vec::new();
        if !ctx.history.trusts(state.seq()) {
            review.push("UNAUTHENTICATED: this proposal is not in trusted history".into());
        }
        if let Some(seq) = state.decided_at() {
            ctx.rewind(seq)?;
        }
        match proposal.action {
            _ if !ctx.document_is_readable(&proposal)? => review.extend(lost_review(&proposal)),
            Action::SetContract => review.extend(self.contract_review(&ctx, &proposal)?),
            Action::SetPolicy => review.extend(self.policy_review(&ctx, &proposal)?),
            Action::ReRecord => review.extend(self.rerecord_review(&ctx, &proposal)?),
            Action::RemoveInputs => review.extend(self.removal_review(&ctx, &proposal)?),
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
                let decisions = self.decisions(&ctx, &discovered)?;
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
                Ok(StatusEntry {
                    status,
                    reasons,
                    unauthenticated_decisions: ctx.ledger.unauthenticated(&unit),
                    contract_digest: contract,
                    policy_digest: policy,
                    unit,
                    source,
                    decisions,
                })
            })
            .collect::<Result<_, ApiError>>()?;
        let tool = ctx.ledger.tool_provenance(&ctx.session);
        Ok(StatusResponse { units, tool })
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
        let proposal = state.proposal().clone();
        let proposal_digest = proposal.digest();
        if request.proposal_digest != proposal_digest {
            return Err(error(
                ErrorCode::ProposalChanged,
                format!("proposal {:?} changed; review it again", request.proposal),
            ));
        }
        if !ctx.history.trusts(state.seq()) {
            return Err(unauthenticated_history());
        }
        if state.decided_at().is_some() {
            return Err(error(
                ErrorCode::AlreadyDecided,
                format!("proposal {:?} already decided", request.proposal),
            ));
        }
        self.complete_removal(&mut ctx, &proposal.unit)?;
        if request.approve && !ctx.proposal_is_current(&proposal)? {
            return Err(error(
                ErrorCode::ProposalChanged,
                format!(
                    "proposal {:?} is stale: the state it replaces changed; propose again",
                    request.proposal
                ),
            ));
        }
        if request.approve {
            if !ctx.document_is_readable(&proposal)? {
                return Err(invalid(format!(
                    "the stored document of proposal {:?} is missing or damaged; restore it in `.ata/objects/`, or reject the proposal",
                    request.proposal
                )));
            }
            let decision = self.approve(&mut ctx, &proposal, None)?;
            return Ok(DecideResponse { decision });
        }
        let decision = Decision {
            proposal_digest,
            proposal: request.proposal,
            at: self.clock.now(),
            mode: None,
        };
        ctx.tx.commit(Event::Reject(decision.clone()), Vec::new())?;
        Ok(DecideResponse { decision })
    }

    fn would_accept(&mut self, request: SetModeRequest) -> Result<WouldAcceptResponse, ApiError> {
        self.require_user()?;
        let ctx = self.open()?;
        ctx.require_trusted()?;
        let accepted = self.acceptable(&ctx, request.mode, None)?;
        Ok(WouldAcceptResponse {
            proposals: accepted.into_iter().map(|proposal| proposal.id).collect(),
        })
    }

    fn set_mode(&mut self, request: SetModeRequest) -> Result<SetModeResponse, ApiError> {
        self.require_user()?;
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let mode = request.mode;
        if ctx.history.mode != mode {
            let event = ModeEvent {
                at: self.clock.now(),
                mode,
            };
            ctx.tx.commit(Event::Mode(event), Vec::new())?;
            ctx.refresh()?;
        }
        let accepted = self.accept_waiting(&mut ctx, None)?;
        Ok(SetModeResponse { mode, accepted })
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
        self.finish_interrupted(&mut ctx, &request.unit)?;
        let baseline = ctx.baseline(&request.unit)?;
        baseline.require_sealable()?;
        let current_revision = self
            .original
            .revision(request.unit.clone(), discovered.source.clone())
            .map_err(|err| side_failure("original.revision", err))?;
        if current_revision != baseline.set.revision {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "original revision {current_revision:?} does not match active baseline revision {:?}",
                    baseline.set.revision
                ),
            ));
        }
        let mut pool = ctx.sealed_pool(&baseline)?;
        let mut known_ids = baseline.sealed_known_ids(&pool);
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
            ctx.put_sealed_pool(&baseline, &pool)?;
        }
        Ok(SealResponse {
            unit: request.unit,
            baseline_digest: baseline.digest,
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
        let baseline = ctx.baseline(&request.unit)?;
        baseline.require_sealable()?;
        let pool = ctx.sealed_pool(&baseline)?;
        let known_ids = baseline.sealed_known_ids(&pool);
        let b0 = baseline.set;
        Ok(SealedPoolInfo {
            unit: request.unit,
            source: discovered.source,
            baseline_digest: baseline.digest,
            revision: b0.revision,
            required_commands: b0.required_commands,
            scenarios: b0.scenarios,
            known_ids,
            remaining: pool.unspent.len() as u64,
        })
    }
}
