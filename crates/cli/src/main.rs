//! Command-line interface to the embedded ATA migration kernel.
//!
//! `main` parses arguments and `execute` dispatches each subcommand to an `ata_runtime::Runtime`
//! method; the CLI wraps the runtime and holds no business logic.
//!
//! - `args`: clap definitions of every subcommand and its help text.
//! - `commands`: subcommands with their own module: the prompts of `decide`, and host commands
//!   such as the `ata driver <name>` dispatch to the shipped drivers in `ata_drivers`.
//! - `output`: human-readable and canonical-JSON rendering of responses.

mod args;
mod commands;
mod output;

use std::{
    collections::BTreeSet,
    io::{self, IsTerminal, Write},
    process::ExitCode,
    time::Duration,
};

use ata_runtime::{
    InitOptions, Runtime, RuntimeConfig, ToolSource,
    diff::{DiffRequest, Verdict},
    response,
};
use ata_types::{
    api::{
        AddInputsRequest, ApiError, BaselineResponse, ErrorCode, GateEnvironment, ProposalRequest,
        ProposeContractRequest, ProposePolicyRequest, ProposeRemovalRequest, RecordRequest,
        StatusRequest, UnitInputs, UnitRequest, UnitStatus,
    },
    confidence::ConfidenceRequest,
    decisions::DecisionMode,
    json::serde_json::json,
    policy::VerificationMode,
};
use clap::Parser as _;

use args::{Args, Command, GateEnvArg, ModeArg, ShowCommand};
use output::{
    Output, approved_next_hint, canonical, gate_next_hint, mode_name, printable, record_next_hint,
    show_comparison, show_confidence, show_gate, show_proposal, show_seal_summary,
    status_next_hint, write_added_inputs, write_compare_header, write_context, write_decisions,
    write_init, write_proposed, write_record, write_status_line,
};

