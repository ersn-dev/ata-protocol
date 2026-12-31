//! Content binding of a manifest: tool snapshots (every bound file by digest) and the
//! original and target revisions that hash the same bound bytes.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use ata_types::{
    json::{digest, serde_json::json},
    state::{MANIFEST_SNAPSHOT_SCHEMA, SnapshotFileEntry, StagedObject, ToolSnapshot},
};

use crate::{
    folder::{ProjectFile, overlap, place, slash_path},
    json,
    manifest::{Bindings, Manifest, PreparedOutput, overlapping, pairs, prepared_artifact},
};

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
            schema: MANIFEST_SNAPSHOT_SCHEMA.to_owned(),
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

    /// The baseline's original revision: original-side inputs only (tool protocol §5.3). No
    /// manifest digest or target-side binding enters it, so target edits leave baselines valid.
    /// The scenario pool enters only when the source driver declares it, so added inputs leave
    /// earlier records valid.
    pub(crate) fn original_revision(&self, root: &Path, source: &str) -> Result<String, String> {
        let driver = self.source_driver(source)?;
        let mut original = BTreeMap::new();
        for (key, path) in &self.originals {
            let digest = ProjectFile::find(root, path)
                .and_then(|file| file.digest(&self.ignored_names, &[]))
                .map_err(|err| format!("original_files {key:?}: {err}"))?;
            original.insert(format!("original.{key}"), digest);
        }
        self.bind_shared(&mut original, root)?;
        for key in &driver.files {
            original.insert(format!("file.{key}"), byte_digest(&self.files[key])?);
        }
        for key in &driver.locks {
            original.insert(format!("lock.{key}"), byte_digest(&self.locks[key])?);
        }
        let mut revision =
            json!({"format":"point/0", "driver":driver.config_digest, "files":original});
        if !self.ignored_names.is_empty() {
            revision["ignored_names"] = json!(self.ignored_names);
        }
        let prerequisites = &self.source_prerequisites[source];
        if let Some(declared) = &prerequisites.declared
            && !prerequisites.is_empty()
        {
            // Declared prerequisites bind the baseline; their resolved paths never do.
            revision["required_commands"] = declared.clone();
        }
        if driver.command.names_host() {
            // The host runs the original side: its identity is part of the recording.
            revision["host"] = self.host_identity()?;
        }
        json::json_digest(&revision)
    }

    /// The target revision: the manifest view, every visible `files`, `lock_files` and
    /// `shared_files` entry, the prepared artifacts and, when the view names the host, the host
    /// identity.
    pub(crate) fn target_revision(
        &self,
        root: &Path,
        workspace: &Path,
        prepared: &PreparedOutput,
    ) -> Result<String, String> {
        let mut bound = BTreeMap::new();
        hash_bindings(&mut bound, &self.files, "file.")?;
        hash_bindings(&mut bound, &self.locks, "lock.")?;
        self.bind_shared(&mut bound, root)?;
        for key in prepared.artifacts.keys() {
            let digest = self.artifact_digest(root, workspace, prepared, key)?;
            bound.insert(format!("prepared.{key}"), digest);
        }
        if let Some(key) = &prepared.target_artifact {
            if prepared_artifact(root, workspace, prepared, key)?.is_folder {
                return Err(format!(
                    "prepare target_artifact {key:?} is a folder; it must be a file"
                ));
            }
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

    /// Refuse project files that would hand original files to the target, or that share a
    /// place with its workspace (tool protocol §2.1). Links are followed, so none can hide it.
    pub(crate) fn check_project_files(&self, root: &Path, workspace: &Path) -> Result<(), String> {
        let root = crate::manifest::canonicalize(root)
            .unwrap_or_else(|_| std::path::absolute(root).unwrap_or_else(|_| root.to_owned()));
        let places = |files: &Bindings| -> BTreeMap<String, (PathBuf, PathBuf)> {
            let entries = files.iter();
            entries
                .map(|(key, path)| (key.clone(), (path.clone(), place(&root.join(path)))))
                .collect()
        };
        let (originals, shared) = (places(&self.originals), places(&self.shared));
        for ((key, (path, place)), (other, (original, original_place))) in
            pairs(&shared, &originals)
        {
            if overlap(place, original_place) {
                return Err(overlapping(key, path, other, original));
            }
        }
        let workspace = place(workspace);
        for (member, files) in [("original_files", &originals), ("shared_files", &shared)] {
            for (key, (path, place)) in files {
                if overlap(place, &workspace) {
                    return Err(format!(
                        "{member} {key:?} ({}) overlaps the target workspace; name a path outside it",
                        slash_path(path),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Where the original files are. No link in what the target receives may lead there.
    pub(crate) fn original_places(&self, root: &Path) -> Vec<PathBuf> {
        let root = crate::manifest::canonicalize(root)
            .unwrap_or_else(|_| std::path::absolute(root).unwrap_or_else(|_| root.to_owned()));
        let paths = self.originals.values();
        paths.map(|path| place(&root.join(path))).collect()
    }

    fn bind_shared(&self, bound: &mut BTreeMap<String, String>, root: &Path) -> Result<(), String> {
        for key in self.shared.keys() {
            bound.insert(format!("shared.{key}"), self.shared_digest(root, key)?);
        }
        Ok(())
    }

    pub(crate) fn shared_digest(&self, root: &Path, key: &str) -> Result<String, String> {
        let path = self
            .shared
            .get(key)
            .ok_or_else(|| format!("unknown shared_files key {key:?}"))?;
        ProjectFile::find(root, path)
            .and_then(|file| file.digest(&self.ignored_names, &self.original_places(root)))
            .map_err(|err| format!("shared_files {key:?}: {err}"))
    }

    pub(crate) fn artifact_digest(
        &self,
        root: &Path,
        workspace: &Path,
        prepared: &PreparedOutput,
        key: &str,
    ) -> Result<String, String> {
        prepared_artifact(root, workspace, prepared, key)?
            .digest(&self.ignored_names, &self.original_places(root))
            .map_err(|err| format!("prepared artifact {key:?}: {err}"))
    }
}

pub(crate) fn byte_digest(path: &Path) -> Result<String, String> {
    if !path.is_file() {
        return Err(format!(
            "bound file {} is missing or not a regular file",
            path.display()
        ));
    }
    json::read(path).map(digest)
}

fn hash_bindings(
    bound: &mut BTreeMap<String, String>,
    files: &Bindings,
    prefix: &str,
) -> Result<(), String> {
    for (key, path) in files {
        bound.insert(format!("{prefix}{key}"), byte_digest(path)?);
    }
    Ok(())
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {

    use ata_types::json::serde_json::{Value, json};

    use crate::{
        MANIFEST_FILE, Tool, json, manifest::tests::inc_fixture, manifest::tests::inc_fixture_for,
    };

    #[test]
    fn editing_another_target_leaves_the_view_and_target_revision_unchanged() {
        use super::PreparedOutput;

        let other = |manifest: &mut Value| {
            let mut other = manifest["targets"]["target"].clone();
            other["files"] = json!({"other-impl": "other.py"});
            manifest["targets"]["other"] = other;
        };
        let (temp, tool) = inc_fixture_for(Some("target"), other);
        let tool = tool.unwrap();
        std::fs::write(temp.path().join("operation.py"), "").unwrap();
        let workspace = temp.path().join("migrated");
        std::fs::create_dir(&workspace).unwrap();
        let prepared = PreparedOutput {
            artifacts: Default::default(),
            target_artifact: None,
        };
        let revision = || {
            tool.0
                .target_revision(temp.path(), &workspace, &prepared)
                .unwrap()
        };
        let (view, before) = (tool.0.view_digest.clone(), revision());
        assert!(!tool.0.files.contains_key("other-impl"));

        let path = temp.path().join(MANIFEST_FILE);
        let mut manifest = json::parse(&std::fs::read(&path).unwrap()).unwrap();
        manifest["targets"]["other"]["driver"]["slots"]["import_root"] = json!("elsewhere");
        manifest["targets"]["third"] = json!({"broken": true});
        std::fs::write(&path, manifest.to_string()).unwrap();
        tool.0.ensure_current().unwrap();
        assert_eq!(revision(), before);
        let reloaded = Tool::load(path.clone(), "inc-fixture".into(), Some("target")).unwrap();
        assert_eq!(reloaded.0.view_digest, view);

        // The selected target's own section is part of the view.
        manifest["targets"]["target"]["driver"]["slots"]["import_root"] = json!("elsewhere");
        std::fs::write(&path, manifest.to_string()).unwrap();
        assert!(tool.0.ensure_current().is_err());
        let reloaded = Tool::load(path, "inc-fixture".into(), Some("target")).unwrap();
        assert_ne!(reloaded.0.view_digest, view);
    }

    #[test]
    fn baseline_binds_original_lock_inputs_but_no_target_side_binding() {
        use ata_types::json::serde_json::Value;

        let original_lock = |manifest: &mut Value| {
            manifest["sources"]["original"]["driver"]["inputs"] = json!({"lock_files": ["deps"]});
        };
        let (temp, tool) = inc_fixture(original_lock);
        let tool = tool.unwrap();
        let root = temp.path().canonicalize().unwrap();
        let bindings = tool
            .0
            .driver_bindings(tool.0.source_driver("original").unwrap(), &root, None)
            .unwrap();
        assert_eq!(
            bindings["lock_files"],
            json!({"deps": temp.path().join("deps.lock")})
        );
        let recorded = tool.0.original_revision(&root, "original").unwrap();

        // Target configuration, target inputs and target-only files change the manifest, not the baseline.
        let (target_temp, target_edited) = inc_fixture(|manifest| {
            original_lock(manifest);
            manifest["files"]["target-impl"] = json!("target.py");
            let target = &mut manifest["targets"]["target"]["driver"];
            target["slots"]["import_root"] = json!("other");
            target["files"] = json!(["driver", "codec", "target-impl"]);
            target["inputs"] = json!({"lock_files": ["deps"]});
        });
        let target_edited = target_edited.unwrap();
        assert_ne!(target_edited.0.view_digest, tool.0.view_digest);
        let target_root = target_temp.path().canonicalize().unwrap();
        assert_eq!(
            target_edited
                .0
                .original_revision(&target_root, "original")
                .unwrap(),
            recorded
        );

        // The original's dependency lock is a recording input: changing it invalidates the baseline.
        std::fs::write(temp.path().join("deps.lock"), "upgraded").unwrap();
        assert_ne!(
            tool.0.original_revision(&root, "original").unwrap(),
            recorded
        );
    }

    #[test]
    fn prepare_target_artifact_is_validated_and_bound_in_target_revision() {
        use std::fs;

        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("migrated");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("a.bin"), b"artifact-a").unwrap();
        fs::write(workspace.join("b.bin"), b"artifact-b").unwrap();

        let path = temp.path().join(MANIFEST_FILE);
        let mut manifest = json!({
            "schema": "urn:ata-protocol:schema:manifest:0",
            "name": "calc",
            "version": "0.1.0",
            "operations": {
                "discover": {"mode": "own", "command": ["python3", "discover.py"]}
            },
            "sources": {
                "python": {
                    "driver": {
                        "name": "python-function",
                        "version": "0.1.0",
                        "execution": "batch",
                        "command": ["python3", {"file": "python-function"}],
                        "files": ["python-function", "default-codec"],
                        "slots": {
                            "module": "calc",
                            "import_root": "src",
                            "observations": ["result", "args_after", "stdout", "x-kwargs-after"]
                        },
                        "env": {"PYTHONHASHSEED": "0", "PYTHONDONTWRITEBYTECODE": "1"}
                    }
                }
            },
            "targets": {
                "python": {
                    "prepare": {"mode": "own", "command": ["python3", "prepare.py"]},
                    "driver": {
                        "name": "python-function",
                        "version": "0.1.0",
                        "execution": "batch",
                        "command": ["python3", {"file": "python-function"}],
                        "files": ["python-function", "default-codec"],
                        "slots": {
                            "module": "calc",
                            "import_root": "calc",
                            "observations": ["result", "args_after", "stdout", "x-kwargs-after"]
                        },
                        "env": {"PYTHONHASHSEED": "0", "PYTHONDONTWRITEBYTECODE": "1"}
                    },
                    "files": {"prepare": "prepare.py"}
                }
            },
            "files": {
                "discover": "discover.py",
                "python-function": "vendor/python-function/driver.py",
                "default-codec": "vendor/python-function/codecs/default.py",
                "calc-pool": "pools/calc.jsonl",
                "calc-extra-pool": "pools/calc-extra.jsonl"
            },
            "original_files": {"calc": "src/calc.py"},
            "scenario_pools": {"calc": "calc-pool", "calc-extra": "calc-extra-pool"}
        });
        manifest["files"]["prep"] = json!("prep.py");
        manifest["targets"]["python"]["prepare"]["command"] = json!(["python3", "prep.py"]);
        // The section's own prepare script is replaced by the top-level stub.
        manifest["targets"]["python"]
            .as_object_mut()
            .unwrap()
            .remove("files");
        for relative in manifest["files"].as_object().unwrap().values() {
            let rel = relative.as_str().unwrap();
            if !rel.starts_with("..") {
                let file = temp.path().join(rel);
                if let Some(parent) = file.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                fs::write(&file, b"stub").unwrap();
            }
        }
        manifest["files"]
            .as_object_mut()
            .unwrap()
            .retain(|_, v| !v.as_str().unwrap().starts_with(".."));
        // Point the drivers at the local stub file so target_revision can hash every bound file.
        manifest["sources"]["python"]["driver"]["files"] = json!(["prep"]);
        manifest["sources"]["python"]["driver"]["command"] = json!(["python3", "prep.py"]);
        manifest["targets"]["python"]["driver"]["files"] = json!(["prep"]);
        manifest["targets"]["python"]["driver"]["command"] = json!(["python3", "prep.py"]);
        manifest["targets"]["python"]["driver"]["slots"] = json!({"observations": ["result"]});
        manifest["sources"]["python"]["driver"]["slots"] = json!({"observations": ["result"]});
        fs::write(&path, manifest.to_string()).unwrap();

        let prep = temp.path().join("prep.py");
        let run_prepare = |reply: &str| {
            fs::write(
                &prep,
                format!("import sys; sys.stdin.read(); print({reply:?})\n"),
            )
            .unwrap();
            let tool = Tool::load(path.clone(), "calc".into(), None).unwrap();
            tool.0
                .prepare(&json!({}), "calc", &Default::default())
                .map(|prepared| {
                    let rev = tool
                        .0
                        .target_revision(temp.path(), &workspace, &prepared)
                        .unwrap();
                    (prepared.target_artifact, rev)
                })
        };

        let (none_artifact, rev_none) =
            run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin","b":"b.bin"}}}"#).unwrap();
        assert_eq!(none_artifact, None);

        let (artifact_a, rev_a) =
            run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin","b":"b.bin"},"target_artifact":"a"}}"#)
                .unwrap();
        assert_eq!(artifact_a.as_deref(), Some("a"));

        let (artifact_b, rev_b) =
            run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin","b":"b.bin"},"target_artifact":"b"}}"#)
                .unwrap();
        assert_eq!(artifact_b.as_deref(), Some("b"));

        // Designating target_artifact binds `target-artifact` into the target revision.
        assert_ne!(rev_none, rev_a);
        assert_ne!(rev_a, rev_b);

        // An interpreted target executed in place binds no prepared artifact.
        let (no_artifact, rev_empty) = run_prepare(r#"{"ok":{"artifacts":{}}}"#).unwrap();
        assert_eq!(no_artifact, None);
        assert_ne!(rev_empty, rev_none);

        // Unknown or invalid target_artifact designations are refused.
        assert!(
            run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin"},"target_artifact":"missing"}}"#)
                .unwrap_err()
                .contains("does not name a prepared artifact")
        );
        assert!(
            run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin"},"target_artifact":"BAD NAME"}}"#)
                .unwrap_err()
                .contains("invalid prepare target_artifact name")
        );
    }

    #[test]
    fn target_source_compare_settings_are_parsed_validated_and_bound_to_target_only() {
        use super::PreparedOutput;
        use ata_types::contract::CompareSettings;
        use ata_types::sides::TargetSide;

        // Default: no compare member means None.
        let (_temp, tool) = inc_fixture(|_| ());
        let tool = tool.unwrap();
        assert_eq!(tool.source_names(), vec!["original".to_owned()]);
        assert_eq!(tool.compare_for("original"), None);

        // Valid compare with error_native omitted (defaults to true) and x- extension.
        let (temp, tool) = inc_fixture(|manifest| {
            manifest["targets"]["target"]["sources"] = json!({
                "original": {
                    "compare": {
                        "key_order": false,
                        "messages": false,
                        "x-note": "relaxed"
                    }
                }
            });
        });
        let tool = tool.unwrap();
        let expected = CompareSettings {
            key_order: false,
            messages: false,
            error_native: true,
        };
        assert_eq!(tool.compare_for("original"), Some(expected));
        let session = crate::ToolSession {
            root: temp.path().to_owned(),
            workspace: temp.path().join("migrated"),
            target: "target".into(),
            source: None,
        };
        assert_eq!(
            tool.target(session).default_compare("original"),
            Some(expected)
        );

        // Invalid compare members are rejected.
        for (bad, expected_err) in [
            (json!("not-an-object"), "compare must be an object"),
            (json!({"key_order": true}), "messages must be a boolean"),
            (json!({"messages": true}), "key_order must be a boolean"),
            (
                json!({"key_order": true, "messages": false, "error_native": "no"}),
                "error_native must be a boolean",
            ),
            (
                json!({"key_order": true, "messages": false, "unknown": true}),
                "unexpected member \"unknown\"",
            ),
        ] {
            let (_temp, tool) = inc_fixture(|manifest| {
                manifest["targets"]["target"]["sources"] = json!({
                    "original": { "compare": bad }
                });
            });
            let err = tool.err().expect("invalid compare rejected");
            assert!(err.contains(expected_err), "{err}");
        }

        // Changing compare changes view_digest and target_revision, while original_revision stays unchanged.
        let (temp_a, tool_a) = inc_fixture(|manifest| {
            manifest["targets"]["target"]["sources"] = json!({
                "original": {
                    "compare": { "key_order": true, "messages": true, "error_native": true }
                }
            });
        });
        let tool_a = tool_a.unwrap();
        std::fs::write(temp_a.path().join("operation.py"), "").unwrap();
        let workspace_a = temp_a.path().join("migrated");
        std::fs::create_dir(&workspace_a).unwrap();
        let prepared = PreparedOutput {
            artifacts: Default::default(),
            target_artifact: None,
        };
        let root_a = temp_a.path().canonicalize().unwrap();
        let orig_a = tool_a.0.original_revision(&root_a, "original").unwrap();
        let tgt_a = tool_a
            .0
            .target_revision(&root_a, &workspace_a, &prepared)
            .unwrap();

        let (temp_b, tool_b) = inc_fixture(|manifest| {
            manifest["targets"]["target"]["sources"] = json!({
                "original": {
                    "compare": { "key_order": true, "messages": false, "error_native": false }
                }
            });
        });
        let tool_b = tool_b.unwrap();
        std::fs::write(temp_b.path().join("operation.py"), "").unwrap();
        let workspace_b = temp_b.path().join("migrated");
        std::fs::create_dir(&workspace_b).unwrap();
        let root_b = temp_b.path().canonicalize().unwrap();
        let orig_b = tool_b.0.original_revision(&root_b, "original").unwrap();
        let tgt_b = tool_b
            .0
            .target_revision(&root_b, &workspace_b, &prepared)
            .unwrap();

        assert_ne!(tool_a.0.view_digest, tool_b.0.view_digest);
        assert_ne!(tgt_a, tgt_b);
        assert_eq!(orig_a, orig_b);
    }

    #[test]
    fn check_project_files_refuses_overlap_with_relative_root_when_missing() {
        let (_temp, tool) = inc_fixture(|manifest| {
            manifest["original_files"] = json!({"old": "nonexistent-ws/missing.py"});
        });
        let tool = tool.unwrap();
        let workspace = std::env::current_dir()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join("nonexistent-ws");
        let err = tool
            .0
            .check_project_files(std::path::Path::new("."), &workspace)
            .unwrap_err();
        assert!(err.contains("overlaps the target workspace"), "{err}");
    }
}
