<h1 align="center">ATA — Anything To Anything</h1>

<p align="center">
  <b>The agent's toolbox for code migrations, and an independent judge of the result.</b>
</p>

<p align="center">
  <a href="https://github.com/ersn-dev/ata-protocol/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/ersn-dev/ata-protocol/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-blue.svg"></a>
  <img alt="Status: experimental" src="https://img.shields.io/badge/status-experimental-orange.svg">
</p>

<p align="center">
  <a href="docs/STATUS.md">Status</a> · <a href="docs/spec/">Specification</a> · <a href="docs/decisions.md">Decisions</a> · <a href="CONTRIBUTING.md">Contributing</a>
</p>

> [!IMPORTANT]
> ATA changed direction on 2026-12-23 ([ADR-032](docs/decisions.md#adr-032), [#158](https://github.com/ersn-dev/ata-protocol/issues/158)). Of the new daily commands, `ata`, `ata inputs`, `ata start`, `ata diff`, `ata add`, `ata --final`, and `ata decide` (with decision modes) work today. The remaining session commands are replaced step by step ([#160](https://github.com/ersn-dev/ata-protocol/issues/160)).

In a migration, a coding agent writes the new code and decides how to work. ATA does the work every agent would otherwise do itself: run both programs, make more inputs, compare, group the differences and shrink them. ATA runs both sides itself, so the evidence never depends on what an agent says. Only the gate can call a unit verified, and only the user approves looser rules.

Today there are two ways to use it:

- **`ata diff OLD NEW`** compares two command-line programs on the same inputs, without any setup. After `ata start --old ... --new ...`, `ata diff` alone runs both programs on the recorded inputs. It helps while writing the new program; it is not evidence for the gate.
- **A session** (`ata start`, `ata add`, `ata --final`, `ata decide`) sets up a migration, records the original once, checks the target against it, also on inputs the agent has not seen, and keeps the evidence. The agent connects through `ata-mcp`. Start from two command-line programs (`ata start --old ... --new ... --inputs ...`) without writing a manifest, or from a **tool** manifest (`ata start --manifest ...` / `--tool ...`) that says which units exist and how to build and run each side.

A tool turns one or more source runtimes into one or more target runtimes: rust-anything turns 11 languages into Rust, and X→Y is the narrowest case. An *X Anything* tool is a published tool; a project tool is the same thing for one project. A manifest declares one or more sources (each an environment—runtime plus driver—never interpreted by ATA) and one or more targets; a session migrates to one target and can pin one source with `--source`.

- **For coding agents:** a migration loop with recorded baselines, precise mismatch evidence, and a gate whose verdict the agent cannot set or override through ATA's interfaces ([Limitations](#limitations) lists what that does not cover).
- **For tool authors:** bring your own drivers, checkers and operations instead of rebuilding recording, replay, comparison, and state.
- **For everyone:** language-neutral formats and protocols. ATA is written in Rust; the tools built on it do not have to be.

> [!NOTE]
> ATA is under active development. The reference runtime works end to end, but its interfaces are drafts and change without notice. This README separates what works **today** from where the project is **going**.

## Why Anything To Anything?

The idea for ATA came from [rust-anything](https://github.com/erkamyaman/rust-anything), a tool that helps coding agents migrate software to Rust and verify that the resulting implementation preserves its behavior.

While looking at its approach, a question came up: how much of the infrastructure behind a Rust migration is actually specific to Rust?

Recording behavior, generating test cases, replaying inputs, comparing outputs, managing state, and coordinating agents are problems that appear in many kinds of migrations. A developer migrating Java to Go needs much of the same infrastructure as someone migrating Python to Rust, replacing a database, or changing a web framework.

Rather than building another migration tool with a different destination, ATA takes the common parts of these workflows and makes them reusable, so that a *Go Anything*, a *Java Anything*, or a one-off migration does not have to rebuild them.

Hence the name: **Anything To Anything.**

ATA is not intended to support every transformation by itself. It is a foundation on which transformations can be supported independently.

## How it works

A migration involves two implementations: an original and a target.

ATA runs scenarios against the original, records the relevant observations, and uses them to evaluate the target. Observations can include return values, errors, mutations, output, or other effects exposed by an execution driver.

```mermaid
flowchart LR
    S([Scenarios]) --> O
    S --> P
    subgraph rec [Record once]
        O[Original] --> B[(Baseline)]
    end
    subgraph rep [Replay every attempt]
        P[Target] --> Obs[Observations]
    end
    B --> C{Compare under the<br/>migration contract}
    Obs --> C
    C -->|mismatch| E[Mismatch evidence<br/>for the next attempt]
    E -.-> P
    C -->|no mismatch| G{{Verification gate}}
    G -->|pass| V([verified])
    G -->|fail| F([not verified])
```

The transformation itself is performed by an agent, a developer, or a specialized tool. After each attempt, ATA compares the target with the baseline; when a discrepancy is found, the agent uses the evidence to investigate and try again. The gate then replays the scenarios once more and decides whether the requirements are met. ATA maintains the migration state.

For example, Python's `round` rounds halves to even, while JavaScript's `Math.round` rounds them up. A TypeScript target that uses `Math.round` compiles and passes ordinary tests, but a recorded scenario exposes the difference:

| Input | Original (`round`) | Target (`Math.round`) | Result |
|---|---:|---:|---|
| 2.4 | 2 | 2 | Match |
| 2.5 | 2 | 3 | Mismatch |
| 3.5 | 4 | 4 | Match |

In real applications, discrepancies involve database state, Unicode handling, serialization, error semantics, filesystem changes, or interactions between operations. The mechanism for finding them should not be reinvented for every language pair.

### What a run looks like

```mermaid
sequenceDiagram
    actor User
    participant ATA
    participant Agent
    User->>ATA: ata start
    User->>Agent: migrate the units, with ata-mcp connected
    loop until a comparison has no mismatch
        Agent->>ATA: ata_context (findings, contract, tool hints)
        Agent->>Agent: write the target
        Agent->>ATA: ata_compare
        ATA->>ATA: build the target, replay scenarios, compare
        ATA-->>Agent: the visible mismatches
    end
    Agent->>ATA: ata_gate
    ATA-->>Agent: verified, or why not
    Note over User,ATA: Only the user approves contracts and policies
```

A real gate on a deliberately wrong target of the repository's `inc` test fixture (output abridged):

```console
$ ata gate inc
Gate failed for "inc": 1 match, 1 mismatch
  outputs match: 1/2
  mismatches outside the approved contract
  sha256:e399166d… after-call: preserve match
  sha256:69760727… after-call: preserve mismatch
    after-call:$.result.ok: type
      expected: 2
      actual: null
Next: fix the target, check with ata compare inc, then re-run ata gate inc
```

With a correct target, the same command reports `Gate passed for "inc": 202 match` (the 2 recorded scenarios and 200 sealed ones that ATA made for this check; a slow program gets fewer, but at least 30) and `ata status` reports `"inc" (original): verified`.

## Who ATA is for

First of all, ATA is for someone who gives a migration to a coding agent and wants to trust the result. Its parts can also be used to build tools and drivers. The table shows the goal, what works today, and the open work.

| You want to… | Goal | Today | Open work |
|---|---|---|---|
| **Migrate one project** | Tell an agent to migrate the project with ATA. It needs no other setup from you, and you read one report. | `ata start --old ... --new ... --inputs ...` sets up a migration from two commands and records the original in one step; `ata diff` compares both programs during work; `ata add` records more inputs or saves a generator. A custom manifest binds directly with `ata start --manifest`, using the default operations, the `command` driver and a pool from `ata scenarios encode`; see [Migrating one project today](#migrating-one-project-today); agents read [`docs/agents.md`](docs/agents.md). A runtime the shipped drivers do not cover still needs a driver. | [#160](https://github.com/ersn-dev/ata-protocol/issues/160), [#127](https://github.com/ersn-dev/ata-protocol/issues/127), [#161](https://github.com/ersn-dev/ata-protocol/issues/161) |
| **Build an *X Anything* tool** | Ship your own migration tool in its own repository with its own user experience; ATA provides recording, execution, comparison, state, the gate, and the agent connection. | Works: see [Building an *X Anything* tool today](#building-an-x-anything-tool-today). Interfaces are drafts, language drivers are vendored into the tool, and one manifest can declare one or more sources and targets. | None planned now |
| **Write a reusable component** | Write a driver, scenario generator, or checker once and have unrelated tools reuse it. | Drivers and checkers work; tools vendor them and reference them by binding key. A language driver is written once per language or runtime and serves either side of every tool. `ata add CMD --as generator` saves a generator for session-backed `ata diff`, and `ata diff --inputs -` reads inputs from any generator; the final gate does not run generators. | [#127](https://github.com/ersn-dev/ata-protocol/issues/127), [#160](https://github.com/ersn-dev/ata-protocol/issues/160) |

Whatever you build, some things are not yours to change: comparison, migration contract and policy approval, state, and the verification gate belong to ATA's kernel. A tool can contribute observations, evidence, and hints; it cannot mark a migration verified, approve a contract, or override a mismatch.

## Comparing two programs

`ata diff` runs an old and a new command-line program on the same inputs and shows where they differ. With two commands it needs no manifest, session or setup; after `ata start --old ... --new ...`, `ata diff` alone runs the saved commands and options on the recorded visible inputs and keeps its last answer in `.ata/work/last-diff.json` (output abridged):

```console
$ cat inputs.jsonl
{"args":[{"vary":"2"}]}
{"args":[{"vary":"7"}]}
$ ata diff "python3 old.py" "node new.js" --inputs inputs.jsonl --ignore-stderr --extra 300
Compared 2 inputs and 300 made from them: 82 the same, 220 different
Tried: arguments. Options: none. Variables: none.
…
4. 2 inputs differ in stdout
  smallest input: {"args":[{"vary":"2.5"}]}
  stdout, line 1:
    old: 2
    new: 3
…
Note: Only these inputs were compared, and not what the programs do outside the project folder.
Note: stderr differed on 197 of the inputs and was not counted.
Note: Only the first differing line is shown, and one group can hold more than one mistake. --json lists every input of a group.
Next: fix the new program, then run the same command again
```

- `--samples DIR` gives every file in a folder on stdin, one input each. `--inputs FILE` reads one JSON object per line with `args` and optional `stdin` and `env`; `--inputs -` reads the lines from stdin, for example from a generator. Both can be used together.
- Without `--extra`, only the given inputs run, once per program.
- `--extra N` also makes N inputs from the given ones, each with a change in what you mark: a half, a negative number, a date that does not exist, a missing line. Both programs behave the same on the two given inputs here, and only the made ones show the difference. The same inputs always give the same new ones.
- A mark says: whatever stands here does no harm. ATA cannot know that, and the programs really run, so it changes only what you mark with `vary`. In `{"args":["round","--dry-run","1",{"vary":"2.5"}]}` only `2.5` changes, in `{"vary":"--size=10"}` only `10`, and stdin only as `"stdin":{"vary":"a 1\n"}`. With `--samples`, `--extra` itself is the mark.
- Before you mark something, ask: could `0`, an empty text or the number of another record here delete, overwrite or send something? Then do not mark it. That is often so for subcommands, switches, names of files, record numbers and limits such as `--older-than 30`.
- The answer names what was never changed, with `…` for what did change. `--json` lists all of it.
- `Tried` names what the inputs used, so a missing option is easy to see. ATA only knows the options you give.
- The programs run in copies of the project folder, so no run sees what another one left, and nothing is left in the project. After a run, what it changed is put back.
- The files a program changed are compared byte by byte, not by time or permissions, and shown as in `git status`: `M stock.db, D old.txt, A out/new.txt`. Leave a log or a cache out with `--ignore-file PATH`. Changes in `.git`, `.venv`, `node_modules`, `__pycache__`, `.cache`, `.pytest_cache`, `.mypy_cache` and `.ruff_cache` never count.
- Where other bytes can mean the same, `--read-with FILE=COMMAND` compares what a command shows of the file, as `textconv` does in Git: `--read-with "stock.db=sqlite3 {} .dump"` or `--read-with "*.json=jq -S . {}"`. `{}` stands for the file. The command runs in the copy and without a shell. When it fails, that input counts as not checked.
- This is no sandbox. A program still reaches everything by its full path, also your project folder, and what a link leads to outside of it. So use paths from the project folder, and full ones only for what is outside of it. When files in the project folder itself changed during the runs, by a program or by you, the answer names them and does not say that there is no difference (exit code `2`), and ATA makes no more inputs.
- The copies are in the temporary folder (`TMPDIR`), or in your cache folder when there is no room, and are removed at the end; what a killed `ata diff` leaves, the next one removes. Too little room in both is an error.
- By default up to 8 inputs run at once (`--jobs N` sets the number), fewer when more copies would take longer or have no room.
- With `--extra`, ATA runs the old program again for the first 10 groups. If it gives another output for the same input, the answer says that the difference may not be real.
- stdout, stderr, the exit code and the changed files are compared exactly. With `--ignore-stderr`, stderr does not count, and the answer says on how many inputs it differed. This helps between languages, where error texts are rarely the same.
- Differences that look alike are one group. With `--extra`, ATA looks for a smaller input that shows the same for the first 5 groups. Made inputs with characters that people rarely type come last.
- Commands run without a shell. They get your environment, except `XDG_DATA_HOME` and `ATA_AUTHORITY_DIR`. Characters such as `|` and `>` are refused unless they are quoted.
- Exit codes: `0` no difference found, `1` difference found, `2` could not check. A run that reaches `--timeout-seconds` is never counted as the same: if only the new program is still running, that is a difference.

The result helps while writing the new program. It is not evidence for the gate.

## Migrating one project today

You do not need a dedicated *Python-to-Node* product to migrate one service or command-line program.

For two command-line programs, `ata start` sets up a project manifest and records the old program in one step without writing a manifest by hand:

```sh
ata start --old "python3 src/old.py" --new "port/target/release/app" \
  --build "cargo build --release" --shared data --inputs inputs.jsonl
```

Optional flags cover program directories when the command does not show them (`--old-dir`, `--new-dir`), environment variables beyond `PATH` (`--pass-env`), sample directories (`--samples`), timeouts (`--timeout-seconds`), and `ata diff` filters (`--ignore-file`, `--read-with`, `--ignore-stderr`, which apply to `ata diff` at once and open a contract proposal for the final check).

The daily loop from there:

1. **Start once:** `ata start` generates `ata/ata-tool.json` and `ata/inputs.jsonl`, snapshots the manifest, records the old program, adds one line to `AGENTS.md`, and prints how to go on.
2. **Compare while writing:** `ata diff` builds and runs both programs on the recorded inputs (plus extra inputs for `vary` marks and any saved generators). Add more recorded inputs at any time with `ata add FILE` (or `ata add CMD --as generator` for `ata diff`; `--remove` removes a saved generator). At any time, `ata` alone says how the migration stands and what to do next, and `ata inputs [UNIT]` lists the visible recorded inputs with their ids. Neither runs a program.
3. **Re-record or update setup if needed:** run `ata start --again` (with `--part UNIT` for one unit) if the original changed. For a generated manifest, `ata start --again --old ... --new ...` can also update setup options (`--old`, `--new`, `--build`, `--shared`, `--pass-env`, `--timeout-seconds`) while keeping both folders fixed.
4. **Final check and decide:** run `ata --final` for the final check (add `--again` to force a new run when nothing bound changed, or `ata propose <unit> --ignore-stderr --reason "..."` to propose ignoring `stderr` differences without writing a contract file), and `ata decide` (or set `--mode ask|auto|skip` once per project) for any waiting proposals. `ata --show-hidden [UNIT]` shows you the hidden inputs and results of the last check; only a person in a terminal can run it. `ata gate` remains available temporarily until legacy commands are removed.

When a built-in command-line setup does not fit (for example, a Python module tested through `python-function`, an HTTP service, or custom operations), a one-off migration uses a small **project tool**: an ATA tool that lives next to the project and is never published.

Why a project tool at all, if an agent does the work? Because it is the measurement the agent must pass. ATA's kernel knows no languages, so the project tool says how to find units, how to build the target, and how to run each side.

[`docs/agents.md`](docs/agents.md) tells an agent what to do in each role: writing the target, or setting up the project tool for another agent.

Keep the project tool out of the writing agent's reach whenever possible. By default (for both `--manifest` and `--tool`), `ata start` copies the manifest and every file it binds into `.ata/objects` (content-addressed) and pins that snapshot digest in the signed log; operations, drivers, and checkers then run from the snapshot rather than live files on disk. Replacing the snapshot (`ata snapshot`) needs a person in a terminal and is never exposed by `ata-mcp`. With `--no-snapshot`, ATA runs live tool files directly (`"snapshot": false` in the session): the baseline still binds each unit's original side, while `prepare` and the target driver are only recorded in gate evidence (see [Limitations](#limitations)).

1. **Write the project tool** (or ask a setup agent to) in a directory outside the target workspace: an `ata-tool.json` that uses the default `discover` and `prepare` (no script) and a driver: one built into `ata`, `["ata", "driver", "command"]` (for anything run from a command line) or `["ata", "driver", "http-sequence"]` (for stateful HTTP services), or a language driver vendored from [`drivers/`](drivers/), such as [`python-function`](drivers/python-function/) for Python function calls. Add the scenarios to record (`ata scenarios encode` turns scenario bodies into a pool).
2. **Bind it and record the original yourself,** before the writing agent starts (the first baseline of a unit is published without an approval step):
   ```sh
   ata start --manifest tool/ata-tool.json --workspace migrated
   ```
   `--manifest <path>` uses a project-relative manifest path without `ATA_TOOL_PATH` (and is mutually exclusive with `--tool <name>`). Add `--source <S>` to pin one source, `--target <R>` when several targets are declared, or `--no-snapshot` to run live files on disk. `ata start` sets up the session, discovers units, and records the baselines in one step; run `ata start --again [--part UNIT]` later if the original changes or new inputs are added to a pool.
3. **Hand the migration to an agent**, by giving it `ata-mcp`, which resolves the tool directly from the session (no `ATA_TOOL_PATH` required). The agent reads findings and each unit's source with `ata_context` (or `ata_discover` / `ata_record` if not yet recorded), writes the target, and calls `ata_compare` and `ata_gate` until the gate passes, or until only a waiting proposal keeps it from passing. `ata-mcp` (`AgentRuntime`) runs `--env local` temp-dir staging, copy scan, and sealed inputs (matching CLI `ata --final` and legacy `ata gate`), and surfaces safe non-hidden failure reasons and structured `requires_human` / `next_command` handoffs.
4. **Review and decide.** Intentional differences become migration contract proposals. No work stops for one: at the end, `ata decide` shows each waiting proposal to approve, reject or leave (or decide in advance with a [decision mode](#decision-modes)). If you edit the tool after `start`, run `ata snapshot` yourself to update the pinned snapshot.

For common cases step 1 is configuration, not code ([#38](https://github.com/ersn-dev/ata-protocol/issues/38)); `crates/e2e/tests/cli/command_driver.rs` gates such a manifest end to end. Still open: a runtime without a built-in or language driver needs one written. The host sends a batch driver one scenario per call and bounds each call to 30 seconds; a timed-out scenario fails on its own and the driver restarts for the next one, and after three timeouts in a row the rest do not run. A project tool and an *X Anything* tool are the same kind of tool at different scope: one serves a single project, the other is published and serves many.

## Building an *X Anything* tool today

A tool is a directory with an `ata-tool.json` manifest and the commands it names. It does not import ATA or link against its Rust code: every operation is a command that reads one JSON request on stdin and writes one JSON reply on stdout. [`tools/textkit-pyo3`](tools/textkit-pyo3/) is a complete example that verifies rust-anything's PyO3 port of a Python module.

### What your tool can change

Every step of a migration has a built-in default in ATA. Your tool keeps it, configures it in its manifest, or brings its own program for it, written in any language. Your tool never changes how ATA verifies: the hidden scenarios, the comparison the user approved, and the gate stay with ATA.

| To… | Built in | Bring your own |
|---|---|---|
| list the units to migrate | list them in `scenario_pools` | a `discover` command |
| build the target | a build command in `slots.build` | a `prepare` command |
| run the original or the target | `ata driver command` (a program per scenario step) and `ata driver http-sequence` (stateful HTTP services) | a language driver from [`drivers/`](drivers/) or elsewhere, or a driver you write in any language |
| write scenarios | `ata scenarios encode` | any program that writes a scenario pool |
| compare results | exact equality; the user approves differences per unit in a contract | drivers that report errors as shared `x-` kinds |
| add checks to the gate | — | a checker; it runs at every gate, or only when asked for if it is `optional` |
| tell the agent about a unit | ATA's findings, read through `ata_context` | a `context` command that adds your hints |
| connect an agent | `ata-mcp` | a custom workflow over the CLI, MCP or the kernel API |

The exact contract of each point is in [tool-protocol §1.1](docs/spec/tool-protocol.md#11-extension-points).

The steps below build a tool end to end.

**1. Describe the sources and targets in a manifest.** One manifest declares one or more sources (each an environment—runtime plus driver—whose name ATA never interprets) and one or more targets: how to find units, how to build each target, how to execute each source and target, and which sources each target accepts (plus optional per-combination `compare`). `scenario_pools` maps each unit to `{"pool": "<files-key>", "source": "<source>"}` (a bare binding name stays valid only when one source is declared). The sketch below is abridged; a real manifest also binds its files and scenario inputs, as in `textkit-pyo3`.

```json
{
  "schema": "urn:ata-protocol:schema:manifest:0",
  "name": "go-anything",
  "version": "0.1.0",
  "operations": {
    "discover": {"mode": "default", "command": ["ata", "operation", "discover"]}
  },
  "sources": {
    "python": {"driver": {"name": "python-function", "version": "0.1.0", "execution": "batch",
                          "command": ["python3", "drivers/python-function/driver.py"], "slots": {"module": "calc"}}}
  },
  "targets": {
    "go": {
      "prepare": {"mode": "own", "command": ["python3", "prepare.py"]},
      "driver": {"name": "go-function", "version": "0.1.0", "execution": "batch",
                 "command": ["go-function-driver"], "slots": {"package": "calc"}},
      "sources": {"python": {"compare": {"key_order": true, "messages": false, "error_native": false}}}
    }
  }
}
```

**2. Use the default operations or write your own.** ATA ships `ata operation discover`, which returns the units of the manifest's `scenario_pools`, and `ata operation prepare`, which runs an optional build step and binds the target files listed in its `slots` ([`tools/README.md`](tools/README.md#3-discover-and-prepare)). Write a command when they do not fit:

| Operation | Receives | Returns |
|---|---|---|
| `discover` | The session (`root`, `workspace`, `target`) | `{"ok": {"units": [{"id": "calc", "source": "python"}, …]}}` (bare IDs stay valid only when one source is declared) |
| `prepare` | The session and one `unit` | `{"ok": {"artifacts": {…}, "target_artifact": …}}`: the built target's files under the target workspace |

Everything specific to your tool stays inside these commands and your own code: type mapping, bridge generation, migration strategy.

**3. Execute each side with a driver.** A driver speaks a small JSON-RPC protocol and turns scenarios into observations. Drivers come in two layers ([Architecture](#architecture)):

- **Built-in drivers** ship in the `ata` binary (`crates/drivers/`) and are language-neutral: `ata driver command` runs programs from a command line, and `ata driver http-sequence` drives stateful HTTP services. A manifest names them as host commands and binds no driver file.
- **Language drivers** under top-level [`drivers/`](drivers/) execute libraries and modules inside one language's runtime. They are not compiled into `ata`: a tool vendors the files of the driver it uses and binds them. Today [`drivers/python-function`](drivers/python-function/) covers single-step Python function calls; multi-step stateful objects and methods, and async calls, are planned for broader language drivers.

A driver is written per language or runtime, not per target language or language pair, and is bidirectional: the same driver runs the `original` or the `target` side in every tool. Pair-specific or domain type and error mapping stays out of the driver, in a value codec the tool selects through `slots.value_codec`, a slot with the same meaning in every driver. A protocol or runtime that neither layer covers plugs in a custom driver through the same JSON-RPC protocol. Once a language driver exists, every migration tool for that language can reuse it: contribute it to `drivers/` here or publish it independently. (`operation`, `driver`, and `fuzzer` are internal host commands hidden from top-level `ata --help`, though still invoked by tool manifests.)

**4. Optionally guide the agent and add checks.** An `operations.context` command adds your tool's hints to the context the agent receives through `ata_context` (which also names each unit's source). `targets.<R>.checkers` adds extra checks, such as a type checker, that run at every gate; one marked `optional: true` runs only under `ata --final --strict` (or legacy `ata gate --strict`) or when the user's gate policy requires it. A policy requires a checker by name and identity digest (`{"name": …, "digest": "sha256:…"}`); run `ata show checkers` (or `ata show checkers --json`) to list each target checker's `{name, version, digest}`, or read `data.ata.checkers` in `ata_context`. Other read-only inspection commands likewise live under `ata show <...>` (`ata show baseline`, `ata show files`, `ata show context`, `ata show proposal`).

A manifest can carry a `note` for the agent (at most 1000 characters). `ata` shows it as text from the manifest.

**5. Install and run.** Put the tool directory under `~/.config/ata/tools/<name>/` (`$XDG_CONFIG_HOME/ata/tools/<name>/` when that is set), list it in `ATA_TOOL_PATH` (when set, ATA searches only those directories), or point `ata start --manifest <path> --workspace <dir>` directly at a project-relative `ata-tool.json` without `ATA_TOOL_PATH` (mutually exclusive with `--tool`). Then, in the project to migrate:

```sh
ata start --tool go-anything --target go --workspace migrated
# or, for an uninstalled project tool or to pin one source / run live files:
# ata start --manifest tool/ata-tool.json --target go --source python [--no-snapshot] --workspace migrated
# after the original changes or a pool gains inputs:
# ata start --again [--part <UNIT>]
# at any time, without approval:  ata add bodies.jsonl [--part <UNIT>]
# to stop counting an input:      ata remove-inputs <UNIT> <SCENARIO_ID> --reason "…" (waits for ata decide)
# connect your agent through ata-mcp: it writes each unit's target and runs the gate
ata status
```

`ata start` refuses a target that accepts none of the declared sources, discovers units, and records the baselines in one step. With `--source <S>` (or when a unit's source is not accepted by the target), units from other sources appear as `"not-supported"` (`not supported in this session` / `not supported by this target`) and are never recorded or gated. `ata --final` (add `--again` to force a new run when nothing bound changed; `ata gate` remains temporarily until legacy commands are removed), `ata compare` and `ata reproduce` accept `[units...]` (defaulting to all supported discovered units). Use `ata propose <unit> --ignore-stderr --reason "..."` to propose ignoring `stderr` differences without hand-writing a contract file. By default, `ata start` snapshots the manifest and every bound file into `.ata/objects` (replaced only by the user via `ata snapshot`); pass `--no-snapshot` to run live files on disk (`"snapshot": false`). The gate verdict names each unit's source, the tool's origin (`installed` or `--manifest`), snapshot status, and any snapshot replacement since `start`. The agent drives the steps itself through `ata-mcp`, which resolves the tool from the session.

**Current limits for tool authors:** a tool vendors any language driver it uses and binds its files (built-in drivers need no files), with no packaging yet. A second target or source pin runs as a separate session, which records its own baseline. See the [tool protocol](docs/spec/tool-protocol.md) and [`tools/`](tools/) for details.

## Migration contracts

Preserving every behavior is not always desirable. If a migration is meant to fix a bug, exact comparison with the original rejects the correct implementation.

Suppose an API returns HTTP 500 for invalid input, and the migration should change it to 422 without affecting anything else:

| Scenario | Original | Expected | Target |
|---|---|---|---|
| Valid request | 200 | Preserve | 200 |
| Invalid input | 500 | 422 | 422 |
| Missing resource | 404 | Preserve | 200 |

The second row is an intentional improvement; the third is a regression. A migration contract records the difference:

| Category | Meaning |
|---|---|
| `preserve` | Match the original behavior. |
| `may-differ` | Permit a defined difference. |
| `must-change` | Satisfy a new expectation for existing behavior. |
| `excluded` | Exclude behavior from the verification claim. |
| `new-requirement` | Satisfy a requirement without an original baseline. |

Contracts are approved by the user. Agents and tools may propose changes; they cannot authorize them. All five categories work today.

The `ata decide` card says that the proposer's reason is not checked. For each rule of a contract proposal it shows, from the last final check, on how many visible inputs the rule covers a difference, with one real example. It says when that check is from before the last change, or when no check has run. For a relaxed comparison setting it can have no example. `ata decide` runs no program for this.

### Decision modes

A waiting proposal changes nothing and stops nothing. To decide in advance, set a mode once per project with `ata decide --mode ask|auto|skip`:

- `ask` (default): every proposal waits for you.
- `auto`: contract proposals take effect at once.
- `skip`: every proposal does, also removed inputs, gate policies and new recordings. It is weaker: recorded results and the gate policy can change without you.

Every report names the mode and lists what was accepted without you before the verdict. Once you reject a proposal of a unit, every other proposal of that unit waits for you in every mode. Only you can set a mode, in an interactive terminal; a shell of the same user can imitate that, so each change of mode is listed in the reports.

## Architecture

ATA sits between two ends that can each be anything. Drivers are the connectors: a driver for a language or runtime plugs that end in, and every migration from or to it can reuse it. ATA in the middle stays the same. A tool, such as an *X Anything* tool, configures ATA for a family of migrations; an agent connects from the other side, through MCP, and writes the target; ATA decides.

```mermaid
flowchart LR
    subgraph from [" Original: anything "]
        direction TB
        f1[Python library] ~~~ f2[Java service] ~~~ f3[Express API] ~~~ f4[(Oracle schema)]
    end
    d1[/driver\]
    core{{"<b>ATA</b><br/>record · replay<br/>compare · gate"}}
    d2[/driver\]
    subgraph to [" Target: anything "]
        direction TB
        t1[Rust crate] ~~~ t2[Go service] ~~~ t3[FastAPI app] ~~~ t4[(PostgreSQL schema)]
    end
    from <==> d1 <==> core <==> d2 <==> to
    tool([Tool · X Anything]) -.->|manifest · operations| core
    ag([Agent]) -.->|MCP| core
```

The ends shown are illustrations of the design; the drivers that exist today are `ata driver command` (command-line programs), `ata driver http-sequence` (HTTP services), and [`drivers/python-function`](drivers/python-function/) (Python function calls).

Drivers come in two layers. Built-in drivers (`crates/drivers/`) are compiled into `ata` and language-neutral: they reach any program through its CLI or HTTP interface. Language drivers (top-level `drivers/`) run libraries and modules inside one runtime; they are not compiled into `ata`, and tools vendor them. Each language driver is written once per language or runtime and is bidirectional, so the driver that records a Python original also verifies a Python target, in any tool; type and error mapping specific to a language pair or domain lives in a value codec chosen through the standard `slots.value_codec`, not in the driver. Any other protocol or runtime plugs in a custom driver through the same JSON-RPC protocol.

Language drivers live in `drivers/` next to the protocol for now, so one CI checks both; once several language drivers mature, they are meant to move into a dedicated drivers repository.

Inside, ATA separates reusable migration infrastructure from a closed verification kernel. Supporting a new language should never change the rules by which evidence is evaluated.

The kernel works with scenarios, observations, migration contracts, and evidence; it knows nothing about Python, Rust, HTTP, or any migration strategy. "Closed" refers to its authority, not to the visibility of its source.

What a tool can change at each step, built in or with its own program, is listed under [What your tool can change](#what-your-tool-can-change).

See [ADR-023](docs/decisions.md#adr-023) and [ADR-024](docs/decisions.md#adr-024) for the decisions behind this split, and the [specification](docs/spec/) for the standard that independent implementations can follow without Rust.

## Current results

The experiments so far use Python function execution, an existing PyO3 target implementation from rust-anything, and multi-step HTTP applications.

| Experiment | Result |
|---|---|
| Text processing recordings | 1,053 matching rows |
| Side-effect recordings | 1,286 matching rows |
| Existing PyO3 target | 1,053 recorded cases, plus 397 cases in a separate unit kept back from the target (not the kernel's hidden partition) |
| Planted incorrect implementations | 11 of 12 detected, the same verdicts as rust-anything's own driver |
| Warm verification of 1,053 rows | 0.26 seconds on the author's machine |

The HTTP prototype exercises multi-step scenarios, multiple observation points, and intentional behavior changes. Tests also cover incomplete execution, fabricated observations, stale evidence, state recovery, and independent conformance.

These results establish parts of the verification infrastructure. They do not yet show that ATA improves how well coding agents migrate software. The next measurement is described in [#158](https://github.com/ersn-dev/ata-protocol/issues/158). See [STATUS.md](docs/STATUS.md) for the full evidence.

## Limitations

- A finite set of scenarios cannot establish equivalence over every input; verification is only as good as its scenarios, observations, and comparison rules.
- The runtime is not a sandbox. Tools, drivers, checkers and the agent run as your OS user. The gate evidence records how the target ran (`execution_isolation`): `ata --final --env local` (and legacy `ata gate --env local`), the default, builds and runs it in a temporary copy of the target workspace without `.ata/` and the tool's declared original files; `--env separate` runs it in the checkout itself and records whether those original files are absent. Neither stops a process from reading files by their full path. A target-side driver or runner that reads recorded baselines from `.ata/objects` can return them as the target's observations and pass a wrong target; a runtime test demonstrates this with a dishonest driver on a gate without the temporary copy ([STATUS.md](docs/STATUS.md)).
- A new program that only starts the old one by its full path passes the final check, unless the old program's output names its own file (such as a traceback). ATA leaves the original files out of the copy, but it does not check whether the program reaches the original another way. `ata` and the final report for a person now say that this is not checked.
- The final report also sums up which `ata` commands ran, what came after a failed check, and which generators, checkers and drivers were added to the project. It comes from `.ata/work/tools.jsonl`. This is a working record without protection: anyone who can write the project can change it. It is not evidence.
- By default (`ata start` without `--no-snapshot`), ATA snapshots the manifest and every bound file into `.ata/objects` and pins its digest in the signed log, so operations, drivers, and checkers run from the snapshot and edits to live tool files on disk do not affect the session unless the user runs `ata snapshot`. Under `--no-snapshot`, ATA runs live files directly: each unit's baseline binds its original side and a gate policy pins required checkers, while `prepare`, the target driver, and the rest of the target side are only recorded in the gate evidence (changing them does not fail the gate).
- The agent cannot approve anything, set a decision mode or update a snapshot through `ata-mcp`, but an agent with a shell as the same OS user is not stopped by ATA. It can edit `.ata/` or read the local HMAC key and pinned head in the local authority directory (`~/.local/share/ata` by default), and it can run the `ata` CLI, which is the user's interface: `ata compare` there shows results for hidden scenarios that `ata-mcp` withholds. `ata decide`, `ata recover`, `ata snapshot` and `ata --show-hidden` require an interactive terminal; that prevents accidental use, not a determined one: a shell of the same user can imitate the person.
- The first baseline of a unit is published without an approval step, and an agent can record it through `ata_record`. Adding inputs needs no approval either. Only replacing recorded results, removing an input, or a first record after `ata recover` needs `ata decide`, unless you set the mode `skip`. Record the original yourself before an agent starts.
- Hidden scenarios hide the kernel's results from the agent, not the scenarios themselves: recorded baselines and scenario inputs stay readable in `.ata/` to anything that runs as your OS user.
- Several parts of the accepted standard are not implemented yet (see the tables above and [STATUS.md](docs/STATUS.md)).

ATA's goal is to make the basis and boundaries of verification explicit, not to make unconditional correctness guarantees.

## Getting started

Build with the repository's pinned Rust toolchain:

```sh
git clone https://github.com/ersn-dev/ata-protocol.git
cd ata-protocol
cargo build --locked --workspace
cargo run --bin ata -- --help
```

The build places `ata` and `ata-mcp` in `target/debug/`. For your MCP client, add `target/debug` to `PATH` or give the client the absolute path of `ata-mcp`.

`ata start` enrolls the checkout in a local authority directory outside it: `$XDG_DATA_HOME/ata`, by default `~/.local/share/ata`. The signing key, pinned history head, session pin and private gate data live in its `keys/`, `heads/`, `sessions/` and `private/` directories, each under the checkout's enrollment ID (the hex SHA-256 of the canonical checkout path). A moved or cloned checkout goes through `ata recover`. After it, on a migration set up from two commands, `ata start --inputs FILE` (or `--samples DIR`) proposes the first recording; decide it with `ata decide`, then run `ata start`. If `.ata/` was deleted, `ata` refuses to start a new session at the same path and names the enrollment: restore `.ata/`, or delete that enrollment's entries to start over.

To let an MCP-capable agent drive a migration, register `ata-mcp` in its configuration:

```json
{"mcpServers": {"ata": {"command": "ata-mcp", "args": ["--project", "/path/to/project"]}}}
```

The MCP server exposes 10 tools: discovery, recording, adding inputs (`ata_add_inputs`), removal proposals (`ata_propose_removal`), target file listing (`ata_files`), comparison (`ata_compare`), contract proposals, context, gate, and status. It runs `--env local` temp-dir staging, copy scan, and sealed inputs (matching CLI `ata gate`), and surfaces safe non-hidden failure reasons, the independence facts (`outputs match`, and one status for each check: `original-left-out`, `copied-source`, `secret-inputs`, `checkers`, each `pass`, `fail`, `not-run` or `not-applicable` with a reason), and structured `requires_human` / `next_command` handoffs. It deliberately exposes no way to approve proposals or to set a decision mode: that stays with the user (`ata decide`).

The full development checks also need Python, Go and Node.js: `python3 scripts/check.py`. See [AGENTS.md](AGENTS.md).

## Project Structure

| Crate | Role |
|---|---|
| `types` | Shared data contract: values, IDL, scenarios, baselines, contracts, policy, state, the session log (`log`) and API types. No business logic. |
| `kernel` | Pure decision core: plan, gate, reproduce, built-in comparison, ledger, independence, review and the agent channel. No I/O. |
| `host` | Tool host: manifest, snapshot lock, checkers (`checker`), the runner-side driver session, subprocess and host commands, operations, copy scan, fuzzer and the filesystem state store (`store`). |
| `drivers` | The drivers shipped in `ata` (`ata driver command`, `ata driver http-sequence`) and their shared JSON-RPC framing. |
| `runtime` | Embeds the kernel for local front ends: open and init, sealed inputs, workspace isolation, context and responses. Also compares two programs without a session (`diff`). |
| `cli` | The `ata` binary: argument parsing and terminal output. |
| `mcp` | The `ata-mcp` server. |
| `testkit` | Shared test fixtures (depends on `types` only). |
| `e2e` | End-to-end tests across the `ata` and `ata-mcp` binaries and runtime entry points. |

Dependencies point one way: `kernel` and `host` use only `types`; `drivers` builds on `host`;
`runtime` wires `kernel` and `host`; `cli` (which also serves `drivers`) and `mcp` sit on `runtime`;
`e2e` only tests. `cli` and `mcp` wrap `Runtime` methods and hold no business logic.

Each crate is a shallow tree: at most one folder level below `src/`, `tests/contract/` and
`tests/conformance/` as the crate's integration targets.

```text
crates/
  types/    src/{lib,value,json,idl,sides,scenario,baseline,contract,policy,compare,
                 independence,sealed,state,log,api,decisions}.rs
  kernel/   src/{lib,api,record,reproduce,compare,plan,gate,ledger,independence,context,review,agent,
                 decisions,hidden_view,latest}.rs
            src/gate/{attempt,hidden,sealed,replay}.rs
  host/     src/{lib,store,manifest,snapshot,checker,process,operation,driver,json,copy_scan,
                 fuzzer,prerequisite,folder,working_copy}.rs, src/copy_scan/{index,scan}.rs
  drivers/  src/{lib,rpc,builtin}.rs, src/builtin/{command,http_sequence}.rs
  runtime/  src/{lib,open,sealed_inputs,workspace,snapshot,context,response,diff,final_report,add,
                 channel,example,hidden,independence,inputs,proposals,start,status,tool_log,work}.rs
            src/diff/{copies,input,group,kept,multiply,reader,session,shrink}.rs
            src/start/{manifest,trial}.rs
  cli/      src/{main,args,output,commands}.rs
            src/commands/{add,decide,diff,driver,final_check,fuzzer,hidden,inputs,operation,
                          scenarios,start,status,tool_use}.rs
  mcp/      src/{main,tools}.rs
  testkit/  src/lib.rs, src/bin/ata-inc-fixture.rs
  e2e/      src/lib.rs, tests/{manual_loop,mcp,parity}.rs, tests/cli/ (one file per CLI flow)
```

Beyond the crates:

```text
crates/drivers/     Built-in, language-neutral drivers compiled into `ata` (command, http-sequence)
drivers/            Bidirectional language drivers, not compiled into `ata`; tools vendor them
                    (such as python-function, with its value codecs)
tools/              Fixture and example tools (manifests, pools, operations) used by tests and docs
schemas/            Shared data schemas
conformance/        Implementation-independent fixtures
conformance-js/     Independent JavaScript checks
docs/               Specification, decisions, pitfalls, and project status
```

Module and test layout rules: [Rust module and test standard](CONTRIBUTING.md#ata-rust-module--test-standard).

## Contributing

The most valuable contribution is often a real migration done with ATA and a report of what was missing. Drivers, checkers and tools that live outside this repository help in the same way: they test whether ATA really is general, which the project's own examples cannot.

A language driver is the most reusable of these: once written, every migration tool for that language can use it, on either side. Contribute it to [`drivers/`](drivers/) here or publish it independently; the [driver protocol](docs/spec/tool-protocol.md#4-runner-and-driver-protocol-adr-002-adr-018) is the only contract.

Inside this repository, see [CONTRIBUTING.md](CONTRIBUTING.md) for the workflow and [AGENTS.md](AGENTS.md) for checks and invariants.

## Direction

The goal is that you only need your agent, and ATA is its toolbox. In every migration, agents write the same scripts again: collect inputs, make more of them, compare, find the smallest example. These scripts cost time, have their own bugs, and are thrown away. ATA keeps them ready and tested, so the agent writes only what is special to the project.

Planned, and not available yet: one final check with one report, a short view of where the migration stands ([#160](https://github.com/ersn-dev/ata-protocol/issues/160)), and collecting inputs from a project's own tests ([#127](https://github.com/ersn-dev/ata-protocol/issues/127)). The whole plan is in [#158](https://github.com/ersn-dev/ata-protocol/issues/158).

It is not shown yet that ATA saves an agent work or gives better results than the agent alone. [#163](https://github.com/ersn-dev/ata-protocol/issues/163) measures this.

The transformations that motivate the design range from Python to Rust and Java to Go, through framework, database, and dependency upgrades, to refactors within one language. There is no predefined list of migration pairs; the project succeeds if developers use it for transformations nobody anticipated, without waiting for the core to implement them.

## License

ATA is licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE). The license does not grant rights to the "ATA" name or other trademarks.
