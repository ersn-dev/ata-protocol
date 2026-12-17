//! Tool composition: the runner part of the original and target sides.
//!
//! The runner reads a unit's scenario pool (ADR-016 records, `scenario_id` checked against
//! the body), launches the manifest's driver for the side and executes the selection with the
//! driver's declared shape: `batch` (one `execute`) or `sequence` (`begin` and one `step` per
//! step, ADR-018). Either way the host receives point-keyed observations and scenario
//! failures; the kernel never sees steps or the execution shape. No IDL is synthesized:
//! discovery returns the tool's opaque unit ids.
//!
//! A manifest declares one source and named targets; a tool binds to one target at load,
//! whose section (`prepare`, `driver`, `checkers`, own `files` and `lock_files`) joins the
//! top level. ATA only checks that the names are declared, never interprets them. Target
//! evidence binds the manifest view (the manifest with `targets` reduced to the session
//! target) and its visible files, so editing another target leaves it valid.
//!
//! Tool manifests use `scenario_pools` (unit to input JSONL file binding),
//! `original_files` (file bindings relative to the session root) and `x-env`
//! (driver environment additions). The host checks the common `observations`
//! slot and that `value_codec` names one of the driver's file bindings, then
//! passes the slots unchanged. Driver `initialize` carries `bindings`: the
//! driver's `files` and declared `inputs` resolved to absolute paths; input `artifacts`
//! (target driver only) are resolved in the workspace after `prepare`. Before launch the runner refuses a
//! scenario that declares a component the driver does not declare.
//! The original driver resolves its paths against the project root; the
//! target driver resolves them against the workspace. `prepare` builds or locates the
//! target; the host binds the bytes of the artefacts it names in the target revision. A
//! prepared path may refer to a symlink in the workspace; these processes are not a sandbox.
//!
//! The runner is this built-in loop; a tool cannot replace it. Operations run in `default`,
//! `own` or `refine` mode; [`default_operation`] implements the shipped defaults.

mod command;
mod contribution;
pub mod copy_scan;
pub mod default_operation;
mod driver;
pub mod fuzzer;
mod host_command;
mod json;
mod manifest;
mod operation;
mod original;
mod process;
mod target;
mod tool;

pub use original::ToolOriginal;
pub use process::ProcessTree;
pub use target::ToolTarget;
pub use tool::{Tool, ToolSession};

use std::path::{Path, PathBuf};

use ata_types::{
    json::serde_json::Value as Json,
    scenario::{ExecutionReply, Scenario},
    sides::{SideError, SideIdentity},
};

use crate::{
    driver::Client,
    manifest::{Driver, Manifest},
};

/// Filename of an installed tool manifest.
pub const MANIFEST_FILE: &str = "ata-tool.json";

/// Resolve a bare executable name on `search` the way the host resolves a command's executable
/// (tool protocol §2.4): only absolute entries, only directly executable files.
pub fn search_path(name: &str, search: &std::ffi::OsStr) -> Result<PathBuf, String> {
    command::search_path(name, search)
}

/// Check a portable relative path without `..` segments (tool protocol §2.4), as slot and reply
/// paths must be, and return it as a relative native path.
pub fn portable_path(path: &str) -> Result<PathBuf, String> {
    json::reply_path(path)
}

/// Content digest (`sha256:`) of the running ATA host executable, used to stamp built-in
/// fuzzer provenance.
pub fn host_identity_digest() -> Result<String, String> {
    let exe = host_command::executable()?;
    let identity = host_command::identity(&exe)?;
    identity["digest"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "host identity missing digest".to_owned())
}

/// Launch the side's driver with its resolved `bindings` and execute the selection with its
/// declared shape.
pub(crate) fn execute(
    manifest: &Manifest,
    driver: &Driver,
    bindings: Json,
    side: &str,
    root: &Path,
    scenarios: &[Scenario],
) -> Result<ExecutionReply, String> {
    for scenario in scenarios {
        for point in scenario.points() {
            if let Some(missing) = point
                .components
                .iter()
                .find(|c| !driver.observations.contains(c))
            {
                return Err(format!(
                    "{side} driver does not declare observation {missing:?} required by {}:{}",
                    scenario.scenario_id, point.name
                ));
            }
        }
    }
    let start_client = || -> Result<Client, String> {
        let mut client = Client::start(&mut manifest.command(driver, &bindings)?)?;
        client.initialize(
            side,
            root,
            driver.slots.clone(),
            bindings.clone(),
            &driver.name,
            &driver.version,
            &driver.execution,
            &driver.observations,
        )?;
        Ok(client)
    };
    let mut client = Some(start_client()?);
    let reply = match driver.execution.as_str() {
        "batch" => driver::batch::run(&mut client, scenarios, start_client)?,
        _ => driver::sequence::run(&mut client, scenarios, start_client)?,
    };
    if let Some(client) = client {
        client.finish()?;
    }
    Ok(reply)
}

pub(crate) fn failure(message: impl Into<String>) -> SideError {
    SideError {
        message: message.into(),
    }
}

pub(crate) fn identity(manifest: &Manifest, name: &str, observations: Vec<String>) -> SideIdentity {
    SideIdentity {
        tool: manifest.name.clone(),
        version: manifest.version.clone(),
        name: name.to_owned(),
        observations,
    }
}
