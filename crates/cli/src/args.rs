//! Clap definitions of every `ata` subcommand, flag and long-help text.

use std::{ffi::OsString, num::NonZeroU32, path::PathBuf};

use clap::{ArgGroup, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};

const AGENTS_DOC: &str = "https://github.com/ersn-dev/ata-protocol/blob/main/docs/agents.md";

const ATA_HELP: &str = "\
Workflow:
  ata init --tool TOOL [--target TARGET] --workspace DIR
  ata record            discover units (if needed) and record baselines
  # Connect your agent via ata-mcp, or run: ata migrate -- CMD
  ata gate              reproduce baselines and attest verification checks
  ata confidence        inspect the deterministic confidence summary

Agents using ata, and tool authors: see
  https://github.com/ersn-dev/ata-protocol/blob/main/docs/agents.md";

const ATA_HELP_TEMPLATE: &str = "\
{before-help}{about-with-newline}
{usage-heading} {usage}

Setup & Recording:
  init        Set up a migration session
  discover    Discover and commit the unit ids
  record      Record baselines (auto-discovers if needed)
  seal        Generate and seal additional fuzzed scenarios

Verification:
  migrate     Run an agent launcher per unit, gating after each attempt
  compare     Build and compare target with baseline (diagnostic)
  reproduce   Reproduce a baseline on the original side
  gate        Reproduce baseline and attest verification checks
  status      Show migration status and reasons
  confidence  Show deterministic confidence summary

Review & Trust:
  propose     Propose a migration contract or gate policy for review
  decide      Interactively approve or reject a proposal
  recover     Interactively authorize a new trusted history suffix
  snapshot    Replace the session's pinned tool snapshot

Inspection & Authoring:
  show        Inspect recorded state, files, checkers, context, or proposals
  scenarios   Author scenario pools
  help        Print this message or the help of the given subcommand(s)

Options:
      --project <PROJECT>  Project root [default: .]
      --json               Emit the result as canonical JSON
  -h, --help               Print help (see a summary with '-h')
  -V, --version            Print version

Advanced:
      --authority <AUTHORITY>  Local authority directory outside `.ata/` (overrides `ATA_AUTHORITY_DIR`)

{after-help}";

const MIGRATE_HELP: &str = "\
Loop, per unit (until the gate passes or --attempts is used up):
  1. The launcher (everything after `--`) is started with the agent request as
     JSON on stdin: the unit, the target workspace and how to start `ata-mcp`
     (the `ata-mcp` binary beside `ata`, or the absolute path in ATA_MCP).
  2. The agent connects to `ata-mcp` and works through its tools until the
     launcher exits or --deadline-seconds passes.
  3. ata gates the unit. A failing gate starts the next attempt.
The exit status is success only if every migrated unit passes its gate.

Rules for the agent writing the target (also sent as the `ata-mcp` instructions):
";

pub(crate) const DISCOVER_HELP: &str = "\
Manifest usage:
  \"discover\": {\"mode\": \"default\", \"command\": [\"ata\", \"operation\", \"discover\"]}
Reads the request on stdin and replies on stdout, as a host command with the
manifest directory as working directory. The units are the keys of the
manifest's `scenario_pools`. Needs no drivers and accepts every target; use
`own` or `refine` to refuse one.";

pub(crate) const PREPARE_HELP: &str = "\
Manifest usage:
  \"prepare\": {\"mode\": \"default\", \"command\": [\"ata\", \"operation\", \"prepare\"],
    \"slots\": {\"build\": [\"go\", \"build\", \"-o\", \"bin/target\", \".\"],
              \"artifacts\": {\"target\": \"bin/target\"}, \"target_artifact\": \"target\"}}
Slots, all optional (others are refused except `x-` extensions):
  build            argument vector run in the target workspace before binding;
                   a bare executable name found on PATH; nonzero exit refuses
                   the operation with `build_failed`
  env              string map of extra environment variables for `build`
  artifacts        binding name -> target-workspace-relative path; list the files
                   the target driver runs so evidence binds them
  target_artifact  the key in `artifacts` of the built executable or library
Reads the request (with the unit) on stdin and replies on stdout.";

