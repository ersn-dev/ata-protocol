# Architecture stress tests

These probes test whether ATA's shared infrastructure and verification model hold on a new
kind of work. They are not product compatibility promises, built-in drivers to ship or
products to maintain. Whether ATA makes agents, tool authors or reviewers better off is
measured by separate experiments; a probe can supply tasks for them but does not answer that
question.

Keep technology semantics in the tool. Reuse existing commands, scenario and evidence formats,
and the user decision channel before proposing a new public format or execution mechanism.

## Axes

Probes are chosen by the architectural axis they add, not by the technology pair. Coverage so
far comes from prototypes P0, P1a, P2a and P4, the kernel trust tests and the conformance
fixtures ([STATUS](STATUS.md)).

| Axis | Covered so far | Not yet exercised |
| --- | --- | --- |
| Execution shape | One-step calls in a batch (P0, P1a); stateful multi-step, multi-point HTTP sequences (P4) | Events, async and streams without a step to anchor to; long-running and UI sessions; passive capture |
| Interface correspondence | Same names and call shapes on both sides | Renamed or reshaped interfaces; behaviour-level steps expanded differently per side (translators, ADR-026) |
| Comparison semantics | Canonical equality with approved exclusions (P4); tool-defined extension values compared by canonical payload (P2a) | Tolerances, which a single-value encoding cannot express (P2a); unordered results and null semantics; relational and property checks |
| Baseline and oracle | Reproduced baselines (P1a, P4); a user-authored `must-change` expectation (P4) | Observed baselines from passive capture; baseline-free requirements; expectations derived from a baseline by an approved mapping |
| Determinism and environment | A deliberately deterministic original (P4) | A real original with volatile fields under ADR-021's exclusion rule; locale, clock and container as inputs |
| Observation surface | Return values, errors, arguments after the call, stdout (P0); HTTP status, headers and body (P4) | Exit codes, files, environment, persisted database state, outgoing calls |
| Values across runtimes | Python originals with default and tool codecs (P0, P2a) | Non-Python originals and ports: `undefined`, `-0`, `BigInt`, non-string map keys, decimals, culture-dependent formatting |
| Runtime without a ready driver | Python function driver, HTTP sequence driver | A runtime that has none, integrated by a tool written for one migration |
| Unit topology | One unit per scope | A change that crosses units (a renamed export and its callers); one original unit split into several services |
| Non-behavioural evidence | Kernel contract test: a failed named target check rejects an otherwise matching port | Invocation of manifest-configured external checks (ADR-029, proposed): a type checker, a linter |
| Same language, changed environment | None | Dependency or framework upgrades and refactors, with the original taken from an older revision or environment |
| Real third-party code | rust-anything's recorded fixtures (P1a) | A first-wave probe run on a small library someone else wrote |

## First probes

Each adds axes at low cost by reusing a driver, fixture or baseline that already exists.

| Probe | Axes it adds | Reuses |
| --- | --- | --- |
| Identifier and documentation localization (rename functions, classes, modules and docs into Turkish, same language) | Interface correspondence; derived expectations for user-facing text; cross-unit change; non-behavioural checks; non-ASCII identifiers and paths | P1a's textkit pool, baseline and the Python driver |
| CLI migration in a container, with SQLite state | Observation surface; volatile fields under exclusions; environment as input; capture of real invocations | — |
| Pandas → Polars | Tolerance, null and order semantics; a large extension value | Python driver with a tool codec |
| JavaScript → TypeScript, with `tsc` as an external check | Values across runtimes (Node); non-behavioural evidence from a verifier ATA does not own | — |
| RSA → post-quantum signatures or key exchange | Relational and property checks; baseline-free requirements | Existing cryptographic libraries |
| Python → C#, run by an agent without repository context | Runtime without a ready driver; values across runtimes | — |
| Async publish/subscribe or webhook emitter | Events without a step anchor | — |
| Replay of captured traffic from P4's HTTP application | Observed baselines | P4's application and driver |
| Dependency upgrade (optional) | Same language, changed environment | Python driver |

