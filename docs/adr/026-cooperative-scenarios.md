# ADR-026: Cooperative scenario management

- Status: Accepted
- Date: 2026-12-05

## Context

The stage-1 design let the source plugin choose what to record. Whoever chooses the cases
controls what verification can catch, and a tool's knowledge of its domain is still the best
source of hard cases.

## Decision

Six responsibilities, separated:

| Responsibility | Who |
| --- | --- |
| Production | Anyone: ATA generators, the tool, the user, existing tests, real usage capture, fuzzers, verifiers |
| Pool and provenance | ATA; every scenario carries its producer's identity, version and seed |
| Selection | A project or user policy; the tool proposes, the user pins |
| Partition into visible and held-out | The kernel only, from a secret seed, committing a digest of the held-out set |
| Execution | Scenario Engine and drivers |
| Baseline acceptance and verification | The kernel, with user-approved exceptions |

- A scenario is steps (opaque actions interpreted by drivers) and observation points; a function
  call is a one-step scenario. An interface description (IDL) is optional, used where the tool
  has one.
- Where platforms realize one behavior with different steps, scenarios are written at behavior
  level and each side's driver expands them through a translator in its slot. Translators are
  evidence-affecting code: their identity is bound to the verdict.
- **Reproduced** baselines (re-executable on the original) and **observed** baselines (captured
  passively, not re-executable) are distinct and reported as such.
- A baseline's identity excludes the target; the gate context includes it. Reusing a baseline
  for another target is a capability, never a requirement; tools may record target-specific
  scenarios.
- Independence comes in layers: hidden subset, fresh cases generated at gate time, an
  independent generator, execution isolation. Held-out is not mandatory for every migration:
  the gate policy states which layers a unit needs, and the evidence report states which were
  used.

## Why

Domain knowledge stays with the tool while no single party controls every case used to verify
it.

## Rejected alternatives

- The tool chooses all cases: the verdict inherits the tool's blind spots and the agent can
  learn the test.
- ATA chooses all cases: loses the tool's domain knowledge.

## Consequences

- ADR-016 is rewritten around scenarios, observation points and provenance; ADR-017's IDL
  becomes optional.
- A hidden subset of a pool the tool fully knows protects against the agent, not the tool;
  execution isolation remains a stated limit while ports can read the repository.
