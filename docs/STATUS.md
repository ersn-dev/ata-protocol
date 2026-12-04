# Status

What works, and how it was last checked. Updated 2026-12-04.

**Verified**: run end to end on code someone else wrote. **Tested**: covered by this repository's
tests on its own fixtures. Anything else is not claimed.

| Part | State | Evidence |
| --- | --- | --- |
| Workspace skeleton (8 crates, lints, layering) | Builds | `cargo fmt --check`, `cargo lint`, `cargo test` clean; no tests yet |
| `ata --version`, `ata-mcp --version` | Tested by hand | Prints the version, exit 0; any other input exits 2 |
| Schemas, kernel, comparator, plugins | Not started | — |
