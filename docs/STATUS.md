# Status

What works, and how it was last checked. Updated 2026-12-04.

**Verified**: run end to end on code someone else wrote. **Tested**: covered by this repository's
tests on its own fixtures. Anything else is not claimed.

| Part | State | Evidence |
| --- | --- | --- |
| Workspace skeleton (9 crates, lints, layering) | Builds | `cargo fmt --check`, `cargo lint`, `cargo test` clean |
| `ata --version`, `ata-mcp --version` | Tested by hand | Prints the version, exit 0; any other input exits 2 |
| Value encoding (ADR-015): `schemas/value.schema.json`, reader and canonical writer in `ata-types` | Tested | `conformance/value/cases.json` (88 cases) against reader, writer and schema; 1024-deep nesting on a default 2 MiB test thread |
| Trace and IDL formats (ADR-016, ADR-017, proposed) | Tested | `conformance/{trace,idl}` against readers, canonical writers and schemas |
| Comparison (ADR-020, proposed): `ata-compare` | Tested | `conformance/compare` fixtures and the `Comparator` contract test |
| Plugin protocol (ADR-018, proposed): `ata-plugin-host`, test plugin `ata-fake-plugin` | Tested | Manifest cases, a replayed full-session transcript, role contract tests against the real fake-plugin process; timeout, EOF, wrong reply id, duplicate members, stale revision |
| State, gate and kernel API (ADR-019, ADR-021, ADR-022, proposed): `ata-store-fs`, `ata-kernel` | Tested | `conformance/state` incl. HMAC vectors; kernel tests with in-memory roles: forged approval, unsigned or foreign gate, revision drift, edited baseline, interrupted record, lock contention |
| Orchestrator, CLI and MCP wiring; end-to-end loop | Not started | — |
