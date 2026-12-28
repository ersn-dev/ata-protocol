//! The `ata driver <name>` subcommand: names the shipped drivers and runs one on stdin and
//! stdout. The drivers themselves live in `ata_drivers::builtin`.

use std::io::{self, Write};

use ata_drivers::builtin::{command, http_sequence};
use clap::Subcommand;

/// A shipped driver.
#[derive(Subcommand)]
pub(crate) enum Name {
    /// Run a program per scenario step, directly and without a shell, and observe its stdout,
    /// stderr, exit code and declared output files (data-model §2.7).
    #[command(after_long_help = crate::args::DRIVER_COMMAND_HELP)]
    Command,
    /// Run an HTTP service per scenario, send sequential HTTP/1.1 requests with response
    /// bindings, and observe status, selected headers, decoded bodies and, with `run_files`,
    /// the files of the service.
    #[command(after_long_help = crate::args::DRIVER_HTTP_SEQUENCE_HELP)]
    HttpSequence,
}

/// Serve the driver protocol on stdin and stdout until `shutdown` or end of input. Returns
/// whether the session ended with `shutdown`.
pub(crate) fn run(name: Name) -> bool {
    let served = match name {
        Name::Command => command::serve(io::stdin().lock(), io::stdout().lock()),
        Name::HttpSequence => http_sequence::serve(io::stdin().lock(), io::stdout().lock()),
    };
    served.unwrap_or_else(|err| {
        let _ = writeln!(io::stderr(), "driver I/O: {err}");
        false
    })
}
