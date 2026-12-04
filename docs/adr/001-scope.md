# ADR-001: Scope: a protocol dedicated to language and framework migration

- Status: Accepted
- Date: 2026-12-04

## Decision

The standard covers migrating code between languages or frameworks and proving behavioral equivalence. It is not a general tool protocol; MCP is used as transport.

## Why

A narrow scope gives rich, shared concepts (unit, recording, verification) that a general protocol cannot define.

## Rejected alternative

A general tool ↔ agent protocol, which would reinvent MCP.
