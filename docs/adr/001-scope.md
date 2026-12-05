# ADR-001: Scope: a standard for code migration

- Status: Accepted; revision proposed
- Proposed revision: 2026-12-06 (vision alignment); awaiting approval
- Date: 2026-12-04

## Decision

The standard covers code migration across languages, frameworks and other technologies,
including verification against a user-approved migration contract (ADR-027). It is not a
general tool protocol. See ADR-023 for the product scope and ADR-002 for transport.

## Why

A narrow scope gives rich, shared concepts (unit, recording, verification) that a general protocol cannot define.

## Rejected alternative

A general tool ↔ agent protocol, which would reinvent MCP.
