use std::{ffi::OsString, num::NonZeroU32, path::PathBuf};

use ata_types::state::RoleBinding;
use clap::{ArgGroup, Parser, Subcommand};

#[derive(Parser)]
#[command(name = "ata", version, about = "Migrate code with verified behavior")]
pub(crate) struct Args {
    /// Repository root.
    #[arg(long, global = true, default_value = ".")]
    pub(crate) repo: PathBuf,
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
        /// Installed source binding (PLUGIN:ROLE).
        #[arg(long, value_parser = role_binding)]
        source: RoleBinding,
        /// Installed target binding (PLUGIN:ROLE).
        #[arg(long, value_parser = role_binding)]
        target: RoleBinding,
        /// Repository-relative target workspace.
        #[arg(long)]
        out: String,
    },
    /// Discover and commit the unit ids.
    Discover,
    /// Record baselines, for all discovered units if none are specified. Replacements and
    /// first publications after recovery are staged as proposals for `decide`.
    Record { units: Vec<String> },
    /// List the port files of a unit in the target workspace.
    Scaffold { unit: String },
    /// Build and compare the port against the recorded baseline.
    Verify { unit: String },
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
    /// Show verification status and its reasons for one or all units.
    Status { unit: Option<String> },
    /// Run an external porting agent and gate one or all discovered units.
    Run {
        unit: Option<String>,
        /// Maximum porting attempts per unit.
        #[arg(long, default_value_t = 3)]
        attempts: usize,
        /// Per-attempt launcher deadline, in seconds.
        #[arg(long, default_value = "300")]
        deadline_s: NonZeroU32,
        /// Launcher executable and arguments (after `--`).
        #[arg(last = true, required = true, num_args = 1.., allow_hyphen_values = true)]
        agent: Vec<OsString>,
    },
}

fn role_binding(input: &str) -> Result<RoleBinding, &'static str> {
    let (plugin, role) = input
        .split_once(':')
        .filter(|(plugin, role)| !plugin.is_empty() && !role.is_empty())
        .ok_or("expected PLUGIN:ROLE")?;
    Ok(RoleBinding {
        plugin: plugin.into(),
        role: role.into(),
    })
}
