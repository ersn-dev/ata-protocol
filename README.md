<h1 align="center">ATA — Anything To Anything</h1>

<p align="center">
  <b>Your coding agent writes the new program. ATA checks that it behaves like the old one.</b>
</p>

<p align="center">
  <a href="https://github.com/ersn-dev/ata-protocol/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/ersn-dev/ata-protocol/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-blue.svg"></a>
  <img alt="Status: experimental" src="https://img.shields.io/badge/status-experimental-orange.svg">
</p>

<p align="center">
  <a href="docs/STATUS.md">Status</a> · <a href="docs/spec/">Specification</a> · <a href="docs/decisions.md">Decisions</a> · <a href="CONTRIBUTING.md">Contributing</a>
</p>

> [!NOTE]
> ATA is experimental. Its commands and file formats can change without notice.

## What it is

You ask a coding agent to move a program to another language, framework or library. A compiler tells the agent when the code is broken. Nothing tells it when the behavior changed.

ATA does that part. It runs the old and the new program itself, compares what they do, and shows the difference on a small input. At the end it also tries inputs the agent has not seen, and writes one report for you. What the agent says about its own work does not count.

ATA has no AI inside, and it does not write code.

### Why the name

The idea came from [rust-anything](https://github.com/erkamyaman/rust-anything), a tool that helps coding agents move software to Rust and check that it still behaves the same. How much of that is only about Rust? Running programs, making inputs, comparing and keeping records are needed for every kind of migration. So: **Anything To Anything.**

## A first example

First [build ATA](#getting-started) and put `ata` on your `PATH`.

You have a Python program, `src/old.py`, and want it in Rust in `port/`:

```python
import sys

try:
    print(round(float(sys.argv[1])))
except (IndexError, ValueError, OverflowError):
    sys.exit("not a number")
```

`inputs.jsonl` holds a few inputs, one per line. `vary` lets ATA try other values in that place:

```json
{"args": [{"vary": "2.4"}]}
{"args": [{"vary": "7"}]}
```

Give ATA the command of the old program and the command of the new one. The new program does not have to exist yet.

```sh
ata start --old "python3 src/old.py" --new "port/target/release/app" \
  --build "cargo build --release" --inputs inputs.jsonl
```

```text
Set up. The manifest is ata/ata-tool.json; commit it with the folder it is in.
  old program: src
  new program: port
  both get: nothing else
  variables: PATH, and no others
  build: cargo build --release (runs in port)
Recorded 2 inputs for main
  main: recorded; the final check has not passed
Added to AGENTS.md: This migration uses ATA. Run `ata` first; when `ata --final` says the behavior check is done, no more ATA checks are needed unless you change the code.

How to go on:
- Write the new program in port. Do not change the old program or anything in .ata.
- After each part, compare both programs on the recorded inputs: ata diff
…
Next: write the new program in port, and compare after each part with ata diff as shown above
```

The agent writes code in `port/` and compares as it goes. The first version parses the number and prints `value.round()`:

```sh
ata diff
```

```text
Compared 2 recorded inputs and 100 made from them: 79 the same, 23 different
Tried: arguments. Options: none. Variables: none.

1. 14 inputs differ in exit code, stdout, stderr
  smallest input: {"args":[{"vary":"0 "}]}
  exit code: old 0, new 1
  stdout, line 1:
    old: 0
    new: (no more output)
  stderr, line 1:
    old: (no more output)
    new: not a number
…
3. 2 inputs differ in stdout
  smallest input: {"args":[{"vary":"2.5"}]}
  stdout, line 1:
    old: 2
    new: 3
…
Next: fix the new program, then run the same command again
```

Python rounds 2.5 to 2 and accepts a space after a number. Rust does neither. The agent fixes this until `ata diff` says:

```text
Compared 2 recorded inputs and 100 made from them: 102 the same
…
Next: add other inputs with ata add FILE, or run the final check: ata --final main
```

Then comes the final check:

```sh
ata --final
```

In a terminal, the report is the one for a person. An agent gets a shorter one.

```text
Decisions for main:
  decision mode: ask
Final check for main: Passed.
Behavior check done. Do not run it again. Finish anything else the person asked for, then report.
Checked 202 inputs (no stdin, no options, no environment variables).
outputs match: 202/202
inputs: 2 from start, 200 secret
final check runs: 1
environment variables passed: PATH
independence checks:
  original left out: pass (the files of the original were left out of the run folder)
  copied source: pass (no copied source of the original was found)
  secret inputs: pass (200 secret inputs ran and passed)
  checkers: not-applicable (no checker for calls to the original is part of this check)
  ATA did not check whether the program reaches the original another way.
  secret inputs: 200 ran, all passed
    from start inputs: 200 ran
  execution isolation: isolated copy (original absence checked)
  copy scan: passed
What was never tried:
  no input sent data on stdin
  no input passed command-line options
  no input set environment variables
  200 of 202 visible inputs have no vary marks, so ATA did not vary them
  sealed inputs stopped before trying every possible variation

Tools used before this check (a working record in .ata/work that is not protected):
  ata: 1 run
  ata start: 1 run
  ata diff: 2 runs, 1 found a problem
```

In practice you tell your agent something like "Move this project to Rust. Use ATA." and it runs these commands.

## How it works

1. **`ata start`**, once. It records what the old program does, writes `ata/ata-tool.json` and `ata/inputs.jsonl`, keeps its records in `.ata/`, and adds one line to `AGENTS.md` that tells agents to use it. In the final check each program gets only its own folder, `PATH`, and what you name: `--shared PATH` for data that both read, `--pass-env NAME` for a variable. `ata start` warns when the old program's text names a file of the project that the programs do not get, and `ata` and `ata --final` keep a line about it.
2. **`ata diff`**, after each part. It builds the new program and runs both on the recorded inputs. This is help while writing, not proof.
3. **`ata --final`**, before the agent says it is done. When the inputs the agent can see pass, ATA makes new ones it has not seen and runs those too.
4. **You read the report.** It says what matches, what differs, what was never tried, where the inputs came from, how often the check ran, and what waits for your decision.

Other commands you will meet:

| Command | Does |
| --- | --- |
| `ata` | Shows what is broken, out of date or never tried, and whether `ata --final` has run. A new session starts here |
| `ata add` | Records more inputs |
| `ata inputs` | Lists the recorded inputs. Never the hidden ones or unused sealed ones |
| `ata propose`, `ata remove-inputs` | The agent asks for a looser rule, or to drop a recorded input |
| `ata decide` | You approve or reject what the agent proposed |
| `ata recover` | You restart the trusted history after you moved or cloned the project |

In the middle of a migration, `ata` looks like this:

```text
State: not-checked
Next: ata diff main while you write the new program, then ata --final main

Migration: ata/ata-tool.json, new program in port
Decision mode: ask

main: not-checked
  Last final check: none yet
  Inputs: 2 recorded
  Never tried: no stdin, no options, no environment variables
  Last ata diff (a working result, not evidence): 102 inputs: 79 the same, 23 different, 0 not checked
    first difference: exit code, stdout, stderr on 14 inputs, for example {"args":[{"vary":"0 "}]}
```

`ata --final` ends in one of three ways: the check is done; there are differences to fix; or nothing is left for the agent and you have to decide. If nothing changed since the last run, it gives the same answer again. `--again` forces a new run, for changes ATA cannot see, such as a database. Under the decision mode `ask`, only you can force it.

The inputs ATA makes for the final check are called *sealed* (the report says *secret*). Once a result on them has been shown, they are normal inputs, and the next run uses new ones. A policy can also keep some recorded inputs hidden from the agent. You see those results with `ata --show-hidden`, in your own terminal.

## Compare two programs without setup

```sh
ata diff "python3 old.py" "node new.js" --inputs inputs.jsonl
ata diff "python3 old.py" "node new.js" --samples tests/fixtures/
```

With `old.py` as above and a `new.js` that uses `Math.round`:

```text
Compared 2 inputs and 100 made from them: 85 the same, 17 different
Tried: arguments. Options: none. Variables: none.

1. 7 inputs differ in stdout
  smallest input: {"args":[{"vary":"92337203685477580"}]}
  stdout, line 1:
    old: 92337203685477584
    new: 92337203685477580

2. 4 inputs differ in exit code, stdout, stderr
  smallest input: {"args":[{"vary":""}]}
  exit code: old 1, new 0
  stdout, line 1:
    old: (no more output)
    new: 0
  stderr, line 1:
    old: not a number
    new: (no more output)

3. 1 input differs in stdout
  smallest input: {"args":[{"vary":"2.5"}]}
  stdout, line 1:
    old: 2
    new: 3
…
Next: fix the new program, then run the same command again
```

- `--inputs FILE` reads one input per line; `-` reads them from stdin. `--samples DIR` gives each file in a folder on stdin.
- ATA compares stdout, stderr, the exit code and the changed files. Differences that look alike are one group.
- `--ignore-stderr` and `--ignore-file PATH` leave things out. `--read-with "stock.db=sqlite3 {} .dump"` compares what a command shows of a file.
- The programs run in copies of the project folder. This is **not a sandbox**: a full path still reaches your real files.
- Exit codes: `0` no difference found, `1` difference found, `2` could not check.

`ata diff --help` has the rest.

## Inputs, marks, and capture

An input is one JSON line with `args` and, if needed, `stdin`, `env`, and `files` (`path` to a string or `$bytes`):

```json
{"args": ["--sum", "1", "2"]}
{"args": ["read", "a.txt"], "files": {"a.txt": "hello\n"}, "env": {"LANG": "C"}}
```

ATA varies data values automatically by default (in `args`, `stdin`, per-input `files`, and `env`), while keeping flags, likely subcommands, and `files` path arguments fixed.

- Wrap a value in `{"fixed": ...}` to lock it, or `{"vary": ...}` to force an auto-fixed position to vary. Explicitly `fixed` positions are listed honestly in `ata --final`.
- `ata diff` makes 100 more inputs by default (`--extra N` sets the count; `--extra 0` makes none).
- The programs really run. Lock any value where `0`, an empty text, or another record's number could delete, overwrite, or send something.

Add inputs at any time. No approval is needed.

```sh
ata add more.jsonl
ata add "python3 more.py" --as generator
ata add --record [--out FILE] [--sequence] -- <cmd>
```

A generator is a program that prints input lines. Saved generators work on both generated and hand-written manifests: `ata diff` runs them with `ATA_SEED=0`, and `ata --final` runs them in their own secret batch with a fresh OS random `ATA_SEED` and binds the generator's content digest in evidence.

`ata add --record` (CLI only) captures deduplicated inputs from live traffic or external/spawned runs: it runs an HTTP reverse proxy or a CLI shim (one-shot with `-- <cmd>`, or live until Enter/EOF without it). Use `--out FILE` to inspect the JSONL before adding, and `--sequence` to keep multi-step HTTP requests in one scenario. In-process test suites (`supertest`, `TestClient`, `pytest`, `httptest`) are not intercepted; read them and pass the inputs with `ata add inputs.jsonl`.

To stop counting a recorded input, use `ata remove-inputs`. It counts until you approve the removal.

"No difference" means no difference on the inputs that ran. An exact limit such as 2000 is rarely hit by chance, so give inputs at the limits you know.

## Decisions and contracts

Sometimes the new program should behave differently, for example to fix a bug. The agent cannot just accept that. It *proposes* a change to the **migration contract**:

| Category | Meaning |
| --- | --- |
| `preserve` | Behave like the old program |
| `may-differ` | A defined difference is allowed |
| `match-type` | Another value of the same type is allowed. ATA proposes this for values that change on every run, such as random ids |
| `must-change` | Meet a new expectation instead |
| `excluded` | Not part of the claim |
| `new-requirement` | New behavior the old program does not have |

```sh
ata propose main --ignore-stderr --reason "error texts differ between languages"
ata decide
```

`main` is a *unit*, one checked part of a migration. A proposal stops nothing. Until you approve it, the difference still counts. `ata decide` shows the waiting ones, each with what it covers in the last final check; the reason of the agent is marked as not checked. Only you can approve.

You can also decide in advance, once per project, with `ata decide --mode`:

- `ask` (default): every proposal waits for you.
- `auto`: contract proposals take effect at once.
- `skip`: every proposal takes effect, also removed inputs, check policies and new recordings. This is weaker: recorded results can change without you.

Every report says which mode was used and what was accepted without you. After you reject a proposal of a unit, every other proposal of that unit waits for you in every mode.

## When you need a manifest

`ata start --old ... --new ...` covers command-line programs. You write a **manifest** (`ata-tool.json`) by hand when that is not enough, for example for Python functions, HTTP services or your own extra checks. ATA still runs both sides and decides.

See [Writing a manifest](examples/README.md).

## Connecting an agent

An agent with a shell can run `ata` directly. For an agent without one, or one you want to keep away from ATA's records, register `ata-mcp`:

```json
{"mcpServers": {"ata": {"command": "ata-mcp", "args": ["--project", "/path/to/project"]}}}
```

It offers `ata_status`, `ata_start`, `ata_diff`, `ata_add`, `ata_final`, `ata_inputs` and `ata_propose`. It has no way to approve a proposal or to set a decision mode. More for agents: [docs/agents.md](docs/agents.md).

## Limitations

- A finite set of inputs cannot show that two programs are equal. The result is only as good as the inputs and what is compared.
- ATA is **not a sandbox**. Both programs, the build command, drivers and checkers run as your user.
- ATA sees what the programs print, return and write in their copy of the project. It does not see requests they send, or speed, looks or security.
- An agent with a shell as your user is not stopped by ATA. It can edit `.ata/`, read the key in the authority directory, and imitate you at a terminal.
- Hidden results are kept from the agent's ATA commands. The recorded inputs and results stay readable in `.ata/` to anything that runs as your user.
- The first recording needs no approval. Run `ata start` yourself before the agent starts if that matters.
- The final report also lists which `ata` commands ran and which generators, checkers and drivers were added. It comes from `.ata/work/tools.jsonl`, which has no protection. It is not evidence.
- Several parts of the specification are not built yet. See [STATUS.md](docs/STATUS.md).

### Keeping the agent away from ATA's records

- Run the agent's shell and file tools in a container that can write only the folder of the new program.
- Mount the old program read-only.
- Leave out `.ata/`, the authority directory (`~/.local/share/ata` by default) and the `ata` command.
- Run `ata-mcp` outside the container.
- Run `ata --final` and `ata decide` yourself, in your own terminal.

**This does not confine the new program.** ATA runs it as your user, so its code can read and change what you can. A program that only starts the old one by its full path passes the final check, unless the output of the old program names its own file (such as a traceback).

So run the new program once where the old one does not exist, and read it for code that starts other programs or opens files outside its folder.

## Getting started

Build with the pinned Rust toolchain:

```sh
git clone https://github.com/ersn-dev/ata-protocol.git
cd ata-protocol
cargo build --locked --release -p ata-cli -p ata-mcp
target/release/ata --help
```

`ata` and `ata-mcp` land in `target/release/`. Put that folder on your `PATH`.

`ata start` creates a signing key and other records outside your project, in `$XDG_DATA_HOME/ata` (by default `~/.local/share/ata`). If you move or clone the project, run `ata recover`. It shows which commands the pinned copy of the manifest runs and asks you to confirm them, because the log that names this copy is not trusted any more. For a migration set up from two commands, `ata start --inputs FILE` (or `--samples DIR`) then proposes the first recording, and you accept it with `ata decide`. If you delete `.ata/`, `ata` refuses to start again at the same path and names the records to restore or delete.

For separate build and check machines, see `ata reproduce`, `ata snapshot` and `ata --final --env separate` under *Advanced* in `ata --help`.

All development checks: `python3 scripts/check.py` (also needs Python, Go and Node.js). Workflow: [CONTRIBUTING.md](CONTRIBUTING.md). The most useful contribution is a real migration and a report of what was missing.

## Project structure

| Crate | Role |
|---|---|
| `types` | Shared data types. No business logic |
| `kernel` | Decides: plan, check, comparison, records. No I/O |
| `host` | Manifest, snapshot, checkers, drivers, processes, state store |
| `drivers` | The drivers built into `ata` (`command`, `http-sequence`) |
| `runtime` | Connects the kernel to the front ends; reports; comparing two programs |
| `cli` | The `ata` command |
| `mcp` | The `ata-mcp` server |
| `testkit` | Shared test fixtures |
| `e2e` | End-to-end tests |

Dependencies point one way ([AGENTS.md](AGENTS.md)). Each crate's `//!` map in `lib.rs` or `main.rs` lists its modules.

Outside `crates/`: [`examples/`](examples/) holds working CLI, manifest/checker, and HTTP service examples; `schemas/`, `conformance/` and `conformance-js/` let other implementations check themselves against [the specification](docs/spec/); `docs/` holds decisions, pitfalls and status.

## Direction

The goal: you only need your agent, and ATA is its toolbox. Agents write the same helper scripts in every migration. ATA keeps them ready and tested, so the agent writes only what is special to your project.

It is **not yet shown** that ATA saves an agent work, or gives better results than the agent alone. The next measurement is [#163](https://github.com/ersn-dev/ata-protocol/issues/163); its criteria are in [#158](https://github.com/ersn-dev/ata-protocol/issues/158), with the rest of the plan.

## License

[Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE). The license does not grant rights to the "ATA" name.
