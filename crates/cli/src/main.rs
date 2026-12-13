//! Command-line front end to the embedded migration kernel.

mod args;
mod driver;
mod migrate;
mod operation;
mod scenarios;

use std::{
    io::{self, IsTerminal, Write},
    process::ExitCode,
};

use ata_runtime::response;
use ata_types::{
    api::{
        ApiError, DecideRequest, ErrorCode, InitRequest, ProposalRequest, ProposeContractRequest,
        ProposePolicyRequest, RecordRequest, StatusRequest, UnitRequest, UserDecisionApi,
    },
    compare::CompareReport,
    json::{canonical_json, serde_json::Value},
    state::{Action, GateEvent, Proposal},
};
use clap::Parser;

use args::{Args, Command};

fn main() -> ExitCode {
    let args = Args::parse();
    let json = args.json;
    match execute(args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            if json {
                eprintln!("{}", canonical(response::error(&error)));
            } else {
                eprintln!("{}: {}", error.code.as_str(), error.message.escape_debug());
            }
            ExitCode::from(2)
        }
    }
}

fn execute(args: Args) -> Result<bool, ApiError> {
    let Args {
        project,
        json,
        command,
    } = args;
    let output = Output { json };
    match command {
        Command::Init {
            original,
            target,
            workspace,
        } => {
            let runtime = ata_runtime::init(
                project,
                InitRequest {
                    original,
                    target,
                    workspace,
                },
            )?;
            output.emit(
                || response::init(runtime.session()),
                || {
                    println!(
                        "Initialized migration into {:?}",
                        runtime.session().workspace
                    )
                },
            );
        }
        Command::Discover => {
            let response = ata_runtime::open(project)?.api().discover()?;
            output.emit(
                || response::discover(&response),
                || {
                    println!("Discovered {} units", response.units.len());
                    for unit in &response.units {
                        println!("  {unit:?}");
                    }
                },
            );
        }
        Command::Record { units } => {
            let units = (!units.is_empty()).then_some(units);
            let response = ata_runtime::open(project)?
                .api()
                .record(RecordRequest { units })?;
            output.emit(
                || response::record(&response),
                || {
                    println!("Recorded {} baselines", response.recorded.len());
                    for entry in &response.recorded {
                        println!("  {:?}: {}", entry.unit, entry.baseline_digest);
                    }
                    for entry in &response.pending {
                        println!(
                            "  {:?}: candidate {} needs approval: ata decide {} --approve",
                            entry.unit, entry.candidate_digest, entry.proposal
                        );
                    }
                },
            );
        }
        Command::Files { unit } => {
            let response = ata_runtime::open(project)?
                .api()
                .files(UnitRequest { unit })?;
            output.emit(
                || response::files(&response),
                || {
                    println!("Listed {} files", response.files.len());
                    for path in &response.files {
                        println!("  {path:?}");
                    }
                },
            );
        }
        Command::Checkers => {
            let checkers = ata_runtime::open(project)?.checkers()?;
            output.emit(
                || response::checkers(&checkers),
                || {
                    if checkers.is_empty() {
                        println!("(no checkers)");
                    } else {
                        for checker in &checkers {
                            println!("{}  v{}  {}", checker.name, checker.version, checker.digest);
                        }
                    }
                },
            );
        }
        Command::Compare { unit } => {
            let response = ata_runtime::open(project)?
                .api()
                .compare(UnitRequest { unit })?;
            output.emit(
                || response::compare(&response),
                || {
                    println!("Target revision {:?}", response.target_revision);
                    match &response.baseline_digest {
                        Some(baseline) => println!("Baseline {baseline}"),
                        None => println!("No baseline: evaluating contract requirements only"),
                    }
                    match &response.contract_digest {
                        Some(contract) => println!("Contract {contract}"),
                        None => println!("No approved contract: every point is preserved"),
                    }
                    show_comparison(&response.comparison);
                },
            );
            return Ok(response.comparison.complete() && response.comparison.no_mismatch());
        }
        Command::Propose {
            unit,
            contract,
            policy,
            reason,
        } => {
            let response = match (contract, policy) {
                (Some(path), None) => {
                    let contract = std::fs::read_to_string(&path).map_err(|err| ApiError {
                        code: ErrorCode::InvalidRequest,
                        message: format!("{}: {err}", path.display()),
                    })?;
                    ata_runtime::open(project)?
                        .api()
                        .propose_contract(ProposeContractRequest {
                            unit,
                            contract,
                            reason,
                        })?
                }
                (None, Some(path)) => {
                    let policy = std::fs::read_to_string(&path).map_err(|err| ApiError {
                        code: ErrorCode::InvalidRequest,
                        message: format!("{}: {err}", path.display()),
                    })?;
                    ata_runtime::open(project)?
                        .api()
                        .propose_policy(ProposePolicyRequest {
                            unit,
                            policy,
                            reason,
                        })?
                }
                _ => {
                    return Err(invalid_request(
                        "propose requires exactly one of --contract or --policy",
                    ));
                }
            };
            if json {
                println!("{}", canonical(response::propose(&response)));
            } else {
                show_proposal(&mut io::stdout().lock(), &response.proposal).map_err(io_failure)?;
            }
        }
        Command::Decide {
            proposal, approve, ..
        } => {
            let input = io::stdin();
            let prompt = io::stderr();
            if !input.is_terminal() || !prompt.is_terminal() {
                return Err(invalid_request(
                    "decide requires interactive stdin and stderr terminals",
                ));
            }
            let mut runtime = ata_runtime::open(project)?;
            let response = decide(runtime.api(), proposal, approve, &input, &mut prompt.lock())?;
            output.emit(
                || response::decide(&response),
                || {
                    let decision = if approve { "Approved" } else { "Rejected" };
                    println!("{decision} {}", response.decision.proposal);
                },
            );
        }
        Command::Recover => {
            let input = io::stdin();
            let prompt = io::stderr();
            if !input.is_terminal() || !prompt.is_terminal() {
                return Err(invalid_request(
                    "recover requires interactive stdin and stderr terminals",
                ));
            }
            let mut prompt = prompt.lock();
            writeln!(
                prompt,
                "Recovery starts a new trusted history. Earlier proposals, decisions, baselines and gates lose authority; the first baseline of each unit will need approval."
            )
            .map_err(io_failure)?;
            write!(prompt, "Type recover to continue: ").map_err(io_failure)?;
            prompt.flush().map_err(io_failure)?;
            let mut confirmation = String::new();
            input.read_line(&mut confirmation).map_err(io_failure)?;
            if confirmation.trim_end_matches(['\r', '\n']) != "recover" {
                return Err(invalid_request("not confirmed; nothing recorded"));
            }
            let response = ata_runtime::open(project)?.api().recover()?;
            output.emit(
                || response::recover(&response),
                || println!("Recovered: {}", response.recovered.description()),
            );
        }
        Command::Gate { unit } => {
            let response = ata_runtime::open(project)?
                .api()
                .gate(UnitRequest { unit })?;
            output.emit(
                || response::gate(&response),
                || {
                    show_gate(&response.event);
                    if let Some(report) = &response.comparison {
                        show_comparison(report);
                    }
                },
            );
            return Ok(response.event.passed);
        }
        Command::Status { unit } => {
            let response = ata_runtime::open(project)?
                .api()
                .status(StatusRequest { unit })?;
            output.emit(
                || response::status(&response),
                || {
                    if response.units.is_empty() {
                        println!("No discovered units");
                    }
                    for entry in &response.units {
                        println!("{:?}: {}", entry.unit, response::unit_status(entry.status));
                        for reason in &entry.reasons {
                            println!("  {}", reason.escape_debug());
                        }
                        if let Some(contract) = &entry.contract_digest {
                            println!("  contract {contract}");
                        }
                        if let Some(policy) = &entry.policy_digest {
                            println!("  policy {policy}");
                        }
                        for proposal in &entry.unauthenticated_decisions {
                            println!("  Unauthenticated decision for {proposal:?}");
                        }
                    }
                },
            );
        }
        Command::Migrate {
            unit,
            attempts,
            deadline_seconds,
            agent,
        } => {
            return migrate::run(project, unit, attempts, deadline_seconds, agent, &output);
        }
        Command::Operation(operation) => return operation::run(operation),
        Command::Scenarios(command) => return scenarios::run(command),
        Command::Driver { name } => return Ok(driver::run(name)),
    }
    Ok(true)
}

