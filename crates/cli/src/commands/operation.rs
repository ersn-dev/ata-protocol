//! `ata operation <name>`: the default tool operations (tool protocol §3.3), run by the host
//! as host commands with the manifest directory as working directory.

use std::io::{self, Read, Write};

use ata_types::api::ApiError;
use clap::Subcommand;

use crate::{invalid_request, io_failure, output::canonical};

#[derive(Subcommand)]
pub(crate) enum Operation {
    /// Reply with the units of the manifest's `scenario_pools`.
    #[command(after_long_help = crate::args::DISCOVER_HELP)]
    Discover,
    /// Run the optional `slots.build` step in the workspace and bind `slots.artifacts`.
    #[command(after_long_help = crate::args::PREPARE_HELP)]
    Prepare,
}

/// Answer the request on stdin with one reply on stdout; a refusal is an `error` reply.
pub(crate) fn run(operation: Operation) -> Result<bool, ApiError> {
    let mut request = Vec::new();
    io::stdin().read_to_end(&mut request).map_err(io_failure)?;
    let reply = match operation {
        Operation::Discover => {
            let directory = std::env::current_dir()
                .map_err(|err| invalid_request(&format!("working directory: {err}")))?;
            ata_host::default_operation::discover(&request, &directory)
        }
        Operation::Prepare => ata_host::default_operation::prepare(&request),
    };
    writeln!(io::stdout(), "{}", canonical(reply)).map_err(io_failure)?;
    Ok(true)
}
