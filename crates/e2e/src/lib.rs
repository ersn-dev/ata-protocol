//! End-to-end tests across the `ata` and `ata-mcp` binaries and the runtime entry points.
//!
//! The crate exports nothing; its test targets live in `tests/`:
//! - `cli`: the `ata` command line surface, drivers, gates, sealing, and transcripts.
//! - `mcp`: the `ata-mcp` server over stdio.
//! - `parity`: identical outcomes across the CLI and MCP entry points, and human handoffs.
//! - `manual_loop`: the migration loop run by hand through `ata`, from `init` to `verified`.
