# ADR-007: Only the kernel writes state

- Status: Accepted
- Date: 2026-12-04

## Decision

Migration state is written exclusively by the kernel, through its API.

## Why

Two writers produce inconsistent state.

## Rejected alternative

Agents editing state files directly.
