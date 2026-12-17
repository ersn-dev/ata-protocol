//! The target side of a tool: `prepare`, replay and checkers against the resolved target.

use std::{path::PathBuf, sync::Arc};

use ata_types::{
    contract::{CompareSettings, Rule},
    policy::{ToolCheckerSpec, ToolPolicyDefaults},
    scenario::{ExecutionReply, Scenario},
    sides::{CheckerRequest, ComponentIdentity, EvidenceItem, SideError, SideIdentity, TargetSide},
};

use crate::{
    ToolSession, execute, failure, identity,
    manifest::{self, Manifest},
};

/// The tool's prebuilt prepare and replay implementation.
pub struct ToolTarget {
    pub(crate) manifest: Arc<Manifest>,
    pub(crate) session: ToolSession,
    pub(crate) prepared: Option<Prepared>,
    pub(crate) reuse_prepared: bool,
}

pub(crate) struct Prepared {
    unit: String,
    revision: String,
    output: manifest::PreparedOutput,
}

impl TargetSide for ToolTarget {
    fn identity(&self) -> SideIdentity {
        identity(
            &self.manifest,
            &self.manifest.target_name,
            self.manifest.target.observations.clone(),
        )
    }

    fn files(&mut self, unit: String) -> Result<Vec<String>, SideError> {
        self.inspect(unit)
            .map(|prepared| {
                prepared
                    .output
                    .artifacts
                    .into_values()
                    .map(|path| {
                        path.into_os_string()
                            .into_string()
                            .expect("JSON artifact path is UTF-8")
                    })
                    .collect()
            })
            .map_err(failure)
    }

    fn revision(&mut self, unit: String) -> Result<String, SideError> {
        self.inspect(unit)
            .map(|prepared| prepared.revision)
            .map_err(failure)
    }

    fn prepare(&mut self, unit: String) -> Result<String, SideError> {
        if self.reuse_prepared
            && let Some(prepared) = &self.prepared
            && prepared.unit == unit
        {
            self.reuse_prepared = false;
            return Ok(prepared.revision.clone());
        }
        self.reuse_prepared = false;
        self.prepared = None;
        let prepared = self.inspect(unit).map_err(failure)?;
        let revision = prepared.revision.clone();
        self.prepared = Some(prepared);
        Ok(revision)
    }

    fn run(
        &mut self,
        unit: String,
        revision: String,
        scenarios: Vec<Scenario>,
    ) -> Result<ExecutionReply, SideError> {
        self.replay(unit, revision, &scenarios).map_err(failure)
    }

    fn checkers(&self) -> Result<Vec<ComponentIdentity>, SideError> {
        self.manifest.checkers().map_err(failure)
    }

    fn accepts_source(&self, source: &str) -> bool {
        self.manifest.accepted_sources.contains_key(source)
    }

    fn default_compare(&self, source: &str) -> Option<CompareSettings> {
        self.manifest
            .accepted_sources
            .get(source)
            .and_then(|combo| combo.compare)
    }

    fn default_may_differ(&self, source: &str) -> Vec<Rule> {
        self.manifest
            .accepted_sources
            .get(source)
            .map(|combo| combo.may_differ.clone())
            .unwrap_or_default()
    }

    fn default_policy(&self, source: &str) -> Option<ToolPolicyDefaults> {
        self.manifest.policy_for(source)
    }

    fn default_checkers(&self) -> Result<Vec<ToolCheckerSpec>, SideError> {
        let has_target_artifact = self
            .prepared
            .as_ref()
            .is_none_or(|p| p.output.target_artifact.is_some());
        self.manifest
            .checker_specs_with_target_artifact(has_target_artifact)
            .map_err(failure)
    }

    fn run_check(
        &mut self,
        unit: String,
        revision: String,
        request: CheckerRequest,
    ) -> Result<EvidenceItem, SideError> {
        self.execute_check(unit, revision, &request)
            .map_err(failure)
    }
}

impl ToolTarget {
    /// Run `prepare` once before gating so callers (such as copy scan) can inspect the prepared
    /// artifact paths while the subsequent kernel `TargetSide::prepare` call reuses the same
    /// prepared output without re-running the build step.
    pub fn prepare_once_for_gate(&mut self, unit: String) -> Result<Vec<PathBuf>, SideError> {
        self.reuse_prepared = false;
        self.prepared = None;
        let prepared = self.inspect(unit).map_err(failure)?;
        let artifacts = prepared
            .output
            .artifacts
            .values()
            .map(|path| self.session.workspace.join(path))
            .collect();
        self.prepared = Some(prepared);
        self.reuse_prepared = true;
        Ok(artifacts)
    }

    fn inspect(&self, unit: String) -> Result<Prepared, String> {
        let output = self
            .manifest
            .prepare(&self.session.operation_input()?, &unit)?;
        let revision = self
            .manifest
            .target_revision(&self.session.workspace, &output)?;
        Ok(Prepared {
            unit,
            revision,
            output,
        })
    }

    fn replay(
        &self,
        unit: String,
        revision: String,
        scenarios: &[Scenario],
    ) -> Result<ExecutionReply, String> {
        let prepared = self
            .prepared
            .as_ref()
            .filter(|p| p.unit == unit && p.revision == revision)
            .ok_or("target revision was not prepared for this unit")?;
        self.ensure_revision(prepared)?;
        let driver = &self.manifest.target;
        let bindings = self
            .manifest
            .driver_bindings(driver, Some((&self.session.workspace, &prepared.output)))?;
        let reply = execute(
            &self.manifest,
            driver,
            bindings,
            "target",
            &self.session.workspace,
            scenarios,
        )?;
        // Reinspect the prebuilt workspace: a file added during execution can
        // affect resolution even when all previous artefacts are intact.
        if self.inspect(unit)?.revision != prepared.revision {
            return Err("target revision changed after prepare".into());
        }
        Ok(reply)
    }

    fn ensure_revision(&self, prepared: &Prepared) -> Result<(), String> {
        self.manifest.ensure_current()?;
        let actual = self
            .manifest
            .target_revision(&self.session.workspace, &prepared.output)?;
        if actual != prepared.revision {
            return Err("target revision changed after prepare".into());
        }
        Ok(())
    }

    fn execute_check(
        &self,
        unit: String,
        revision: String,
        request: &CheckerRequest,
    ) -> Result<EvidenceItem, String> {
        let prepared = self
            .prepared
            .as_ref()
            .filter(|p| p.unit == unit && p.revision == revision)
            .ok_or("target revision was not prepared for this unit")?;
        self.ensure_revision(prepared)?;
        let item =
            self.manifest
                .run_checker(&unit, &self.session.workspace, &prepared.output, request)?;
        // Reinspect the prebuilt workspace: a file added or changed during checker
        // execution invalidates the run, just as during replay.
        if self.inspect(unit)?.revision != prepared.revision {
            return Err("target revision changed after prepare".into());
        }
        Ok(item)
    }
}
