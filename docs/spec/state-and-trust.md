# ATA Project State and Decision Trust

- **Status:** Accepted
- **Source ADRs:** ADR-011, ADR-019, ADR-030, ADR-031

This specification defines how ATA stores migration state in the migrated project, authenticates history with an external local pin, enforces decision authority, and separates evidence integrity from execution trust.

---

## 1. Project State Layout (ADR-011, ADR-019)

Migration state is stored as files inside the migrated project so it is versioned by Git and reviewable in pull requests, rather than hidden in a private kernel database.

Only the kernel writes migration state. Every kernel write or validation-and-publication operation holds the exclusive project lock `.ata/lock` for its full duration.

| Path | Schema / Format | Purpose and Rules |
| --- | --- | --- |
| `.ata/lock` | Advisory / OS lock file | Exclusive project lock held during every kernel operation. Never commit to Git. |
| `.ata/.gitattributes` | `* -text` | Written on initialization so checkouts on every platform preserve state file bytes without line-ending conversion. |
| `.ata/session.json` | `urn:ata-protocol:schema:session:1` | Pins `project_id` (128 random bits as 32 lowercase hex digits), either `tool` (installed tool name) or `manifest` (project-relative manifest path, mutually exclusive with `tool`), `target`, optional `source` (declared source pinned via `--source`), `snapshot` boolean (default `true`; `false` when initialized with `--no-snapshot`), and the target `workspace`, all fixed at enrollment before discovery. `target` names one of the targets the manifest declares ([Tool Protocol](tool-protocol.md) §2.1), sent to tool operations as `session.target` (alongside optional `session.source` when pinned). `init` takes the target from the user, or the manifest's only target when it declares one, and refuses a target the manifest does not declare, a target that accepts none of the declared sources, or a `--source` pin not accepted by the target. A session pins exactly one target; another target is another session. `workspace` and `manifest` are project-relative; after resolving symbolic links `workspace` must remain inside the project and outside `.ata/`. An IDL is optional (ADR-017). Tool operations receive these pinned values ([Tool Protocol](tool-protocol.md)). |
| `.ata/objects/<64 hex>` | Immutable canonical JSON or raw snapshot blobs | Content-addressed objects. Wire digests use `sha256:` plus 64 lowercase hex digits; the filename is the 64-digit hex part. JSON artifacts (including the `urn:ata-protocol:schema:tool-snapshot:0` descriptor) store and hash the canonical text of ADR-015 item 9; raw tool snapshot files store and hash their raw bytes. On read, a JSON object whose bytes are not its canonical text, or any object whose SHA-256 differs from its address, fails with `invalid_state_file`. |
| `.ata/log.jsonl` | `urn:ata-protocol:schema:log:0` | Append-only LF-delimited log and the sole authoritative history. Commit `.ata/session.json`, `.ata/log.jsonl`, and public `.ata/objects/` files with the target; never commit `.ata/lock` or temporary files. |

**Hidden arm and sealed scenario confidentiality:** Data that reveals a hidden arm must stay kernel-private, including artifacts reachable through baseline, migration contract, proposal, or object reads. Unspent sealed fuzzed scenarios (ADR-030) are likewise kept in plain kernel-private storage outside `.ata/` inside the local authority directory (keyed by `(enrollment, unit, baseline_digest)` and portable via `--authority` / `ATA_AUTHORITY_DIR`), never under `.ata/objects/` until revealed on use at a gate. Public inputs may have hidden membership, but do not qualify for a policy that requires secret inputs ([Verification](verification.md)).

This confidentiality holds for agent-facing results (MCP, agent context, `ata migrate`), not against tool processes or anything else running as the same OS user. Under `--env local`, the gate stages a temporary directory holding only the target workspace and bound tool files (without `original_files`, `.git`, or `.ata`) and reports `execution_isolation: {method: "temp-dir", original_absent_checked}` ([Verification](verification.md)); under `--env separate --authority <dir>`, the gate runs in a separate environment where `original_files` are physically absent on disk and reports `execution_isolation: {method: "separate", original_absent_checked}`. Neither mode provides OS-level confinement against a hostile same-OS-user process that reads the recorded baseline in `.ata/objects`, the local key directory, or external paths directly.

---

## 2. Evidence Addressing and Separation (ADR-019)

The kernel addresses scenario, baseline, migration contract, plan, target observation, and report artifacts by canonical digest:

- A stored scenario record's object address hashes the full record; `scenario_id` hashes only its body (ADR-016).
- Observations are keyed strictly by `(scenario_id, point)`, never by capture order, step index, or an IDL parameter.
- **Original-only baseline identity:** Baselines bind only original inputs and revision for the unit's declared `source` (the `source` name, `sources.<S>.driver` and its recording configuration and dependencies, the source's `required_commands` and the stdout their checks printed at recording, scenario and observation point declarations, original observations, and recording provenance; [Tool Protocol](tool-protocol.md) §5.3 lists the bound inputs). Neither the target, unrelated sources, the contract, nor the whole two-sided manifest is part of a baseline's identity, so the same original inputs yield the same baseline identity in every target's session; each gate binds its own target revision.
- **Separation of evidence sources:** Baseline observations, contract expectations, and target observations remain distinct records at all times.
- **Report addressing:** A signed `gate` event addresses its canonical report by digest. The report in turn addresses the plan, full target observation records, baseline set, and approved contract as applicable ([Verification](verification.md)). Evidence items stored in or addressed by that report are claims, not authority ([Verification](verification.md)).
- Any object not reachable from a log event is not committed evidence. A content digest verifies byte integrity only — not provenance, authorization, or a verdict.

---

## 3. Log Format, Signatures, Publication, and Enrollment (ADR-019)

### 3.1 Signed Hash Chain

- Each LF-terminated line of `.ata/log.jsonl` is a canonical JSON event containing:
  - `seq`: strictly sequential integer starting from `1`.
  - `prev`: `null` on `seq = 1`; otherwise the `sha256:` canonical digest of the previous event line (including its `sig`).
  - `sig`: `hmac-sha256:` followed by 64 lowercase hex digits.
- Writers emit canonical lines. `prev_digest` and `sig` cover the canonical serialization (ADR-015 item 9) of the parsed event with every member it holds; `sig` is computed over the canonical event without `sig` or trailing LF using a 32-byte random local key.
- A reader must not reject a log line solely because its on-disk text formatting is non-canonical, provided the parsed canonical digest and signature verify.

### 3.2 External Local Pin and Enrollment

- Store the 32-byte local HMAC key and the durable pinned head (`{seq, digest}`, schema `urn:ata-protocol:schema:head:0`) **outside** the project.
- Default local enrollment lookup (without an explicit authority directory) is bound to the canonical checkout path (`canonical_root`), never chosen by the project's current `project_id`.
- When an explicit authority directory is supplied via `--authority <dir>` or `ATA_AUTHORITY_DIR` (for example, when running `--env separate`), enrollment resolves by `session.project_id` instead of `canonical_root` so the same enrolled project can be verified from another checkout path or CI workspace using the portable authority directory (ADR-019, ADR-031).
- Child driver, operation, and checker process environments strip `ATA_AUTHORITY_DIR` and `XDG_DATA_HOME` so child processes do not inherit authority-directory pointers.
- Enrollment also pins the canonical digest of `.ata/session.json`. An altered session is invalid, and removing session metadata cannot bypass an existing pin.
- Initializing without prior state requires explicit user confirmation. A move or clone with existing state follows recovery, not fresh initialization.
- Initializing at an enrolled checkout path whose session metadata is missing fails with `invalid_state_file` and names the enrollment. The user either restores the metadata or removes that enrollment from the local authority first; implementations document where enrollments live.
- The local authority directory must resolve outside the checkout. Symbolic links in it are resolved as the operating system would resolve them when creating it, so `..` after a link leaves the link's target.

### 3.3 Event Types

| Event | Semantics |
| --- | --- |
| `discover` | Commits the complete set of distinct opaque units returned for the pinned session (as `{"id", "source"}` objects, or legacy bare unit ID strings for single-source logs), without an IDL. The latest trusted `discover` event determines the known units and their sources after restart. Rediscovery may remove a unit from that set or change its source, but does not erase its prior evidence. |
| `record` | Publishes original evidence for one unit or a batch of distinct units (`unit`, optional `source`, `baseline_digest`, and `approval` proposal ID when required). |
| `reproduce` | Records baseline reproduction on the original side (`unit`, `baseline_digest`, `original_revision`, optional `fingerprints_digest`, `original_observations_digest`, `at`), enabling `--env local` reuse at the same `original_revision` and `--env separate` gating and copy scan without original files on disk (ADR-031). |
| `propose` | Records a `re-record`, `set-contract`, or `set-policy` proposal. The kernel allocates unique proposal IDs (`p-<n>`) under the lock. |
| `approve` / `reject` | Records a user decision naming the proposal ID (`p-<n>`) and the canonical proposal-body digest (excluding `seq`, `prev_digest`, and `sig`). |
| `gate` | Records a verification gate attempt, its canonical report digest, and optional `revealed_digest` addressing a `revealed-batch:0` object when Phase 2 reveals a sealed batch (ADR-030). |
| `recover` | Authorizes a new trusted suffix after loss of history trust, naming the recovery reason and replaced pin (or `null`). |
| `snapshot` | Records the active tool snapshot descriptor (`snapshot_digest`, `urn:ata-protocol:schema:tool-snapshot:0`) stored in `.ata/objects/` and the prior `snapshot_digest` it `replaces` (`null` on initial `init` snapshot; prior digest on local user `ata snapshot` replacement). |