fn show_gate(gate: &GateEvent) {
    let result = if gate.passed { "passed" } else { "failed" };
    let counts: Vec<_> = gate
        .counts
        .iter()
        .map(|(k, v)| format!("{v} {k}"))
        .collect();
    println!("Gate {result} for {:?}: {}", gate.unit, counts.join(", "));
    for reason in &gate.reasons {
        println!("  {}", reason.escape_debug());
    }
    if let Some(report) = &gate.report_digest {
        println!("  report {report}");
    }
}

struct Output {
    json: bool,
}

impl Output {
    fn emit(&self, wire: impl FnOnce() -> Value, human: impl FnOnce()) {
        if self.json {
            println!("{}", canonical(wire()));
        } else {
            human();
        }
    }
}

fn canonical(value: Value) -> String {
    canonical_json(&value).expect("kernel responses contain valid JSON numbers")
}

fn show_comparison(report: &CompareReport) {
    for point in &report.points {
        for outcome in &point.outcomes {
            let rule = outcome
                .rule_id
                .as_deref()
                .map_or_else(String::new, |id| format!(" [{id}]"));
            println!(
                "  {} {}: {} {}{rule}",
                point.scenario_id,
                point.point,
                outcome.category.as_str(),
                outcome.status.as_str()
            );
            for diff in &outcome.differences {
                println!("    {}: {}", diff.path.escape_debug(), diff.kind.as_str());
                for (label, detail) in [("expected", &diff.expected), ("actual", &diff.actual)] {
                    if let Some(detail) = detail {
                        println!("      {label}: {}", detail.escape_debug());
                    }
                }
            }
        }
    }
    for record in &report.unexpected {
        println!(
            "  Unexpected record for {} ({})",
            record.scenario_id.escape_debug(),
            record.kind.as_str()
        );
    }
    for (scenario, reason) in &report.failures {
        println!("  Scenario failed: {scenario}: {}", reason.escape_debug());
    }
    for rule in &report.unapplied {
        println!("  Unapplied rule: {rule}");
    }
    for warning in &report.warnings {
        println!("  Warning: {}", warning.escape_debug());
    }
}

fn decide(
    api: &mut dyn UserDecisionApi,
    proposal: String,
    approve: bool,
    input: &io::Stdin,
    prompt: &mut impl Write,
) -> Result<ata_types::api::DecideResponse, ApiError> {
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
    api.decide(DecideRequest {
        proposal: reviewed.proposal.id,
        proposal_digest: reviewed.proposal_digest,
        approve,
    })
}

fn show_proposal(out: &mut impl Write, proposal: &Proposal) -> io::Result<()> {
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

fn invalid_request(message: &str) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidRequest,
        message: message.into(),
    }
}

fn io_failure(error: io::Error) -> ApiError {
    ApiError {
        code: ErrorCode::StorageFailure,
        message: error.to_string(),
    }
}
