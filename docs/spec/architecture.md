# Architecture

This document defines the scope, product philosophy, responsibility split, core invariants, runtime boundaries, and transport overview of ATA.

## 1. Scope & Product Philosophy (ADR-001, ADR-023, ADR-032, ADR-036)

The standard covers code migration across languages, frameworks, and other technologies, including verification against a user-approved migration contract ([data-model.md](data-model.md)). It is intentionally scoped to migration and verification rather than serving as a general tool-to-agent protocol. A focused scope enables shared, domain-relevant concepts—such as units, scenarios, observations, baselines, and verification gates—that a general-purpose tool protocol cannot define.

ATA is a ready-to-use migration product—combining a migration toolbox and an independent, closed verification kernel—built on an open, language-neutral standard:

```text
Coding agents (CLI / MCP) <-> ATA (toolbox + closed verification kernel) <-> Manifests, drivers, checkers, generators (zero SDK)
```

Two properties motivate this combined scope:

1. **Independent verification authority.** Neither a coding agent nor migration scripts or components can credibly grade their own output. ATA provides a closed verification verdict separated from component execution and agent claims.
2. **Reusable migration infrastructure.** Without shared infrastructure, every migration author must rebuild and re-validate diffing, shrinking, input making, recording, replay, scenario management, comparison, and state management. Pooling shared infrastructure accumulates hardening across migrations: a false-pass bug discovered in one migration path can be fixed for all migrations and turned into a negative control or conformance fixture.

Design principles following from this product scope:

- **Configuration before extension.** ATA ships a complete toolbox and an integrated workflow so common migrations work directly (via `--old`/`--new` or a manifest) rather than requiring custom extension code. Manifest and component authors own language-, technology-, and migration-specific logic; the shared runtime solves common migration infrastructure problems as completely as possible.
- **Optional, language-neutral adoption.** Developers can reuse individual capabilities or the full workflow without adopting a language-specific SDK or binding their components to one implementation language. The same design applies to unfamiliar migrations lacking a ready-made manifest: ATA carries as much of the common work as possible, and components built for one project can become reusable for the next.
- **Method neutrality.** Record/replay and differential testing are defaults, not limits on supported migration, execution, or verification methods. Replacing or omitting a method preserves unrelated capabilities where applicable without requiring a public extension point for every internal boundary. Using capabilities in a custom workflow does not confer gate authority.
- **Runtime independence.** The open standard (schemas, operation semantics, behavior guarantees, and conformance fixtures) is independent of the reference runtime's implementation choices. Any independent runtime that passes the normative conformance fixtures is equally valid.
- **Honest applicability.** A single-pair migration script that needs neither an independent verdict nor reusable verification infrastructure can integrate directly with agents without ATA.

## 2. Responsibilities & Verification Boundary (ADR-024, ADR-006, ADR-012)

ATA separates into two architectural responsibilities—not two prescribed physical modules or deployment units:

### 2.1 Common Migration Infrastructure

Common migration infrastructure provides language- and domain-neutral toolbox capabilities, including `ata diff` (with difference grouping and shrinking), unified `multiply` input making, input capture via `ata add --record`, recording, replay, scenario management, and planning.

- In the shipped workflow, these capabilities work together through public interfaces (CLI and MCP tools).
- Users may instead invoke individual capabilities through language-neutral interfaces in custom workflows.
- Recording and replay share the same runner using the original and target drivers, respectively. The runner–driver contract handles execution shape (e.g., batch vs. sequence). Neither the runner nor the workflow is a separate architectural responsibility.

### 2.2 Minimal, Closed Verification Kernel

The verification kernel evaluates evidence and owns:

- Migration state and project history ([state-and-trust.md](state-and-trust.md))
- Baseline acceptance
- Migration contract revisions ([data-model.md](data-model.md))
- Enforcement of scenario selection policy and hidden partitioning ([verification.md](verification.md))
- The verification gate and derived unit status

Kernel boundary rules:

