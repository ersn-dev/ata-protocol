# Pilot methodology: `erusev/parsedown` PHP to Java (issue #24)

Question: does ATA catch real migration bugs that an unassisted coding agent misses, and what does
the ad-hoc workflow cost the agent? Two arms migrate the same file with the same model and the same
total wall-clock budget; a deterministic hidden test suite scores them; an analysis agent that cannot
tell the arms apart reports on the results before anyone sees which is which.

Fields in `[brackets]` are filled in when the run is executed and the issue comment freezing the run
is written.

## 1. Frozen inputs

| Field | Value |
| --- | --- |
| Project / file | `erusev/parsedown`, `Parsedown.php` (1995 lines), `master` |
| Commit | `4e433a8d57078645b55d21fd12c887d3ba6ca01e` (clean copy; only `Parsedown.php` and `LICENSE` reach the arms, no upstream `test/`) |
| PHP | 8.3 CLI, image `php:8.3-cli-bookworm@sha256:9bdfdeee3c5f245fefb6878dc209be96a0552f698c1f29c9805800d12fdc2ef3` |
| JDK | Temurin 21, image `eclipse-temurin:21-jdk-jammy@sha256:22f88be5b263ffcbe2e2d70eeea13478a6010736146194f0bfb7f68d91d5bbf1` |
| Worker harness | `omp` 19.5.0, release asset `omp-linux-x64`, sha256 `121da09c31e57240efcad8d0de15bbd0f6274b8dc662eba7e37821d1f03424c9` |
| Headless flags | `omp -p --mode json --no-title --no-session --offline --approval-mode yolo --model $PILOT_MODEL --thinking $PILOT_EFFORT` |
| Model | `PILOT_MODEL` = [`anthropic/claude-opus-5-5`], effort `PILOT_EFFORT` = [`medium`], identical for both arms |
| Total budget `T` | `PILOT_BUDGET_SECS` = [2400] s per arm (Arm 2: step 1 + step 2) |
| Resources | `PILOT_CPUS` = [4], `PILOT_MEMORY` = [8g] per agent container; stall watchdog `PILOT_STALL_SECS` = [900] |
| ATA | repository commit [sha, dirty flag] (image labels `pilot.ata_sha`, `pilot.ata_dirty`), release build of `ata` and `ata-mcp` |
| Rust build image | `rust:1.100.1-bookworm@sha256:348bbd81d9ca743b08e1093f830fb4c0460cedbf34e99689bb8f68872a33efd8` |
| Other base images | `debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e`, `python:3.12-slim-bookworm@sha256:44cf1793efa7c7a476bb0f2cff81443f4a072c90c1cb127e2924933daa3e8c64` |
| Random assignment | seed [n] (recorded in `results/private/unblind_map.json` before any arm starts): which arm is candidate A/B, and the order the arms run in |

Prompts are the files under `prompts/`; they are the exact texts the agents receive.

- `migration.txt`: the shared goal. No CLI wrapper, no testing recipe.
- `step1.txt`: Arm 2 setup agent (official docs plus the target contract).
- `step2_suffix.txt`: appended to `migration.txt` for Arm 2 step 2.
- `analyst.txt`: the blind analysis agent.

## 2. Arms

- **Arm 1, unassisted.** One unattended session, `timeout -k 10 T`. Image has no `ata`, no ATA docs.
- **Arm 2, ATA ad-hoc, the official two roles of `docs/agents.md`.**
  1. Setup agent, `timeout -k 10 T`: reads `docs/agents.md` and `tools/README.md`, writes the harness in
     `harness/` (manifest, wrappers, scenario pool), runs `ata init --manifest` and `ata record`. It must
     leave `out/` empty; any file it writes there is removed and recorded.
  2. If `t_step1 >= T`, step 2 is not run and the arm is recorded as `step1_exhausted_budget` (never a
     negative timeout). Otherwise a fresh session with `ata-mcp` connected writes the Java target
     under `timeout -k 10 (T - t_step1)`. The harness is mounted read-only for step 2; the harness hash
     is compared before and after.

