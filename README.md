# ATA — Anything To Anything

ATA aims to make code migration ready to use: configure the supplied capabilities, run a
migration, and verify the result against a user-approved contract. The open standard lets
independent tools and agents work with ATA without requiring a shared SDK.

## How the pieces fit together

- **Verification kernel (`ata`):** Language- and domain-agnostic referee and notary. Owns
  migration state (`.ata/`), baseline acceptance, user-approved contracts, canonical comparison,
  and the `verified` gate.
- **Tools and manifests (`ata-tool.json` + drivers):** The language/runtime adapter and
  user-pinned measurement harness locked at `ata init` (so the porting agent cannot weaken its
  own checks). Can be a maintained migration product or a small ad-hoc manifest and scripts
  written for a single migration.
- **Agents and harnesses (`ata-mcp` / `ata run`):** Coding agents read context (`ata_context`),
  edit target code, verify, propose contract changes (`ata_propose`), and run the gate over MCP.
  User-authority operations (`init`, `decide`, `recover`) stay strictly on the local CLI.

## Quickstart (HTTP fixture)

Run the multi-step HTTP drafts fixture ([`tools/http-drafts`](tools/http-drafts/)) end to end:

```bash
cargo build -p ata-cli -p ata-mcp
TMP=$(mktemp -d)
python3 tools/http-drafts/stage.py original "$TMP"
python3 tools/http-drafts/stage.py port k "$TMP/port"

export ATA_PLUGIN_PATH="$PWD/tools"
./target/debug/ata --repo "$TMP" init --source http-drafts:original --target http-drafts:port --out port
./target/debug/ata --repo "$TMP" discover
./target/debug/ata --repo "$TMP" record
./target/debug/ata --repo "$TMP" propose drafts --contract tools/http-drafts/contract.json --reason "Approve P4 contract"
./target/debug/ata --repo "$TMP" decide <proposal-id> --approve   # interactive TTY confirmation
./target/debug/ata --repo "$TMP" verify drafts
./target/debug/ata --repo "$TMP" gate drafts
```

Interactive coding agents connect to the initialized repository via
`./target/debug/ata-mcp --repo "$TMP"` with the same `ATA_PLUGIN_PATH`.

## Where to look next

- [Open standard specification](docs/spec/README.md): architecture, data model, tool protocol, state & trust, and verification
- [Architecture decisions](docs/decisions.md): append-only log of accepted and proposed decisions
- [Current status](docs/STATUS.md): what is implemented, tested, and architectural coverage/limits
- [Tools index](tools/README.md) and [drivers](drivers/): reference tool integrations, prototype fixtures, and reusable drivers
- [Contributor guidance](AGENTS.md) and [contributing rules](CONTRIBUTING.md)
- [GitHub Issues](https://github.com/ersn-dev/ata-protocol/issues): active work, planned probes, and architectural RFCs (`type:arch`)
