//! Command-line interface to the embedded ATA migration kernel.
//!
//! `main` parses arguments and `execute` dispatches each subcommand to an `ata_runtime::Runtime`
//! method; the CLI wraps the runtime and holds no business logic.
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

use ata_runtime::{InitOptions, Runtime, RuntimeConfig, ToolSource, diff::Verdict, response};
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
    show_proposal, status_next_hint, write_added_inputs, write_compare_header, write_comparison,
    write_confidence, write_context, write_decisions, write_gate, write_init, write_proposed,
    write_record, write_seal_summary, write_status_line,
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
        command,
    } = args;
    let output = Output { json };
    match command {
        Command::Start(options) => {
            let request = options.request()?;
            let seal_count = request.record.seal_count;
            let config = RuntimeConfig::from_env().with_authority(authority);
            let report = ata_runtime::start::start(project, request, config)?;
            output.emit(
                || response::start(&report),
                |out| commands::start::show(out, &report, seal_count),
            )?;
            return Ok(match report.is_complete() {
                true => ExitCode::SUCCESS,
                false => ExitCode::from(2),
            });
        }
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
                |out| {
                    write_init(
                        out,
                        &runtime.session().workspace,
                        &accepted,
                        &checkers,
                        snapshot_digest.as_deref(),
                        &runtime.session().target,
                    )?;
                    Ok(())
                },
            )?;
        }
        Command::Snapshot => {
            let response = Runtime::replace_snapshot(
                project,
                RuntimeConfig::from_env().with_authority(authority),
            )?;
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
        Command::Discover => {
            let response =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?
                    .api()
                    .discover()?;
            output.emit(
                || response::discover(&response),
                |out| {
                    writeln!(out, "Discovered {} units", response.units.len())?;
                    for unit in &response.units {
                        writeln!(out, "  {:?} ({})", unit.id, unit.source)?;
                    }
                    writeln!(out, "Next: ata record")?;
                    Ok(())
                },
            )?;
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
                |out| {
                    if let Some(count) = run.auto_discovered {
                        writeln!(out, "Discovered {count} units")?;
                    }
                    write_record(out, &response, &accepted)?;
                    for (unit, result) in &run.seals {
                        match result {
                            Ok(report) => write_seal_summary(out, report, effective_seal_count)?,
                            Err(err) => writeln!(
                                out,
                                "  {unit:?}: sealing skipped ({})",
                                err.message.escape_debug()
                            )?,
                        }
                    }
                    let after_recovery = response.pending.first().is_some_and(|first| {
                        let proposal = first.proposal.clone();
                        runtime
                            .api()
                            .proposal(ProposalRequest { proposal })
                            .is_ok_and(|reviewed| reviewed.proposal.replaces == Some(None))
                    });
                    writeln!(out, "Next: {}", record_next_hint(&response, after_recovery))?;
                    Ok(())
                },
            )?;
        }
        Command::Add(options) => {
            let config = RuntimeConfig::from_env().with_authority(authority);
            let report = ata_runtime::add::add(project, options.request()?, config)?;
            output.emit(
                || response::add(&report),
                |out| commands::add::show(out, &report),
            )?;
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
                |out| {
                    write_added_inputs(out, &response)?;
                    for entry in &response.units {
                        writeln!(out, "Next: ata compare {}", entry.unit)?;
                    }
                    Ok(())
                },
            )?;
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
                |out| write_proposed(out, &response),
            )?;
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
                |out| {
                    for report in &reports {
                        write_seal_summary(out, report, count)?;
                    }
                    Ok(())
                },
            )?;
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
                let response = ata_runtime::open(
                    project,
                    RuntimeConfig::from_env().with_authority(authority),
                )?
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
                let checkers = ata_runtime::open(
                    project,
                    RuntimeConfig::from_env().with_authority(authority),
                )?
                .checkers()?;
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
                let envelope = ata_runtime::open(
                    project,
                    RuntimeConfig::from_env().with_authority(authority),
                )?
                .context(UnitRequest { unit })?;
                output.emit(|| envelope.clone(), |out| write_context(out, &envelope))?;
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
            let config = RuntimeConfig::from_env().with_authority(authority);
            let report = options.run(project, config)?;
            output.emit(
                || response::diff(&report),
                |out| commands::diff::show(out, &report),
            )?;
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
                |out| {
                    writeln!(out, "Recovered: {}", response.recovered.description())?;
                    writeln!(out, "Next: ata record")?;
                    Ok(())
                },
            )?;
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
                |out| {
                    for response in &responses {
                        writeln!(
                            out,
                            "Reproduced {:?} (baseline {}, original revision {:?})",
                            response.unit, response.baseline_digest, response.original_revision
                        )?;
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
                |out| {
                    let all_passed = responses.iter().all(|response| response.event.passed);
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
                            Some(response.mode),
                            Some(response.defaults),
                            verbose || strict,
                        )?;
                        if let Some(report) = &response.comparison {
                            write_comparison(out, report)?;
                        }
                        if !response.event.passed {
                            writeln!(out, "Next: {}", gate_next_hint(&response.event))?;
                        }
                    }
                    if all_passed {
                        writeln!(out, "Next: ata confidence")?;
                    }
                    Ok(())
                },
            )?;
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
        Command::Confidence { unit } => {
            let response =
                ata_runtime::open(project, RuntimeConfig::from_env().with_authority(authority))?
                    .api()
                    .confidence(ConfidenceRequest { unit })?;
            output.emit(
                || response::confidence(&response),
                |out| write_confidence(out, &response),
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