fn main() -> ExitCode {
    let args = Args::parse();
    let json = args.json;
    match execute(args) {
        Ok(code) => code,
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
        command,
    } = args;
    let output = Output { json };
    match command {
        Command::Init {
            tool,
            manifest,
            source,
            target,
            workspace,
            no_snapshot,
        } => {
            let tool_source = match (tool, manifest) {
                (Some(name), None) => ToolSource::Installed(name),
                (None, Some(path)) => ToolSource::Manifest(path),
                _ => {
                    return Err(invalid_request(
                        "init requires exactly one of --tool or --manifest",
                    ));
                }
            };
            let runtime = Runtime::init(
                project,
                InitOptions {
                    tool: tool_source,
                    source,
                    target,
                    workspace,
                    snapshot: !no_snapshot,
                },
                RuntimeConfig::from_env().with_authority(authority),
            )?;
            let accepted = runtime.accepted_source_defaults();
            let checkers = runtime.default_checkers()?;
            let snapshot_digest = if !no_snapshot {
                runtime.snapshot_digest()?
            } else {
                None
            };
            output.emit(
                || response::init(runtime.session()),
                || {
                    let mut out = io::stdout().lock();
                    let _ = write_init(
                        &mut out,
                        &runtime.session().workspace,
                        &accepted,
                        &checkers,
                        snapshot_digest.as_deref(),
                        &runtime.session().target,
                    );
                },
            );
        }
        Command::Snapshot => {
            let response = Runtime::replace_snapshot(
                project,
                RuntimeConfig::from_env().with_authority(authority),
            )?;
            output.emit(
                || response::snapshot(&response),
                || {
                    println!(
                        "Replaced tool snapshot: {} (replaces {}, replacement #{})",
                        response.snapshot_digest, response.replaces, response.replacement_count
                    );
                },
            );
        }
        Command::Discover => {
            let response =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?
                    .api()
                    .discover()?;
            output.emit(
                || response::discover(&response),
                || {
                    println!("Discovered {} units", response.units.len());
                    for unit in &response.units {
                        println!("  {:?} ({})", unit.id, unit.source);
                    }
                    println!("Next: ata record");
                },
            );
        }
        Command::Record {
            units,
            seal_count,
            no_seal,
        } => {
            let mut runtime =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?;
            let units = (!units.is_empty()).then_some(units);
            let effective_seal_count = if no_seal { 0 } else { seal_count };
            let run = runtime.record_with_options(
                RecordRequest { units },
                ata_runtime::RecordOptions {
                    seal_count: effective_seal_count,
                    seal_budget: ata_runtime::DEFAULT_SEAL_BUDGET,
                },
            )?;
            if !json && let Some(count) = run.auto_discovered {
                println!("Discovered {count} units");
            }
            let response = run.response;
            // Who accepted the replacements that this recording published.
            let mut accepted = Vec::new();
            if !json {
                for entry in &response.recorded {
                    if entry.proposal.is_none() {
                        continue;
                    }
                    let unit = Some(entry.unit.clone());
                    let status = runtime.api().status(StatusRequest { unit })?;
                    accepted.extend(
                        status
                            .units
                            .into_iter()
                            .flat_map(|unit| unit.decisions.accepted),
                    );
                }
            }
            output.emit(
                || response::record(&response),
                || {
                    let _ = write_record(&mut io::stdout().lock(), &response, &accepted);
                    for (unit, result) in &run.seals {
                        match result {
                            Ok(report) => show_seal_summary(report, effective_seal_count),
                            Err(err) => eprintln!(
                                "  {unit:?}: sealing skipped ({})",
                                err.message.escape_debug()
                            ),
                        }
                    }
                    let after_recovery = response.pending.first().is_some_and(|first| {
                        let proposal = first.proposal.clone();
                        runtime
                            .api()
                            .proposal(ProposalRequest { proposal })
                            .is_ok_and(|reviewed| reviewed.proposal.replaces == Some(None))
                    });
                    println!("Next: {}", record_next_hint(&response, after_recovery));
                },
            );
        }
        Command::AddInputs { unit, inputs } => {
            let scenarios = commands::scenarios::read(&inputs)?;
            let response =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?
                    .add_inputs(AddInputsRequest {
                        units: vec![UnitInputs { unit, scenarios }],
                    })?;
            output.emit(
                || response::add_inputs(&response),
                || {
                    let _ = write_added_inputs(&mut io::stdout().lock(), &response);
                    for entry in &response.units {
                        println!("Next: ata compare {}", entry.unit);
                    }
                },
            );
        }
        Command::RemoveInputs {
            unit,
            scenario_ids,
            reason,
        } => {
            let response =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?
                    .propose_removal(ProposeRemovalRequest {
                        unit,
                        scenario_ids,
                        reason,
                    })?;
            output.emit(
                || response::propose(&response),
                || {
                    let _ = write_proposed(&mut io::stdout().lock(), &response);
                },
            );
        }
        Command::Seal { units, count } => {
            let explicit_single = units.len() == 1;
            let mut runtime =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?;
            let resolved = resolve_units(&mut runtime, units)?;
            let mut reports = Vec::with_capacity(resolved.len());
            for unit in resolved {
                let report = runtime.seal_unit(&unit, count, ata_runtime::DEFAULT_SEAL_BUDGET)?;
                reports.push(report);
            }
            output.emit(
                || {
                    if explicit_single {
                        let report = &reports[0];
                        response::seal(
                            &report.response,
                            report.dropped_failures,
                            report.dropped_nondeterministic,
                            report.budget_reached,
                        )
                    } else {
                        let items: Vec<_> = reports
                            .iter()
                            .map(|report| {
                                response::seal(
                                    &report.response,
                                    report.dropped_failures,
                                    report.dropped_nondeterministic,
                                    report.budget_reached,
                                )
                            })
                            .collect();
                        json!({ "units": items })
                    }
                },
                || {
                    for report in &reports {
                        show_seal_summary(report, count);
                    }
                },
            );
        }
        Command::Show { target } => match target {
            ShowCommand::Baseline { unit } => {
                let set = ata_runtime::open(
                    project,
                    RuntimeConfig::from_env().with_authority(authority),
                )?
                .api()
                .baseline(UnitRequest { unit })?;
                let baseline_response = BaselineResponse::from(&set);
                output.emit(
                    || response::baseline(&baseline_response),
                    || {
                        match &set.source {
                            Some(source) => println!("Baseline for {:?} ({source})", set.unit),
                            None => println!("Baseline for {:?}", set.unit),
                        }
                        println!("  digest: {}", baseline_response.baseline_digest);
                        println!("  revision: {:?}", set.revision);
                        println!(
                            "  scenarios: {} ({} observations)",
                            set.scenarios.len(),
                            set.observations.len()
                        );
                    },
                );
            }
            ShowCommand::Files { unit } => {
                let response = ata_runtime::open(
                    project,
                    RuntimeConfig::from_env().with_authority(authority),
                )?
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
            ShowCommand::Checkers => {
                let checkers = ata_runtime::open(
                    project,
                    RuntimeConfig::from_env().with_authority(authority),
                )?
                .checkers()?;
                output.emit(
                    || response::checkers(&checkers),
                    || {
                        if checkers.is_empty() {
                            println!("(no checkers)");
                        } else {
                            for checker in &checkers {
                                println!(
                                    "{}  v{}  {}",
                                    checker.name, checker.version, checker.digest
                                );
                            }
                        }
                    },
                );
            }
            ShowCommand::Context { unit } => {
                let envelope = ata_runtime::open(
                    project,
                    RuntimeConfig::from_env().with_authority(authority),
                )?
                .context(UnitRequest { unit })?;
                if json {
                    println!("{}", canonical(envelope));
                } else {
                    write_context(&mut io::stdout().lock(), &envelope).map_err(io_failure)?;
                }
            }
            ShowCommand::Proposal { proposal } => {
                let response = ata_runtime::open(
                    project,
                    RuntimeConfig::from_env().with_authority(authority),
                )?
                .api()
                .proposal(ProposalRequest { proposal })?;
                output.emit(
                    || response::proposal(&response),
                    || {
                        let mut out = io::stdout().lock();
                        let _ = show_proposal(&mut out, &response.proposal);
                        let _ = writeln!(out, "  digest: {}", response.proposal_digest);
                        for line in &response.review {
                            let _ = writeln!(out, "  {}", printable(line));
                        }
                    },
                );
            }
        },
        Command::Diff {
            old,
            new,
            samples,
            inputs,
            timeout_seconds,
            extra,
            ignore_stderr,
            ignore_file,
            read_with,
            jobs,
        } => {
            let inputs = commands::diff::read(samples, inputs)?;
            let report = ata_runtime::diff::diff(DiffRequest {
                old,
                new,
                directory: project,
                inputs,
                timeout: Duration::from_secs(timeout_seconds.get().into()),
                extra,
                ignore_stderr,
                jobs: jobs.map(usize::from),
                ignore_files: ignore_file,
                readers: read_with,
            })?;
            output.emit(|| response::diff(&report), || commands::diff::show(&report));
            return Ok(match report.verdict() {
                Verdict::NoDifference => ExitCode::SUCCESS,
                Verdict::Difference => ExitCode::FAILURE,
                Verdict::NotChecked => ExitCode::from(2),
            });
        }
        Command::Compare { units } => {
            let explicit_single = units.len() == 1;
            let mut runtime =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?;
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
                || {
                    let multi = results.len() > 1;
                    for (unit, response) in &results {
                        if multi {
                            println!("Unit {unit:?}");
                        }
                        let mut out = io::stdout().lock();
                        let _ = write_compare_header(&mut out, response);
                        drop(out);
                        show_comparison(&response.comparison);
                    }
                },
            );
            return Ok(passed(results.iter().all(|(_, response)| {
                response.comparison.complete() && response.comparison.no_mismatch()
            })));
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
                    ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?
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
                    ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?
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
                write_proposed(&mut io::stdout().lock(), &response).map_err(io_failure)?;
            }
        }
        Command::Decide {
            proposal,
            approve,
            mode,
            ..
        } => {
            let input = io::stdin();
            let prompt = io::stderr();
            if !input.is_terminal() || !prompt.is_terminal() {
                return Err(invalid_request(
                    "decide requires interactive stdin and stderr terminals",
                ));
            }
            let mut runtime =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?;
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
                    || {
                        let decision = if approve { "Approved" } else { "Rejected" };
                        println!("{decision} {}", response.decision.proposal);
                        if approve {
                            println!("Next: {}", approved_next_hint(&reviewed_proposal));
                        } else {
                            println!("Next: ata status");
                        }
                    },
                );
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
                    || {
                        println!("Decision mode: {}", mode_name(response.mode));
                        let mut next = BTreeSet::new();
                        for decision in &response.accepted {
                            println!("Accepted {}", decision.proposal);
                            next.extend(
                                listed
                                    .iter()
                                    .filter(|entry| entry.proposal.id == decision.proposal)
                                    .map(|entry| approved_next_hint(&entry.proposal)),
                            );
                        }
                        for hint in next {
                            println!("Next: {hint}");
                        }
                    },
                );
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
                    || {
                        let mut next = BTreeSet::new();
                        for walked in &decided {
                            let decision = if walked.approved {
                                next.insert(approved_next_hint(&walked.proposal));
                                "Approved"
                            } else {
                                "Rejected"
                            };
                            println!("{decision} {}", walked.proposal.id);
                        }
                        for hint in next {
                            println!("Next: {hint}");
                        }
                    },
                );
            }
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
            let response =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?
                    .api()
                    .recover()?;
            output.emit(
                || response::recover(&response),
                || {
                    println!("Recovered: {}", response.recovered.description());
                    println!("Next: ata record");
                },
            );
        }
        Command::Reproduce { units } => {
            let explicit_single = units.len() == 1;
            let mut runtime =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?;
            let resolved = resolve_units(&mut runtime, units)?;
            let mut responses = Vec::with_capacity(resolved.len());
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
                || {
                    for response in &responses {
                        println!(
                            "Reproduced {:?} (baseline {}, original revision {:?})",
                            response.unit, response.baseline_digest, response.original_revision
                        );
                    }
                    if responses.len() == 1 {
                        println!("Next: ata gate {} --env separate", responses[0].unit);
                    } else {
                        println!("Next: ata gate --env separate");
                    }
                },
            );
        }
        Command::Gate {
            units,
            env,
            strict,
            verbose,
        } => {
            let explicit_single = units.len() == 1;
            let mode = if strict {
                VerificationMode::Strict
            } else {
                VerificationMode::Default
            };
            let (mut runtime, gate_env) = match env {
                GateEnvArg::Local => (
                    ata_runtime::open(
                        project,
                        RuntimeConfig::from_env().with_authority(authority),
                    )?,
                    GateEnvironment::Local,
                ),
                GateEnvArg::Separate => (
                    ata_runtime::open(
                        project,
                        RuntimeConfig {
                            separate: true,
                            ..RuntimeConfig::from_env().with_authority(authority)
                        },
                    )?,
                    GateEnvironment::Separate,
                ),
            };
            let resolved = resolve_units(&mut runtime, units)?;
            let mut responses = Vec::with_capacity(resolved.len());
            for unit in resolved {
                responses.push(runtime.gate_with_env_and_mode(unit, gate_env, mode)?);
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
                || {
                    let all_passed = responses.iter().all(|response| response.event.passed);
                    for response in &responses {
                        let _ = write_decisions(
                            &mut io::stdout().lock(),
                            &response.event.unit,
                            &response.decisions,
                        );
                        show_gate(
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
                            Some(response.mode),
                            Some(response.defaults),
                            verbose || strict,
                        );
                        if let Some(report) = &response.comparison {
                            show_comparison(report);
                        }
                        if !response.event.passed {
                            println!("Next: {}", gate_next_hint(&response.event));
                        }
                    }
                    if all_passed {
                        println!("Next: ata confidence");
                    }
                },
            );
            return Ok(passed(
                responses.iter().all(|response| response.event.passed),
            ));
        }
        Command::Status { unit } => {
            let response =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?
                    .api()
                    .status(StatusRequest { unit })?;
            output.emit(
                || response::status(&response),
                || {
                    if response.units.is_empty() {
                        println!("No discovered units");
                    }
                    for entry in &response.units {
                        let mut out = io::stdout().lock();
                        let _ = write_status_line(&mut out, entry);
                        drop(out);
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
                    if let Some(hint) = status_next_hint(&response.units) {
                        println!("Next: {hint}");
                    }
                },
            );
        }
        Command::Confidence { unit } => {
            let response =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?
                    .api()
                    .confidence(ConfidenceRequest { unit })?;
            output.emit(
                || response::confidence(&response),
                || show_confidence(&response),
            );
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
            "no supported discovered units; run `ata discover` or `ata record` first",
        ));
    }
    Ok(supported)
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
