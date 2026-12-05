# ADR-021: Verification gate over bound evidence

- Status: Proposed
- Date: 2026-12-05

## Context

Only the kernel can establish that a migration scope is `verified` (ADR-008, ADR-024).
A successful replay alone does not show that the right inputs ran, that all required behavior
was checked, or that the port and the approved contract are still current.

## Decision

**Bind the attempt.** The kernel resolves the enrolled scope, the active user-approved
contract and any baseline publications trusted under ADR-019. It does not recover history
or adopt a baseline by running a gate. Apply ADR-019's eligibility rules to baseline-free
scenarios, including after recovery; no missing baseline can be silently reclassified.
The baseline set's identity is source-only (ADR-019, ADR-026). The contract's `scope` must
equal the gated scope (ADR-020).

The gate context is the digest of canonical data binding the enrolled scope and pinned
session (including the selected target), original and port revisions, component identities,
the user-pinned selection and gate policy, the immutable arm plan, and the following inputs.
Use `sha256:` digests of RFC 8785 canonical JSON for JSON artifacts and of bytes for files.
Include the manifest, approved contract, baseline set and scenario pool digests as applicable,
and every execution input bound under ADR-018, including all manifest-named files, lock files
and prepared outputs. `port-artifact` binds the designated execution artifact, not the port
observations. Bind the artifacts selected for actual execution, not candidate files or
version labels. Reject unresolved inputs, unknown references or colliding roles. Recheck
bindings and approval before publishing a pass.

**Freeze selection and partition in the kernel.** Select from the deduplicated scenario pool
under the user-pinned policy, including any cases produced for this gate. If the policy
requires a held-out subset, the kernel samples the required number uniformly from the
distinct eligible scenario ids without replacement, using a kernel-private random seed.
The other selected scenarios are visible. An unsatisfiable partition fails the gate. All
points of a scenario belong to the same arm. Freeze the point and component plan for the
attempt and commit the digest of the canonical array of sorted distinct held-out ids before
port replay. Producer seeds are provenance, not partition seeds. Engines and drivers receive
scenario inputs and capture declarations only, not arm labels, baseline observations,
expectations or provenance links.

Report the independence layers actually used, separately from those required by policy
(ADR-026): whether the committed held-out arm was used or not run; whether cases used were
generated at gate time; which generators actually used the policy explicitly trusts as
independent of port production (none by default); and whether execution isolation was used.
An archived draw does not count as fresh. Fresh scenarios obey the same baseline and contract
requirements as any other scenario. A gate cannot pass without all policy-required layers.

**Evaluate evidence, not self-issued verdicts.** Gate input is a list of evidence items
(`urn:ata-protocol:schema:evidence:0`, ADR-024), each with `kind`, `claim`, `scenarios`,
`verifier`, `bound` and `status`, plus `check` on every item from an externally invoked
verifier. The claim is descriptive, not executable policy.
`scenarios` addresses the canonical array of sorted distinct scenario ids in the claim.
Resolve that scope, the verifier's pinned `{name, version, digest}` identity (ADR-018)
and every applicable input binding. A stale or invalid item cannot satisfy a check.

The gate policy configures required checks in `checks`, a map from check id (shared name
syntax) to `kind`, `verifier` (a key of `components.verifiers`), `scenarios` and `bound`
(the binding roles of ADR-018 the item must bind). `scenarios` is `selection`, the whole
frozen selection, or an explicit id set pinned in the policy before partition; it is never
derived from arm membership, so the ids sent to the verifier do not reveal the held-out
complement. The host invokes each check once (ADR-018), stamps the item's `check` with its
id and records the result for that invocation. Only such an item can satisfy a required
check: its one valid `pass` item matching that id, kind, verifier, scope and bindings.
A result from a different check or conflicting results cannot satisfy it; submitted items
without `check` only add claims. Items whose scope includes withheld scenarios follow the
held-out publication rules below. Report `pass`, `fail` or `not-run` for the configured
checks. Tool-specific evidence uses `x-` kinds and adds claims, not comparison semantics or
authority. `differential` denotes baseline comparison under the approved contract; an
external claim of that kind does not stand in for the kernel's own comparison.

The following kernel checks are not optional:

1. Verify authority and bindings for the attempt. Require all applicable pinned inputs,
   including the active contract, to remain unchanged.
