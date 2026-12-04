# ADR-012: Microkernel; blocks behind interfaces, extracted when needed

- Status: Accepted
- Date: 2026-12-04

## Decision

The kernel stays small. Every other block sits behind an interface; most run embedded in v0 and can move out behind a `Remote…` adapter.

## Why

Lego-like extension with low initial complexity.

## Rejected alternative

Making everything a separate plugin from day one.
