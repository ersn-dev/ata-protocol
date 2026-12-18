//! ATA's shipped language-neutral drivers, run as host commands (tool protocol §2.4): a manifest
//! names them as `["ata", "driver", <name>]`. They speak the runner–driver JSON-RPC protocol on
//! stdin and stdout and need no project or session.
//!
//! - `builtin`: the shipped drivers, each exposing its `serve` loop.
//! - `rpc`: the JSON-RPC framing and request member checks the shipped drivers share.

pub mod builtin;
mod rpc;
