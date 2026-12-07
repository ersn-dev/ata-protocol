# ADR-019: Repository state and decision trust

- Status: Accepted
- Revised: 2026-12-07 (canonical identity, checkout line endings; trust assumptions for tool code)
- Date: 2026-12-05

## Context

Migration evidence belongs with the port, but a repository writer can edit, delete, reorder or
roll back its files. Signing events independently would let a writer delete a failed gate to
expose an earlier pass. Recovery must not give an agent permission to replace what the original
did, and an approved expectation must not change the record of that behavior.

## Decision

**Layout.** Only the kernel writes migration state. Each operation holds the exclusive
repository lock `.ata/lock` for its duration, including validation and publication.

- `.ata/session.json` (`urn:ata-protocol:schema:session:0`) pins `repo_id` (128 random bits
  as 32 lowercase hex digits), the original and target mappings, and the target workspace
  `out`, all fixed at enrollment before any discovery. Tool operations receive these pinned
  values (ADR-018). `out` is repository-relative; after resolving symbolic links it must
  remain inside the repository and outside `.ata`. An IDL is optional (ADR-017).
- `.ata/objects/<64 hex>` holds immutable, content-addressed JSON. Digests on the wire are
  `sha256:` plus lowercase hexadecimal; the filename is the hex part. Store and hash the
  canonical text of ADR-015 item 9. On read, an object whose bytes are not its canonical
  text, or whose SHA-256 differs from its address, is `invalid_state_file`.
- `.ata/log.jsonl` (`urn:ata-protocol:schema:log:0`) is the only authoritative history. Commit
  the session, log and public objects with the port, not lock files or temporary files.
  Initialization writes `.ata/.gitattributes` with `* -text`, so checkouts on every platform
  keep the state bytes unchanged.
  Data that reveals a withheld arm stays kernel-private, including artifacts reachable
  through baseline, contract, proposal or object reads. Public inputs can have withheld
  membership, but do not qualify for a policy that requires secret inputs (ADR-029).

**Evidence.** The kernel addresses scenario, baseline, contract, plan, port observation and
report artifacts by digest. A stored scenario record's address hashes the full record;
`scenario_id` hashes only its body (ADR-016). Observations are keyed by `(scenario_id, point)`,
never by capture order, step index or an IDL parameter. Baselines bind only original inputs
and revision, original-side recording configuration and dependencies, scenario and point
declarations, original observations and recording provenance. Neither the target, port,
contract nor whole two-sided manifest is part of a baseline's identity. Baseline, contract
expectations and port observations remain separate.

The signed gate event addresses its report by canonical digest. The report in turn addresses
the plan, full port observation records, baseline set and approved contract as applicable
(ADR-021). Evidence items are stored in or addressed by that report; they are claims,
not authority. ADR-018 defines their binding roles and ADR-029 defines how the kernel
evaluates the items. An object not reachable from a log event is not committed evidence;
a digest verifies content, not provenance, authorization or a verdict.

**Log and enrollment.** Each LF-terminated line is a canonical event with `seq` (from 1),
`prev` (`null` on the first line; otherwise the previous event's canonical digest, including
its signature) and `sig` (`hmac-sha256:` plus 64 lowercase hex digits). Writers emit
canonical lines; `prev` and signatures cover the canonical serialization of the parsed event
with every member it holds, and a reader does not reject a line only because its text is not
canonical. Sign the canonical event without `sig` or LF using a 32-byte random local key.
Store the key and durable head
(`{seq, digest}`, `urn:ata-protocol:schema:head:0`) outside the repository. The local enrollment
lookup is bound to the canonical checkout path, not chosen by the repository's current
`repo_id`; the enrollment also pins the session digest. An altered session is invalid, and
removing session metadata cannot bypass a pin. Initializing without prior state requires
user confirmation; a move or clone with existing state follows recovery, not fresh initialization.

A `discover` event commits the complete set of distinct opaque unit IDs returned for the
pinned session (ADR-018), without an IDL. The latest trusted discovery determines the known
scopes after restart. Rediscovery may remove a scope from that set but does not erase its
evidence.

Other events include baseline `record` (scope, baseline digest and any required approval),
`propose`, `approve`, `reject`, `gate` and `recover`. A batch of baseline publications is one
record event with distinct scopes. The kernel allocates proposal IDs (`d-<n>`) under the lock;
IDs are unique within the log. Decisions name the ID and canonical proposal-body digest,
excluding `seq`, `prev` and `sig`.

Durably publish new objects before appending the log line; never overwrite objects. Make the
objects, log and directory entries durable in that order of publication. The durable line is
the commit point for a batch. Ignore an unterminated final line and replace it on the next
append; any other unreadable line, broken link or wrong sequence is `invalid_state_file`.
Do not report a successful write until the local pin has advanced.
On load, verify the whole chain and check that it reaches the pinned head, with the recovery
exception below. Verify local signatures from the start or latest authorized recovery.
A fully authenticated tail can advance an earlier pin after an interrupted update. A bad
signature within the locally trusted suffix is `invalid_state_file`.

**Recovery.** With no usable local key (`unknown_key`), a log short of its pin (`rollback`),
or a different digest at the pinned sequence (`fork`), no historical proposal, decision,
baseline publication or gate has authority. Refuse ordinary log writes and gating with
`unverifiable_history`. Read-only diagnostics may use historical bytes but must label them
unauthenticated. The user may explicitly authorize recovery through the local
decision channel. The kernel appends a signed `recover` naming the reason and replaced pin
(or `null`), and starts a new trusted suffix. The recovery event can finish an interrupted
pin update only if it verifies for this enrollment and names the still-held pin. Recovery
neither activates a contract nor elects a baseline.

