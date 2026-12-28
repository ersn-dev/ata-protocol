# Examples and writing a manifest

## Examples

| Directory | Shows |
| --- | --- |
| [`cli-quickstart/`](cli-quickstart/) | Zero-manifest CLI workflow: `ata start --old ... --new ... --build ...`, `ata diff`, `ata --final` |
| [`manifest-checker/`](manifest-checker/) | Hand-written `ata-tool.json` using default `discover`/`prepare`, `ata driver command`, and a custom static checker (`checker-request:0`) |
| [`http-service/`](http-service/) | Stateful multi-step HTTP service with contracts via `ata driver http-sequence` (experimental until [#127](https://github.com/ersn-dev/ata-protocol/issues/127)) |

> [!TIP]
> For daily command-line migrations, you do not need to write a manifest: `ata start --old ... --new ...` generates one for you.
> Start with [`cli-quickstart/`](cli-quickstart/) and the [README](../README.md).
> The rest of this page is the guide for writing `ata-tool.json` by hand.

Write `ata-tool.json` yourself when two commands do not fit: HTTP services, other runtimes, multiple units, or your own build step or checks. One manifest serves one project, and belongs with your project rather than in this directory. The [tool protocol](../docs/spec/tool-protocol.md) is the normative reference.

The manifest and the scripts it names are what measure the new program. Write them before the agent that writes that program starts, and keep them out of its reach.

## What ATA ships and what you write

| Part | ATA ships | You **must** write | You **may** | **Never** |
| --- | --- | --- | --- | --- |
| `discover` | `ata operation discover`: the units of `scenario_pools` | — | An `own` or `refine` command, e.g. to refuse a target the manifest cannot filter | Bypass the kernel's unit record |
| `prepare` | `ata operation prepare`: an optional build step, then binds the declared artifacts | — | An `own` or `refine` command: per-unit outputs, code or bridge generation | Execute an unbound file |
| Inputs | — | Scenario bodies: steps and observation points | Produce them from existing tests or captures | Partition into visible and hidden |
| Driver | `ata driver command` and `ata driver http-sequence` | One, if none fits | Reuse or write a custom JSON-RPC driver | Use a non-protocol execution shape |
| Codec | None | — | Own codec inside a custom driver if needed | Change canonical encoding |
| Comparison | Exact by default (`key_order`, `messages`, `error_native`) | — | Set `targets.<R>.sources.<S>.compare`, or propose a contract | Tolerances or custom relations |
| Gate policy | Without an approved one: the manifest's `policy` defaults (else `hidden: 0`) and its non-optional checkers | — | Propose one | Approve it |
| Checkers | None | — | Lint, types, performance | Clear a kernel mismatch |
| Verdict | `ata --final` | — | — | Mark a unit `verified` any other way |

The minimum is a manifest, inputs, and a driver if the side is not a command-line program or an HTTP service.

A manifest and its commands cannot approve a contract, mark a unit verified, or override a mismatch.

## Layout

```text
my-migration/
    ata-tool.json        manifest
    pools/my-unit.jsonl  scenarios to record and replay (may start empty)
    checker.py           optional custom checker or operation scripts
```

Commands run with the manifest directory as their working directory, without a shell. Write your own in any language; each operation reads one JSON request on stdin and writes one JSON reply on stdout. `ata operation`, `ata driver` and `ata fuzzer` are host commands for manifests; `ata --help` does not list them.

## The manifest

| Member | Meaning |
| --- | --- |
| `schema`, `name`, `version` | `"urn:ata-protocol:schema:manifest:0"`, a lowercase name, any version string |
| `note` | Optional advice for the agent that writes the new program, at most 1000 characters. `ata` shows it as text from the manifest. Nothing in ATA depends on what it says |
| `operations.discover` | Required: `{"mode": "default", "command": ["ata", "operation", "discover"]}`, or `{"mode": "own", "command": [...]}`; optional `slots` |
| `sources.<S>.driver` | Required, one or more sources: the environment name `S` (runtime + driver, never interpreted by ATA) and the driver that runs it |
| `sources.<S>.required_commands`, `targets.<R>.required_commands` | Optional prerequisites, each `{"check": [...]}` plus an optional rule on its stdout: an exact `identity`, or a `version` range (`">=3.11"`, `">=20 <23"`) and/or a regex `pattern` whose `(?<version>…)` group can supply the version. A check runs before the side's first launch, its bare executable resolved on the side driver's `PATH`; its stdout is recorded in the baseline (source) or the report (target). Prefer a range to `identity`: interpreter patch versions differ between machines |
| `targets.<R>.prepare` | Required per target, same shape as `discover` (`"prepare"` in the default command) |
| `targets.<R>.driver` | Required per target |
| `targets.<R>.checkers` | Optional extra checks |
| `targets.<R>.files`, `targets.<R>.lock_files` | Optional bindings only this target uses; a key must not repeat a top-level key |
| `targets.<R>.sources` | Optional: accepted source names, each `{}` or with `compare`, `may_differ` and `policy` defaults; omitted, every declared source |
| `targets.<R>.sources.<S>.compare` | Optional `key_order`, `messages`, `error_native`; exact (`true`) when omitted, overridden per unit by a contract |
| `files`, `lock_files` | Every shared file that affects execution or evidence, by binding name |
| `scenario_pools` | Unit → `{"pool": "<files-key>", "source": "<source>"}` (a bare binding name is valid only when one source is declared) |
| `original_files` | Optional project-relative paths of the original's sources; they make up the baseline revision and the target never gets them |
| `shared_files` | Optional project-relative paths that both sides need, such as data or installed packages |
| `ignored_names` | Optional file or folder names (such as `__pycache__`) left out of every bound folder, like `.git` and `.ata` |

**Sources and targets.** ATA never interprets their names; it only checks them against the manifest. A target's entries may use top-level bindings and its own; a top-level entry, including a source's driver, uses top-level bindings only. Sections of targets that are not selected take no part. A second target, or pinning another source, is a separate session with its own baseline.

**What a baseline binds.** The unit's source section (driver entry, `required_commands`, the `files` and `lock_files` it uses), `original_files`, `shared_files`, `ignored_names` (when nonempty), the host identity when the source driver is a host command, and the stdout of the source's checks, but not the scenario pool. Changing any of these, or the unit's source, makes the baseline stale and fails the final check until a new baseline is approved. A source check without a `version` or `pattern` rule that prints other stdout fails baseline reproduction. `original_files` and `shared_files` resolve in the project checkout and must not overlap each other or the target workspace; only their digests are stored.

**What target evidence binds.** The canonical manifest (without the other targets), every `files`, `lock_files` and `shared_files` entry, the prepared artifacts, `target-artifact`, and the `ata` executable when a command is a host command. A checker's identity covers its manifest entry and files, not the inputs it examines. Digests say what was declared, not what an unconfined driver ran.

**Comparison per source × target.** When error names and messages differ between languages:

```json
"targets": {
  "go": {
    "sources": {
      "python": {"compare": {"key_order": true, "messages": false, "error_native": false}}
    }
  }
}
```

Map runtime errors to shared `x-` error kinds in both sides' drivers (or codecs) and emit the same `kind` in `result.error`. ATA still compares `result.error.kind`, so a wrong error category fails without a contract. To ignore `stderr` differences, `ata propose <unit> --ignore-stderr --reason "..."` works with a hand-written manifest too.

## Snapshot

`ata start` copies the manifest and every file it binds into `.ata/objects` and pins the digest in the signed log. Operations, drivers and checkers run from that copy, so **editing a file has no effect on the session, pool files included, until you run `ata snapshot`** in your own terminal. `ata-mcp` cannot do this.

With `ata start --no-snapshot`, the live files run. The baseline still binds the original side, and a gate policy still pins required checkers. The rest of the target side (`prepare`, target driver) is only recorded in the evidence: changing it does not fail the check, so it can change how the target is measured.

## `discover` and `prepare`

The default `discover` replies with the units of `scenario_pools` as `{"id": "<unit>", "source": "<source>"}` (bare IDs when every entry is a bare binding name).

The default `prepare` binds the files and folders in `slots.artifacts`, relative to the target workspace. List everything the target driver runs, so the check binds it. An artifact may be a folder, or `"."` for the whole workspace (without `.git`, `.ata` and `ignored_names`). For a compiled target add `slots.build`, an argument vector run in the workspace first (its executable is a bare name on `PATH`); `slots.env` sets variables for it. `slots.target_artifact` names the built executable or library and must be a file.

```json
"operations": {
  "discover": {"mode": "default", "command": ["ata", "operation", "discover"]}
},
"targets": {
  "go": {
    "prepare": {"mode": "default", "command": ["ata", "operation", "prepare"],
      "slots": {"build": ["go", "build", "-o", "bin/target", "."],
                "artifacts": {"target": "bin/target"}, "target_artifact": "target"}}
  }
}
```

Write an `own` command (or `refine`, to rewrite the default's reply) to refuse a target or to name different files per unit. The request carries `session` (absolute `root` and `workspace` paths, and `target`) and the entry's `slots`; `prepare` also gets the `unit`.

| Operation | Returns |
| --- | --- |
| `discover` | `{"ok": {"units": [{"id": "calc", "source": "python"}, …]}}` |
| `prepare` | `{"ok": {"artifacts": {…}, "target_artifact": …}}` |

An unsupported case is an explicit error, never a silent fallback: `{"error": {"code": "unsupported_target", "message": "…"}}`.

## Drivers

A driver runs scenarios on one side and reports observations, over JSON-RPC 2.0 on stdin/stdout.

| Driver | Runs | Observations | Execution |
| --- | --- | --- | --- |
| `["ata", "driver", "command"]` | A program per step, any language | `stdout`, `stderr`, `exit_code`, `files`, `changed_files` | `batch` or `sequence` |
| `["ata", "driver", "http-sequence"]` | Stateful HTTP services | `result` (status, headers, body); with `run_files` also `files`, `changed_files` | `sequence` |

Both built-in drivers are part of `ata`: the manifest binds no driver file, and evidence binds the `ata` executable. `ata driver command --help` and `ata driver http-sequence --help` describe them.

The host sends one scenario per `execute` call to a long-lived driver process and limits each call (`execute`, `begin`, `step`) to 30 seconds. A timed-out scenario fails on its own and the driver restarts; after three timeouts in a row the rest do not run.

For another runtime, write a custom JSON-RPC driver: it answers `initialize`, then `execute` (batch) or `begin`/`step` (sequence), then `shutdown`. See the [driver protocol](../docs/spec/tool-protocol.md#4-runner-and-driver-protocol-adr-002-adr-018).

The final check does not count as evidence for HTTP services yet ([#127](https://github.com/ersn-dev/ata-protocol/issues/127)).

### The `command` driver

It runs the program directly, without a shell, once per step, and implements the [command observation profile](../docs/spec/data-model.md#27-command-observation-profile). [`manifest-checker/`](manifest-checker/) shows a full manifest using it with `run_files`, `shared_files`, `output_files`, and a custom checker; [`command_driver.rs`](../crates/e2e/tests/cli/command_driver.rs) checks such a manifest end to end.

```json
"files": {"greet-src": "src/greet.py"},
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
    "prepare": {"mode": "default", "command": ["ata", "operation", "prepare"],
      "slots": {"build": ["go", "build", "-o", "bin/greet", "."], "artifacts": {"greet": "bin/greet"}, "target_artifact": "greet"}},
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
| `program` | Required argument vector prefix. A string passes verbatim; a first string is a name looked up on `PATH`. `{"file": "<key>"}` is a bound file from the driver's `files` or `inputs.files`, `{"artifact": "<key>"}` (target only) a prepared artifact from `inputs.artifacts`. The first element may be `{"run_file": "<path>"}`, a file in the run directory (later elements use a plain relative path) |
| `run_files` | Optional map of run-directory paths to bindings (`{"original_file"}`, `{"shared_file"}`, `{"artifact"}` or `{"file"}`), copied there before each scenario. Folders are copied without `.git`, `.ata` or `ignored_names`. No two paths may equal or contain each other |
| `pass_env` | Variable names forwarded from the driver's environment. `ATA_AUTHORITY_DIR`, `XDG_DATA_HOME` and names also in `env` are refused. Only the names enter evidence |
| `env` | Variables set for every step. The program starts with an empty environment, then `pass_env`, `env` and the step's `env`; `PATH` and `HOME` are unset unless declared |
| `output_files` | Paths in the run directory that `files` reports; a missing one is left out. `changed_files` needs no list: it reports every file, link and empty folder that differs from the start of the scenario |
| `timeout_seconds` | Per-step limit, 10 by default. Exceeding it fails the scenario |

A step is `{"action": "run", "input": {"$map": [["args", […]], ["stdin", {"$bytes": "…"}], ["env", {"$map": [["NAME", "value"]]}]]}}`; `stdin` and `env` are optional. The steps of a scenario share a working directory holding what `run_files` names (empty otherwise); the driver puts everything back before the next scenario. With `run_files`, the run directory's absolute path is replaced by `/run-directory` in `stdout`, `stderr`, `files` and `changed_files`. `inputs` may bind `shared_files` and, on the source side only, `original_files`.

### The `http-sequence` driver

It starts the service once for each scenario and sends one HTTP/1.1 request per step. The service prints its loopback port as its first line on stdout. [`http-service/`](http-service/) shows a manifest; `ata driver http-sequence --help` lists every slot. To observe files as well ([data-model §2.8](../docs/spec/data-model.md#28-http-service-files)):

```json
"slots": {
  "app": {"run_file": "server.py"},
  "launch": ["python3"],
  "run_files": {"server.py": {"file": "server-src"}},
  "output_files": ["db.json"],
  "observations": ["result", "files", "changed_files"]
}
```

| Slot | Meaning |
| --- | --- |
| `app` | Required entry file of the service: a relative path, `{"file"}`, `{"artifact"}` or, with `run_files`, `{"run_file": "<path>"}` |
| `launch` | Optional argument vector placed before `app`, or around it with a `"{app}"` element |
| `run_files` | As for the `command` driver, and may be `{}`. With it the service runs in the run directory, which is put back between scenarios; without it, in the folder of `app` |
| `output_files` | Paths in the run directory that `files` reports. Needs `run_files`, like `files` and `changed_files` |
| `headers` | Lowercase names of the response headers to observe, none by default |
| `timeout_seconds` | Limit for the port line and for each request, 10 by default |
| `observations` | `result`, and with `run_files` also `files` and `changed_files` |

The path of the run directory is shown as `/run-directory` in the response body, observed headers and files. A file that holds JSON with an object or array at the top is compared as a value, so a rule can select inside it, such as `done:$.changed_files{"db.json"}{"updated_at"}`; other files are `$bytes`. Each output file, and all changed files together, may hold at most 4 MiB. Files are captured at a point after the response has arrived, while the service still runs: what it writes later is not seen.

### Custom drivers and binding references

Place a custom driver inside your manifest's directory, bind each of its files in `files`, and name the driver file in `command` by its key (`{"file": "<key>"}`):

- Naming the key, not the path, means that moving the same bytes keeps baselines and checker approvals valid.
- ATA resolves and installs nothing. Copy, submodule or symlink each component into the manifest's directory, and keep every path in `files` inside it.
- List every file a component reads; an unlisted file can change without changing any revision.
- Copies and links bind the same bytes. The host resolves `..` lexically, before any link. A dangling link is a missing file.
- On Windows without symbolic link support, a checked-out link is a small text file and fails as a missing or changed file.

A compiled driver can be built by `prepare`: list its key in the target driver's `inputs.artifacts` and use `{"artifact": "<key>"}` as the executable (`prepare` returns the path with `.exe` on Windows).

If a driver converts native values to ATA values, keep type and error mapping for one language pair or domain in a codec (for example through [`slots.value_codec`](../docs/spec/tool-protocol.md#51-shared-slot-configuration)) rather than inside generic runner logic.

## Inputs

A pool is a JSONL file of `{"scenario_id": …, "body": …}` records. The body lists the steps and observation points; `scenario_id` is the SHA-256 digest of the body's canonical form. You do not need to compute it: the file may start empty, and ATA records bodies and computes the ids. Give them one per line:

```sh
ata add bodies.jsonl [--part <UNIT>]    # `-` reads stdin
```

```json
{"steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [1]]]}}], "points": {"after-call": {"after_step": 0, "components": ["result"]}}}
```

`ata start --manifest ... --inputs bodies.jsonl` does the same for the first inputs (with `--part` when the manifest has several units). `ata add --help` shows bodies for a command, an HTTP request and a function call.

Values use the [canonical value encoding](../docs/spec/data-model.md#1-canonical-value-model--json-encoding-adr-004-adr-005-adr-015): JSON strings, integers, booleans, `null` and arrays as they are, other values tagged (`$map`, `$float`, `$bytes`, …).

`ata add` needs no approval. It runs only the new inputs on the original, twice each. Added inputs are part of the recording, not of the pool file. Do not split inputs into visible and hidden; the kernel does that under the gate policy ([verification §6.2](../docs/spec/verification.md#62-hidden-partition-and-independence-reporting)). Cover errors and edge cases.

Deleting a recorded input from a pool has no effect. `ata remove-inputs <UNIT> <SCENARIO_ID>... --reason <TEXT>` proposes the removal; the input counts until you approve it with `ata decide`. `ata inputs` lists the ids. After `ata recover`, give the first inputs of a unit with an empty pool with `ata start --inputs FILE`, because you must approve that recording.

## Checkers

`targets.<R>.checkers` adds a check such as a type checker. It runs in every `ata --final`; one with `optional: true` only under `ata --final --strict` or when an approved gate policy requires it. See [`manifest-checker/`](manifest-checker/) for a working manifest with a custom `checker-request:0` checker (`checker.py`).

```json
"targets": {
  "go": {
    "files": {"lint": "lint.py"},
    "checkers": {"lint": {"version": "1.0.0", "command": ["python3", "lint.py"], "files": ["lint"]}}
  }
}
```

A checker reads one [check request](../docs/spec/verification.md#64-invoking-a-configured-check) on stdin and replies `{"ok": {"claim": "…", "status": "pass"}}`, or `"fail"`.

A policy pins a checker by name and identity digest, `{"name": …, "digest": "sha256:…"}`. The digest covers the checker's manifest entry and files, so changing either needs a new policy revision; a changed checker fails the check without running. `ata` lists the checkers of the new program with name, version and digest, also with `--json`.

## Setting up the migration

```sh
ata start --manifest <path> --workspace <dir> [--target R] [--source S] [--no-snapshot]
```

`--manifest` is a project-relative path. `--target` may be omitted when there is one target. `--source` pins the session to one source. `ata start` discovers the units and records the original in one step, and prints the comparison in force. It refuses a target that accepts no declared source. Units with another source than `--source`, or one the target does not accept, show as `"not-supported"` and are never recorded or checked. The session remembers the manifest, so `ata-mcp` needs no other setting. With empty pools, nothing is recorded yet and `ata start` says to add inputs.

To use a manifest outside the project, put its directory under `~/.config/ata/tools/<name>/` (`$XDG_CONFIG_HOME/ata/tools/<name>/` when set) or name it in `ATA_TOOL_PATH` (a manifest directory or a directory of them; when set, ATA searches only there):

```sh
ata start --tool <name> --workspace <dir>
```

Run `ata start` yourself before the writing agent starts: the first recording needs no approval. If the original changes or a pool gains inputs, `ata start --again [--part UNIT]` records again. New inputs need no approval; replacing recorded results waits for `ata decide` (except under mode `skip`).

While writing, `ata diff [UNIT]` builds the new program and compares it with the recording on the visible inputs, by the rules that are approved. It runs no sealed input and records no verdict. The options of `ata diff` for two commands, such as `--extra`, do not apply to a manifest. Then `ata --final [units...]` runs the final check, on all supported units by default.
