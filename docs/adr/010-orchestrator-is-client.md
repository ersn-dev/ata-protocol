# ADR-010: The orchestrator is a client outside the kernel

- Status: Accepted
- Date: 2026-12-04

## Decision

The orchestrator accesses the kernel only through its public API. This applies equally to
the shipped workflow and its replacements (ADR-024).

## Why

Proves the rules are enforced at the API level, not by a privileged caller.

## Rejected alternative

Embedding the orchestrator in the kernel.
