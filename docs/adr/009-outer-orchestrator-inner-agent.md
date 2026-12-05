# ADR-009: Outer loop: orchestrator; inner loop: agent; one API

- Status: Accepted; revision proposed
- Proposed revision: 2026-12-06 (vision alignment); awaiting approval
- Date: 2026-12-04

## Decision

In the shipped automatic workflow, the orchestrator drives the outer loop and invokes the
agent only for the porting step. In interactive mode the agent calls the same steps as MCP
tools. Users may run their own workflow (ADR-024); all callers use the same kernel API and
none can take over verification or user approval.

## Why

Harness independence, token efficiency, reproducibility; no second system.

## Rejected alternative

Making the agent manage the entire flow in the default automatic workflow.
