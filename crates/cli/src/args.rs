use std::{ffi::OsString, num::NonZeroU32, path::PathBuf};

use ata_types::state::SideBinding;
use clap::{ArgGroup, Parser, Subcommand};

#[derive(Parser)]
#[command(name = "ata", version, about = "Migrate code with verified behavior")]
pub(crate) struct Args {
    /// Project root.
    #[arg(long, global = true, default_value = ".")]
    pub(crate) project: PathBuf,
    /// Emit the result as canonical JSON.
    #[arg(long, global = true)]
    pub(crate) json: bool,
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Set up a migration session.
    Init {
        /// Installed original side (TOOL:SIDE).
        #[arg(long, value_parser = side_binding)]
        original: SideBinding,
        /// Installed target side (TOOL:SIDE).
        #[arg(long, value_parser = side_binding)]
        target: SideBinding,
        /// Project-relative target workspace.
        #[arg(long)]
        workspace: String,
    },
    /// Discover and commit the unit ids.
    Discover,
    /// Record baselines, for all discovered units if none are specified. Replacements and
    /// first publications after recovery are staged as proposals for `decide`.
    Record { units: Vec<String> },
    /// List the target files of a unit in the target workspace.
    Files { unit: String },
    /// List the target's declared checker identities.
    Checkers,
    /// Build the target and compare it with the recorded baseline; the result is not authoritative.
    Compare { unit: String },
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
    /// Reproduce the baseline and attest whether all verification checks pass.
    Gate { unit: String },
    /// Show the migration status and its reasons for one or all units.
    Status { unit: Option<String> },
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
    #[command(subcommand)]
    Operation(crate::operation::Operation),
    /// Author scenario pools.
    #[command(subcommand)]
    Scenarios(crate::scenarios::Scenarios),
    /// Run a shipped driver for a tool manifest (`["ata", "driver", <name>]`) on stdin/stdout.
    Driver {
        #[command(subcommand)]
        name: crate::driver::Name,
    },
}

fn side_binding(input: &str) -> Result<SideBinding, &'static str> {
    let (tool, side) = input
        .split_once(':')
        .filter(|(tool, side)| !tool.is_empty() && !side.is_empty())
        .ok_or("expected TOOL:SIDE")?;
    Ok(SideBinding {
        tool: tool.into(),
        side: side.into(),
    })
}
