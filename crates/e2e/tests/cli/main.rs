//! End-to-end tests of the real `ata` binary.
//!
//! - `cli_surface`: command grouping, auto-discover, multi-unit defaults, and `Next:` hints.
//! - `command_driver`: the shipped `command` driver.
//! - `concurrent_migrations`: two separate folders running `ata` concurrently under one authority dir.
//! - `diff`: `ata diff OLD NEW` without a session.
//! - `final_check`: `ata --final` reports, end states, cache/`--again`, PTY mode, and crash stderr.
//! - `default_operations`: default discover/prepare operations run by the binary itself.
//! - `http_sequence_driver`: the shipped `http-sequence` driver over NDJSON.
//! - `independence_and_confidence`: cheat checks, honest gate reports, and `Runtime::gate_summary`.
//! - `inputs`: adding and removing inputs, changed originals, and unstable results.
//! - `reproduce_and_env`: `ata reproduce`, environments, and the copy scan.
//! - `run_folder`: programs that run in copies of the project files a manifest names.
//! - `sealed`: sealed scenarios, confidentiality, and what `ata reproduce` stores.
//! - `session_diff`: `ata diff` alone and `ata add`, in a project set up with `ata start`.
//! - `sources_and_snapshot`: multi-source manifests and tool snapshots.
//! - `start`: `ata start` with two commands or a manifest, and starting again.
//! - `tool_defaults_and_modes`: manifest defaults and verification modes.
//! - `transcripts`: replay of the end-to-end conformance transcripts.

mod cli_surface;
mod command_driver;
mod concurrent_migrations;
mod default_operations;
mod diff;
mod final_check;
mod http_sequence_driver;
mod independence_and_confidence;
mod inputs;
mod reproduce_and_env;
#[cfg(unix)]
mod run_folder;
mod sealed;
mod session_diff;
mod sources_and_snapshot;
mod start;
mod tool_defaults_and_modes;
mod transcripts;
