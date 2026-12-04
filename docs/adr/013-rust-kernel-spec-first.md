# ADR-013: Kernel in Rust; spec first; hand-written JSON Schema

- Status: Accepted
- Date: 2026-12-04

## Decision

The first kernel is written in Rust. Schemas are hand-written JSON Schema; conformance tests are language-independent JSON fixtures. Rust types follow the schemas, never the reverse.

## Why

The compiler checks agent-written code; aligns with rust-anything. Hand-written schemas keep Rust from leaking into the spec.

## Rejected alternative

Go (close second); generating schemas from Rust types.