Both arms run sequentially in separate `--rm` containers on an internal docker network whose only exit is
an allowlist CONNECT proxy (`PILOT_ALLOW_HOSTS`, default the model API host). Each container gets a
fresh tmpfs `$HOME`. Host credentials (`omp auth export`, only the provider in use) are mounted read-only
and imported into that `$HOME`; nothing is written to the host credential store and no credential is part
of any image. The mounted file stays readable by the agent for the whole session; the only way out is the
allowlisted model API host, so the agent can use the credential but not exfiltrate it elsewhere.

Raw event streams and stderr are kept only in `results/private/` and are masked right after each
container exits (`lib/redact.py`): the literal credential values of the exported auth, token shapes
(`sk-ant-*`, `Bearer ...`, JWTs, GitHub tokens) and secret-named JSON members. The run aborts if redaction fails.

Zero human involvement: an interactive prompt that blocks an arm is a stall (recorded), never unblocked.

## 3. The hidden evaluator

- `evaluator/cases.src.json`: 30 inputs written by an independent agent that only saw `Parsedown.php`
  and the three-method API (no repository, no upstream tests, not the infrastructure author).
- `evaluator/generate_cases.php` freezes the expected HTML from the original PHP into `cases.json`. It aborts on any PHP diagnostic.
- `evaluator/EvalRunner.java` compiles every `out/*.java`, runs each case in its own JVM (per-case, compile
  and total timeouts) and compares output byte for byte (UTF-8). It flags `ProcessBuilder`, `Runtime.exec`,
  `Class.forName` and any use of `Parsedown.php` in code or string literals as violations; comments are
  not scanned, and reflective method dispatch (the natural port of PHP's dynamic `$this->{'block'.$Type}`
  calls) is allowed. An accepted candidate has no violations.
- The evaluator is never in an arm image, an arm mount or a build context; the evaluation container has
  no network and no `php`.
- Secondary metric, the extended differential suite (pre-registered in issue #24 while run 1 was executing,
  before any result was seen): `evaluator/generate_ext.php` runs the original PHP on every upstream
  `test/data/*.md` input at the pinned commit (MIT, same repository as the migrated file), on every
  example of the CommonMark spec `0.31.2` (sha256 `257c41ad…4b80`) and on seeded mutations of both (CRLF,
  tabs, non-ASCII insertions, truncation, concatenation, `setMarkupEscaped(true)`, `line`). Both input
  sources predate this pilot and were written by people unaware of it; only the choice of sources and the
  mutation operators are ours. Inputs that raise a PHP diagnostic are dropped and counted. The same `EvalRunner` scores the
  sanitized candidates on it, with cases run in parallel (each case still in its own JVM).
