# ATA Open Specification

The ATA Open Specification defines an open, language-neutral standard for code migration across languages, frameworks, and other technologies, including authoritative verification against a user-approved migration contract.

## Specification Index

| Document | Description | Status |
| --- | --- | --- |
| [architecture.md](architecture.md) | Product scope, responsibilities, and architectural invariants | Accepted |
| [data-model.md](data-model.md) | Canonical value model, encoding, scenarios, observations, optional IDL, and migration contracts | Accepted |
| [tool-protocol.md](tool-protocol.md) | Tool manifests, operations, runner–driver JSON-RPC protocol, and agent tools | Accepted |
| [state-and-trust.md](state-and-trust.md) | Project state, HMAC history, and decision trust boundary | Accepted |
| [verification.md](verification.md) | Comparison semantics, verification gate, gate policy, evidence items, hidden partition, sealed scenarios, copy scan, independence reporting, status, kernel API, and cooperative scenarios | Accepted |

## Glossary

- **tool**: one migration's recipe: a manifest plus its operations. See [Tool Manifest](tool-protocol.md#2-tool-manifest-adr-018-adr-025).
- **side**: `original` or `target`. The original is the existing code; the target is its migrated implementation in the target workspace. See [Session Scope](tool-protocol.md#52-session-scope).
- **source name**, **target name**: a name a tool declares under its manifest's `sources` for a source runtime it migrates from, or under `targets` for a target it migrates to; a session pins one target. See [Tool Manifest](tool-protocol.md#21-top-level-members).
- **driver**: a program that runs scenarios on one side and reports what happened as canonical observations. It belongs to the tool that declares it and is written for the runtime it executes, target-specific details included (an FFI loader, a target codec). A tool may write its own or vendor one that another tool or the community publishes; ATA fixes only the driver protocol and the observation model, so either works and neither is required. A driver neither converts code nor compares: the runner launches it, and the kernel compares what it reports. See [Runner and Driver Protocol](tool-protocol.md#4-runner-and-driver-protocol-adr-002-adr-018).
- **value codec**: driver-internal value conversion, selected by a driver slot; it is not a component. See [Shared Slot Configuration](tool-protocol.md#51-shared-slot-configuration).
- **checker**: a component under a target's `checkers` that runs one external check; its identity is `{name, version, digest}`. A **check** is the policy entry (under the gate policy's `checks`, keyed by check ID) that requires a result from a checker for given scenarios, and the check ID stamped on the resulting evidence item. See [Evidence Items and Configured Checks](verification.md#63-evidence-items-and-configured-checks).
- **component entry (manifest)**: a driver or checker entry in a source or target section. It is unrelated to the observation components of a point (`result`, `args_after`, ...), which share the word only; see **observation** below.
- **arm**: one of the disjoint scenario parts (`visible`, `hidden`, or Phase 2 `sealed`, ADR-030) that the gate evaluates and reports separately. See [Hidden Partition and Independence Reporting](verification.md#62-hidden-partition-and-independence-reporting).
- **host**: the program that reads a tool's manifest and runs its operations, runner and drivers (in this repository the `ata-host` crate, wired by `ata-runtime`).
- **runner**: the host's built-in execution loop that launches drivers, sends each scenario once, and collects observations. It is not a tool component and cannot be replaced. See [The Runner](tool-protocol.md#41-the-runner).
- **binding name**: the key a tool gives a file, lock file or artifact in `files`, `lock_files` or `artifacts`; policy, evidence and drivers refer to a bound path by this name.
- **unit**: the migration unit that `discover` returns. See [Proposal and Scoping](state-and-trust.md#61-proposal-and-scoping).
- **scenario**: a recorded input exercised against a side. See [Scenarios, Observation Points, Observations & Pool Provenance](data-model.md#2-scenarios-observation-points-observations--pool-provenance-adr-016-adr-026).
- **scenario pool**: the set of scenarios available for a unit. See [Cooperative Scenario Management](verification.md#2-cooperative-scenario-management-adr-026).
- **observation point** (a **point**): a named place in a scenario where a side's behavior is observed. See [Scenarios, Observation Points, Observations & Pool Provenance](data-model.md#2-scenarios-observation-points-observations--pool-provenance-adr-016-adr-026).
- **observation**: what a side produced at a point, made of **components** (`result`, `args_after`, `stdout`, ...). See [Observation Components & `result`](data-model.md#23-observation-components--result).
- **baseline**: the observations of the original side that the target is compared against. See [Baseline Publication and Baseline-Free Eligibility](state-and-trust.md#5-baseline-publication-and-baseline-free-eligibility-adr-019).
- **addition**: a recording that only adds inputs to a unit's baseline and needs no approval. The **root** of a baseline is the set that its additions and removals started from. See [Adding Inputs](state-and-trust.md#53-adding-inputs).
- **compare**: the non-authoritative comparison run, which `ata diff` shows. See [Comparison Under a Migration Contract](verification.md#3-comparison-under-a-migration-contract-adr-020).
- **gate**: the only path to `verified`. See [Verification Gate Over Bound Evidence](verification.md#4-verification-gate-over-bound-evidence-adr-021).
- **migration contract**: the user-approved statement of what must stay equal and what may differ between sides. See [Migration Contracts & Path Selectors](data-model.md#4-migration-contracts--path-selectors-adr-027-adr-020).
- **gate policy**: the approved document that sets what the gate requires. See [Gate Policy Document and Approval](verification.md#61-gate-policy-document-and-approval-set-policy).
- **decision mode**: the user's setting for the project that says which proposals take effect without waiting for the user: `ask`, `auto` or `skip`. It is unrelated to the verification mode of a gate (`default` or `strict`). See [Decision Modes](state-and-trust.md#64-decision-modes-adr-034).
- **hidden scenarios**: the kernel-private partition of scenarios, hidden from the agent. See [Hidden Partition and Independence Reporting](verification.md#62-hidden-partition-and-independence-reporting).
- **evidence item**: a unit of bound evidence that the gate consumes. See [Evidence Items and Configured Checks](verification.md#63-evidence-items-and-configured-checks).
- **kernel**: the minimal, closed verification core that alone decides `verified`. See [Minimal, Closed Verification Kernel](architecture.md#22-minimal-closed-verification-kernel).

## Stability

Open does not mean stable. The standard is open: it does not depend on the reference runtime, and anyone can implement it from the schemas, decisions, and conformance fixtures. A part is stable only once an ADR declares it so; until then, formats and protocols at version `0` or `draft` may change incompatibly through an ADR. Parts can stabilize in any order, as their use justifies.

**Version 1 of the state and API schemas (2026-12-11, [#87](https://github.com/ersn-dev/ata-protocol/issues/87)):** `api`, `session`, `contract`, `baseline`, `policy` and `evidence` moved to `:1` with the terminology in the glossary above; readers refuse `:0` documents. A project with `:0` state cannot be migrated in place: run `ata start` in a fresh checkout and re-record (for an already enrolled path, see [State and Trust](state-and-trust.md) §3.2). Approvals, gate policies and contracts must be proposed again in the new terms. On 2026-12-14 ([#107](https://github.com/ersn-dev/ata-protocol/issues/107)) `session:1` changed in place to `{tool, target}` and `manifest:0` replaced `components` with `sources` and `targets`: readers refuse a session with side bindings, so such a project is initialized again in a fresh checkout, and its manifest moves the original driver into a source section and `prepare`, the target driver and checkers into a target section. Public preview, a production-ready runtime, and a stable standard are separate milestones; reaching one does not imply another.

## Machine-Readable Contracts and Decision History

- **Schemas:** Hand-written JSON Schema (Draft 2020-12) definitions live in [../../schemas/](../../schemas/). Implementations derive their types from the schemas, never the reverse.
- **Conformance Fixtures:** Language-independent JSON test suites (`normative` and `reference-transcript` families) live in [../../conformance/](../../conformance/).
- **Decision History:** Rationale, context, and rejected alternatives for every architectural choice are recorded in [../decisions.md](../decisions.md) (historical full ADR texts are preserved at Git tag `archive/adr-era`).
