# ADR-002: Transport: tool commands, driver JSON-RPC and MCP

- Status: Accepted; revision proposed
- Proposed revision: 2026-12-06 (vision alignment); awaiting approval
- Date: 2026-12-04

## Decision

Tool operations exchange JSON over stdin/stdout; the engine uses JSON-RPC for its persistent
driver connections (ADR-025; wire details in proposed ADR-018). Neither is kernel-to-plugin
traffic. MCP is the agent-facing front-end; workflows can also use the public APIs (ADR-024).

## Why

Agent harnesses already speak MCP. A one-shot command needs no RPC server or SDK;
persistent driver sessions can reuse JSON-RPC.

## Rejected alternative

A new transport layer.
