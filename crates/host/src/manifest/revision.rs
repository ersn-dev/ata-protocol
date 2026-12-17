//! Revisions: the digests that bind the original and target sides to their manifest view and bytes.

use super::*;

/// The digest of the manifest view: `json` with `targets` reduced to the `target` entry.
pub(super) fn view_digest(mut json: Json, target: &str) -> Result<String, String> {
    let section = json
        .get_mut("targets")
        .and_then(Json::as_object_mut)
        .and_then(|targets| targets.remove(target))
        .ok_or_else(|| format!("target {target:?} is not declared"))?;
    json["targets"] = json!({ target: section });
    json::json_digest(&json)
}

pub(super) fn byte_digest(path: &Path) -> Result<String, String> {
    if !path.is_file() {
        return Err(format!(
            "bound file {} is missing or not a regular file",
            path.display()
        ));
    }
    json::read(path).map(digest)
}

impl Manifest {
    /// manifest digest or target-side binding enters it, so target edits leave baselines valid.
    pub(crate) fn original_revision(
        &self,
        root: &Path,
        source: &str,
        pool: &[u8],
    ) -> Result<String, String> {
        let driver = self.source_driver(source)?;
        let mut original = BTreeMap::new();
        hash_bindings(&mut original, &self.originals, Some(root), "original.")?;
        for key in &driver.files {
            original.insert(format!("file.{key}"), byte_digest(&self.files[key])?);
        }
        for key in &driver.locks {
            original.insert(format!("lock.{key}"), byte_digest(&self.locks[key])?);
        }
        let mut revision = json!({"format":"point/0", "driver":driver.config_digest, "files":original, "scenario-pool":digest(pool)});
        if driver.command.names_host() {
            // The host runs the original side: its identity is part of the recording.
            revision["host"] = self.host_identity()?;
        }
        json::json_digest(&revision)
    }

    /// The target revision: the manifest view, every visible `files` and `lock_files` entry,
    /// the prepared artifacts and, when the view names the host, the host identity.
    pub(crate) fn target_revision(
        &self,
        workspace: &Path,
        prepared: &PreparedOutput,
    ) -> Result<String, String> {
        let mut bound = BTreeMap::new();
        hash_bindings(&mut bound, &self.files, None, "file.")?;
        hash_bindings(&mut bound, &self.locks, None, "lock.")?;
        let base = canonicalize(workspace)?;
        for key in prepared.artifacts.keys() {
            let path = resolve_prepared_artifact(&base, prepared, key)?;
            bound.insert(format!("prepared.{key}"), byte_digest(&path)?);
        }
        if let Some(key) = &prepared.target_artifact {
            let digest = bound
                .get(&format!("prepared.{key}"))
                .cloned()
                .ok_or_else(|| {
                    format!("prepare target_artifact {key:?} does not name a prepared artifact")
                })?;
            bound.insert("target-artifact".into(), digest);
        }
        if self.host.is_some() {
            bound.insert("host".into(), json::json_digest(&self.host_identity()?)?);
        }
        json::json_digest(
            &json!({"format":"point/0", "manifest":self.view_digest, "bound":bound, "artifact_paths":prepared.artifacts}),
        )
    }

    /// Refuse a change to the manifest view since binding; other targets may change.
    pub(crate) fn ensure_current(&self) -> Result<(), String> {
        let json = json::parse(&json::read(&self.path)?)?;
        validate_plain(&json)?;
        if view_digest(json, &self.target_name).ok().as_ref() != Some(&self.view_digest) {
            return Err("tool manifest changed after binding".into());
        }
        Ok(())
    }
}

pub(super) fn resolve_prepared_artifact(
    base: &Path,
    prepared: &PreparedOutput,
    key: &str,
) -> Result<PathBuf, String> {
    let relative = prepared
        .artifacts
        .get(key)
        .ok_or_else(|| format!("missing prepared artifact {key:?}"))?;
    let path = canonicalize(&base.join(relative))?;
    if !path.starts_with(base) {
        return Err(format!(
            "prepared artifact {key:?} escapes the workspace: {}",
            relative.display()
        ));
    }
    Ok(path)
}

pub(super) fn canonicalize(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize()
        .map_err(|err| format!("{}: {err}", path.display()))
}

pub(super) fn hash_bindings(
    bound: &mut BTreeMap<String, String>,
    files: &Bindings,
    root: Option<&Path>,
    prefix: &str,
) -> Result<(), String> {
    for (key, path) in files {
        let digest = match root {
            Some(root) => byte_digest(&root.join(path)),
            None => byte_digest(path),
        }?;
        bound.insert(format!("{prefix}{key}"), digest);
    }
    Ok(())
}
