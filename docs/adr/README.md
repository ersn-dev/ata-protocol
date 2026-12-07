# Architecture decision records

One file per decision. A new decision gets the next number and starts as `Proposed`; it becomes
`Accepted` when its pull request is approved. A reversed decision is marked `Superseded by ADR-NNN`,
never deleted. A revision marked `Accepted; revision proposed` does not take effect until
approved.

## Stability

Open does not mean stable. The standard is open: it does not depend on the reference runtime,
and anyone can implement it from the schemas, decisions and conformance fixtures. A part is
stable only once an ADR declares it so; until then, formats and protocols at version `0` or
`draft` may change incompatibly through an ADR. Parts can stabilize in any order, as their use
justifies. Public preview, a production-ready runtime and a stable standard are separate
milestones; reaching one does not imply another.

## Index

| No | Decision | Status |
| --- | --- | --- |
| [001](001-scope.md) | Scope: a standard for code migration | Accepted |
| [002](002-transport.md) | Transport: tool commands, driver JSON-RPC and MCP | Accepted |
| [003](003-roles-not-packages.md) | Roles are separate; packaging is free | Superseded by ADR-025 |
| [004](004-canonical-value-model.md) | Eight core types plus tagged extensions | Accepted |
| [005](005-trace-what-idl-how.md) | Observations store what happened, not native representation | Accepted |
| [006](006-compare-in-kernel.md) | Authoritative comparison in the kernel, execution outside it | Accepted |
| [007](007-kernel-sole-writer.md) | Only the kernel writes state | Accepted |
| [008](008-verified-only-via-gate.md) | `verified` only through the gate | Accepted |
| [009](009-outer-orchestrator-inner-agent.md) | Outer loop: orchestrator; inner loop: agent; one API | Accepted |
| [010](010-orchestrator-is-client.md) | The orchestrator is a client outside the kernel | Accepted |
| [011](011-state-in-repo.md) | State lives as files in the repository | Accepted |
| [012](012-microkernel.md) | Keep the kernel small and extract interfaces when needed | Accepted |
| [013](013-rust-kernel-spec-first.md) | Kernel in Rust; spec first; hand-written JSON Schema | Accepted |
| [014](014-hint-packs.md) | Pair-specific knowledge lives in optional hint packs | Superseded by ADR-025 |
| [015](015-value-encoding.md) | Canonical value encoding in JSON | Accepted |
| [016](016-trace-format.md) | Scenarios, observations and pool provenance | Accepted |
| [017](017-interface-description.md) | Optional neutral interface description | Accepted |
| [018](018-plugin-protocol.md) | Tool manifests, operations and driver protocol | Accepted |
| [019](019-state-and-trust.md) | Repository state and decision trust | Accepted |
| [020](020-comparison.md) | Compare observations under a migration contract | Accepted |
| [021](021-gate.md) | Verification gate over bound evidence | Accepted |
| [022](022-kernel-api.md) | One kernel API | Accepted |
| [023](023-product-scope.md) | Product scope: verification authority plus reusable migration infrastructure | Accepted |
| [024](024-responsibilities.md) | Common migration infrastructure and closed verification kernel | Accepted |
| [025](025-tool-protocol-and-composition.md) | Tool protocol, configuration and session scope | Accepted |
| [026](026-cooperative-scenarios.md) | Cooperative scenario management | Accepted |
| [027](027-migration-contract.md) | Migration contract | Accepted |
| [028](028-agent-context.md) | Agent context envelope | Proposed |
| [029](029-gate-policy-and-held-out.md) | Gate policy, evidence items and held-out partition | Proposed |
