//! Shipped language-neutral drivers, run as host commands (tool protocol §2.4): a manifest
//! names them as `["ata", "driver", <name>]`. They speak the runner–driver JSON-RPC protocol on
//! stdin and stdout and need no project or session.

mod command;

use std::io::{self, Write};

use clap::Subcommand;

/// A shipped driver.
#[derive(Subcommand)]
pub(crate) enum Name {
    /// Run a program per scenario step, directly and without a shell, and observe its stdout,
    /// stderr, exit code and declared output files (data-model §2.7).
    #[command(after_long_help = crate::args::DRIVER_COMMAND_HELP)]
    Command,
}

/// Serve the driver protocol on stdin and stdout until `shutdown` or end of input. Returns
/// whether the session ended with `shutdown`.
pub(crate) fn run(name: Name) -> bool {
    let served = match name {
        Name::Command => command::serve(io::stdin().lock(), io::stdout().lock()),
    };
    served.unwrap_or_else(|err| {
        let _ = writeln!(io::stderr(), "driver I/O: {err}");
        false
    })
}
