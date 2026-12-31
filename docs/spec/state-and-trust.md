# ATA Project State and Decision Trust

- **Status:** Accepted
- **Source ADRs:** ADR-011, ADR-019, ADR-030, ADR-031, ADR-034, ADR-035, ADR-036

This specification defines how ATA stores migration state in the migrated project, authenticates history with an external local pin, enforces decision authority, and separates evidence integrity from execution trust.

---

## 1. Project State Layout (ADR-011, ADR-019)

Migration state is stored as files inside the migrated project so it is versioned by Git and reviewable in pull requests, rather than hidden in a private kernel database.

Only the kernel writes migration state. Every kernel write or validation-and-publication operation holds the exclusive project lock `.ata/lock` for its full duration.

| Path | Schema / Format | Purpose and Rules |
| --- | --- | --- |
| `.ata/lock` | Advisory / OS lock file | Exclusive project lock held during every kernel operation. Never commit to Git. |
| `.ata/.gitattributes` | `* -text` | Written on initialization so checkouts on every platform preserve state file bytes without line-ending conversion. |
| `.ata/.gitignore` | Text | Written on initialization so Git ignores the lock, working files and temporary files. |
| `.ata/work/` | Working files | What `ata diff` remembers (its commands and options, and its last result), the generators saved with `ata add` (in `.ata/work/diff.json`), and the tool-use log (below). They are unsigned working files, not committed migration state: `ata --final` and `ata reproduce` read saved generators from `.ata/work/diff.json` to run independent `made_from: "generator"` sealed batches (binding each generator's content digest into `revealed-batch:0` provenance; [Verification](verification.md) §4.2), while no other working file affects any gate, comparison, decision, or derived unit status (Section 7), and deleting `.ata/work/` never alters already-committed ledger or evidence history. `ata` and the final report may show what they hold, always labelled as a working record. No hidden or unspent sealed input is written to them. Never commit to Git. |
| `.ata/session.json` | `urn:ata-protocol:schema:session:1` | Pins `project_id` (128 random bits as 32 lowercase hex digits), either `manifest_name` (shared manifest name) or `manifest` (project-relative manifest path, mutually exclusive with `manifest_name`), `target`, optional `source` (declared source pinned via `--source`), `snapshot` boolean (default `true`; `false` when initialized with `--no-snapshot`), and the target `workspace`, all fixed at enrollment before discovery. `ata start` selects the manifest via unified `--manifest <path-or-name>` (or generates one from `--old` / `--new`). `target` names one of the targets the manifest declares ([Protocol](protocol.md) §2.1), sent to manifest operations as `session.target` (alongside optional `session.source` when pinned). `ata start` takes the target from the caller, or the manifest's only target when it declares one, and refuses a target the manifest does not declare, a target that accepts none of the declared sources, or a `--source` pin not accepted by the target. A session pins exactly one target; another target is another session. `workspace` and `manifest` are project-relative; after resolving symbolic links `workspace` must remain inside the project and outside `.ata/`. Manifest operations receive these pinned values ([Protocol](protocol.md)). |
| `.ata/objects/<64 hex>` | Immutable canonical JSON or raw snapshot blobs | Content-addressed objects. Wire digests use `sha256:` plus 64 lowercase hex digits; the filename is the 64-digit hex part. JSON artifacts (including the `urn:ata-protocol:schema:manifest-snapshot:0` descriptor) store and hash the canonical text of ADR-015 item 9; raw manifest snapshot files store and hash their raw bytes. On read, a JSON object whose bytes are not its canonical text, or any object whose SHA-256 differs from its address, fails with `invalid_state_file`. |
| `.ata/log.jsonl` | `urn:ata-protocol:schema:log:0` | Append-only LF-delimited log and the sole authoritative history. Commit `.ata/session.json`, `.ata/log.jsonl`, and public `.ata/objects/` files with the target; never commit `.ata/lock` or temporary files. |

**Tool-use log:** `.ata/work/tools.jsonl` shows which commands were used and what came of them.

- Each finished `ata start`, `ata add`, `ata diff`, `ata --final`, `ata inputs` and bare `ata` adds one line with the time, the command, the unit and the outcome. A line holds no arguments, inputs, paths or values of variables.
- When the line cannot be written, the command still succeeds.
- The report of `ata --final` sums the log up for each command and says what came after a failed check ([Verification](verification.md) §4.4).
- **It is not protected.** It is unsigned, and whoever can write to the project can change or delete it. It also shows only the use of these commands, not what else an agent ran. So the report calls it a working record, and nothing is decided from it. Only the signed log (Section 3) proves which gates ran.

**Saved generators:** `ata add COMMAND --as generator` saves a generator command in `.ata/work/diff.json` that makes inputs for `ata diff` (with `ATA_SEED=0`) and for `ata --final` / `ata reproduce` (as an independent `made_from: "generator"` sealed batch with a fresh secret CSPRNG `ATA_SEED`, binding its content digest in `revealed-batch:0` provenance; [Verification](verification.md) §4.2), and `--remove` forgets it again. A command that is not saved is an error, which lists the saved ones.

**Hidden arm and sealed scenario confidentiality:** Data that reveals a hidden arm must stay kernel-private, including artifacts reachable through baseline, migration contract, proposal, or object reads. Sealed fuzzed scenarios (ADR-030) that the final check or `reproduce` has made and no gate has revealed yet are likewise kept in plain kernel-private storage outside `.ata/` inside the local authority directory (keyed by `(enrollment, unit, root)`, where `root` is the active baseline's root (Section 5.3), and portable via `--authority` / `ATA_AUTHORITY_DIR`), never under `.ata/objects/` until revealed on use at a gate. Public inputs may have hidden membership, but do not qualify for a policy that requires secret inputs ([Verification](verification.md)).

This confidentiality holds for agent-facing results (MCP and the commands that answer on the agent channel, Section 8), not against child processes or anything else running as the same OS user. Under `--env local`, the gate stages a temporary directory holding only the target workspace, the manifest's `shared_files` and bound manifest files (without `original_files`, `.git`, or `.ata`) and reports `execution_isolation: {method: "temp-dir", original_absent_checked}` ([Verification](verification.md)); under `--env separate --authority <dir>`, the gate runs in a separate environment where `original_files` are physically absent on disk and reports `execution_isolation: {method: "separate", original_absent_checked}`. Neither mode provides OS-level confinement against a hostile same-OS-user process that reads the recorded baseline in `.ata/objects`, the local key directory, or external paths directly.

---

## 2. Evidence Addressing and Separation (ADR-019)

The kernel addresses scenario, baseline, migration contract, plan, target observation, and report artifacts by canonical digest:

- A stored scenario record's object address hashes the full record; `scenario_id` hashes only its body (ADR-016).
- Observations are keyed strictly by `(scenario_id, point)`, never by capture order or step index.
- **Original-only baseline identity:** Baselines bind only original inputs and revision for the unit's declared `source` (the `source` name, `sources.<S>.driver` and its recording configuration and dependencies, the source's `required_commands` and the stdout their checks printed at recording, scenario and observation point declarations, original observations, and recording provenance; [Protocol](protocol.md) §5.3 lists the bound inputs). Neither the target, unrelated sources, the contract, nor the whole two-sided manifest is part of a baseline's identity, so the same original inputs, recorded in the same order, yield the same baseline identity in every target's session; each gate binds its own target revision.
- **Separation of evidence sources:** Baseline observations, contract expectations, and target observations remain distinct records at all times.
- **Report addressing:** A signed `gate` event addresses its canonical report by digest. The report in turn addresses the plan, full target observation records, baseline set, and approved contract as applicable ([Verification](verification.md)). Evidence items stored in or addressed by that report are claims, not authority ([Verification](verification.md)).
- Any object not reachable from a log event is not committed evidence. A content digest verifies byte integrity only — not provenance, authorization, or a verdict.

---

## 3. Log Format, Signatures, Publication, and Enrollment (ADR-019)

### 3.1 Signed Hash Chain

- Each LF-terminated line of `.ata/log.jsonl` is a canonical JSON event containing:
  - `seq`: strictly sequential integer starting from `1`.
  - `prev_digest`: `null` on `seq = 1`; otherwise the `sha256:` canonical digest of the previous event line (including its `sig`).
  - `sig`: `hmac-sha256:` followed by 64 lowercase hex digits.
- Writers emit canonical lines. `prev_digest` and `sig` cover the canonical serialization (ADR-015 item 9) of the parsed event with every member it holds; `sig` is computed over the canonical event without `sig` or trailing LF using a 32-byte random local key.
- A reader must not reject a log line solely because its on-disk text formatting is non-canonical, provided the parsed canonical digest and signature verify.

### 3.2 External Local Pin and Enrollment

- Store the 32-byte local HMAC key and the durable pinned head (`{seq, digest}`, schema `urn:ata-protocol:schema:head:0`) **outside** the project.
- Default local enrollment lookup (without an explicit authority directory) is bound to the canonical checkout path (`canonical_root`), never chosen by the project's current `project_id`.
- When an explicit authority directory is supplied via `--authority <dir>` or `ATA_AUTHORITY_DIR` (for example, when running `--env separate`), enrollment resolves by `session.project_id` instead of `canonical_root` so the same enrolled project can be verified from another checkout path or CI workspace using the portable authority directory (ADR-019, ADR-031).
- The default place of a checkout's key has another layout than an explicit authority directory. When the given directory holds this checkout's key in the default layout and nothing for the project, every command, `recover` included, refuses it with `invalid_request` before it writes anything, and says to leave the option and the variable out.
- Child driver, operation, and checker process environments strip `ATA_AUTHORITY_DIR` and `XDG_DATA_HOME` so child processes do not inherit authority-directory pointers.
- Enrollment also pins the canonical digest of `.ata/session.json`. An altered session is invalid, and removing session metadata cannot bypass an existing pin.
- Starting without prior state asks for no confirmation, so an agent can run `ata start`. A new enrollment trusts nothing that was there before and approves nothing. The answer names the manifest, folders and defaults that were chosen, so that the user can check them. A move or clone with existing state follows recovery, not a fresh start.
- **One migration per project folder:** A project folder has one session. `ata start` never replaces a session with another one. Two migrations at the same time use two project folders, each with its own `ata start`. Their state, enrollment and lock are then separate, so neither sees the inputs, results or evidence of the other.
- Initializing at an enrolled checkout path whose session metadata is missing fails with `invalid_state_file` and names the enrollment. The user either restores the metadata or removes that enrollment from the local authority first; implementations document where enrollments live.
- The local authority directory must resolve outside the checkout. Symbolic links in it are resolved as the operating system would resolve them when creating it, so `..` after a link leaves the link's target.

### 3.3 Event Types

| Event | Semantics |
| --- | --- |
| `discover` | Commits the complete set of distinct opaque units returned for the pinned session (as `{"id", "source"}` objects, or legacy bare unit ID strings for single-source logs). The latest trusted `discover` event determines the known units and their sources after restart. Rediscovery may remove a unit from that set or change its source, but does not erase its prior evidence. |
| `record` | Publishes original evidence for one unit or a batch of distinct units (`unit`, optional `source`, `baseline_digest`, optional `approval`, the proposal ID when approval is required, and optional `extends`, the digest of the baseline that an addition extends, or `null` when the entry holds a unit's first inputs and somebody gave or chose them (Section 5.3)). `added` accompanies `extends` and lists the new `scenario_id`s in recording order. An entry with `approval` never extends a baseline: beside it, `extends` can only be `null`, for the first baseline after a recovery (Section 5.1). |
| `reproduce` | Records baseline reproduction on the original side (`unit`, `baseline_digest`, `original_revision`, optional `fingerprints_digest`, `original_observations_digest`, `at`), appended once any sealed batches for a gate without the original are stored ([Verification](verification.md) §5), enabling `--env local` reuse at the same `original_revision` and `--env separate` gating and copy scan without original files on disk (ADR-031). |
| `propose` | Records a `re-record`, `remove-inputs`, `set-contract`, or `set-policy` proposal. The kernel allocates unique proposal IDs (`p-<n>`) under the lock. |
| `approve` / `reject` | Records a decision naming the proposal ID (`p-<n>`) and the canonical proposal-body digest (excluding `seq`, `prev_digest`, and `sig`). An `approve` made under a decision mode names it in `mode` (`auto` or `skip`, Section 6.4). Without `mode` the user decided. A `reject` never has it. |
| `mode` | Records that the user set the project's decision mode (`mode`: `ask`, `auto`, or `skip`, Section 6.4). |
| `gate` | Records a verification gate attempt, its canonical report digest, optional `revealed_digest` addressing a `revealed-batch:0` object when Phase 2 reveals sealed scenarios (ADR-030), and optional `forced: true` (omitted when not forced) when `--again` forced a rerun with unchanged bound inputs ([Verification](verification.md) §4.4). The stored batches are removed only after this event is committed. |
| `rerun-refused` | Records that the agent channel requested `--again` on a unit while nothing bound had changed under decision mode `ask` (`unit`, `at`, `mode: "ask"`), so the gate returned the last answer without running again and reports list the refused request ([Verification](verification.md) §4.4). |
| `recover` | Authorizes a new trusted suffix after loss of history trust, naming the recovery reason and replaced pin (or `null`). |
| `snapshot` | Records the active manifest snapshot descriptor (`snapshot_digest`, `urn:ata-protocol:schema:manifest-snapshot:0`) stored in `.ata/objects/` and the prior `snapshot_digest` it `replaces` (`null` for the first snapshot by `ata start`; prior digest on local user `ata snapshot` replacement, when `ata start --again` updates a manifest that `ata start` generated, or when a confirmed `ata recover` pins the copy from before the recovery again (Section 4)). The prior digest is that of the last snapshot in the chain, trusted or not, and `null` when the log holds none. Pinning the same copy again after a recovery is not counted as a replacement. |

### 3.4 Durable Publication and Chain Verification

- **Publication order:** Durably publish new `.ata/objects/` files before appending to `.ata/log.jsonl`, and never overwrite an existing object whose bytes match its address. One whose bytes do not match is damaged; publishing the same address again replaces it. Make objects, log data, and directory entries durable in that order of publication. The durable log line is the commit point for a batch.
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
- Only the user may explicitly authorize recovery through the local decision channel, in a terminal (Section 8).
- The kernel appends a signed `recover` event naming the reason (`unknown-key`, `rollback`, or `fork`) and the replaced pin (or `null`), starting a new trusted suffix.
- A `recover` event can finish an interrupted pin update only if it verifies for this enrollment and names the still-held pin.
- Recovery neither activates any migration contract nor elects any baseline, and it ends any decision mode: `ask` is in force again (Section 6.4). The reply names the command that records each unit again (Section 5.1). After `recover`, only `revealed-batch:0` batches referenced by `gate` events in the new trusted suffix apply to a unit's effective visible baseline.

**The pinned copy of the manifest:** The `snapshot` event that names the copy is part of the history that lost its trust, and anyone who can write to the project can make it name another one. So nothing from a copy that the trusted history does not name ever runs.

- **While the history is not trusted,** every command that could run something refuses with `unauthenticated_history` and names `ata recover`. `ata` alone runs nothing and still answers.
- **What the person sees:** Before asking for the confirmation, `ata recover` shows the copy that the untrusted log names last: the manifest, the commands (the old and the new program for a manifest that `ata start` generated, every command that the session can run for another one), the project files the programs get, where the whole pinned manifest can be read, and every place where the copy differs from the files that are there now. It always names the folder of the new program, the target and the source of the session. After the commands and project files it shows every other member of the manifest that has a value, apart from the sections of other targets, as its JSON, also a member that ATA does not know. When the copy and the files are the same, it says that both may have been changed and that the person has to know these commands. It runs nothing for this and cuts nothing off. All of it is read from the loaded copy that would run. Every character that a person cannot see or cannot tell from a space, or that changes the direction of the text, is shown escaped.
- **One place for every file:** A copy whose descriptor lists a file that resolves to the place of the manifest, or two files that resolve to one place, is refused wherever a copy is read. The manifest is written last, and no file is written over another.
- **What the confirmation binds:** The session document and the copy that the log names, or without a snapshot the live manifest, as they were shown. They are compared again under the lock that the `recover` event is written under. When one of them has changed, the recovery is refused and nothing is recorded.
- **Confirming the copy:** The typed `recover` starts the new trusted suffix and then appends a trusted `snapshot` event with the digest of the copy that was shown. Work goes on without `ata snapshot`. The typed `recover-only` starts the suffix without the copy.
- **Without a confirmed copy,** because the person did not confirm it, because it is missing or damaged, or because the recovery was interrupted or made by an older version, every command refuses with `unauthenticated_history`, `ata start --again` with commands included, and names `ata snapshot`. That command pins the files that are there now, for the user only (Section 8). `ata recover` says this when it cannot read the copy.
- **Session without a snapshot:** With `--no-snapshot` there is no copy, and the live files run as before. `ata recover` shows what the live files run now and says that they are live. When the session says that there is no snapshot but the log holds a `snapshot` event, trusted or not, every command and `ata recover` refuse with `unauthenticated_history` and say to set `snapshot` in `.ata/session.json` back to `true`.

---

## 5. Baseline Publication and Baseline-Free Eligibility (ADR-019)

### 5.1 Baseline Publication Rules

- In a fresh enrollment, a unit's first baseline may be recorded without a separate approval.
- **Stable results only:** An input is recorded for the first time only when two runs on the original agree (Section 5.3). `record` refuses a unit with an unstable input: it would fail every later baseline reproduction. The reply names an input that is new in this request. For recorded inputs an agent-facing reply gives only their number, since some of them may be hidden.
- **Values that change on every run:** When a recording, or an addition of inputs (Section 5.3), is refused because two runs differ, ATA runs the original twice more and looks for paths whose leaf values differ but keep their type. It proposes one contract with `match-type` rules ([Verification](verification.md) §3.6) for them, which keeps the active and pending rules, and records again. The proposal is an ordinary `set-contract` proposal (Section 6). ATA proposes only values inside a list or map, and never `$bytes`, an extension value, or the whole `status` or `body` of an HTTP answer: their type says next to nothing about them, so such a rule would check nothing. When anything else differs, in type, length or presence for example, the refusal stands and nothing is proposed. The same holds where an approved rule already decides about the path or a value around it. A path that the user rejected is never proposed again. A pending rule that cannot be in the same contract is left out, and the proposal names it.
- After recovery, **the first baseline publication in each unit requires approval** (Section 6.3), even if the damaged or truncated log shows no earlier baseline.
- For any approval-required recording:
  1. The kernel stages the exact candidate baseline object without activating it.
  2. A `re-record` proposal binds the unit, candidate digest, and the trusted `record` event `seq` being replaced (or `null` if none exists in the trusted suffix after recovery).
  3. The local review displays the candidate and any available former baseline, clearly marking untrusted data or an unavailable former baseline.
  4. The subsequent `record` event must cite and consume that approval; under the lock, the kernel rechecks both the candidate digest and the previous `record` reference. A candidate whose `revision` is no longer the original's current one is stale and is never published.
- **First recording after a recovery from given inputs:** The pool file of a migration that `ata start` generated is empty, so after a recovery there is nothing to record. `ata start --inputs FILE` (or `--samples DIR`) then gives the inputs, and the replies to `ata recover` and `ata start` name this command. The kernel runs the inputs on the original as in any first recording and stages the result as a `re-record` proposal under the steps above. The unit has no baseline until the user approves it. The pool file stays empty, and the manifest snapshot does not change. The `record` event that publishes it has `extends: null` and `added` beside `approval`, so none of these inputs is ever eligible for the hidden partition: whoever gave them knows them. The kernel writes this form for every first baseline after a recovery whose inputs are not exactly those of the pool, inputs left out of the pool (Section 5.3) included. An `approval` alone, as in older logs, stays valid and leaves the inputs eligible.
- **Recording a unit that already has a baseline:** `record` runs every scenario of the unit's active trusted baseline `A`, whether or not the pool still lists it, and every new input of the pool (Section 5.3). The recording *keeps* `A` when both of the following hold:
  1. It has the same `source` and the same original `revision`, which does not cover the scenario pool ([Protocol](protocol.md) §5.3), and its `required_commands` results reproduce those of `A` ([Verification](verification.md) §4.3).
  2. Its observations for the scenarios of `A` reproduce the records of `A` under the reproduction comparison rules of [Verification](verification.md) §4.3, including the active contract's `excluded` and `match-type` rules and those from current undecided `set-contract` proposals for that unit. No comparison, `reproduce`, or `gate` uses undecided rules — the gate still counts those locations until the user approves the proposal.

  | Recording | Condition | Effect |
  | --- | --- | --- |
  | Unchanged | Keeps `A` and has no new input (Section 5.3). | Publishes nothing and stages no proposal. `A` stays active with its own records, and a current gate stays current. |
  | Addition | Keeps `A`, has at least one new input, and meets every condition of Section 5.3. | Extends `A` without approval. |
  | Replacement | Does not keep `A`. | Needs approval as above. The kernel writes the proposal's `reason`: the condition that failed, how many recorded results change, and how many inputs, those revealed by a gate included, would no longer be compared. It names no scenario. |

- **Commands:** `ata start` makes the first recording. When the original has changed since, ATA says so and names `ata start --again`, which records it again under the rules above. The option asks for a recording and is not a decision: replacing recorded results still needs the approval. For a migration whose manifest `ata start` generated, `ata start --again` with updated commands (`--old`, `--new`, `--build`, `--shared`, `--pass-env`, `--timeout-seconds`, `--memory-mb`) may update that generated manifest and replace the session's manifest snapshot while keeping the original and target folders fixed: a change to the new side takes effect immediately and makes earlier gates stale, while a change to the old side or shared files records again under the rules above. The replacement appends a signed `snapshot` event so reports state how often the setup changed (`replacement_count`). Changing setup via `ata start --again` is refused for manifests that `ata start` did not generate; `ata snapshot` stays user-only.
- **A replacement never interrupts the work:** Until it is approved, `A` stays the active baseline with its own records. Editing the target, `ata diff`, and every other command go on; only the gate cannot pass while the original no longer reproduces `A`. The reply names what changed in the original and says that restoring it settles the matter without a decision. Before staging a replacement, the kernel runs the recording again and stages nothing when the two runs disagree, so that an unstable result is reported as such and is never put to the user as a change. Under the decision mode `skip`, `record` stages, approves and publishes the replacement in one call (Section 6.4).
- **Review of a replacement:** It lists the recorded results that change and every revealed input ([Verification](verification.md) §4.1) that would leave the effective visible baseline, so that an input that failed at a gate is never dropped unnoticed.
- A changed original `revision` is a replacement even when every recorded result is the same: the recording shows nothing about inputs that nobody has recorded yet, and later additions would take their expected results from the changed original.
- No replay or passing comparison can substitute for the approval of a replacement.
- **Pool and baseline:** The baseline holds its scenarios itself, so it decides which recorded inputs count, not the pool file:
  - Deleting a recorded input from the pool changes nothing. The input is still compared and gated, and nobody is asked. Only an approved removal (Section 5.4) takes it out.
  - An input of the pool that is neither recorded, revealed, removed, nor listed in `new_requirement_scenarios` of the active contract makes the baseline stale: it cannot verify the unit until an addition records that input. When an undecided `set-contract` proposal lists the input as a new requirement, the reason names that proposal.
  - Pool order does not matter.
- **Per-unit source staleness:** A baseline records the unit's `source` runtime. If rediscovery changes a unit's `source` from the `source` recorded in its active baseline, that baseline is stale and cannot verify the unit until a replacement baseline is recorded and approved.
- Reproduced baselines still require exact reproduction at gate time, except where an approved rule relaxes it ([Verification](verification.md) §4.3); passive observed baselines are identified as `observed` ([Verification](verification.md)).

### 5.2 Baseline-Free Eligibility

- An unavailable or untrusted baseline is **not** an absent baseline for `new-requirement`. After recovery, absence of a baseline from the remaining trusted log is also insufficient on its own.
- For each scenario proposed as baseline-free in a recovered unit:
  - That exact scenario must have a `new-requirement` rule in the candidate migration contract.
  - When approving that exact contract, the user must explicitly confirm treating the named scenario as baseline-free despite incomplete history.
- If a historical baseline for the scenario is known to exist but is unavailable or unauthenticated, restore or adopt it instead; never reclassify it as absent.
- Contract exclusions (`excluded`) and `match-type` rules never authorize baseline-free eligibility.

### 5.3 Adding Inputs

Any client, including an agent, may add inputs to a unit at any time without approval. An addition can only make verification stricter: it never removes an input and never changes a recorded result.

- **Where added inputs live:** `add_inputs` ([Verification](verification.md) §5) takes the inputs in the request and publishes them, with their results, in the extended baseline under `.ata/objects/`. It writes no pool file and does not replace the manifest snapshot, so an addition never touches a manifest, and neither a later `ata snapshot` nor an edited pool file can lose an added input. In a session where the pool file itself gained inputs, `record` adds them under the same rules.
- **New inputs:** An input is new when its `scenario_id` is neither in the active baseline nor in a trusted revealed batch that applies to it. `record` also passes over removed inputs of the pool (Section 5.4) and those listed in `new_requirement_scenarios` of the active contract or of an undecided `set-contract` proposal, so that such a proposal does not stop the recording of the others. Only `scenario_id` ([Data Model](data-model.md) §2.4) decides this:
  - An input whose `scenario_id` is already recorded or revealed is not recorded again, and its earlier result stays. The reply is the same whether or not that scenario is hidden.
  - A body that differs in any member, `x-` members included, is another input, even if it makes the program do the same thing.
- **Recording only the new inputs:** The original runs the new inputs twice; `add_inputs` runs nothing else. The addition succeeds only when:
  - the unit's `source` is that of the active baseline;
  - the original `revision` equals that of the active baseline before and after each run, and the `required_commands` results reproduce the recorded ones;
  - both runs return exactly one usable record per declared `(scenario_id, point)`; a `result.error` is an ordinary result;
  - the second run reproduces the first under the comparison rules of [Verification](verification.md) §4.3, including the active contract's `excluded` and `match-type` rules and those from current undecided `set-contract` proposals for that unit (no comparison, `reproduce`, or `gate` uses undecided rules; the gate still counts those locations until the user approves the proposal). The records of the first run are published.
- **Refusals:** `add_inputs` refuses the whole request, publishes nothing, and names the units, inputs or proposal concerned when:
  - a condition above fails. When the original changed, the reply says to restore it: a new input must not take its expected result from another original than the recorded ones did;
  - a new input declares an observation component the target does not support;
  - an approved `re-record` proposal of the unit is not yet published and is still current (Section 5.1), because the addition would discard the user's decision. The reply says to run `ata start --again` first, which publishes it without another decision;
  - an input is listed in `new_requirement_scenarios` of the active contract or of an undecided `set-contract` proposal;
  - the unit has no baseline and its pool holds an input that `record` would record. The reply says to run `ata start` first, so that the requester cannot choose which inputs the first baseline starts from;
  - the unit has no active trusted baseline and its first one needs approval because of a recovery. The reply names the recording that stages it (Section 5.1).
- **Pending proposals do not block:** Except for the scenarios that a `set-contract` proposal lists as new requirements, an undecided proposal never blocks an addition. An addition makes an undecided `re-record` proposal stale. It leaves `remove-inputs`, `set-contract` and `set-policy` proposals current.
- **Lost contract proposals:** When the document of an undecided `set-contract` proposal cannot be read, any new input may be one of its new requirements. `record` and `add_inputs` then refuse to record a new input of that unit. The reply names the proposal and says to restore the document or to let the user reject the proposal. A recording without new inputs goes on.
- **Requirements stay requirements:** No baseline, first ones included, may be published without approval if it contains a scenario listed in `new_requirement_scenarios` of the unit's active contract or of an undecided `set-contract` proposal. The contract decides the expected result of that scenario; the original's result must not take its place.
- **Extended baseline:** The published set has the `unit`, `source`, `revision`, and `required_commands` of the active baseline. Its `scenarios` are those of the active baseline in their order, followed by the new ones in request order (pool order for `record`); the records of the active baseline are copied unchanged.
- **Publication:** Under one hold of the lock, the kernel validates the whole request, then appends one `record` event whose entries carry `extends`. A request with nothing new appends no event.
- **Reading an extension:** In the trusted suffix, a non-null `extends` must name the unit's active trusted baseline at that point of the log, and `null` is valid only when the unit has none, with an `approval` too. The kernel publishes an extension only after checking that the set is the one it extends, unchanged, followed by exactly the `added` scenarios and their records, with the same `unit`, `source`, `revision`, and `required_commands`. The signed entry and the content digests keep that result, so reading state needs only the active set and the set at its root, however many additions lie between them. The `scenario_id`s of the active set must be those at the root, plus the added and without the removed ones since then; anything else fails with `invalid_state_file`.
- **Lost objects:** A set between the root and the active one, or under an earlier root, is not needed and may be missing. When an earlier revealed batch cannot be read, no scenario is eligible for the hidden partition (Section 6.2 of [Verification](verification.md)). When the active set or its root is missing or damaged, the unit cannot be verified. When the original still gives exactly the lost active set, `record` stores it again and nothing else changes; otherwise it stages a replacement. Its review says that the former baseline is unavailable, lists every recorded or revealed input that is still known and missing from the candidate, and warns when others may be missing that cannot be listed. While any revealed batch of a unit cannot be read, no sealed scenario is made for it, since an input that was already seen could be taken for an unseen one.
- **Root:** The root of a baseline publication is the root of the publication it was made from when it is an addition to a baseline or an approved removal, and otherwise the publication itself. It is identified by the `seq` of that `record` event, not by a digest: the same bytes published again by an approved replacement have a new root. So neither an addition nor a removal changes the root, while an approved replacement sets a new one.
- **What carries over:** Everything bound to the root or to the unit stays in force after an addition, without being copied or rewritten:
  - revealed batches, so inputs that failed at a gate stay in the effective visible baseline;
  - stored sealed batches that no gate has revealed yet;
  - the hidden partition, or its absence before the first draw ([Verification](verification.md) §6.2);
  - the approved migration contract and gate policy. A rule without `scenario` covers added inputs like all others.
- **No sealed scenarios:** Neither a recording nor an addition makes any, so both stay quick. The final check makes them once the visible inputs pass: one batch from the inputs of the root that are still in the baseline, and another from the inputs added later ([Verification](verification.md) §4.2). For a unit that started without inputs, the root holds the first inputs that were added, so the first batch is made from those.
- **What does not carry over:** An addition is a baseline publication, so an earlier passing gate of that unit is no longer current. Gates of other units are not affected. A `reproduce` event covers only the baseline it names; `--env separate` needs a new one after an addition, which also makes a sealed batch from the added inputs.
- **Starting without inputs:** A unit's pool may be empty or hold only scenarios listed in `new_requirement_scenarios` of the active contract or of an undecided `set-contract` proposal. Recording such a unit publishes nothing, the unit stays `discovered`, and the reply says that it has no inputs and how to add one. Other units in the same request are recorded as usual. Adding the first inputs records the unit's first baseline under Section 5.1, without approval in a fresh enrollment. Its `record` entry has `extends: null`, and none of its scenarios is eligible for the hidden partition, because whoever added them knows them.
- **Inputs left out of a first recording:** When the first recording of a unit passes over inputs of the pool because the active contract or an undecided `set-contract` proposal declares them new requirements, its `record` entry has `extends: null` and `added` too. So none of its scenarios is eligible for the hidden partition. Otherwise whoever made the proposal could choose what is hidden.
- **After recovery:** Added inputs are part of the former baseline, which is no longer trusted. The review of the first baseline after recovery lists every input that the candidate lacks and that an available former baseline held or a removal in the unauthenticated log took out, marked as untrusted.

### 5.4 Removing Inputs

Only an approval removes a recorded input, because a removal can hide a difference. Asking for one never interrupts the work, and a removed input stays listed in every later report ([Verification](verification.md) §4.5).

- **Proposal:** Any client may submit a `remove-inputs` proposal with the `unit`, a `reason` and a nonempty list `scenario_ids`. The kernel sorts the list and records it with `root`, the `seq` that identifies the active baseline's root (Section 5.3). Every listed scenario must be in the active baseline, and at least one other must remain. The reply never says whether a listed scenario is hidden. A revealed scenario cannot be removed; an approved contract rule covers it instead.
- **While it is undecided:** The inputs keep counting everywhere, the gate included.
- **Review:** It shows the reason, each input with its recorded result, and every rule of the active contract that names one of them and would no longer apply.
- **Approval:** Under one hold of the lock, the kernel appends the `approve` event and then a `record` event whose entry cites it. The published set is the active baseline without the listed scenarios and their records; the rest is copied unchanged, and nothing runs. If the kernel stops between the two events, the next command that writes to the unit completes the removal first. The kernel checks before publishing that the set is exactly that; readers check its `scenario_id`s as in Section 5.3.
- **Staleness:** The proposal is stale when the unit's root is no longer `root`, when a listed scenario is no longer in the active baseline, or when no scenario would remain. Additions and other removals do not make it stale otherwise.
- **Effect:** The root stays, so revealed batches and stored sealed batches stay in force. Removing a scenario that was eligible for the hidden partition changes the eligible set, so the partition is fixed again; what was hidden stays hidden ([Verification](verification.md) §6.2). An earlier passing gate is no longer current.
- **A removed input stays removed:** The kernel ignores it in the pool until an `add_inputs` request names it again; it is then a new input.

---

## 6. Contract Approval and Review (ADR-019)

### 6.1 Proposal and Scoping

- Any user, component, or agent may submit a candidate migration contract. The kernel validates the document, stores it immutably, and appends a `propose` event for `set-contract` containing `unit`, `reason`, `prior_contract_digest` (`null` on first adoption), and `contract_digest`.
- The `unit` is the opaque ID of the selected unit under the pinned session; the candidate contract's `unit` must equal it.
- An exact scenario selector (`selector.scenario`) must resolve against the scenario and observation point declarations of the unit's trusted baseline set, a trusted revealed batch that applies to it, or a scenario embedded in the candidate's `new_requirement_scenarios`; nothing else can be selected ([Verification](verification.md)).
- **Versioning:** First adoption in a trusted history has `prior_contract_digest: null` and may use any positive integer `revision`. Every subsequent revision must increment the active `revision` by exactly `1`. Changing comparison settings (`key_order`, `messages`, `error_native`) is a contract change just like changing a rule.

### 6.2 Local Review Requirements

The local review presentation must show:
- The unit, old and new contract digests, proposal digest, and field/rule diff.
- Flagged relaxations: relaxed comparison settings, added or widened `may-differ` and `match-type` permissions and `excluded` exclusions, and removals or replacements that weaken assertions where detectable; show all assertion changes.
- Warnings for: selectors covering every scenario at a point (omitting `scenario`), whole-point exclusions, permissions or exclusions covering a whole component or whole `result` branch, and selectors widened to an ancestor path.
- Explicit notice that an `excluded` exclusion also exempts its locations from baseline reproduction at the gate, and that a `match-type` rule reduces reproduction there to the type.
- For initial adoption: the full contract document, all exceptions, and any disabled comparisons.
- For every contract or policy proposal: the rules, relaxed settings and weakened policy that are still in force and were accepted under a decision mode. The user's approval covers the whole document, so the user has to see them.
- The reason, labelled "Reason given by the proposer, not checked". A reason that the kernel wrote (Section 5.1) does not get this label.
- For every contract proposal: what ATA itself saw, next to that reason. `ata decide` shows for each rule on how many inputs the last check saw a difference that the rule covers, and one example with its input, the old output and the new output.
  - **Source:** only the report of the unit's latest trusted gate, and in it only inputs that `agent_inputs` returns now ([Verification](verification.md) §5). So a hidden or an unused sealed input is never the example and is not counted. The last result of `ata diff` is never used, because it is unsigned (Section 1).
  - **Stale gate:** the card says that the example is from before the last change.
  - **No gate yet:** the card says that no check has run and names `ata --final`.
  - **Relaxed comparison settings:** the card says that no example can be shown for one input, unless the report has one.
  - `ata decide` never runs a program to find an example.
- Public projections must never reveal hidden scenario IDs or grant access to private artifacts.

The review of a decided proposal compares with the state the proposal replaced, not with today's, so it still shows what was decided. Text that comes from a proposal is shown with control characters escaped, so that it cannot hide or imitate a line of the review.

### 6.3 Decision Authority and Lifecycle

- **User-only decisions:** Only the user can `approve` or `reject` through the local decision channel; components, manifests, custom workflows, MCP servers, and other clients cannot decide. The user can decide in advance by setting a decision mode (Section 6.4). An **approval** in this specification is a trusted `approve` event of either kind, and "user-approved" includes both.
- **An undecided proposal changes nothing and stops nothing.** Every client goes on working, in every mode. The contract, policy and baseline in force stay in force, so the stricter rule still counts; the gate runs under them, and its report lists what waits ([Verification](verification.md) §4.5). Only an input that an undecided contract declares a new requirement is not recorded meanwhile (Section 5.3). The local decision channel can show all waiting proposals one after another, so that the user decides once, at the end.
- Under `.ata/lock`, the kernel rechecks that the reviewed proposal digest matches and that the prior state (`prior_contract_digest`) is still current.
- The first trusted decision on a proposal is final; if a proposal becomes stale, a new proposal must be submitted.
- A decision must name the exact trusted proposal (`id` and `proposal_digest`), and only a trusted `approve` activates that candidate contract.
- The authenticated log approval binding the contract digest serves as the signature on the contract document; there is no stored trusted flag, detached signature, or portable approval.
- After a move, clone, or recovery, the same contract bytes may be proposed for initial adoption; they need a new local approval and a new gate.
- Any contract change invalidates prior verdicts — even for metadata-only (`x-`) edits — without changing any baseline.

### 6.4 Decision Modes (ADR-034)

The user sets one mode per project. It says which proposals take effect without waiting for the user:

| Mode | `set-contract` | `remove-inputs`, `set-policy`, `re-record` |
| --- | --- | --- |
| `ask` (default) | waits for the user | waits for the user |
| `auto` | takes effect at once | waits for the user |
| `skip` | takes effect at once | takes effect at once |

Once the user has rejected a proposal of a unit, every other proposal of that unit waits for the user in every mode (see below).

A mode changes who decides, never what is measured or reported.

- **Mode in force:** The one that the latest trusted `mode` event names, or `ask` without one. Only the trusted suffix counts, so `recover` returns to `ask`.
- **Who sets it:** Only the user, through the local decision channel. That channel must be interactive. It shows the mode in force, the new mode and what it covers, and every waiting proposal that would be accepted at once, and then asks for a typed confirmation. MCP and custom workflows cannot set it.
- **Never covered:** `recover`, `snapshot` and the mode itself are no proposals and always stay with the user. A mode does not give the confirmation that Section 5.2 asks for either.
- **Acceptance:** When any client makes a proposal that the mode covers, the kernel makes the same checks as for the user's approval (Section 6.3). Under the same hold of the lock it appends the `propose` event, an `approve` event with `mode`, and what follows an approval: the `record` event of a removal, or of a replacement that `record` has just staged. The reply says that the proposal took effect.
- **Waiting proposals:** Setting a mode also accepts the current undecided proposals it covers, in log order, each after the same checks. Of several contracts, policies or replacements that were proposed for the same state, only the latest one that can be read is accepted. `would_accept` ([Verification](verification.md) §5) lists exactly these proposals beforehand. A proposal for a unit that the latest discovery no longer reports is neither listed as waiting nor accepted, until the unit is discovered again. A replacement that already waited is published by the next `record`, as after the user's approval.
- **Interruption:** If the kernel stops before it has appended the `approve` event, the proposal is undecided. The next command that writes to the unit accepts it first, if the mode then in force still covers it.
- **Reading:** An `approve` event with `mode` is valid only when that mode was in force at that point of the trusted suffix, the proposal was made in the trusted suffix, and the mode covers its action. Anything else is a forged approval and fails with `invalid_state_file`. An `approve` event without `mode` is the user's own, whatever mode is in force.
- **Turning it back** undoes and hides nothing. What was accepted stays in force and stays listed. It is undone like any other decision: by the next contract or policy revision, by adding the input again (Section 5.3), or by recording the former original again.
- **A rejection stays the user's "no":** Once the user has rejected a proposal of a unit in the trusted suffix, no mode accepts anything more for that unit. Every later or already waiting proposal of the unit waits for the user, whatever it asks for, also when the mode is set or set again afterwards, or after an interruption. The reply and the report name the proposal of the unit that was rejected last in `rejected_before` ([Verification](verification.md) §4.5). Other units are not affected, and nothing stops the work. An approval by the user does not end this; `recover` does, because only the trusted suffix counts.
- **Lost documents:** When the stored document of an undecided proposal, or the contract or policy that it replaces, is missing or damaged, the proposal stays listed and says that its changes are unknown. No mode accepts it. The user can reject it, but cannot approve it while its own document is lost. It blocks no other proposal, no change of mode, and no recording except of inputs that it may declare new requirements (Section 5.3).
- **Forced reruns (`--again`):** When nothing bound has changed since the latest trusted `gate` event for a unit, `--again` forces a new gate run (`forced: true`). A local interactive user may force a rerun in every mode; on the agent channel, `--again` is allowed under `auto` and `skip` (recording `forced: true`), and refused under `ask` — returning the last answer and appending a signed `rerun-refused` event (`{unit, at, mode: "ask"}`) so reports list the request ([Verification](verification.md) §4.4).
- **`--env separate` with decision modes:** Accepting a `set-contract` proposal under `auto` or `skip` preserves `baseline_digest` and reuses a matching `reproduce` event. Accepting `set-policy` under `skip` preserves `baseline_digest` and reuses stored sealed batches if they still meet the policy minimum (otherwise failing and pointing to `ata reproduce`). Accepting `remove-inputs` or `re-record` under `skip` changes `baseline_digest` and invalidates the prior `reproduce` event ([Verification](verification.md) §4.3).

---

## 7. Derived Unit Status (ADR-019)

Unit status is always derived from `.ata/log.jsonl` and current bindings, never read from a stored status field:

| Status | Derivation Rule |
| --- | --- |
| `discovered` | Known supported unit (in latest trusted `discover`) without an active trusted baseline. |
| `recorded` | Known supported unit with a trusted active baseline. |
| `verified` | Only when the **latest** trusted `gate` event for the supported unit passed and still binds the current inputs, selection, baseline publications, and active approved migration contract (if any). |
| `not-supported` | Known unit whose declared `source` is not accepted by `session.target` (`not supported by this target`) or does not match the session's `--source` pin (`not supported in this session`). Visible in `ata`; never recorded or gated. |

- **Non-vacuity:** A gate whose report evaluates no behavioral assertion (a `preserve` comparison against a baseline, a `must-change` expectation, or a `new-requirement` on a selected observation point) cannot pass.
- An eligible baseline-free unit can transition directly from `discovered` to `verified` upon a passing gate with a satisfied approved requirement; `may-differ` and `match-type` permissions and `excluded` exclusions alone do not qualify.
- An approval under a decision mode counts like the user's own, so a unit can become `verified` under a contract that the user has never seen. Status therefore names the mode and lists every accepted and every undecided proposal of the unit ([Verification](verification.md) §4.5). Setting a mode makes no gate stale; an approval under it does, like every approval.
- Unauthenticated history, loss of trust in the contract a gate bound, a later failed gate, a replaced or extended baseline, a replaced manifest snapshot, or any changed input binding prevents a unit from remaining `verified`.
- Status outputs must report reasons, including when historical baselines or contracts exist on disk but are untrusted.

---

## 8. Trust Boundaries and Security Assumptions (ADR-019)

- **Authority split:** The kernel evaluates evidence and owns state; the user makes decisions. Manifest and component code (drivers, codecs, translators, checkers, generators) holds zero decision-making authority within ATA. It affects evidence, and that evidence is only as sound as the code that produced it.
- **Five independent trust properties:**
  1. **Provenance:** where the manifest and component code came from.
  2. **Review:** whether anyone reviewed the code.
  3. **Approval:** whether the user approved its digest.
  4. **Integrity:** whether the history recording it is intact.
  5. **Isolation:** whether execution ran isolated from the baseline and the original implementation.
  None of these properties implies another, and neither pre-installing code nor writing it during the session settles any of them.
- **Limits of digest binding:** Binding declared implementations and inputs by digest does not attest what an unconfined runner or driver actually executed, nor whether it observed completely or honestly. A report whose digest matches a locally trusted `gate` event establishes what the kernel evaluated in that attempt, not that an unconfined runner or driver ran every input without fabrication or hidden retries.
- **Retries:** The runner is the host's built-in loop and sends each assigned scenario to the driver exactly once by construction, so no retry happens at the runner level. A retry inside a driver (running a scenario again and reporting only the attempt it prefers) is a documented gap: the kernel cannot detect it, and a record the driver writes about its own attempts is self-report.
- **Default manifest snapshot and `--no-snapshot`:** By default, `ata start` snapshots the manifest (`ata-manifest.json`) and all referenced files into `.ata/objects/` and runs operations, drivers, and checkers from that snapshot. This prevents silent edits to a checkout manifest or shared manifest (`--manifest <path-or-name>`) from changing what executes mid-session without the user noticing. For an existing manifest (`--manifest <path-or-name>`), replacing the snapshot requires the `ata snapshot` command, which only the user can run, in a terminal (never exposed by `ata-mcp`), and changing setup via `ata start --again` is refused. For a migration whose manifest `ata start` generated from two commands, `ata start --again` with updated commands (`--old`, `--new`, `--build`, `--shared`, `--pass-env`, `--timeout-seconds`, `--memory-mb`) may update that generated manifest and replace the session's manifest snapshot while keeping the original and target folders fixed: a change to the new side takes effect immediately and makes earlier gates stale, while a change to the old side or shared files records again under Section 5.1 (requiring user approval to replace recorded results). Neither works after a recovery until the trusted history names a copy (Section 4); then only `ata snapshot` or the confirmed `ata recover` pins one. Every snapshot replacement appends a signed `snapshot` event so reports state how often the setup changed (`replacement_count`). `ata snapshot` itself remains user-only (never exposed by `ata-mcp`). Initializing with `--no-snapshot` opts out and executes live files directly: manifest defaults (checkers, comparison settings, `may_differ` rules, and policy defaults) still run for local manifest development, while gate verdicts and independence reports report `snapshotted: false` (`manifest: unpinned`). That changes none of the independence facts; the report shows it next to them ([Verification](verification.md) §6.6). Manifest snapshotting strengthens input integrity and provenance across a session, but does **not** provide OS-level execution isolation.
- **Agent channel and terminal:** What a command shows and changes depends on the command and on whether it runs in a terminal.
  - `ata`, `ata inputs`, `ata start`, `ata add` and `ata diff` always answer as on the agent channel: they never show a hidden or an unused sealed input, also when a person runs them. `ata --final` does the same unless it runs in a terminal.
  - `ata decide`, `ata recover`, `ata snapshot` and `ata --show-hidden` ([Verification](verification.md) §6.5) are for the user and need a terminal. Without one they refuse and change nothing.
  - The terminal is required by the command `ata snapshot`, not by every replacement of a snapshot: `ata start --again` may replace the one of a manifest that `ata start` generated, without a terminal (above).
  - This keeps an agent from using these commands by mistake. It does not stop a process of the same user that imitates a terminal.
- **Stderr:** ATA never passes on the stderr of drivers, checkers, operations or prerequisite checks, on the user's channel neither, because a program can write hidden or unused sealed inputs to it, and only `ata --show-hidden` may show those. Only a process that was given no input (an operation, a prerequisite check, a driver that failed during `initialize`) keeps the end of its stderr in its error.
- **Threat model and scope boundary (ADR-019, ADR-030, ADR-031):** ATA's independence layers are designed to catch agent reward hacking, overfitting, accidental calls to the project's own copy of the original, copied source, and silent contract weakening across agent-facing surfaces — not to defend against a hostile process running as the same OS user.

| Threat | Mechanism and Scope |
| --- | --- |
| Recorded-answer lookup tables | Caught by sealed fuzzed scenarios that the final check makes and reveals on use (ADR-030) and optional static hidden partition. |
| Fitting visible results / overfitting | Caught by Phase 2 sealed batches (never exposed before the target runs them) and static hidden partition. |
| **Not caught:** Undeclared data that both programs read | The expected results of sealed scenarios are made after the port was written, so a data file that both programs read and that the manifest does not declare can change unnoticed. Declare such files in `original_files` or `shared_files`. |
| **Partly caught:** Calling the original implementation | Caught when the target expects the original in its own run folder: `--env local` stages a temp directory without `original_files`, `.git`, or `.ata` (`method: "temp-dir"`). **Not caught under `--env local`:** a target that reaches the original another way, for example by its absolute path. It passes, sealed inputs included. `--env separate --authority <dir>` verifies that every `original_files` path is absent from the checkout (`method: "separate"`), but not that no other copy can be reached. Optional pinned `independence` checkers add manifest-specific checks. Every report says that ATA did not check other ways ([Verification](verification.md) §6.6). |
| Embedding or copying original source | Precomputed whitespace-normalized fingerprint copy scan over target workspace text and `prepared.*` / `target-artifact` binary byte runs (ADR-031). |
| Loosening contracts or gate policy | Local-only `decide` channel with relaxation diffs/warnings and HMAC-chained log; agents and MCP can only propose. Under a decision mode that the user set, their proposals take effect, and every report says so (table below). |
| **Out of scope:** Obfuscated or paraphrased copy | Not caught by whitespace-normalized fingerprinting. |
| **Out of scope:** Hostile same-OS-user attacks / OS confinement | Same-user processes can read the local HMAC key, sealed storage, `.ata/objects/`, or absolute paths outside a temp directory. ATA intentionally omits OS-level sandboxing and SIGKILL locks. |
| **Out of scope:** Cryptographic authority hardening | Unspent sealed storage stays plain in the local authority directory; ATA intentionally omits HKDF/AES-GCM encryption at rest, salted leaf commitments, and `Event::Seal` log chains. |
| **Out of scope:** OS-user principal separation (Option C) | Out-of-band privilege separation between OS users is left to the host environment (for example, CI jobs running `--env separate`). |

- **What a report still shows (ADR-034):** Under a decision mode an agent can accept differences that it should have fixed. ATA does not prevent that; it keeps it visible. `decisions` and `accepted_by` are defined in [Verification](verification.md) §3.7 and §4.5.

| Attempt | What the reader of the report still sees |
| --- | --- |
| Accept a difference with a `may-differ`, `match-type`, `excluded` or `must-change` rule, or by relaxing a comparison setting | The difference itself, with `accepted_by`, and the number of such differences before the verdict. The change of the contract says that a rule covers one input, not which, since that input may be hidden; the review for the user names it. |
| Declare an input a new requirement, so that the original's result for it is never recorded | The new requirement, with its `scenario_id`, among the changes of the contract. Its outcome is `meets-requirement`, never `match`. |
| Weaken the policy, pass the gate, and restore the policy | Both approvals, with what each changed. The report of each gate also binds the policy it ran under. |
| Remove a failing input | The removal with the `scenario_id`, even if the input is added again later. A removal that waits says only how many inputs. |
| Edit the original and record it again | The replacement, how many recorded results it changed, and how many inputs it dropped. Its review shows every old and new result. |
| Propose a rejected change again, also in another form | Nothing took effect: every proposal of the unit waits for the user since the rejection, and names the rejected one in `rejected_before`. |
| Find out which hidden input fails, by excluding one input after another and running the gate each time | Every contract revision, with what it added. ATA does not prevent this: when the hidden failure disappears, the agent knows which input it was. A long list of such revisions is the sign of it. |
| Replace a proposal by another one | Every proposal that took effect. One that became stale never had an effect and is not listed. A user's approval binds the digest of the proposal that was shown, so it cannot move to another one. |
| Turn the mode back | Every change of mode with its time, and the mode under which each proposal was accepted. |
| Cause a recovery | That the history starts with a recovery, and why. Nothing accepted before is in force, and the report cannot list it, because that history is no longer trusted. The review of the first baseline lists the inputs that the old log still names (Section 5.3). |
| Delete a stored contract or policy | The approval, with a note that what it changed cannot be read. |
| Force a rerun (`--again`) with unchanged inputs | Under `ask`, an agent-channel request is refused and recorded as a signed `rerun-refused` event; under `auto`/`skip` (or for a local interactive user), the run is marked `forced: true` and counted in the report's forced-run count. |

This holds as long as the local key and enrollment are out of the agent's reach. A process with the user's rights can set the mode in the user's name, sign a false log, or delete the enrollment together with `.ata/` and start a new history that shows nothing of the old one. ATA cannot prevent or always reveal that. Only a copy that the agent cannot change does, for example an earlier commit on a server.

- **CI persistence (`--env separate`):** `reproduce` stores the sealed batches in the authority directory, so the job with the original must hand that directory to the job that runs `--env separate --authority <dir>`. CI setups **must** keep the updated authority directory (stored batches and pinned head) and `.ata/log.jsonl` across runs, so that batches that were already revealed do not run again as unseen ones.
- **Local key protection and isolation:** An agent running with unrestricted access as the same OS user can read the local HMAC key, read kernel-private sealed storage, edit the external pin, or impersonate the user, for example to set a decision mode; keep agents away from those capabilities when the guarantee matters. Session scope ([Protocol](protocol.md)) separates configuration, not privilege — it is not security isolation.
- **Sensitive data:** Captured observations can contain sensitive values; review recorded objects before committing them to version control.