### 3.4 Durable Publication and Chain Verification

- **Publication order:** Durably publish new `.ata/objects/` files before appending to `.ata/log.jsonl`, and never overwrite existing objects. Make objects, log data, and directory entries durable in that order of publication. The durable log line is the commit point for a batch.
- **Tail handling:** Ignore an unterminated final line in `.ata/log.jsonl` and replace it on the next append. Any other unreadable line, broken `prev_digest` link, or wrong `seq` fails with `invalid_state_file`.
- **Pin advancement:** Never report a successful write until the external local pin has advanced to the new head.
- **Load verification:** Verify the entire chain from `seq = 1` and verify that it reaches the pinned head (subject to the recovery rules in Section 4). Verify local HMAC signatures from the start or from the latest authorized `recover` event. A fully authenticated tail may advance an earlier pin after an interrupted update. Any bad signature within the locally trusted suffix fails with `invalid_state_file`.

---

## 4. Recovery (ADR-019)

History trust is lost when any of the following occurs:

- `unknown-key`: no usable local key exists for the enrollment.
- `rollback`: the project log stops short of the locally pinned head.
- `fork`: the log entry at the pinned `seq` has a different digest than the pinned head.

**Consequences of lost trust:**
- No historical proposal, decision, baseline publication, or gate in the unauthenticated history retains authority.
- Refuse ordinary log writes and gating with `unauthenticated_history`.
- Read-only diagnostics may inspect historical bytes, but must clearly label them unauthenticated.

**Authorized recovery:**
- Only the user may explicitly authorize recovery through the local decision channel.
- The kernel appends a signed `recover` event naming the reason (`unknown-key`, `rollback`, or `fork`) and the replaced pin (or `null`), starting a new trusted suffix.
- A `recover` event can finish an interrupted pin update only if it verifies for this enrollment and names the still-held pin.
- Recovery neither activates any migration contract nor elects any baseline. After `recover`, only `revealed-batch:0` batches referenced by `gate` events in the new trusted suffix apply to a unit's effective visible baseline.

---

## 5. Baseline Publication and Baseline-Free Eligibility (ADR-019)

### 5.1 Baseline Publication Rules

- In a fresh enrollment, a unit's first baseline may be recorded without a separate approval.
- After recovery, **the first baseline publication in each unit requires explicit user approval**, even if the damaged or truncated log shows no earlier baseline.
- For any approval-required recording:
  1. The kernel stages the exact candidate baseline object without activating it.
  2. A `re-record` proposal binds the unit, candidate digest, and the trusted `record` event `seq` being replaced (or `null` if none exists in the trusted suffix after recovery).
  3. The local review displays the candidate and any available former baseline, clearly marking untrusted data or an unavailable former baseline.
  4. The subsequent `record` event must cite and consume that approval; under the lock, the kernel rechecks both the candidate digest and the previous `record` reference.
- Every later replacement of a baseline uses the same approval rule, even when the candidate bytes are identical. No replay or passing comparison can substitute for this approval.
- **Per-unit source staleness:** A baseline records the unit's `source` runtime. If rediscovery changes a unit's `source` from the `source` recorded in its active baseline, that baseline is stale and cannot verify the unit until a replacement baseline is recorded and approved.
- Reproduced baselines still require exact reproduction at gate time; passive observed baselines are identified as `observed` ([Verification](verification.md)).

### 5.2 Baseline-Free Eligibility

- An unavailable or untrusted baseline is **not** an absent baseline for `new-requirement`. After recovery, absence of a baseline from the remaining trusted log is also insufficient on its own.
- For each scenario proposed as baseline-free in a recovered unit:
  - That exact scenario must have a `new-requirement` rule in the candidate migration contract.
  - When approving that exact contract, the user must explicitly confirm treating the named scenario as baseline-free despite incomplete history.
- If a historical baseline for the scenario is known to exist but is unavailable or unauthenticated, restore or adopt it instead; never reclassify it as absent.
- Contract exclusions (`excluded`) never authorize baseline-free eligibility.