At least one first probe also runs against real third-party code. The planned prototypes stay
in order: P2b (one tool across harnesses), P1b (Python → Rust errors, mutable arguments, side
effects and the remaining contract categories), then P3 (P1a's baseline reused for a Go port).

## Cross-cutting checks

Run these inside probes, or as standalone tests, rather than as separate migrations.

- **Adversarial ports and tools:** a port that looks up recorded answers, forwards calls to the
  original or detects the test environment; a tool whose harness observes the two sides
  differently or too little.
- **Held-out secrecy:** no agent-facing result reveals withheld scenarios.
- **Observation coverage:** the report states which channels and paths were not observed.
- **Portability:** non-ASCII identifiers and paths, line endings, all six targets.
- **Recovery, interruption and concurrency:** interrupted writes, untrusted history, two
  sessions or agents on one repository.
- **Scale and performance:** large pools and values, repository growth, timings against P1a's
  thresholds.

## Later probes

Each is costlier; run it when the axes above leave a question it alone can answer.

| Migration | Adds beyond the first probes |
| --- | --- |
| WPF → React | Desktop-to-web UI workflows, accessibility state, an original that runs only on Windows |
| Monolith → Microservices | One unit split across services; failures, reordering and retries |
| Express → FastAPI | Routes, authentication, validation and observable HTTP responses under nondeterminism with database state |
| Oracle → PostgreSQL | SQL and transaction semantics, ordering guarantees and persisted state at database scale |
| Solidity → Move | Transaction outcomes, events, resource ownership and state invariants across representations; translators |
| CUDA → WebGPU | Device-dependent numeric tolerance; performance as separate evidence |
| Unity → Godot | Scenes, physics, timing and game-state transitions |
| Terraform → Pulumi | Generated plans, resource identity and resulting infrastructure state after applying the plans |
| Excel VBA → Python | Spreadsheet recalculation and automation effects |

## WPF → React probe

On a Windows host with the prerequisites, launch the source, enter a customer name, submit it,
check the resulting list, restart the application and check that the record persisted. The
source tool may use Windows UI Automation; the port tool may use browser automation. Use
explicit observation points, not a single function wrapper. Relevant captures include UI and
accessibility state, application or database state, validation errors and persistence. Visual
comparison is separate evidence; do not equate pixel identity with behaviour. Approve
intentional changes explicitly and report unobserved behaviour rather than treating it as a
match. The host must meet the runtime's Windows support criteria before this probe; it does
not imply that WPF itself can execute on macOS or Linux.

## What survives a method change?

Where an existing probe replaces or omits a method, follow one real task through
the change. Record which other useful capabilities still work unchanged, need an
adapter, must be rebuilt, or no longer apply, and why. This applies to discovery,
planning, characterization, execution, observation, diagnostics and orchestration
as well as verification. No separate probe or public interface per capability is needed.
For example, a row-by-row replay diff need not survive a switch to a database
invariant; identifying the failing requirement and snapshot should still be useful.

Use these variants where they distinguish otherwise similar results:

- **SQLite:** reuse a CLI/database fixture. Try snapshot invariants alone, then
  alongside an API comparison. Preserve totals but transfer a balance to the wrong
  owner; omit a required check; change the snapshot after a successful check.
  Can state, the agent retry loop, diagnostics, bound evidence and approval review
  distinguish the three outcomes without fabricating a scenario or rebuilding a workflow?
- **Graph certificate:** reuse the external-check setup when available. Keep the
  checker fixed across two producers of topological orders. Reject a missing node
  and a certificate for another graph. Distinguish a producer's success claim
  from a checked certificate; neither establishes how the graph was extracted.
- **Events, blind handoff:** a second author uses a published partial-order
  component without help, first alone and then in another workflow. Swapping
  independent events must be accepted; reversing a causal dependency must not.
  Count undocumented assumptions, integration code and maintainer interventions.

A diagnostic result the current gate cannot authorize is not an ATA verdict.
These variants do not replace the planned held-out or migration-contract experiments.

## Product value pilot (planned, not a result)

Run separately from P2b's harness-interoperability trials once its real agent and
task runner are available. Freeze one task with an existing tool and one on real
code without one, within the runtime's supported execution shape. If a prerequisite
is missing at P2b close, record it and run the pilot when P1b fixtures are ready.
Keep P2b, P1b, P3 and the held-out work in their existing order; do not change
their frozen criteria or defer security and durability work for this experiment.

For each task compare an agent using ordinary project tests, an agent building
its own verification infrastructure, and an agent using ATA. Use independent
clean sessions at the same revision, with the same instructions apart from arm
assignment, model, harness and budgets. Freeze a hidden independent evaluation
that distinguishes a known wrong solution from a correct one before running.
Count false completion, false rejection, timeout and unsupported work as outcomes.

Report per task and arm: setup and total time including retries, time to first
actionable correct finding, total tokens (including provider cache conventions),
tool calls including failures, and human interventions and time. Measure rebuilt
shared infrastructure by purpose and lines of code/configuration, separately from
domain logic and unchanged shipped or community capabilities. Mark missing telemetry
as unavailable with a reason, not zero. This small pilot diagnoses cost and failure
modes; it does not estimate population coverage or prove statistical superiority.

## What every probe records

Before running, freeze the architectural hypothesis, the scenarios and the passing and
failing conditions. Report the migration code and integration code separately; count the
concepts the developer had to learn, capabilities reused unchanged, tool-local extensions,
new public contracts and ATA changes. Record verification outcomes, coverage gaps, negative
controls, performance where relevant, and any temporary adapter that could hide a mismatch.
Record who ran the probe (its author, or an agent without repository context) and label each
failure: the standard cannot express it, a capability is missing, the documentation was not
enough, or the agent erred.

A probe ends when its hypothesis is answered: a small set of scenarios, frozen wrong ports and
measured integration cost, not a complete migration. Its evidence is frozen and not maintained;
a semantic rule it uncovers becomes a conformance fixture. If a probe needs technology-specific
logic in the kernel, treat that as a design finding, not permission to add a special case. A
successful probe neither certifies every implementation of that technology nor transfers gate
authority to an external tool.
