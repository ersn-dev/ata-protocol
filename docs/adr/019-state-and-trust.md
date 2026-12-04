# ADR-019: Repository state and decision trust

- Status: Proposed
- Date: 2026-12-04

## Context

Migration evidence belongs with the port, so it is committed to the repository. But anyone who can
write the repository can also edit, delete, reorder or roll back files, and can run the agent.
Signing single events does not stop an attacker from deleting a later failed gate to expose an
earlier pass, and replacing files one by one can destroy the only copy of committed evidence if
the process is interrupted.

## Decision

**Layout.** Only the kernel writes `.ata/` at the repository root, under the exclusive lock
`.ata/lock`, held for one whole operation. Initialization writes `.ata/.gitignore`, which keeps
the lock and temporary files out of commits. Commit everything else:

- `session.json`: schema `urn:ata-protocol:schema:session:0`, `repo_id` (random 128 bits, 32
  lowercase hex digits), `source` and `target` (`{plugin, role}`, each a manifest name: not
  empty, not `.` or `..`, no `/`, `\`, `:` or NUL) and `out` (repository-relative, slash-separated,
  no `..`). A front end resolves `out` with symbolic links followed before it uses it. The
  result must be inside the repository and outside `.ata`.
- `objects/<64 hex>`: immutable artifacts (IDL, traces), named by the SHA-256 of their canonical
  text. An object is written once: write a temporary file, flush it to disk, rename it, then
  flush the directory. An object is never overwritten. A reader rejects an object whose content
  does not match its name. An object that no log line names is not evidence.
- `log.jsonl`: the only history, one event per line, append-only (schema
  `urn:ata-protocol:schema:log:0`).

**Log.** Each line is the canonical JSON of one event. Besides the event's own members it has
`seq` (1, 2, …), `prev` (`null` on line 1, otherwise the digest of the previous line's canonical
text) and `sig`. The events are:

- `discover {at, idl_hash}`.
- `record {at, traces: [{unit, trace_hash, approval?}]}`, with distinct units in the batch.
- `propose {id, at, unit, trace_hash, action, case_id?, observation_digest?, reason}`. An
  `accept` needs `case_id` and `observation_digest`; a `re-record` has neither. The kernel
  allocates `id` (`d-<n>`) from the log under the lock. A repeated id makes the log invalid.
- `approve` or `reject {proposal, proposal_digest, at}`, where `proposal_digest` is the digest of
  the canonical proposal body (without `seq`, `prev` and `sig`).
- `gate` (ADR-021).
- `recover {at, reason, replaces}` (see below).

Appending the line, flushed to disk with its directory, is the only commit point. A crash before
that leaves at most unreferenced objects and a torn final line without LF. A reader discards that
line, and the next append replaces it. Any other unreadable line, broken `prev` link or wrong
`seq` is `invalid_state_file`. Status is computed from the log and current role revisions; it is
never stored.

**Signatures.** `sig` is `hmac-sha256:` + 64 lowercase hex digits. It is computed over the UTF-8
canonical line with `sig` removed and without the LF. The key is 32 random octets, created at
`init`. Keys are kept outside the repository per enrollment, under
`$XDG_DATA_HOME/ata/keys/<repo_id>/<hex SHA-256 of the canonical repository path>`, so a copy
of the repository (another machine, or another path on the same machine) finds no key. After
each append the kernel pins the head `{seq, digest}` of the last line in
`$XDG_DATA_HOME/ata/heads/<repo_id>/<same hash>` (schema `urn:ata-protocol:schema:head:0`).

**Verification on load.** The whole chain is checked first. The local suffix is then trusted from
line 1, or from the latest signed `recover` line, if:

- the local key exists;
- the chain reaches the pinned head (a log may run ahead of its pin after an interrupted update;
  the pin then advances); and
- every line from that point on verifies with the local key.

A signature that fails inside that suffix is `invalid_state_file`. In three cases the history is
unverifiable as a whole:

- the key is missing or the first line is signed by another key (`unknown_key`);
- the log is shorter than the pinned head (`rollback`);
- the line at the pinned sequence differs from the pinned digest (`fork`).

**Recovery is explicit, never silent.** In an unverifiable history no approval, proposal or gate
carries authority. Proposing, deciding and recording are refused with `unverifiable_history`.
Status reports the reason for every unit until a later passing gate. `verify` may still compare
against a baseline from the untrusted part, but reports it as unauthenticated. A `gate` (or a
first `discover` when no IDL was ever committed) enrolls a local key and appends a signed
`recover` line. That line records the reason and the replaced pin (or `null`), and starts a new
trusted suffix. A moved or cloned repository is a new enrollment and takes the same path. A
recovery line that names the pin still enrolled locally is accepted even if the process stopped
before the pin advanced. A baseline from the untrusted part becomes authenticated only when a
trusted gate reproduces it and passes.

**Approvals.** Only the user approves or rejects, through `ata decide`. The CLI shows the proposal
and its digest and asks for interactive confirmation; the kernel checks that digest against the
stored proposal under the lock before appending. Neither MCP nor the orchestrator can decide. The
first trusted decision on a proposal is final. A trusted decision must name a trusted proposal by
its exact digest, otherwise the log is invalid. A `re-record` approval binds the unit and the
`trace_hash` it replaces, and must postdate that baseline. The `record` line that replaces the
baseline names the approval, which is then consumed. A later baseline, even with identical
content, needs a new approval. Replacing a baseline that was never authenticated needs none,
since it confers nothing.

## Why

One hash chain orders and binds every transition, decisions included, so lines cannot be deleted
or reordered unseen. The pin outside the repository detects truncation and rollback, which a
chain alone cannot. Immutable objects plus a single append make a batch publish atomically.
Per-enrollment keys keep authority with one checkout on one machine.

## Rejected alternatives

- Separate signed logs for decisions and evidence: their relative order would be unauthenticated.
- Replacing current trace files in place: an interrupted batch can destroy committed evidence.
- Treating a recovered history as trusted: rolling back would resurrect deleted approvals.
- Committing the key: anyone who could propose could also approve.

## Consequences

Users, the kernel and installed plugins are trusted. A same-user agent with unrestricted shell and
terminal access can read the key, edit the pin and impersonate the user: it is outside this
guarantee. Where that matters, run agents without access to the key and head directories and to
the decide command. Clones re-gate before they show `verified`. Kernel-generated metadata holds no
personal data; recorded values can hold anything and are reviewed before committing.
