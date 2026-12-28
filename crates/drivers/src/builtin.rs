//! The shipped drivers. Each `serve` handles one driver session on a line reader and writer.
//!
//! - `command`: runs a program per step and observes its stdout, stderr, exit code and declared
//!   files (data-model §2.7), over `ata-driver-batch/0` or `ata-driver-sequence/0`. Its slots are
//!   in `command_config`.
//! - `http_sequence`: runs an HTTP service per scenario, sends sequential HTTP/1.1 requests with
//!   response bindings and observes responses and files, over `ata-driver-sequence/0`.
//! - `bindings`: the bound files, and the slots about the run directory, of both drivers.
//! - `run_directory`: the directory with copies of `run_files` that a scenario runs in, and what
//!   the scenario leaves there.

mod bindings;
pub mod command;
mod command_config;
pub mod http_sequence;
mod run_directory;
