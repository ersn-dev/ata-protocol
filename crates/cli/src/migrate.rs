use std::{collections::BTreeMap, env, ffi::OsString, num::NonZeroU32, path::PathBuf};

use ata_orchestrator::{
    InvocationResult, McpLaunch, MigrationError, MigrationReport, Orchestrator,
};
use ata_runtime::{CommandAgent, response};
use ata_types::{
    api::{ApiError, ErrorCode},
    compare::{ComparisonInForce, ComparisonSource},
    contract::CompareSettings,
    json::serde_json::{Value, json},
};

use super::{Output, canonical, show_comparison, show_gate};

pub(super) fn run(
    project: PathBuf,
    unit: Option<String>,
    attempts: usize,
    deadline_seconds: NonZeroU32,
    agent: Vec<OsString>,
    output: &Output,
) -> Result<bool, ApiError> {
    let runtime = ata_runtime::open(project)?;
    let workspace = runtime.session().workspace.clone();
    let tool_compare = runtime.tool_compare();
    let agent = CommandAgent::new(
        runtime.root().to_owned(),
        agent,
        deadline_seconds,
        mcp_launch()?,
    );
    let mut orchestrator = Orchestrator::new(runtime.into_api(), Box::new(agent), workspace);
    let reports = match unit {
        Some(unit) => orchestrator
            .migrate_unit(unit, attempts)
            .map(|report| vec![report]),
        None => orchestrator.migrate_all(attempts),
    };
    let reports = match reports {
        Ok(reports) => reports,
        Err(MigrationError::Kernel(error)) => return Err(error),
        Err(MigrationError::Agent(error)) => {
            if output.json {
                eprintln!(
                    "{}",
                    canonical(
                        json!({"code": ErrorCode::AgentFailure.as_str(), "message": error.to_string()})
                    )
                );
            } else {
                eprintln!(
                    "{}: {}",
                    ErrorCode::AgentFailure.as_str(),
                    error.to_string().escape_debug()
                );
            }
            return Ok(false);
        }
    };
    output.emit(
        || json!({ "units": reports.iter().map(port_json).collect::<Vec<_>>() }),
        || {
            if reports.is_empty() {
                println!("No discovered units");
            }
            for report in &reports {
                show_port(report, tool_compare);
            }
        },
    );
    Ok(reports.iter().all(|report| report.gate.passed))
}

fn mcp_launch() -> Result<McpLaunch, ApiError> {
    let mcp = match absolute_env("ATA_MCP")? {
        Some(path) => path,
        None => env::current_exe()
            .map_err(|error| invalid_request(format!("cannot locate ata-mcp beside ata: {error}")))?
            .with_file_name(format!("ata-mcp{}", env::consts::EXE_SUFFIX)),
    };
    let mut env = BTreeMap::new();
    if let Some(path) = absolute_env("ATA_CONTEXT_DELIVERY_LOG")? {
        env.insert("ATA_CONTEXT_DELIVERY_LOG".into(), wire_path(path)?);
    }
    Ok(McpLaunch {
        command: vec![wire_path(mcp)?],
        env,
    })
}

fn absolute_env(name: &str) -> Result<Option<PathBuf>, ApiError> {
    let Some(value) = env::var_os(name) else {
        return Ok(None);
    };
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(invalid_request(format!("{name} must be an absolute path")));
    }
    Ok(Some(path))
}

fn wire_path(path: PathBuf) -> Result<String, ApiError> {
    path.into_os_string()
        .into_string()
        .map_err(|_| invalid_request("MCP paths must be valid UTF-8"))
}

fn invalid_request(message: impl Into<String>) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidRequest,
        message: message.into(),
    }
}

fn port_json(report: &MigrationReport) -> Value {
    let attempts: Vec<_> = report
        .attempts
        .iter()
        .map(|attempt| {
            let (provenance, exit_code) = match &attempt.result {
                InvocationResult::Finished(p) | InvocationResult::Failed(p) => (Some(p), None),
                InvocationResult::Exit(code) => (None, *code),
                _ => (None, None),
            };
            let mut record = json!({
                "outcome": attempt.result.label(),
                "exit_code": exit_code,
                "instruction_digest": attempt.instruction_digest,
                "stderr": attempt.stderr,
                "stderr_truncated": attempt.stderr_truncated,
                "stderr_dropped_bytes": attempt.stderr_dropped_bytes,
            });
            if let Some(p) = provenance {
                record["agent"] = json!({
                    "cli": p.agent.cli,
                    "cli_version": p.agent.cli_version,
                    "model": p.agent.model,
                });
                record["transcript"] = json!(p.transcript);
            }
            record
        })
        .collect();
    json!({
        "unit": report.unit,
        "attempts": attempts,
        "comparison": response::comparison(&report.comparison),
        "gate": report.gate,
    })
}

fn show_port(report: &MigrationReport, tool_compare: Option<CompareSettings>) {
    println!(
        "{:?}: {} agent attempts",
        report.unit,
        report.attempts.len()
    );
    for (index, attempt) in report.attempts.iter().enumerate() {
        let number = index + 1;
        match &attempt.result {
            InvocationResult::Exit(Some(code)) => println!("  Attempt {number}: exit {code}"),
            result => println!("  Attempt {number}: {}", result.label()),
        }
        if let InvocationResult::Finished(p) | InvocationResult::Failed(p) = &attempt.result {
            println!(
                "    {} {} ({}) transcript: {}",
                p.agent.cli.escape_debug(),
                p.agent.cli_version.escape_debug(),
                p.agent.model.escape_debug(),
                p.transcript.escape_debug(),
            );
        }
        if !attempt.stderr.is_empty() {
            println!(
                "    stderr: {}",
                String::from_utf8_lossy(&attempt.stderr).escape_debug()
            );
            if attempt.stderr_truncated {
                println!(
                    "    stderr truncated: {} earlier bytes dropped",
                    attempt.stderr_dropped_bytes
                );
            }
        }
    }
    let comparison_in_force = if report.gate.contract_digest.is_some() {
        None
    } else {
        Some(match tool_compare {
            Some(settings) => ComparisonInForce {
                settings,
                source: ComparisonSource::Tool,
            },
            None => ComparisonInForce::default(),
        })
    };
    let errors_checked_by_kind_only = comparison_in_force.map_or(0, |c| {
        report.comparison.errors_checked_by_kind_only(c.settings)
    });
    show_comparison(&report.comparison);
    show_gate(
        &report.gate,
        Some(&report.comparison),
        comparison_in_force,
        errors_checked_by_kind_only,
    );
}
