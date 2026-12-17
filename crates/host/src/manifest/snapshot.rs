//! Snapshot capture: the manifest and its bound files as a content-addressed tool snapshot.

use super::*;

impl Manifest {
    /// Capture this manifest and all its bound files as a content-addressed tool snapshot.
    pub(crate) fn capture_snapshot(&self) -> Result<(ToolSnapshot, Vec<StagedObject>), String> {
        self.ensure_current()?;
        let manifest_bytes = json::read(&self.path)?;
        let manifest_digest = digest(&manifest_bytes);
        let mut by_digest: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        by_digest.insert(manifest_digest.clone(), manifest_bytes);

        let mut file_entries = Vec::with_capacity(self.bound_rel_paths.len());
        for rel_path in &self.bound_rel_paths {
            let abs_path = json::manifest_path(&self.directory, rel_path)?;
            if !abs_path.is_file() {
                return Err(format!(
                    "bound file {} is missing or not a regular file",
                    abs_path.display()
                ));
            }
            let bytes = json::read(&abs_path)?;
            let file_digest = digest(&bytes);
            let executable = is_executable(&abs_path);
            by_digest.entry(file_digest.clone()).or_insert(bytes);
            file_entries.push(SnapshotFileEntry {
                path: rel_path.clone(),
                digest: file_digest,
                executable,
            });
        }

        let snapshot = ToolSnapshot {
            schema: TOOL_SNAPSHOT_SCHEMA.to_owned(),
            manifest: manifest_digest,
            files: file_entries,
        };
        let descriptor_text = snapshot.to_canonical();
        let descriptor_digest = digest(&descriptor_text);
        let mut objects: Vec<StagedObject> = by_digest
            .into_iter()
            .map(|(d, b)| StagedObject::bytes(d, b))
            .collect();
        objects.push(StagedObject::text(descriptor_digest, descriptor_text));
        Ok((snapshot, objects))
    }
}

#[cfg(unix)]
pub(super) fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
pub(super) fn is_executable(_path: &Path) -> bool {
    false
}
