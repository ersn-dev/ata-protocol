//! The `ata` subcommands that run as host commands or standalone helpers rather than as kernel calls.
//!
//! - `driver`: `ata driver <name>`, serving a shipped driver from `ata_drivers` on stdin and stdout.
//! - `fuzzer`: `ata fuzzer default`, the built-in language-neutral fuzzer.
//! - `migrate`: `ata migrate`, driving an external coding agent through the migration loop.
//! - `operation`: `ata operation <name>`, the default tool operations.
//! - `scenarios`: `ata scenarios encode`, canonical scenario pools from scenario bodies.

pub(crate) mod driver;
pub(crate) mod fuzzer;
pub(crate) mod migrate;
pub(crate) mod operation;
pub(crate) mod scenarios;
