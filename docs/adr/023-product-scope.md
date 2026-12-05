# ADR-023: Product scope: verification authority plus reusable migration infrastructure

- Status: Accepted
- Date: 2026-12-05

## Context

The founding draft framed ATA as a protocol between language plugins and agents. A protocol
alone is a thin layer over MCP: a tool author gains little by speaking it instead of exposing
their own MCP server. Two things a tool cannot credibly provide for itself are a verdict it does
not grade itself, and infrastructure it does not have to rewrite: recording, replay, scenario
management, comparison, state and the agent loop.

## Decision

ATA is two things at once:

1. **An open standard** (schemas, operation semantics, behavior guarantees, conformance kits)
   that independent migration tools and independent agents or harnesses implement.
2. **A reference runtime** of that standard that carries a fixed verification authority, ready
   and replaceable migration engines, and a default composition so that a tool author writes
   mainly the code specific to their migration.

The shape stays two-sided: independent migration tools, the standard, the ATA infrastructure,
the standard, independent agents and harnesses. Neither end depends on the other.

The standard never depends on conveniences of the reference runtime: another runtime that
passes the conformance kits is equally valid.

## Why

Verification without infrastructure leaves every tool author rebuilding the same machinery;
infrastructure without an independent verdict is a framework whose results nobody can trust.
Together they give a reason to use ATA rather than wiring a tool to agents directly.

## Rejected alternatives

- Protocol only: little gain over direct MCP integration.
- Verification and evidence only: correct but too narrow; tool authors still write all
  recording and replay infrastructure.
- An integrated, hook-driven migration framework: every new domain would need kernel or
  framework changes, it couples tools to one implementation, and one developer cannot sustain
  it.

## Consequences

- Success is measured by the code a tool author does *not* have to write, not by flexibility.
- Whether ATA is needed is stated honestly: a single-pair tool that needs no independent verdict
  and no reusable recording can integrate with agents directly.
