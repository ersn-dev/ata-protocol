# ADR-021: Verification gate

- Status: Proposed; to be revised per ADR-024
- Date: 2026-12-04

## Context

A successful replay is evidence about one build, not a durable claim about the source and port.
Only the kernel may make that claim (ADR-008). Revisions are opaque to the kernel, so a pass must
also be bound to what was compared and by whom. Otherwise the same revision string from another
role, a changed unit signature or a new required check could inherit an old pass.

## Decision

**Verification context.** `context` is the digest of the canonical
`{"unit": <IDL unit>, "session": <session>, "source": <identity>, "target": <identity>}`. The IDL
unit includes `x-` members. An identity is `{plugin, version, role, lang, observes}`, and a target
also has `checks`. It comes from the plugin's `initialize` answer and manifest, with `checks` and
`observes` as sorted sets. A role revision must identify every execution input the role depends
on (code, dependencies, runner and build configuration).

`gate(unit)` is one kernel operation. If local history is unverifiable (ADR-019), it first
appends a signed `recover` line. Steps:

1. The baseline is committed; `source.revision` equals its header revision; the trace `lang`
   equals the source role's; every case has as many arguments as the unit has parameters; the
   target role supports every observation the trace observes.
2. `source.record` again. Its canonical trace must equal the baseline's (this detects edits and
   non-reproducible recordings).
3. `target.prepare` → revision R; `target.run` at R on every baseline case. Exactly one
   observation per case; nothing extra.
4. Compare (ADR-020). Every case must `match` or be `accepted` by a trusted, approved accept for
   this unit, `trace_hash`, case and observation digest. If several cover the same case, the
   first in log order is used. An approval in an unverifiable part of the log cannot cover a
   mismatch. Stale accepts are reported in `stale_accepts` and never fail the gate.
5. `target.check` at R: exactly the identity's `checks`, all passed.
6. `source.revision` and `target.revision` unchanged.
7. Append a signed `gate` line: `unit`, `at`, `passed`, `context`, `trace_hash`,
   `source_revision`, `target_revision`, `approvals_used` (sorted proposal ids), `approvals_digest`
   (digest of the canonical sorted array of their proposal digests, `[]` if none),
   `stale_accepts`, `counts {cases, matched, accepted}` with `accepted` equal to the number of
   approvals used, and `reasons`.

On a failure, the line omits fields not reached and carries at least one reason. A role error
in any step is a failed gate with that reason; it is never a mismatch.

`status(unit)` is `verified` iff all of the following hold:

- the latest gate for the unit in the trusted suffix passed;
- no `record` line for the unit follows it;
- its `trace_hash` and `source_revision` equal the current baseline's;
- `target.revision` equals its `target_revision`;
- the recomputed context equals its `context`;
- every approval it used is still a trusted approval made before it, and `approvals_digest`
  recomputes.

Otherwise status is `recorded` (a baseline exists) or `discovered`, with reasons.
`verify(unit)` runs steps 3–4 and writes nothing.

## Why

A fresh source recording catches edited or non-reproducible baselines. The context digest makes a
pass specific to the roles, plugin versions, checks, unit signature and workspace selection.
Revalidating approvals at status time means rewriting history cannot keep a pass alive. Advisory
stale accepts avoid deadlock: an approval that is no longer needed has no effect.

## Rejected alternatives

- Caching a pass independently of its inputs: a later change could inherit an obsolete result.
- Failing a gate on stale accepts: with final decisions and no retirement, a fixed port could
  never pass.
- Comparing stored observations without a replay: they need not describe today's target.

## Consequences

A gate builds and runs both sides. Upgrading a plugin or changing the session requires new gates.
A pass claims agreement on the recorded, supported observations, not unrestricted equivalence.
