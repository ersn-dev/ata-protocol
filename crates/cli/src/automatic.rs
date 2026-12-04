use std::{
    ffi::OsString,
    path::{self, PathBuf},
    time::Duration,
};

use ata_orchestrator::{CommandAgent, Orchestrator, PortError, PortReport};
use ata_runtime::wire;
use ata_types::{
    api::ApiError,
    json::serde_json::{Value, json},
};

use super::{Output, canonical, io_failure, show_comparison, show_gate};

pub(super) fn run(
    repo: PathBuf,
    unit: Option<String>,
    attempts: usize,
    agent: Vec<OsString>,
    output: &Output,
) -> Result<bool, ApiError> {
    let root = path::absolute(&repo).map_err(io_failure)?;
    let runtime = ata_runtime::open(repo)?;
    let workspace = root.join(&runtime.session().out);
    let agent = CommandAgent::new(root, agent, Duration::from_secs(300));
    let mut orchestrator = Orchestrator::new(runtime.into_api(), Box::new(agent), workspace);
    let reports = match unit {
        Some(unit) => orchestrator
            .port_unit(unit, attempts)
            .map(|report| vec![report]),
        None => orchestrator.port_all(attempts),
    };
    let reports = match reports {
        Ok(reports) => reports,
        Err(PortError::Kernel(error)) => return Err(error),
        Err(PortError::Agent(error)) => {
            if output.json {
                eprintln!(
                    "{}",
                    canonical(json!({"code": "agent_failure", "message": error.to_string()}))
                );
            } else {
                eprintln!("agent_failure: {}", error.to_string().escape_debug());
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
                show_port(report);
            }
        },
    );
    Ok(reports.iter().all(|report| report.gate.passed))
}

fn port_json(report: &PortReport) -> Value {
    let attempts: Vec<_> = report
        .attempts
        .iter()
        .map(|attempt| {
            json!({
                "stdout": attempt.stdout,
                "stderr": attempt.stderr,
                "exit_code": attempt.exit_code,
                "timed_out": attempt.timed_out,
            })
        })
        .collect();
    json!({
        "unit": report.unit,
        "attempts": attempts,
        "comparison": wire::comparison(&report.comparison),
        "gate": report.gate,
    })
}

fn show_port(report: &PortReport) {
    println!(
        "{:?}: {} agent attempts",
        report.unit,
        report.attempts.len()
    );
    for (index, attempt) in report.attempts.iter().enumerate() {
        let number = index + 1;
        if attempt.timed_out {
            println!("  Attempt {number}: timed out");
        } else if let Some(code) = attempt.exit_code {
            println!("  Attempt {number}: exit {code}");
        } else {
            println!("  Attempt {number}: terminated");
        }
        for (stream, bytes) in [("stdout", &attempt.stdout), ("stderr", &attempt.stderr)] {
            if !bytes.is_empty() {
                println!(
                    "    {stream}: {}",
                    String::from_utf8_lossy(bytes).escape_debug()
                );
            }
        }
    }
    show_comparison(&report.comparison);
    show_gate(&report.gate);
}
