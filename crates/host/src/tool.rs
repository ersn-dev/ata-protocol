//! A loaded tool manifest and the session it binds to: loaders and manifest accessors.

use std::{path::PathBuf, sync::Arc};

use ata_types::{
    contract::{CompareSettings, Rule},
    json::serde_json::{self, Value as Json},
    policy::{ToolCheckerSpec, ToolPolicyDefaults},
    sides::SideError,
    state::{StagedObject, ToolSnapshot},
};

use crate::{ToolOriginal, ToolTarget, failure, manifest::Manifest};

/// A validated tool manifest, ready to bind to session sides.
pub struct Tool(pub(crate) Arc<Manifest>);

/// Session information provided to tool operations.
#[derive(Clone)]
pub struct ToolSession {
    /// Absolute project path.
    pub root: PathBuf,
    /// Absolute target workspace path.
    pub workspace: PathBuf,
    /// The session's target name, pinned at `init`; one the manifest declares.
    pub target: String,
}

impl Tool {
    /// Read a manifest at an installed path, validate its name and resolve its target: `None`
    /// selects the only declared target; a named target must be declared and accept at least
    /// one declared source. ATA never interprets source or target names.
    pub fn load(path: PathBuf, name: String, target: Option<&str>) -> Result<Self, SideError> {
        let path = std::path::absolute(path).map_err(|err| failure(err.to_string()))?;
        let manifest = Manifest::read(path.clone(), Some(&name), target)
            .map_err(|err| failure(format!("{}: {err}", path.display())))?;
        Ok(Self(Arc::new(manifest)))
    }

    /// Read a manifest at an explicit path (`--manifest`), accepting its declared `name` without
    /// matching an installed directory name.
    pub fn load_manifest(path: PathBuf, target: Option<&str>) -> Result<Self, SideError> {
        let path = std::path::absolute(path).map_err(|err| failure(err.to_string()))?;
        let manifest = Manifest::read(path.clone(), None, target)
            .map_err(|err| failure(format!("{}: {err}", path.display())))?;
        Ok(Self(Arc::new(manifest)))
    }

    /// The manifest's declared tool name.
    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// All source names declared in the manifest, in sorted order.
    pub fn source_names(&self) -> Vec<String> {
        self.0.sources.keys().cloned().collect()
    }

    /// Whether the manifest declares the given source name.
    pub fn has_source(&self, source: &str) -> bool {
        self.0.sources.contains_key(source)
    }

    /// Whether the resolved target accepts the given source name.
    pub fn accepts_source(&self, source: &str) -> bool {
        self.0.accepted_sources.contains_key(source)
    }

    /// The resolved target name.
    pub fn target_name(&self) -> &str {
        &self.0.target_name
    }

    /// Optional comparison settings declared for the given source × resolved target combination.
    pub fn compare_for(&self, source: &str) -> Option<CompareSettings> {
        self.0
            .accepted_sources
            .get(source)
            .and_then(|combo| combo.compare)
    }

    /// Tool-level `may-differ` rules declared for the given source × resolved target combination.
    pub fn may_differ_for(&self, source: &str) -> Vec<Rule> {
        self.0
            .accepted_sources
            .get(source)
            .map(|combo| combo.may_differ.clone())
            .unwrap_or_default()
    }

    /// Effective tool-level policy defaults for the given source × resolved target combination
    /// (combination overrides target field-by-field).
    pub fn policy_for(&self, source: &str) -> Option<ToolPolicyDefaults> {
        self.0.policy_for(source)
    }

    /// Target-level policy defaults declared on the resolved target, if any.
    pub fn target_policy(&self) -> Option<ToolPolicyDefaults> {
        self.0
            .target_policy
            .as_ref()
            .filter(|p| !p.is_empty())
            .cloned()
    }

    /// Resolved checker specifications declared on the resolved target.
    pub fn checker_specs(&self) -> Result<Vec<ToolCheckerSpec>, SideError> {
        self.0.checker_specs().map_err(failure)
    }

    /// Capture the manifest and all its bound files as a content-addressed tool snapshot.
    pub fn capture_snapshot(&self) -> Result<(ToolSnapshot, Vec<StagedObject>), SideError> {
        self.0.capture_snapshot().map_err(failure)
    }

    /// Project-relative paths declared under `original_files` in the manifest.
    pub fn original_file_paths(&self) -> Vec<(String, PathBuf)> {
        self.0.original_file_paths()
    }

    /// Bind the manifest's source driver to the session as the original side.
    pub fn original(&self, session: ToolSession) -> ToolOriginal {
        ToolOriginal {
            manifest: Arc::clone(&self.0),
            session,
        }
    }

    /// Bind the resolved target section's driver, `prepare` and checkers to the session.
    pub fn target(&self, session: ToolSession) -> ToolTarget {
        ToolTarget {
            manifest: Arc::clone(&self.0),
            session,
            prepared: None,
            reuse_prepared: false,
        }
    }

    /// Run the optional `context` operation against the ATA envelope and return only
    /// the tool's stamped contribution. A configured operation failure is not optional.
    pub fn context(
        &self,
        session: ToolSession,
        unit: String,
        envelope: Json,
    ) -> Result<Option<Json>, SideError> {
        self.0
            .context(&session, unit, envelope)
            .map_err(|err| failure(format!("tool context: {err}")))
    }
}

impl ToolSession {
    pub(crate) fn operation_input(&self) -> Result<Json, String> {
        Ok(
            serde_json::json!({"root":self.root.to_str().ok_or("session root must be UTF-8")?,
            "workspace":self.workspace.to_str().ok_or("session workspace must be UTF-8")?,
            "target":self.target}),
        )
    }
}
