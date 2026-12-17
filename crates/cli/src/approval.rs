//! Interactive proposal review and approve/reject confirmation.

use std::io::{self, Write};

use ata_types::{
    api::{ApiError, DecideRequest, ProposalRequest, UserDecisionApi},
    state::{Action, Proposal},
};

use crate::{invalid_request, io_failure};

pub(crate) fn decide(
    api: &mut dyn UserDecisionApi,
    proposal: String,
    approve: bool,
    input: &io::Stdin,
    prompt: &mut impl Write,
) -> Result<(ata_types::api::DecideResponse, Proposal), ApiError> {
    let reviewed = api.proposal(ProposalRequest { proposal })?;
    show_proposal(prompt, &reviewed.proposal).map_err(io_failure)?;
    for line in &reviewed.review {
        writeln!(prompt, "  {line}").map_err(io_failure)?;
    }
    let action = if approve { "approve" } else { "reject" };
    write!(prompt, "Type {} to {action}: ", reviewed.proposal.id).map_err(io_failure)?;
    prompt.flush().map_err(io_failure)?;
    let mut confirmation = String::new();
    input.read_line(&mut confirmation).map_err(io_failure)?;
    if confirmation.trim_end_matches(['\r', '\n']) != reviewed.proposal.id {
        return Err(invalid_request(
            "proposal id did not match; no decision recorded",
        ));
    }
    let response = api.decide(DecideRequest {
        proposal: reviewed.proposal.id.clone(),
        proposal_digest: reviewed.proposal_digest,
        approve,
    })?;
    Ok((response, reviewed.proposal))
}

pub(crate) fn show_proposal(out: &mut impl Write, proposal: &Proposal) -> io::Result<()> {
    let action = match proposal.action {
        Action::ReRecord => "re-record",
        Action::SetContract => "set-contract",
        Action::SetPolicy => "set-policy",
    };
    writeln!(
        out,
        "Proposal {}: {action} for {:?}",
        proposal.id, proposal.unit
    )?;
    writeln!(out, "  proposed: {}", proposal.at)?;
    if let Some(candidate) = &proposal.candidate_digest {
        writeln!(out, "  candidate baseline: {candidate}")?;
    }
    if let Some(replaces) = &proposal.replaces {
        match replaces {
            Some(seq) => writeln!(out, "  replaces record event {seq}")?,
            None => writeln!(out, "  replaces no trusted record")?,
        }
    }
    if let Some(contract) = &proposal.contract_digest {
        writeln!(out, "  contract: {contract}")?;
    }
    if let Some(prior) = &proposal.prior_contract_digest {
        writeln!(
            out,
            "  prior contract: {}",
            prior.as_deref().unwrap_or("none")
        )?;
    }
    if let Some(policy) = &proposal.policy_digest {
        writeln!(out, "  policy: {policy}")?;
    }
    if let Some(prior) = &proposal.prior_policy_digest {
        writeln!(
            out,
            "  prior policy: {}",
            prior.as_deref().unwrap_or("none")
        )?;
    }
    writeln!(out, "  reason: {:?}", proposal.reason)
}
