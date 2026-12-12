# Tools

A tool tells ATA how to run one kind of migration: how to find units, how to build the target,
and how to execute each side. This directory holds the reference tools and the prototype
fixtures that test ATA itself. Your own tool does not belong here: it can live in its own
repository, or next to the project it migrates.

## Writing a tool

[`calc`](calc/) is the smallest complete tool in this repository; the snippets below
come from it. The [tool protocol](../docs/spec/tool-protocol.md) is the normative reference.

### 1. Layout

```text
my-tool/
    ata-tool.json       manifest
    discover.py         lists the units to migrate
    prepare.py          names the built target's files
    pools/calc.jsonl    scenarios to record and replay
```

Commands run with the manifest directory as their working directory, without a shell. Write them
in any language; each reads one JSON request on stdin and writes one JSON reply on stdout.

### 2. The manifest

| Member | Today |
| --- | --- |
| `schema`, `name`, `version` | `"urn:ata-protocol:schema:manifest:0"`, a lowercase name, any version string |
| `operations.discover`, `operations.prepare` | Required, `{"mode": "own", "command": [...]}` |
| `operations.context`, `operations.plan` | Optional, see step 6 |
| `components.drivers.original`, `components.drivers.target` | Required: how each side executes scenarios |
| `components.checkers` | Optional: extra checks a gate policy can require |
| `files`, `lock_files` | Every file that affects execution or evidence, by binding name |
| `x-scenario-pools` | Draft: unit → binding name of its scenario pool |
| `x-original-files` | Draft: original source files that make up the baseline revision |

The original driver's entry and the `files` and `lock_files` it uses, `x-original-files`, and
the scenario pool are hashed into the baseline's revision. Editing one later makes the baseline
stale and the gate fails until a new baseline is approved, which is how ATA notices that the
measurement changed under the target. Every other `files` and `lock_files` entry, and the whole
manifest, is hashed into the target's revision: the gate evidence records it, but a change there
does not fail the gate unless it touches a checker that the gate policy pins.

### 3. `discover` and `prepare`

The request carries `session`: absolute `root` (project) and `workspace` (target workspace) paths
and the side IDs chosen at `ata init`. `prepare` also receives the `unit`.

```python
# discover.py: reply with the units, or refuse explicitly
print(json.dumps({"ok": {"units": ["calc", "calc-hidden"]}}))

# prepare.py: build or locate the target under session.workspace and name its files
print(json.dumps({"ok": {"artifacts": {"target": "calc/calc.py"}}}))
```

An unsupported situation is an explicit error, never a silent fallback:
`{"error": {"code": "unsupported-target", "message": "…"}}`. `prepare` may also name a
`target_artifact`, the built executable or library that the gate binds.

### 4. Drivers

A driver executes scenarios on one side and reports observations, over JSON-RPC 2.0 on
stdin/stdout. Reuse one of the drivers in [`drivers/`](../drivers/):

| Driver | Executes | Execution |
| --- | --- | --- |
| [`python-function`](../drivers/python-function/) | Python callables: results, errors, mutated arguments, stdout | `batch` |
| [`http-sequence`](../drivers/http-sequence/) | Stateful HTTP services in any language: status, headers, body | `sequence` |

Reference a driver from the manifest by path and bind its files; `slots` configure it:

```json
"original": {
  "name": "python-function", "version": "0.1.0", "execution": "batch",
  "command": ["python3", "../../drivers/python-function/driver.py"],
  "files": ["python-function", "default-codec"],
  "slots": {"module": "calc", "import_root": "src", "observations": ["result", "args_after", "stdout", "x-kwargs-after"]}
}
```

How a driver converts native values to ATA values is a driver setting: `python-function` takes
a *value codec* through `slots.value_codec`. A codec is part of its driver, not a separate part
of the tool.

To support a new language or runtime, write a driver: it answers `initialize`, then `execute`
(batch) or `begin`/`step` (sequence), then `shutdown`. See the
[driver protocol](../docs/spec/tool-protocol.md#4-runner-and-driver-protocol-adr-002-adr-018).
A driver serves every tool for that language, so it is the most reusable thing you can write.

### 5. Scenarios

A pool is a JSONL file of `{"scenario_id": …, "body": …}` records. The body lists the steps to
run and the observation points to capture; `scenario_id` is the SHA-256 digest of the body's
canonical form. [`calc/pools/generate.py`](calc/pools/generate.py) generates a pool from
a list of calls.

### 6. Optional: guide the agent and add checks

- `operations.context`: add hints to the context the agent reads through `ata_context`. Your
  contribution is stamped with your tool's name and cannot change ATA's own findings.
- `operations.plan`: propose a porting plan; there is no standard plan language.
- `components.checkers`: an extra check, such as a type checker, that runs at the gate when the
  user's gate policy requires it. The policy pins the checker's identity digest, which covers
  its manifest entry and files, so changing either needs a new policy revision.

None of these can approve a migration contract, mark a unit verified, or override a mismatch.

### 7. Install and bind

```sh
export ATA_TOOL_PATH=/path/to/my-tool          # or install under ~/.config/ata/tools/my-tool/
ata init --original my-tool:original --target my-tool:target --workspace migrated
ata discover && ata record
```

`ATA_TOOL_PATH` may name a tool directory directly or a directory of tools. The part after `:`
is the side ID your operations receive; side IDs are opaque, so any name works on either side.

## Tools in this repository

Directories are named for the capability they exercise. [STATUS.md](../docs/STATUS.md) records the
results under the project's earlier experiment ids (`P0`–`P4` prototypes, `H7`–`H12` hypotheses);
the history column maps them to the directories.

| Directory | Kind | Purpose | History |
| --- | --- | --- | --- |
| [`textkit-pyo3`](textkit-pyo3/) | Reference integration | rust-anything's PyO3 target implementation of five `textkit` functions, verified through `drivers/python-function`. | P1a |
| [`textkit-go`](textkit-go/) | Prototype integration | A Go target implementation of the same five functions, verified against the baseline `textkit-pyo3` records (same original side and original revision) through a tool-local Go driver that calls the binary `prepare` builds. | P3 |
| [`http-service`](http-service/) | Reference integration | A multi-step, stateful HTTP service with `must-change` and `out-of-scope` migration contracts and frozen targets `k`, `p1`–`p6`. | P4 |
| [`calc`](calc/) | Prototype fixture | The smallest complete tool: experimental pluggable runners (`components.x-runners`), `plan`, `target_artifact` binding, and dishonest-runner controls. | P2a/H11 |
| [`behaviors`](behaviors/) | Prototype fixture | Error semantics, mutable arguments, `stdout`, local dependencies, nested maps, `may-differ`, and zero-baseline `new-requirement`. | P1b |
| [`calendar`](calendar/) | Prototype fixture | Two tools sharing `drivers/python-function` with a calendar codec. | P2a/H12 |
| [`ledger`](ledger/) | Prototype fixture | The same driver with a ledger/decimal codec and a rounding-boundary scope. | P2a/H12 |
| [`codec-isolation-tests`](codec-isolation-tests/) | Test harness | Runs `calendar` and `ledger` sequentially and concurrently through `ata`; not a tool. | H12 |
