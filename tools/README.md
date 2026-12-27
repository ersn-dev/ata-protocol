# Tools

A tool tells ATA how to run one kind of migration: how to find units, how to build the target,
and how to execute each side. This directory holds the reference tools and the prototype
fixtures that test ATA itself. Your own tool does not belong here: it can live in its own
repository, or next to the project it migrates.

## Writing a tool

[`calendar`](calendar/) is the smallest complete tool in this repository: a manifest, a
scenario pool and a value codec, with no operation scripts. The
[tool protocol](../docs/spec/tool-protocol.md) is the normative reference.

### What ATA ships and what you write

| Part | ATA ships | You **must** write | You **may** | **Never** |
| --- | --- | --- | --- | --- |
| `discover` | `ata operation discover`: the units of `scenario_pools` | — | An `own` or `refine` command, e.g. to refuse a target the manifest cannot filter | Bypass the kernel's unit record |
| `prepare` | `ata operation prepare`: an optional build step, then binds the declared artifacts | — | An `own` or `refine` command: per-unit outputs, code or bridge generation | Execute an unbound file |
| Scenario pool | `ata scenarios encode`: canonical encoding and `scenario_id`s | The scenario bodies: steps and observation points | Produce scenarios from fuzzers, existing tests or captures | Partition into visible and hidden |
| Driver | `ata driver command` (`batch` or `sequence`) and `ata driver http-sequence` (`sequence`) built into `ata`, plus the language driver [`python-function`](../drivers/python-function/) (`batch`) to vendor | One, if none fits (e.g. another language) | Reuse a built-in driver, vendor a language driver, or write one | Use a non-protocol execution shape |
| Codec | The `python-function` default codec | — | Own codec via the `value_codec` slot | Change canonical encoding |
| Runner | Built-in | — | — | Replace it |
| Agent context | ATA envelope | — | `context` contribution | Alter ATA fields |
| Comparison | Exact equality by default (`key_order`, `messages`, `error_native`); tool combination defaults and per-unit contracts override | — | Set `targets.<R>.sources.<S>.compare`, or propose a contract (the user approves it, or the decision mode they set) | Tolerances or custom relations |
| Gate policy | Without an approved policy: the tool's `policy` defaults (else `hidden: 0`) and its non-optional checkers | — | Propose a policy (the user approves it, or the decision mode `skip`) | Approve it |
| Checkers | None | — | Lint, types, performance | Clear a kernel mismatch |
| Workflow | The steps, in `ata-mcp` and the `ata` CLI; the agent runs the loop | — | A custom workflow over the CLI, MCP or the kernel API | Mark a unit `verified` outside the gate |
| Agent connection | `ata-mcp` | — | Any agent or harness | — |
| Cutover | None, by design | The tool's own step | — | — |

The minimum for a migration: a manifest, the scenario bodies, and a driver unless the target is a
Python function, a command-line program or an HTTP service.

### 1. Layout

```text
my-tool/
    ata-tool.json       manifest
    pools/my-unit.jsonl scenarios to record and replay
    vendor/             shared components the tool uses, such as a driver
```

Commands run with the manifest directory as their working directory, without a shell. Write your
own in any language; each operation reads one JSON request on stdin and writes one JSON reply on stdout.

### 2. The manifest

