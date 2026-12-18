//! End-to-end tests across the `ata` and `ata-mcp` binaries and the runtime entry points.
//!
//! The crate exports nothing; its test targets live in `tests/`:
//! - `cli`: the `ata` command line surface, drivers, gates, sealing, and transcripts.
//! - `mcp`: the `ata-mcp` server over stdio.
//! - `parity`: identical outcomes across the CLI, MCP, and orchestrator entry points.
//! - `migrate`: the migration loop through `ata migrate` and the fake launcher.
