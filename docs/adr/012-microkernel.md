# ADR-012: Keep the kernel small and extract interfaces when needed

- Status: Accepted; revision proposed
- Proposed revision: 2026-12-06 (vision alignment); awaiting approval
- Date: 2026-12-04

## Decision

Follow the verification boundary in ADR-024. Keep shared capabilities reusable rather than
requiring every internal boundary to be a public interface or separately deployed program.
Whether an implementation runs embedded or remotely is not part of the architecture.

## Why

Implementations can start simply without making developers learn a module or extension system
to use ordinary capabilities.

## Rejected alternative

Making every internal part a separately deployed extension from day one.
