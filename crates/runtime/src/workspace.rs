//! Target workspace resolution and gate isolation: `--env local` temp-dir staging,
//! `--env separate` without original sources, and the copy scan run before each gate.

use std::{
    env, fs, io,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use ata_host::copy_scan;
use ata_kernel::Kernel;
use ata_kernel::compare::BuiltinComparator;
use ata_types::{
    api::{
        ApiError, CopyScanReport, CopyScanStatus, ErrorCode, ExecutionIsolation, GateEnvironment,
        GateOptions, GateResponse, IsolationMethod,
    },
    policy::VerificationMode,
    sides::TargetSide,
    state::Store,
};

use crate::{Runtime, open::NoOriginalSide, storage_failure, store_for, tool_session};

pub(super) fn resolve(root: &Path, workspace: &str, code: ErrorCode) -> Result<PathBuf, ApiError> {
    resolve_workspace(root, workspace).map_err(|message| ApiError { code, message })
}

fn resolve_workspace(root: &Path, workspace: &str) -> Result<PathBuf, String> {
    if workspace.contains(['\\', ':', '\0'])
        || workspace.split('/').any(|part| matches!(part, "" | ".."))
    {
        return Err("workspace must be a project-relative directory".into());
    }
    let path = root.join(workspace);
    let state = root.join(".ata");
    let boundary = || "workspace must be inside the project and outside .ata".to_owned();
    if path.starts_with(&state) {
        return Err(boundary());
    }
    let state = match fs::canonicalize(&state) {
        Ok(resolved) => resolved,
        Err(err) if err.kind() == io::ErrorKind::NotFound => match fs::symlink_metadata(&state) {
            Err(missing) if missing.kind() == io::ErrorKind::NotFound => state,
            _ => return Err(format!("cannot resolve .ata: {err}")),
        },
        Err(err) => return Err(format!("cannot resolve .ata: {err}")),
    };

    // The target may create the workspace. Resolve its longest existing ancestor, but
    // don't mistake a broken symlink for a non-existent component the target can create.
    let mut ancestor = path.as_path();
    let resolved = loop {
        match fs::canonicalize(ancestor) {
            Ok(resolved) => break resolved,
            Err(err) if err.kind() == io::ErrorKind::NotFound && ancestor != root => {
                match fs::symlink_metadata(ancestor) {
                    Err(missing) if missing.kind() == io::ErrorKind::NotFound => {
                        ancestor = ancestor
                            .parent()
                            .expect("the workspace is below the project");
                    }
                    _ => {
                        return Err(format!(
                            "cannot resolve workspace ancestor {ancestor:?}: {err}"
                        ));
                    }
                }
            }
            Err(err) => {
                return Err(format!(
                    "cannot resolve workspace ancestor {ancestor:?}: {err}"
                ));
            }
        }
    };
    if !resolved.is_dir() {
        return Err(format!(
            "workspace ancestor {ancestor:?} is not a directory"
        ));
    }
    let suffix = path
        .strip_prefix(ancestor)
        .expect("the workspace contains its ancestor");
    let workspace = if suffix.as_os_str().is_empty() {
        resolved
    } else {
        resolved.join(suffix)
    };
    if !workspace.starts_with(root) || workspace == root || workspace.starts_with(&state) {
        return Err(boundary());
    }
    Ok(workspace)
}

impl Runtime {
    /// Run the verification gate with explicit environment isolation and verification mode
    /// (`default` or `strict`).
    pub fn gate_with_env_and_mode(
        &mut self,
        unit: String,
        env: GateEnvironment,
        mode: VerificationMode,
    ) -> Result<GateResponse, ApiError> {
        self.kernel.preflight_gate(&unit, self.agent_channel)?;
        let original_files = self.tool.original_file_paths();
        match env {
            GateEnvironment::Local => {
                let staged = StagedWorkspace::create(
                    &self.root,
                    &self.workspace,
                    &self.session.workspace,
                    &original_files,
                )?;
                let original_absent_checked = !original_files.is_empty()
                    && original_files
                        .iter()
                        .all(|(_, rel)| !path_present(&staged.root.join(rel)));
                let store = store_for(self.root.clone(), &self.config);
                let original_side = self.tool.original(tool_session(
                    &self.root,
                    &self.workspace,
                    self.tool.target_name(),
                ));
                let mut target_side = self.tool.target(tool_session(
                    &staged.root,
                    &staged.workspace,
                    self.tool.target_name(),
                ));
                let scan =
                    self.local_copy_scan(&unit, &original_files, &staged, &mut target_side)?;
                let mut staged_kernel = Kernel::new(
                    Box::new(original_side),
                    Box::new(target_side),
                    Box::new(BuiltinComparator),
                    Box::new(store),
                    Box::new(|| jiff::Timestamp::now().to_string()),
                );
                if self.agent_channel {
                    staged_kernel.restrict_to_agent();
                }
                staged_kernel.gate_with_options(
                    unit,
                    GateOptions {
                        env: GateEnvironment::Local,
                        mode,
                        isolation: ExecutionIsolation {
                            method: IsolationMethod::TempDir,
                            original_absent_checked,
                        },
                        original_present_paths: Vec::new(),
                        copy_scan: Some(scan),
                    },
                )
            }
            GateEnvironment::Separate => {
                let mut original_present_paths = Vec::new();
                for (_, rel) in &original_files {
                    if path_present(&self.root.join(rel)) {
                        original_present_paths.push(portable_slash_path(rel));
                    }
                }
                original_present_paths.sort();
                original_present_paths.dedup();
                let original_absent_checked =
                    !original_files.is_empty() && original_present_paths.is_empty();
                let mut target_side = self.tool.target(tool_session(
                    &self.root,
                    &self.workspace,
                    self.tool.target_name(),
                ));
                let scan = self.separate_copy_scan(&unit, &original_files, &mut target_side)?;
                let store = store_for(self.root.clone(), &self.config);
                let target_id = target_side.identity();
                let mut separate_kernel = Kernel::new(
                    Box::new(NoOriginalSide {
                        tool: target_id.tool,
                        version: target_id.version,
                    }),
                    Box::new(target_side),
                    Box::new(BuiltinComparator),
                    Box::new(store),
                    Box::new(|| jiff::Timestamp::now().to_string()),
                );
                if self.agent_channel {
                    separate_kernel.restrict_to_agent();
                }
                separate_kernel.gate_with_options(
                    unit,
                    GateOptions {
                        env: GateEnvironment::Separate,
                        mode,
                        isolation: ExecutionIsolation {
                            method: IsolationMethod::Separate,
                            original_absent_checked,
                        },
                        original_present_paths,
                        copy_scan: Some(scan),
                    },
                )
            }
        }
    }

    /// Resolve effective copy-scan configuration: approved `policy:1` > tool defaults > built-in default.
    fn resolve_copy_scan_config(&mut self, unit: &str) -> Result<(bool, Vec<String>), ApiError> {
        let policy = self.kernel.active_policy(unit)?;
        if let Some(cs) = policy.copy_scan {
            return Ok((true, cs.ignore));
        }
        let tool_policy = match self.kernel.unit_source(unit)? {
            Some(source) => self.tool.policy_for(&source),
            None => self.tool.target_policy(),
        };
        if let Some(tp) = tool_policy {
            return Ok((tp.copy_scan_enabled(), tp.copy_scan_ignore().to_vec()));
        }
        Ok((true, Vec::new()))
    }

    /// Copy scan for `--env local`: fingerprints are computed from the original files on disk
    /// and the staged target workspace (after its `prepare` step) is scanned.
    fn local_copy_scan(
        &mut self,
        unit: &str,
        original_files: &[(String, PathBuf)],
        staged: &StagedWorkspace,
        target: &mut ata_host::ToolTarget,
    ) -> Result<CopyScanReport, ApiError> {
        let (enabled, ignore) = self.resolve_copy_scan_config(unit)?;
        if !enabled {
            return Ok(CopyScanReport {
                status: CopyScanStatus::NotRun,
                fingerprints_digest: None,
                reason: Some("copy scan disabled by tool defaults".into()),
                matches: Vec::new(),
                too_small_files: Vec::new(),
            });
        }
        let ignored_names = self.tool.ignored_names();
        let built = copy_scan::build_fingerprints(&self.root, original_files, &ignored_names);
        let Some((index, _object)) = built.map_err(storage_failure)? else {
            return Ok(copy_scan::not_applicable_no_originals());
        };
        // The digest is published only when a trusted `reproduce` event stored this index.
        let stored = self
            .kernel
            .latest_reproduce(unit)?
            .and_then(|event| event.fingerprints_digest)
            .is_some_and(|digest| digest == index.digest());
        let mut report = self.scan_with(unit, &index, &staged.workspace, &ignore, target)?;
        if !stored {
            report.fingerprints_digest = None;
        }
        Ok(report)
    }

    /// Copy scan for `--env separate`: the fingerprint index comes from the trusted `reproduce`
    /// event, so no original source file is needed on disk.
    fn separate_copy_scan(
        &mut self,
        unit: &str,
        original_files: &[(String, PathBuf)],
        target: &mut ata_host::ToolTarget,
    ) -> Result<CopyScanReport, ApiError> {
        let (enabled, ignore) = self.resolve_copy_scan_config(unit)?;
        if !enabled {
            return Ok(CopyScanReport {
                status: CopyScanStatus::NotRun,
                fingerprints_digest: None,
                reason: Some("copy scan disabled by tool defaults".into()),
                matches: Vec::new(),
                too_small_files: Vec::new(),
            });
        }
        if original_files.is_empty() {
            return Ok(copy_scan::not_applicable_no_originals());
        }
        let Some(digest) = self
            .kernel
            .latest_reproduce(unit)?
            .and_then(|event| event.fingerprints_digest)
        else {
            return Ok(CopyScanReport {
                status: CopyScanStatus::NotRun,
                fingerprints_digest: None,
                reason: Some("no trusted reproduce event carries copy-scan fingerprints".into()),
                matches: Vec::new(),
                too_small_files: Vec::new(),
            });
        };
        let text = store_for(self.root.clone(), &self.config)
            .lock()?
            .object(digest.clone())?
            .ok_or_else(|| ApiError {
                code: ErrorCode::InvalidStateFile,
                message: format!("copy-scan fingerprints {digest} are missing from .ata/objects"),
            })?;
        let index = copy_scan::FingerprintIndex::parse(&text).map_err(|message| ApiError {
            code: ErrorCode::InvalidStateFile,
            message: format!("copy-scan fingerprints {digest}: {message}"),
        })?;
        let workspace = self.workspace.clone();
        self.scan_with(unit, &index, &workspace, &ignore, target)
    }

    /// Run the target's `prepare` once so build outputs exist for scanning and the subsequent
    /// kernel gate reuses that prepared result. A failing `prepare` leaves the scan `not-run`;
    /// the gate itself reports the failure.
    fn scan_with(
        &mut self,
        unit: &str,
        index: &copy_scan::FingerprintIndex,
        workspace: &Path,
        ignore: &[String],
        target: &mut ata_host::ToolTarget,
    ) -> Result<CopyScanReport, ApiError> {
        let artifacts = match target.prepare_once_for_gate(unit.to_owned()) {
            Ok(paths) => paths,
            Err(err) => {
                return Ok(CopyScanReport {
                    status: CopyScanStatus::NotRun,
                    fingerprints_digest: Some(index.digest().to_owned()),
                    reason: Some(format!("target prepare failed: {}", err.message)),
                    matches: Vec::new(),
                    too_small_files: Vec::new(),
                });
            }
        };
        copy_scan::scan_target(workspace, &artifacts, index, ignore).map_err(storage_failure)
    }
}

/// Create a new directory in `folder` that only this user can enter.
pub(crate) fn private_directory(folder: &Path, prefix: &str) -> Result<PathBuf, ApiError> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let raw_root = loop {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = folder.join(format!("{prefix}{pid}-{nanos:x}-{seq}"));
        match fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(ApiError {
                    code: ErrorCode::StorageFailure,
                    message: format!("{}: {err}", candidate.display()),
                });
            }
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = fs::set_permissions(&raw_root, fs::Permissions::from_mode(0o700)) {
            let _ = fs::remove_dir_all(&raw_root);
            return Err(ApiError {
                code: ErrorCode::StorageFailure,
                message: format!("{}: {err}", raw_root.display()),
            });
        }
    }
    Ok(fs::canonicalize(&raw_root).unwrap_or(raw_root))
}