pub(crate) const DRIVER_COMMAND_HELP: &str = "\
Manifest usage: \"command\": [\"ata\", \"driver\", \"command\"], \"execution\" is
\"batch\" or \"sequence\". Slots:
  program          required; argument vector prefix. Strings pass verbatim (a
                   first string is a bare name looked up on PATH);
                   {\"file\": \"<key>\"} or {\"artifact\": \"<key>\"} names a
                   file in `bindings.files` or a prepared artifact in
                   `bindings.artifacts`
  env              variables set for every step; nothing else is inherited
  output_files     paths in the run directory that `files` reports
  timeout_seconds  per-step limit, 10 by default
Step: {\"action\": \"run\", \"input\": {\"$map\": [[\"args\", [\"-v\"]],
  [\"stdin\", {\"$bytes\": \"...\"}], [\"env\", {\"$map\": [[\"K\", \"v\"]]}]]}}
`stdin` and `env` are optional. Steps of a scenario share a fresh, empty working
directory. Observations: `stdout`, `stderr` ($bytes), `exit_code` (int) and
`files` (output path -> $bytes). A batch must finish within 30 seconds; use
`sequence` for long pools.";

pub(crate) const DRIVER_HTTP_SEQUENCE_HELP: &str = "\
Manifest usage: \"command\": [\"ata\", \"driver\", \"http-sequence\"], \"execution\"
is \"sequence\". Slots:
  app              required; relative path under `root` or {\"file\": \"<key>\"}
                   / {\"artifact\": \"<key>\"} naming the service entry file;
                   runs with its directory as cwd and prints its loopback port
                   as the first LF-terminated stdout line
  launch           optional argument vector placed before `app` (or with
                   \"{app}\" placeholder); strings or binding references
  headers          lowercase response header names to observe (default [])
  timeout_seconds  per-port and per-request deadline in (0, 600] (default 10)
  observations     declared components (only \"result\" is supported)
Step: {\"action\": \"request\", \"input\": {\"$map\": [[\"method\", \"GET\"],
  [\"path\", \"/items/{id}\"], [\"headers\", {\"$map\": []}],
  [\"body\", ...], [\"bind\", {\"$map\": [[\"id\", [\"id\"]]]}]]}}
Observations: `result` ({ok: {$map: [[status, int], [headers, $map], [body, value]]}}).";

pub(crate) const ENCODE_HELP: &str = "\
Input: one JSON scenario body per line, no `scenario_id`. Output: pool lines
{\"body\", \"scenario_id\"} in canonical form, in input order. A repeated
scenario is refused. Example, for the `command` driver:
  {\"points\":{\"p\":{\"after_step\":0,\"components\":[\"stdout\",\"exit_code\"]}},
   \"steps\":[{\"action\":\"run\",\"input\":{\"$map\":[[\"args\",[\"hello\"]]]}}]}
(written on a single line)";

/// Parse the command line; `ata migrate --help` embeds the shipped agent rules.
pub(crate) fn parse() -> Args {
    let command = Args::command().mut_subcommand("migrate", |migrate| {
        migrate.after_long_help(format!(
            "{MIGRATE_HELP}{}\nFor agents: {AGENTS_DOC}",
            ata_runtime::launcher::AGENT_RULES.trim_end()
        ))
    });
    let mut matches = command.get_matches();
    Args::from_arg_matches_mut(&mut matches).unwrap_or_else(|error| error.exit())
}

#[derive(Parser)]
#[command(
    name = "ata",
    version,
    about = "Migrate code with verified behavior",
    help_template = ATA_HELP_TEMPLATE,
    after_long_help = ATA_HELP
)]
pub(crate) struct Args {
    /// Project root.
    #[arg(long, global = true, default_value = ".")]
    pub(crate) project: PathBuf,
    /// Local authority directory outside `.ata/` (overrides `ATA_AUTHORITY_DIR`).
    #[arg(long, global = true, help_heading = "Advanced")]
    pub(crate) authority: Option<PathBuf>,
    /// Emit the result as canonical JSON.
    #[arg(long, global = true)]
    pub(crate) json: bool,
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum GateEnvArg {
    Local,
    Separate,
}

#[derive(Subcommand)]
pub(crate) enum ShowCommand {
    /// Show the recorded baseline set for a unit.
    Baseline { unit: String },
    /// List the target files of a unit in the target workspace.
    Files { unit: String },
    /// List the target's declared checker identities.
    Checkers,
    /// Build and show the agent context envelope for a unit.
    Context { unit: String },
    /// Show a proposal and its review details.
    Proposal { proposal: String },
}

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Set up a migration session.
    #[command(group(ArgGroup::new("tool_source").required(true).args(["tool", "manifest"])))]
    Init {
        /// Installed tool whose manifest serves both sides.
        #[arg(long)]
        tool: Option<String>,
        /// Project-relative path to a tool manifest (`ata-tool.json`).
        #[arg(long)]
        manifest: Option<PathBuf>,
        /// Pin the session to one declared source.
        #[arg(long)]
        source: Option<String>,
        /// One of the targets the tool declares; required when it declares several.
        #[arg(long)]
        target: Option<String>,
        /// Project-relative target workspace.
        #[arg(long)]
        workspace: String,
        /// Do not snapshot the tool manifest and bound files into `.ata/objects`.
        #[arg(long, help_heading = "Advanced")]
        no_snapshot: bool,
    },
    /// Replace the session's pinned tool snapshot from the current manifest and bound files.
    Snapshot,
    /// Discover and commit the unit ids.
    Discover,
    /// Record baselines, for all discovered units if none are specified. Auto-discovers
    /// when no units are discovered yet. Replacements and first publications after recovery
    /// are staged as proposals for `decide`.
    Record {
        units: Vec<String>,
        /// Target number of fuzzed scenarios to seal per recorded unit (default 80).
        #[arg(long, default_value_t = ata_runtime::DEFAULT_SEAL_COUNT, help_heading = "Advanced")]
        seal_count: usize,
        /// Skip record-time fuzzing and sealing.
        #[arg(long, help_heading = "Advanced")]
        no_seal: bool,
    },
    /// Generate and seal additional fuzzed scenarios for recorded units without re-recording.
    Seal {
        units: Vec<String>,
        /// Target number of fuzzed scenarios to add to the sealed pool (default 80).
        #[arg(long, default_value_t = ata_runtime::DEFAULT_SEAL_COUNT)]
        count: usize,
        /// Optional deterministic PRNG seed.
        #[arg(long, help_heading = "Advanced")]
        seed: Option<u64>,
    },
    /// Inspect recorded state, files, checkers, context, or proposals.
    Show {
        #[command(subcommand)]
        target: ShowCommand,
    },
    /// Build the target and compare it with the recorded baseline; the result is not authoritative.
    Compare { units: Vec<String> },
    /// Propose a migration contract (set-contract) or gate policy (set-policy) for user review.
    #[command(group(ArgGroup::new("document").required(true).args(["contract", "policy"])))]
    Propose {
        unit: String,
        /// Contract document file.
        #[arg(long)]
        contract: Option<PathBuf>,
        /// Gate policy document file.
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Explanation the user will review.
        #[arg(long)]
        reason: String,
    },
    /// Interactively approve or reject a proposal.
    #[command(group(ArgGroup::new("decision").required(true).args(["approve", "reject"])))]
    Decide {
        proposal: String,
        #[arg(long)]
        approve: bool,
        #[arg(long)]
        reject: bool,
    },
    /// Interactively authorize a new trusted history suffix after authority was lost.
    Recover,
    /// Reproduce baselines on the original side and sign the reproduction events.
    Reproduce { units: Vec<String> },
    /// Reproduce baselines and attest whether all verification checks pass.
    Gate {
        units: Vec<String>,
        /// Gate execution environment (`local` stages target in a temp dir; `separate` runs without original sources).
        #[arg(long, value_enum, default_value_t = GateEnvArg::Local)]
        env: GateEnvArg,
        /// Strict verification mode (larger sealed batch, runs optional checkers, full breakdown).
        #[arg(long)]
        strict: bool,
        /// Show full evidence breakdown (display-only; does not alter verification rigor or evidence).
        #[arg(long)]
        verbose: bool,
    },
    /// Show the migration status and its reasons for one or all units.
    Status { unit: Option<String> },
    /// Show the deterministic v1 confidence summary derived from the latest gate evidence.
    Confidence { unit: Option<String> },
    /// Run an agent launcher to migrate one or all discovered units, gating each after every attempt.
    Migrate {
        unit: Option<String>,
        /// Maximum migration attempts per unit.
        #[arg(long, default_value_t = 3)]
        attempts: usize,
        /// Per-attempt launcher deadline, in seconds.
        #[arg(long, default_value = "300")]
        deadline_seconds: NonZeroU32,
        /// Launcher executable and arguments (after `--`).
        #[arg(last = true, required = true, num_args = 1.., allow_hyphen_values = true, value_name = "LAUNCHER")]
        agent: Vec<OsString>,
    },
    /// Run a default tool operation (host command; reads the request on stdin).
    #[command(subcommand, hide = true)]
    Operation(crate::commands::operation::Operation),
    /// Author scenario pools.
    #[command(subcommand)]
    Scenarios(crate::commands::scenarios::Scenarios),
    /// Run a shipped driver for a tool manifest (`["ata", "driver", <name>]`) on stdin/stdout.
    #[command(hide = true)]
    Driver {
        #[command(subcommand)]
        name: crate::commands::driver::Name,
    },
    /// Run a shipped fuzzer (`["ata", "fuzzer", <name>]`) on stdin/stdout.
    #[command(hide = true)]
    Fuzzer {
        #[command(subcommand)]
        name: crate::commands::fuzzer::Name,
    },
}