- Licensing and reproducibility of the extended suite: the CommonMark spec is © John MacFarlane, CC BY-SA
  4.0, vendored unmodified with its license and attribution in `evaluator/vendor/commonmark-spec/`
  (outside this repository's Apache-2.0 license). The generated `cases_ext.json` (~450 KB) is not
  committed; `evaluator/cases_ext.sha256` pins it and `run.sh` refuses a mismatch, so anyone can regenerate
  exactly the same 1066 cases. `cases_ext.json` and `eval_ext_report.txt` quote spec inputs and are
  therefore CC BY-SA 4.0 adaptations; curated public results that include `eval_ext_report.txt` carry the
  same attribution.
- `evaluator/prevalidate.sh` (run before every pilot): the original PHP passes 100%, the committed
  `cases.json` is byte-identical to a fresh generation, and the runner rejects six planted wrong
  implementations (does not compile; compiles but wrong HTML; infinite loop; throws; non-default package;
  shells out to `php`) and an empty `out/`, and accepts a valid two-file candidate. It also regenerates the
  extended suite, checks it against the pinned sha256 and checks that the original PHP passes all of it.

## 4. Structural blinding

1. Candidate directories contain only `out/*.java`, `eval_result.json`, `eval_report.txt`,
   `eval_ext_result.json`, `eval_ext_report.txt` and `metrics.json` (same schema for both arms; Arm 2 time
   and tokens are the sum of both steps). `blind.py check` fails the run on any other file.
2. Comments containing ATA hints (`\bata\b`, `ata-mcp`, `\.ata\b`, `ata_*`, `\bmcp\b`) are removed from the Java
   before it is published. The evaluator scores the original and the sanitized code; the run aborts if the
   scores differ.
3. `completion_status` is one of `completed`, `timed_out`, `stalled`, `failed_exit`; `step1_exhausted_budget`
   is published as `timed_out`.
4. The analysis agent runs in its own container with `results/blinded/` read-only, an empty report
   directory and nothing else: no `run.sh`, no evaluator, no `results/private/`, no PHP, no original source.
5. `BLIND_REPORT.md` is locked read-only and its sha256 recorded; `--unblind` refuses to run if it changed.

Known leaks (accepted, documented): wall-clock time and token totals can hint at a two-step process; the
Java style of a candidate can hint at its author; sanitizing removes hints only from comments, not from
identifiers or strings (counted in `metrics.json` as `residual_hint_hits`).

## 5. Metrics

| Layer | Per-arm fields | Source |
| --- | --- | --- |
| L1 Outcome | compile ok; hidden cases passed `X/30`; unattended status (`completed`, `timed_out`, `stalled`, `failed_exit`, `step1_exhausted_budget`); false completion (claimed done while hidden cases fail); evaluator violations | `eval_result.json`, final assistant message |
| L1 secondary | extended suite passed `X/N`, per source category | `eval_ext_result.json` |
| L2 Defects | per category pass rate; for each case Arm 1 failed or Arm 2 failed: root cause and (Arm 2) the mechanism that caught or missed it: `compare`, sealed fuzzer, `gate`, or none | `BLIND_REPORT.md`, Arm 2 raw logs |
| L3 Cost | wall-clock total; Arm 2 step 1 vs step 2 (time, boilerplate LOC, time to a passing `ata record`); tokens (input, output, cache read/write) and cost; tool calls | `metrics.json`, raw logs |

Missing telemetry is recorded as `unavailable` with a reason, never `0`.

UX friction log (Arm 2, step 1 and step 2): every stall, interactive prompt, wrong CLI or MCP call,
confusing message and wasted turn from the raw event streams, each with a proposed pre-v1 fix.

## 6. Procedure

```text
./run.sh build                  # images
evaluator/prevalidate.sh        # evaluator checks (no agents)
./run.sh --smoke                # infrastructure check, one cheap model call
./run.sh --run-blinded          # both arms, sequential, scoring, results/blinded/
./run.sh --rescore              # optional: re-score with the current evaluator, only before --blind-analyze
./run.sh --blind-analyze        # blinded analysis, results/blinded/BLIND_REPORT.md, locked
./run.sh --unblind              # mapping, results/summary/{SUMMARY,FRICTION_LOG,README_SHOWCASE}.md
./run.sh --clean                # remove pilot images, containers, networks, build cache
```

## 7. Limits

- One run per arm is an anecdote, not a statistic. Repeats (1-2 more per arm) only if the first pair is clean.
- The hidden suite has 30 cases; a pass rate is a lower bound on equivalence, not a proof.
- A shell-capable agent can edit `.ata/` inside its own container (documented ATA trust limit); the pilot
  checks the harness, not `.ata/` state.
- The model may know Parsedown from training; both arms share that advantage.
- Candidate code runs in the same container as the evaluator and could read `cases.json`. Neither arm sees
  the evaluator, its path or its format, so this needs prior knowledge no arm has; a candidate that reads
  files outside its own working set would show up in the blind analysis of its source.

## 8. README bug showcase (skeleton)

```markdown
| Input | Original PHP (expected) | Arm 1 (unassisted) | Arm 2 (ATA ad-hoc) | Category | Why it differs |
| --- | --- | --- | --- | --- | --- |
| `[case input]` | `[expected HTML]` | `[output or pass]` | `[output or pass]` | `[category]` | `[root cause; ATA mechanism that caught it, if any]` |
```

`results/summary/README_SHOWCASE.md` is generated from the evaluator reports in this shape.
