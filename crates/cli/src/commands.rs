//! The `ata` subcommands with their own module: interactive prompts, host commands and helpers.
//!
//! - `decide`: the prompts of `ata decide` without a proposal id.
//! - `diff`: `ata diff OLD NEW`, comparing two programs without a session.
//! - `driver`: `ata driver <name>`, serving a shipped driver from `ata_drivers` on stdin and stdout.
//! - `fuzzer`: `ata fuzzer default`, the built-in language-neutral fuzzer.
//! - `operation`: `ata operation <name>`, the default tool operations.
//! - `scenarios`: `ata scenarios encode`, canonical scenario pools from scenario bodies.

pub(crate) mod decide;
pub(crate) mod diff;
pub(crate) mod driver;
pub(crate) mod fuzzer;
pub(crate) mod operation;
pub(crate) mod scenarios;