/// A private temporary directory holding only the staged target workspace, cleaned up on drop.
struct StagedWorkspace {
    root: PathBuf,
    workspace: PathBuf,
}

impl StagedWorkspace {
    fn create(
        project_root: &Path,
        project_workspace: &Path,
        workspace_rel: &str,
        original_files: &[(String, PathBuf)],
    ) -> Result<Self, ApiError> {
        let root = private_directory(&env::temp_dir(), "ata-stage-")?;
        let workspace = if workspace_rel == "." {
            root.clone()
        } else {
            root.join(workspace_rel)
        };
        let guard = Self {
            root: root.clone(),
            workspace: workspace.clone(),
        };

        if project_workspace.exists() {
            copy_workspace_tree(project_root, project_workspace, &workspace, original_files)?;
        }
        Ok(guard)
    }
}

impl Drop for StagedWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn copy_workspace_tree(
    project_root: &Path,
    src_dir: &Path,
    dst_dir: &Path,
    original_files: &[(String, PathBuf)],
) -> Result<(), ApiError> {
    fs::create_dir_all(dst_dir).map_err(|err| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", dst_dir.display()),
    })?;
    let entries = fs::read_dir(src_dir).map_err(|err| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", src_dir.display()),
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| ApiError {
            code: ErrorCode::StorageFailure,
            message: format!("{}: {err}", src_dir.display()),
        })?;
        let name = entry.file_name();
        if name == ".git" || name == ".ata" {
            continue;
        }
        let src_path = entry.path();
        if let Ok(rel_from_root) = src_path.strip_prefix(project_root)
            && original_files
                .iter()
                .any(|(_, orig)| rel_from_root == orig || rel_from_root.starts_with(orig))
        {
            continue;
        }
        let dst_path = dst_dir.join(&name);
        let meta = fs::symlink_metadata(&src_path).map_err(|err| ApiError {
            code: ErrorCode::StorageFailure,
            message: format!("{}: {err}", src_path.display()),
        })?;
        let file_type = meta.file_type();
        if file_type.is_dir() {
            copy_workspace_tree(project_root, &src_path, &dst_path, original_files)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|err| ApiError {
                code: ErrorCode::StorageFailure,
                message: format!("{} -> {}: {err}", src_path.display(), dst_path.display()),
            })?;
        } else if file_type.is_symlink() {
            // Only copy symlinked files if the resolved target is a regular file inside the
            // workspace and not one of the declared original files.
            if let Ok(resolved) = fs::canonicalize(&src_path)
                && resolved.starts_with(src_dir)
                && resolved.is_file()
            {
                let is_orig = resolved.strip_prefix(project_root).is_ok_and(|rel| {
                    original_files
                        .iter()
                        .any(|(_, orig)| rel == orig || rel.starts_with(orig))
                });
                if !is_orig {
                    fs::copy(&resolved, &dst_path).map_err(|err| ApiError {
                        code: ErrorCode::StorageFailure,
                        message: format!("{} -> {}: {err}", resolved.display(), dst_path.display()),
                    })?;
                }
            }
        }
    }
    Ok(())
}

fn path_present(path: &Path) -> bool {
    path.exists() || fs::symlink_metadata(path).is_ok()
}

fn portable_slash_path(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}
