//! Gate copy scan: resolve its configuration and scan the target workspace per gate environment.

use std::path::{Path, PathBuf};

use ata_host::copy_scan;
use ata_types::{
    api::{ApiError, CopyScanReport, CopyScanStatus, ErrorCode},
    state::Store,
};

use crate::{Runtime, open::store_for, storage_failure, workspace::StagedWorkspace};

impl Runtime {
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
    pub(crate) fn local_copy_scan(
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
        let Some((index, _object)) =
            copy_scan::build_fingerprints(&self.root, original_files).map_err(storage_failure)?
        else {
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
    pub(crate) fn separate_copy_scan(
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
