# HTTP Service Example

A multi-step, multi-point HTTP service migration example using the shipped `ata driver http-sequence` driver.

The original service (`original/drafts_app.py`) returns `500` when publishing an untitled draft and emits a random `x-request-id` header. The migration contract (`contract.json`) checks only the type of `x-request-id` (`match-type`) and requires `422` for untitled publish requests (`must-change`).

## Minimal Migration Files vs. Evaluation Harness

**Minimal migration files** (what a real project needs):

- `ata-manifest.json` — manifest using `ata driver http-sequence`
- `discover.py`, `prepare.py` — manifest operation scripts (this fixture uses `mode: "own"`; real projects can usually use default `ata operation discover`)
- `contract.json` — migration contract (`must-change` on status `500 -> 422`, `match-type` on `x-request-id`)
- `pools/drafts.jsonl` — scenario pool
- `original/drafts_app.py` — original service
- `targets/k.py` — matching target (passes `ata --final drafts` cleanly)

**Evaluation / test harness** (specific to this fixture):

- `targets/p1.py`–`p6.py` — defective and variant targets used to verify ATA catches specific differences
- `stage.py` — copies the original and one target into the demo directory layout
- `make_pool.py` — regenerates or checks `pools/drafts.jsonl` and `contract.json`
- `run_targets.py` — smoke-checks all targets directly against `ata-driver-sequence/0`

> [!NOTE]
> This fixture passes a shared manifest name via `--manifest` and `ATA_MANIFEST_PATH` (so the shared example stays outside the temp checkout) and sets `policy.sealed.batch_size: 0` so the single-scenario `500 -> 422` rule in `contract.json` stays scoped to recorded scenarios. In a real project, keep the manifest in your repo and pass its path to `--manifest`, use default `ata operation discover`, and omit `batch_size: 0` so `ata --final` runs sealed `multiply` batches.

## Run with `ata`

The original emits a random `x-request-id` header, so the first `ata start` records and proposes to check only the type of that header. The full contract holds those rules too, so one decision covers both:

```sh
DEMO="$(mktemp -d)"
export ATA_AUTHORITY_DIR="$(mktemp -d)"
export ATA_MANIFEST_PATH="$(pwd)/examples"

python3 examples/http-service/stage.py original "$DEMO"
cd "$DEMO"

ata start --manifest http-service --workspace migrated

# 1. Propose and approve the full contract (interactive `ata decide` works too)
ata propose drafts --contract "$ATA_MANIFEST_PATH/http-service/contract.json" \
  --reason "check request ids by type and require 422 on untitled publish"
ata decide p-2 --approve   # p-2 is the id ata propose printed; p-1 is from ata start

# 2. Check defective target p1: both `ata diff` and `ata --final` flag status 500 vs 422
python3 "$ATA_MANIFEST_PATH/http-service/stage.py" target p1 migrated
ata diff drafts
ata --final drafts

# 3. Check matching target k: all 27 outputs satisfy the contract (exit 0, copy_scan pass)
python3 "$ATA_MANIFEST_PATH/http-service/stage.py" target k migrated
ata --final drafts
```

On `p1`, `ata --final drafts` exits `1` and reports the single mismatch on `publish-rejected:$.result.ok{"status"}` (`500` instead of `422`). On `k`, it exits `0` with all 27 outputs matching (`13` exact, `13` `x-request-id` matched by type, `1` `must-change`) and `copy_scan` passing.

> [!TIP]
> In a real HTTP migration, capture multi-step requests directly from live traffic or a spawned test command with `ata add --record --sequence` (add `--out FILE` to inspect the JSONL before recording).

## Helper Scripts

```sh
python3 examples/http-service/make_pool.py --check   # exit 1 if pools/drafts.jsonl or contract.json is stale
python3 examples/http-service/run_targets.py         # run original + targets k, p1-p6 directly over http-sequence
```

See [docs/manifests.md](../../docs/manifests.md) for the full manifest guide and [`crates/e2e/tests/cli/http_sequence_driver.rs`](../../crates/e2e/tests/cli/http_sequence_driver.rs) (`http_service_example_runs_with_ata_cli`) for the automated test.
