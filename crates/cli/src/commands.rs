//! The `ata` subcommands with their own module: interactive prompts, host commands and helpers.
//!
//! - `add`: `ata add`, recording more inputs or saving a generator of inputs.
//! - `decide`: the prompts of `ata decide` without a proposal id.
//! - `diff`: `ata diff`, comparing two programs with or without a session.
//! - `driver`: `ata driver <name>`, serving a shipped driver from `ata_drivers` on stdin and stdout.
//! - `final_check`: rendering `ata --final` reports in plain words for people and agents.
//! - `fuzzer`: `ata fuzzer default`, the built-in language-neutral fuzzer.
//! - `operation`: `ata operation <name>`, the default tool operations.
//! - `scenarios`: `ata scenarios encode`, canonical scenario pools from scenario bodies.
//! - `start`: `ata start`, connecting two programs and recording the old one.

pub(crate) mod add;
pub(crate) mod decide;
pub(crate) mod diff;
pub(crate) mod driver;
pub(crate) mod final_check;
pub(crate) mod fuzzer;
pub(crate) mod operation;
pub(crate) mod scenarios;
pub(crate) mod start;
