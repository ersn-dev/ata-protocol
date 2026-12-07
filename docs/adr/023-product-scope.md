# ADR-023: Product scope: verification authority plus reusable migration infrastructure

- Status: Accepted
- Revised: 2026-12-06 (vision alignment)
- Revised: 2026-12-07 (value of shared infrastructure)
- Date: 2026-12-05

## Context

The founding draft framed ATA as a protocol between language plugins and agents. A protocol
alone is a thin layer over MCP: a tool author gains little by speaking it instead of exposing
their own MCP server. Two things a tool cannot credibly provide for itself are a verdict it does
not grade itself, and infrastructure it does not have to rebuild and re-validate: recording,
replay, scenario management, comparison, state and the agent loop.

## Decision

ATA is a comprehensive, ready-to-use migration product, not just a standard or a kernel
around which users assemble extensions. Its common infrastructure and verification
boundary are defined in ADR-024.

```text
Independent migration tools ↔ Open standard ↔ ATA ↔ Open standard ↔ Independent agents/harnesses
```

ATA ships reusable capabilities and an integrated workflow. For most common needs, tools
and users should be able to configure what ships rather than write extensions. Tool
authors own language-, technology- and migration-specific logic; the runtime solves common
migration problems as fully as it can. Developers can reuse individual capabilities or
the workflow without adopting an SDK or binding their code to one implementation language.

This product goal also applies to an unfamiliar migration with no ready-made tool:
ATA should carry as much of the common work as possible. Custom work for one project
can become a ready-to-use capability for the next without joining the ATA repository.
This is a direction for product design, not a numerical coverage guarantee.

Record/replay, differential testing and the Scenario Engine are useful defaults, not
limits on the migration, execution or verification methods ATA should support.
Replacing or omitting a method should preserve unrelated capabilities where applicable,
without requiring a public extension point for each. Using those capabilities in a
custom workflow does not confer gate authority. What evidence from a different method
could suffice for an approved requirement remains open; the current gate rules stand.

The standard (schemas, operation semantics, behavior guarantees and conformance fixtures)
is independent of the reference runtime's implementation choices. Another runtime that
passes the conformance fixtures is equally valid.

## Why

Verification without infrastructure leaves every tool author rebuilding the same machinery;
infrastructure without an independent verdict is a framework whose results nobody can trust.
Together they give a reason to use ATA rather than wiring a tool to agents directly.

Coding agents make infrastructure code cheap to write. What stays expensive is getting its
semantics right and finding the ways it lets a wrong port pass; those failures surface only in
use. Shared infrastructure pools that knowledge: a false pass found through one tool is fixed
for every tool, which a tool writing its own machinery does not get.

## Rejected alternatives

- Protocol only: little gain over direct MCP integration.
- Verification and evidence only: correct but too narrow; tool authors still write all
  recording and replay infrastructure.
- A hook-driven framework: makes extensibility the normal path and ties tools to one
  implementation. This is distinct from shipping a complete, optional-to-adopt workflow.

## Consequences

- Measure the ordinary work ATA handles out of the box, the code and configuration users
  need to supply, and the concepts they have to learn—not how many pieces can be replaced.
- When existing capabilities do not fit, developers can extend them, reuse independent
  implementations, contribute improvements upstream or fork. New domains do not require
  kernel changes.
- Turn each generic false-pass class found in ATA or in comparable tools into a negative
  control or conformance fixture.
- Whether ATA is needed is stated honestly: a single-pair tool that needs no independent verdict
  and no reusable recording can integrate with agents directly.
