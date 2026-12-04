//! MCP front-end: exposes the kernel API to agent harnesses.

use std::process::ExitCode;

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("--version") => {
            println!("ata-mcp {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: ata-mcp --version");
            ExitCode::from(2)
        }
    }
}