**Baseline publication.** In a fresh enrollment, a scope's first baseline may be recorded
without a separate approval. After recovery, **the first publication in each scope requires
approval**, even if the damaged log shows no earlier baseline. The kernel stages the exact
candidate without activating it. A `re-record` proposal binds the scope, candidate digest and
the trusted record event being replaced, or `null` if there is none after recovery. Show
the candidate and any available former baseline for review, clearly marking untrusted data or
an unavailable former baseline. A record event must cite and consume that approval; the
kernel checks the candidate digest and previous record again under the lock. Every later
replacement uses the same rule, even for identical content. No replay or passing comparison
can substitute for this approval. Reproduced baselines still require reproduction at gate
time; observed baselines are identified as such (ADR-026/021).

**Baseline-free eligibility.** An unavailable or untrusted baseline is not an absent baseline
for `new-requirement`. After recovery, absence from the remaining log is also insufficient.
For each scenario proposed as baseline-free in a recovered scope, the exact scenario must
have a `new-requirement` in the candidate contract. The user must explicitly confirm treating
the named scenario as baseline-free despite incomplete history when approving that exact
contract. If a historical baseline for the scenario is known but unavailable or unauthenticated,
restore or adopt it instead; do not reclassify it as absent. Exclusions do not authorize
baseline-free eligibility.

**Contract approval.** A user, tool or agent can submit a candidate. The kernel validates and
stores it immutably, then appends a `propose` for `set-contract` with scope, reason,
`prior_contract_digest` (`null` on first adoption) and candidate `contract_digest`. The scope
is the opaque ID of the selected unit under the pinned session; the candidate's `scope`
must equal it. An exact scenario selector resolves against the scenario and point
declarations of the scope's trusted baseline set, or of a stored scenario record whose
address the proposal lists in `scenarios`; nothing else is in scope (ADR-020). First
adoption in a trusted history has no prior digest and may use any positive version. Each
later revision must increment the active version by one. Changing comparison settings is
a contract change just like changing a rule (ADR-020/027).

The review shows the scope, old and new digests, proposal digest and field/rule diff. Flag
relaxed settings, added or widened permissions and exclusions, and removals or replacements
that weaken assertions where detectable; show all assertion changes. Warn about selectors
covering every scenario at a point, whole-point exclusions, permissions or exclusions of a
whole component or result branch, and selectors widened to an ancestor. Show that an exclusion
also exempts its locations from baseline reproduction (ADR-021). For initial adoption,
show the full document and its exceptions and disabled comparisons in the authorized local
review. Public projections do not reveal held-out IDs or give access to private artifacts.
Only the user can approve or reject through the local decision channel; tools and other
clients cannot decide. Under the lock, recheck the reviewed digest and that the prior
state is still current. The first trusted decision on a proposal is final; submit a new
proposal if it is stale. A decision must name the exact trusted proposal, and only a trusted
approval activates that candidate. The authenticated approval binding the contract digest is
the signature on the document (ADR-027); there is no trusted flag, detached signature or
portable approval.
After a move, clone or recovery, the same contract bytes may be proposed for
initial adoption; the user must approve them locally and gate again. Contract changes
invalidate prior verdicts, even for metadata-only edits, without changing any baseline.

**Status.** Derive status from the log and current bindings, never from a stored status field.
A known scope without an active baseline is `discovered`; with a trusted baseline it is
`recorded`. Only the latest trusted gate for the scope can make it `verified`: it must pass
and still bind the current inputs, selection, baseline publications and the active approved
contract, if any (ADR-021). Nonvacuity: a gate whose report evaluates no behavioral assertion
(a `preserve` comparison against a baseline, `must-change` or `new-requirement` on a selected
point) cannot pass. An eligible baseline-free scope can go directly from `discovered` to
`verified` on a passing gate with a satisfied approved requirement. Permissions and
exclusions alone do not qualify. Unverifiable history, loss of trust in the contract a gate
bound, a later failed gate, a replaced baseline or changed bindings cannot leave a scope
`verified`. Report reasons, including when historical baselines or contracts are available but
untrusted.

## Why

One hash chain orders evidence and decisions; an external pin detects rollback that a chain
alone cannot. Immutable objects plus one append publish a batch without overwriting earlier
evidence. Per-enrollment authority and explicit baseline approval after recovery allow reuse
without treating loss of trust as permission to redefine the original.

## Rejected alternatives

- Separate signed logs for decisions and evidence: their relative order would be unauthenticated.
- Replacing baseline files in place: an interrupted batch can destroy committed evidence.
- Treating recovery as approval: loss of trust would permit a changed original to replace the
  reference or make a discarded exception authoritative.
- Signing contracts separately or committing the key: either splits the authority or gives
  repository writers a way to approve.

## Consequences

The kernel and the user hold the authority: the kernel evaluates evidence and owns state, and
the user makes the decisions. Tool code (drivers, engines, codecs, translators, harnesses)
holds no decision-making authority within ATA; it affects evidence, and that evidence is only as sound as the code.
Where the code came from, whether anyone reviewed it, whether the user approved its digest,
whether the history recording it is intact and whether it ran isolated from the baseline and
the original are separate properties. None implies another, and neither installing code in
advance nor writing it during the session settles any of them. The kernel binds the declared
implementations and inputs by digest (ADR-018). This does not attest what an unconfined
engine actually executed or whether it observed completely or honestly. How evidence reports
these properties, and which of them a gate policy can require, is not decided here.

An agent with unrestricted access as the same user can read the key, edit the pin or
impersonate the user; keep it away from those capabilities when the guarantee matters.
Session scope is not isolation (ADR-025). A report whose digest matches the reference in a
locally trusted gate event establishes what the kernel evaluated in that attempt, not that
an unconfined engine ran every input honestly. Review captured values before committing:
they can contain sensitive data.
