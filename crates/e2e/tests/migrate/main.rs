//! End-to-end migration loops against an installed draft tool and the fake launcher.
//!
//! - `cli`: the CLI and embedded runtime, including interactive decisions.
//! - `fake_migrate`: the orchestrator with a fake launcher subprocess.

mod cli;
mod fake_migrate;