| Member | Today |
| --- | --- |
| `schema`, `name`, `version` | `"urn:ata-protocol:schema:manifest:0"`, a lowercase name, any version string |
| `operations.discover` | Required: the default `{"mode": "default", "command": ["ata", "operation", "discover"]}`, or your own `{"mode": "own", "command": [...]}`; optional `slots` configure the command |
| `operations.context` | Optional, see step 6 |
| `sources.<S>.driver` | Required, one or more sources: the environment name `S` (runtime + driver, never interpreted by ATA) and the driver that executes that source's scenarios |
| `sources.<S>.required_commands`, `targets.<R>.required_commands` | Optional: that side's prerequisites, each `{"check": [...]}` plus an optional rule on its stdout: an exact `identity`, or a `version` range (`">=3.11"`, `">=20 <23"`) and/or a regex `pattern` whose `(?<version>…)` group can supply the version. A check runs before the side's first launch, its bare executable resolved on the side driver's `PATH` and reused by that side's commands; its stdout is recorded in the baseline (source) or the gate report (target). Prefer a range to `identity`: interpreter patch versions differ between machines, and only entries with a rule accept another stdout at reproduction |
| `targets.<R>.prepare` | Required per target: the `prepare` operation, same shape as `discover` (`"prepare"` in the default command) |
| `targets.<R>.driver` | Required per target: the driver that executes the target's scenarios |
| `targets.<R>.checkers` | Optional: extra gate checks; `optional: true` ones run only under `--strict` or when a gate policy requires them |
| `targets.<R>.files`, `targets.<R>.lock_files` | Optional: bindings only this target uses; a key must not repeat a top-level key |
| `targets.<R>.sources` | Optional: accepted source names, each `{}` or with `compare`, `may_differ` and `policy` defaults; omitted, every declared source (`ata start` refuses a target that accepts none of the declared sources) |
| `targets.<R>.sources.<S>.compare` | Optional: comparison flags (`key_order`, `messages`, `error_native`) for that source × target combination, applied per unit through `(unit.source, session.target)`; exact (`true`) when omitted, overridden per unit by a contract |
| `files`, `lock_files` | Every shared file that affects execution or evidence, by binding name |
| `scenario_pools` | Unit → `{"pool": "<files-key>", "source": "<source>"}` (a bare binding name stays valid only when one source is declared) |
| `original_files` | Optional: project-relative paths of the original source files and folders that make up the baseline revision (the target never receives them) |
| `shared_files` | Optional: project-relative paths of files and folders that both the original and the target need, such as data or installed packages (bound in both the baseline revision and target evidence) |
| `ignored_names` | Optional: distinct file or folder names (such as `__pycache__`) left out of every bound folder alongside `.git` and `.ata` |

A tool declares one or more sources (environments on the original side, not languages) and one or
more targets (the migration targets it can build). `ata start` accepts either `--tool T` or
`--manifest <path>` (mutually exclusive, with `--workspace W`), `--target R` (omitted when only
one target is declared), optional `--source S` (pins the session to one source), and optional
`--no-snapshot`. `ata start` refuses a target that accepts none of the declared sources. ATA never interprets source or target
names; it only checks them against the manifest. Units with a source other than `--source` or a
source not accepted by the selected target show as `"not-supported"` (`not supported in this session`
/ `not supported by this target`) and are never recorded or gated. A target's entries may use
top-level bindings and its own; a top-level entry, including a source's driver, uses top-level
bindings only. The sections of targets that a session does not select take no part in it.

