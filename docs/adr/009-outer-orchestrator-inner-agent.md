# ADR-009: Outer loop: orchestrator; inner loop: agent; one API

- Status: Accepted
- Date: 2026-12-04

## Decision

An orchestrator drives the outer loop and invokes the agent only for the porting step. In interactive mode the agent calls the same steps as MCP tools. Both modes use the same kernel API.

## Why

Harness independence, token efficiency, reproducibility; no second system.

## Rejected alternative

The agent managing the whole flow.