---

## 6. Contract Approval and Review (ADR-019)

### 6.1 Proposal and Scoping

- Any user, tool, or agent may submit a candidate migration contract. The kernel validates the document, stores it immutably, and appends a `propose` event for `set-contract` containing `unit`, `reason`, `prior_contract_digest` (`null` on first adoption), and `contract_digest`.
- The `unit` is the opaque ID of the selected unit under the pinned session; the candidate contract's `unit` must equal it.
- An exact scenario selector (`selector.scenario`) must resolve against the scenario and observation point declarations of either the unit's trusted baseline set or a stored scenario record whose address the proposal lists in `new_requirement_scenarios`; nothing else can be selected ([Verification](verification.md)).
- **Versioning:** First adoption in a trusted history has `prior_contract_digest: null` and may use any positive integer `revision`. Every subsequent revision must increment the active `revision` by exactly `1`. Changing comparison settings (`key_order`, `messages`, `error_native`) is a contract change just like changing a rule.

### 6.2 Local Review Requirements

The local review presentation must show:
- The unit, old and new contract digests, proposal digest, and field/rule diff.
- Flagged relaxations: relaxed comparison settings, added or widened `may-differ` permissions and `excluded` exclusions, and removals or replacements that weaken assertions where detectable; show all assertion changes.
- Warnings for: selectors covering every scenario at a point (omitting `scenario`), whole-point exclusions, permissions or exclusions covering a whole component or whole `result` branch, and selectors widened to an ancestor path.
- Explicit notice that an `excluded` exclusion also exempts its locations from baseline reproduction at the gate.
- For initial adoption: the full contract document, all exceptions, and any disabled comparisons.
- Public projections must never reveal hidden scenario IDs or grant access to private artifacts.

### 6.3 Decision Authority and Lifecycle

- **User-only decisions:** Only the user can `approve` or `reject` through the local decision channel; tools, orchestrators, MCP servers, and other clients cannot decide.
- Under `.ata/lock`, the kernel rechecks that the reviewed proposal digest matches and that the prior state (`prior_contract_digest`) is still current.
- The first trusted decision on a proposal is final; if a proposal becomes stale, a new proposal must be submitted.
- A decision must name the exact trusted proposal (`id` and `proposal_digest`), and only a trusted `approve` activates that candidate contract.
- The authenticated log approval binding the contract digest serves as the signature on the contract document; there is no stored trusted flag, detached signature, or portable approval.
- After a move, clone, or recovery, the same contract bytes may be proposed for initial adoption; the user must approve them locally and run the gate again.
- Any contract change invalidates prior verdicts — even for metadata-only (`x-`) edits — without changing any baseline.

---

## 7. Derived Unit Status (ADR-019)

Unit status is always derived from `.ata/log.jsonl` and current bindings, never read from a stored status field:

| Status | Derivation Rule |
| --- | --- |
| `discovered` | Known supported unit (in latest trusted `discover`) without an active trusted baseline. |
| `recorded` | Known supported unit with a trusted active baseline. |
| `verified` | Only when the **latest** trusted `gate` event for the supported unit passed and still binds the current inputs, selection, baseline publications, and active approved migration contract (if any). |
| `not-supported` | Known unit whose declared `source` is not accepted by `session.target` (`not supported by this target`) or does not match the session's `--source` pin (`not supported in this session`). Visible in `status`; never recorded or gated. |

- **Non-vacuity:** A gate whose report evaluates no behavioral assertion (a `preserve` comparison against a baseline, a `must-change` expectation, or a `new-requirement` on a selected observation point) cannot pass.
- An eligible baseline-free unit can transition directly from `discovered` to `verified` upon a passing gate with a satisfied approved requirement; `may-differ` permissions and `excluded` exclusions alone do not qualify.
- Unauthenticated history, loss of trust in the contract a gate bound, a later failed gate, a replaced baseline, or any changed input binding prevents a unit from remaining `verified`.
- Status outputs must report reasons, including when historical baselines or contracts exist on disk but are untrusted.

---

## 8. Trust Boundaries and Security Assumptions (ADR-019)

- **Authority split:** The kernel evaluates evidence and owns state; the user makes decisions. Tool code (drivers, codecs, translators, checkers) holds zero decision-making authority within ATA. It affects evidence, and that evidence is only as sound as the code that produced it.
- **Five independent trust properties:**
  1. **Provenance:** where the tool code came from.
  2. **Review:** whether anyone reviewed the code.
  3. **Approval:** whether the user approved its digest.
  4. **Integrity:** whether the history recording it is intact.
  5. **Isolation:** whether execution ran isolated from the baseline and the original implementation.
  None of these properties implies another, and neither pre-installing code nor writing it during the session settles any of them.
