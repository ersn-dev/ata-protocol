# Status

What works, and how it was last checked. Updated 2026-12-06.

**Verified**: run end to end on code someone else wrote. **Tested**: covered by this repository's
tests on its own fixtures. Anything else is not claimed.

| Part | State | Evidence |
| --- | --- | --- |
| Workspace skeleton (9 crates, lints, layering) | Builds | `cargo fmt --check`, `cargo lint`, `cargo test` clean |
| `ata` CLI, `ata-mcp` | Tested | End-to-end tests drive the real binaries with the fake plugin: manual loop, evidence invalidation after a port or baseline edit, `decide` refused without a terminal, automatic `ata run` with retry; MCP negotiation, tool list without any decide tool, unapproved mismatch fails the gate |
| Value encoding (ADR-015): `schemas/value.schema.json`, reader and canonical writer in `ata-types` | Tested | `conformance/value/cases.json` (88 cases) against reader, writer and schema; 1024-deep nesting on a default 2 MiB test thread |
| Trace and IDL formats (Stage-1; trace follows the draft that ADR-016 replaced, IDL is optional under ADR-017) | Tested | `conformance/{trace,idl}` against readers, canonical writers and schemas |
| Comparison (Stage-1, draft before the accepted ADR-020): `ata-compare` | Tested | `conformance/compare` fixtures and the `Comparator` contract test |
| Plugin protocol (Stage-1, draft before the accepted ADR-018): `ata-plugin-host`, test plugin `ata-fake-plugin` | Tested | Manifest cases, a replayed full-session transcript, role contract tests against the real fake-plugin process; timeout, EOF, wrong reply id, duplicate members, stale revision |
| State, gate and kernel API (Stage-1, drafts before the accepted ADR-019, ADR-021, ADR-022): `ata-store-fs`, `ata-kernel` | Tested | `conformance/state` incl. HMAC vectors; kernel tests with in-memory roles: forged approval, unsigned or foreign gate, revision drift, edited baseline, interrupted record, lock contention |
| Orchestrator (`ata-orchestrator`), agent invocation, fake agent | Tested | In-memory kernel tests (retry, attempts exhausted, never decides) and an end-to-end port with `ata-fake-agent` reaching `verified` |
| Real source or target plugins | Not started | Stage 2 integrates rust-anything |
| [Product architecture](adr/023-product-scope.md) and [verification boundary](adr/024-responsibilities.md) | Accepted (revised 2026-12-06), not implemented on this branch | The Stage-1 code above still uses source/target roles, function-only cases chosen by the source, and a comparison report as gate input. ADR-016 to ADR-022 are accepted; ADR-028 and ADR-029 are proposed. This page does not claim prototype results |
| Python function driver (prototype P0, `drivers/python-function/`): engine–driver JSON-RPC, batch `execute`, codec slot (default and rust-anything import profile) | Tested | Unit tests over the real driver process; equivalence with rust-anything 47d5302 recordings: 1053 textkit rows and 1286 rows of an effects module (`args_after`, keyword-argument changes, `stdout`, errors after effects), every row equal, one `execute` call per corpus |
