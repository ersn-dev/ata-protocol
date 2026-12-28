# Calendar Example

A small batch-function migration example using the `python-function` driver and a custom value codec (`calendar_codec.py`) for `datetime.date`.

No `discover.py` or `prepare.py` scripts are needed: the manifest uses ATA's default operations (`ata operation discover` and `ata operation prepare`).

## Layout

- `ata-tool.json` — tool manifest (uses the vendored driver under `vendor/python-function/`)
- `calendar_codec.py` — custom codec extending `vendor/python-function/codecs/default.py`
- `pools/calendar.jsonl` — scenario pool
- `project/src/workdays.py` — original implementation
- `project/target/workdays.py` — target implementation
- `test_codec.py` — unit tests for `calendar_codec.py`

## Run the Codec Tests

```sh
python3 -m unittest discover -s examples/calendar -p 'test_*.py'
```

## Run with `ata`

From a temporary project directory containing `src/workdays.py`:

```sh
mkdir -p /tmp/cal-demo/src /tmp/cal-demo/migrated/python
cp examples/calendar/project/src/workdays.py /tmp/cal-demo/src/workdays.py
export ATA_TOOL_PATH="$(pwd)/examples"

cd /tmp/cal-demo
ata start --tool calendar --workspace migrated
cp "$ATA_TOOL_PATH/calendar/project/target/workdays.py" migrated/python/workdays.py
ata --final calendar
```

See `crates/e2e/tests/cli/default_operations.rs` (`repository_tool_without_operation_scripts_gates`) for the automated test.
