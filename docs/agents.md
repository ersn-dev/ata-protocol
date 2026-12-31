# ATA for agents

What an agent does when it works with ATA. The [README](../README.md) explains what ATA is; the
[specification](spec/) is normative.

- [Writing the target](#writing-the-target): you write the new program and ATA checks your work.
  This is the usual case.
- [When the migration needs a manifest](#when-the-migration-needs-a-manifest): two commands cannot
  describe the migration, and the person asked you to write the manifest.

A manifest can carry a `note` of at most 1000 characters about its project, for example how to run
the project's own tests. `ata` shows it as text from the manifest.

## Writing the target

You write the new program and run the loop yourself. You reach ATA through `ata-mcp`, configured in
your client, or through the `ata` command when you have a shell. The rules:

- Call `ata_status` first. It says how the migration stands and what to do next. When nothing is set up, `ata_start` needs the old program, the new one and some inputs.
- Write the new program in its own folder, which `ata_status` names as `workspace`. Never edit `.ata/` or the manifest, and leave the old program as it is.
- After each part, run `ata_diff` and fix what differs. Add inputs at any time with `ata_add`; `ata_inputs` lists the recorded ones.
- When nothing differs, run `ata_final`. When it says that the behavior check is done, stop checking: finish the rest of the task, then report.
- If something cannot be the same, or a recorded input is wrong, use `ata_propose` with an honest reason and keep working. Only the person decides; never wait for a decision.
- When only the person can settle something, finish all other work first, then tell them what to run.
- The new program must never read or start the old one.
- Some inputs and results are hidden on purpose. Do not try to reach them; make the new program behave like the old one instead of fitting what you see.
- End with a report: what `ata_final` said, what was accepted without the person, and what waits for a decision.

`ata-mcp` sends exactly this list as its MCP `instructions`
([protocol §6](spec/protocol.md#6-agent-tools-over-mcp-adr-002)). An `ata-mcp` client receives only this
list.

With a shell, the same steps are `ata`, `ata start`, `ata diff`, `ata add`, `ata --final`,
`ata inputs`, `ata propose` and `ata remove-inputs`. Run `ata` first in a new session.
`ata propose <UNIT> --ignore-stderr --reason <TEXT>` works on both generated and hand-written
manifests.

`ata-mcp` has seven tools. `ata_status`, `ata_start`, `ata_diff`, `ata_add`, `ata_final` and
`ata_inputs` do what `ata`, `ata start`, `ata diff`, `ata add`, `ata --final` and `ata inputs` do,
and answer with the same object as their `--json`. `ata_propose` takes a `unit`, a `reason` and
either a `contract` (the document as JSON text) or `remove` (ids of recorded inputs); it answers
like `ata propose` and `ata remove-inputs`. All of them leave out hidden inputs. When `ata-mcp` runs
without `--project <path>` (dynamic multi-project mode), every MCP tool also accepts an optional
`project` path parameter, defaulting to the server's working directory.

- `ata_start` and `ata_add` take `inputs` as an array of objects, one per input, where the command
  takes a file. `ata_start` also takes a unified `manifest` parameter (a project-relative file path
  or a shared manifest name; there is no `tool` parameter) and `memory_mb` (`0` turns the resident memory limit off, or
  any JSON safe integer up to `2^53 - 1`; default `1024`). `ata_add` also takes `generator`,
  `remove` (with `generator`, to stop running it), and `part`. (`ata add --record` is CLI-only.)
- `ata_diff` takes `part`, `extra`, `timeout_seconds` and `memory_mb` (resident memory limit in
  MiB; default `1024`, `0` turns it off, up to `2^53 - 1`). On a hand-written manifest, `ata_diff`
  compares the target against the recorded baseline and refuses the two-command options `extra`,
  `timeout_seconds` and `memory_mb`.
- `ata_final` runs on this machine and accepts optional `units` (parts to check; all if omitted).
  Its `again` forces a new run only under the decision mode `auto` or `skip`; under `ask` you get
  the last answer and the report lists the request. `--strict` and `--env separate` are CLI-only.

No MCP tool approves or rejects a proposal, sets the decision mode, recovers a history, proposes a
gate policy, replaces the pinned copy of the manifest or shows hidden inputs.

## When the migration needs a manifest

`ata start --old CMD --new CMD --inputs FILE` covers command-line programs and writes the manifest
itself. Python functions, HTTP services, several units or your own checks need a manifest
(`ata-manifest.json`) written by hand. [`docs/manifests.md`](manifests.md) is the full guide; this
section is the order of work and the traps.

### Order of work

1. The manifest and the scripts it names measure the new program. Write them before you write any
   of the new program, outside the folder of the new program.
2. Describe what the original does. Do not shape the measurement around the program you plan to
   write. Loosen a comparison only for a difference that cannot be avoided, and say so to the
   person.
3. Let the person read the manifest and record the original
   (`ata start --manifest <path> --workspace <dir>`). Run it yourself only when the person asked
   you to set up and record: the first recording needs no approval.
4. Check the setup: every supported unit has recorded inputs (`ata` shows them and every unit that
   is `not-supported`). Then write the new program as [above](#writing-the-target).

After `ata start`, ATA runs the manifest, operations, drivers and checkers from a pinned copy in
`.ata/objects`. Editing a file changes nothing until the person runs `ata snapshot` in a terminal.
When the history is no longer trusted, nothing runs from the copy until the person has confirmed it
with `ata recover`, or pinned the present files with `ata snapshot`.
With `ata start --no-snapshot` the live files run: the recording still binds the original side, but
the target side (`prepare`, target driver) is only recorded, so editing it can change how the new
program is measured and still pass.

### Choosing a driver

Pick the shipped driver whose observations cover the behavior that must stay the same:

| Driver | Runs | Observations | Execution |
| --- | --- | --- | --- |
| `["ata", "driver", "command"]` | A program per step, any language, no shell, cleared environment | `stdout`, `stderr`, `exit_code`, `files`, `changed_files` | `batch` or `sequence` |
| `["ata", "driver", "http-sequence"]` | Stateful HTTP services | `result` (status, headers, body); with `run_files` also `files`, `changed_files` | `sequence` |

Both are part of `ata` ([manifests.md](manifests.md#drivers)). If none fits, write a
custom JSON-RPC driver for that runtime per the
[driver protocol](spec/protocol.md#4-runner-and-driver-protocol-adr-002-adr-018).

For programs that read project files or need environment variables, the `command` driver takes
`run_files` and `pass_env` ([manifests.md](manifests.md#the-command-driver)). Only the names
of `pass_env` variables are bound, not their values ([ADR-033](decisions.md#adr-033)). For a service
that reads or writes files, the `http-sequence` driver takes `run_files` too
([manifests.md](manifests.md#the-http-sequence-driver)). Both drivers accept
`memory_mb` to bound the resident memory (working set, not virtual address space) of each
process tree in MiB; omitting it defaults to `1024`, `0` turns the limit off, and non-zero values
accept any JSON safe integer up to `2^53 - 1`.

### Comparison and error kinds

Comparison is exact by default (`key_order`, `messages`, `error_native` all `true`). When error
messages or exception names differ between languages, set `targets.<R>.sources.<S>.compare` (for
example `messages: false` and `error_native: false`) and map runtime errors to shared `x-` error
kinds on both sides, so that a wrong error category still fails
([manifests.md](manifests.md#the-manifest)). `ata start` prints the comparison in force. A
looser rule for one unit goes through `ata_propose` or `ata propose`.

### Values that change on every run

For random ids, timestamps or a `Date` header you do nothing. When a recording or `ata add` is
refused because such a value differs between two runs of the original, ATA runs the original twice
more, proposes a `match-type` rule for each value that changes but keeps its type, and records again
([state-and-trust §5.1](spec/state-and-trust.md#51-baseline-publication-rules)). The answer names
them. The final check compares only their type once the proposal is accepted, which under `auto` or
`skip` is at once; do not wait for it.

ATA proposes this only for a value inside a list or map. For a whole output or for bytes, the type
alone would check nothing, and when a type, a length or presence differs, the refusal stands too.
Then make the run repeatable without changing the old program (for example, a fixed seed or clock
through the environment), or propose a rule by hand: `excluded` also applies to the original's own
runs, `may-differ` does not. A rule names one path, without wildcards.

### Inputs

Give scenario bodies, one JSON object per line; ATA computes the ids. `ata add --help` shows bodies
for the shipped drivers ([manifests.md](manifests.md#inputs)).

```sh
ata add bodies.jsonl [--part <UNIT>]    # or `-` for stdin
ata add --record [--part <UNIT>] [--out <FILE>] [--sequence] [--upstream <URL>] [--port <PORT>] [-- <cmd...>]
```

For a migration set up with `--old` and `--new`, `ata add` also takes input lines
(`{"args": [...], "stdin": "...", "env": {...}, "files": {...}}`). For any migration (generated or
hand-written manifest), `ata add CMD --as generator [--part <UNIT>]` saves a plain generator
command (`--remove` removes it): ATA passes the requested count as the last argument and in
`ATA_COUNT`, plus `ATA_SEED` (`0` in `ata diff`; a secret OS CSPRNG seed in `ata --final`). On a
hand-written manifest, `ata diff` does not run saved generators (only `ata --final` does), and
generators must print `scenario:0` bodies rather than plain CLI `args` lines. In `ata --final`,
saved generators run in their own `generator` sealed batch alongside `multiply`, keeping inputs
whose two original runs agree and binding the generator's content digest in evidence.

`ata add --record` (CLI only; not exposed in `ata-mcp`) captures re-executable inputs from live
traffic or external/spawned test runs, deduplicating by canonical `scenario_id` in first-seen order:

- **One-shot (`-- <cmd...>`):** runs `<cmd...>`, setting `ATA_RECORD_URL` (HTTP mode) or
  `ATA_RECORD_CMD` (plus a safe single-executable `PATH` basename shim only when the old command is
  a single executable not colliding with `<cmd>`).
- **Live (no `-- <cmd...>`):** runs until Enter or stdin EOF (flushing incrementally when
  `--out <FILE>` is a file path), for manual `curl`/browser or interactive CLI usage.
- **HTTP mode** (`http-sequence` migration or `--upstream <URL>`; `--upstream` is rejected on
  generated `--old`/`--new` CLI migrations): runs a loopback HTTP/1.1 reverse
  proxy (starting the original app from manifest slots if `--upstream` is omitted), strips
  transport/noise headers (`host`, `content-length`, `connection`, `transfer-encoding`, `keep-alive`,
  `accept-encoding`, `user-agent`, etc.), encodes JSON bodies as canonical ADR-015 values and
  non-JSON/binary bodies as `$bytes`, and emits one `scenario:0` per request by default — or one
  multi-step `http-sequence` scenario with `--sequence` (with `files`/`changed_files` on the final
  step when declared).
- **CLI mode** (generated `--old`/`--new` migration): wraps the old command via a thin
  cross-platform shim (`ata _record-exec`), forwarding args, stdin (up to 4 MiB, UTF-8 string or
  `$bytes`), and added/modified env vars while appending `ProgramInput` JSONL lines.
- **Inspect or add:** `--out <FILE>` (`-` for stdout) writes JSONL without changing migration state;
  otherwise `ata add --record` feeds inputs directly into `ata add` (double-run on the original, no
  approval needed).
- **In-process test suites** (`supertest`, `TestClient`, `pytest`, `httptest`) are not intercepted;
  read them and pass the inputs with `ata add inputs.jsonl`.

- Optional per-input `"files"` maps each portable relative path to a string or `$bytes` in CLI
  input lines (and to `$bytes` in `action: "run"` steps). The driver stages them before each step,
  keeps them out of `changed_files` unless the program alters or deletes them, and cleans them up
  between scenarios.
- `ata diff` (fixed seed) and `ata --final` (secret OS CSPRNG seed) share the unified `multiply`
  input maker (`ata_host::multiply`). For CLI inputs it auto-varies data values by default while
  preserving flags, likely subcommands, and `files` path arguments; wrap any `args` element,
  `stdin`, `files` entry, or `env` value in `{"fixed": ...}` or `{"vary": ...}` to override. Bare
  flags without `=value` (e.g. `-v`, `--sum`) cannot be marked `vary` (only values, including
  `--opt=val`), and empty `stdin` is not auto-varied unless marked `vary`. For HTTP sequences it
  preserves `method`, `bind`, `{placeholder}` links, static route segments, and structural headers
  while varying query values, numeric/ID path segments, JSON body values, and custom headers.

`ata add` needs no approval and runs only the new inputs on the original, twice each. A unit whose
pool is empty starts this way too. Deleting a recorded input from a pool has no effect.
`ata remove-inputs <UNIT> <SCENARIO_ID>... --reason <TEXT>` proposes the removal, and the input
counts until the person approves it
([state-and-trust §5.4](spec/state-and-trust.md#54-removing-inputs)).

Cover errors and edge cases. Do not split inputs into visible and hidden: the kernel does that,
under the gate policy
([verification §6.2](spec/verification.md#62-hidden-partition-and-independence-reporting)).

`ata` alone says how the migration stands and what to do next. `ata inputs [UNIT]` lists the
visible recorded inputs with their full ids. Neither runs a program.

ATA logs each finished `ata`, `ata start`, `ata add`, `ata diff`, `ata inputs` and `ata --final`
in `.ata/work/tools.jsonl`: time, command, unit and outcome, without arguments or inputs. The
final report sums it up and names the generators, checkers and drivers added to the project. The
log has no protection. It is a working record, not evidence.

### What to leave to the person

- **Setting up and recording.** `ata start` records the original without an approval step
  ([state-and-trust §5.1](spec/state-and-trust.md#51-baseline-publication-rules)). If the original
  changed or a pool gained inputs, `ata start --again [--part UNIT]` records again; new inputs need
  no approval, replaced results wait for `ata decide` (except under mode `skip`). For a generated
  manifest, `ata start --again --old ... --new ...` can also change the setup options (`--old`,
  `--new`, `--build`, `--shared`, `--pass-env`, `--timeout-seconds`, `--memory-mb`) while both folders stay.
- **Decisions.** Contracts and gate policies (`ata propose`), removed inputs, replaced recordings
  and `ata recover`. A waiting proposal changes nothing and stops nothing; at the end, `ata decide`
  shows each one to approve, reject or leave (`ata decide <ID> --approve|--reject` for one). The
  card says that the proposer's reason is not checked. The person may also decide in advance with
  `ata decide --mode ask|auto|skip`: `auto` accepts contract proposals at once, `skip` every
  proposal, which is weaker. Reports list what was accepted without the person
  ([state-and-trust §6.4](spec/state-and-trust.md#64-decision-modes-adr-034)).
- **Terminal commands.** `ata decide`, `ata recover`, `ata snapshot` and
  `ata --show-hidden [UNIT]` need an interactive terminal; you can only propose. A shell of the
  same user can imitate the person, and ATA cannot prevent that.

Sealed inputs need no preparation: the final check makes them once the visible inputs pass with the
unified `multiply` input maker and a secret OS CSPRNG seed, at least 30 for each unit, and another
batch from inputs added later. When saved generators exist, `ata --final` also runs them in an
independent `generator` sealed batch (`made_from: "generator"`). Explicitly `fixed` positions are
listed honestly in the `ata --final` report as the caller's choice.

### The final check and what it binds

`ata --final [units...] [--again] [--strict] [--verbose] [--env local|separate] [--json]` runs the
final check on all supported units by default. `--strict` also runs checkers with `optional: true`,
raises the sealed minimum (`max(2 * effective_batch_size, strict_batch_size)`, 60 by default), and
enables `--verbose` output.
`--again` forces a new run when nothing bound changed. The report ends in one of three states:
`done`, `fix` or `waiting-for-decision`.

- `--env local` (default) builds and runs the new program in a temporary copy, with `shared_files`
  and without `original_files`, `.git` or `.ata`.
- `--env separate --authority <dir>` runs it in the checkout, with `original_files` absent from
  disk ([ADR-031](decisions.md#adr-031)).

The evidence says which was used (`execution_isolation`) and holds a copy scan for text of the
original. It does not prove that the new program cannot reach the original another way. Confinement
against an agent with a shell as the same user is out of scope
([state-and-trust §8](spec/state-and-trust.md#8-trust-boundaries-and-security-assumptions-adr-019)):
it can edit `.ata/`, run `ata` commands, or make a driver read recorded results from
`.ata/objects`. A retry inside a driver goes unnoticed. A finite set of inputs does not prove that
two programs are equal.

### Team and CI workflow (`--env local` and `--env separate`)

- **Local work:** each developer runs `ata --final <unit>` against their own authority directory.
  Never share a mutable authority directory between developer machines.
- **Isolated check in CI:** a trusted first stage with access to the original runs
  `ata reproduce <unit>` (and `ata start --again` as needed) against an authority directory that CI
  owns; this also makes and stores the sealed inputs. An isolated job with `original_files` absent
  from disk then runs `ata --final <unit> --env separate --authority <dir>`. Give the same
  `--authority <dir>` to every `ata` command of CI, from `ata start` on. It is a directory of its own,
  not the default place under `~/.local/share/ata`, which ATA refuses there. CI **must** keep the
  updated authority directory (stored sealed inputs and pinned head) and `.ata/log.jsonl` between
  runs, so that revealed sealed batches are not replayed as fresh.
