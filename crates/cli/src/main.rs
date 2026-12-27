//! Command-line interface to the embedded ATA migration kernel.
//!
//! `main` parses arguments and `execute` dispatches each subcommand to an `ata_runtime::Runtime`
//! method; the CLI wraps the runtime and holds no business logic.
//!
//! Commands that only a person may run go through `require_terminal`.
//!
//! - `args`: clap definitions of every subcommand and its help text.
//! - `commands`: subcommands with their own module: the prompts of `decide`, and host commands
//!   such as the `ata driver <name>` dispatch to the shipped drivers in `ata_drivers`.
//! - `output`: human-readable and canonical-JSON rendering of responses.

// They panic when the reader has gone; `Output::emit` does not.
#![deny(clippy::print_stdout, clippy::print_stderr)]

mod args;
mod commands;
mod output;

use std::{
    collections::BTreeSet,
    io::{self, IsTerminal, Write},
    process::ExitCode,
};

use ata_runtime::{
    Runtime, RuntimeConfig,
    diff::Verdict,
    final_report::EndState,
    response,
    tool_log::{LoggedCommand, Outcome},
};
use ata_types::{
    api::{
        AgentKernelApi as _, ApiError, BaselineResponse, ErrorCode, GateEnvironment,
        ProposalRequest, ProposeContractRequest, ProposePolicyRequest, ProposeRemovalRequest,
        StatusRequest, UnitRequest, UnitStatus,
    },
    decisions::DecisionMode,
    json::serde_json::json,
    policy::VerificationMode,
};
use clap::Parser as _;

use args::{Args, Command, GateEnvArg, ModeArg, ShowCommand};
use commands::{
    final_check::Audience,
    tool_use::{Finished, logged},
};
use output::{
    Output, approved_next_hint, canonical, gate_next_hint, mode_name, printable, show_proposal,
    status_next_hint, write_compare_header, write_comparison, write_context, write_decisions,
    write_gate, write_proposed, write_status_line,
};

fn main() -> ExitCode {
    let args = Args::parse();
    let json = args.json;
    match execute(args) {
        Ok(code) => code,
        Err(error) => {
            let text = if json {
                canonical(response::error(&error))
            } else {
                format!("{}: {}", error.code.as_str(), error.message.escape_debug())
            };
            // Nobody may be left to read it.
            let _ = writeln!(io::stderr(), "{text}");
            ExitCode::from(2)
        }
    }
}