- **Records decisions, never makes them.** The kernel records user approvals and rejections; it never supplies or substitutes user authority. Under a decision mode it applies a decision that the user made in advance, and records that it did ([state-and-trust.md](state-and-trust.md) §6.4).
- **Domain and execution ignorance.** The kernel knows neither languages, domains, nor execution shapes—only scenario and observation-point IDs, canonical observations, and bound evidence. New domains and new execution shapes must never require kernel changes.
- **Gate inputs and mandatory checks.** Gate inputs consist of evidence items carrying `{kind, claim, scenarios_digest, checker, bound, status}` (wire details in [verification.md](verification.md)). Baseline reproduction (when applicable), completeness, and built-in canonical comparison are mandatory. External checks add evidence; they cannot overrule a kernel mismatch. Replacing the workflow or execution capability never bypasses user approval or applicable kernel checks.
- **Execution outside, comparison inside (ADR-006).** When recording or replay is applicable, execution runs outside the kernel on either side and emits canonical observations. Converting native values to canonical form is not comparison. The kernel alone applies authoritative comparison and comparison-time normalization; diagnostic results and additional evidence do not replace it.
- **Meaning of "immutable kernel."** Components, manifests, and agents cannot modify the verification authority or its invariants. The kernel specification itself evolves through versioned standard changes backed by conformance fixtures (for example, to introduce a new evidence kind).

### 2.3 Microkernel & Boundary Extraction (ADR-012, ADR-024)

Internal boundaries use owned data and no shared mutable state. Keeping shared capabilities reusable does not require turning every internal boundary into a public standard interface or a separately deployed process. A boundary is promoted to a public standard interface when a second implementation or an independent author needs it. Whether an implementation runs embedded in-process or remotely over a network is not part of the architecture.

## 3. Core Invariants (ADR-007, ADR-008, ADR-009, ADR-010, ADR-011)

Five architectural invariants govern all callers and implementations:

1. **Only the kernel writes state (ADR-007).** Migration state is written exclusively by the kernel through its public API. Agents, components, and workflows must never edit project migration state files directly.
2. **`verified` only through the gate (ADR-008).** A migration unit transitions to `verified` exclusively through a kernel gate event. An agent reporting completion or a passing diagnostic check carries no verification authority.
3. **The caller drives the loop; one API (ADR-009).** The coding agent runs the migration loop itself, through MCP tools or the CLI. Users may run custom workflows over the CLI, MCP, or the kernel API; all callers use the same kernel API, and none can assume verification or user-approval authority.
4. **Workflows are clients outside the kernel (ADR-010).** Every front end and workflow, shipped or user-supplied, accesses the kernel solely through its public API. No privileged internal caller bypasses API-level validation, locking, or authorization rules.
5. **State lives as files in the project (ADR-011).** Migration state is stored as files inside the migrated project (`.ata/`) rather than an external private database, so state can be versioned with git and reviewed alongside code changes (subject to the integrity and trust-pinning rules in [state-and-trust.md](state-and-trust.md)). Keys, the pinned head, and hidden or sealed data stay in a local authority directory outside the project.

## 4. Specification-First & Reference Runtime Boundary (ADR-013, ADR-023)

- **Spec first, hand-written schemas.** Data and protocol contracts are defined in hand-written JSON Schema (Draft 2020-12) files under [../../schemas/](../../schemas/), paired with language-independent JSON conformance fixtures under [../../conformance/](../../conformance/).
- **Reference runtime.** The first reference kernel is implemented in Rust. Reference Rust types follow the hand-written schemas—never the reverse—so language-specific types never leak into the open standard.
- **Conforming alternatives.** Any independent kernel or runtime that implements the schemas, honors the normative semantics, and passes the conformance fixtures is equally compliant.

## 5. Transport Overview (ADR-002)

ATA reuses existing, standard transports rather than inventing a new transport layer:

- **Manifest operations:** One-shot commands exchanging JSON over `stdin`/`stdout` (no RPC server or SDK required).
- **Driver sessions:** Persistent runner-to-driver connections use JSON-RPC.
- **Agent front-end:** Agents interact with ATA workflows and operations over MCP or the `ata` CLI; programmatic workflows can call the public kernel API directly.

Neither manifest command `stdin`/`stdout` streams nor runner–driver JSON-RPC traffic constitutes kernel-to-component communication; protocol details for manifests, operations, drivers, and the agent tools are specified in [protocol.md](protocol.md).

