# Architecture decision records

One file per decision. A new decision gets the next number and starts as `Proposed`; it becomes
`Accepted` when its pull request is approved. A reversed decision is marked `Superseded by ADR-NNN`,
never deleted.

| No | Decision | Status |
| --- | --- | --- |
| [001](001-scope.md) | Scope: a protocol dedicated to language and framework migration | Accepted |
| [002](002-transport.md) | Transport: JSON-RPC, bridged to MCP | Accepted |
| [003](003-roles-not-packages.md) | Roles are separate; packaging is free | Superseded by ADR-025 |
| [004](004-canonical-value-model.md) | Eight core types plus tagged extensions | Accepted |
| [005](005-trace-what-idl-how.md) | The trace stores *what*, the IDL stores *how* | Accepted |
| [006](006-compare-in-kernel.md) | Comparison in the kernel, runner in the target | Accepted |
| [007](007-kernel-sole-writer.md) | Only the kernel writes state | Accepted |
| [008](008-verified-only-via-gate.md) | `verified` only through the gate | Accepted |
| [009](009-outer-orchestrator-inner-agent.md) | Outer loop: orchestrator; inner loop: agent; one API | Accepted |
| [010](010-orchestrator-is-client.md) | The orchestrator is a client outside the kernel | Accepted |
| [011](011-state-in-repo.md) | State lives as files in the repository | Accepted |
| [012](012-microkernel.md) | Microkernel; blocks behind interfaces, extracted when needed | Accepted |
| [013](013-rust-kernel-spec-first.md) | Kernel in Rust; spec first; hand-written JSON Schema | Accepted |
| [014](014-hint-packs.md) | Pair-specific knowledge lives in optional hint packs | Superseded by ADR-025 |
| [015](015-value-encoding.md) | Canonical value encoding in JSON | Accepted |
| [016](016-trace-format.md) | Trace format | Proposed; to be revised per ADR-026 |
| [017](017-interface-description.md) | Neutral interface description | Proposed; to be revised per ADR-026 |
| [018](018-plugin-protocol.md) | Local plugin protocol | Proposed; to be revised per ADR-025 |
| [019](019-state-and-trust.md) | Repository state and decision trust | Proposed |
| [020](020-comparison.md) | Compare baseline and replay observations | Proposed; to be revised per ADR-024 |
| [021](021-gate.md) | Verification gate | Proposed; to be revised per ADR-024 |
| [022](022-kernel-api.md) | One kernel API | Proposed; to be revised per ADR-024 |
| [023](023-product-scope.md) | Product scope: verification authority plus reusable migration infrastructure | Accepted |
| [024](024-responsibilities.md) | Kernel, Scenario Engine and Workflow | Accepted |
| [025](025-tool-protocol-and-composition.md) | Tool protocol, default composition and plugin scope | Accepted |
| [026](026-cooperative-scenarios.md) | Cooperative scenario management | Accepted |
| [027](027-migration-contract.md) | Migration contract | Accepted |
