//! Roles as the kernel sees them (ADR-018). `plugin-host` implements these traits over
//! JSON-RPC; tests implement them in memory.

use crate::idl::{Idl, Unit};
use crate::trace::Observed;
use crate::value::Value;

/// A role failed (build error, crash, malformed reply, timeout), as opposed to the program
/// under test raising, which is an [`crate::trace::Outcome::Error`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleError {
    /// What went wrong.
    pub message: String,
}

/// A role's negotiated identity and declared verification capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleIdentity {
    /// The installed plugin name.
    pub plugin: String,
    /// The negotiated plugin version.
    pub version: String,
    /// The selected role id.
    pub role: String,
    /// The role's language.
    pub lang: String,
    /// Required check ids; empty for a source role.
    pub checks: Vec<String>,
    /// Supported observation names; empty for a source role.
    pub observes: Vec<String>,
}

/// Whether a plugin name or role id is a valid selector.
pub fn is_selector(name: &str) -> bool {
    !name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\\', ':', '\0'])
}

/// One case sent to a runner: inputs only, never expected results.
#[derive(Debug, Clone)]
pub struct RunCase {
    /// The case id from the trace.
    pub case_id: String,
    /// Positional arguments.
    pub args: Vec<Value>,
}

/// One target check result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// Check id, as declared in the plugin manifest.
    pub id: String,
    /// Whether it passed.
    pub passed: bool,
    /// Why it failed, or other detail.
    pub detail: Option<String>,
}

/// A source role bound to a repository.
pub trait SourceRole {
    /// The selected source role's identity.
    fn identity(&self) -> RoleIdentity;

    /// `source.discover`.
    fn discover(&mut self) -> Result<Idl, RoleError>;
    /// `source.revision` of one unit.
    fn revision(&mut self, unit: String) -> Result<String, RoleError>;
    /// `source.record`: one JSONL trace text per requested unit, in request order.
    fn record(&mut self, units: Vec<String>) -> Result<Vec<String>, RoleError>;
}

/// A target role bound to a repository and a target workspace.
pub trait TargetRole {
    /// The selected target role's identity and required capabilities.
    fn identity(&self) -> RoleIdentity;

    /// Check ids the manifest declares required.
    fn required_checks(&self) -> Vec<String>;
    /// `target.scaffold`: create only missing files and list the unit's files relative to `out`.
    fn scaffold(&mut self, unit: Unit) -> Result<Vec<String>, RoleError>;
    /// `target.revision` of one unit.
    fn revision(&mut self, unit: String) -> Result<String, RoleError>;
    /// `target.prepare`: build, returning the revision built.
    fn prepare(&mut self, unit: String) -> Result<String, RoleError>;
    /// `target.run` at `revision`: [`Observed`] entries in runner order.
    fn run(
        &mut self,
        unit: Unit,
        revision: String,
        observes: Vec<String>,
        cases: Vec<RunCase>,
    ) -> Result<Vec<Observed>, RoleError>;
    /// `target.check` at `revision`.
    fn check(&mut self, unit: String, revision: String) -> Result<Vec<Check>, RoleError>;
}
