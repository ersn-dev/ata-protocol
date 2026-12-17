//! Shipped language-neutral drivers, run as host commands (tool protocol §2.4): a manifest
//! names them as `["ata", "driver", <name>]`. They speak the runner–driver JSON-RPC protocol on
//! stdin and stdout and need no project or session.

mod command;
mod http_sequence;
mod rpc;

use std::io::{self, Write};

use clap::Subcommand;

/// A shipped driver.
#[derive(Subcommand)]
pub(crate) enum Name {
    /// Run a program per scenario step, directly and without a shell, and observe its stdout,
    /// stderr, exit code and declared output files (data-model §2.7).
    #[command(after_long_help = crate::args::DRIVER_COMMAND_HELP)]
    Command,
    /// Run an HTTP service per scenario, send sequential HTTP/1.1 requests with response
    /// bindings, and observe status, selected headers, and decoded bodies.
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