A unit's baseline binds its source's section (`sources.<S>` driver entry, `required_commands`, and
the `files` and `lock_files` it uses), `original_files`, `shared_files`, `ignored_names` (when
nonempty), the host identity when the source driver is a host command, and the stdout of the
source's `required_commands` checks, but not the scenario pool; changing a unit's source or editing
one of those inputs makes the baseline stale and fails the gate until a new baseline is approved.
Paths in `original_files` and `shared_files` resolve in the project checkout and must not overlap
each other (equal, contain, or lie inside) or the target workspace; a tool snapshot does not store
them (only their digests, using `folder/0` for folders, leaving out `.git`, `.ata`, and
`ignored_names`). New inputs in the pool also make it stale, until
`ata start --again` adds them without an approval (a snapshotted tool reads an edited pool only after
`ata snapshot`). Deleting a recorded input from the pool has no effect; `ata remove-inputs` asks
the user to remove it. A source check without a `version` or `pattern` rule that prints other
stdout at reproduction (say, a newer interpreter's `--version`) fails baseline reproduction.
By default (unless `--no-snapshot` is passed), `ata start` snapshots the manifest and every file it
binds into `.ata/objects` and pins its digest in the signed log; operations, drivers, and checkers
run from the snapshot until the user replaces it with `ata snapshot`. Under `--no-snapshot`, live
files run directly: target-side changes are recorded in the gate evidence without failing the gate
unless they touch a checker that the gate policy pins.

**Comparison per source × target combination.** By default, comparison is exact (`key_order`,
`messages`, and `error_native` all `true`). A tool can set `targets.<R>.sources.<S>.compare`
for a source × target combination (applied per unit through `(unit.source, session.target)`); an
approved migration contract overrides it per unit:

```json
"targets": {
  "go": {
    "sources": {
      "python": {
        "compare": {"key_order": true, "messages": false, "error_native": false}
      }
    }
  }
}
```

When a cross-language tool turns off `messages` and `error_native` because native error names
and runtime message strings differ across languages, map runtime errors to shared `x-` error
kinds on both sides: implement `error_kind(exc)` in Python's `value_codec`
([`python-function` Codec ABI](../drivers/python-function/README.md#codec-abi)) and emit the same
`x-` `kind` in the target driver's `result.error`. ATA still compares `result.error.kind`, so
wrong error categories fail the gate without per-unit contract approvals.

### 3. `discover` and `prepare`

The default `discover` replies with the units of `scenario_pools`, returning
`{"id": "<unit>", "source": "<source>"}` objects (bare unit IDs when every entry is a bare binding
name). The default `prepare` binds
the target files and folders you list in its `slots.artifacts`, paths relative to the target
workspace; list everything the target driver runs, so the gate binds it. An artifact may be a
folder—or `"."` for the whole workspace—bound like a folder of `shared_files` (omitting `.git`,
`.ata`, and `ignored_names`). For a compiled target, add a
`slots.build` argument vector: it runs in the workspace before the artifacts are bound, and
`slots.target_artifact` names the built executable or library (`target_artifact` must designate a
file, never a folder). The build executable is a bare command name found on `PATH`.

```json
"operations": {
  "discover": {"mode": "default", "command": ["ata", "operation", "discover"]},
  "prepare": {"mode": "default", "command": ["ata", "operation", "prepare"],
    "slots": {"build": ["go", "build", "-o", "bin/target", "."],
              "artifacts": {"target": "bin/target"}, "target_artifact": "target"}}
}
```

Write your own command (`own`, or `refine` to rewrite the default's reply) when the defaults do
not fit: to refuse a target, or to name different files per unit. Its request carries
`session`: absolute `root` (project) and `workspace` (target workspace) paths and `target`, the
declared target name chosen at `ata start`, plus the entry's `slots`; `prepare` also receives the
`unit`.

```python
# discover.py: reply with units ({"id", "source"}, or bare IDs when one source is declared), or refuse explicitly
print(json.dumps({"ok": {"units": [{"id": "calc", "source": "python"}, {"id": "calc-extra", "source": "python"}]}}))

# prepare.py: build or locate the target under session.workspace and name its files
print(json.dumps({"ok": {"artifacts": {"target": "calc/calc.py"}}}))
```

An unsupported situation is an explicit error, never a silent fallback:
`{"error": {"code": "unsupported_target", "message": "…"}}`.

### 4. Drivers

A driver executes scenarios on one side and reports observations, over JSON-RPC 2.0 on
stdin/stdout. Use a language-neutral driver built into `ata`, or vendor a bidirectional language
driver from [`drivers/`](../drivers/), such as [`python-function`](../drivers/python-function/):

| Driver | Executes | Execution |
| --- | --- | --- |
| `command` (`["ata", "driver", "command"]`) | Programs in any language, run once per step: stdout, stderr, exit code, declared output files | `batch` or `sequence` |
| `http-sequence` (`["ata", "driver", "http-sequence"]`) | Stateful HTTP services in any language: status, headers, body | `sequence` |
| [`python-function`](../drivers/python-function/) *(language driver)* | Single-step Python function calls: results, errors, mutated arguments, stdout | `batch` |

**The `command` driver.** `ata driver command` ships inside `ata`, so a manifest names it as a host command and copies
or binds no driver file; evidence binds the `ata` executable instead. It runs the program
directly, without a shell, once per scenario step, and implements the
[command observation profile](../docs/spec/data-model.md#27-command-observation-profile):

```json
"files": {
  "greet-src": "src/greet.py"
},
"sources": {
  "python": {"driver": {
    "name": "command", "version": "0.1.0", "execution": "batch",
    "command": ["ata", "driver", "command"], "files": [],
    "inputs": {"files": ["greet-src"]},
    "slots": {
      "program": ["python3", {"file": "greet-src"}],
      "output_files": ["greeting.txt"],
      "observations": ["stdout", "stderr", "exit_code", "files"]
    }
  }}
},
"targets": {
  "go": {
    "prepare": {
      "mode": "default", "command": ["ata", "operation", "prepare"],
      "slots": {"build": ["go", "build", "-o", "bin/greet", "."], "artifacts": {"greet": "bin/greet"}, "target_artifact": "greet"}
    },
    "driver": {
      "name": "command", "version": "0.1.0", "execution": "sequence",
      "command": ["ata", "driver", "command"], "files": [],
      "inputs": {"artifacts": ["greet"]},
      "slots": {"program": [{"artifact": "greet"}], "output_files": ["greeting.txt"], "observations": ["stdout", "stderr", "exit_code", "files"]}
    }
  }
}
```

| Slot | Meaning |
| --- | --- |
| `program` | Required argument vector prefix. A string passes verbatim, and a first string is an executable name looked up on `PATH`. `{"file": "<key>"}` resolves a bound file from the driver's `files` or `inputs.files`, and `{"artifact": "<key>"}` (target driver only) resolves a prepared artifact from `inputs.artifacts`. The first element may also be `{"run_file": "<path>"}` for a file in the run directory (later elements use a plain relative path, since the program starts there). |
| `run_files` | Optional object mapping paths in the run directory to bindings (`{"original_file": "<key>"}`, `{"shared_file": "<key>"}`, `{"artifact": "<key>"}`, or `{"file": "<key>"}`) copied there before each scenario. Folders are copied without `.git`, `.ata`, or `ignored_names`. No two paths may equal, contain, or lie inside each other. |
| `pass_env` | Optional array of distinct variable names forwarded from the driver's environment (left unset if absent). `ATA_AUTHORITY_DIR`, `XDG_DATA_HOME`, and names also set in `env` are refused. Only the names—not their values—enter evidence. |
| `env` | Variables set for every step. The program starts with an empty environment, then `pass_env`, then `env`, then the step's `env` (later replaces earlier); nothing else is inherited, so `PATH` or `HOME` are unset unless declared. |
| `output_files` | Paths relative to the run directory whose contents `files` reports after each step. A path that does not exist is left out. The observation `changed_files` needs no such list: it reports every file, link and empty folder that differs from the start of the scenario ([data-model §2.7](../docs/spec/data-model.md#27-command-observation-profile)). |
| `timeout_seconds` | Per-step limit, 10 by default. A step that exceeds it fails its scenario. |

Each step is `{"action": "run", "input": {"$map": [["args", […]], ["stdin", {"$bytes": "…"}], ["env", {"$map": [["NAME", "value"]]}]]}}`;
`stdin` and `env` are optional. A scenario's steps share a working directory holding copies of
what `run_files` names (or empty when omitted), so one step can read what an earlier step wrote;
the driver makes the copy once and puts back everything a scenario changed (including times and
permissions) before the next scenario runs, so nothing carries over. When `run_files` is set, the
driver replaces the run directory's absolute path (including its resolved form) with
`/run-directory` in `stdout`, `stderr`, `files`, and `changed_files`. A `command` driver's `inputs` may bind
`shared_files` and, on the source side only, `original_files`; every driver receives the
manifest's `ignored_names` in `bindings`, and drivers that receive project files or folder
artifacts receive the array also when it is empty. The target's
program is whatever `prepare` builds or names in the workspace. Each driver call (`execute`,
`begin`, `step`) is bounded by the host's 30-second call limit.

Vendor the driver inside your tool directory, bind each of its files, and name the driver
file in `command` by its binding key; `slots` configure it:

```json
"sources": {
  "python": {"driver": {
    "name": "python-function", "version": "0.1.0", "execution": "batch",
    "command": ["python3", {"file": "python-function"}],
    "files": ["python-function", "default-codec"],
    "slots": {"module": "calc", "import_root": "src", "observations": ["result", "args_after", "stdout", "x-kwargs-after"]}
  }}
}
```

```json
"files": {
  "python-function": "vendor/python-function/driver.py",
  "default-codec": "vendor/python-function/codecs/default.py"
}
```

`{"file": "python-function"}` passes the bound file's path. Because the entry names the key,
not the path, moving the file to another path with the same bytes keeps recorded baselines and
checker approvals valid; a path spelled in `command` would not.

#### Vendoring a shared component

ATA resolves and installs nothing, so a tool carries the components it uses. Put each one
under the tool directory, by copy, Git submodule or symbolic link, and keep every path in
`files` inside the tool directory. A tool installed under a tool root then runs as it is, without
relying on where it was developed; a `..` path works only where the files it reaches happen to exist.

- **List every file a component reads.** A multi-file component is bound only as far as its
  `files` go: `python-function` loads `codecs/default.py` next to `driver.py`, so both are
  listed. An unlisted file can change without changing any revision.
- **Copies and links bind the same.** File bindings hash bytes by key, so a copy and a
  symbolic link to the same bytes give the same revisions. The host resolves `..` in a manifest
  path lexically, before any link. A link that points nowhere is a missing file.
- **Windows.** A checkout without symbolic link support (Git's default on Windows) stores a
  link as a small text file: the tool then fails with a missing or changed file. Enable
  symbolic links (Developer Mode and `git config core.symlinks true`) or vendor a copy.

This repository's [`calc`](calc/) vendors a copy of
[`drivers/python-function`](../drivers/python-function/) under `vendor/python-function`.

A compiled driver can be built by `prepare` and launched directly: list its key in the target
driver's `inputs.artifacts` and use `{"artifact": "<key>"}` as the executable. `prepare` returns
the artifact path, with `.exe` on Windows, and the host binds its bytes as `prepared.<key>`.
[`textkit-go`](textkit-go/) links its Go driver with the target this way into one process.

How a driver converts native values to ATA values is a driver setting: a driver takes a
*value codec* through the standard `slots.value_codec`
([tool-protocol §5.1](../docs/spec/tool-protocol.md#51-shared-slot-configuration)). The slot is
shared; each driver documents the codec ABI it loads (such as `python-function`'s
[Codec ABI](../drivers/python-function/README.md#codec-abi)), and the tool picks the codec, so the
same driver serves many tools.

To support a new language or runtime, write a driver: it answers `initialize`, then `execute`
(batch) or `begin`/`step` (sequence), then `shutdown`. See the
[driver protocol](../docs/spec/tool-protocol.md#4-runner-and-driver-protocol-adr-002-adr-018).
A driver serves every tool for that language, on either side, so it is the most reusable thing
you can write; keep pair-specific type and error mapping in a value codec, not in the driver.

### 5. Scenarios

A pool is a JSONL file of `{"scenario_id": …, "body": …}` records. The body lists the steps to
run and the observation points to capture; `scenario_id` is the SHA-256 digest of the body's
canonical form. Write one body per line and let ATA encode the pool:

```sh
cat > bodies.jsonl <<'EOF'
{"steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [1]]]}}], "points": {"after-call": {"after_step": 0, "components": ["result"]}}}
EOF
ata scenarios encode < bodies.jsonl > pools/inc.jsonl
```

Step inputs use the [canonical value encoding](../docs/spec/data-model.md#1-canonical-value-model--json-encoding-adr-004-adr-005-adr-015):
JSON strings, integers, booleans, `null` and arrays as they are, other values tagged (`$map`,
`$float`, `$bytes`, …). `ata scenarios encode` refuses an invalid value and a repeated
scenario, naming the line.

### 6. Optional: guide the agent and add checks

- `operations.context`: add hints to the context the agent reads through `ata_context`. Your
  contribution is stamped with your tool's name and cannot change ATA's own findings.
- `targets.<R>.checkers`: an extra check, such as a type checker, that runs at every gate; an
  `optional: true` one runs only under `--strict` or when the user's gate policy requires it. A
  policy pins the checker's identity digest, which covers its manifest entry and files, so
  changing either needs a new policy revision.

None of these can approve a migration contract, mark a unit verified, or override a mismatch.

### 7. Install and bind

```sh
# Option A: installed tool (or ATA_TOOL_PATH)
export ATA_TOOL_PATH=/path/to/my-tool          # or install under ~/.config/ata/tools/my-tool/
ata start --tool my-tool --target go --workspace migrated   # --target may be omitted for a single target

# Option B: project-relative manifest directly (no ATA_TOOL_PATH, mutually exclusive with --tool)
ata start --manifest tool/ata-tool.json --target go [--source python] [--no-snapshot] --workspace migrated

# Record again after the original changes or new pool inputs are added:
ata start --again [--part <unit>]
```

`ATA_TOOL_PATH` may name a tool directory directly or a directory of tools. `--manifest <path>`
initializes a session from a project-relative manifest path without `ATA_TOOL_PATH`, discovers
units, and records baselines in one step; the session
records `tool` or `manifest`, and `ata-mcp` resolves the tool directly from the session. `--target`
names a target declared in `targets` (your operations receive it as `session.target`, resolved even
when omitted; `ata start` refuses a target that accepts none of the declared sources). `--source`
pins the session to one source so units from other sources appear as `"not-supported"` and are
never recorded or gated.

By default (for both `--tool` and `--manifest`), `ata start` copies the manifest and every file it
binds into `.ata/objects` (content-addressed) and pins that snapshot digest in the signed log;
operations, drivers, and checkers run from the snapshot. To replace the snapshot after editing a
tool, run `ata snapshot` locally (it is a user-channel command only and is never exposed by
`ata-mcp`). Pass `--no-snapshot` to run the tool directly from its live files on disk
(`"snapshot": false` in the session).

## Tools in this repository

Directories are named for the capability they exercise. [STATUS.md](../docs/STATUS.md) records the
results under the project's earlier experiment ids (`P0`–`P4` prototypes, `H7`–`H12` hypotheses);
the history column maps them to the directories.

| Directory | Kind | Purpose | History |
| --- | --- | --- | --- |
| [`textkit-pyo3`](textkit-pyo3/) | Reference integration | rust-anything's PyO3 target implementation of five `textkit` functions, verified through the language driver `drivers/python-function`. | P1a |
| [`textkit-go`](textkit-go/) | Prototype integration | A Go target implementation of the same five functions, with the same original files and scenario pools as `textkit-pyo3` (its own codec, so its own baseline), verified through a tool-local Go driver that `prepare` links with the target into one executable. | P3 |
| [`http-service`](http-service/) | Reference integration | A multi-step, stateful HTTP service with `must-change` and `excluded` migration contracts and frozen targets `k`, `p1`–`p6`. | P4 |
| [`calc`](calc/) | Prototype fixture | A small tool with its own `discover` and `prepare` scripts and dishonest target driver controls (`drivers/dishonest.py`). | P2a/H11 |
| [`behaviors`](behaviors/) | Prototype fixture | Error semantics, mutable arguments, `stdout`, local dependencies, nested maps, `may-differ`, and zero-baseline `new-requirement`. | P1b |
| [`calendar`](calendar/) | Prototype fixture | Two tools sharing the language driver `drivers/python-function` with a calendar codec, both on the default `discover` and `prepare`. | P2a/H12 |
| [`ledger`](ledger/) | Prototype fixture | The same driver with a ledger/decimal codec and a rounding-boundary scope. | P2a/H12 |
| [`codec-isolation-tests`](codec-isolation-tests/) | Test harness | Runs `calendar` and `ledger` sequentially and concurrently through `ata`; not a tool. | H12 |
