//! Command-line front end to the embedded migration kernel.

mod args;
mod driver;
mod fuzzer;
mod migrate;
mod operation;
mod scenarios;

use std::{
    io::{self, IsTerminal, Write},
    process::ExitCode,
};

use ata_runtime::{InitOptions, SourceDefaults, ToolSource, response};
use ata_types::{
    api::{
        ApiError, BaselineResponse, CompareResponse, DecideRequest, ErrorCode, GateEnvironment,
        ProposalRequest, ProposeContractRequest, ProposePolicyRequest, RecordRequest,
        StatusRequest, ToolOrigin, ToolProvenance, UnitRequest, UserDecisionApi,
    },
    compare::{CompareReport, ComparisonInForce, ComparisonSource},
    confidence::{ConfidenceRequest, ConfidenceResponse, IndependenceSummary},
    contract::CompareSettings,
    json::{canonical_json, serde_json::Value},
    policy::{DefaultsProvenance, ToolCheckerSpec, ToolPolicyDefaults, VerificationMode},
    state::{Action, GateEvent, Proposal},
};

use args::{Args, Command, GateEnvArg};

fn main() -> ExitCode {
    let args = args::parse();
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
            let runtime = ata_runtime::init_with_authority(
                project,
                InitOptions {
                    tool: tool_source,
                    source,
                    target,
                    workspace,
                    snapshot: !no_snapshot,
                },
                authority,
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
            let response = ata_runtime::replace_snapshot(project)?;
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
            let response = ata_runtime::open_with_authority(project, authority)?
                .api()
                .discover()?;
            output.emit(
                || response::discover(&response),
                || {
                    println!("Discovered {} units", response.units.len());
                    for unit in &response.units {
                        println!("  {:?} ({})", unit.id, unit.source);
                    }
                },
            );
        }
        Command::Record {
            units,
            seal_count,
            no_seal,
        } => {
            let units = (!units.is_empty()).then_some(units);
            let mut runtime = ata_runtime::open_with_authority(project, authority)?;
            let response = runtime.api().record(RecordRequest { units })?;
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
            if !no_seal && seal_count > 0 {
                for entry in &response.recorded {
                    match runtime.seal_unit(
                        &entry.unit,
                        seal_count,
                        None,
                        ata_runtime::DEFAULT_SEAL_BUDGET,
                    ) {
                        Ok(report) => {
                            if !json {
                                show_seal_summary(&report, seal_count);
                            }
                        }
                        Err(err) => {
                            if !json {
                                eprintln!(
                                    "  {:?}: sealing skipped ({})",
                                    entry.unit,
                                    err.message.escape_debug()
                                );
                            }
                        }
                    }
                }
            }
        }
        Command::Seal { unit, count, seed } => {
            let mut runtime = ata_runtime::open_with_authority(project, authority)?;
            let report = runtime.seal_unit(&unit, count, seed, ata_runtime::DEFAULT_SEAL_BUDGET)?;
            output.emit(
                || {
                    response::seal(
                        &report.response,
                        report.dropped_failures,
                        report.dropped_nondeterministic,
                        report.budget_reached,
                    )
                },
                || show_seal_summary(&report, count),
            );
        }
        Command::Baseline { unit } => {
            let set = ata_runtime::open_with_authority(project, authority)?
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
        Command::Files { unit } => {
            let response = ata_runtime::open_with_authority(project, authority)?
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
            let checkers = ata_runtime::open_with_authority(project, authority)?.checkers()?;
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
            let response = ata_runtime::open_with_authority(project, authority)?
                .api()
                .compare(UnitRequest { unit })?;
            output.emit(
                || response::compare(&response),
                || {
                    let mut out = io::stdout().lock();
                    let _ = write_compare_header(&mut out, &response);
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
                    ata_runtime::open_with_authority(project, authority)?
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
                    ata_runtime::open_with_authority(project, authority)?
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
        Command::Proposal { proposal } => {
            let response = ata_runtime::open_with_authority(project, authority)?
                .api()
                .proposal(ProposalRequest { proposal })?;
            output.emit(
                || response::proposal(&response),
                || {
                    let mut out = io::stdout().lock();
                    let _ = show_proposal(&mut out, &response.proposal);
                    let _ = writeln!(out, "  digest: {}", response.proposal_digest);
                    for line in &response.review {
                        let _ = writeln!(out, "  {line}");
                    }
                },
            );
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
            let mut runtime = ata_runtime::open_with_authority(project, authority)?;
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
            let response = ata_runtime::open_with_authority(project, authority)?
                .api()
                .recover()?;
            output.emit(
                || response::recover(&response),
                || println!("Recovered: {}", response.recovered.description()),
            );
        }
        Command::Reproduce { unit } => {
            let response = ata_runtime::open_with_authority(project, authority)?.reproduce(unit)?;
            output.emit(
                || response::reproduce(&response),
                || {
                    println!(
                        "Reproduced {:?} (baseline {}, original revision {:?})",
                        response.unit, response.baseline_digest, response.original_revision
                    );
                },
            );
        }
        Command::Gate {
            unit,
            env,
            strict,
            verbose,
        } => {
            let mode = if strict {
                VerificationMode::Strict
            } else {
                VerificationMode::Default
            };
            let response = match env {
                GateEnvArg::Local => ata_runtime::open_with_authority(project, authority)?
                    .gate_with_env_and_mode(unit, GateEnvironment::Local, mode)?,
                GateEnvArg::Separate => {
                    ata_runtime::open_separate_with_authority(project, authority)?
                        .gate_with_env_and_mode(unit, GateEnvironment::Separate, mode)?
                }
            };
            output.emit(
                || response::gate(&response),
                || {
                    show_gate(
                        &response.event,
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
                },
            );
            return Ok(response.event.passed);
        }
        Command::Status { unit } => {
            let response = ata_runtime::open_with_authority(project, authority)?
                .api()
                .status(StatusRequest { unit })?;
            output.emit(
                || response::status(&response),
                || {
                    if response.units.is_empty() {
                        println!("No discovered units");
                    }
                    for entry in &response.units {
                        println!(
                            "{:?} ({}): {}",
                            entry.unit,
                            entry.source,
                            response::unit_status(entry.status)
                        );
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
        Command::Confidence { unit } => {
            let response = ata_runtime::open_with_authority(project, authority)?
                .api()
                .confidence(ConfidenceRequest { unit })?;
            output.emit(
                || response::confidence(&response),
                || show_confidence(&response),
            );
        }
        Command::Context { unit } => {
            let envelope = ata_runtime::open_with_authority(project, authority)?
                .context(UnitRequest { unit })?;
            if json {
                println!("{}", canonical(envelope));
            } else {
                write_context(&mut io::stdout().lock(), &envelope).map_err(io_failure)?;
            }
        }
        Command::Migrate {
            unit,
            attempts,
            deadline_seconds,
            agent,
        } => {
            return migrate::run(
                project,
                authority,
                unit,
                attempts,
                deadline_seconds,
                agent,
                &output,
            );
        }
        Command::Operation(operation) => return operation::run(operation),
        Command::Scenarios(command) => return scenarios::run(command),
        Command::Driver { name } => return Ok(driver::run(name)),
        Command::Fuzzer { name } => return fuzzer::run(name),
    }
    Ok(true)
}

fn show_seal_summary(report: &ata_runtime::SealUnitReport, target_count: usize) {
    let mut note = String::new();
    if report.budget_reached {
        note.push_str(&format!(
            " (budget reached; run 'ata seal {}' to add more)",
            report.response.unit
        ));
    }
    println!(
        "  {:?}: sealed {} fuzzed scenarios (target {}, {} unspent in pool){note}",
        report.response.unit, report.response.added, target_count, report.response.remaining
    );
}

fn describe_settings(settings: CompareSettings) -> String {
    if settings.is_exact() {
        "exact (key_order=true, messages=true, error_native=true)".into()
    } else {
        format!(
            "key_order={}, messages={}, error_native={}",
            settings.key_order, settings.messages, settings.error_native
        )
    }
}

fn format_comparison_in_force(
    comparison_in_force: Option<ComparisonInForce>,
    contract_digest: Option<&str>,
    errors_checked_by_kind_only: u64,
) -> String {
    let base = match comparison_in_force {
        Some(ComparisonInForce {
            settings,
            source: ComparisonSource::Default,
        }) => format!("default {}", describe_settings(settings)),
        Some(ComparisonInForce {
            settings,
            source: ComparisonSource::Tool,
        }) => format!("tool combination: {}", describe_settings(settings)),
        Some(ComparisonInForce {
            settings,
            source: ComparisonSource::Contract,
        }) => match contract_digest {
            Some(digest) => format!("unit contract {digest}: {}", describe_settings(settings)),
            None => format!("unit contract: {}", describe_settings(settings)),
        },
        None => match contract_digest {
            Some(digest) => format!("unit contract {digest}"),
            None => format!("default {}", describe_settings(CompareSettings::default())),
        },
    };
    let kind_only =
        comparison_in_force.is_some_and(|c| !c.settings.messages && !c.settings.error_native);
    if errors_checked_by_kind_only > 0 || kind_only {
        let noun = if errors_checked_by_kind_only == 1 {
            "error"
        } else {
            "errors"
        };
        format!("{base}, {errors_checked_by_kind_only} {noun} checked by kind only")
    } else {
        base
    }
}

fn write_policy_defaults(
    out: &mut impl Write,
    prefix: &str,
    policy: &ToolPolicyDefaults,
) -> io::Result<()> {
    if let Some(hidden) = policy.hidden_count {
        writeln!(out, "{prefix}hidden_count: {hidden}")?;
    }
    if let Some(sealed) = policy.sealed {
        let mut parts = Vec::new();
        if let Some(batch) = sealed.batch_size {
            parts.push(format!("batch_size={batch}"));
        }
        if let Some(strict_batch) = sealed.strict_batch_size {
            parts.push(format!("strict_batch_size={strict_batch}"));
        }
        if !parts.is_empty() {
            writeln!(out, "{prefix}sealed: {}", parts.join(", "))?;
        }
    }
    if let Some(cs) = &policy.copy_scan {
        if cs.enabled == Some(false) {
            writeln!(out, "{prefix}copy_scan: disabled (tool default)")?;
        }
        if let Some(ignore) = &cs.ignore
            && !ignore.is_empty()
        {
            writeln!(out, "{prefix}copy_scan.ignore: {}", ignore.join(", "))?;
        }
    }
    Ok(())
}

fn write_init(
    out: &mut impl Write,
    workspace: &str,
    accepted_sources: &[SourceDefaults],
    checkers: &[ToolCheckerSpec],
    snapshot_digest: Option<&str>,
    target: &str,
) -> io::Result<()> {
    writeln!(out, "Initialized migration into {workspace:?}")?;
    match snapshot_digest {
        Some(digest) => writeln!(out, "Tool snapshot: pinned ({digest})")?,
        None => writeln!(
            out,
            "Tool snapshot: unpinned (--no-snapshot); ran independently will be capped at unknown"
        )?,
    }
    for entry in accepted_sources {
        let source = &entry.source;
        match entry.compare {
            Some(settings) => writeln!(
                out,
                "Comparison ({source} -> {target}, tool combination): {}",
                describe_settings(settings)
            )?,
            None => writeln!(
                out,
                "Comparison ({source} -> {target}, default): {}",
                describe_settings(CompareSettings::default())
            )?,
        }
        for rule in &entry.may_differ {
            writeln!(
                out,
                "  may-differ ({source} -> {target}): {} ({})",
                rule.id,
                rule.path.render()
            )?;
        }
        if let Some(policy) = &entry.policy {
            write_policy_defaults(out, &format!("  policy ({source} -> {target}): "), policy)?;
        }
    }
    for checker in checkers {
        let mode_label = if checker.optional {
            "optional (--strict)"
        } else {
            "default"
        };
        writeln!(
            out,
            "Checker: {} (kind={}, {}, {mode_label})",
            checker.name, checker.kind, checker.identity.digest
        )?;
    }
    writeln!(
        out,
        "To override defaults for a unit, submit a contract or policy with `ata propose` and approve it with `ata decide`."
    )
}

fn write_error_tiers(out: &mut impl Write, report: &CompareReport) -> io::Result<()> {
    let summary = report.error_tier_summary();
    if !summary.has_error_tiers() {
        return Ok(());
    }
    let mut parts = Vec::new();
    if summary.error_kind > 0 {
        parts.push(format!("{} error-kind", summary.error_kind));
    }
    if summary.native > 0 {
        parts.push(format!("{} native", summary.native));
    }
    if summary.message > 0 {
        parts.push(format!("{} message", summary.message));
    }
    if summary.other > 0 {
        parts.push(format!("{} other", summary.other));
    }
    writeln!(out, "  failing points: {}", parts.join(", "))?;
    if summary.only_messages() {
        writeln!(out, "  failed only on error messages")?;
    }
    Ok(())
}

fn write_compare_header(out: &mut impl Write, response: &CompareResponse) -> io::Result<()> {
    writeln!(out, "Target revision {:?}", response.target_revision)?;
    match &response.baseline_digest {
        Some(baseline) => writeln!(out, "Baseline {baseline}")?,
        None => writeln!(out, "No baseline: evaluating contract requirements only")?,
    }
    match &response.contract_digest {
        Some(contract) => writeln!(out, "Contract {contract}")?,
        None => writeln!(out, "No approved contract: every point is preserved")?,
    }
    writeln!(
        out,
        "Comparison: {}",
        format_comparison_in_force(
            Some(response.comparison_in_force),
            response.contract_digest.as_deref(),
            response.errors_checked_by_kind_only,
        )
    )?;
    write_error_tiers(out, &response.comparison)
}

fn format_outputs_match(matched: u64, evaluated: u64, not_run: u64) -> String {
    if not_run > 0 {
        format!("{matched}/{evaluated} ({not_run} not-run)")
    } else {
        format!("{matched}/{evaluated}")
    }
}

#[allow(clippy::too_many_arguments)]
fn show_gate(
    gate: &GateEvent,
    source: Option<&str>,
    tool: Option<&ToolProvenance>,
    comparison: Option<&CompareReport>,
    comparison_in_force: Option<ComparisonInForce>,
    errors_checked_by_kind_only: u64,
    outputs: Option<(u64, u64, u64)>,
    independence: Option<&IndependenceSummary>,
    mode: Option<VerificationMode>,
    defaults: Option<DefaultsProvenance>,
    show_breakdown: bool,
) {
    let mut out = io::stdout().lock();
    let _ = write_gate(
        &mut out,
        gate,
        source,
        tool,
        comparison,
        comparison_in_force,
        errors_checked_by_kind_only,
        outputs,
        independence,
        mode,
        defaults,
        show_breakdown,
    );
}

#[allow(clippy::too_many_arguments)]
fn write_gate(
    out: &mut impl Write,
    gate: &GateEvent,
    source: Option<&str>,
    tool: Option<&ToolProvenance>,
    comparison: Option<&CompareReport>,
    comparison_in_force: Option<ComparisonInForce>,
    errors_checked_by_kind_only: u64,
    outputs: Option<(u64, u64, u64)>,
    independence: Option<&IndependenceSummary>,
    mode: Option<VerificationMode>,
    defaults: Option<DefaultsProvenance>,
    show_breakdown: bool,
) -> io::Result<()> {
    let result = if gate.passed { "passed" } else { "failed" };
    let counts: Vec<_> = gate
        .counts
        .iter()
        .map(|(k, v)| format!("{v} {k}"))
        .collect();
    writeln!(
        out,
        "Gate {result} for {:?}: {}",
        gate.unit,
        counts.join(", ")
    )?;
    if let Some(mode) = mode {
        writeln!(out, "  mode: {}", mode.as_str())?;
    }
    if let Some((matched, evaluated, not_run)) = outputs {
        writeln!(
            out,
            "  outputs match: {}",
            format_outputs_match(matched, evaluated, not_run)
        )?;
    }
    if let Some(ind) = independence {
        writeln!(out, "  ran independently: {}", ind.verdict.as_str())?;
        for item in &ind.evidence {
            writeln!(out, "    {}", item.escape_debug())?;
        }
    }
    if let Some(source) = source {
        writeln!(out, "  source: {source}")?;
    }
    if let Some(tool) = tool {
        let origin = match tool.origin {
            ToolOrigin::Installed => "installed",
            ToolOrigin::Manifest => "manifest",
        };
        if tool.snapshotted {
            let digest = tool.snapshot_digest.as_deref().unwrap_or("unknown");
            if tool.snapshot_replaced {
                writeln!(
                    out,
                    "  tool: {origin} {:?} (snapshot {digest}, replaced {} time(s))",
                    tool.reference, tool.replacement_count
                )?;
            } else {
                writeln!(
                    out,
                    "  tool: {origin} {:?} (snapshot {digest})",
                    tool.reference
                )?;
            }
        } else {
            writeln!(
                out,
                "  tool: unpinned ({origin} {:?}, not snapshotted)",
                tool.reference
            )?;
        }
    }
    if let Some(defaults) = defaults {
        writeln!(
            out,
            "  defaults: contract={}, policy={}, checkers={}",
            defaults.contract.as_str(),
            defaults.policy.as_str(),
            defaults.checkers.as_str()
        )?;
    }
    writeln!(
        out,
        "  comparison: {}",
        format_comparison_in_force(
            comparison_in_force,
            gate.contract_digest.as_deref(),
            errors_checked_by_kind_only,
        )
    )?;
    if let Some(report) = comparison {
        write_error_tiers(out, report)?;
    }
    if show_breakdown {
        if let Some(baseline) = &gate.baseline_digest {
            writeln!(out, "  baseline: {baseline}")?;
        }
        if let Some(contract) = &gate.contract_digest {
            writeln!(out, "  contract: {contract}")?;
        }
        if let Some(policy) = &gate.policy_digest {
            writeln!(out, "  policy: {policy}")?;
        }
        if let Some(orig_rev) = &gate.original_revision {
            writeln!(out, "  original revision: {orig_rev:?}")?;
        }
        if let Some(target_rev) = &gate.target_revision {
            writeln!(out, "  target revision: {target_rev:?}")?;
        }
        if let Some(plan) = &gate.plan_digest {
            writeln!(out, "  plan: {plan}")?;
        }
        if let Some(obs) = &gate.observations_digest {
            writeln!(out, "  observations: {obs}")?;
        }
        if let Some(revealed) = &gate.revealed_digest {
            writeln!(out, "  revealed: {revealed}")?;
        }
    }
    for reason in &gate.reasons {
        writeln!(out, "  {}", reason.escape_debug())?;
    }
    if let Some(report) = &gate.report_digest {
        writeln!(out, "  report {report}")?;
    }
    Ok(())
}

fn show_confidence(response: &ConfidenceResponse) {
    let mut out = io::stdout().lock();
    let _ = write_confidence(&mut out, response);
}

fn write_confidence(out: &mut impl Write, response: &ConfidenceResponse) -> io::Result<()> {
    if response.units.is_empty() {
        writeln!(out, "No discovered units")?;
        return Ok(());
    }
    for entry in &response.units {
        writeln!(
            out,
            "{:?}: {} ({})",
            entry.unit,
            entry.level.as_str(),
            entry.version
        )?;
        match entry.gate_passed {
            None => {
                writeln!(out, "  no trusted gate recorded")?;
                continue;
            }
            Some(passed) => {
                writeln!(out, "  gate: {}", if passed { "passed" } else { "failed" })?;
            }
        }
        writeln!(
            out,
            "  outputs match: {}",
            format_outputs_match(
                entry.outputs_matched,
                entry.outputs_total,
                entry.outputs_not_run
            )
        )?;
        writeln!(
            out,
            "  ran independently: {}",
            entry.ran_independently.as_str()
        )?;
        for item in &entry.independence_evidence {
            writeln!(out, "    {}", item.escape_debug())?;
        }
        if let Some(components) = &entry.components {
            if let Some(mode) = components.mode {
                writeln!(out, "  mode: {}", mode.as_str())?;
            }
            if let Some(tool) = &components.tool
                && !tool.snapshotted
            {
                writeln!(out, "  tool: unpinned")?;
            }
            if let Some(defaults) = components.defaults {
                writeln!(
                    out,
                    "  defaults: contract={}, policy={}, checkers={}",
                    defaults.contract.as_str(),
                    defaults.policy.as_str(),
                    defaults.checkers.as_str()
                )?;
            }
            for arm in &components.arms {
                writeln!(
                    out,
                    "  arm {}: {}/{} ({})",
                    arm.kind, arm.matched, arm.total, arm.status
                )?;
            }
            writeln!(
                out,
                "  sealed: {} (batch {}, remaining {})",
                components.sealed.status, components.sealed.batch_size, components.sealed.remaining
            )?;
            if let Some(reason) = &components.sealed.reason {
                writeln!(out, "    {}", reason.escape_debug())?;
            }
            writeln!(
                out,
                "  environment: {} (original_absent_checked={})",
                components.execution_isolation.method.as_str(),
                components.execution_isolation.original_absent_checked
            )?;
            writeln!(
                out,
                "  copy_scan: {} (matches={})",
                components.copy_scan.status, components.copy_scan.match_count
            )?;
            if !components.copy_scan.too_small_files.is_empty() {
                writeln!(
                    out,
                    "    too_small_files: {}",
                    components.copy_scan.too_small_files.join(", ")
                )?;
            }
            if let Some(reason) = &components.copy_scan.reason {
                writeln!(out, "    {}", reason.escape_debug())?;
            }
            for checker in &components.checkers {
                writeln!(
                    out,
                    "  checker {}: {} pass, {} fail, {} not-run",
                    checker.kind, checker.passed, checker.failed, checker.not_run
                )?;
            }
            let source = match components.comparison.source {
                ComparisonSource::Default => "default",
                ComparisonSource::Tool => "tool combination",
                ComparisonSource::Contract => "active contract",
            };
            writeln!(
                out,
                "  comparison: {source} (key_order={}, messages={}, error_native={}, relaxations={}, errors_by_kind_only={})",
                components.comparison.key_order,
                components.comparison.messages,
                components.comparison.error_native,
                components.comparison.has_contract_relaxations,
                components.comparison.errors_checked_by_kind_only
            )?;
            if components.stale {
                writeln!(out, "  staleness: stale")?;
                for reason in &components.stale_reasons {
                    writeln!(out, "    {}", reason.escape_debug())?;
                }
            } else {
                writeln!(out, "  staleness: current")?;
            }
        }
    }
    Ok(())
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

fn write_context(out: &mut impl Write, envelope: &Value) -> io::Result<()> {
    let unit = envelope["unit"].as_str().unwrap_or("?");
    let source = envelope["source"].as_str().unwrap_or("?");
    let tool = envelope["tool"].as_str().unwrap_or("?");
    let target = envelope["target"].as_str().unwrap_or("?");
    let phase = envelope["phase"].as_str().unwrap_or("?");
    let status = envelope["status"].as_str().unwrap_or("?");
    writeln!(
        out,
        "Context for {unit:?} ({source} -> {target}, tool {tool:?})"
    )?;
    writeln!(out, "  phase: {phase}")?;
    writeln!(out, "  status: {status}")?;
    if let Some(items) = envelope["items"].as_array() {
        writeln!(out, "  items: {}", items.len())?;
        for item in items {
            let severity = item["severity"].as_str().unwrap_or("info");
            let category = item["category"].as_str().unwrap_or("note");
            let message = item["message"].as_str().unwrap_or("");
            writeln!(
                out,
                "    [{severity}] {category}: {}",
                message.escape_debug()
            )?;
        }
    }
    if let Some(notes) = envelope["text"].as_array()
        && !notes.is_empty()
    {
        writeln!(out, "  notes: {}", notes.len())?;
        for note in notes {
            if let Some(text) = note.as_str() {
                writeln!(out, "    {}", text.escape_debug())?;
            }
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ata_types::{
        api::CompareResponse,
        compare::{
            CompareReport, ComparisonInForce, ComparisonSource, Diff, DiffKind, Outcome,
            PointReport, Status,
        },
        contract::{Category, CompareSettings},
        state::GateEvent,
    };

    use super::*;

    fn sample_gate(passed: bool, contract_digest: Option<&str>) -> GateEvent {
        GateEvent {
            unit: "calc".into(),
            at: "2026-12-15T00:00:00Z".into(),
            passed,
            inputs_digest:
                "sha256:0000000000000000000000000000000000000000000000000000000000000001".into(),
            baseline_digest: Some(
                "sha256:0000000000000000000000000000000000000000000000000000000000000002".into(),
            ),
            contract_digest: contract_digest.map(str::to_owned),
            policy_digest: None,
            original_revision: Some("r1".into()),
            target_revision: Some("t1".into()),
            plan_digest: None,
            observations_digest: None,
            report_digest: None,
            revealed_digest: None,
            counts: BTreeMap::from([("mismatch".into(), 1)]),
            reasons: Vec::new(),
        }
    }

    fn report_with_diffs(diffs: Vec<Vec<Diff>>) -> CompareReport {
        CompareReport {
            arm_kind: "visible".into(),
            points: diffs
                .into_iter()
                .enumerate()
                .map(|(i, differences)| PointReport {
                    scenario_id: format!("sha256:{i:064x}"),
                    point: "after-call".into(),
                    outcomes: vec![Outcome {
                        category: Category::Preserve,
                        rule_id: None,
                        path: None,
                        status: if differences.is_empty() {
                            Status::Match
                        } else {
                            Status::Mismatch
                        },
                        expectation: None,
                        differences,
                    }],
                    baseline_kind: None,
                    baseline: None,
                    target: None,
                })
                .collect(),
            unexpected: Vec::new(),
            failures: Vec::new(),
            unapplied: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn init_output_describes_default_and_tool_comparison() {
        let mut buf = Vec::new();
        write_init(
            &mut buf,
            "migrated",
            &[SourceDefaults {
                source: "python".into(),
                compare: None,
                may_differ: Vec::new(),
                policy: None,
            }],
            &[],
            Some("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            "rust",
        )
        .unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(
            text.contains("Initialized migration into \"migrated\""),
            "{text}"
        );
        assert!(text.contains("Tool snapshot: pinned"), "{text}");
        assert!(text.contains("python -> rust, default"), "{text}");
        assert!(text.contains("exact"), "{text}");
        assert!(text.contains("ata propose"), "{text}");
        assert!(text.contains("ata decide"), "{text}");

        let mut buf = Vec::new();
        write_init(
            &mut buf,
            "migrated",
            &[SourceDefaults {
                source: "python".into(),
                compare: Some(CompareSettings {
                    key_order: true,
                    messages: false,
                    error_native: false,
                }),
                may_differ: Vec::new(),
                policy: None,
            }],
            &[],
            None,
            "rust",
        )
        .unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("Tool snapshot: unpinned"), "{text}");
        assert!(text.contains("python -> rust, tool combination"), "{text}");
        assert!(
            text.contains("key_order=true, messages=false, error_native=false"),
            "{text}"
        );
    }

    #[test]
    fn gate_output_reports_comparison_source_kind_only_and_error_tiers() {
        let only_msg_report = report_with_diffs(vec![vec![Diff {
            path: "after-call:$.result.error.message".into(),
            kind: DiffKind::Message,
            expected: Some("\"old\"".into()),
            actual: Some("\"new\"".into()),
        }]]);
        let mut buf = Vec::new();
        write_gate(
            &mut buf,
            &sample_gate(false, None),
            None,
            None,
            Some(&only_msg_report),
            Some(ComparisonInForce::default()),
            0,
            None,
            None,
            Some(VerificationMode::Default),
            Some(DefaultsProvenance::default()),
            false,
        )
        .unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("mode: default"), "{text}");
        assert!(text.contains("comparison: default exact"), "{text}");
        assert!(text.contains("failing points: 1 message"), "{text}");
        assert!(text.contains("failed only on error messages"), "{text}");

        let mixed_report = report_with_diffs(vec![
            vec![
                Diff {
                    path: "after-call:$.result.error.kind".into(),
                    kind: DiffKind::ErrorKind,
                    expected: Some("\"value\"".into()),
                    actual: Some("\"type\"".into()),
                },
                Diff {
                    path: "after-call:$.result.error.native".into(),
                    kind: DiffKind::ErrorKind,
                    expected: Some("\"ValueError\"".into()),
                    actual: Some("\"TypeError\"".into()),
                },
            ],
            vec![Diff {
                path: "after-call:$.result.error.message".into(),
                kind: DiffKind::Message,
                expected: Some("\"a\"".into()),
                actual: Some("\"b\"".into()),
            }],
        ]);
        let digest = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut buf = Vec::new();
        write_gate(
            &mut buf,
            &sample_gate(false, Some(digest)),
            None,
            None,
            Some(&mixed_report),
            Some(ComparisonInForce {
                settings: CompareSettings {
                    key_order: true,
                    messages: false,
                    error_native: false,
                },
                source: ComparisonSource::Contract,
            }),
            2,
            None,
            None,
            Some(VerificationMode::Strict),
            None,
            true,
        )
        .unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("mode: strict"), "{text}");
        assert!(
            text.contains(&format!(
                "comparison: unit contract {digest}: key_order=true, messages=false, error_native=false, 2 errors checked by kind only"
            )),
            "{text}"
        );
        assert!(
            text.contains("failing points: 1 error-kind, 1 native, 1 message"),
            "{text}"
        );
        assert!(!text.contains("failed only on error messages"), "{text}");

        // When not-run > 0 (e.g. driver timeout or early invocation failure), not-run points
        // are separated from the denominator and labeled explicitly in both gate and confidence.
        let mut gate_buf = Vec::new();
        write_gate(
            &mut gate_buf,
            &sample_gate(false, None),
            None,
            None,
            None,
            Some(ComparisonInForce::default()),
            0,
            Some((0, 0, 1053)),
            None,
            None,
            None,
            false,
        )
        .unwrap();
        let gate_text = String::from_utf8(gate_buf).unwrap();
        assert!(
            gate_text.contains("outputs match: 0/0 (1053 not-run)"),
            "{gate_text}"
        );

        let mut conf_buf = Vec::new();
        let conf = ConfidenceResponse {
            units: vec![ata_types::confidence::ConfidenceSummary {
                version: ata_types::confidence::CONFIDENCE_VERSION.into(),
                unit: "u".into(),
                level: ata_types::confidence::ConfidenceLevel::None,
                gate_passed: Some(false),
                outputs_matched: 2,
                outputs_total: 3,
                outputs_not_run: 4,
                ran_independently: ata_types::confidence::IndependenceVerdict::Unknown,
                independence_evidence: Vec::new(),
                components: None,
            }],
        };
        write_confidence(&mut conf_buf, &conf).unwrap();
        let conf_text = String::from_utf8(conf_buf).unwrap();
        assert!(
            conf_text.contains("outputs match: 2/3 (4 not-run)"),
            "{conf_text}"
        );
    }

    #[test]
    fn compare_output_reports_tool_source_kind_only_and_error_tiers() {
        let report = report_with_diffs(vec![vec![Diff {
            path: "after-call:$.result.error.message".into(),
            kind: DiffKind::Message,
            expected: Some("\"old\"".into()),
            actual: Some("\"new\"".into()),
        }]]);
        let response = CompareResponse {
            target_revision: "t1".into(),
            baseline_digest: Some(
                "sha256:0000000000000000000000000000000000000000000000000000000000000002".into(),
            ),
            contract_digest: None,
            comparison: report,
            comparison_in_force: ComparisonInForce {
                settings: CompareSettings {
                    key_order: true,
                    messages: false,
                    error_native: false,
                },
                source: ComparisonSource::Tool,
            },
            errors_checked_by_kind_only: 1,
        };
        let mut buf = Vec::new();
        write_compare_header(&mut buf, &response).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(
            text.contains(
                "Comparison: tool combination: key_order=true, messages=false, error_native=false, 1 error checked by kind only"
            ),
            "{text}"
        );
        assert!(text.contains("failing points: 1 message"), "{text}");
        assert!(text.contains("failed only on error messages"), "{text}");
    }
}
