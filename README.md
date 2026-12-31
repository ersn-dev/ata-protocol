<h1 align="center">ATA — Anything To Anything</h1>

<p align="center">
  <b>You only need your agent and ATA. Helps agents migrate software, then independently verifies it.</b>
</p>

<p align="center">
  <a href="https://github.com/ersn-dev/ata-protocol/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/ersn-dev/ata-protocol/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-blue.svg"></a>
  <img alt="Status: experimental" src="https://img.shields.io/badge/status-experimental-orange.svg">
</p>

<p align="center">
  <a href="docs/STATUS.md">Status</a> · <a href="docs/spec/">Specification</a> · <a href="docs/manifests.md">Manifests</a> · <a href="examples/README.md">Examples</a> · <a href="docs/decisions.md">Decisions</a> · <a href="CONTRIBUTING.md">Contributing</a>
</p>

> [!NOTE]
> ATA is experimental. Its commands and file formats can change without notice.

## What ATA is

When you ask a coding agent to migrate a program to another language, framework, or library, a compiler tells the agent when the code will not build. Nothing tells it when the behavior quietly changed — and an agent grading its own work is not proof.

ATA fills both halves of that gap:

- **During the migration, it is the agent's toolbox.** ATA runs the old and new programs itself, varies inputs automatically, compares outputs and changed files, groups similar failures, and shrinks each one to a small counterexample.
- **At the end, it is an independent judge.** ATA runs secret inputs the agent has never seen, checks execution isolation and copied source, enforces your approved migration contract, and writes one auditable report. What the agent claims about its own work does not count.

Everything ships as a ready-to-use CLI (`ata`) and MCP server (`ata-mcp`), built on an open, language-neutral standard (**`ata-protocol`**). When built-in commands are not enough, you or your agent can inspect the schemas, customize a manifest, or add generators, checkers, and drivers in any language — with no SDK.

ATA has no AI inside, and it does not write code.

```text
Your coding agent (CLI or ata-mcp)                     You (human reviewer)
  │                            │                         │
  │  1. Fast toolbox loop      │  2. Final gate          │  3. Review & decide
  ▼                            ▼                         ▼
┌─────────────────────────┐  ┌─────────────────────────────────────────────┐
│  Migration Toolbox      │  │  Independent Judge (Closed Kernel)          │
│  ata start · ata diff   │  │  ata --final · ata decide                   │
│  ata add · --record     │  │  secret inputs · copy scan · contracts      │
│  auto-vary & shrink     │  │  signed log (.ata/) · human report          │
└────────────┬────────────┘  └──────────────────────┬──────────────────────┘
             └──────────────────┬───────────────────┘
                                ▼
┌──────────────────────────────────────────────────────────────────────────┐
│  Open Standard (ata-protocol) — language-neutral, zero SDK               │
│  schemas/ · manifests (ata-manifest.json) · JSON-RPC drivers · conformance   │
└──────────────────────────────────────────────────────────────────────────┘
```

