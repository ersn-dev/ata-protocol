//! Host commands (tool protocol §2.4): a command whose executable is exactly `ata` names the
//! ATA host itself. Its subcommands are the shipped language-neutral components and `default`
//! operations, so a tool binds no file for them; evidence binds the host identity instead.

use std::{
    env,
    fs::File,
    path::{Path, PathBuf},
};

use ata_types::json::{
    reader_digest,
    serde_json::{Value as Json, json},
};

/// The reserved executable name of a host command.
pub(crate) const NAME: &str = "ata";

/// The `ata` executable of the running host's installation: the one next to the running
/// executable (`ata` itself, or the `ata-mcp` installed beside it), never a `PATH` entry.
pub(crate) fn executable() -> Result<PathBuf, String> {
    let current = env::current_exe().map_err(|err| format!("host executable: {err}"))?;
    let directory = current
        .parent()
        .ok_or("host executable has no parent directory")?;
    Ok(directory.join(format!("{NAME}{}", env::consts::EXE_SUFFIX)))
}

/// `{version, digest}`: this host's version and the byte digest of the executable it launches
/// for host commands.
pub(crate) fn identity(executable: &Path) -> Result<Json, String> {
    let missing = |err: std::io::Error| format!("host executable {}: {err}", executable.display());
    let file = File::open(executable).map_err(missing)?;
    let digest = reader_digest(file).map_err(missing)?;
    Ok(json!({"version": env!("CARGO_PKG_VERSION"), "digest": digest}))
}

/// Whether a declared `command` argument vector names the host.
pub(crate) fn named_by(command: &Json) -> bool {
    command
        .get(0)
        .and_then(Json::as_str)
        .is_some_and(|executable| executable == NAME)
}
