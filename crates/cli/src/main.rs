//! Command-line front-end: wires the embedded blocks to the kernel.

use std::process::ExitCode;

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("--version") => {
            println!("ata {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: ata --version");
            ExitCode::from(2)
        }
    }
}
