//! End-to-end tests of the real `ata` binary.
//!
//! - `cli_surface`: command grouping, auto-discover, multi-unit defaults, and `Next:` hints.
//! - `command_driver`: the shipped `command` driver.
//! - `concurrent_migrations`: two separate folders running `ata` concurrently under one authority dir.
//! - `custom_generator`: custom generators in `ata --final` (CLI and HTTP manifests) with digest binding.
//! - `decide_card`: what `ata decide` shows of the differences that a proposal covers.
//! - `diff`: `ata diff OLD NEW` without a session.
//! - `final_check`: `ata --final` reports, end states, cache/`--again`, PTY mode, and crash stderr.
//! - `default_operations`: default discover/prepare operations run by the binary itself.
//! - `http_files`: an HTTP service with a JSON state file and random ids, over `http-sequence`.
//! - `http_sequence_driver`: the shipped `http-sequence` driver over NDJSON.
//! - `independence`: cheat checks, honest final reports, and hidden arm secrecy.
//! - `inputs`: adding and removing inputs, changed originals, and unstable results.
//! - `killed_driver`: the programs of a driver that is killed.
//! - `list_inputs`: `ata inputs`, removing a generator, and what daily commands hide.
//! - `record_capture`: `ata add --record` HTTP reverse proxy and CLI shim input capture.
//! - `recovery`: `ata start` after `ata recover`.
//! - `reproduce_and_env`: `ata reproduce`, environments, and the copy scan.
//! - `run_folder`: programs that run in copies of the project files a manifest names.
//! - `sealed`: sealed scenarios, confidentiality, and what `ata reproduce` stores.
//! - `session_diff`: `ata diff` alone and `ata add`, in a project set up with `ata start`.
//! - `sources_and_snapshot`: multi-source manifests and tool snapshots.
//! - `start`: `ata start` with two commands or a manifest, and starting again.
//! - `status`: `ata` alone, and the note of the manifest.
//! - `terminal`: commands that only a person in a terminal may run.
//! - `tool_defaults_and_modes`: manifest defaults and verification modes.
//! - `tool_log`: the tool-use log and its section in the final report.
//! - `transcripts`: replay of the end-to-end conformance transcripts.

mod cli_surface;
mod command_driver;
mod concurrent_migrations;
mod custom_generator;
mod decide_card;
mod default_operations;
mod diff;
mod final_check;
mod http_files;
mod http_sequence_driver;
mod independence;
mod inputs;
mod killed_driver;
mod list_inputs;
mod record_capture;
mod recovery;
mod reproduce_and_env;
#[cfg(unix)]
mod run_folder;
mod sealed;
mod session_diff;
mod sources_and_snapshot;
mod start;
mod status;
mod terminal;
mod tool_defaults_and_modes;
mod tool_log;
mod transcripts;
