use std::{ffi::OsString, path::PathBuf};

use ata_types::state::{Action, RoleBinding};
use clap::{ArgGroup, Parser, Subcommand, ValueEnum};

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
    /// Discover and commit the source interfaces.
    Discover,
    /// Record baselines, for all discovered units if none are specified.
    Record { units: Vec<String> },
    /// Scaffold a port in the target workspace.
    Scaffold { unit: String },
    /// Build and compare the port against the recorded baseline.
    Verify { unit: String },
    /// Propose accepting a difference or replacing a baseline.
    Propose {
        unit: String,
        #[arg(long, value_enum)]
        action: ProposalAction,
        /// Case to accept; absent for re-record.
        #[arg(long)]
        case_id: Option<String>,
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
        /// Agent executable and arguments (after `--`).
        #[arg(last = true, required = true, num_args = 1.., allow_hyphen_values = true)]
        agent: Vec<OsString>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum ProposalAction {
    Accept,
    ReRecord,
}

impl From<ProposalAction> for Action {
    fn from(action: ProposalAction) -> Self {
        match action {
            ProposalAction::Accept => Self::Accept,
            ProposalAction::ReRecord => Self::ReRecord,
        }
    }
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
