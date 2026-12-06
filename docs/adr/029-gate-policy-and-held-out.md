# ADR-029: Gate policy, evidence items and held-out partition

- Status: Proposed
- Date: 2026-12-06

## Context

ADR-024 makes evidence items the gate input and keeps external checks from overruling the
kernel; ADR-026 gives held-out partitioning to the kernel. ADR-021 specifies the gate's
binding, mandatory kernel checks, publication and freshness. The rules below were part of
ADR-021 and ADR-018 and are unchanged; no prototype has exercised them yet. They stay
proposed until a kernel held-out prototype and a configured external check exercise them.

## Decision

**Held-out partition.** If the policy requires a held-out subset, the kernel samples the
required number uniformly from the distinct eligible scenario ids without replacement, using
a kernel-private random seed. The other selected scenarios are visible. An unsatisfiable
partition fails the gate. All points of a scenario belong to the same arm. Commit the digest
of the canonical array of sorted distinct held-out ids before port replay. Producer seeds are
provenance, not partition seeds.

Report the independence layers actually used, separately from those required by policy
(ADR-026): whether the committed held-out arm was used or not run; whether cases used were
generated at gate time; which generators actually used the policy explicitly trusts as
independent of port production (none by default); and whether execution isolation was used.
An archived draw does not count as fresh. Fresh scenarios obey the same baseline and contract
requirements as any other scenario. A gate cannot pass without all policy-required layers.

**Evidence items.** Gate input is a list of evidence items
(`urn:ata-protocol:schema:evidence:0`, ADR-024), each with `kind`, `claim`, `scenarios`,
`verifier`, `bound` and `status`, plus `check` on every item from an externally invoked
verifier. The claim is descriptive, not executable policy.
`scenarios` addresses the canonical array of sorted distinct scenario ids in the claim.
Resolve that scope, the verifier's pinned `{name, version, digest}` identity (ADR-018)
and every applicable input binding. A stale or invalid item cannot satisfy a check.

The gate policy's `checks` map uses check ids (shared name syntax) as keys. Each check
has `kind`, `verifier` (a key under `components.verifiers`), `scenarios`, and `bound`
(binding roles from ADR-018). `scenarios` is `selection`, the whole frozen selection,
or an explicit id set pinned in the policy before partition. It is not derived from arm
membership, so the ids sent to the verifier do not reveal the held-out complement. The
host invokes each check once, stamps the item's `check` with its
id and records the result for that invocation. Only such an item can satisfy a required
check: its one valid `pass` item matching that id, kind, verifier, scope and bindings.
A result from a different check or conflicting results cannot satisfy it; submitted items
without `check` only add claims. Items whose scope includes withheld scenarios follow the
held-out publication rules below. Report `pass`, `fail` or `not-run` for the configured
checks. Tool-specific evidence uses `x-` kinds and adds claims, not comparison semantics or
authority. `differential` denotes baseline comparison under the approved contract; an
external claim of that kind does not stand in for the kernel's own comparison.

**Invoking a configured check.** Invoke each check required by policy once with its pinned
command, using the operation command framing (ADR-018). Send `schema`
(`urn:ata-protocol:schema:verifier-request:0`), `check` ID, `kind`, `verifier` identity,
authorized `scenario_ids` in canonical set order, the required `bound` digest map, and the
program's `slots` and `bindings`. Do not send partition membership.

The reply is `{"ok":{"claim":"…","status":"pass"}}` or status `fail`. The host binds one
reply to this invocation's check ID, kind, identity, scope digest and input bindings.
The program cannot relabel its result; command errors do not satisfy the check.

**Held-out publication.** Keep the full report, plan and any revealing artifacts
kernel-private while held-out evidence is withheld by policy. The public report gives only
counts, the commitment and reached or not-run status for that arm, with non-revealing
reasons if needed. Never expose withheld ids, point details or addresses that let a caller
resolve them through another view. An agent-facing view may omit even counts and show only a
general held-out failure. An early abort does not release the set. A public scenario body or
baseline can be used to test withheld membership, not secret inputs. If policy requires
secret inputs, only select eligible inputs that have not been disclosed; withhold revealing
baseline, contract and proposal artifacts as well as gate and status details.

## Why

A partition the kernel draws and commits before replay cannot be chosen by whoever produces
the port. Binding each check to its invocation keeps a verifier from relabeling or reusing a
result.

## Rejected alternatives

- Model held-out as a second migration unit: a second verdict does not establish that the
  kernel privately selected a disjoint arm for the original scope.
- Publish withheld per-point evidence: anyone who can read it can train on the held-out set.

## Consequences

- A hidden subset gives no secrecy against a party that can infer or read its membership.