- **Limits of digest binding:** Binding declared implementations and inputs by digest does not attest what an unconfined runner or driver actually executed, nor whether it observed completely or honestly. A report whose digest matches a locally trusted `gate` event establishes what the kernel evaluated in that attempt, not that an unconfined runner or driver ran every input without fabrication or hidden retries.
- **Retries:** The runner is the host's built-in loop and sends each assigned scenario to the driver exactly once by construction, so no retry happens at the runner level. A retry inside a driver (running a scenario again and reporting only the attempt it prefers) is a documented gap: the kernel cannot detect it, and a record the driver writes about its own attempts is self-report.
- **Default tool snapshot and `--no-snapshot`:** By default, `init` snapshots the tool manifest and all referenced files into `.ata/objects/` and runs operations, drivers, and checkers from that snapshot. This prevents silent edits to a checkout (`--manifest`) or installed tool (`--tool`) from changing what executes mid-session without the user noticing. Replacing the snapshot requires the local-only `ata snapshot` command (never exposed by `ata-mcp`), which appends a signed `snapshot` event so gate verdicts report any replacement since `init`. Initializing with `--no-snapshot` opts out and executes live files directly: tool defaults (checkers, comparison settings, `may_differ` rules, and policy defaults) still run for local tool development, while gate verdicts and `ata confidence` report `snapshotted: false` (`tool: unpinned`) and `ran independently: unknown` (never `yes`; layer or checker failures still report `no`). Tool snapshotting strengthens input integrity and provenance across a session, but does **not** provide OS-level execution isolation.
- **Threat model and scope boundary (ADR-019, ADR-030, ADR-031):** ATA's independence layers are designed to catch agent reward hacking, overfitting, accidental original-side calls, copied source, and silent contract weakening across agent-facing surfaces — not to defend against a hostile process running as the same OS user.

| Threat | Mechanism and Scope |
| --- | --- |
| Recorded-answer lookup tables | Caught by record-time sealed fuzzed scenarios drawn and revealed on use at gate time (ADR-030) and optional static hidden partition. |
| Fitting visible results / overfitting | Caught by Phase 2 sealed batches (never exposed before draw) and static hidden partition. |
| Calling the original implementation | `--env local` stages a temp directory without `original_files`, `.git`, or `.ata` (`method: "temp-dir"`). `--env separate --authority <dir>` never invokes the original and verifies every `original_files` path is physically absent on disk (`method: "separate"`). Optional pinned `no-original-invocation` / `x-no-original-invocation` checkers add tool-specific checks. |
| Embedding or copying original source | Precomputed whitespace-normalized fingerprint copy scan over target workspace text and `prepared.*` / `target-artifact` binary byte runs (ADR-031). |
| Loosening contracts or gate policy | Local-only `decide` channel with relaxation diffs/warnings and HMAC-chained log; agents and MCP can only propose. |
| **Out of scope:** Obfuscated or paraphrased copy | Not caught by whitespace-normalized fingerprinting. |
| **Out of scope:** Hostile same-OS-user attacks / OS confinement | Same-user processes can read the local HMAC key, sealed storage, `.ata/objects/`, or absolute paths outside a temp directory. ATA intentionally omits OS-level sandboxing and SIGKILL locks. |
| **Out of scope:** Cryptographic authority hardening | Unspent sealed storage stays plain in the local authority directory; ATA intentionally omits HKDF/AES-GCM encryption at rest, salted leaf commitments, and `Event::Seal` log chains. |
| **Out of scope:** OS-user principal separation (Option C) | Out-of-band privilege separation between OS users is left to the host environment (for example, CI jobs running `--env separate`). |

- **CI spent-pool persistence (`--env separate`):** CI setups running `--env separate --authority <dir>` **must** persist the updated authority directory (including spent sealed-scenario state and pinned head) across runs so revealed sealed batches are not replayed as fresh.
- **Local key protection and isolation:** An agent running with unrestricted access as the same OS user can read the local HMAC key, read kernel-private sealed storage, edit the external pin, or impersonate the user; keep agents away from those capabilities when the guarantee matters. Session scope ([Tool Protocol](tool-protocol.md)) separates configuration, not privilege — it is not security isolation.
- **Sensitive data:** Captured observations can contain sensitive values; review recorded objects before committing them to version control.
