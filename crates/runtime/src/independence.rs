//! What a final check found out about the independence of the new program, as JSON and as one line.

use ata_types::{
    api::GateResponse,
    json::serde_json::{Value as Json, json},
};

/// The member `independence` of a final report.
pub(crate) fn to_json(gate: &GateResponse) -> Json {
    json!({
        "checks": gate.independence.checks,
        "not_checked": gate.independence.not_checked,
        "sealed": gate.sealed,
        "execution_isolation": gate.execution_isolation,
        "copy_scan": gate.copy_scan,
        "checkers": gate.checkers,
        "arms": gate.arms,
    })
}

/// The status of every check in one line, and what no check covers, for `ata` alone. `gate` may
/// hold hidden details; the line never does, because it takes no reason and no evidence.
pub fn one_line(gate: &GateResponse) -> String {
    let checks: Vec<String> = gate
        .independence
        .checks
        .iter()
        .map(|c| {
            let name = c.check.as_str().replace('-', " ");
            format!("{name}: {}", c.status.as_str())
        })
        .collect();
    format!("{}. {}", checks.join("; "), gate.independence.not_checked)
}
