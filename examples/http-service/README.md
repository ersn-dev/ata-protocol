# HTTP Service Example

> [!NOTE]
> - **HTTP final checks are experimental** and do not yet count as independent evidence until [#127](https://github.com/ersn-dev/ata-protocol/issues/127) lands (`ata-tool.json` sets `policy.sealed.batch_size: 0` until HTTP sealed fuzzing is implemented).
> - **Two-step `x-request-id` exclusion flow** (proposing exclusions before `ata start --again`) is a known friction tracked in [#161](https://github.com/ersn-dev/ata-protocol/issues/161).
> - `targets/p1.py`–`p6.py`, `stage.py`, and `run_targets.py` are **evaluation harnesses** used to test ATA's detection of specific defects; a real migration only needs `ata-tool.json`, its scenario pool, and the target service.
> - `targets/k.py` passes `ata --final drafts` cleanly (exit `0`, including `copy_scan`).

A multi-step, multi-point HTTP service migration example using the shipped `ata driver http-sequence` subcommand.

The original service (`original/drafts_app.py`) returns `500` when publishing an untitled draft and emits a random `x-request-id` header. The migration contract (`contract.json`) excludes `x-request-id` and requires `422` for untitled publish requests.

## Layout

- `ata-tool.json` — tool manifest using `ata driver http-sequence`
- `discover.py`, `prepare.py` — tool-owned operation scripts
- `contract.json` — migration contract (`must-change` on status `500 -> 422`, `excluded` on `x-request-id`)
- `pools/drafts.jsonl` — generated scenario pool (keep in sync with `make_pool.py`)
- `make_pool.py` — regenerates or checks `pools/drafts.jsonl` and `contract.json`
- `original/drafts_app.py` — original service
- `targets/k.py` — matching target (passes `ata --final drafts` with exit `0`)
- `targets/p1.py`–`p6.py`, `stage.py`, `run_targets.py` — evaluation harnesses for defective/variant targets

## Run with `ata`

Because the original emits a random `x-request-id` header, the first `ata start` initializes the
session and refuses to record until the `x-request-id` exclusions are proposed ([#161](https://github.com/ersn-dev/ata-protocol/issues/161)):

```sh
python3 examples/http-service/stage.py original /tmp/http-demo
export ATA_TOOL_PATH="$(pwd)/examples"

cd /tmp/http-demo
ata start --tool http-service --workspace migrated   # exits 2; initializes .ata/

# 1. Stage the excluded rules so recording can reproduce the original
python3 -c '
import json, os
c = json.load(open(os.environ["ATA_TOOL_PATH"] + "/http-service/contract.json"))
c["rules"] = {k: v for k, v in c["rules"].items() if v["category"] == "excluded"}
json.dump(c, open("exclusions.json", "w"), indent=2)
'
ata propose drafts --contract exclusions.json \
  --reason "exclude per-request correlation ids while recording"
ata start --again

# 2. Now that scenarios are recorded, propose and approve the full contract
ata propose drafts --contract "$ATA_TOOL_PATH/http-service/contract.json" \
  --reason "exclude per-request ids and require 422 on untitled publish"
ata decide

# 3. Stage a target and run the final check (p1 fails on status 500 vs 422;
#    k passes cleanly with exit 0)
python3 "$ATA_TOOL_PATH/http-service/stage.py" target p1 migrated
ata --final drafts

python3 "$ATA_TOOL_PATH/http-service/stage.py" target k migrated
ata --final drafts
```

## Helper Scripts

```sh
python3 examples/http-service/make_pool.py --check
python3 examples/http-service/run_targets.py
```

See `crates/e2e/tests/cli/http_sequence_driver.rs` (`http_service_example_runs_with_ata_cli`) for the automated test.
