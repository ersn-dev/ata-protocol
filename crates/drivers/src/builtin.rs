//! The shipped drivers. Each `serve` handles one driver session on a line reader and writer.
//!
//! - `command`: runs a program per step and observes its stdout, stderr, exit code and declared
//!   files (data-model §2.7), over `ata-driver-batch/0` or `ata-driver-sequence/0`. Its parts are
//!   `command_config` (bindings and slots) and `command_folder` (the run directory).
//! - `http_sequence`: runs an HTTP service per scenario and sends sequential HTTP/1.1 requests
//!   with response bindings, over `ata-driver-sequence/0`.

pub mod command;
mod command_config;
mod command_folder;
pub mod http_sequence;
