# Architecture Decisions

Append-only decision log for ATA.

> [!NOTE]
> Historical full-length ADR files (`001`–`029`) are preserved in the Git tag `archive/adr-era`.
> Future architectural proposals are discussed in GitHub Issues (`type:arch`) and recorded here once accepted.

## Index

| ID | Decision | Status | Spec |
| --- | --- | --- | --- |
| [ADR-001](#adr-001) | Scope: a standard for code migration | Accepted | [architecture.md](spec/architecture.md) |
| [ADR-002](#adr-002) | Transport: tool commands, driver JSON-RPC and MCP | Accepted | [architecture.md](spec/architecture.md), [tool-protocol.md](spec/tool-protocol.md) |
| [ADR-003](#adr-003) | Roles are separate; packaging is free | Superseded by ADR-025 | [tool-protocol.md](spec/tool-protocol.md) |
| [ADR-004](#adr-004) | Eight core types plus tagged extensions | Accepted | [data-model.md](spec/data-model.md) |
| [ADR-005](#adr-005) | Observations store what happened, not native representation | Accepted | [data-model.md](spec/data-model.md) |
| [ADR-006](#adr-006) | Authoritative comparison in the kernel, execution outside it | Accepted | [architecture.md](spec/architecture.md), [verification.md](spec/verification.md) |
| [ADR-007](#adr-007) | Only the kernel writes state | Accepted | [architecture.md](spec/architecture.md) |
| [ADR-008](#adr-008) | `verified` only through the gate | Accepted | [architecture.md](spec/architecture.md), [verification.md](spec/verification.md) |
| [ADR-009](#adr-009) | The caller drives the loop; one API | Accepted | [architecture.md](spec/architecture.md) |
| [ADR-010](#adr-010) | Workflows are clients outside the kernel | Accepted | [architecture.md](spec/architecture.md) |
| [ADR-011](#adr-011) | State lives as files in the repository | Accepted | [architecture.md](spec/architecture.md), [state-and-trust.md](spec/state-and-trust.md) |
| [ADR-012](#adr-012) | Keep the kernel small and extract interfaces when needed | Accepted | [architecture.md](spec/architecture.md) |
| [ADR-013](#adr-013) | Kernel in Rust; spec first; hand-written JSON Schema | Accepted | [architecture.md](spec/architecture.md) |
| [ADR-014](#adr-014) | Pair-specific knowledge lives in optional hint packs | Superseded by ADR-025 | [tool-protocol.md](spec/tool-protocol.md) |
| [ADR-015](#adr-015) | Canonical value encoding in JSON | Accepted | [data-model.md](spec/data-model.md) |
| [ADR-016](#adr-016) | Scenarios, observations and pool provenance | Accepted | [data-model.md](spec/data-model.md) |
| [ADR-017](#adr-017) | Optional neutral interface description | Withdrawn (#127, #169) | [data-model.md](spec/data-model.md) |
| [ADR-018](#adr-018) | Tool manifests, operations and driver protocol | Accepted | [tool-protocol.md](spec/tool-protocol.md) |
| [ADR-019](#adr-019) | Repository state and decision trust | Accepted | [state-and-trust.md](spec/state-and-trust.md), [tool-protocol.md](spec/tool-protocol.md) |
| [ADR-020](#adr-020) | Compare observations under a migration contract | Accepted | [verification.md](spec/verification.md) |
| [ADR-021](#adr-021) | Verification gate over bound evidence | Accepted | [verification.md](spec/verification.md) |
| [ADR-022](#adr-022) | One kernel API | Accepted | [verification.md](spec/verification.md) |
| [ADR-023](#adr-023) | Product scope: verification authority plus reusable migration infrastructure | Accepted | [architecture.md](spec/architecture.md) |
| [ADR-024](#adr-024) | Common migration infrastructure and closed verification kernel | Accepted | [architecture.md](spec/architecture.md) |
| [ADR-025](#adr-025) | Tool protocol, configuration and session scope | Accepted | [tool-protocol.md](spec/tool-protocol.md) |
| [ADR-026](#adr-026) | Cooperative scenario management | Accepted | [verification.md](spec/verification.md) |
| [ADR-027](#adr-027) | Migration contract | Accepted | [data-model.md](spec/data-model.md) |
| [ADR-028](#adr-028) | Agent context envelope | Withdrawn | [tool-protocol.md](spec/tool-protocol.md) |
| [ADR-029](#adr-029) | Gate policy, evidence items and held-out partition | Accepted | [verification.md](spec/verification.md), [tool-protocol.md](spec/tool-protocol.md) |
| [ADR-030](#adr-030) | Sealed fuzzed scenarios | Accepted | [verification.md](spec/verification.md), [state-and-trust.md](spec/state-and-trust.md), [data-model.md](spec/data-model.md) |
| [ADR-031](#adr-031) | Gate without the original, copy scan, and independence facts | Accepted | [verification.md](spec/verification.md), [state-and-trust.md](spec/state-and-trust.md) |
| [ADR-032](#adr-032) | Direction: the agent's toolbox and an independent judge | Accepted | Each step updates the spec |
| [ADR-033](#adr-033) | Programs run in copies of the files the manifest names | Accepted | [tool-protocol.md](spec/tool-protocol.md), [data-model.md](spec/data-model.md) |
| [ADR-034](#adr-034) | Decision modes: no proposal stops the work | Accepted | [state-and-trust.md](spec/state-and-trust.md), [verification.md](spec/verification.md) |
| [ADR-035](#adr-035) | `ata start` and every changed file | Accepted | [data-model.md](spec/data-model.md), [state-and-trust.md](spec/state-and-trust.md), [tool-protocol.md](spec/tool-protocol.md) |

## Decisions

### <a id="adr-001"></a>ADR-001: Scope: a standard for code migration
- **Status:** Accepted (revised 2026-12-06)
- **Spec:** [architecture.md](spec/architecture.md)

ATA standardizes cross-technology code migration and verification against a user-approved contract rather than acting as a general tool-to-agent protocol. Keeping the scope narrow enables shared domain concepts (units, recordings, verification) that a general protocol like MCP cannot define.

### <a id="adr-002"></a>ADR-002: Transport: tool commands, driver JSON-RPC and MCP
- **Status:** Accepted (revised 2026-12-06, 2026-12-27)
- **Spec:** [architecture.md](spec/architecture.md), [tool-protocol.md](spec/tool-protocol.md)

Tool operations exchange JSON over stdin/stdout, the engine uses JSON-RPC for persistent driver sessions, and MCP serves as the agent-facing front-end. Reusing stdin/stdout, JSON-RPC, and MCP avoids inventing a new transport layer or requiring an RPC server or SDK for one-shot commands.

Revised 2026-12-27 ([#180](https://github.com/ersn-dev/ata-protocol/issues/180)): MCP stays, with seven tools that each do what a daily command does and answer with its `--json` object, always as on the agent channel: `ata_status`, `ata_start`, `ata_diff`, `ata_add`, `ata_final`, `ata_inputs` and `ata_propose`. The last one lets an agent that reaches ATA only through MCP propose a contract or a removal of inputs; nothing over MCP decides. Rejects the former catalog of one tool for each kernel operation, which gave MCP clients other steps to learn than the CLI has.

### <a id="adr-003"></a>ADR-003: Roles are separate; packaging is free
- **Status:** Superseded by ADR-025
- **Spec:** [tool-protocol.md](spec/tool-protocol.md)

Originally separated source, target, and bridge roles as the integration unit to preserve N+M packaging rather than N×M pair packages. Superseded by [ADR-025](#adr-025) because separate roles in one process provided no trust boundary and forced target-blind source analysis.

### <a id="adr-004"></a>ADR-004: Eight core types plus tagged extensions
- **Status:** Accepted
- **Spec:** [data-model.md](spec/data-model.md)

Values are `null`, `bool`, `int`, `float`, `string`, `bytes`, `list`, and `map`, plus `$x-<name>` tagged extensions whose valid payloads the kernel preserves without knowing their native meaning. Rejects lossy simplifications like a single "number" type so distinctions such as `3` vs `3.0` are never erased.

### <a id="adr-005"></a>ADR-005: Observations store what happened, not native representation
- **Status:** Accepted (revised 2026-12-06, 2026-12-28)
- **Spec:** [data-model.md](spec/data-model.md)

Observations store canonical values while native representation constraints (integer widths, float precision, pointer/length pairs) stay with the tool or in an optional IDL. Keeping representation details out of observations keeps recorded evidence portable across targets.

Revised 2026-12-28 ([#127](https://github.com/ersn-dev/ata-protocol/issues/127), [#169](https://github.com/ersn-dev/ata-protocol/issues/169)): ATA no longer defines an IDL ([ADR-017](#adr-017) is withdrawn); native representation constraints stay with the tool.

### <a id="adr-006"></a>ADR-006: Authoritative comparison in the kernel, execution outside it
- **Status:** Accepted (revised 2026-12-06)
- **Spec:** [architecture.md](spec/architecture.md), [verification.md](spec/verification.md)

Recording and replay execute outside the kernel and emit canonical observations, while the kernel alone performs authoritative comparison and comparison-time normalization. Rejects letting either side judge equality itself so one consistent rule governs all technologies and execution shapes.

### <a id="adr-007"></a>ADR-007: Only the kernel writes state
- **Status:** Accepted
- **Spec:** [architecture.md](spec/architecture.md)

Migration state is written exclusively by the kernel through its API rather than letting agents edit state files directly. A single writer prevents inconsistent state and unauthenticated edits.

### <a id="adr-008"></a>ADR-008: `verified` only through the gate
- **Status:** Accepted
- **Spec:** [architecture.md](spec/architecture.md), [verification.md](spec/verification.md)

A unit becomes `verified` solely through the kernel gate event rather than trusting an agent's "done" claim, backing the claim of a proven migration with checked evidence.

### <a id="adr-009"></a>ADR-009: The caller drives the loop; one API
- **Status:** Accepted (revised 2026-12-06, 2026-12-23)
- **Spec:** [architecture.md](spec/architecture.md)

In the automatic workflow, the orchestrator drives the outer loop and invokes the agent only for porting, while interactive mode exposes the same steps as MCP tools over one kernel API. Keeping outer-loop orchestration out of the agent improves harness independence, token efficiency, and reproducibility without building a second system.

Revised 2026-12-23 ([#159](https://github.com/ersn-dev/ata-protocol/issues/159)): ATA ships no orchestrator. The coding agent runs the whole loop itself, through `ata-mcp` or the `ata` CLI, because ATA is a toolbox the agent drives ([#158](https://github.com/ersn-dev/ata-protocol/issues/158)). `ata migrate` and its retry loop are removed, and nothing replaces them. The one-API half of the decision stands: every caller, custom workflows included, uses the same kernel API, and none gains verification or approval authority. Formerly titled "Outer loop: orchestrator; inner loop: agent; one API". Rejects keeping a second, ATA-driven loop beside the agent's own.

### <a id="adr-010"></a>ADR-010: Workflows are clients outside the kernel
- **Status:** Accepted (revised 2026-12-23)
- **Spec:** [architecture.md](spec/architecture.md)

The shipped orchestrator and custom workflows sit outside the kernel and call only its public API rather than being embedded inside it. This proves that verification and approval invariants are enforced at the API boundary, not by a privileged caller.

Revised 2026-12-23 ([#159](https://github.com/ersn-dev/ata-protocol/issues/159)): the shipped orchestrator is removed ([ADR-009](#adr-009)). The rule covers every remaining caller: the `ata` CLI, `ata-mcp` and custom workflows sit outside the kernel and call only its public API. The agent-restricted handle that only the orchestrator used (`Runtime::into_api`) is removed too; `ata-mcp` reaches the kernel through `AgentRuntime`, which enforces the same review guards. Formerly titled "The orchestrator is a client outside the kernel".

### <a id="adr-011"></a>ADR-011: State lives as files in the repository
- **Status:** Accepted
- **Spec:** [architecture.md](spec/architecture.md), [state-and-trust.md](spec/state-and-trust.md)

Migration state lives as files inside the migrated repository rather than in a private kernel database so evidence and decisions are versioned by Git and reviewable in pull requests.

### <a id="adr-012"></a>ADR-012: Keep the kernel small and extract interfaces when needed
- **Status:** Accepted (revised 2026-12-06)
- **Spec:** [architecture.md](spec/architecture.md)

Follows the verification boundary while keeping shared capabilities reusable without forcing every internal boundary into a separately deployed extension or public interface from day one. Implementations can start simple without requiring users to learn an extension system for ordinary work.

### <a id="adr-013"></a>ADR-013: Kernel in Rust; spec first; hand-written JSON Schema
- **Status:** Accepted
- **Spec:** [architecture.md](spec/architecture.md)

The reference kernel is written in Rust (chosen over Go) for strict compiler checks on agent-written code, while schemas are hand-written JSON Schema and conformance suites are language-independent JSON fixtures. Writing schemas by hand prevents Rust implementation details from leaking into the open standard.

### <a id="adr-014"></a>ADR-014: Pair-specific knowledge lives in optional hint packs
- **Status:** Superseded by ADR-025
- **Spec:** [tool-protocol.md](spec/tool-protocol.md)

Originally isolated language-pair idioms in optional hint packs rather than coupling plugins to one another. Superseded by [ADR-025](#adr-025), which replaces hint packs with the tool `context` operation and envelope contributions.

### <a id="adr-015"></a>ADR-015: Canonical value encoding in JSON
- **Status:** Accepted (revised 2026-12-06, 2026-12-07)
- **Spec:** [data-model.md](spec/data-model.md)

Encodes values with tagged JSON objects (never plain data objects), RFC 8785 canonical serialization, safe-integer bounds outside value positions, and a 1024-level nesting floor so any mainstream JSON parser reads values losslessly and equal documents hash identically. Rejects plain JSON floats, `$num`/`$bigint`, plain-object maps, `$object` escaping, and rejecting non-canonical inputs at hash boundaries; trade-offs include larger float-heavy traces and leaving tolerant comparators for a later decision.

### <a id="adr-016"></a>ADR-016: Scenarios, observations and pool provenance
- **Status:** Accepted (revised 2026-12-07, 2026-12-11, 2026-12-13, 2026-12-27, 2026-12-29)
- **Spec:** [data-model.md](spec/data-model.md)

Defines scenarios (`urn:ata-protocol:schema:scenario:0`), point declarations (`after_step` plus declared components `result`, `args_after`, `stdout`, `x-*`), point observations, and pool provenance, with content-addressed `scenario_id` (`body` digest) and `(scenario_id, point)` pairing. Rejects one-row-per-call traces, arrival-order pairing, and embedded expected results or partition labels so multi-step and single-call scenarios share one verification model without producer steering.

Revised 2026-12-11 ([#86](https://github.com/ersn-dev/ata-protocol/issues/86), [#87](https://github.com/ersn-dev/ata-protocol/issues/87)): defines the normative function-call observation profile (`data-model.md` §2.6) so drivers in any language can be implemented from the specification alone. `result.error.kind` defaults to language-neutral `"error"` while keeping `x-<name>` available for tool- or profile-configured distinctions (retiring `x-python-<hex>`), and `result.error.native` holds the readable runtime error type name. `x-kwargs-after` remains an optional extension component for languages with keyword arguments, and the standard profile defines no omitted-argument sentinel (keeping `$x-rust-anything-undefined` and trailing-argument binding in the `rust-anything` archive import profile). Unrunnable inputs and crashes become call-wide JSON-RPC errors or scenario `failures`, never `result.error`.

Revised 2026-12-13 ([#38](https://github.com/ersn-dev/ata-protocol/issues/38)): `stderr` (`$bytes`), `exit_code` (`int`) and `files` (a `$map` from declared relative path to `$bytes`) become standard observation components next to `stdout`, and the normative command observation profile (`data-model.md` §2.7) defines how a driver runs a program per step: `run` steps whose input is `args` with optional `stdin` and `env`; the program, its environment, declared output files and a per-step timeout as driver slots; each scenario in a fresh run directory shared by its steps; an environment holding only the configured and step variables; a declared file that does not exist omitted from `files`; and a timeout or a program ended without an exit status as a scenario failure. The shipped command driver depends on these names, so they are first-class rather than `x-`. Rejects an `x-` prefix (a key the shipped workflow depends on cannot stay experimental), reporting the exit status inside `result` (a process exit is neither a return value nor a raised error, and `result` would need a second meaning), inheriting the driver's environment (observations would depend on the machine), a declared working directory (scenarios would share and leak state through it), and a `null` entry for a missing file (it would add a second value type to `files`).

Revised 2026-12-27 ([#177](https://github.com/ersn-dev/ata-protocol/issues/177)): provenance is optional on pool entries, and a pool refuses a repeated `scenario_id` instead of merging the entries. Authors give scenario bodies to `ata start --inputs` or `ata add`, which compute the ids, so `ata scenarios encode` is removed ([#180](https://github.com/ersn-dev/ata-protocol/issues/180)). Rejects requiring provenance: 11 of the 12 pools in this repository had none, and ATA's own pool writer added none.

Revised 2026-12-29 ([#161](https://github.com/ersn-dev/ata-protocol/issues/161)): the HTTP driver observes files as the command driver does, with `files` and `changed_files` ([data-model.md](spec/data-model.md) §2.8). A service often keeps its result in a file, so the response alone let a wrong write pass. It is opt-in by `run_files`, so a manifest without it observes what it did before. A JSON file with an object or array at the top is compared as a value, so that a contract rule can name one field that changes on every run. The command driver still gives `$bytes`. Rejects decoding every JSON file, because a file holding `null` would look like a deletion.

### <a id="adr-017"></a>ADR-017: Optional neutral interface description
- **Status:** Withdrawn (#127, #169)
- **Spec:** [data-model.md](spec/data-model.md)

Defines an optional canonical JSON IDL (`urn:ata-protocol:schema:idl:0`) for function parameter/return types and representation constraints, while keeping discovery, execution, and verification functional without an IDL. Rejects mandatory IDLs, trace-inferred signatures, and embedding representation widths in scenario values so non-function domains stay supported and signature metadata stays outside verification authority.

Revised 2026-12-28 ([#127](https://github.com/ersn-dev/ata-protocol/issues/127), [#169](https://github.com/ersn-dev/ata-protocol/issues/169)): withdrawn. The IDL format, its schema, reader and vectors are removed: nothing but its own tests used it, and tools can bind their own interface files as ordinary artifacts.

### <a id="adr-018"></a>ADR-018: Tool manifests, operations and driver protocol
- **Status:** Accepted (revised 2026-12-07, 2026-12-13, 2026-12-27)
- **Spec:** [tool-protocol.md](spec/tool-protocol.md)

Standardizes `ata-tool.json` manifests, stdin/stdout operations (`discover`, `prepare`, optional `context`/`diagnose`/`plan`/`switch`), the Scenario Engine request/reply protocol, JSON-RPC 2.0 NDJSON drivers (`batch` and `sequence`), portable relative paths, and digest bindings over manifests, files, lock files, and `port_artifact`. Trade-off: bindings establish declared inputs without proving that an unconfined engine executed every call honestly without hidden retries.

Revised 2026-12-13 ([#99](https://github.com/ersn-dev/ata-protocol/issues/99)): the runner is the host's built-in loop and is not replaceable. The experimental runner replacement (`components.x-runners`/`components.x-runner`), its `urn:ata-protocol:schema:runner-request:0` request and the forwarded `x-driver-initialize` negotiation are removed, and a baseline no longer binds a runner identity. The built-in runner sends each scenario to the driver exactly once by construction; a retry inside a driver is a documented gap, and the trust limits name an unconfined runner or driver. A tool-supplied runner added no attack power beyond a driver (skipping, fabrication, hidden retries and copying the baseline are all available to a driver), while it made driver negotiation optional and bypassed the host's sequence checks, and no concrete use case needed it. Robustness needs (per-scenario deadlines, batch limits, parallel sessions) belong in the built-in runner. Rejects keeping runner replacement behind a mandatory attempt log or per-scenario receipts: both are self-report by the code they would check, and only confinement covers runners and drivers alike. The optional tool `plan` operation (`operations.plan`) is removed in the same change: `ata` and `ata-mcp` never called it, it had no kernel effect, and only a prototype fixture declared it. Scenario planning stays kernel-owned ([ADR-026](#adr-026)); a tool-supplied plan can return with a concrete use case, and `context` remains the way a tool adds hints for the agent.

Revised 2026-12-27 ([#180](https://github.com/ersn-dev/ata-protocol/issues/180), [#177](https://github.com/ersn-dev/ata-protocol/issues/177)): the `context` operation is removed. What a tool wants the agent to know goes into the manifest's `note`, and a manifest that still declares `context` is refused with a message that says so. `ata` lists each checker of the target with name, version and digest, which a gate policy needs. The default `discover` reads the session's manifest under any file name. The manifest schema takes `x-` members wherever the reader does and refuses an empty `sources` of a target. A checker's default `target-artifact` binding is left out when `prepare` names no target artifact.

### <a id="adr-019"></a>ADR-019: Repository state and decision trust
- **Status:** Accepted (revised 2026-12-07, 2026-12-11, 2026-12-13, 2026-12-14, 2026-12-15, 2026-12-16, 2026-12-25, 2026-12-26, 2026-12-27, 2026-12-28)
- **Spec:** [state-and-trust.md](spec/state-and-trust.md), [tool-protocol.md](spec/tool-protocol.md)

Stores immutable canonical objects in `.ata/objects/` and a single HMAC-chained `.ata/log.jsonl` bound to an external local key, session digest, and durable head, requiring explicit user authorization for recovery and fresh baseline approval afterward. Rejects separate logs, in-place baseline replacement, treating recovery as approval, and committed keys; assumes local key/pin isolation when threat guarantees matter.

Revised 2026-12-11 ([#37](https://github.com/ersn-dev/ata-protocol/issues/37)): a baseline binds an explicit list of original-side inputs: the original driver entry, its files and declared inputs including lock files, original-side extension bindings, the selected engine, and the scenario pool. The canonical manifest and every `files`/`lock_files` entry bind port evidence only, so port-side edits and additional targets leave baselines valid. Session side IDs are opaque `{tool, side}` bindings, and a session pins one target. Rejects hashing a normalized source-only projection of the manifest (needs its own normalization rules and shifts when unrelated members move), and a `session:1` rename or multi-target session (a schema migration with no behavior it enables).

Revised 2026-12-13 ([#99](https://github.com/ersn-dev/ata-protocol/issues/99)): hidden arm confidentiality is stated for what it is today. It holds for agent-facing results (MCP, agent context, `ata port`), not against tool processes: without execution isolation, drivers, operations and checkers run as the kernel's OS user and can read the recorded baseline in `.ata/objects`, the local key directory and, for a checker receiving the selection, the hidden arm. The reference host reports `execution_isolation: false` in every gate evidence; isolation is open work.

Revised 2026-12-14 ([#107](https://github.com/ersn-dev/ata-protocol/issues/107)): `session.json` becomes `{schema, project_id, tool, target, workspace}`, changed in place under `session:1` before the first release. This reverses the #37 rejection of a session schema change: a tool that covers several targets needs the session to say which one, and a target name the tool declares replaces opaque side IDs that tools already read as the target language. A session still pins exactly one target. Baseline identity is unchanged: it binds only original-side inputs, which all sit at the manifest's top level ([ADR-025](#adr-025)), so the sessions of one tool's targets record the same baseline digest from the same original inputs. Target evidence no longer binds the manifest sections and bindings of the targets a session did not select.

Revised 2026-12-15 ([#120](https://github.com/ersn-dev/ata-protocol/issues/120)): extends `session:1` with mutually exclusive `tool` vs `manifest`, optional `source` (`--source S`), and `snapshot` boolean (default `true`; `false` under `--no-snapshot`). `.ata/objects/` also stores content-addressed raw tool snapshot blobs and the canonical `urn:ata-protocol:schema:tool-snapshot:0` descriptor, committed by a signed `snapshot` event in `.ata/log.jsonl` (replaced only via local user `ata snapshot`). `discover` and `record` events carry per-unit `source` (baselines record `source` so a changed source makes a baseline stale), and derived status adds `not-supported` for units excluded by `session.target` or `session.source` ([ADR-025](#adr-025)).

Revised 2026-12-16 ([#80](https://github.com/ersn-dev/ata-protocol/issues/80)): adds path-independent enrollment lookup by `session.project_id` when an explicit authority directory is supplied via `--authority <dir>` or `ATA_AUTHORITY_DIR` (default local enrollment without an explicit authority directory stays bound to `canonical_root`), strips `ATA_AUTHORITY_DIR` and `XDG_DATA_HOME` from child driver, operation, and checker environments, adds the signed `reproduce` log event (`unit`, `baseline_digest`, `original_revision`, optional `fingerprints_digest`, `original_observations_digest`, `at`), and updates the §8 threat table with `--env local` / `--env separate`, copy scan, explicit out-of-scope boundaries, and CI spent-pool persistence ([ADR-031](#adr-031)).

Revised 2026-12-25 ([#162](https://github.com/ersn-dev/ata-protocol/issues/162)): anyone, including an agent, may add inputs without approval, because that only makes verification stricter. This reverses the rule that every later baseline publication needs approval, even with identical content. A recording that changes nothing now publishes nothing. One that only adds inputs extends the baseline: `record` entries gain `extends`, and earlier records are copied, not recorded again. Approval is still needed to remove an input or to replace a recorded result or the original itself, but the work never waits for it.

- **No interruption:** the old baseline stays in force until the user decides. Deleting an input from a pool file has no effect. A removal is a `remove-inputs` proposal that waits with the others while the input keeps counting. A changed original is reported with the advice to restore it; only the gate cannot pass meanwhile.
- **Added inputs live in the baseline:** it already holds every scenario body, so adding needs no new tool snapshot, no write to a tool's pool file, and does not make the gates of other units stale.
- **Reading stays cheap:** the kernel checks an addition in full before it signs it, and the entry lists the `added` ids. Reading state then needs only the active set and its root, not every set in between, which would make each addition slower than the last.
- **Lost objects:** a unit whose stored baseline is missing or damaged can be replaced with approval instead of staying locked. The review says what is lost, because otherwise deleting a file could hide that a failing input was dropped.
- **Root:** revealed batches, unspent sealed scenarios and the hidden partition are bound to the baseline the additions started from, not to the latest digest. They carry over without being copied, and an interrupted addition cannot lose them. The review of a replacement, which sets a new root, lists the revealed inputs that would be lost.
- **Hidden partition:** added inputs are never eligible, the first ones of a unit that started without inputs included, so adding never draws again, never makes a hidden input visible, and never lets an agent choose what is hidden.
- **Contract selectors:** an exact scenario selector may also name a revealed input. It cannot be removed, so without this only a rule for every input could cover it.
- **Original revision:** it no longer covers the scenario pool, which the baseline lists itself. Baselines recorded before this change are stale once and must be recorded and approved again. Changed in place before the first release.
- **Unstable inputs:** every input, in a first recording too, runs twice on the original and is refused when the results differ, because it would fail every later gate and only the user could remove it.

Rejects accepting removals or changed results on their own (an agent could delete the input it fails), a snapshot replacement that only grows pool files (a second way to store what the baseline holds, with its own rules), recording everything again on each addition (slow, and one unstable earlier result would block adding), copying revealed and sealed scenarios to each new digest (an interruption could lose them), dropping the approval when the original changed but every recorded result is the same (inputs nobody recorded may behave differently), and lowering `hidden_count` when too few inputs are eligible (only the user loosens a policy).

Revised 2026-12-26 ([#182](https://github.com/ersn-dev/ata-protocol/issues/182)): an undecided proposal no longer stops the agent, whatever it asks for, and the user can decide in advance with a decision mode. The log gains the `mode` event, and an `approve` made under a mode names it ([ADR-034](#adr-034)). A recording passes over an input that an undecided contract declares a new requirement, instead of refusing the whole request. This narrows the rejection of accepting removals and changed results on their own: they are accepted only when the user has set `skip`, and every report lists them.

Revised 2026-12-27 ([#180](https://github.com/ersn-dev/ata-protocol/issues/180)):

- **Working files may be shown:** `ata` and the final report may read `.ata/work/`, always labelled as a working record. Before, no status read it. It is still never evidence.
- **Tool-use log:** `.ata/work/tools.jsonl` gets one unsigned line for each finished command of the daily work, so that the final report can say what was used and what came after a failed check. It says itself that it is not protected.
- **Terminal only:** `ata snapshot` now needs a terminal, as `ata decide` and `ata recover` do, and so does the new `ata --show-hidden`. The daily commands answer as on the agent channel for everyone.
- **First recording after a recovery:** `ata start --inputs FILE` stages it from the given inputs, and the user decides. The pool file of a generated migration is empty, so before there was no way on after `ata recover`.

Rejects a signed log event for each use of a tool: it would take the lock and grow the committed history with every call, and would only prove that ATA was called. Also rejects the terminal check on every replacement of a snapshot, because an agent may run `ata start --again` for a generated manifest; and filling the pool file after a recovery, because that changes the tool snapshot.

Revised 2026-12-27 ([#177](https://github.com/ersn-dev/ata-protocol/issues/177)): the `hidden_count` in effect is part of what the hidden partition is bound to. Before, a tool default that changed with a new snapshot left a stored partition of the wrong size, and the gate stopped with a state error.

Revised 2026-12-28 ([#180](https://github.com/ersn-dev/ata-protocol/issues/180)):

- **No unseen tool after a recovery:** nothing runs from a pinned copy that the trusted history does not name. Before, a rewritten `snapshot` event in the untrusted part of the log decided what ran, with only a warning. `ata recover` already needs a terminal and a typed word, so it now shows the copy and where it differs from the files in the project, and the confirmation pins it again. A copy that is not confirmed, missing or damaged is replaced with `ata snapshot`.
- **Given inputs after a recovery stay visible:** a `record` entry may have `approval` together with `extends: null` and `added`, so that the log says that somebody gave the inputs. Before, they counted as eligible for the hidden partition. Older logs stay valid.

Rejects a warning alone, because the other program has run by the time a person reads it; pinning the live files on every recovery, because an agent can have changed them and they can differ from what the person pinned; and marking the proposal instead of the `record` entry, because readers take what is eligible from the `record` entries only.

### <a id="adr-020"></a>ADR-020: Compare observations under a migration contract
- **Status:** Accepted (revised 2026-12-07, 2026-12-11, 2026-12-15, 2026-12-16, 2026-12-26, 2026-12-27, 2026-12-29)
- **Spec:** [verification.md](spec/verification.md)

Pairs observations by `(scenario_id, point)` and compares canonical values by type without coercion (ignoring `native` notes; honoring contract `key_order` and `messages`) under strict `preserve` default or approved `<point>:<path>` rules. Rejects comparing raw serialized JSON, letting codecs/verifiers self-grade, or replacing baselines with expectations; trade-off: extension values compare strictly by canonical payload without tolerant equivalence.

Revised 2026-12-11 ([#86](https://github.com/ersn-dev/ata-protocol/issues/86)): adds optional `compare.error_native` (defaulting to `true`, matching `key_order` and `messages`) and the `.result.error.native` selector to `contract:1`. Same-language ports compare readable runtime error names by default without coupling the kernel to any language's exception taxonomy, while cross-language ports can relax `error_native: false` or permit individual differences through the user-approved contract. Value-level `native` notes remain ignored and unaddressable.

Revised 2026-12-15 ([#95](https://github.com/ersn-dev/ata-protocol/issues/95)): adds optional per-combination tool comparison settings at `targets.<R>.sources.<S>.compare` (same shape as `contract:1`'s `compare`). Precedence is: approved unit contract > tool combination `compare` > all-exact default (`key_order: true`, `messages: true`, `error_native: true`). Because the user selects the installed tool, its combination comparison applies without a separate `init` acceptance step and is bound in target evidence via the session's manifest view (`manifest`). `ata init` prints the combination comparison in plain words, the verdict names the comparison in force, its source, and how many errors were checked by kind only, and the gate report summarizes error mismatches by tier (`error-kind`, `native`, `message`) noting message-only failures.

Revised 2026-12-15 ([#120](https://github.com/ersn-dev/ata-protocol/issues/120)): with multiple sources per manifest ([ADR-025](#adr-025)), combination `compare` resolves per unit via `(unit.source, session.target)` rather than a single manifest-wide source.

Revised 2026-12-16 ([#126](https://github.com/ersn-dev/ata-protocol/issues/126)): adds optional combination-level default `may_differ` rules under `targets.<R>.sources.<S>.may_differ`, mapping rule IDs to scenario-less non-root `<point>:<path>` selectors only (never `excluded`, `must-change`, or `new-requirement`). An approved per-unit `contract:1` overrides the combination's default `compare` and `may_differ` rules; active defaults are printed at `ata init` and reported in gate verdicts and `confidence` outputs.

Revised 2026-12-26 ([#182](https://github.com/ersn-dev/ata-protocol/issues/182)): an outcome that accepts a difference lists it, whichever rule or comparison setting accepted it, and names who accepted it. Before, an `excluded` location, an expectation that replaced the original result and a relaxed setting showed no difference at all ([ADR-034](#adr-034)).

Revised 2026-12-27 ([#177](https://github.com/ersn-dev/ata-protocol/issues/177)): the report has no summary of error mismatches by tier; `ata --final` groups differences by cause. The comparison settings in force are in the answer of the gate, not in the `evidence:1` report. The spec now says that the tool's `may_differ` rules apply without a contract, and that a scenario without a baseline needs at least one `new-requirement`.

Revised 2026-12-29 ([#161](https://github.com/ersn-dev/ata-protocol/issues/161)): adds the category `match-type` to the contract ([ADR-027](#adr-027)), for a value that changes on every run, such as a time or a random id: only its type must agree ([verification.md](spec/verification.md) §3.6). It is a permission and needs approval. When a recording is refused for such values, ATA proposes the rules itself, so nobody has to find the paths ([state-and-trust.md](spec/state-and-trust.md) §5.1). It never proposes a whole output, a whole HTTP status or body, or raw bytes, because a decision mode could accept that at once and then nothing would check the output. Rejects `may-differ` for this, since it does not excuse the original from reproducing its own baseline; excluding the value, since then nothing checks it; and wildcards in selectors, since nothing needs them yet.

### <a id="adr-021"></a>ADR-021: Verification gate over bound evidence
- **Status:** Accepted (revised 2026-12-07, 2026-12-27, 2026-12-29)
- **Spec:** [verification.md](spec/verification.md)

Requires the gate to verify bindings and authority, re-execute reproducible baselines (exempting only approved `out-of-scope` locations), enforce complete port observations, run built-in comparison with nonvacuity, and publish a digest-bound report. Rejects treating tool reports as verdicts, reproducing without `out-of-scope` exceptions, or letting `may-differ` waive baseline reproduction; any change to bound inputs, contract, or policy invalidates prior passes.

Revised 2026-12-27 ([#180](https://github.com/ersn-dev/ata-protocol/issues/180), [#177](https://github.com/ersn-dev/ata-protocol/issues/177)): `ata --final` takes the place of `ata gate`. The spec now says what the code binds: `inputs_digest` covers the unit, the session and the identities of both sides, and every other binding is its own member, checked on its own. The stored plan and target records cover Phase 1; what ran in Phase 2 is in the revealed batch.

Revised 2026-12-29 ([#161](https://github.com/ersn-dev/ata-protocol/issues/161)): approved `match-type` rules relax baseline reproduction and the two runs that keep a sealed input to the type of the value, as `excluded` rules relax them entirely ([verification.md](spec/verification.md) §4.2, §4.3). Without this, a value that changes on every run fails every gate and drops every sealed input. Rejects `may-differ` for this, which keeps holding the original to its baseline; excluding the value, since then nothing checks it; and wildcards in selectors, since nothing needs them yet.

### <a id="adr-022"></a>ADR-022: One kernel API
- **Status:** Accepted (revised 2026-12-27, 2026-12-28)
- **Spec:** [verification.md](spec/verification.md)

Defines one shared kernel API (`record`, `baseline`, `propose`, `proposal`, `decide`, `verify`, `gate`, `status`, `recover`) for all callers, enforcing local-only `decide`/`recover` authority and point-keyed reports without case-level waivers. Rejects direct state writes, client-side gate assembly, and freezing unexercised API endpoints before prototype evidence.

Revised 2026-12-27 ([#180](https://github.com/ersn-dev/ata-protocol/issues/180)): three commands read what the kernel already knows, without running a program. `ata` says where the work stands, `ata inputs` lists the visible inputs, and `ata --show-hidden` shows the user the hidden results of the last gate in a terminal. `ata` has a state of its own, `not-checked`, for a gate that is missing or stale, so that an old pass never reads as `done`. It exits with `0` whenever the status could be read, because it reports and does not judge. Rejects running the comparison again to show hidden results, as `ata compare` did: that takes a full run and can show something else than what the gate saw.

Revised 2026-12-27 ([#180](https://github.com/ersn-dev/ata-protocol/issues/180)): the commands `ata gate`, `ata status`, `ata compare`, `ata show` and `ata scenarios` are removed, without aliases. The kernel operations behind the new commands stay. `ata diff` shows the kernel's diagnostic comparison also for a migration with a hand-written manifest, on the visible recorded inputs only; it runs no sealed input and records no gate. Rejects keeping `ata compare` for those migrations, which would leave two commands for the same question.

Revised 2026-12-28 ([#169](https://github.com/ersn-dev/ata-protocol/issues/169)): unused kernel API surface (`files`, `gate_summary`, and the seven unused `AgentKernelApi` wrapper methods) is removed. `AgentKernelApi` keeps `agent_inputs` and `agent_status`; agent-channel enforcement for all other operations stays on `Kernel::restrict_to_agent()`.

### <a id="adr-023"></a>ADR-023: Product scope: verification authority plus reusable migration infrastructure
- **Status:** Accepted (revised 2026-12-06, 2026-12-07, 2026-12-13, 2026-12-23)
- **Spec:** [architecture.md](spec/architecture.md)

Frames ATA as both an independent verification authority and ready-to-use migration infrastructure over an open standard, rather than a thin protocol layer, verification-only core, or hook-driven framework. Sharing common infrastructure lets false-pass classes discovered on one tool be fixed once for every tool.

Revised 2026-12-13 ([#107](https://github.com/ersn-dev/ata-protocol/issues/107)): purpose. ATA is the middle layer of a code migration. Tools plug in on one side and supply migration knowledge: which units exist, how to build and run each side, and what to suggest for equivalence. Agents connect on the other side, through `ata-mcp` or a launcher, and write the target. ATA owns what neither side may decide: the scenarios and the hidden partition, comparison, approval, the gate, and the evidence; kernel authority never moves to a tool or an agent. A tool turns one or more source runtimes into one or more target runtimes and declares the combinations it supports; *X Anything* names a published tool, and a project tool is the same concept for one project. A session binds one tool and one of its targets; another target is another session. The session and manifest changes this needs are tracked in #107. Rejects a separate plugin concept beside tools, and a separate harness concept beside agents.

Revised 2026-12-23 ([#159](https://github.com/ersn-dev/ata-protocol/issues/159)): agents connect through `ata-mcp` or the `ata` CLI; the launcher is removed ([ADR-009](#adr-009)).

### <a id="adr-024"></a>ADR-024: Common migration infrastructure and closed verification kernel
- **Status:** Accepted (revised 2026-12-06)
- **Spec:** [architecture.md](spec/architecture.md)

Separates ATA into reusable, language-neutral migration infrastructure and a minimal, closed verification kernel that sees only scenario/point IDs, canonical observations, and bound evidence. Rejects putting execution shapes or domain rules into the kernel or turning it into a passive attestation hub so new domains never touch kernel trust logic.

### <a id="adr-025"></a>ADR-025: Tool protocol, configuration and session scope
- **Status:** Accepted (revised 2026-12-06, 2026-12-11, 2026-12-12, 2026-12-13, 2026-12-14, 2026-12-15, 2026-12-16, 2026-12-18, 2026-12-23, 2026-12-27, 2026-12-30)
- **Spec:** [tool-protocol.md](spec/tool-protocol.md)

Makes a manifest-defined tool the logical integration unit with `default`/`refine`/`own` operation modes, per-tool session-scoped composition, and tool-managed ecosystem dependencies, superseding [ADR-003](#adr-003) and [ADR-014](#adr-014). Rejects target-blind role splits, language-specific SDKs, an ATA package manager, and a universal hook system; trade-off: session scope separates configuration, not security privileges.

Revised 2026-12-11 ([#87](https://github.com/ersn-dev/ata-protocol/issues/87)): the parts a tool author composes are the tool, reusable drivers and optional verifiers. `components.generators` is removed (never implemented; scenario production stays open per ADR-026), tool-selected engines move to the experimental `components.x-engines`/`components.x-engine` until a real tool needs one, and a value codec is driver-internal configuration, not a component. Rejects keeping declared-but-refused components, which promise configurability the runtime does not deliver.

Revised 2026-12-11 ([#87](https://github.com/ersn-dev/ata-protocol/issues/87), [#67](https://github.com/ersn-dev/ata-protocol/issues/67)): one term per concept. The non-authoritative comparison run is `compare` (only `gate` makes a unit verified). Verifier components are checkers, which gate policy checks pin. The migration unit is `unit` everywhere, replacing `scope`. The kernel-private partition is hidden, replacing held-out and withheld. Session sides are `original`/`target`, bound as `{tool, side}`. The built-in engine is the runner in prose. CLI `scaffold`/`run` become `files`/`port`, and `ATA_PLUGIN_PATH` becomes `ATA_TOOL_PATH`. `operations.diagnose` and `operations.switch` are removed: `diagnose` received no verify report, so it could add nothing `context` and kernel diffs do not; `switch` would put an unbound mutating action inside the trust boundary. Cutover is a tool-owned step after the gate. Changed schemas move to `:1` (`api`, `session`, `contract`, `baseline`, `policy`, `evidence`), and `verifier-request:0` becomes `checker-request:0`. Rejects renaming observation `components` to `fields`, which would change every `scenario_id`.

Revised 2026-12-12 ([#89](https://github.com/ersn-dev/ata-protocol/issues/89)): every wire name, schema member and flag uses the side terms `original` and `target`: the manifest's target driver is `components.drivers.target`, runner and driver requests carry `side: "target"`, `prepare` designates `target_artifact` (bound as `target-artifact`), gate evidence and agent context name target observations `target`, and a tool failure is `side_failure`. The directory ATA migrates is the project: `--project` selects it for `ata` and `ata-mcp`, and `session.json` pins its `project_id`. Rejects compatibility aliases before the first release, which would keep two names for each concept.

Revised 2026-12-12 ([#89](https://github.com/ersn-dev/ata-protocol/issues/89)), wire and schema names: `agent-context`, `agent-invoke` and `agent-invoke-result` carry `schema: urn:ata-protocol:schema:<name>:<N>` instead of `format`; driver handshakes are `ata-driver-batch/0` and `ata-driver-sequence/0`; member names, error codes and operation names are snake_case, while status, outcome and kind values, binding names and extension keys are kebab-case (`error-kind`, `unknown-key`); `x-original-files` and the contract's `x-scenarios` became `original_files` and `new_requirement_scenarios`; contract category `out-of-scope` is `excluded`; contract and policy `version` is `revision` and the policy `hidden` count is `hidden_count`; every digest-valued member ends in `_digest` (gate `context` is `inputs_digest`); API compare and gate return a `comparison`; `propose` is `propose_contract` (`ata_propose_contract`); `deadline_s` is `deadline_seconds`; proposal IDs are `p-<n>`; `agent_failure` joins the error codes. The schemas gain `manifest:0` and `checker-request:0`, the `manifest:draft-0` alias is gone, and digest patterns share one end anchor.

Revised 2026-12-12 ([#89](https://github.com/ersn-dev/ata-protocol/issues/89)): hygiene pass without wire changes. The attempt-log variable is `ATA_ATTEMPT_LOG` (formerly `ATA_X_ATTEMPT_LOG`); `ATA_MCP` is documented; the unread `ATA_UNIT` and `ATA_TARGET_WORKSPACE` handling is removed, and `ATA_CONTEXT_DELIVERY_LOG` is stripped from the launcher environment and passed only through the launch request's `mcp.env`. The pinned checker identity is `{name, version, digest}` with `version` covered by the digest, and the policy pins `{name, digest}`. CLI and MCP help use "launcher" for the process and "agent" for what it runs, and "agent context" throughout.

Revised 2026-12-13 ([#99](https://github.com/ersn-dev/ata-protocol/issues/99)): `components` holds drivers and checkers only; the experimental `components.x-runners`/`components.x-runner` are removed (see [ADR-018](#adr-018)), and `operations` offers `discover`, `prepare` and optional `context`, without `plan`. The driver `x-attempt-log` flag and the `ATA_ATTEMPT_LOG` attempt log are removed with the runner replacement: on the built-in path no independent party reads the log, so it adds no guarantee. Rejects keeping the attempt log as an optional conformance self-report.

Revised 2026-12-13 ([#75](https://github.com/ersn-dev/ata-protocol/issues/75)): a command whose executable is exactly `ata` is a host command. The host launches the `ata` executable of its own installation, never a `PATH` entry, and its subcommands provide the shipped language-neutral components and the `default` operations, so a tool binds no file for them. Evidence binds the host identity `{version, digest}` (the digest of the launched executable) instead: in the digest of a component run by the host, in target evidence under the reserved binding name `host` when any manifest command names the host, and in a baseline when the original driver does. A host upgrade therefore invalidates only what the host executed. Rejects a host-resolved `{"shipped": …}` reference and resolving `ata` on `PATH`, which would let an unrelated executable stand in for the host.

Revised 2026-12-13 ([#38](https://github.com/ersn-dev/ata-protocol/issues/38)): ATA ships the `default` `discover` and `prepare` as the host commands `ata operation discover` and `ata operation prepare`, so a tool whose units are its scenario pools needs no operation script. `x-scenario-pools` is promoted to the required `scenario_pools` member, and the default `discover` returns its units. Every operation entry may carry `slots`, passed unchanged in each request as for components; the default `prepare` reads an optional `build` argument vector (run in the workspace), the `artifacts` to bind and `target_artifact` from them, and `prepare` may now return no artifacts for a target executed in place. The build executable must be a bare `PATH` name, not a path, so the default command never runs a workspace or unbound file as the build program; a tool needing more uses `own` or `refine`. The default `discover` accepts every target. The reference CLI adds `ata scenarios encode`, which turns one scenario body per line into a canonical pool with computed `scenario_id`s and refuses repeats instead of dropping them. Rejects a dedicated build member or per-unit artifact templates (new vocabulary that `slots` already carries, and per-unit variation is what `own` and `refine` are for), and passing the build step as command-line arguments, whose path arguments would have to name bound files.
Revised 2026-12-13 ([#38](https://github.com/ersn-dev/ata-protocol/issues/38)): the reference host ships the generic command driver (`data-model.md` §2.7) as the host command `["ata", "driver", "command"]`, so an ad-hoc manifest runs a program on either side without copying or binding a driver file; its evidence binds the host identity. The driver reports name `command` and version `0.1.0`, negotiates `ata-driver-batch/0` or `ata-driver-sequence/0` as the manifest's `execution` declares, and needs no project or session. Shipped drivers are `ata driver <name>` subcommands. A `{"path": …}` program element names a file under the driver's `root`; a string element is always passed verbatim, so no argument is reinterpreted as a path by its spelling. Rejects reporting the host version as the driver version (every release would force a manifest edit, while the host identity already binds the release).
Revised 2026-12-13 ([#75](https://github.com/ersn-dev/ata-protocol/issues/75)): a `command` argv element may be a binding reference instead of a path: `{"file": "<key>"}` names a file the command's component binds (an operation may name any `files` key), and `{"artifact": "<key>"}` names one of the target driver's input artifacts, which the host launches directly. One mechanism and one digest rule: a reference enters the declared entry by key, and the bytes it names are bound by that binding (`file.<key>`, or `prepared.<key>`, already in the target revision), so moving a file with identical bytes keeps baselines and checker pins valid. Open questions resolved conservatively: the artifact digest enters the target revision only as `prepared.<key>` (no new role); the host hashes it with the target revision before launch and refuses a change during collection, as for every binding; on Windows the launched artifact must end in `.exe` or `.com`, so `prepare` returns the platform's suffix and the manifest names only the key; only the target driver may reference an artifact, because originals are recorded from source and a checker's pinned identity would not cover an executable the session builds. Migration: path strings keep working unchanged, and baselines, target evidence and checker pins recorded with path spellings stay valid until the entry changes; switching an entry from a path to a reference changes it once, like any entry edit, and requires a new baseline (original driver) or policy revision (checker). Bound paths may pass through symbolic links: the host resolves the manifest path lexically and hashes the bytes the link resolves to, so a symlinked component binds like a copy. Reproducible artifacts stay the tool's concern (`tools/textkit-go` builds with `-trimpath -buildvcs=false` and a pinned Go environment); toolchain identity is decided in [#72](https://github.com/ersn-dev/ata-protocol/issues/72). Rejects a reserved artifact role for the launched executable (the earlier `port-artifact` idea), since `prepared.<key>` and `target-artifact` already bind it, and a second process for compiled targets, which a launched artifact makes unnecessary.

Revised 2026-12-13 ([#113](https://github.com/ersn-dev/ata-protocol/issues/113)): the reference workflow command is `ata migrate`, not `ata port`, and a launcher invocation is one migration attempt. `run` became `port` in #87 while "port" also named the target side; #89 removed that meaning, so `port` was the only place the project did not say migration, and it collided with network ports in the HTTP drivers. The orchestrator API follows (`MigrationReport`, `MigrationError`, `migrate_unit`, `migrate_all`). Rejects `run`, which does not say what runs, and a `port` alias before the first release.

Revised 2026-12-13 ([#113](https://github.com/ersn-dev/ata-protocol/issues/113)): agent guidance ships as command help, MCP `instructions` and `docs/agents.md`. The rules for the agent that writes the target have one source (`ata_runtime::launcher::AGENT_RULES`): `ata migrate` sends them in the launch `instruction`, `ata-mcp` sends them as its `initialize` `instructions`, so a client connected without `ata migrate` receives them too, and `docs/agents.md` repeats them verbatim. Harness and tool guidance lives only in command help and `docs/agents.md`, never in MCP, which serves the agent the harness measures; tool-specific guidance stays with the tool's `context` operation. Rejects an `ata guide` command, which would add vocabulary and a second copy of the rules.

Revised 2026-12-14 ([#107](https://github.com/ersn-dev/ata-protocol/issues/107)): a session binds one tool and one of the targets it declares. The manifest splits along the line the baseline already draws ([ADR-019](#adr-019)). The top level holds what does not depend on the target: `discover`, `context`, `sources`, `original_files`, `scenario_pools`, and the shared `files` and `lock_files`. `sources` maps each source name, chosen by the tool, to that source's section, which holds its `driver`; `components` is removed. In this revision a manifest declares exactly one source, whose driver records every unit. `targets` maps each target name, chosen by the tool, to that target's `prepare`, `driver`, optional `checkers`, and its own `files` and `lock_files`; a manifest declares at least one target. A target section references its own and the top-level bindings, never another target's; its binding keys must not repeat a top-level key, and no member appears at both levels, so nothing is inherited or overridden. Two targets share a file by binding it at the top level. An identical driver or checker entry is repeated in each section; over the same files it has the same identity digest, so a checker pinned in one target's session is the same checker in another's. `ata init --tool T [--target R] --workspace W` pins `{tool, target}`: `--target` is required only when the manifest declares more than one target, and an undeclared target is refused at `init` instead of by `discover`. Target names belong to the tool: operations receive `session.target` and may branch on it, while ATA only checks that the name is declared. Removed: `session.original`, the `{tool, side}` bindings, and binding a different tool per side; the agent context names `tool` and `target` instead of `sides`. Target evidence binds the manifest with `targets` reduced to the selected entry, the top-level bindings and the selected target's bindings, so editing another target leaves it valid. A target section may list the sources it accepts in `sources`, a map from a declared source name to that combination's section; omitted, the target accepts every declared source. A combination section is empty in this revision; [#95](https://github.com/ersn-dev/ata-protocol/issues/95) adds the tool's comparison for the combination there. Several sources and each unit's source runtime are left to a later revision. Runtime prerequisites move into the source and target sections and bind that side's evidence when [#72](https://github.com/ersn-dev/ata-protocol/issues/72) lands: the interpreter or compiler a driver runs under shapes its observations, and no binding covers it today. Rejects a top-level target list with one target driver (one driver would have to serve every target), one manifest per target (repeats the target-independent part, which can then drift apart), target sections that override top-level entries (a reader cannot tell which entry runs), and a manifest include.

Revised 2026-12-15 ([#95](https://github.com/ersn-dev/ata-protocol/issues/95)): adds optional `compare` to each source × target combination section (`targets.<R>.sources.<S>.compare`), with the same shape as `contract:1`'s `compare` (`key_order`, `messages`, optional `error_native` defaulting to `true`). Precedence is: approved unit contract > tool combination `compare` > all-exact default. The user chooses the installed tool, so its combination comparison takes effect without a separate `init` acceptance step and is bound in target evidence through the session's manifest view (`manifest`); `ata init` prints it in plain words and the verdict names it and its source.

Revised 2026-12-15 ([#120](https://github.com/ersn-dev/ata-protocol/issues/120)): lifts the single-source limit, adds `init --manifest <path>`, and snapshots tools by default. A manifest declares one or more `sources`; `scenario_pools` entries are `{"pool", "source"}` (bare binding name only when one source is declared), `discover` replies return `{"id", "source"}` (bare string only when one source is declared), and each unit binds its own `sources.<S>.driver` for baselines and `targets.<R>.sources.<S>.compare` for combination comparison. `init` refuses a target accepting no declared source or an unaccepted `--source S` pin; units whose source is excluded by `session.target` or `session.source` show visible `not-supported` status and are refused by `record` and `gate` (`unsupported_source`). `init --manifest <path>` (mutually exclusive with `--tool`) lets a project use a local manifest without installing it globally; `ata-mcp` resolves the tool from `.ata/session.json`. By default at `init`, ATA snapshots the manifest and its referenced files into `.ata/objects/` and runs operations, drivers, and checkers from that kernel-owned snapshot so checkout or tool edits cannot silently alter execution mid-session; `--no-snapshot` opts out, local-only `ata snapshot` (never exposed over MCP) replaces the snapshot with a signed `snapshot` log event, and gate verdicts report each unit's `source`, tool origin (`installed` vs `manifest`), whether snapshotted, and any snapshot replacements since `init`. Rejects silent dropping of unsupported units (hides gaps from status), exposing `ata snapshot` over MCP (breaks local-only authority), and treating snapshotting as execution isolation (which remains open work under #80).

Revised 2026-12-16 ([#74](https://github.com/ersn-dev/ata-protocol/issues/74)): adds `ata fuzzer default` as a host command implementing the built-in language-neutral ADR-015 scenario fuzzer that makes sealed scenarios ([ADR-030](#adr-030)).

Revised 2026-12-16 ([#126](https://github.com/ersn-dev/ata-protocol/issues/126)): extends `manifest:0` with out-of-the-box tool defaults activated at `ata init`: optional `kind`, `optional`, `scenarios`, and `bound` on `targets.<R>.checkers` entries; optional `policy` defaults (`hidden_count`, `sealed.{batch_size, strict_batch_size}`, `copy_scan.{enabled, ignore}`) on `targets.<R>` and `targets.<R>.sources.<S>`; and optional `may_differ` on `targets.<R>.sources.<S>`. `ata init` prints a transparent zero-prompt summary of all activated tool defaults (checkers, comparison settings, `may_differ` rules, and policy defaults). `ata gate` adopts a single canonical `--strict` flag (no alias) for strict verification mode alongside a display-only `--verbose` flag.

Revised 2026-12-18 ([#72](https://github.com/ersn-dev/ata-protocol/issues/72), recording [#107](https://github.com/ersn-dev/ata-protocol/issues/107)'s decision): runtime prerequisites move from the top-level `required_commands` into `sources.<S>.required_commands` and `targets.<R>.required_commands`, because the interpreter or toolchain a side runs under shapes what it observes (CPython 3.11 and 3.14 word `ZeroDivisionError` differently) and nothing bound it. `check` is required and its executable is a bare name, resolved on the side's driver search path (`x-env` `PATH`, else the host's) and reused by that side's commands; `identity` becomes optional, matching stdout exactly (one final LF or CRLF ignored) when given. A side's checks run only when that side runs. Evidence records the actual stdout, not the rule: the baseline set and the gate report each carry a `required_commands` member mapping names to `{"stdout"}`, a baseline binds its source's declared entries, and reproduction fails when a source check prints other stdout than the baseline records. The resolved path is machine-specific and enters no digest, so baselines stay portable. Rejects binding the resolved path (breaks reuse across machines and CI) and recording only the declared rule (an omitted or loose `identity` would hide the interpreter change); flexible matching (`prefix`, regex, version range) and hashing the executable stay open in #72.

Revised 2026-12-18 ([#72](https://github.com/ersn-dev/ata-protocol/issues/72) Part 2): `required_commands` entries gain two optional rules besides the exact `identity`, which cannot be combined with them. `version` is a range of space-separated comparators (`>=`, `>`, `<=`, `<`, `=`) that must all hold, checked against the first `N.N[.N…]` run in stdout or the `version` group of `pattern`. `pattern` is a regex in the Rust `regex` crate syntax (RE2 family) searched unanchored in stdout, with CRLF read as LF. A probe of six GitHub-hosted runners (posted in #72) found a different Python on nearly every machine, so exact identities cannot serve one manifest across platforms. It also found version formats such as `v24.20.0`, `go1.26.12` and `17.0.21.1` that one extractor reads, CRLF in multi-line Windows output, and `gcc` that is Apple clang on macOS, which a regex can tell apart. Evidence still records the actual stdout, but an entry with a rule accepts any stdout its passing check prints at reproduction and sealing: the tool stated which toolchains it accepts, and observations are still compared exactly. Entries with `identity` or no rule keep requiring identical stdout. Rejects `prefix` matching, which the regex subsumes, and hashing the resolved executable, which differs on every machine and platform and would bind installation details instead of the toolchain the tool accepts.

Revised 2026-12-18 ([#153](https://github.com/ersn-dev/ata-protocol/issues/153)): the driver's experimental `x-env` becomes the standard optional `env` member of `sources.<S>.driver` and `targets.<R>.driver`, because every shipped tool and the shipped workflow depend on it (§2.3 forbids such a member staying `x-`). Names and values follow the default `prepare`'s `slots.env` rules (nonempty names without `=` or NUL, string values without NUL, passed verbatim). Two names differing only in ASCII case are refused on every platform, since Windows treats them as one variable and one manifest serves every platform. `env` cannot name `ATA_AUTHORITY_DIR` or `XDG_DATA_HOME`, which the host still removes from every child environment; naming either is refused instead of being silently dropped. Its `PATH` is the side's driver search path for the driver and that side's `required_commands`, and as part of the driver entry `env` is bound in the baseline or the target evidence. Rejects keeping `x-env` as an alias before the first release, and leaves operations and checkers without an `env` member until a tool needs one.

Revised 2026-12-23 ([#159](https://github.com/ersn-dev/ata-protocol/issues/159)): `ata migrate`, the launcher protocol (`agent-invoke:0`, `agent-invoke-result:0`), the `ATA_MCP` variable and the `agent_failure` error code are removed, because the agent runs the loop itself ([ADR-009](#adr-009)). The rules for the agent that writes the target now live at `ata_runtime::AGENT_RULES`, with unchanged text: `ata-mcp` sends them as its `instructions` and `docs/agents.md` repeats them. No command help prints them. Rejects an alias or a deprecation period before the first release.

Revised 2026-12-27 ([#180](https://github.com/ersn-dev/ata-protocol/issues/180)): a manifest may hold a `note` of at most 1000 characters for the agent, which `ata` shows as text from the manifest. It carries a short hint without a `context` command. A generated manifest may have one, and `ata start --again` keeps it. Rejects a note outside the manifest, because it would not be bound and could change unnoticed.

Revised 2026-12-27 ([#180](https://github.com/ersn-dev/ata-protocol/issues/180)): a manifest's `operations` are `discover` alone, and each target has `prepare`; `context` is removed ([ADR-018](#adr-018), [ADR-028](#adr-028)). Guidance of a tool for the agent goes into its `note`.

Revised 2026-12-30 ([#127](https://github.com/ersn-dev/ata-protocol/issues/127)): `ata fuzzer default` now runs the unified `multiply` input maker (`ata_host::multiply`) instead of the retired random fuzzer (`fuzzer.rs`), keeping the same host-command contract ([ADR-030](#adr-030)).

### <a id="adr-026"></a>ADR-026: Cooperative scenario management
- **Status:** Accepted (revised 2026-12-16, 2026-12-27)
- **Spec:** [verification.md](spec/verification.md)

Separates scenario production (open to tools, users, generators, and captures) from ATA pool/provenance tracking, user-pinned selection, kernel-private held-out partitioning, and reported independence layers, while distinguishing `reproduced` from `observed` baselines and supporting behavior-level translators. Rejects giving either the tool or ATA sole scenario control so domain knowledge is retained without inheriting blind spots.

Revised 2026-12-16 ([#74](https://github.com/ersn-dev/ata-protocol/issues/74)): replaces gate-time fresh scenario generation with record-time sealed fuzzed scenarios drawn and revealed on use at gate time ([ADR-030](#adr-030)).

Revised 2026-12-27 ([#127](https://github.com/ersn-dev/ata-protocol/issues/127), [#180](https://github.com/ersn-dev/ata-protocol/issues/180)): sealed scenarios are made in the final check, no longer while recording ([ADR-030](#adr-030)).

Revised 2026-12-27 ([#177](https://github.com/ersn-dev/ata-protocol/issues/177)): `observed` baselines are reserved. ATA reads the kind and produces none yet.

### <a id="adr-027"></a>ADR-027: Migration contract
- **Status:** Accepted
- **Spec:** [data-model.md](spec/data-model.md)

Defines a signed, versioned per-unit contract with five distinct categories (`preserve`, `may-differ`, `out-of-scope`, `must-change`, `new-requirement`) that keep original baselines, user expectations, and port observations separate. Rejects ad-hoc case-by-case waivers and a general contract DSL so intentional changes scale without inflating verified preservation claims.

### <a id="adr-028"></a>ADR-028: Agent context envelope
- **Status:** Withdrawn (2026-12-27; revised 2026-12-15, 2026-12-23, 2026-12-26)
- **Spec:** [tool-protocol.md](spec/tool-protocol.md)

Standardizes a read-only, harness-independent `ata.agent-context/0` envelope built from visible kernel projections and target state, letting tool `context` commands append contributions without altering ATA fields or exposing held-out evidence. Rejects letting tools replace the envelope so all agent harnesses receive byte-identical logical context and cannot suppress kernel findings.

Revised 2026-12-15 ([#120](https://github.com/ersn-dev/ata-protocol/issues/120)): adds required `source` (the unit's declared source runtime) to `urn:ata-protocol:schema:agent-context:0` alongside `tool` and `target` ([ADR-025](#adr-025)).

Revised 2026-12-23 ([#159](https://github.com/ersn-dev/ata-protocol/issues/159)): the `context` operation's request carries the envelope in `agent_context` instead of `context`, so the member no longer shares its name with the operation. The operation, the `agent-context` envelope and `ata_context` keep their names. Changed in place before the first release, with no alias.

Revised 2026-12-26 ([#182](https://github.com/ersn-dev/ata-protocol/issues/182)): the envelope loses `phase`. Its value `review` told the agent to stop for an undecided proposal, and nothing stops for one any more ([ADR-034](#adr-034)). Changed in place before the first release, with no alias.

Withdrawn 2026-12-27 ([#180](https://github.com/ersn-dev/ata-protocol/issues/180)): the `agent-context` envelope, its schema and fixtures, `ata_context`, `ata show context` and the `context` operation are removed. `ata` says where the work stands, `ata diff` shows what differs and `ata inputs` lists the visible inputs, over the CLI and MCP with the same object. Hidden and unused sealed inputs stay out of every agent-facing answer. Rejects keeping the envelope beside them, which gave the agent a second form of the same facts and every tool an operation to write.

### <a id="adr-029"></a>ADR-029: Gate policy, evidence items and held-out partition
- **Status:** Accepted (revised 2026-12-11, 2026-12-13, 2026-12-16, 2026-12-25, 2026-12-26, 2026-12-27)
- **Spec:** [verification.md](spec/verification.md), [tool-protocol.md](spec/tool-protocol.md)

Specifies user-approved gate policies (`urn:ata-protocol:schema:policy:0` via `set-policy`), kernel-drawn held-out partitioning with pre-replay commitment, `urn:ata-protocol:schema:evidence:0` items, pinned `verifier-request:0` external checks, and non-revealing held-out publication rules with withheld artifacts stored in kernel-private external storage outside `.ata/`. Rejects modeling held-out as a second migration unit or publishing withheld point details.

Revised 2026-12-11 ([#53](https://github.com/ersn-dev/ata-protocol/issues/53)): each policy check pins its verifier as `{name, digest}`, and a verifier's identity digest covers its declared configuration, so editing the agent-writable manifest cannot swap the verifier a check requires; a changed verifier needs a new policy revision. Rejects requiring the `manifest` binding (blocks every port-side manifest edit) and pinning verifiers in the session at `ata init` (a second approval path next to policies).

Revised 2026-12-13 ([#99](https://github.com/ersn-dev/ata-protocol/issues/99)): a pinned checker identity covers the checker's declared entry (command, slots, declared inputs, extensions) and its implementation files, not the bytes of its declared inputs. Those inputs are what the checker examines and target evidence binds them, so an approved checker stays approved while the target it checks changes. Rejects hashing input bytes into the identity, which would invalidate the gate policy on every target build.

Revised 2026-12-16 ([#74](https://github.com/ersn-dev/ata-protocol/issues/74)): adds optional `sealed: {batch_size}` to `policy:1`, replaces `independence.fresh` and `independence.independent_generators` in `evidence:1` with `independence.sealed`, adds arm kind `"sealed"`, and draws static `hidden_count` partitions strictly over the recorded baseline `B0` so revealed sealed batches never reshuffle the hidden partition ([ADR-030](#adr-030)).

Revised 2026-12-16 ([#80](https://github.com/ersn-dev/ata-protocol/issues/80)): adds optional `environment` (`"local"` | `"separate"`) and `copy_scan: {ignore?: [...]}` to `policy:1`, replaces boolean `independence.execution_isolation` in `evidence:1` with `{method: "temp-dir" | "separate" | "none", original_absent_checked: boolean}`, and adds `independence.copy_scan` (`status`, optional `fingerprints_digest`, `reason`, `matches`, `too_small_files`) ([ADR-031](#adr-031)).

Revised 2026-12-16 ([#126](https://github.com/ersn-dev/ata-protocol/issues/126)): revises the earlier #53 rejection of activating checkers at `ata init`. Now that default-on tool snapshots ([#120](https://github.com/ersn-dev/ata-protocol/issues/120)) bind the manifest and all checker files into `.ata/objects/` at `ata init`, `ata init` activates non-optional `targets.<R>.checkers` (`optional: false`, `kind` defaulting to `x-<name>`, `scenarios` defaulting to `"selection"`, `bound` defaulting to declared `inputs` plus `"target-artifact"`) and manifest-declarable policy defaults (`copy_scan.enabled`, `copy_scan.ignore`, `sealed.batch_size`, `sealed.strict_batch_size`, `hidden_count`), printed transparently with no interactive prompt and locked by the snapshot digest. Per-unit `propose` / `decide` (`set-policy`) remains the override path. Adds two verification modes on `ata gate` (`default` vs `--strict`, with `--verbose` display-only; `evidence:1` records optional `mode` and `defaults` provenance), where `--strict` additionally runs `optional: true` checkers and increases the sealed batch size (`strict_batch_size` or `max(2 * effective_batch_size, 20)`) without ever weakening an approved `policy:1`. Preserves honest independence reporting: `--no-snapshot` (`tool.snapshotted == false`), disabled or fully-ignored `copy_scan`, or `sealed.batch_size: 0` never produce the independence verdict `yes` (they yield `unknown`, while failures still yield `no`; [ADR-031](#adr-031) later removed that verdict).

Revised 2026-12-25 ([#162](https://github.com/ersn-dev/ata-protocol/issues/162)): the hidden partition is drawn from the baseline that additions started from, never from added inputs, and is bound to that root instead of the latest baseline digest ([ADR-019](#adr-019)).

Revised 2026-12-26 ([#182](https://github.com/ersn-dev/ata-protocol/issues/182)): under the decision mode `skip` a policy takes effect without the user, and every report lists what it weakened ([ADR-034](#adr-034)). A change of contract, policy or baseline no longer draws a new hidden partition: what was hidden stays hidden, and only missing scenarios are drawn. Otherwise an agent that may change the contract could see every hidden scenario by changing it a few times.

Revised 2026-12-27 ([#127](https://github.com/ersn-dev/ata-protocol/issues/127), [#180](https://github.com/ersn-dev/ata-protocol/issues/180)): `sealed.batch_size` is now the minimum number of sealed scenarios per batch, not the number drawn from a store. The default is 30. An approved policy sets another minimum, and a tool default can only raise it. `--strict` doubles the minimum, or uses `strict_batch_size` when that is higher; this replaces `max(2 * effective_batch_size, 20)`. An approved `0` turns the sealed arm off in every mode, `--strict` included. A tool default of `0` turns it off only in `default` mode ([ADR-030](#adr-030)).

Revised 2026-12-27 ([#177](https://github.com/ersn-dev/ata-protocol/issues/177)): every report has `independence.copy_scan`, with `not-run` when no scan ran. A gate that stops early reports the configured checks it did not run as `not-run`. Older reports without `copy_scan` stay readable.

### <a id="adr-030"></a>ADR-030: Sealed fuzzed scenarios
- **Status:** Accepted (2026-12-16, [#74](https://github.com/ersn-dev/ata-protocol/issues/74); revised 2026-12-25, 2026-12-26, 2026-12-27, 2026-12-30)
- **Spec:** [verification.md](spec/verification.md), [state-and-trust.md](spec/state-and-trust.md), [data-model.md](spec/data-model.md), [tool-protocol.md](spec/tool-protocol.md)

Introduces sealed fuzzed scenarios, made in the final check and revealed on use, to catch agent reward hacking and overfitting:

- **Made in the final check:** when Phase 1 passes, `ata fuzzer default` (a host command, [ADR-025](#adr-025)) varies the ADR-015 inputs of the unit. Each new input runs twice on the original: only those with two complete and equal results are kept, while valid `result.error` kinds are preserved as legitimate behavior. `reproduce` makes them beforehand for a gate without the original.
- **Kernel-private storage:** Sealed scenarios and their original observations are stored before the target runs them, in plain kernel-private storage outside `.ata/` in the local authority directory, keyed by `(enrollment, unit, root)` and portable via `--authority` / `ATA_AUTHORITY_DIR`.
- **Two-phase gate & reveal-on-use:** Phase 1 evaluates the effective visible baseline (`B0 ∪ trusted revealed batches`), any static `hidden_count` partition drawn strictly over `B0`, and configured checkers. Phase 1 failure short-circuits Phase 2 (`sealed.status: "not-run"`). On Phase 1 pass, Phase 2 runs every stored batch completely on the target, evaluates them, and publishes an immutable `urn:ata-protocol:schema:revealed-batch:0` object referenced by `revealed_digest` on the `gate` log event and `independence.sealed`. Revealed batches permanently join the effective visible baseline (`B0 ∪ trusted revealed batches`) for future gates and `ata_context`; after `recover`, only batches referenced in the trusted suffix apply.
- **Freshness & wire contracts:** A passing gate's own `revealed_digest` does not stale that gate's `inputs_digest`. `policy:1` adds optional `sealed: {batch_size}` (`0` disables Phase 2; `>= 1` is the minimum per batch; omitted or no active policy means a minimum of 30). `evidence:1` replaces `independence.fresh` and `independence.independent_generators` with `independence.sealed` (`status`, `batch_size`, optional `batches`, `reason` and `revealed_digest`) and adds arm kind `"sealed"`. `log:0` adds optional `revealed_digest` on `gate`, and `scenario:0` allows optional `provenance` on `embeddedScenario`.
- **Threat-model scope:** Consistent with [ADR-019](#adr-019), sealed storage protects against agent overfitting and honest mistakes through agent-facing surfaces, not against a hostile same-user OS process; accordingly, ATA intentionally omits HKDF/AES-GCM encryption at rest, salted leaf commitments, `Event::Seal` log chains, and SIGKILL locks.

Revised 2026-12-25 ([#162](https://github.com/ersn-dev/ata-protocol/issues/162)): sealed storage and revealed batches are bound to the root of the active baseline instead of its digest, so both survive added inputs. A sealed scenario that someone also adds as an input is never drawn ([ADR-019](#adr-019)). Additions make no sealed scenarios, because 80 for every added input would make adding slow. A unit that started without inputs has none until `ata seal` runs, and its gate says so.

Revised 2026-12-26 ([#127](https://github.com/ersn-dev/ata-protocol/issues/127)): each round of sealed scenarios is made from fresh operating-system randomness, and none carries its seed. Before, all rounds shared one number stream that started from the clock, so two revealed seeds were enough to compute every unspent scenario. `ata seal --seed` is removed, because whoever knows the seed knows the scenarios. Predictable scenarios sealed before are dropped when their baseline is replaced, which [#162](https://github.com/ersn-dev/ata-protocol/issues/162) requires for every older baseline.

Revised 2026-12-27 ([#127](https://github.com/ersn-dev/ata-protocol/issues/127), [#180](https://github.com/ersn-dev/ata-protocol/issues/180)): sealed scenarios are made in the final check, after the visible inputs pass, and no longer while recording. Inputs can be added at any time. Making sealed scenarios while recording was then slow, tested new inputs last, or made all of them from the first input. `ata seal`, `--seal-count`, `--no-seal` and the kernel operation `seal` are removed. No unit has to wait for a user to refill anything, because the final check makes what it needs for every caller, an agent included.

- **Two origins:** one batch is made from the inputs a unit started with, and another with the same minimum from inputs added later. So an addition never thins out the check.
- **Stored first, revealed after:** the kernel stores a batch before the target runs any of it, and removes it only after the gate event that reveals it is committed. A check that was cut off runs the same batch again, so stopping it gives no second chance.
- **How many:** at least 30 per batch, which finds a mistake that shows in 5% of the made inputs 79% of the time. Up to 200 while a budget of 30 seconds for the whole check lasts. Making one batch stops after 5 minutes or 10 tried inputs for each one needed. These are starting values, to be measured in #127.
- **Too few is a failure:** when the original fails, changes between two runs, or takes too long for so many inputs that the minimum is not reached, the gate fails and names the counts. Otherwise a check that tested almost nothing would look like a passed one. When no more different inputs exist, all of them run and the report says so. When nothing can be varied, the arm is `unavailable`, which fails the gate only under an approved `batch_size >= 1`.
- **All tried before is no failure:** when no more different inputs exist and earlier gates already revealed those that could be kept, the arm is `unavailable` and the gate does not fail for it, not even under an approved minimum. The revealed inputs run with the visible ones. Otherwise a unit with few possible inputs would pass once and never again.
- **New requirements are left out:** an input that the active contract lists as a new requirement is never made or run as a sealed one, because the contract decides its expected result, not the original.
- **Evidence:** `independence.sealed` loses `remaining`, because nothing is left after a check. It gains `batches`, which says for each batch what it was made from, how many inputs ran, how many were dropped and why, and whether all possible ones were tried.

[#74](https://github.com/ersn-dev/ata-protocol/issues/74) gave four reasons against making inputs at the gate. They are answered as follows:

- **Running the original at the gate has side effects:** programs run in copies of the files the manifest names ([ADR-033](#adr-033)), and baseline reproduction runs the original at the gate anyway.
- **The original may be missing in a port job:** `reproduce` makes and stores the inputs beforehand, where the original exists. It makes enough for `--strict`, because it cannot know the mode of the later gate. The gate without the original runs what is stored. When too few inputs can be kept, `reproduce` fails and appends no event, so a gate without the original cannot pass by finding nothing.
- **Approved contract changes cause false failures:** sealed scenarios are compared under the active contract, and a proposal can name a revealed one.
- **The gate is not repeatable:** a batch is stored first and revealed after, and every later gate runs it again.

What is lost: the expected results of sealed scenarios no longer predate the port. A data file that both programs read and that the manifest does not declare can change unnoticed.

Rejected: a sealed batch for every addition while recording (slow, and most would never be used); one batch from all inputs together (many added inputs would thin out the check of the first ones, or the other way round); reporting too few inputs without failing (an original that fails on nearly every made input would pass unchecked).

Revised 2026-12-27 ([#180](https://github.com/ersn-dev/ata-protocol/issues/180)): revealed sealed scenarios are shown by `ata inputs`, and the gate is run by `ata --final` in place of `ata gate`.

Revised 2026-12-30 ([#127](https://github.com/ersn-dev/ata-protocol/issues/127)):

- **Unified `multiply` input maker:** `ata diff`, `ata --final`, and `ata fuzzer default` share one structure-aware input maker (`ata_host::multiply`), retiring the older random fuzzer (`crates/host/src/fuzzer.rs`). Sealed inputs continue to draw a fresh OS CSPRNG secret seed per batch and omit the seed from provenance.
- **Structure-aware HTTP mutation:** preserves `method`, `bind`, `{placeholder}` / `{{placeholder}}` templates, static route segments, and structural headers (`content-type`, `accept`, `host`, `content-length`, `authorization`, `connection`), mutating query values, numeric/ID path segments, JSON body values, and custom headers.
- **CLI auto-vary with `fixed` / `vary` marks:** preserves option/flag names, likely subcommands, and arguments matching per-input `files` paths while automatically varying data values; optional `fixed` and `vary` marks override defaults per position. `ata --final` honestly lists explicitly `fixed` positions as the caller's choice.
- **Per-input CLI `files`:** `action: "run"` step `input` accepts optional `"files"` (`$map` from portable relative path to `$bytes`), staged into the run directory before the step, excluded from `changed_files` unless altered or deleted by the program, cleaned up between scenarios, and failing per scenario on invalid paths or oversize entries ([data-model.md](spec/data-model.md) §2.7).
- **Custom generators in `ata --final` (Decision 3):** `ata add "<cmd>" --as generator [--part UNIT]` is allowed on both generated (`--old`/`--new`) and hand-written (custom/HTTP) manifests. Generators use a plain command contract: `<count>` as the last CLI argument plus `ATA_SEED=<u64>` (`0` in `ata diff` on generated manifests; a fresh secret OS CSPRNG `u64` per invocation in `ata --final` and `reproduce`, never stored in provenance) and `ATA_COUNT=<count>`, printing at most `<count>` JSONL input lines on stdout (plain CLI input lines or `scenario:0` bodies on generated CLI manifests; `scenario:0` bodies on custom/HTTP manifests), and failing cleanly naming the generator on failures, timeouts, memory-limit violations, non-UTF-8 output, excess lines, empty output on the initial ask, or invalid JSONL. In `ata --final` (and `reproduce`), units with registered generators get an independent `made_from: "generator"` sealed batch (`schemas/evidence.schema.json` `sealedBatch.properties.made_from.enum`: `["start", "added", "generator"]`) with the same minimum (30 / `--strict` / policy `batch_size`) and shared 30s extra budget, stored first, revealed on use, and reused if interrupted — so a generator never thins out `multiply`'s `start` or `added` batches and runs even when recorded inputs cannot be varied by `multiply`. Unseen candidates run twice on `original` at `B0.revision` under baseline-reproduction comparison rules (approved `excluded` and `match-type` apply); ATA computes a deterministic `sha256:` content digest over the canonical JSON of the command words and every project-local file referenced by the command, stamps `ProducerIdentity { name: "generator.<short>", version: "custom", digest }` with `seed: None` into `Scenario.provenance` (bound via `revealed-batch:0` / `revealed_digest` in `evidence:1`), and surfaces `{command, digest}` in the `ata --final` report. On hand-written manifests, `ata diff` still only compares against the recording and refuses two-command options, while `ata add --as generator` is allowed so `ata --final` runs it.

### <a id="adr-031"></a>ADR-031: Gate without the original, copy scan, and independence facts
- **Status:** Accepted (2026-12-16, [#80](https://github.com/ersn-dev/ata-protocol/issues/80); revised 2026-12-27)
- **Spec:** [verification.md](spec/verification.md), [state-and-trust.md](spec/state-and-trust.md)

Adds gate execution without the original on disk, precomputed fingerprint copy scanning, and a report of what was checked about the target's independence from the original:

- **Two gate environments & `reproduce`:** `reproduce` re-executes baseline reproduction on the original, computes whitespace-normalized chunk fingerprints over `original_files` (stored under `.ata/objects/<fingerprints_digest>` without raw original source text), and appends a signed `reproduce` event. Under `--env local` (default), the gate runs or reuses reproduction at the same `original_revision`, then stages a temporary directory containing only the target workspace and bound tool files (no `original_files`, `.git`, or `.ata`) to run Phase 1, Phase 2 (sealed, [ADR-030](#adr-030)), and copy scan (`execution_isolation.method: "temp-dir"`). Under `--env separate --authority <dir>`, enrollment resolves by `session.project_id` ([ADR-019](#adr-019)), the original side is never loaded or invoked, every `original_files` path must be physically absent on disk, a trusted `reproduce` event must match `(unit, baseline_digest, original_revision)`, and copy scan runs from `fingerprints_digest` (`execution_isolation.method: "separate"`). CI setups using `--env separate` must keep the updated authority directory and `.ata/log.jsonl` across runs, so that revealed batches do not run again as unseen ones. Child driver, operation, and checker environments strip `ATA_AUTHORITY_DIR` and `XDG_DATA_HOME`.
- **Copy scan & policy extensions:** `policy:1` adds optional `environment` (`"local"` | `"separate"`) and `copy_scan: {ignore?: [...]}`. Copy scan checks target workspace text files (excluding user-approved ignores) and UTF-8 / printable byte runs in `prepared.*` and `target-artifact` binary artifacts against `fingerprints_digest`, flagging a contiguous whitespace-normalized match of at least 200 chars (`"contiguous"`) or at least 3 non-overlapping 64-char windows from the same original file (`"windows"`). Original files below threshold are reported in `too_small_files`; omitted/empty `original_files` or zero scannable files report `not-applicable`, never `pass`.
- **Independence facts:** Every gate reports `outputs match: N/N`, one status with a reason for each of four checks (`original-left-out`, `copied-source`, `secret-inputs`, and `checkers` for pinned `no-original-invocation` / `x-no-original-invocation` checkers), and a fixed statement of what ATA did not check. There is no overall verdict and no grade. The first version had both: a verdict `yes`, `no` or `unknown`, and an ordinal `confidence` level.
- **Threat-model scope:** Rejects OS-level sandboxing, out-of-band OS-user principal separation (Option C), cryptographic authority hardening, and obfuscated-copy detection as out of scope for the kernel; all boundaries are documented explicitly in [state-and-trust.md](spec/state-and-trust.md) §8.

Revised 2026-12-27 ([#127](https://github.com/ersn-dev/ata-protocol/issues/127), [#180](https://github.com/ersn-dev/ata-protocol/issues/180)): `reproduce` also makes and stores the sealed scenarios, because a gate under `--env separate` cannot run the original. That gate runs what is stored and reports the sealed layer as `unavailable` when nothing is. Under `--env local` the gate makes them itself, so it runs the original for that even when it reuses a `reproduce` event. Per #180 (Decided 1), the deterministic ordinal `confidence` level (`v1`, `none`/`low`/`medium`/`high`) and `ata confidence` are removed; `outputs match: N/N` and the concrete underlying evidence layers (including `batches`, run/forced-run counts, and `rerun-refused` timestamps) remain.

Per #180 (Decided 9), the independence verdict `yes`/`no`/`unknown` is removed too, from text, JSON and conformance cases. A target that only starts the original by its absolute path passed the final check, sealed inputs included, and still got `yes`. The report now names each check with its status, and always says that ATA did not check whether the program reaches the original another way. What makes a gate pass or fail does not change. Confining the target while ATA runs it would be separate work. Rejects a weaker word for the verdict: one word for several checks hides which of them ran.

### <a id="adr-032"></a>ADR-032: Direction: the agent's toolbox and an independent judge
- **Status:** Accepted (2026-12-23, [#158](https://github.com/ersn-dev/ata-protocol/issues/158), [#159](https://github.com/ersn-dev/ata-protocol/issues/159))
- **Spec:** not changed by this decision; each step updates the spec with its own change

ATA is the agent's toolbox and an independent judge. ATA does the work every agent would otherwise do itself in a migration: collect inputs, make more of them, compare, group the differences and shrink them. What it finds is evidence the person can trust. The agent runs the loop: it writes the code and decides how to work. ATA runs both programs itself, so the evidence never depends on what an agent says. Rejects an ATA-owned loop that launches the agent.

The old commands are replaced step by step, as planned in #158. An old command is removed when its replacement works and its tests pass. `ata migrate` and the launcher protocol went first (#159) and get no replacement, because the agent runs the loop. The daily commands are now `ata`, `ata start`, `ata diff`, `ata add`, `ata --final` and `ata inputs`, and the other old commands of the workflow are removed (#180). `ata diff` compares the two programs and groups the differences; when asked, it also makes inputs from the given ones and shrinks what shows a difference (#160). Collecting inputs from a project's own tests is still to be built. [STATUS.md](STATUS.md) lists what works today.

The verification rules do not change: only the kernel writes state, only the gate verifies, and only the user approves looser rules, since [ADR-034](#adr-034) also in advance.

Older decisions checked against this direction. Each one keeps its text until the pull request that changes the behavior updates it. Where they conflict, this decision wins. "Decided" means decided in the named issue and not built yet:

| ADR | Conflict | Still valid |
| --- | --- | --- |
| [ADR-002](#adr-002) | Resolved in #180 (Decided 3 and 13): MCP stays, with one tool for each daily command | One-shot tool commands and the JSON-RPC driver protocol |
| [ADR-009](#adr-009) | Resolved in #159: an orchestrator drove the outer loop | One kernel API for every caller |
| [ADR-010](#adr-010) | Resolved in #159: ATA shipped an orchestrator | Workflows stay outside the kernel and use only its public API |
| [ADR-017](#adr-017) | Withdrawn ([#127](https://github.com/ersn-dev/ata-protocol/issues/127), [#169](https://github.com/ersn-dev/ata-protocol/issues/169)): optional IDL removed | None |
| [ADR-018](#adr-018) | Resolved in #180: the `context` operation is removed. Resolved in [#161](https://github.com/ersn-dev/ata-protocol/issues/161): the HTTP driver observes files as the command driver does ([ADR-016](#adr-016)) | The manifest, operations and driver protocol, until a step changes them |
| [ADR-019](#adr-019) | Resolved in #182 ([ADR-034](#adr-034)): a person may accept proposals in advance, once per project. Resolved in #180 (Decided 2): `snapshot` and `reproduce` stay, outside the daily work | Only the kernel writes the signed history; an agent cannot approve or turn this on |
| [ADR-020](#adr-020) | Partly: a manifest that loosens comparison is to need approval (#158). Resolved in #161: a `match-type` rule compares only the type of a value that changes on every run | Exact comparison by default, looser only by a rule |
| [ADR-021](#adr-021) | Resolved in #180: `ata --final` replaces `ata gate`. Resolved in #180 (Decided 7): unchanged-input gate reuse, `--again` (`forced: true`), and signed `rerun-refused` on the agent channel under `ask`. Resolved in #161: approved `match-type` rules also relax reproduction and the double run of sealed inputs | Only the gate verifies |
| [ADR-022](#adr-022) | Resolved in #180: the final check makes sealed inputs for every caller, an agent included. Resolved in #180 (Decided 5): the daily commands answer as on the agent channel, and the commands for the person need a terminal | One kernel API for every caller |
| [ADR-023](#adr-023) | Partly: the agent's toolbox takes the place of ready-made *X Anything* packages (#158). Connecting agents through a launcher was resolved in #159 | ATA as judge plus shared infrastructure; authority never moves to a tool or an agent |
| [ADR-025](#adr-025) | Resolved in #180: `ata --final` replaces `ata gate`, and `context` is removed. `ata init` was replaced by `ata start` in [ADR-035](#adr-035). `ata migrate` and its launcher were resolved in #159 | The manifest, tool, driver and session rules, until a step changes them |
| [ADR-026](#adr-026) | Resolved in #180: sealed inputs are made in the final check, not while recording (#127) | Inputs can come from any producer; ATA decides which count |
| [ADR-028](#adr-028) | Resolved in #180: withdrawn; `ata`, `ata diff` and `ata inputs` take its place | Hidden and unused sealed inputs are never shown to the agent |
| [ADR-029](#adr-029) | Partly, decided: `ata --final` has no option for the number of inputs (#127). `--seal-count` and `--no-seal` were removed in #180; `ata --final --strict` still raises the minimum. Policy proposals accepted in advance: resolved in #182 ([ADR-034](#adr-034)) | The gate policy, evidence items and the hidden partition |
| [ADR-030](#adr-030) | Resolved in #180: the final check makes the inputs; sealing while recording, `ata seal`, `--seal-count` and `--no-seal` are removed. Resolved in #180: `ata --final` replaces `ata gate` | Unused sealed inputs stay private, are shown once used, and are kept only when two runs of the original agree |
| [ADR-031](#adr-031) | Resolved in #180 (Decided 1, 2 and 9): the ordinal `confidence` level, `ata confidence` and the independence verdict are removed; `reproduce` and `--env separate` stay. Resolved in #180: `ata --final` replaces `ata gate` | The independence facts, concrete evidence layers, and the copy scan |

### <a id="adr-033"></a>ADR-033: Programs run in copies of the files the manifest names
- **Status:** Accepted (2026-12-26, [#160](https://github.com/ersn-dev/ata-protocol/issues/160))
- **Spec:** [tool-protocol.md](spec/tool-protocol.md) §2.1, §2.2, §5.3, [data-model.md](spec/data-model.md) §2.7

The command driver started every scenario in an empty directory with an empty environment. A program that reads a project file, or starts with `#!/usr/bin/env`, failed there although it works in `ata diff`.

- **Named files, not the whole project.** The run directory holds copies of what the manifest names, so evidence binds every project file that a program finds there by a relative path. An unrelated edit in the project does not invalidate a baseline.
- **The target never receives the original.** `original_files` go to the original side only, `shared_files` to both. The host refuses paths that overlap.
- **Folders can be bound.** A program often needs a whole source tree or its installed packages. The content of project files is bound by one digest and not stored: a package folder can hold hundreds of megabytes, and the project's own version control keeps the rest. ATA notices a change but cannot restore the former content.
- **Copy once.** A driver may put back what a scenario changed instead of copying everything again.
- **Only named variables pass.** `pass_env` stores names, not values, so secrets and machine paths stay out of the evidence. The price: a result can depend on a value that no evidence shows.

This is no sandbox. A program can still reach the real project by its full path, as [state-and-trust.md](spec/state-and-trust.md) §8 says for every program of the same user.

Rejected: a copy of the whole project, because every edit would invalidate the baseline and the target could read the original; inheriting the whole environment, because secrets could end up in recorded output; storing the named files in `.ata/objects`, because of their size.

### <a id="adr-034"></a>ADR-034: Decision modes: no proposal stops the work
- **Status:** Accepted (2026-12-26, [#182](https://github.com/ersn-dev/ata-protocol/issues/182); revised 2026-12-27)
- **Spec:** [state-and-trust.md](spec/state-and-trust.md) §3.3, §5, §6, §8, [verification.md](spec/verification.md) §3.7, §4.5, §5, §6.2, [tool-protocol.md](spec/tool-protocol.md) §6

An agent had to stop when a contract or policy proposal waited for the user. Now none waits for a decision: proposals collect until the end, and the stricter rule counts meanwhile. A user who does not want to decide each one sets a mode, once per project. `ask` is the default. Under `auto` a contract proposal takes effect at once. Under `skip` every proposal does: a removed input, a changed policy and a replaced recording too.

- **A mode changes who decides, not what is reported.** Reports have the same form in every mode. They name the mode, every change of it, every accepted proposal with who accepted it, and what waits.
- **Accepted differences stay visible.** The kernel also compares what a rule excludes or a setting relaxes, for the report only. Otherwise an agent could choose the kind of rule that shows no difference.
- **The log carries the proof.** The change of mode is a signed `mode` event. An approval made under a mode names it, and readers refuse it when that mode was not in force or does not cover the proposal. An approval without a mode is the user's.
- **The kernel accepts, not the client.** It appends the approval itself, after the same checks as for the user's. So every client behaves the same, and none needs the right to decide.
- **The list only grows.** Turning the mode back, restoring a policy or adding a removed input again removes no entry. A user who later approves a revision takes over its rules, because the review shows what a mode had accepted. The first acceptance stays listed.
- **A mode never overrides the user's "no".** After the user rejects a proposal of a unit, no mode accepts anything more for that unit; every proposal of it waits for the user. Other units go on under the mode. Only the kernel checks this, when it accepts; readers of the log do not, because the kernel is the only writer.
- **Recovery ends the mode,** because nothing before it is trusted. The report says that the history starts with a recovery.
- **Hidden scenarios stay hidden.** Each approved contract, policy or baseline used to draw a new hidden partition, which was safe while each one needed the user. Under a mode an agent could repeat that until it had seen every scenario. Now the kernel keeps what is hidden and draws only what is missing.
- **`recover`, `snapshot` and the mode are no proposals.** They stay with the user in every mode.
- **`review_required` and the context's `phase` are gone.** They only told an agent to stop.

The planned commands: `ata decide --mode ask|auto|skip` needs an interactive terminal and a typed confirmation, and lists the waiting proposals it would accept. `ata decide` without an argument walks through all waiting proposals. `ata decide <id> --approve|--reject` stays.

This is no protection from a process of the same user. An agent with a shell can imitate the terminal or read the local key. ATA cannot prevent that, so every change of mode is listed in the report.

Rejected:

- Setting the mode in the session, the manifest or an environment variable: an agent can write those, and no signed event would show the change.
- An option on each command: the agent runs the commands.
- A mode for each unit or each kind of proposal: more to understand, without a known need.
- Letting the client send the approval after the proposal: the client would need the user's right to decide.
- Stopping the gate while a proposal waits: a user who never decides would never get a report.
- Comparing what a new proposal changes with what the user rejected: the same loosening can be asked for as a rule, a setting, a removal or a new recording, so a comparison always leaves a way around.
- Letting a rejection bind only the proposal it names: an agent would propose the same again, and the mode would accept what the user had just refused.
- Marking only the contract as accepted by the agent: the report could not say which differences the user had accepted.
- Listing only what is still in force: a policy that was weakened for one gate and then restored would disappear.
- Reporting an excluded location as "not compared": true, but the user could not see what the agent had accepted there.

Revised 2026-12-27 ([#180](https://github.com/ersn-dev/ata-protocol/issues/180)): `ata decide` shows what ATA saw next to the reason for a proposal, which it marks as not checked. For each rule of a contract proposal it says on how many inputs the last check saw a difference that the rule covers, and gives one example with the old and the new output. Before, the user had only the word of whoever made the proposal. The example comes from the latest trusted gate and never from a hidden or an unused sealed input. Rejects the last result of `ata diff` as its source, because that file is unsigned and an agent could change the example; and running the programs to find one, because a decision should not wait for a run.

### <a id="adr-035"></a>ADR-035: `ata start` and every changed file
- **Status:** Accepted (2026-12-26, [#181](https://github.com/ersn-dev/ata-protocol/issues/181), [#160](https://github.com/ersn-dev/ata-protocol/issues/160))
- **Spec:** [data-model.md](spec/data-model.md) §2.3, §2.7, [state-and-trust.md](spec/state-and-trust.md) §3.2, §5.1, [tool-protocol.md](spec/tool-protocol.md) §2

`ata start` takes the place of `ata init`, `ata discover` and `ata record`. It knows two commands but not which files the programs write. The command driver reported only the files named in `output_files`, so a file that only the new program wrote passed unseen, although `ata diff` shows it.

- **`changed_files` reports every change in the run directory.** It is opt-in: a manifest that does not declare it observes what it did before. `output_files` and `files` stay for tools that know their files.
- **One entry per path, in a flat map.** A contract rule can then leave out one file, also when only one side has it. In a tree of folders, a folder that only one side changed would differ as a whole, and a rule for a file in it would not cover that. The price: a rule for a folder does not cover its files, so files with a new name in every run cannot be left out by a rule.
- **Compared with the start of the scenario, not with the step before.** A file that one step writes and a later one removes leaves no trace at the end. Whoever wants to see it adds a point after the first step.
- **What cannot be reported fails the scenario:** more content than the bound of the driver, a name that is not UTF-8, a socket or a pipe, a locked folder. It counts as "could not check", never as a match.
- **Names left out of bound folders are left out here too.** Whoever writes the manifest decides them with `ignored_names`, so a name there also hides a change that matters. They are bound in the baseline and in target evidence.
- **No confirmation.** Starting a session trusts and approves nothing, and the agent is meant to do it. An agent with a shell could answer the question itself.
- **One migration per project folder.** Two at the same time use two folders.
- **`ata start --again`** records the original again after it changed. Replacing recorded results still needs a decision, because the reference would change without anyone looking.

This is no sandbox and no protection against a program that hides what it does: changes outside the run directory are not seen, and a program can put a file under a left-out name.

Rejected: letting the agent name the files, because the file nobody expected is the one that matters; recording only digests, because a difference could not be shown; a digest for a large file only, because the form of the value would then depend on a bound of the driver; saying whether a file is new or changed, because the two sides can start with different files; reporting times and permissions, which differ between runs and systems; `$bytes` as a key for a name that is not UTF-8, because Windows has no bytes for its names and nothing needs it yet; several sessions in one folder, because every command would have to name one.
