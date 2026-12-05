# ADR-023: Product scope: verification authority plus reusable migration infrastructure

- Status: Accepted; revision proposed
- Proposed revision: 2026-12-06 (vision alignment); awaiting approval
- Date: 2026-12-05

## Context

The founding draft framed ATA as a protocol between language plugins and agents. A protocol
alone is a thin layer over MCP: a tool author gains little by speaking it instead of exposing
their own MCP server. Two things a tool cannot credibly provide for itself are a verdict it does
not grade itself, and infrastructure it does not have to rewrite: recording, replay, scenario
management, comparison, state and the agent loop.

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

The standard (schemas, operation semantics, behavior guarantees and conformance fixtures)
is independent of the reference runtime's implementation choices. Another runtime that
passes the conformance fixtures is equally valid.

## Why

Verification without infrastructure leaves every tool author rebuilding the same machinery;
infrastructure without an independent verdict is a framework whose results nobody can trust.
Together they give a reason to use ATA rather than wiring a tool to agents directly.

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
- Whether ATA is needed is stated honestly: a single-pair tool that needs no independent verdict
  and no reusable recording can integrate with agents directly.
