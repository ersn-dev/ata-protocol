//! Parity across the entry points that drive the same verification.
//!
//! - `entry_point`: `ata`, `ata-mcp`, and `ata migrate` produce identical outcomes.
//! - `runtime`: `AgentRuntime` (MCP) and `GuardedKernel` (`ata migrate`) parity and human handoff.

mod entry_point;
mod runtime;
