//! Behavior contract of the shipped drivers over their JSON-RPC sessions.
//!
//! - `command`: the run directory of the `command` driver: `run_files`, `run_file`, `pass_env`, how
//!   its path is shown, and what `changed_files` reports.

mod command;
