# ADR-010: The orchestrator is a client outside the kernel

- Status: Accepted
- Date: 2026-12-04

## Decision

The orchestrator uses only the public kernel API.

## Why

Proves the rules are enforced at the API level, not by a privileged caller.

## Rejected alternative

Embedding the orchestrator in the kernel.