**Why the name?** The idea grew out of [rust-anything](https://github.com/erkamyaman/rust-anything), which helps coding agents port software to Rust and verify equivalent behavior. Running both programs, varying inputs, comparing observations, and keeping signed evidence are needed for every kind of migration — not just Rust. Hence **Anything To Anything**, hosted as `ata-protocol` because the product sits on an open standard ([why `ata-protocol`?](#product-and-open-standard-why-ata-protocol)).

## Install and try in 30 seconds

Build `ata` and `ata-mcp` with the pinned Rust toolchain and put `target/release/` on your `PATH`:

```sh
git clone https://github.com/ersn-dev/ata-protocol.git
cd ata-protocol
cargo build --locked --release -p ata-cli -p ata-mcp
target/release/ata --help
```

You can compare any two command-line programs immediately, with no setup or manifest:

```sh
ata diff "python3 old.py" "node new.js" --inputs inputs.jsonl
ata diff "python3 old.py" "node new.js" --samples tests/fixtures/
```

For example, compare a Python rounding script (`old.py`) against a JavaScript port (`new.js`) using `Math.round`, starting from just two plain inputs in `inputs.jsonl`:

```python
# old.py
import sys

try:
    print(round(float(sys.argv[1])))
except (IndexError, ValueError, OverflowError):
    sys.exit("not a number")
```

```js
// new.js
const n = Number(process.argv[2]);
if (process.argv.length < 3 || Number.isNaN(n) || !Number.isFinite(n)) {
  console.error("not a number"); process.exit(1);
}
console.log(Math.round(n));
```

```json
{"args": ["2.4"]}
{"args": ["7"]}
```

ATA auto-varies data values by default, generates 100 extra inputs, groups similar failures, and shrinks each group to a small failing input:

```sh
ata diff "python3 old.py" "node new.js" --inputs inputs.jsonl
```

```text
Compared 2 inputs and 100 made from them: 85 the same, 17 different
Tried: arguments. Options: none. Variables: none.

1. 7 inputs differ in stdout
  smallest input: {"args":["92337203685477580"]}
  stdout, line 1:
    old: 92337203685477584
    new: 92337203685477580

2. 4 inputs differ in exit code, stdout, stderr
  smallest input: {"args":[""]}
  exit code: old 1, new 0
  stdout, line 1:
    old: (no more output)
    new: 0
  stderr, line 1:
    old: not a number
    new: (no more output)

3. 1 input differs in stdout
  smallest input: {"args":["2.5"]}
  stdout, line 1:
    old: 2
    new: 3

4. 1 input differs in stdout
  smallest input: {"args":["-0"]}
  stdout, line 1:
    old: 0
    new: -0
…
6. 3 inputs differ in exit code, stdout, stderr
  smallest input: {"args":["٣"]}
  exit code: old 0, new 1
  stdout, line 1:
    old: 3
    new: (no more output)
  stderr, line 1:
    old: (no more output)
    new: not a number

Note: Only these inputs were compared, and not what the programs do outside the project folder.
Note: Only the first differing line is shown, and one group can hold more than one mistake. --json lists every input of a group.
Next: fix the new program, then run the same command again
```

From two numbers, ATA immediately surfaces float precision drift, empty-string coercion, banker's rounding (`2.5`), signed zero (`-0`), and Unicode digits (`٣`).

- `--inputs FILE` reads one JSON input per line (`-` reads stdin); `--samples DIR` feeds every file in a directory on stdin.
- Compares `stdout`, `stderr`, exit code, and every changed file in a temporary copy of the project folder (**not a sandbox**: absolute paths still reach real files).
- Useful flags: `--extra N` (default `100` when inputs have variable values; `0` disables generated extras and shrinking), `--ignore-stderr`, `--ignore-file PATH`, `--read-with "stock.db=sqlite3 {} .dump"`, `--memory-mb N`.
- Exit codes: `0` no difference found, `1` difference found, `2` could not check. See `ata diff --help` for the full list.
- Want a ready-to-run zero-manifest project? See [`examples/cli-quickstart/`](examples/cli-quickstart/).

## How a migration works

For a full migration, ATA keeps a signed record of the original program's behavior and separates fast iteration from the final check:

1. **`ata start`** (once): records what the old program does, initializes `.ata/`, and adds one line to `AGENTS.md` instructing agents to use ATA. For two CLI commands (`--old`/`--new`), it also generates `ata/ata-manifest.json` and `ata/inputs.jsonl`, gives each program only its own folder, `PATH`, and whatever you name with `--shared PATH` and `--pass-env NAME`, and warns if the old program's text references an unshared project file. (For custom workflows, pass `--manifest <path-or-name>` with `--workspace`; a bare name resolves via `ATA_MANIFEST_PATH` or `~/.config/ata/manifests/<name>/ata-manifest.json`.)
2. **`ata diff`** (after each part): builds the new program and compares it against the recorded inputs (plus auto-varied extras and saved generators on two-command migrations, or against the recorded baseline under approved rules for hand-written manifests). Fast feedback while writing, not proof.
3. **`ata --final`** (before claiming done): runs the authoritative kernel gate. Once visible inputs pass, ATA generates fresh secret inputs the agent has not seen, runs saved generators with a secret seed, checks isolation and copied source, and records signed evidence. Ends in `done`, `fix`, or `waiting-for-decision`. Re-running with nothing changed reuses the last verdict (`--again` forces a rerun; under `ask`, only a person can force it).
4. **Review and decide**: read the human report — what matched, what differed, what was never tried, where inputs came from, and which proposals wait for `ata decide`.

| Command | Role |
| --- | --- |
| `ata` | Shows current state, what is broken, stale, or never tried, and the next step. Runs nothing. A new session starts here |
| `ata start` | Sets up a migration (from `--old`/`--new` or `--manifest`) and records the original |
| `ata diff` | Compares the new program against the old one (or recorded baseline) with grouping and shrinking |
| `ata add` | Records more inputs, saves a `--as generator` command, or captures inputs with `--record` |
| `ata inputs` | Lists visible recorded inputs with IDs and marks. Never lists hidden or unused secret inputs |
| `ata --final` | Runs the authoritative final check and writes signed evidence (`--strict`, `--verbose`, `--again`) |
| `ata propose`, `ata remove-inputs` | Proposes a migration contract, gate policy, `--ignore-stderr`, or removal of recorded inputs |
| `ata decide` | Approves or rejects waiting proposals, or sets the project decision mode (`--mode ask\|auto\|skip`). Terminal only |
| `ata --show-hidden` | Shows hidden inputs and results from the last final check. Terminal only |
| `ata recover`, `ata snapshot` | Re-authorizes trusted history after moving/cloning, or re-pins an edited manifest. Terminal only |

> [!NOTE]
> **Quick terminology map:**
> - **Unit (`--part`)**: one independently verified piece of a migration (`main` by default for two-command migrations).
> - **Sealed / secret vs. hidden**: *sealed* inputs (labelled *secret* in reports) are generated fresh during `ata --final` from an OS random seed and revealed once used; *hidden* inputs are a fixed kernel-private partition of the initial baseline controlled by gate policy (viewable only via `ata --show-hidden` in a terminal).
> - **Manifest (`ata-manifest.json`)**: the migration recipe file (not a *tool*). **Tools** means ATA's toolbox (`ata`, `ata diff`, `ata add`, matching `ata-mcp` tools, and custom `generator` / `driver` / `checker` / `operation` components).

## Walkthrough: Python to Rust

Suppose `src/old.py` is the rounding script from above, `inputs.jsonl` has those same two plain lines (`{"args": ["2.4"]}` and `{"args": ["7"]}`), and you want a Rust port in `port/`. The new program does not have to exist yet.

### 1. Start and record the original

```sh
ata start --old "python3 src/old.py" --new "port/target/release/app" \
  --build "cargo build --release" --inputs inputs.jsonl
```

```text
Set up. The manifest is ata/ata-manifest.json; commit it with the folder it is in.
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

### 2. Iterate with `ata diff`

The agent writes a first Rust implementation in `port/` using `arg.parse::<f64>()` and `value.round()`, then runs `ata diff`:

```sh
ata diff
```

```text
Compared 2 recorded inputs and 100 made from them: 85 the same, 17 different
Tried: arguments. Options: none. Variables: none.

1. 14 inputs differ in exit code, stdout, stderr
  smallest input: {"args":["0 "]}
  exit code: old 0, new 1
  stdout, line 1:
    old: 0
    new: (no more output)
  stderr, line 1:
    old: (no more output)
    new: not a number

2. 2 inputs differ in stdout
  smallest input: {"args":["2.5"]}
  stdout, line 1:
    old: 2
    new: 3

3. 1 input differs in stdout
  smallest input: {"args":[".5"]}
  stdout, line 1:
    old: 0
    new: 1

Note: Only these inputs were compared, and not what the programs do outside the project folder.
Note: Only the first differing line is shown, and one group can hold more than one mistake. --json lists every input of a group.
Next: fix the new program, then run the same command again
```

Python accepts trailing spaces (`"0 "`), rounds ties to even (`2.5` → `2`, `.5` → `0`), and parses Unicode decimal digits. Meanwhile, running `ata` alone shows where the migration stands (handy when resuming a session):

```sh
ata
```

```text
State: not-checked
Next: ata diff main while you write the new program, then ata --final main

Migration: ata/ata-manifest.json, new program in port
Decision mode: ask

main: not-checked
  Last final check: none yet
  Inputs: 2 recorded
  Never tried: no stdin, no options, no environment variables
  Last ata diff (a working result, not evidence): differences; 102 inputs: 85 the same, 17 different, 0 not checked
    first difference: exit code, stdout, stderr on 14 inputs, for example {"args":["0 "]}
```

The agent fixes whitespace trimming, `round_ties_even()`, Unicode digits, and large integer formatting until `ata diff` is clean:

```sh
ata diff
```

```text
Compared 2 recorded inputs and 100 made from them: 102 the same
Tried: arguments. Options: none. Variables: none.

Note: Only these inputs were compared, and not what the programs do outside the project folder.
Note: Here both programs get your whole environment. In the final check they get only PATH and the variables that ata start was given with --pass-env.
Next: add other inputs with ata add FILE, or run the final check: ata --final main
```

### 3. Run the final check

```sh
ata --final
```

In a terminal, ATA prints the full human report (an agent receives a shorter summary):

```text
Decisions for main:
  decision mode: ask
Final check for main: Passed.
Behavior check done. Do not run it again. Finish anything else the person asked for, then report.
Checked 50 inputs (no stdin, no options, no environment variables).
outputs match: 50/50
inputs: 2 from start, 48 secret
final check runs: 1
environment variables passed: PATH
independence checks:
  original left out: pass (the files of the original were left out of the run folder)
  copied source: pass (no copied source of the original was found)
  secret inputs: pass (48 secret inputs ran and passed)
  checkers: not-applicable (no checker for calls to the original is part of this check)
  ATA did not check whether the program reaches the original another way.
  secret inputs: 48 ran, all passed
    from start inputs: 48 ran; all possible tried
  execution isolation: isolated copy (original absence checked)
  copy scan: passed
What was never tried:
  no input sent data on stdin
  no input passed command-line options
  no input set environment variables

Tools used before this check (a working record in .ata/work that is not protected):
  ata: 1 run
  ata start: 1 run
  ata diff: 2 runs, 1 found a problem
```

In practice, you tell your coding agent *"Move this project to Rust. Use ATA."* and it drives these steps itself while you read the final report.

## Working with your agent (`ata-mcp` and `AGENTS.md`)

An agent with a shell can run `ata` directly; `ata start` adds a single reminder line to `AGENTS.md` automatically.

For agents without shell access — or when you want to keep the agent away from `.ata/` and the authority directory — register `ata-mcp`:

**Dynamic multi-project mode** (default; register once globally, and each call accepts an optional `project` path or defaults to the working directory):

```json
{"mcpServers": {"ata": {"command": "ata-mcp"}}}
```

**Pinned single-project mode** (locks the server to one project folder and refuses any other `project` argument):

```json
{"mcpServers": {"ata": {"command": "ata-mcp", "args": ["--project", "/path/to/project"]}}}
```

`ata-mcp` exposes seven MCP tools: `ata_status`, `ata_start`, `ata_diff`, `ata_add`, `ata_final`, `ata_inputs`, and `ata_propose`. Each returns the same canonical JSON object as its CLI `--json` counterpart, always on the agent channel. No MCP tool can approve proposals, propose a gate policy, change the decision mode, recover history, replace a manifest snapshot, or inspect hidden inputs.

Full agent workflow and manifest-writing rules: [`docs/agents.md`](docs/agents.md).

## Going further

### Auto-vary, `fixed` / `vary` safety marks, and per-input `files`

Each CLI input line is one JSON object with `args` and optional `stdin`, `env`, and per-input `files` (`relative_path` mapped to a UTF-8 string or `{"$bytes": "<base64>"}`):

```json
{"args": ["--sum", "1", "2"]}
{"args": ["eval", "rules.txt"], "files": {"rules.txt": "max=10\n"}, "env": {"LANG": "C"}}
```

`ata diff` (fixed seed) and `ata --final` (secret OS random seed) share one structure-aware input maker. For CLI inputs, it automatically varies data values (numbers, option values, `stdin`, per-input `files` contents, and `env` values) while keeping flag names, likely subcommands, and paths matching per-input `files` fixed.

- Wrap a value in `{"fixed": ...}` to lock it, or `{"vary": ...}` to force an auto-fixed position to vary. Explicitly `fixed` positions are listed in `ata --final` so reviewers see what was held constant.
- **The programs really run.** Mark a value `fixed` whenever `0`, an empty string, or another record ID could delete, overwrite, or send something.
- "No difference" only covers the inputs that ran. An exact threshold like `2000` is rarely hit by chance, so add inputs at known limits explicitly.

### Saved generators and live/subprocess capture (`ata add`)

You (or your agent) can add inputs at any time with no approval step; ATA double-runs only the new inputs on the original:

```sh
ata add more.jsonl
ata add "python3 more.py" --as generator [--part UNIT]
ata add --record [--out FILE] [--sequence] [--upstream URL] [--port PORT] [-- <cmd>]
```

- **Saved generators (`--as generator`)** work on both generated and hand-written manifests. A generator is any command that prints JSONL input lines, receiving the requested count as its last argument and in `ATA_COUNT`, plus `ATA_SEED`. On generated `--old`/`--new` migrations, saved generators run in both `ata diff` (`ATA_SEED=0`) and `ata --final`; on hand-written manifests they run in `ata --final`. During `ata --final`, generators receive a fresh secret OS random `ATA_SEED` and run in their own `generator` sealed batch with their content digest bound in evidence. Remove one with `--as generator --remove`.
- **Live and subprocess capture (`--record`, CLI only)** records deduplicated inputs automatically:
  - In **HTTP mode** (`http-sequence` migrations or `--upstream URL`), ATA runs a loopback HTTP/1.1 reverse proxy (`ATA_RECORD_URL`), strips transport/noise headers, and captures one scenario per request — or one multi-step scenario with `--sequence`.
  - In **CLI mode** (generated `--old`/`--new` migrations), ATA wraps the old command via a shim (`ATA_RECORD_CMD`), capturing args, stdin, and added/modified env vars.
  - Pass `-- <cmd>` for a one-shot run, or omit it to record live until Enter/EOF. Use `--out FILE` to inspect JSONL before adding. In-process test suites (`supertest`, `TestClient`, `pytest`, `httptest`) are not intercepted; read them and feed inputs with `ata add`.
- To stop counting a recorded input, propose its removal with `ata remove-inputs`. It keeps counting until approved.

### Migration contracts, volatile values, and decision modes

When the new program *should* differ (for example, fixing a bug or ignoring language-specific error text), the agent proposes a **migration contract** rule:

| Category | Meaning |
| --- | --- |
| `preserve` | Behave like the old program (default) |
| `may-differ` | A defined difference is allowed |
| `match-type` | Another value of the same type is allowed (for volatile values like random IDs or timestamps) |
| `must-change` | Meet a new expectation instead of the original behavior |
| `excluded` | Outside the verification claim |
| `new-requirement` | New behavior the old program does not have |

- **Automatic `match-type` proposals:** when `ata start` or `ata add` hits a value inside a list or map that changes between two runs of the original while keeping its type (such as a random ID or `Date` header), ATA automatically proposes a `match-type` rule instead of making you hunt for paths by hand.
- **Non-blocking proposals:** `ata propose main --ignore-stderr --reason "error texts differ between languages"` never pauses the agent; the stricter rule stays active until you decide. `ata decide` shows each waiting proposal with counts and a real example from the last final check, marking the agent's reason as unchecked.
- **Decision modes** (`ata decide --mode ask|auto|skip`, set once per project in a terminal):
  - `ask` (default): every proposal waits for you.
  - `auto`: contract proposals take effect immediately.
  - `skip`: every proposal takes effect immediately, including removed inputs, gate policies, and replaced recordings (weaker: recorded baselines can change without you).
  - Every report names the active mode and everything accepted without you. Once you reject any proposal for a unit, all future proposals for that unit wait for you in every mode.

### Strict checks and resource limits

- **`ata --final --strict`** raises the sealed-input minimum to `max(2 * effective_batch_size, strict_batch_size)` (default `30` → `60`, never weakening an approved gate policy), runs `optional: true` checkers, and includes technical details (digests, rule IDs, and raw values). Use `--verbose` to show those technical details on a default `ata --final` run.
- **`--memory-mb N`** (on `ata start` / `ata diff`, `memory_mb` in `ata-mcp`, or `slots.memory_mb` in manifests) bounds each process tree's resident memory at `1024` MiB by default (`0` disables the limit). `ata diff` automatically caps default `--jobs` to fit half of reported host RAM.

### HTTP services, manifests, and examples

When two CLI commands are not enough — stateful HTTP services, Python/library functions, multiple units, custom build steps, or static checkers — write a **manifest** (`ata-manifest.json`) and start with `ata start --manifest <path-or-name> --workspace <dir>`.

| Example | Demonstrates |
| --- | --- |
| [`examples/cli-quickstart/`](examples/cli-quickstart/) | Zero-manifest CLI workflow (`ata start --old ... --new ... --build ...`, `ata diff`, `ata --final`) |
| [`examples/manifest-checker/`](examples/manifest-checker/) | Hand-written `ata-manifest.json` with default `discover`/`prepare`, `ata driver command`, and a custom `checker-request:0` static checker |
| [`examples/http-service/`](examples/http-service/) | Stateful multi-step HTTP service migration with contracts via `ata driver http-sequence` |

Read the [Manifest authoring guide](docs/manifests.md) and [`examples/README.md`](examples/README.md) to write your own.

## Product and open standard (why `ata-protocol`?)

ATA is a ready-to-use product first — you can run `ata diff` or `ata start` without ever reading a schema. The repository is named **`ata-protocol`** because every layer beneath the CLI rests on an open, language-neutral standard ([`docs/spec/`](docs/spec/)):

- **Zero-SDK extensibility in any language.** Manifests (`ata-manifest.json`) are plain JSON, one-shot operations and checkers speak JSON over `stdin`/`stdout`, and persistent drivers speak JSON-RPC 2.0 NDJSON (see [`docs/spec/protocol.md`](docs/spec/protocol.md)). You or your agent can write a custom driver, checker, or generator in Python, Go, TypeScript, Rust, or shell without importing an ATA library.
- **Agent-agnostic integration.** Any coding agent drives the same workflow through `ata` or `ata-mcp` with identical semantics and canonical JSON outputs.
- **Portable evidence and a replaceable runtime.** Hand-written JSON Schemas ([`schemas/`](schemas/)) and language-independent conformance suites ([`conformance/`](conformance/), [`conformance-js/`](conformance-js/)) define the contract. The Rust runtime follows the schemas — never the reverse — so recorded evidence stays portable and any independent runtime that passes the conformance suite is equally valid.

## Trust model, limitations, isolation, and CI

### Limitations

- A finite set of inputs cannot prove two programs are equivalent. Results are only as strong as the inputs and what is observed.
- ATA is **not an OS sandbox**. Both programs, build commands, generators, drivers, and checkers execute as your OS user.
- ATA observes `stdout`, `stderr`, exit codes, HTTP responses, and files changed in the run directory. It does not observe outbound network calls, performance, UI appearance, or security properties.
- An agent with a shell running as your OS user is not stopped by ATA: it can edit `.ata/`, read the local authority key, or imitate a terminal.
- Hidden results are withheld from agent-facing commands and `ata-mcp`, but `.ata/` remains readable on disk to any process running as your user.
- The first recording requires no approval. Run `ata start` yourself before the agent starts if you want to lock in the initial baseline first.
- The final report's command-use summary comes from `.ata/work/tools.jsonl`, which is unprotected and is a working record, not evidence.
- Several parts of the specification are not yet implemented; see [`docs/STATUS.md`](docs/STATUS.md).

### Isolating an agent from ATA's records

To keep a coding agent away from ATA's verification state:

- Run the agent's shell and file tools inside a container that can write only the new program's folder.
- Mount the original program read-only.
- Omit `.ata/`, the authority directory (`~/.local/share/ata` by default), and the `ata` binary from the container.
- Run `ata-mcp` outside the container.
- Run `ata --final` and `ata decide` yourself, in your own terminal.

**This does not confine the new program itself.** When ATA runs the new program as your user, its code can still read whatever your user can reach — including launching the original by absolute path (unless the original's output exposes its own path, such as a traceback). Run the new program once where the original does not exist, and inspect it for code that spawns external programs or opens files outside its directory.

### Recovery and separate CI environments

- **Local authority and recovery:** `ata start` stores its signing key, pinned head, and unspent sealed batches outside the repository in `$XDG_DATA_HOME/ata` (default `~/.local/share/ata`). If you move or clone a project, run `ata recover` in a terminal: ATA shows the commands inside the pinned manifest and asks you to confirm them before anything executes (for a generated migration, `ata start --inputs FILE` then proposes the first recording for `ata decide`). Deleting `.ata/` refuses a fresh start at the same path until you restore or remove the named enrollment.
- **Separate CI environments:** For isolated CI verification without the original on disk, a trusted stage with the original runs `ata reproduce` (precomputing copy-scan fingerprints and sealed batches), and an isolated stage without `original_files` runs `ata --final --env separate --authority <dir>`. Use `ata snapshot` to re-pin a manifest after editing it. See *Advanced* in `ata --help` and [`docs/agents.md`](docs/agents.md).

## Project structure

| Crate | Role |
| --- | --- |
| `types` | Shared data types and canonical value encoding. No business logic |
| `kernel` | Authoritative judge: plan, gate, comparison, contracts, signed log. No I/O |
| `host` | Manifests, snapshots, input maker (`multiply`), checkers, drivers, processes, state store |
| `drivers` | Built-in language-neutral drivers (`command`, `http-sequence`) |
| `runtime` | Connects the kernel to front ends; reports; `ata diff` |
| `cli` | The `ata` CLI |
| `mcp` | The `ata-mcp` MCP server |
| `testkit` | Shared test fixtures |
| `e2e` | End-to-end tests |

Dependencies point one way ([`AGENTS.md`](AGENTS.md)). Each crate's `lib.rs` or `main.rs` opens with a module map. Outside `crates/`: [`examples/`](examples/) holds runnable examples, [`schemas/`](schemas/), [`conformance/`](conformance/), and [`conformance-js/`](conformance-js/) define and test [the open specification](docs/spec/), and `docs/` holds status, decisions, agent guidance, manifest authoring, and pitfalls.

## Direction

The goal is simple: you only need your coding agent and ATA — ATA handles the reusable migration toolbox and independent verification so the agent writes only what is specific to your project.

It is **not yet proven** that ATA saves an agent work or produces better migrations than an agent alone. The next empirical check is [#163](https://github.com/ersn-dev/ata-protocol/issues/163); its evaluation criteria and overall plan are in [#158](https://github.com/ersn-dev/ata-protocol/issues/158).

## Contributing

Run all development checks with `python3 scripts/check.py` (requires the pinned Rust toolchain, Python 3.11+, Go 1.22+, and Node.js). Workflow and commit conventions: [`CONTRIBUTING.md`](CONTRIBUTING.md). The most useful contribution right now is trying ATA on a real migration and reporting what was missing.

## License

[Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE). The license does not grant rights to the "ATA" name.
