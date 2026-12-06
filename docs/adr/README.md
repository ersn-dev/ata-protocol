# Architecture decision records

One file per decision. A new decision gets the next number and starts as `Proposed`; it becomes
`Accepted` when its pull request is approved. A reversed decision is marked `Superseded by NNN`,
never deleted. A revision marked `Accepted; revision proposed` does not take effect until
approved. For revisions in the 2026-12-06 vision alignment, read the binding version with
`git show 1f8370dcac32:docs/adr/<file>`.

| No | Decision | Status |
| --- | --- | --- |
| [001](001-scope.md) | Scope: a standard for code migration | Accepted; revision proposed |
| [002](002-transport.md) | Transport: tool commands, driver JSON-RPC and MCP | Accepted; revision proposed |
| [003](003-roles-not-packages.md) | Roles are separate; packaging is free | Superseded by ADR-025 |
| [004](004-canonical-value-model.md) | Eight core types plus tagged extensions | Accepted |
| [005](005-trace-what-idl-how.md) | Observations store what happened, not native representation | Accepted; revision proposed |
| [006](006-compare-in-kernel.md) | Authoritative comparison in the kernel, execution outside it | Accepted; revision proposed |
| [007](007-kernel-sole-writer.md) | Only the kernel writes state | Accepted |
| [008](008-verified-only-via-gate.md) | `verified` only through the gate | Accepted |
| [009](009-outer-orchestrator-inner-agent.md) | Outer loop: orchestrator; inner loop: agent; one API | Accepted; revision proposed |
| [010](010-orchestrator-is-client.md) | The orchestrator is a client outside the kernel | Accepted |
| [011](011-state-in-repo.md) | State lives as files in the repository | Accepted |
| [012](012-microkernel.md) | Keep the kernel small and extract interfaces when needed | Accepted; revision proposed |
| [013](013-rust-kernel-spec-first.md) | Kernel in Rust; spec first; hand-written JSON Schema | Accepted |
| [014](014-hint-packs.md) | Pair-specific knowledge lives in optional hint packs | Superseded by ADR-025 |
| [015](015-value-encoding.md) | Canonical value encoding in JSON | Accepted; revision proposed |
| [016](016-trace-format.md) | Scenarios, observations and pool provenance | Proposed |
| [017](017-interface-description.md) | Optional neutral interface description | Proposed |
| [018](018-plugin-protocol.md) | Tool manifests, operations and driver protocol | Proposed |
| [019](019-state-and-trust.md) | Repository state and decision trust | Proposed |
| [020](020-comparison.md) | Compare observations under a migration contract | Proposed |
| [021](021-gate.md) | Verification gate over bound evidence | Proposed |
| [022](022-kernel-api.md) | One kernel API | Proposed |
| [023](023-product-scope.md) | Product scope: verification authority plus reusable migration infrastructure | Accepted; revision proposed |
| [024](024-responsibilities.md) | Common migration infrastructure and closed verification kernel | Accepted; revision proposed |
| [025](025-tool-protocol-and-composition.md) | Tool protocol, configuration and session scope | Accepted; revision proposed |
| [026](026-cooperative-scenarios.md) | Cooperative scenario management | Accepted |
| [027](027-migration-contract.md) | Migration contract | Accepted |
| [028](028-agent-context.md) | Agent context envelope | Proposed |
| [029](029-gate-policy-and-held-out.md) | Gate policy, evidence items and held-out partition | Proposed |
