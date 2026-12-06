# ADR-022: One kernel API

- Status: Proposed
- Date: 2026-12-05

## Context

The shipped workflow and independent clients need the same verification operations
(ADR-010/024). The Stage-1 API assumes one trace per unit and case-level waivers. P4
needs named observation points and a reviewed migration contract, not a complete API.

## Decision

One kernel API owns migration state, comparisons and the gate, regardless of caller. Operations
use the same validation and publication rules (ADR-019); only the local user decision channel
has decision authority. Settle only the following operation semantics before P4:

| Operation | P4 contract |
| --- | --- |
| `record`, `baseline` | Publish or read the original evidence as a baseline set with observations keyed by `(scenario_id, point)` (ADR-016/019), not a trace or positional cases. A baseline reference identifies the immutable set, not its approval status. |
| `propose` | Submit a candidate contract and review reason for a scope with `set-contract`. The kernel validates the candidate and binds the current prior contract digest and exact candidate digest to the stored proposal (ADR-019). |
| `proposal`, `decide` | Retrieve the proposal and its digest for review; approve or reject that exact proposal through the local decision channel. Only a trusted, current approval activates the candidate. MCP and the orchestrator may propose, but cannot decide. |
| `verify`, `gate` | Return or address a point-keyed report broken down by contract category: `preserve`, `may-differ`, `out-of-scope`, `must-change`, `new-requirement` (ADR-020/021/027). The gate evaluates the built-in checks and any scoped evidence items (ADR-029); only it publishes the trusted verdict. A diagnostic comparison is not a gate. |
| `status` | Return the derived status and reasons from ADR-019, not an independent client verdict. |
| `recover` | After authority was lost, start a new trusted history suffix through the local decision channel only (ADR-019). MCP and the orchestrator cannot recover. |

One-point and multi-point scenarios use the same observation keys and report shape. A report
keeps baseline, expectation and port observations separate. Missing or unrun observations and
execution failures are not behavior mismatches; an exclusion is not a verified match. No
case-level waiver is needed: approved exceptions belong to the migration contract. Return
only artifact references and projections allowed by held-out publication policy (ADR-019/029).

This is not the complete API schema. Exact request and response envelopes, error precedence,
initialization, discovery, scaffolding and other operations outside the P4 slice
will be settled after the later prototypes. This ADR does not standardize
engine-driver execution, tool commands or the agent context envelope (ADR-028).

## Why

One authority makes the publication and authorization rules independent of the client. P4
can exercise the observation and decision semantics without freezing a wire contract for
workflows it does not test.

## Rejected alternatives

- Direct state writes from the clients: bypasses serialization and authorization.
- Gate as client-side steps: permits an attestation separated from its evidence.
- Freeze the entire replacement API before P4: standardizes boundaries not yet exercised.

## Consequences

Clients own presentation, orchestration and requests for confirmation, not verification
policy or approval authority.
P4 must show one comparison path for one- and multi-point scenarios, with the intended
change and exclusion shown separately. Later prototype evidence will inform the full API.
