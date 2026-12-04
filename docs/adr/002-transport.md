# ADR-002: Transport: JSON-RPC, bridged to MCP

- Status: Accepted
- Date: 2026-12-04

## Decision

Kernel ↔ plugin traffic is JSON-RPC. Agents reach the kernel through an MCP front-end.

## Why

Agent harnesses already speak MCP; plugins need only a minimal, language-agnostic wire.

## Rejected alternative

A new transport layer.
