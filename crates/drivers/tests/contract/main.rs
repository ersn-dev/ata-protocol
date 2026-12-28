//! Behavior contract of the shipped drivers over their JSON-RPC sessions.
//!
//! - `command`: the run directory of the `command` driver: `run_files`, `run_file`, `pass_env`, how
//!   its path is shown, and what `changed_files` reports.
//! - `http_sequence`: the run directory of the `http-sequence` driver: what `files` and
//!   `changed_files` hold after a request, JSON files, and what stays as it is without `run_files`.

mod command;
mod http_sequence;

use ata_types::json::serde_json::{Value as Json, json};

/// Requests as a driver reads them.
fn lines(requests: &[(&str, Json)]) -> String {
    let mut input = String::new();
    for (id, (method, params)) in requests.iter().enumerate() {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        input += &format!("{request}\n");
    }
    input
}
