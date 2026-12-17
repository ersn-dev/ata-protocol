//! Session and tool-snapshot documents: the persistent configuration and pinned tool manifest.

use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::{canonical, hex, invalid, read, require};
use crate::api::ApiError;
use crate::json::is_digest;
use crate::scenario::is_name;

/// Session document schema id.
pub const SESSION_SCHEMA: &str = "urn:ata-protocol:schema:session:1";

/// Tool snapshot descriptor schema id.
pub const TOOL_SNAPSHOT_SCHEMA: &str = "urn:ata-protocol:schema:tool-snapshot:0";

/// Persistent configuration and project identity.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    /// Session schema id.
    pub schema: String,
    /// Random project id, 32 lowercase hexadecimal digits.
    pub project_id: String,
    /// Installed tool whose manifest serves both sides; mutually exclusive with `manifest`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Project-relative slash path to a tool manifest; mutually exclusive with `tool`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<String>,
    /// Optional source pin restricting the session to one declared source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// One of the target names the tool's manifest declares; a session pins exactly one.
    pub target: String,
    /// Target workspace: a slash-separated directory relative to the project root.
    pub workspace: String,
    /// Whether the tool manifest and its bound files are snapshotted into `.ata/objects`
    /// (`None` in legacy sessions defaults to `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<bool>,
}

impl Session {
    /// Encode as canonical JSON, without a line terminator.
    pub fn to_canonical(&self) -> String {
        canonical(self)
    }

    /// Whether this session runs the tool from a pinned snapshot (defaults to `true` when omitted).
    pub fn is_snapshotted(&self) -> bool {
        self.snapshot.unwrap_or(true)
    }

    /// Human-readable tool reference: the installed tool name or the project-relative manifest path.
    pub fn tool_reference(&self) -> &str {
        self.tool
            .as_deref()
            .or(self.manifest.as_deref())
            .expect("validated session specifies tool or manifest")
    }
}

/// Parameters required to initialize a new persistent session in a store transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConfig {
    /// Installed tool name, mutually exclusive with `manifest`.
    pub tool: Option<String>,
    /// Project-relative slash path to a tool manifest, mutually exclusive with `tool`.
    pub manifest: Option<String>,
    /// Optional source pin.
    pub source: Option<String>,
    /// Resolved target name.
    pub target: String,
    /// Project-relative target workspace directory.
    pub workspace: String,
    /// Whether the tool manifest and bound files are snapshotted.
    pub snapshot: bool,
}

/// One bound file captured in a tool snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotFileEntry {
    /// Manifest-relative portable slash path (may contain leading `..` segments).
    pub path: String,
    /// Content digest (`sha256:`) of the file bytes in `.ata/objects`.
    pub digest: String,
    /// Whether the file had executable permission when snapshotted.
    pub executable: bool,
}

/// Content-addressed snapshot of a tool manifest and its bound files.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSnapshot {
    /// Snapshot descriptor schema id (`urn:ata-protocol:schema:tool-snapshot:0`).
    pub schema: String,
    /// Content digest (`sha256:`) of the raw manifest bytes in `.ata/objects`.
    pub manifest: String,
    /// Every file bound by the manifest, sorted by `path` and deduplicated.
    pub files: Vec<SnapshotFileEntry>,
}

impl ToolSnapshot {
    /// Encode as canonical JSON, without a line terminator.
    pub fn to_canonical(&self) -> String {
        canonical(self)
    }
}

impl FromStr for ToolSnapshot {
    type Err = ApiError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let value: Self = read(text)?;
        require(
            value.schema == TOOL_SNAPSHOT_SCHEMA,
            "unknown tool snapshot schema",
        )?;
        require(is_digest(&value.manifest), "invalid manifest digest")?;
        let mut prev_path: Option<&str> = None;
        for file in &value.files {
            require(
                is_snapshot_rel_path(&file.path),
                "invalid snapshot file relative path",
            )?;
            require(is_digest(&file.digest), "invalid snapshot file digest")?;
            if let Some(prev) = prev_path {
                require(
                    prev < file.path.as_str(),
                    "snapshot files must be sorted and unique by path",
                )?;
            }
            prev_path = Some(&file.path);
        }
        Ok(value)
    }
}

fn is_project_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':', '\0'])
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn is_snapshot_rel_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':', '\0'])
        && path.split('/').all(|part| !matches!(part, "" | "."))
}

impl FromStr for Session {
    type Err = ApiError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let value: Self = read(text)?;
        require(value.schema == SESSION_SCHEMA, "unknown session schema")?;
        require(hex(&value.project_id, 32), "invalid project id")?;
        match (&value.tool, &value.manifest) {
            (Some(tool), None) => require(is_name(tool), "invalid tool name")?,
            (None, Some(manifest)) => require(
                is_project_relative_path(manifest),
                "manifest must be a project-relative slash path",
            )?,
            _ => {
                return Err(invalid(
                    "session must specify exactly one of tool or manifest".into(),
                ));
            }
        }
        if let Some(source) = &value.source {
            require(is_name(source), "invalid source name")?;
        }
        require(is_name(&value.target), "invalid target name")?;
        require(
            !value.workspace.contains(['\\', ':', '\0'])
                && value
                    .workspace
                    .split('/')
                    .all(|part| !matches!(part, "" | "..")),
            "workspace must be a project-relative directory",
        )?;
        Ok(value)
    }
}
