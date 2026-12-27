//! The `ata` subcommands with their own module: interactive prompts, host commands and helpers.
//!
//! - `add`: `ata add`, recording more inputs or saving a generator of inputs.
//! - `decide`: the prompts of `ata decide` without a proposal id.
//! - `diff`: `ata diff`, comparing two programs with or without a session.
//! - `driver`: `ata driver <name>`, serving a shipped driver from `ata_drivers` on stdin and stdout.
//! - `final_check`: rendering `ata --final` reports in plain words for people and agents.
//! - `hidden`: `ata --show-hidden`, the hidden results of the last final check for a person.
//! - `inputs`: `ata inputs`, the recorded inputs that may be shown.
//! - `fuzzer`: `ata fuzzer default`, the built-in language-neutral fuzzer.
//! - `operation`: `ata operation <name>`, the default tool operations.
//! - `scenarios`: `ata scenarios encode`, canonical scenario pools from scenario bodies.
//! - `start`: `ata start`, connecting two programs and recording the old one.
//! - `status`: `ata` alone, how the migration stands.
//! - `tool_use`: logging the daily commands, and their section in the final report.

pub(crate) mod add;
pub(crate) mod decide;
pub(crate) mod diff;
pub(crate) mod driver;
pub(crate) mod final_check;
pub(crate) mod fuzzer;
pub(crate) mod hidden;
pub(crate) mod inputs;
pub(crate) mod operation;
pub(crate) mod scenarios;
pub(crate) mod start;
pub(crate) mod status;
pub(crate) mod tool_use;
