# ADR-021: Verification gate over bound evidence

- Status: Accepted; revision proposed
- Proposed revision: 2026-12-06 (canonical identity, whole evidence records); awaiting approval
- Date: 2026-12-05

## Context

Only the kernel can establish that a migration scope is `verified` (ADR-008, ADR-024).
A successful replay alone does not show that the right inputs ran, that all required behavior
was checked, or that the port and the approved contract are still current.

## Decision

**Bind the attempt.** The kernel resolves the enrolled scope, the active user-approved
contract if any and any baseline publications trusted under ADR-019. It does not recover history
or adopt a baseline by running a gate. Apply ADR-019's eligibility rules to baseline-free
scenarios, including after recovery; no missing baseline can be silently reclassified.
The baseline set's identity is source-only (ADR-019, ADR-026). The contract's `scope` must
equal the gated scope (ADR-020). Without an active approved contract the gate compares
strictly (ADR-020); the report states that no contract is active and marks a contract approved
only in unauthenticated history as unauthenticated, not absent.

The gate context is the digest of canonical data binding the enrolled scope and pinned
session (including the selected target), original and port revisions, component identities,
the user-pinned selection and gate policy (ADR-029), the immutable arm plan, and the following inputs.
Use `sha256:` digests of the canonical text of ADR-015 item 9 for JSON artifacts and of bytes
for files.
Include the manifest, approved contract, baseline set and scenario pool digests as applicable,
and every execution input bound under ADR-018, including all manifest-named files, lock files
and prepared outputs. `port-artifact` binds the designated execution artifact, not the port
observations. Bind the artifacts selected for actual execution, not candidate files or
version labels. Reject unresolved inputs, unknown references or colliding roles. Recheck
bindings and approval before publishing a pass.

**Freeze selection in the kernel.** Select from the deduplicated scenario pool under the
user-pinned policy, including any cases produced for this gate. ADR-029 specifies held-out
partitioning; all points of a scenario belong to the same arm. Freeze the point and component
plan for the attempt before port replay. Producer seeds are provenance, not partition seeds.
Engines and drivers receive scenario inputs and capture declarations only, not arm labels,
baseline observations, expectations or pool provenance links (ADR-018).

Report the independence layers required by policy and, separately, those actually used
(ADR-026). A gate cannot pass without all policy-required layers. ADR-029 specifies the layers.

**Evaluate evidence, not self-issued verdicts.** Evidence items, gate policy checks and
externally invoked checks are specified in ADR-029. They add claims; they do not replace or
clear the kernel's own checks.

The following kernel checks are not optional:

1. Verify authority and bindings for the attempt. Require all applicable pinned inputs,
   including the active contract, to remain unchanged.
2. Have the host re-execute the selected reproducible baseline inputs on the original
   (ADR-018). Their canonical point-keyed observations must reproduce the baseline exactly,
   except at locations that an approved `out-of-scope` rule excludes for that scenario and
   point. For this check a selector resolves against the baseline and the re-executed
   original, under ADR-020's resolution rules; an ambiguous match in either grants nothing,
   and no other contract category relaxes reproduction. The exception covers only the value
   comparison: the reproduction still needs exactly one usable record for each baseline
   `(scenario_id, point)` with exactly its declared components, and the baseline and
   reproduced records are kept unchanged: exclusions edit no record, and values stay in
   canonical form. Report each baseline's kind (`reproduced` or `observed`) separately from
   the reproduction check. Reproduction does not apply to passive
   captures; an observed baseline is not a substitute after reproduction fails.
3. Require exactly one valid port observation for each planned `(scenario_id, point)` and
   exactly its declared components, including excluded points. No missing, duplicate,
   unexpected or unusable observation can pass. Reject an execution response that gives
   both failure and observations for the same scenario or reports failure for a scenario
   not assigned by the kernel. A failed scenario's points are `missing` (ADR-020).
   Execution failures are not mismatches.
4. Perform the built-in comparison under the approved contract, or under ADR-020's strict
   default when no contract is approved. A comparison on the usable pairs may diagnose an
   incomplete attempt but cannot make it pass.

Only the kernel produces the gate verdict. All applicable kernel checks, required arms and
policy-required checks (ADR-029) must succeed. No external evidence can clear a kernel failure.
Apply ADR-019's nonvacuity rule: a report that checks no behavioral assertion cannot pass.

**Publish the attempt and compute status.** The signed gate event (ADR-019) addresses a
canonical report by digest. The report binds the context, policy and actual inputs
and resolves the frozen plan, full port observation records in receipt order, the original
replay records when collected, baseline and approved contract by digest; without an approved
contract it records that absence and addresses no contract. Keep both sides' records whole:
every envelope member, including `schema` and `x-` metadata, is kept, and the record is
serialized per ADR-015 item 9; neither side is projected for storage. Keep diagnostic
projections separate from these evidence sources; never fill a missing replay record from
the baseline or expectation. Report each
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
error, not a committed verdict (ADR-019). Publication of withheld evidence follows ADR-029.

**Gate freshness.** Derive status under ADR-019. A passing gate remains current only while
its report and evidence resolve by digest, its context matches the current inputs,
selection and policy, and the baseline publications and contract approval it used are
current and trusted. Revalidate against the attempt's stored plan instead of resampling at
status time. An intervening baseline publication invalidates the gate even if the bytes
are identical. Diagnostic comparison never publishes a verdict.

## Why

Completeness keeps a producer from deciding how much was tested. Reproduction catches drift
that permissions and new expectations would hide; it skips only behavior that the approved
contract excludes from the verdict. A signed result tied to exact inputs and current
approval cannot be reused for changed code, policy or scope.

## Rejected alternatives

- Treat a tool's evidence or report as the verdict: the tool could omit hard cases or
  override a kernel mismatch.
- Reproduce without any contract exception: a field that varies between runs on the original
  fails every gate even when the contract excludes it from the verdict.
- Let `may-differ` relax reproduction: a permitted difference is still compared against the
  baseline, so the baseline must stay exact there.

## Consequences

- A changed bound input, contract or policy requires a new gate, not necessarily a new
  baseline.
- A broad exclusion also removes its locations from baseline reproduction; the contract review
  shows this (ADR-019).
- A pass is limited to the selected scope, recorded or asserted behavior, and independence
  actually used. Input-only replay and artefact digests do not prove execution or expose
  all fabricated observations or hidden retries. Report execution isolation only when used.
