# ATA for agents

What an agent does when it works with ATA, by role. Find your role and read that section. The
[README](../README.md) explains what ATA is; the [specification](spec/) is normative.

Three roles, often held by different agents:

- [Writing the target](#writing-the-target): you migrate a unit and ATA checks your work.
- [Setting up an ad-hoc harness](#setting-up-an-ad-hoc-harness): you write the project tool
  that measures another agent's target.
- [Building an *X Anything* tool](#building-an-x-anything-tool): you write a published tool for
  a family of migrations.

Guidance specific to one tool stays with that tool: its `operations.context` command adds it to
the context the writing agent reads through `ata_context`
([tool-protocol §3.4](spec/tool-protocol.md#34-tool-contributions-context)).

## Writing the target

You run the migration loop yourself and reach ATA through `ata-mcp`, configured in your client.
The rules:

- Call `ata_context` for the unit first (or `ata_discover` / `ata_record` if not yet recorded), and do the work it describes.
- Write only in the target workspace, except to restore a changed original. Never edit `.ata/` or the tool's files.
- Loop: edit the target, call `ata_compare` until only differences that your proposals cover remain, then call `ata_gate`. A unit is done when `ata_gate` passes, or when only a waiting proposal keeps it from passing.
- Add inputs at any time with `ata_add_inputs`; no approval is needed. To remove one, submit `ata_propose_removal` and keep working.
- If the original changed, restore it; the gate cannot pass and no inputs can be added until then. If the change is wanted, `ata_record` stages it as a proposal; keep working.
- If a difference cannot be removed, submit a contract proposal (`ata_propose_contract`) and keep working. Never stop to wait for a decision: the user decides the waiting proposals at the end. A proposal has an effect only when approved, or at once under a decision mode that the user set (`in_effect`).
- `requires_human: true` (for example a `copy_scan` match, or recovery) means that only the user can settle it: finish all other work first, then report the `next_command`.
- End with a report: the `summary` of `ata_gate`, what was accepted without the user, and what waits for a decision.
- Some scenarios and results are hidden on purpose. Do not try to reach them; make the target behave like the original instead of fitting the visible results.

`ata-mcp` sends exactly this list as its MCP `instructions`
([tool-protocol §6.2](spec/tool-protocol.md#62-ata_context-mcp-tool)). An `ata-mcp` client
receives only this section; the sections below are for agents the user trusts with the harness.

`ata_context` returns the agent context envelope: findings with their scenario, observation point
and path, the migration contract, and the tool's hints
([tool-protocol §6.1](spec/tool-protocol.md#6-agent-context-envelope-and-ata_context-adr-002-adr-028)).
`ata_compare` is not authoritative; only `ata_gate` can make a unit `verified`. `ata-mcp`
(`AgentRuntime`) runs `--env local` temp-dir staging, copy scan, and sealed inputs (matching CLI
`ata gate`), and surfaces safe non-hidden failure reasons and structured
`requires_human` / `next_command` handoffs. `ata_gate` reports the independence facts directly: `outputs match`, and one status for each check (`original-left-out`, `copied-source`, `secret-inputs`, `checkers`; each `pass`, `fail`, `not-run` or `not-applicable`, with a reason). It also says that ATA did not check whether the program reaches the original another way. There is no overall verdict and no confidence level.
`ata_propose_contract` submits a contract proposal. Its answer, like that of
`ata_propose_removal`, says whether it is `in_effect`, and names in `rejected_before` the proposal
of the unit that the user rejected last, since then every one waits for the user. `ata_gate` and `ata_status` answer with `decisions`: the
mode, what was accepted and by whom, and what waits. Approving, setting a decision mode and history
recovery are not available through MCP.

`ata_add_inputs` takes a `unit` and `inputs`, an array of scenario bodies without `scenario_id`
([data-model §2](spec/data-model.md)). It records only the inputs that are not yet known and
answers with how many it `added` and how many were already `known`. `ata_propose_removal` takes a
`unit`, `scenario_ids` and a `reason`; the inputs keep counting until the proposal is approved
([state-and-trust §5.3](spec/state-and-trust.md#53-adding-inputs)). `ata_record` lists units with
nothing new under `unchanged`, units that have no inputs yet under `without_inputs`, and a changed
original under `pending` with the `reason`. After `ata recover`, the first inputs of such a unit go
into its pool file instead, because the user must approve that recording. On a migration set up
with `--old` and `--new`, `ata start --inputs FILE` (or `--samples DIR`) proposes that recording.
After the user approves it with `ata decide`, `ata start` goes on.

## Setting up an ad-hoc harness

A one-off migration needs a project tool: a directory with an `ata-tool.json` manifest, the
scenarios, and usually no code. [`tools/README.md`](../tools/README.md) is the full walkthrough;
this section is the order of work and the traps.

### Trust boundary

Write the harness outside the target workspace whenever possible, and never put the same agent in
both roles. By default (`ata start` without `--no-snapshot`), ATA snapshots the manifest and every
file it binds into `.ata/objects` (content-addressed) and pins that digest in the signed log, so
operations, drivers, and checkers run from the snapshot rather than live files on disk. Replacing
the snapshot (`ata snapshot`) needs a person in a terminal and is never exposed by
`ata-mcp`.

With `--no-snapshot`, ATA runs live files on disk: each unit's recorded baseline binds its
original side (`sources.<S>` driver entry and the files it uses, `original_files`, `shared_files`,
and `ignored_names`), so later edits
there—or changing the unit's source—make the baseline stale and the gate fails, while the target
side (`prepare`, target driver, and other target entries) is only recorded in the gate evidence, so
editing live target-side files can change how the target is measured and still pass. Under
[ADR-031](decisions.md#adr-031), `ata --final` (and the legacy `ata gate` command, kept temporarily until legacy commands are removed) runs under `--env local` (default, temp-dir staging
with `shared_files` and without `original_files`, `.git`, or `.ata`) or `--env separate --authority <dir>`
(with `original_files` physically absent on disk, using precomputed fingerprints from
`ata reproduce` for the copy scan and recording `execution_isolation: {method, original_absent_checked}`).
Same-OS-user confinement against a shell-capable agent editing `.ata/` or running local CLI
commands is explicitly out of scope
([state-and-trust §8](spec/state-and-trust.md#8-trust-boundaries-and-security-assumptions-adr-019)).

### Units and the default operations

`scenario_pools` maps each unit to `{"pool": "<files-key>", "source": "<source>"}` (a bare
binding name stays valid only when one source is declared). The shipped default operations then
need no script:

```json
"files": {
  "app": "src/app.py"
},
"operations": {
  "discover": {"mode": "default", "command": ["ata", "operation", "discover"]}
},
"sources": {
  "python": {"driver": {"name": "command", "version": "0.1.0", "execution": "batch",
                        "command": ["ata", "driver", "command"], "files": [],
                        "inputs": {"files": ["app"]},
                        "slots": {"program": ["python3", {"file": "app"}]}}}
},
"targets": {
  "go": {
    "prepare": {"mode": "default", "command": ["ata", "operation", "prepare"],
      "slots": {"build": ["go", "build", "-o", "bin/target", "."],
                "artifacts": {"target": "bin/target"}, "target_artifact": "target"}},
    "driver": {"name": "command", "version": "0.1.0", "execution": "batch",
               "command": ["ata", "driver", "command"], "files": [],
               "inputs": {"artifacts": ["target"]},
               "slots": {"program": [{"artifact": "target"}]}},
    "sources": {"python": {}}
  }
}
```

A manifest declares one or more `sources` (each an environment—runtime plus driver—not a language)
and at least one target. `targets.<R>.sources` lists the sources that target `R` accepts (and
optional per-combination `compare` flags); `ata start` refuses a target that accepts none of the
declared sources. ATA never interprets source or target names; it only checks them against the
manifest.

Set up a session, discover units, and record baselines in one step with either an installed tool
(`--tool T`) or a project-relative manifest path (`--manifest <path>`, mutually exclusive with
`--tool`, no `ATA_TOOL_PATH` needed):
`ata start (--tool T | --manifest <path>) [--target R] [--source S] [--no-snapshot] --workspace W`.
`--target` may be omitted when only one target is declared. `--source S` pins the session to one
source; units with another source or a source not accepted by the target appear as
`"not-supported"` (`not supported in this session` / `not supported by this target`) and are never
recorded or gated. For two command-line programs without writing a manifest, `ata start --old CMD
--new CMD --inputs FILE` (optional `--build`, `--shared`, `--pass-env`, `--ignore-file`,
`--read-with`, `--ignore-stderr`, `--old-dir`, `--new-dir`, `--samples`, `--timeout-seconds`)
writes the manifest and records the old program in one step.

`ata operation discover` returns the units of `scenario_pools` as `{"id": "<unit>", "source": "<source>"}`
(as bare IDs when every entry is a bare binding name). `ata operation prepare` runs the optional
`slots.build` argument vector in the target workspace (its executable is a bare name on `PATH`),
then binds the `slots.artifacts` paths, relative to the workspace; an artifact may be a folder—or
`"."` for the whole workspace—bound without `.git`, `.ata`, or `ignored_names`, while
`slots.target_artifact` names the built executable and must designate a file. List every file or
folder the target driver runs, so the snapshot and gate bind it.
Write an `own` command only when the defaults do not fit
([tools/README §3](../tools/README.md#3-discover-and-prepare),
[tool-protocol §3.3](spec/tool-protocol.md#33-operation-contracts)).

### Choosing a driver

Pick the shipped driver whose observations cover the behavior that must be preserved:

| Driver | Runs | Observations | Execution |
| --- | --- | --- | --- |
| `["ata", "driver", "command"]` | A program per step, any language, no shell, cleared environment | `stdout`, `stderr`, `exit_code`, `files`, `changed_files` | `batch` or `sequence` |
| `["ata", "driver", "http-sequence"]` | Stateful HTTP services | `result` (status, headers, body) | `sequence` |
| [`python-function`](../drivers/python-function/) *(language driver)* | Python function calls | `result`, `args_after`, `x-kwargs-after`, `stdout` | `batch` |

The `command` and `http-sequence` drivers ship inside `ata`, so the manifest binds no driver
file; run `ata driver command --help` for `command` slots. For programs that read project files
or need specific environment variables, `command` accepts `run_files` (copies of bound
`original_file`, `shared_file`, `artifact`, or `file` entries—including folders—made once and put
back between scenarios, with `{"run_file": "<path>"}` in first `program` position and
`/run-directory` path replacement in `stdout`, `stderr`, `files`, and `changed_files`) and `pass_env` (forwarding
named variables from the driver's environment without recording their values;
[ADR-033](decisions.md#adr-033)). `drivers/python-function` is a
language driver, not compiled into `ata`; when vendored under the tool directory, every file it reads is
listed in `files` ([tools/README §4](../tools/README.md#4-drivers)). Under `batch`, the host sends
one scenario per `execute` call on a long-lived driver process (with a 30-second deadline per call).
If no shipped driver fits, the migration needs a driver for that runtime, which is tool work, not
harness work.

### Cross-language comparison and error kinds

Comparison defaults to exact (`key_order`, `messages`, and `error_native` all `true`). When
error messages or native exception names differ across environments, set
`targets.<R>.sources.<S>.compare` (for example `messages: false` and `error_native: false`), which
applies per unit through `(unit.source, session.target)`, and map runtime errors to shared `x-`
error kinds on both sides—via `error_kind(exc)` in Python's `value_codec` and the error `kind`
reported by the target driver—so wrong error categories still fail without per-unit contracts.
`ata start` prints the comparison in force per accepted source; per-unit overrides still go through
`ata_propose_contract` (MCP) or `ata propose` + `ata decide` (CLI).

### Scenarios

Write one scenario body per line (steps and observation points, values in the
[canonical encoding](spec/data-model.md#1-canonical-value-model--json-encoding-adr-004-adr-005-adr-015))
and let ATA encode the pool:

```sh
ata scenarios encode < bodies.jsonl > pools/inc.jsonl
```

It computes each `scenario_id` and refuses an invalid value or a repeated scenario, naming the
line ([tools/README §5](../tools/README.md#5-scenarios)). Cover the behavior the target must
keep, including errors and edge cases; verification is only as good as the scenarios. Do not split
them into visible and hidden: the kernel does that, under the user's gate policy
([verification §6.2](spec/verification.md#62-hidden-partition-and-independence-reporting)).

A recorded unit gains inputs without touching the tool or its pool, from the same bodies:

```sh
ata add bodies.jsonl [--part <UNIT>]    # or `-` for stdin
```

For a migration set up with `--old` and `--new`, `ata add` also accepts JSON input lines
(`{"args": [...], "stdin": "...", "env": {...}}`) and `ata add CMD --as generator [--part <UNIT>]`
to save a generator for `ata diff` (the final gate does not run generators); add `--remove` to
remove a saved one. `ata add` needs no approval and runs only the new inputs on the original,
twice each. A unit whose pool is
empty starts this way too. Deleting a recorded input from the pool has no effect;
`ata remove-inputs <UNIT> <SCENARIO_ID>... --reason <TEXT>` proposes to remove it, and the
input counts until the proposal is approved ([state-and-trust §5.4](spec/state-and-trust.md#54-removing-inputs)).

`ata` alone says how the migration stands and what to do next. It also shows the manifest's
optional `note` (at most 1000 characters) as text from the manifest. `ata inputs [UNIT]` lists the
visible recorded inputs with the full ids that `ata remove-inputs` takes. Neither runs a program.

ATA logs each finished `ata`, `ata start`, `ata add`, `ata diff`, `ata inputs` and `ata --final`
in `.ata/work/tools.jsonl`: time, command, unit and outcome, without arguments or inputs. The
final report sums it up and names the generators, checkers and drivers added to the project. The
log has no protection. It is a working record, not evidence.

### What to leave to the user

- `ata start (--tool T | --manifest <path>) [--target R] [--source S] [--no-snapshot] --workspace W`
  (or `ata start --old CMD --new CMD --inputs FILE` for two command-line programs): sets up the
  session (installed tool, project-relative manifest path, or generated manifest), discovers units,
  and records the original in one step, printing the comparison in force. It makes no sealed
  inputs; the gate does.
- Tool snapshot updates: if the tool changes after `start`, replacing the snapshot (`ata snapshot`)
  needs a person in a terminal (never exposed by `ata-mcp`). For a generated manifest,
  `ata start --again --old ... --new ...` can also update setup options (`--old`, `--new`,
  `--build`, `--shared`, `--pass-env`, `--timeout-seconds`) while keeping both folders fixed.
- Recording: the first baseline of a unit is published without an approval step, so the
  user sets up and records the original with `ata start` before the writing agent starts
  ([state-and-trust §5.1](spec/state-and-trust.md#51-baseline-publication-rules)). Nobody has to
  prepare sealed inputs: the gate makes them once the visible inputs pass, at least 30 for each unit
  and another batch from inputs added later. If the original changed or the pool
  gained inputs, `ata start --again [--part UNIT]` keeps the old baseline when the original
  changed and stages a proposal (`ask`/`auto`) or publishes under `skip`: restore the original, or
  approve the change.
- Daily comparison, gating, and inspection: `ata diff` (for two-command migrations) or
  `ata compare [units...]` compares the target during work, `ata add` adds inputs (or a generator
  for `ata diff`), `ata reproduce [units...]` precomputes original chunk fingerprints for copy
  scanning (reused by `--env local` and required for `--env separate`), and
  `ata --final [units...] [--again] [--strict] [--verbose] [--env local|separate] [--json]` runs
  the authoritative final check (defaulting to all supported discovered units). Its report for a
  person prints the independence facts (`outputs match`, one status for each check, and what was
  not checked; `--json` has them too), input origins, `pass_env` names,
  run/forced-run counts, refused `--again` requests, grouped differences (including crash `stderr`
  grouping suggesting `ata propose <unit> --ignore-stderr --reason "..."`) and grouped accepted
  differences across visible and revealed sealed arms, ATA-derived coverage ("what was never
  tried"), and three end states (`done`, `fix`, `waiting-for-decision`). Use `ata --final --again`
  to force a new run when nothing bound changed. `ata gate` remains available temporarily until
  legacy commands are removed. Read-only inspection commands live under `ata show <...>`
  (`ata show checkers`, `ata show baseline`, `ata show files`, `ata show context`,
  `ata show proposal`).
- Decisions: migration contracts and gate policies (`ata propose`; including the shorthand
  `ata propose <unit> --ignore-stderr --reason "..."` for both generated and custom manifests),
  removed inputs
  (`ata remove-inputs`), replaced recordings and `ata recover`. A waiting proposal changes nothing
  and stops nothing; at the end, `ata decide` shows each one to approve, reject or leave
  (`ata decide <ID> --approve|--reject` for one). The user may also decide in advance with
  `ata decide --mode ask|auto|skip`: `auto` accepts contract proposals at once, `skip` every
  proposal, which is weaker. Reports list what was accepted without the user. The `ata decide`
  card says that the proposer's reason is not checked, and shows for each contract rule how many
  visible inputs of the last final check it covers, with one example. `ata decide`,
  `ata recover`, `ata snapshot` and `ata --show-hidden [UNIT]` (the hidden inputs and results of
  the last check) require an interactive terminal; you can only propose. A shell of the same user
  can imitate the person, and ATA cannot prevent that
  ([state-and-trust §6.4](spec/state-and-trust.md#64-decision-modes-adr-034)).

### Team and CI workflow (`--env local` vs. `--env separate`)

- **Multi-developer local work (`--env local`)**: each developer runs `ata --final <unit>` (which
  defaults to `--env local`; `ata gate <unit>` remains temporarily) against their own default local
  authority directory. Never share a mutable authority directory across developer machines.
- **CI isolated verification (`--env separate --authority <dir>`)**: a trusted pre-stage with access
  to the original sources runs `ata reproduce <unit>` (and `ata start --again` as needed),
  which also makes and stores the sealed inputs,
  against a CI-owned authority directory; an isolated gate job with `original_files` physically
  absent on disk then runs `ata --final <unit> --env separate --authority <dir>` (or legacy
  `ata gate <unit> --env separate --authority <dir>` temporarily). CI **must** persist
  the updated authority directory (stored sealed inputs and pinned head) and `.ata/log.jsonl`
  across runs so revealed sealed batches are not replayed as fresh.

### Self-check

Before handing over, confirm the harness works: `ata start` must discover and record every
supported unit's scenarios without a failure (`ata status` shows units outside `--source` or not
accepted by the target as `not-supported`). Run `ata start` only when the user asked you to set up
and record; otherwise hand the command to the user. Then the writing agent takes over through
`ata-mcp`, which resolves the tool from the session.

## Building an *X Anything* tool

A published tool is the same kind of tool as a project tool, at wider scope. It does not link
against ATA; every part is a process speaking JSON over stdin/stdout.

### Protocol in brief

- **Manifest** `ata-tool.json`: `discover` and optional `context` operations, one or more
  `sources` entries (each an environment with its driver), `targets` (each with `prepare`, a
  driver, optional checkers, and optional `sources` listing accepted sources and per-combination
  `compare`), `files` and `lock_files` bindings, `scenario_pools` (unit → `{"pool": "<files-key>", "source": "<source>"}`,
  or a bare binding name when one source is declared), `original_files`, `shared_files` (project
  files and folders needed by both sides, non-overlapping with `original_files` and the target
  workspace), and `ignored_names` (names left out of every bound folder alongside `.git` and
  `.ata`). `original_files`, `shared_files`, and `prepare` artifacts may be folders (including
  `"."` for the whole workspace, though `target_artifact` must be a file)
  ([tool-protocol §2](spec/tool-protocol.md#2-tool-manifest-adr-018-adr-025)).
- **Operations** `discover`, `prepare` and optional `context`: one JSON request on stdin, one
  `{"ok": …}` or `{"error": …}` reply on stdout, in `default`, `refine` or `own` mode. `discover`
  returns `{"ok": {"units": [{"id": "…", "source": "…"}, …]}}` (bare IDs stay valid only when one
  source is declared). Refuse an unsupported target explicitly; never fall back silently
  ([tool-protocol §3](spec/tool-protocol.md#3-tool-operations-adr-018-adr-025)).
- **Drivers**: JSON-RPC 2.0, `initialize`, then `execute` (batch) or `begin`/`step` (sequence),
  then `shutdown`. ATA's built-in runner sends each scenario once
  ([tool-protocol §4](spec/tool-protocol.md#4-runner-and-driver-protocol-adr-002-adr-018)).
  A driver for a new runtime serves every tool for that runtime.
- **Checkers**: extra gate checks. A target's checkers run at every gate; `optional: true` ones
  run only under `--strict` (`ata --final --strict`, or legacy `ata gate --strict`) or when a user-approved gate policy pins them by `{name, digest}`.
  `ata show checkers` lists them ([verification §6](spec/verification.md#6-gate-policy-evidence-items-and-independence-adr-029-adr-030-adr-031)).
- **Internal host commands**: `operation`, `driver`, and `fuzzer` are internal host commands hidden
  from top-level `ata --help` (still invoked by tool manifests).

A tool cannot approve a contract, mark a unit verified, or override a mismatch.

### What evidence binds

- A **tool snapshot** (default ON for both `--tool` and `--manifest`): `ata start` copies the
  manifest and every bound file into `.ata/objects` and pins its digest in the signed log.
  Operations, drivers, and checkers run from the snapshot until replaced via `ata snapshot`. The
  gate verdict names each unit's source, the tool's origin (`installed` or `--manifest`), whether
  it was snapshotted, and any snapshot replacement since `start`; `ata_context` also names each
  unit's source.
- A **baseline** binds the unit's source section (`sources.<S>`): its driver entry, its
  `required_commands` and the stdout their checks printed, its files and inputs, `original_files`,
  `shared_files`, `ignored_names` (when nonempty),
  and the host identity when the original driver is a host command, but not the scenario pool. A change
  to what it binds—or changing the unit's source—makes the baseline stale, and a source check printing other
  stdout fails baseline reproduction unless its entry declares a `version` or `pattern` rule.
- **Target evidence** binds the canonical manifest (without the other targets), every `files`, `lock_files`, and `shared_files` (`shared.<key>`) entry, the
  prepared artifacts (files or folders, including `"."`), `target-artifact`, and `host` when any command is an `ata` host command; the
  gate report records the stdout of the target's `required_commands` checks. Bound folders are
  digested with `folder/0` (leaving out `.git`, `.ata`, and `ignored_names`); project files are
  bound by digest without being stored in `.ata/objects`.
- A **checker identity** covers its manifest entry and files, not the inputs it examines.

Name bound files in commands by key (`{"file": …}`, `{"artifact": …}`), not by path, so moving
identical bytes keeps baselines and checker approvals valid
([tool-protocol §5.3](spec/tool-protocol.md#53-canonical-digests-and-evidence-binding)).

### What evidence does not bind

- Under `--no-snapshot`, changes to live target-side files are recorded in the gate evidence but
  do not fail the gate, except for a pinned checker.
- In the `command` driver, `pass_env` binds only variable names, not their runtime values
  ([ADR-033](decisions.md#adr-033)).
- Digests say what was declared, not what an unconfined driver actually ran. `evidence:1` records
  `execution_isolation: {method, original_absent_checked}` (`--env local` temp-dir staging with
  `shared_files` and without `original_files`, `.git`, or `.ata`, or
  `--env separate --authority <dir>` with `original_files` physically absent on disk) alongside the
  precomputed fingerprint copy scan ([ADR-031](decisions.md#adr-031)). Same-OS-user confinement
  against a shell-capable agent is explicitly out of scope
  ([state-and-trust §8](spec/state-and-trust.md#8-trust-boundaries-and-security-assumptions-adr-019)):
  a shell-capable agent or same-user process can still edit `.ata/` or run local CLI commands
  (even imitate a terminal for `ata snapshot`), a target driver that reads `.ata/objects` or authority files can return the
  baseline, and a retry inside a driver goes undetected.
- A finite pool does not prove equivalence over every input.

Reference tools: [`tools/calendar`](../tools/calendar/) (default operations, no operation scripts) and
[`tools/textkit-pyo3`](../tools/textkit-pyo3/) (complete integration).
