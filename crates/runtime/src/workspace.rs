//! Target workspace resolution and gate isolation: `--env local` temp-dir staging,
//! `--env separate` without original sources, and the copy scan run before each gate.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use ata_host::{
    Tool, copy_file, copy_scan,
    folder::{Kind, ProjectFile, climbs_out, overlap, place, slash_path},
};
use ata_kernel::compare::BuiltinComparator;
use ata_kernel::{GateCacheOutcome, Kernel};
use ata_types::{
    api::{
        ApiError, CopyScanReport, CopyScanStatus, ErrorCode, ExecutionIsolation, GateEnvironment,
        GateOptions, GateResponse, IsolationMethod,
    },
    policy::VerificationMode,
    sides::{SideError, TargetSide},
    state::Store,
};

use crate::{
    Runtime,
    open::{NoOriginalSide, input_maker},
    side_error, storage_failure, store_for, tool_session,
};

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
        self.gate_with_options(unit, env, mode, false)
    }

    /// Run the verification gate with explicit environment isolation, verification mode, and
    /// optional forced rerun (`--again`), reusing the latest unchanged trusted gate before
    /// staging a workspace or running copy-scan preparation.
    pub fn gate_with_options(
        &mut self,
        unit: String,
        env: GateEnvironment,
        mode: VerificationMode,
        again: bool,
    ) -> Result<GateResponse, ApiError> {
        self.kernel.preflight_gate(&unit)?;
        let original_files = self.tool.original_file_paths();
        let original_present_paths = match env {
            GateEnvironment::Local => Vec::new(),
            GateEnvironment::Separate => {
                let mut paths = Vec::new();
                for (_, rel) in &original_files {
                    if path_present(&self.root.join(rel)) {
                        paths.push(slash_path(rel));
                    }
                }
                paths.sort();
                paths.dedup();
                paths
            }
        };
        if let GateCacheOutcome::Hit(response) =
            self.kernel
                .check_gate_cache(&unit, env, mode, again, &original_present_paths)?
        {
            return Ok(*response);
        }
        match env {
            GateEnvironment::Local => {
                let staged = StagedWorkspace::create(
                    &self.root,
                    &self.workspace,
                    &self.session.workspace,
                    &self.tool,
                )?;
                if !staged.sanitized_links.is_empty() {
                    let mut unstaged = self.tool.target(tool_session(
                        &self.root,
                        &self.workspace,
                        self.tool.target_name(),
                        self.session.source.as_deref(),
                    ));
                    unstaged.revision(unit.clone()).map_err(|err| {
                        side_error(self.tool.name(), Some(self.tool.target_name()), err)
                    })?;
                }
                let original_absent_checked = !original_files.is_empty()
                    && original_files
                        .iter()
                        .all(|(_, rel)| !path_present(&staged.root.join(rel)));
                let store = store_for(self.root.clone(), &self.config);
                let original_side = self.tool.original(tool_session(
                    &self.root,
                    &self.workspace,
                    self.tool.target_name(),
                    self.session.source.as_deref(),
                ));
                let mut target_side = self.tool.target(tool_session(
                    &staged.root,
                    &staged.workspace,
                    self.tool.target_name(),
                    self.session.source.as_deref(),
                ));
                let scan =
                    self.local_copy_scan(&unit, &original_files, &staged, &mut target_side)?;
                let mut staged_kernel = Kernel::new(
                    Box::new(original_side),
                    Box::new(target_side),
                    Box::new(BuiltinComparator),
                    Box::new(store),
                    Box::new(|| jiff::Timestamp::now().to_string()),
                )
                .with_sealed_inputs(input_maker(
                    &self.root,
                    &self.workspace,
                    &self.tool,
                    self.session.source.as_deref(),
                    &self.check_budget,
                ));
                if self.agent_channel {
                    staged_kernel.restrict_to_agent();
                }
                staged_kernel.gate_with_options(
                    unit,
                    GateOptions {
                        env: GateEnvironment::Local,
                        mode,
                        again,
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
                let original_absent_checked =
                    !original_files.is_empty() && original_present_paths.is_empty();
                let mut target_side = self.tool.target(tool_session(
                    &self.root,
                    &self.workspace,
                    self.tool.target_name(),
                    self.session.source.as_deref(),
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
                        again,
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
        // The digest is published only when a trusted `reproduce` event stored this index;
        // without one, skip canonical JSON serialization and build the in-memory index directly.
        let expected_digest = self
            .kernel
            .latest_reproduce(unit)?
            .and_then(|event| event.fingerprints_digest);
        let (index, stored) = if let Some(expected) = expected_digest {
            let built = copy_scan::build_fingerprints(&self.root, original_files, &ignored_names);
            let Some((index, _object)) = built.map_err(storage_failure)? else {
                return Ok(copy_scan::not_applicable_no_originals());
            };
            let stored = index.digest() == expected;
            (index, stored)
        } else {
            let built = copy_scan::build_index(&self.root, original_files, &ignored_names);
            let Some(index) = built.map_err(storage_failure)? else {
                return Ok(copy_scan::not_applicable_no_originals());
            };
            (index, false)
        };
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
                let digest = index.digest();
                return Ok(CopyScanReport {
                    status: CopyScanStatus::NotRun,
                    fingerprints_digest: (!digest.is_empty()).then(|| digest.to_owned()),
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

/// A private temporary directory holding only the staged target workspace and the shared
/// files, at their paths from the project. Cleaned up on drop.
struct StagedWorkspace {
    root: PathBuf,
    workspace: PathBuf,
    /// Workspace-relative paths of links that were dropped or materialized in the staged copy.
    sanitized_links: Vec<PathBuf>,
}

impl StagedWorkspace {
    fn create(
        project_root: &Path,
        project_workspace: &Path,
        workspace_rel: &str,
        tool: &Tool,
    ) -> Result<Self, ApiError> {
        let refused = |err| side_error(tool.name(), Some(tool.target_name()), err);
        tool.check_project_files(project_root, project_workspace)
            .map_err(refused)?;
        let mut copies = Copies {
            project: project_root.to_owned(),
            workspace: project_workspace.to_owned(),
            originals: tool.original_places(project_root),
            items: Vec::new(),
            sanitized_links: Vec::new(),
        };
        if project_workspace.exists() {
            copies
                .add_workspace(project_workspace, Path::new(workspace_rel))
                .map_err(|message| refused(SideError { message }))?;
        }
        let ignored_names = tool.ignored_names();
        let mut shared_files = tool.shared_file_paths();
        shared_files.sort_by(|(_, a), (_, b)| {
            a.components()
                .count()
                .cmp(&b.components().count())
                .then_with(|| a.cmp(b))
        });
        for (key, path) in shared_files {
            copies
                .add_shared(&path, &ignored_names)
                .map_err(|message| {
                    refused(SideError {
                        message: format!("shared_files {key:?}: {message}"),
                    })
                })?;
        }

        let root = private_directory(&env::temp_dir(), "ata-stage-")?;
        let staged = Self {
            workspace: root.join(workspace_rel),
            root,
            sanitized_links: std::mem::take(&mut copies.sanitized_links),
        };
        copies.make(&staged.root).map_err(storage_failure)?;
        Ok(staged)
    }
}

impl Drop for StagedWorkspace {
    fn drop(&mut self) {
        let _ = ata_host::working_copy::remove_all(&self.root);
    }
}

/// What a staged directory gets.
struct Copies {
    project: PathBuf,
    workspace: PathBuf,
    /// Where the original files are; no link may lead there.
    originals: Vec<PathBuf>,
    items: Vec<Item>,
    /// Workspace-relative paths of links that were dropped or materialized.
    sanitized_links: Vec<PathBuf>,
}

struct Item {
    from: PathBuf,
    /// The path from the project folder.
    to: PathBuf,
    kind: Kind,
}

impl Copies {
    fn add(&mut self, from: PathBuf, to: PathBuf, kind: Kind) {
        self.items.push(Item { from, to, kind });
    }

    /// Everything in the target workspace, also what evidence leaves out: a build may use it.
    fn add_workspace(&mut self, folder: &Path, to: &Path) -> Result<(), String> {
        let failed = |err: io::Error| format!("{}: {err}", folder.display());
        self.add(folder.to_owned(), to.to_owned(), Kind::EmptyFolder);
        for entry in fs::read_dir(folder).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let name = entry.file_name();
            if name == ".git" || name == ".ata" {
                continue;
            }
            let (from, to) = (entry.path(), to.join(&name));
            let kind = entry.file_type().map_err(failed)?;
            if kind.is_dir() {
                self.add_workspace(&from, &to)?;
            } else if kind.is_file() {
                self.add(from, to, Kind::File);
            } else if kind.is_symlink() {
                self.add_workspace_link(from, to)?;
            }
        }
        Ok(())
    }

    /// A link stays a link, or an artifact folder would have another digest than in the
    /// project. One that leads to original files is refused; one that would lead elsewhere from
    /// the staged directory, or back into the project, is materialized when it leads to a file
    /// in the workspace or dropped otherwise, and recorded so the gate still checks the unstaged
    /// workspace's prepared artifacts.
    fn add_workspace_link(&mut self, from: PathBuf, to: PathBuf) -> Result<(), String> {
        let failed = |err: io::Error| format!("{}: {err}", from.display());
        let text = fs::read_link(&from).map_err(failed)?;
        let place = place(&from);
        if self
            .originals
            .iter()
            .any(|original| overlap(original, &place))
        {
            return Err(format!(
                "the link {} leads to original files, which the target must not receive",
                slash_path(&to)
            ));
        }
        let folder = from.parent().unwrap_or(&from);
        let folder = folder.strip_prefix(&self.workspace).unwrap_or(folder);
        let leaves =
            climbs_out(folder, &text) || text.is_absolute() && overlap(&place, &self.project);
        match text.into_os_string().into_string() {
            Ok(text) if !leaves => self.add(from, to, Kind::Link { text, place }),
            _ if place.is_file() && place.starts_with(&self.workspace) => {
                self.sanitized_links.push(
                    from.strip_prefix(&self.workspace)
                        .unwrap_or(&from)
                        .to_owned(),
                );
                self.add(place, to, Kind::File);
            }
            _ => {
                self.sanitized_links.push(
                    from.strip_prefix(&self.workspace)
                        .unwrap_or(&from)
                        .to_owned(),
                );
            }
        }
        Ok(())
    }

    fn add_shared(&mut self, path: &Path, ignored_names: &[String]) -> Result<(), String> {
        let shared = ProjectFile::find(&self.project, path)?;
        if !shared.is_folder {
            self.add(shared.path, path.to_owned(), Kind::File);
            return Ok(());
        }
        let entries = shared.entries(ignored_names, &self.originals)?;
        self.add(shared.path.clone(), path.to_owned(), Kind::EmptyFolder);
        for entry in entries {
            let (from, to) = (shared.path.join(&entry.path), path.join(&entry.path));
            self.add(from, to, entry.kind);
        }
        Ok(())
    }

    fn make(&self, root: &Path) -> Result<(), String> {
        for Item { from, to, kind } in &self.items {
            let copy = root.join(to);
            let made = match kind {
                Kind::EmptyFolder => fs::create_dir_all(&copy),
                // Two shared paths may name the same file.
                _ if path_present(&copy) => Ok(()),
                kind => {
                    copy.parent()
                        .map_or(Ok(()), fs::create_dir_all)
                        .and_then(|()| match kind {
                            Kind::Link { text, place } => link(Path::new(text), place, &copy),
                            _ => copy_file(from, &copy),
                        })
                }
            };
            made.map_err(|err| format!("{} -> {}: {err}", from.display(), copy.display()))?;
        }
        Ok(())
    }
}

/// Make a link at `at` that holds `text` and leads to `place`.
#[cfg(unix)]
fn link(text: &Path, _place: &Path, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(text, at)
}

/// Make a link at `at` that holds `text` and leads to `place`: Windows has two kinds.
#[cfg(windows)]
fn link(text: &Path, place: &Path, at: &Path) -> io::Result<()> {
    if place.is_dir() {
        std::os::windows::fs::symlink_dir(text, at)
    } else {
        std::os::windows::fs::symlink_file(text, at)
    }
}

fn path_present(path: &Path) -> bool {
    path.exists() || fs::symlink_metadata(path).is_ok()
}
