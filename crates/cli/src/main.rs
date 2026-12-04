//! Command-line front end to the embedded migration kernel.

mod args;
mod automatic;

use std::{
    io::{self, IsTerminal, Write},
    process::ExitCode,
};

use ata_runtime::wire;
use ata_types::{
    api::{
        ApiError, DecideRequest, ErrorCode, InitRequest, KernelApi, ProposalRequest,
        ProposeRequest, RecordRequest, StatusRequest, UnitRequest,
    },
    compare::{CompareReport, Status},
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
                eprintln!("{}", canonical(wire::error(&error)));
            } else {
                eprintln!("{}: {}", error.code.as_str(), error.message.escape_debug());
            }
            ExitCode::from(2)
        }
    }
}

fn execute(args: Args) -> Result<bool, ApiError> {
    let Args {
        repo,
        json,
        command,
    } = args;
    let output = Output { json };
    match command {
        Command::Init {
            source,
            target,
            out,
        } => {
            let runtime = ata_runtime::init(
                repo,
                InitRequest {
                    source,
                    target,
                    out,
                },
            )?;
            output.emit(
                || wire::init(runtime.session()),
                || println!("Initialized migration into {:?}", runtime.session().out),
            );
        }
        Command::Discover => {
            let response = ata_runtime::open(repo)?.api().discover()?;
            output.emit(
                || wire::discover(&response),
                || {
                    println!("Discovered {} units", response.idl.units.len());
                    for unit in &response.idl.units {
                        println!("  {:?}", unit.id);
                    }
                },
            );
        }
        Command::Record { units } => {
            let units = (!units.is_empty()).then_some(units);
            let response = ata_runtime::open(repo)?
                .api()
                .record(RecordRequest { units })?;
            output.emit(
                || wire::record(&response),
                || {
                    println!("Recorded {} baselines", response.recorded.len());
                    for entry in &response.recorded {
                        println!("  {:?}: {}", entry.unit, entry.trace_hash);
                    }
                },
            );
        }
        Command::Scaffold { unit } => {
            let response = ata_runtime::open(repo)?
                .api()
                .scaffold(UnitRequest { unit })?;
            output.emit(
                || wire::scaffold(&response),
                || {
                    println!("Scaffolded {} files", response.files.len());
                    for path in &response.files {
                        println!("  {path:?}");
                    }
                },
            );
        }
        Command::Verify { unit } => {
            let response = ata_runtime::open(repo)?
                .api()
                .verify(UnitRequest { unit })?;
            output.emit(
                || wire::verify(&response),
                || {
                    println!("Target revision {:?}", response.target_revision);
                    if !response.baseline_authenticated {
                        println!("Baseline is not authenticated; verification alone does not establish trust.");
                    }
                    show_comparison(&response.report);
                },
            );
            return Ok(response.report.unexpected.is_empty()
                && response
                    .report
                    .cases
                    .iter()
                    .all(|case| case.status != Status::Mismatch));
        }
        Command::Propose {
            unit,
            action,
            case_id,
            reason,
        } => {
            let response = ata_runtime::open(repo)?.api().propose(ProposeRequest {
                unit,
                action: action.into(),
                case_id,
                reason,
            })?;
            if json {
                println!("{}", canonical(wire::propose(&response)));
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
            let mut runtime = ata_runtime::open(repo)?;
            let response = decide(runtime.api(), proposal, approve, &input, &mut prompt.lock())?;
            output.emit(
                || wire::decide(&response),
                || {
                    let decision = if approve { "Approved" } else { "Rejected" };
                    println!("{decision} {}", response.decision.proposal);
                },
            );
        }
        Command::Gate { unit } => {
            let response = ata_runtime::open(repo)?.api().gate(UnitRequest { unit })?;
            output.emit(
                || wire::gate(&response),
                || {
                    show_gate(&response.event);
                },
            );
            return Ok(response.event.passed);
        }
        Command::Status { unit } => {
            let response = ata_runtime::open(repo)?
                .api()
                .status(StatusRequest { unit })?;
            output.emit(
                || wire::status(&response),
                || {
                    if response.units.is_empty() {
                        println!("No discovered units");
                    }
                    for entry in &response.units {
                        println!("{:?}: {}", entry.unit, wire::unit_status(entry.status));
                        for reason in &entry.reasons {
                            println!("  {}", reason.escape_debug());
                        }
                        for proposal in &entry.unverifiable_decisions {
                            println!("  Unverifiable decision for {proposal:?}");
                        }
                    }
                },
            );
        }
        Command::Run {
            unit,
            attempts,
            agent,
        } => {
            return automatic::run(repo, unit, attempts, agent, &output);
        }
    }
    Ok(true)
}

fn show_gate(gate: &GateEvent) {
    let result = if gate.passed { "passed" } else { "failed" };
    println!(
        "Gate {result} for {:?}: {} matched, {} accepted, {} cases",
        gate.unit, gate.counts.matched, gate.counts.accepted, gate.counts.cases
    );
    for reason in &gate.reasons {
        println!("  {}", reason.escape_debug());
    }
    for case in &gate.stale_accepts {
        println!("  Stale acceptance: {}", case.escape_debug());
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
    for case in &report.cases {
        println!("  {}: {}", case.case_id, wire::case_status(case.status));
        for diff in &case.diffs {
            println!(
                "    {}: {}",
                diff.path.escape_debug(),
                wire::diff_kind(diff.kind)
            );
            for (label, detail) in [("expected", &diff.expected), ("actual", &diff.actual)] {
                if let Some(detail) = detail {
                    println!("      {label}: {}", detail.escape_debug());
                }
            }
        }
    }
    for case in &report.unexpected {
        println!("  Unexpected observation: {}", case.escape_debug());
    }
    for case in &report.stale_accepts {
        println!("  Stale acceptance: {}", case.escape_debug());
    }
}

fn decide(
    api: &mut dyn KernelApi,
    proposal: String,
    approve: bool,
    input: &io::Stdin,
    prompt: &mut impl Write,
) -> Result<ata_types::api::DecideResponse, ApiError> {
    let reviewed = api.proposal(ProposalRequest { proposal })?;
    show_proposal(prompt, &reviewed.proposal).map_err(io_failure)?;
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
        Action::Accept => "accept",
        Action::ReRecord => "re-record",
    };
    writeln!(
        out,
        "Proposal {}: {action} for {:?}",
        proposal.id, proposal.unit
    )?;
    writeln!(out, "  proposed: {}", proposal.at)?;
    writeln!(out, "  baseline: {}", proposal.trace_hash)?;
    if let Some(case) = &proposal.case_id {
        writeln!(out, "  case: {case}")?;
    }
    if let Some(observation) = &proposal.observation_digest {
        writeln!(out, "  observation: {observation}")?;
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
