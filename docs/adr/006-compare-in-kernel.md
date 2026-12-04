# ADR-006: Comparison in the kernel, runner in the target

- Status: Accepted
- Date: 2026-12-04

## Decision

Targets produce a runner that replays a trace and emits canonical results. Only the kernel compares and normalizes.

## Why

Normalization lives in one place and is consistent across every language pair.

## Rejected alternative

Each target doing its own comparison.
