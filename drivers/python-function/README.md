# Python function driver

Runs one Python callable per scenario for ATA's runner. Protocol `ata-driver-batch/0`
(JSON-RPC 2.0 over UTF-8 NDJSON on stdin/stdout), execution `batch`. Implements the normative
function-call observation profile in
[data-model.md](../../docs/spec/data-model.md#26-function-call-observation-profile);
protocol: [tool protocol](../../docs/spec/tool-protocol.md) ([ADR-018](../../docs/decisions.md#adr-018)).
Standard library only, Python ≥ 3.11.
The driver imports the program under test in the same interpreter, so this also sets the
minimum Python version for programs migrated with this driver.

## Usage

```sh
PYTHONHASHSEED=0 PYTHONDONTWRITEBYTECODE=1 python3 drivers/python-function/driver.py
```

The launcher sets both environment variables. One process serves one side of one session:

```json
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocols":["ata-driver-batch/0"],"side":"original","root":"/abs/project","slots":{"module":"textkit.words","import_root":"src","value_codec":"rust-anything-codec"},"bindings":{"files":{"python-function":"/abs/drivers/python-function/driver.py","default-codec":"/abs/drivers/python-function/codecs/default.py","rust-anything-codec":"/abs/drivers/python-function/codecs/rust_anything.py"},"lock_files":{},"artifacts":{}}}}
{"jsonrpc":"2.0","id":2,"method":"execute","params":{"scenarios":[{"scenario_id":"sha256:…","body":{"steps":[{"action":"call","input":{"$map":[["fn","slugify"],["args",["a b"]]]}}],"points":{"after-call":{"after_step":0,"components":["result","stdout"]}}}}]}}
{"jsonrpc":"2.0","id":3,"method":"shutdown","params":{}}
```

- `initialize` validates `bindings`, loads the codec and imports the module, and returns
  `protocol`, `name`, `version`, `execution`, `observations` (`result`, `args_after`,
  `x-kwargs-after`, `stdout`) and `x-pid`.
- `execute` returns `observations` (records with `schema`, `scenario_id`, `point`,
  `observation`; in request order, observation point order within a scenario) and `failures`
  (`{scenario_id, reason}`). `scenario_id` is echoed, never recomputed.
- `shutdown` replies `null` and exits 0. Input ending without `shutdown` exits 1.

Every reply is one line of RFC 8785 canonical JSON with ADR-015 canonical values.

## Slots

| Slot | Meaning |
| --- | --- |
| `module` | Import name of the module whose attributes are called. Required. |
| `import_root` | Directory prepended to `sys.path`, relative to `root`. |
| `value_codec` | Key of `bindings.files` naming a Python file that implements the codec ABI. Absent: `codecs/default.py`. |
| `observations` | Observation names the manifest declares; each must be one this driver supports. |

Other slot names are refused unless they start with `x-`.

## Bindings

`bindings` is required and has exactly `files`, `lock_files` and `artifacts`, each a map from
the manifest-local binding key to a resolved absolute path. The runner passes only this driver's
bindings. The driver reads only the file that `value_codec` names.

## Calls

A body has exactly one step, action `call`, whose `input` is a `$map` with `fn` (string),
`args` (list) and optional `kwargs` (`$map` with string keys). Every observation point has
`after_step: 0`. The driver decodes the input with the codec, resolves `fn` on the module and
calls it once with `sys.stdout` redirected to a fresh buffer. It then captures, whether the call
returned or raised, exactly the declared components:

- `result`: `{"ok": value}`, or `{"error": {"kind", "message", "native"}}` with `kind` from the
  codec (`"error"` by default, or `x-<name>`), `message` = `str(exc)` (omitted if that raises;
  lone surrogates become U+FFFD) and `native` = the qualified class name (`module.qualname`, no
  `builtins.`). Every exception except `KeyboardInterrupt` is observed, including `SystemExit`.
- `args_after`: each decoded positional argument object, encoded after the call.
- `x-kwargs-after`: optional extension component for keyword arguments, holding the `$map` of
  keyword argument values after the call (empty if none).
- `stdout`: `$bytes` of the captured text, UTF-8, unnormalized.

A scenario the driver cannot run (malformed or unsupported body, unknown action or component,
unknown or non-callable export, input the codec cannot decode, a component the codec cannot
encode) becomes a `failures` entry and yields no record.

## Errors

| Code | When |
| --- | --- |
| -32700 | Line is not UTF-8 or not strict JSON (duplicate member, `NaN`, …); `id` is `null`. |
| -32600 | Not a JSON-RPC 2.0 request object (batches included). |
| -32601 | Unknown method. |
| -32602 | Invalid params (missing protocol, bad slot or binding, malformed scenario envelope or id). |
| -32000 | Session state: `execute` before `initialize`, second `initialize`. |
| -32001 | Infrastructure: the codec or the module cannot be loaded. |

Notifications (requests without `id`) are ignored. An RPC error fails that call only.

## Codec ABI

A Python file defining:

- `to_value(obj) -> JSON`: a valid ADR-015 value; raising means unrepresentable.
- `from_value(json) -> obj`: the JSON as the strict reader yields it: `int` for integer tokens,
  `float` for tokens with a fraction or exponent and for `-0`. Raising means undecodable.
- `error_kind(exc) -> str`: `error` or an `x-` name (ADR-016).
- optional `call_args(fn, args, kwargs) -> (list, dict)`: the objects actually passed to `fn`,
  given the decoded arguments. `args_after` / `x-kwargs-after` still report the decoded objects.

The driver publishes its default codec as the module `ata_python_function_codec` before it loads
a `value_codec`, so a codec kept with its tool extends it with
`import ata_python_function_codec` (for example, subclassing its `Codec`) without a path to
this directory.

Codecs in this directory:

- `codecs/default.py`: None, bool, int (short or `$int`), float (`$float`, incl. `NaN`, `inf`,
  `-inf`, `-0`), str, bytes, list, dict (`$map`, insertion order, keys any encodable value).
  Default `error_kind` returns `"error"` (with the Python class name in `native`).
- `codecs/rust_anything.py`: `rust-anything` 47d5302 archive import profile (outside the standard
  function-call profile; rules in `tests/import_rust_anything.py`).
  Adds `$x-rust-anything-undefined` (an omitted argument), `$x-rust-anything-tuple`,
  `$x-rust-anything-set` (elements sorted by canonical text; a set whose elements encode equal,
  such as two distinct NaN objects, is unrepresentable), bytearray/memoryview as `$bytes`.
  Inside tuple/set payloads, finite floats outside the plain JSON range use
  `{"$x-rust-anything-float": "<binary64 hex>"}` to retain the exact value. In-range numbers and
  special values retain their existing spelling. The old out-of-range numeric payload is not
  valid ADR-015 JSON; re-import such recordings rather than replaying them as-is.
  Inherits `"error"` for `error_kind` (with the class name in `native`). `call_args` drops
  trailing omitted arguments beyond the callable's required positional parameters, passes other
  top-level omitted arguments as `None`, and refuses an omitted value nested inside an argument.
  It loads `default.py` from its own directory, so its digest must bind both files.

## Attempt log (`x-` diagnostic)

If the environment variable `ATA_X_ATTEMPT_LOG` names an existing file when the driver starts,
`execute` appends one canonical line `{"pid":…,"scenario_id":…}` to it before running each
assigned scenario, including scenarios that become failures. A host that selects a separate
runner can compare these attempts with its reply (more attempts than reports:
a hidden retry; an observation without an attempt: a fabrication). The record is only as
trustworthy as the processes that can write the file: the runner or program can forge it.

## Limits

- One step, observation points after step 0; no sequence execution.
- Program writes to `sys.stdout` are captured; writes to file descriptor 1 or by child processes
  go to stderr (the log), never to the channel, and are not observed. `sys.stdout.buffer` does
  not exist during a call.
- The program cannot read stdin (fd 0 is `/dev/null`).
- Module state persists across scenarios of a session; calls run sequentially in one process.
- No timeouts inside the driver; the runner enforces them by ending the session.
- Codecs are responsible for valid ADR-015 values. The driver checks the plain JSON number and
  string limits, including inside opaque extension payloads.
- No binding keyword renames (target side, P1a).

## Equivalence evidence

Corpus A (`tests/fixtures/textkit/`, the 1053 frozen rows) has no recorded `args_after`,
`kwargs_after` or `stdout`: its expectations for those components are reconstructed from the
same encoded inputs sent to the driver, so they show only a codec round trip and no mutation.
The effect evidence is corpus B (`tests/fixtures/effects/`), recorded by rust-anything itself.