/// The exit code of a command that either holds or does not.
fn passed(holds: bool) -> ExitCode {
    if holds {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn execute(args: Args) -> Result<ExitCode, ApiError> {
    let Args {
        project,
        authority,
        json,
        final_units,
        again,
        strict,
        verbose,
        env,
        show_hidden,
        command,
    } = args;
    let output = Output { json };
    let config = || RuntimeConfig::from_env().with_authority(authority.clone());
    if let Some(unit) = show_hidden {
        if command.is_some() {
            return Err(invalid_request(
                "--show-hidden cannot be combined with a subcommand",
            ));
        }
        if json {
            return Err(invalid_request(
                "--show-hidden is only for a person to read, so it has no --json",
            ));
        }
        require_terminal("--show-hidden", ReadsStdout::Yes)?;
        let units = ata_runtime::hidden::show_hidden(project, unit, config())?;
        output.emit(
            || unreachable!("--json is refused"),
            |out| commands::hidden::show(out, &units),
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(units) = final_units {
        if command.is_some() {
            return Err(invalid_request(
                "--final cannot be combined with a subcommand",
            ));
        }
        let is_tty = io::stdin().is_terminal() && io::stderr().is_terminal();
        let gate_env = match env.unwrap_or(GateEnvArg::Local) {
            GateEnvArg::Local => GateEnvironment::Local,
            GateEnvArg::Separate => GateEnvironment::Separate,
        };
        let mode = if strict {
            VerificationMode::Strict
        } else {
            VerificationMode::Default
        };
        let config = RuntimeConfig {
            separate: gate_env == GateEnvironment::Separate,
            ..config()
        };
        return logged(LoggedCommand::Final, &project, &config, || {
            let (project, config) = (project.clone(), config.clone());
            let report = if is_tty {
                let mut runtime = ata_runtime::open(project, config)?;
                let resolved = resolve_units(&mut runtime, units)?;
                runtime.final_check(resolved, gate_env, mode, again)?
            } else {
                let mut runtime = ata_runtime::open_agent(project, config)?;
                let resolved = resolve_agent_units(&mut runtime, units)?;
                runtime.final_check(resolved, gate_env, mode, again)?
            };
            let audience = if is_tty {
                Audience::Person
            } else {
                Audience::Agent
            };
            output.emit(
                || response::final_report(&report),
                |out| {
                    commands::final_check::write_final_report(
                        out,
                        &report,
                        audience,
                        verbose || strict,
                    )
                },
            )?;
            let outcome = match report.end_state {
                EndState::Done => Outcome::Ok,
                EndState::Fix => Outcome::Failed,
                EndState::WaitingForDecision => Outcome::Waiting,
            };
            let units = report.units.into_iter();
            Ok(Finished::of(
                outcome,
                units.map(|unit| unit.gate.event.unit).collect(),
            ))
        });
    }
    let Some(command) = command else {
        let config = config();
        return logged(LoggedCommand::Status, &project, &config, || {
            let status = ata_runtime::status::status(project.clone(), config.clone())?;
            output.emit(
                || ata_runtime::status::to_json(&status),
                |out| commands::status::show(out, &status),
            )?;
            Ok(Finished::new(Outcome::Ok))
        });
    };
    match command {
        Command::Start(options) => {
            let config = config();
            return logged(LoggedCommand::Start, &project, &config, || {
                let request = options.request()?;
                let report = ata_runtime::start::start(project.clone(), request, config.clone())?;
                output.emit(
                    || response::start(&report),
                    |out| commands::start::show(out, &report),
                )?;
                let outcome = match report.is_complete() {
                    true => Outcome::Ok,
                    false => Outcome::Incomplete,
                };
                let units = report.status.units.into_iter();
                Ok(Finished::of(
                    outcome,
                    units.map(|entry| entry.unit).collect(),
                ))
            });
        }
        Command::Inputs { unit } => {
            let config = config();
            return logged(LoggedCommand::Inputs, &project, &config, || {
                let units = ata_runtime::inputs::inputs(project.clone(), unit, config.clone())?;
                output.emit(
                    || ata_runtime::inputs::to_json(&units),
                    |out| commands::inputs::show(out, &units),
                )?;
                let units = units.into_iter();
                Ok(Finished::of(
                    Outcome::Ok,
                    units.map(|list| list.unit).collect(),
                ))
            });
        }
        Command::Snapshot => {
            require_terminal("snapshot", ReadsStdout::No)?;
            let response = Runtime::replace_snapshot(project, config())?;
            output.emit(
                || response::snapshot(&response),
                |out| {
                    writeln!(
                        out,
                        "Replaced tool snapshot: {} (replaces {}, replacement #{})",
                        response.snapshot_digest, response.replaces, response.replacement_count
                    )?;
                    Ok(())
                },
            )?;
        }
        Command::Add(options) => {
            let config = config();
            return logged(LoggedCommand::Add, &project, &config, || {
                let request = options.request()?;
                let report = ata_runtime::add::add(project.clone(), request, config.clone())?;
                output.emit(
                    || response::add(&report),
                    |out| commands::add::show(out, &report),
                )?;
                Ok(Finished::of(Outcome::Ok, vec![report.part]))
            });
        }
        Command::RemoveInputs {
            unit,
            scenario_ids,
            reason,
        } => {
            let response =
                ata_runtime::open(project, config())?.propose_removal(ProposeRemovalRequest {
                    unit,
                    scenario_ids,
                    reason,
                })?;
            output.emit(
                || response::propose(&response),
                |out| write_proposed(out, &response),
            )?;
        }
        Command::Show { target } => match target {
            ShowCommand::Baseline { unit } => {
                let set = ata_runtime::open(project, config())?
                    .api()
                    .baseline(UnitRequest { unit })?;
                let baseline_response = BaselineResponse::from(&set);
                output.emit(
                    || response::baseline(&baseline_response),
                    |out| {
                        match &set.source {
                            Some(source) => {
                                writeln!(out, "Baseline for {:?} ({source})", set.unit)?
                            }
                            None => writeln!(out, "Baseline for {:?}", set.unit)?,
                        }
                        writeln!(out, "  digest: {}", baseline_response.baseline_digest)?;
                        writeln!(out, "  revision: {:?}", set.revision)?;
                        writeln!(
                            out,
                            "  scenarios: {} ({} observations)",
                            set.scenarios.len(),
                            set.observations.len()
                        )?;
                        Ok(())
                    },
                )?;
            }
            ShowCommand::Files { unit } => {
                let response = ata_runtime::open(project, config())?
                    .api()
                    .files(UnitRequest { unit })?;
                output.emit(
                    || response::files(&response),
                    |out| {
                        writeln!(out, "Listed {} files", response.files.len())?;
                        for path in &response.files {
                            writeln!(out, "  {path:?}")?;
                        }
                        Ok(())
                    },
                )?;
            }
            ShowCommand::Checkers => {
                let checkers = ata_runtime::open(project, config())?.checkers()?;
                output.emit(
                    || response::checkers(&checkers),
                    |out| {
                        if checkers.is_empty() {
                            writeln!(out, "(no checkers)")?;
                        } else {
                            for checker in &checkers {
                                writeln!(
                                    out,
                                    "{}  v{}  {}",
                                    checker.name, checker.version, checker.digest
                                )?;
                            }
                        }
                        Ok(())
                    },
                )?;
            }
            ShowCommand::Context { unit } => {
                let envelope =
                    ata_runtime::open(project, config())?.context(UnitRequest { unit })?;
                output.emit(|| envelope.clone(), |out| write_context(out, &envelope))?;
            }
            ShowCommand::Proposal { proposal } => {
                let response = ata_runtime::open(project, config())?
                    .api()
                    .proposal(ProposalRequest { proposal })?;
                output.emit(
                    || response::proposal(&response),
                    |out| {
                        show_proposal(out, &response.proposal)?;
                        writeln!(out, "  digest: {}", response.proposal_digest)?;
                        for line in &response.review {
                            writeln!(out, "  {}", printable(line))?;
                        }
                        Ok(())
                    },
                )?;
            }
        },
        Command::Diff(options) => {
            let config = config();
            return logged(LoggedCommand::Diff, &project, &config, || {
                let report = options.run(project.clone(), config.clone())?;
                output.emit(
                    || response::diff(&report),
                    |out| commands::diff::show(out, &report),
                )?;
                let outcome = match report.verdict() {
                    Verdict::NoDifference => Outcome::Ok,
                    Verdict::Difference => Outcome::Failed,
                    Verdict::NotChecked => Outcome::Incomplete,
                };
                Ok(Finished {
                    outcome,
                    unit: report.part,
                })
            });
        }
        Command::Compare { units } => {
            let explicit_single = units.len() == 1;
            let mut runtime = ata_runtime::open(project, config())?;
            let resolved = resolve_units(&mut runtime, units)?;
            let mut results = Vec::with_capacity(resolved.len());
            for unit in resolved {
                let response = runtime.api().compare(UnitRequest { unit: unit.clone() })?;
                results.push((unit, response));
            }
            output.emit(
                || {
                    if explicit_single {
                        response::compare(&results[0].1)
                    } else {
                        let items: Vec<_> = results
                            .iter()
                            .map(|(unit, response)| {
                                let mut value = response::compare(response);
                                if let Some(obj) = value.as_object_mut() {
                                    obj.insert("unit".into(), json!(unit));
                                }
                                value
                            })
                            .collect();
                        json!({ "units": items })
                    }
                },
                |out| {
                    let multi = results.len() > 1;
                    for (unit, response) in &results {
                        if multi {
                            writeln!(out, "Unit {unit:?}")?;
                        }
                        write_compare_header(out, response)?;
                        write_comparison(out, &response.comparison)?;
                    }
                    Ok(())
                },
            )?;
            return Ok(passed(results.iter().all(|(_, response)| {
                response.comparison.complete() && response.comparison.no_mismatch()
            })));
        }
        Command::Propose {
            unit,
            contract,
            policy,
            ignore_stderr,
            reason,
        } => {
            let response = match (contract, policy, ignore_stderr) {
                (Some(path), None, false) => {
                    let contract = std::fs::read_to_string(&path).map_err(|err| ApiError {
                        code: ErrorCode::InvalidRequest,
                        message: format!("{}: {err}", path.display()),
                    })?;
                    ata_runtime::open(project, config())?
                        .api()
                        .propose_contract(ProposeContractRequest {
                            unit,
                            contract,
                            reason,
                        })?
                }
                (None, Some(path), false) => {
                    let policy = std::fs::read_to_string(&path).map_err(|err| ApiError {
                        code: ErrorCode::InvalidRequest,
                        message: format!("{}: {err}", path.display()),
                    })?;
                    ata_runtime::open(project, config())?.api().propose_policy(
                        ProposePolicyRequest {
                            unit,
                            policy,
                            reason,
                        },
                    )?
                }
                (None, None, true) => {
                    ata_runtime::open(project, config())?.propose_ignore_stderr(&unit, &reason)?
                }
                _ => {
                    return Err(invalid_request(
                        "propose requires exactly one of --contract, --policy, or --ignore-stderr",
                    ));
                }
            };
            output.emit(
                || response::propose(&response),
                |out| write_proposed(out, &response),
            )?;
        }
        Command::Decide {
            proposal,
            approve,
            mode,
            ..
        } => {
            require_terminal("decide", ReadsStdout::No)?;
            let input = io::stdin();
            let prompt = io::stderr();
            let mut runtime = ata_runtime::open(project, config())?;
            if let Some(proposal) = proposal {
                let (response, reviewed_proposal) = commands::decide::one(
                    &mut runtime,
                    proposal,
                    approve,
                    &mut input.lock(),
                    &mut prompt.lock(),
                )?;
                output.emit(
                    || response::decide(&response),
                    |out| {
                        let decision = if approve { "Approved" } else { "Rejected" };
                        writeln!(out, "{decision} {}", response.decision.proposal)?;
                        if approve {
                            writeln!(out, "Next: {}", approved_next_hint(&reviewed_proposal))?;
                        } else {
                            writeln!(out, "Next: ata status")?;
                        }
                        Ok(())
                    },
                )?;
            } else if let Some(mode) = mode {
                let mode = match mode {
                    ModeArg::Ask => DecisionMode::Ask,
                    ModeArg::Auto => DecisionMode::Auto,
                    ModeArg::Skip => DecisionMode::Skip,
                };
                let (response, listed) = commands::decide::set_mode(
                    &mut runtime,
                    mode,
                    &mut input.lock(),
                    &mut prompt.lock(),
                )?;
                output.emit(
                    || response::set_mode(&response),
                    |out| {
                        writeln!(out, "Decision mode: {}", mode_name(response.mode))?;
                        let mut next = BTreeSet::new();
                        for decision in &response.accepted {
                            writeln!(out, "Accepted {}", decision.proposal)?;
                            next.extend(
                                listed
                                    .iter()
                                    .filter(|entry| entry.proposal.id == decision.proposal)
                                    .map(|entry| approved_next_hint(&entry.proposal)),
                            );
                        }
                        for hint in next {
                            writeln!(out, "Next: {hint}")?;
                        }
                        Ok(())
                    },
                )?;
            } else {
                let decided =
                    commands::decide::walk(&mut runtime, &mut input.lock(), &mut prompt.lock())?;
                output.emit(
                    || {
                        let items: Vec<_> = decided
                            .iter()
                            .map(|walked| {
                                let mut value = response::decide(&walked.response);
                                value["approved"] = json!(walked.approved);
                                value
                            })
                            .collect();
                        json!({ "decisions": items })
                    },
                    |out| {
                        let mut next = BTreeSet::new();
                        for walked in &decided {
                            let decision = if walked.approved {
                                next.insert(approved_next_hint(&walked.proposal));
                                "Approved"
                            } else {
                                "Rejected"
                            };
                            writeln!(out, "{decision} {}", walked.proposal.id)?;
                        }
                        for hint in next {
                            writeln!(out, "Next: {hint}")?;
                        }
                        Ok(())
                    },
                )?;
            }
        }
        Command::Recover => {
            require_terminal("recover", ReadsStdout::No)?;
            let input = io::stdin();
            let prompt = io::stderr();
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
            let mut runtime = ata_runtime::open(project, config())?;
            let response = runtime.api().recover()?;
            let next = ata_runtime::start::after_recover(&mut runtime)?;
            output.emit(
                || response::recover(&response),
                |out| {
                    writeln!(out, "Recovered: {}", response.recovered.description())?;
                    writeln!(out, "Next: {next}")?;
                    Ok(())
                },
            )?;
        }
        Command::Reproduce { units } => {
            let explicit_single = units.len() == 1;
            let mut runtime = ata_runtime::open(project, config())?;
            let resolved = resolve_units(&mut runtime, units)?;
            let mut responses = Vec::with_capacity(resolved.len());
            runtime.begin_check();
            for unit in resolved {
                responses.push(runtime.reproduce(unit)?);
            }
            output.emit(
                || {
                    if explicit_single {
                        response::reproduce(&responses[0])
                    } else {
                        let items: Vec<_> = responses.iter().map(response::reproduce).collect();
                        json!({ "units": items })
                    }
                },
                |out| {
                    for response in &responses {
                        writeln!(
                            out,
                            "Reproduced {:?} (baseline {}, original revision {:?})",
                            response.unit, response.baseline_digest, response.original_revision
                        )?;
                        if let Some(why) = &response.sealed_unavailable {
                            writeln!(out, "  secret inputs: {}", why.escape_debug())?;
                        }
                    }
                    if responses.len() == 1 {
                        writeln!(out, "Next: ata gate {} --env separate", responses[0].unit)?;
                    } else {
                        writeln!(out, "Next: ata gate --env separate")?;
                    }
                    Ok(())
                },
            )?;
        }
        Command::Gate {
            units,
            env,
            strict,
            verbose,
            again,
        } => {
            let explicit_single = units.len() == 1;
            let mode = if strict {
                VerificationMode::Strict
            } else {
                VerificationMode::Default
            };
            let (mut runtime, gate_env) = match env {
                GateEnvArg::Local => (
                    ata_runtime::open(project, config())?,
                    GateEnvironment::Local,
                ),
                GateEnvArg::Separate => (
                    ata_runtime::open(
                        project,
                        RuntimeConfig {
                            separate: true,
                            ..config()
                        },
                    )?,
                    GateEnvironment::Separate,
                ),
            };
            let resolved = resolve_units(&mut runtime, units)?;
            let mut responses = Vec::with_capacity(resolved.len());
            runtime.begin_check();
            for unit in resolved {
                responses.push(runtime.gate_with_options(unit, gate_env, mode, again)?);
            }
            output.emit(
                || {
                    if explicit_single {
                        response::gate(&responses[0])
                    } else {
                        let items: Vec<_> = responses.iter().map(response::gate).collect();
                        json!({ "units": items })
                    }
                },
                |out| {
                    for response in &responses {
                        write_decisions(out, &response.event.unit, &response.decisions)?;
                        write_gate(
                            out,
                            &response.event,
                            &response.decisions,
                            Some(&response.source),
                            Some(&response.tool),
                            response.comparison.as_ref(),
                            Some(response.comparison_in_force),
                            response.errors_checked_by_kind_only,
                            Some((
                                response.outputs_matched,
                                response.outputs_total,
                                response.outputs_not_run,
                            )),
                            Some(&response.independence),
                            Some(&response.sealed),
                            Some(response.mode),
                            Some(response.defaults),
                            verbose || strict,
                        )?;
                        if let Some(report) = &response.comparison {
                            write_comparison(out, report)?;
                        }
                        if let Some(next) = gate_next_hint(&response.event, &response.decisions) {
                            writeln!(out, "Next: {next}")?;
                        }
                    }
                    Ok(())
                },
            )?;
            return Ok(passed(
                responses.iter().all(|response| response.event.passed),
            ));
        }
        Command::Status { unit } => {
            let response = ata_runtime::open(project, config())?
                .api()
                .status(StatusRequest { unit })?;
            output.emit(
                || response::status(&response),
                |out| {
                    if response.units.is_empty() {
                        writeln!(out, "No discovered units")?;
                    }
                    for entry in &response.units {
                        write_status_line(out, entry)?;
                        for reason in &entry.reasons {
                            writeln!(out, "  {}", reason.escape_debug())?;
                        }
                        if let Some(contract) = &entry.contract_digest {
                            writeln!(out, "  contract {contract}")?;
                        }
                        if let Some(policy) = &entry.policy_digest {
                            writeln!(out, "  policy {policy}")?;
                        }
                        for proposal in &entry.unauthenticated_decisions {
                            writeln!(out, "  Unauthenticated decision for {proposal:?}")?;
                        }
                    }
                    if response.tool.snapshot_replaced {
                        writeln!(
                            out,
                            "Tool snapshot replaced {} time(s)",
                            response.tool.replacement_count
                        )?;
                    }
                    if let Some(hint) = status_next_hint(&response.units) {
                        writeln!(out, "Next: {hint}")?;
                    }
                    Ok(())
                },
            )?;
        }
        Command::Operation(operation) => return commands::operation::run(operation).map(passed),
        Command::Scenarios(command) => return commands::scenarios::run(command).map(passed),
        Command::Driver { name } => return Ok(passed(commands::driver::run(name))),
        Command::Fuzzer { name } => return commands::fuzzer::run(name).map(passed),
    }
    Ok(ExitCode::SUCCESS)
}

fn resolve_units(
    runtime: &mut ata_runtime::Runtime,
    units: Vec<String>,
) -> Result<Vec<String>, ApiError> {
    if !units.is_empty() {
        return Ok(units);
    }
    let status = runtime.api().status(StatusRequest { unit: None })?;
    let supported: Vec<String> = status
        .units
        .into_iter()
        .filter(|entry| entry.status != UnitStatus::NotSupported)
        .map(|entry| entry.unit)
        .collect();
    if supported.is_empty() {
        return Err(invalid_request(
            "no supported discovered units; run `ata start` first",
        ));
    }
    Ok(supported)
}

fn resolve_agent_units(
    runtime: &mut ata_runtime::AgentRuntime,
    units: Vec<String>,
) -> Result<Vec<String>, ApiError> {
    if !units.is_empty() {
        return Ok(units);
    }
    let states = runtime.agent_status(StatusRequest { unit: None })?;
    let supported: Vec<String> = states
        .into_iter()
        .filter(|entry| entry.status != UnitStatus::NotSupported)
        .map(|entry| entry.unit)
        .collect();
    if supported.is_empty() {
        return Err(invalid_request(
            "no supported discovered units; run `ata start` first",
        ));
    }
    Ok(supported)
}

/// Whether the answer on stdout must be read by a person too.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadsStdout {
    Yes,
    No,
}

/// Refuse a command that only a person may run when nobody sits in front of it. A process of the
/// same user can imitate a terminal, so this keeps an agent from a mistake, not from an attack.
fn require_terminal(command: &str, stdout: ReadsStdout) -> Result<(), ApiError> {
    let streams = match stdout {
        ReadsStdout::Yes => "stdin, stdout and stderr",
        ReadsStdout::No => "stdin and stderr",
    };
    let is_terminal = io::stdin().is_terminal()
        && io::stderr().is_terminal()
        && (stdout == ReadsStdout::No || io::stdout().is_terminal());
    if is_terminal {
        return Ok(());
    }
    Err(invalid_request(&format!(
        "{command} requires interactive {streams} terminals: a person has to run it"
    )))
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
