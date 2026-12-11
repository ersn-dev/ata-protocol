# http-sequence driver

Stepwise HTTP driver speaking `ata-driver-sequence/0` (ADR-018) over NDJSON JSON-RPC 2.0 on
stdin/stdout. Standard library only, Python ≥ 3.11 for the driver. The app runs separately and
can use a different language or runtime. Scenario and observation records follow ADR-016;
values follow ADR-015.

```sh
python3 -m unittest discover -s drivers/http-sequence/tests -p 'test_*.py'
```

## Methods

| Method | Behavior |
| --- | --- |
| `initialize` | Accepts when `protocols` includes `ata-driver-sequence/0`; validates slots and `bindings` (not used otherwise). Returns `protocol`, `name` (`http-sequence`), `version`, `execution` (`sequence`), `observations` (`["result"]`). |
| `begin` | `scenario_id`, positive `step_count`. Starts fresh scenario state; only one scenario is active. |
| `step` | `scenario_id`, consecutive zero-based `index`, `step`, `points` (observation point → components anchored after this step). Performs the step, then returns one record per listed point, or `{"failure":{"reason"}}`. |
| `shutdown` | Stops any running app, replies `null`, exits 0. |

The app under test runs as a fresh process for each scenario: started at the scenario's first
step, stopped after its last step, on a scenario failure, or at shutdown. No state from one
scenario reaches the next. A step out of order, a step outside an active scenario or a second
`begin` while a scenario is active is an RPC error (`-32000`), not a reset. A failed step ends
the scenario; its earlier records were already returned per step, and the runner discards them
(ADR-018 buffering lives in the runner).

## Slots

| Slot | Meaning |
| --- | --- |
| `app` | Path of the service's entry file, relative to `root`. Required. The app runs with its own directory as working directory. It must listen on loopback and print its decimal port as the first LF-terminated stdout line, at most 256 bytes including LF. Later stdout is sent to stderr. |
| `launch` | Argument vector placed before the app path (e.g. `["python3"]`). Default `[]` (the app is executable). |
| `headers` | Lowercase response header names to observe. Absent headers are omitted; repeated ones are joined with `, `. Default `[]`. |
| `timeout_seconds` | Deadline for the port line and, separately, each complete HTTP request/response, `(0, 600]`. Default 10. |
| `observations` | Declared components; only `result` is supported. |

## Step language

One action, `request`. Its `input` is an ADR-015 `$map` with:

| Entry | Meaning |
| --- | --- |
| `method` | Uppercase HTTP method. |
| `path` | Request path starting with `/`; `{name}` is replaced by a variable bound earlier in the scenario. |
| `headers` | Optional `$map` of lowercase header names to strings. |
| `body` | Optional value sent as compact JSON with `content-type: application/json` (unless given), or raw bytes for `$bytes`. |
| `bind` | Optional `$map` from variable names to a location in the JSON response body: a list of map keys and list indexes. The value there (string or integer) becomes the variable. A missing location fails the scenario. |

## Observation

`result` is always `{"ok": {"$map": [["status", <int>], ["headers", {"$map": [[name, value], …]}], ["body", <value>]]}}`.
A JSON response body (`application/json` or `+json`) becomes an ADR-015 value with object members
kept in response order as `$map` entries; any other body, or invalid JSON, is `$bytes`. A
connection that closes without a response, a timeout or an app that does not start is a
scenario failure, not an observation. HTTP error statuses are observations.

Migration contract selectors address these entries, e.g. `publish-rejected:$.result.ok{"status"}` and
`created:$.result.ok{"headers"}{"x-request-id"}` (ADR-020).