2. Have the host re-execute the selected reproducible baseline inputs on the original
   (ADR-018). Their canonical point-keyed observations must reproduce the baseline exactly,
   without contract exceptions. Report each baseline's kind (`reproduced` or `observed`)
   separately from the reproduction check. Reproduction does not apply to passive
   captures; an observed baseline is not a substitute after reproduction fails.
3. Require exactly one valid port observation for each planned `(scenario_id, point)` and
   exactly its declared components, including excluded points. No missing, duplicate,
   unexpected or unusable observation can pass. Reject an execution response that gives
   both failure and observations for the same scenario or reports failure for a scenario
   not assigned by the kernel. A failed scenario's points are `missing` (ADR-020).
   Execution failures are not mismatches.
4. Perform the built-in comparison under the approved contract (ADR-020). A comparison
   on the usable pairs may diagnose an incomplete attempt but cannot make it pass.

Only the kernel produces the gate verdict. All applicable kernel checks, required arms and
policy-required checks must succeed. No external evidence can clear a kernel failure.
Apply ADR-019's nonvacuity rule: a report that checks no behavioral assertion cannot pass.

**Publish the attempt and compute status.** The signed gate event (ADR-019) addresses a
canonical report by digest. The report binds the context, policy and actual inputs
and resolves the frozen plan, full port observation records in receipt order, baseline
and approved contract by digest. Keep diagnostic projections separate from these evidence
sources; never fill a missing replay record from the baseline or expectation. Report each
kernel check as `pass`, `fail`, `not-run` or `not-applicable`, where `not-applicable` means
the check did not apply, not that it was skipped. For each arm, report its point outcomes in
plan order, including missing and not-run outcomes, with counts by contract category and
outcome status, not a single verified count. Report unexpected and duplicate observation
keys in receipt order.
Failed attempts give reasons; warnings do not alter the verdict.

A request refused before admission (for example, an invalid request, unknown scope or
unverifiable history) has no gate event. After admitting a valid request for a known scope
in trusted history, publish failures as failed gate events, including preflight failures
such as an unsatisfiable partition or unresolved required binding. If the plan could not
be built, omit its digest and say it was not built. Report unreached checks as `not-run`,
include only resolved bindings, and omit an incomplete context digest. If no replay was
reached, the port records are empty.
Never invent a digest for an unresolved artifact or claim an unbuilt plan ran. A committed
failed event supersedes an earlier pass; failure to publish the event is an operation
error, not a committed verdict (ADR-019).

Keep the full report, plan and any revealing artifacts kernel-private while held-out evidence
is withheld by policy. The public report gives only counts, the commitment and reached or
not-run status for that arm, with non-revealing reasons if needed. Never expose withheld ids,
point details or addresses that let a caller resolve them through another view. An
agent-facing view may omit even counts and show only a general held-out failure. An early
abort does not release the set. A public scenario body or baseline can be used to test
withheld membership, not secret inputs. If policy requires secret inputs, only select
eligible inputs that have not been disclosed; withhold revealing baseline, contract and
proposal artifacts as well as gate and status details.

**Gate freshness.** Derive status under ADR-019. A passing gate remains current only while
its report and evidence resolve by digest, its context matches the current inputs,
selection and policy, and the baseline publications and contract approval it used are
current and trusted. Revalidate against the attempt's stored plan instead of resampling at
status time. An intervening baseline publication invalidates the gate even if the bytes
are identical. Diagnostic comparison never publishes a verdict.

## Why

Completeness keeps a producer from deciding how much was tested. Reproduction catches drift
that contract exceptions would hide. A signed result tied to exact inputs and current
approval cannot be reused for changed code, policy or scope.

## Rejected alternatives

- Treat a tool's evidence or report as the verdict: the tool could omit hard cases or
  override a kernel mismatch.
- Model held-out as a second migration unit: a second verdict does not establish that the
  kernel privately selected a disjoint arm for the original scope.
- Publish withheld per-point evidence: anyone who can read it can train on the held-out set.

## Consequences

- A changed bound input, contract or policy requires a new gate, not necessarily a new
  baseline.
- A pass is limited to the selected scope, recorded or asserted behavior, and independence
  actually used. A hidden subset gives no secrecy against a party that can infer or read
  its membership. Input-only replay and artefact digests do not prove execution or expose
  all fabricated observations or hidden retries. Report execution isolation only when used.
