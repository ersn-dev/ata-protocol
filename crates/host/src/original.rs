//! The original side of a tool: discover, revision and record through the source driver.

use std::sync::Arc;

use ata_types::{
    scenario::{ExecutionReply, Scenario},
    sides::{DiscoveredUnit, OriginalSide, Recording, SideError, SideIdentity},
};

use crate::{ToolSession, execute, failure, identity, json, manifest::Manifest};

/// The tool's discover, revision and record implementation.
pub struct ToolOriginal {
    pub(crate) manifest: Arc<Manifest>,
    pub(crate) session: ToolSession,
}

impl OriginalSide for ToolOriginal {
    fn identity_for(&self, source: &str) -> SideIdentity {
        identity(&self.manifest, source, Vec::new())
    }

    fn discover(&mut self) -> Result<Vec<DiscoveredUnit>, SideError> {
        let session = self.session.operation_input().map_err(failure)?;
        self.manifest.discover(&session).map_err(failure)
    }

    fn revision(&mut self, unit: String, source: String) -> Result<String, SideError> {
        self.manifest.ensure_current().map_err(failure)?;
        let path = self.manifest.pool(&unit).map_err(failure)?;
        let pool = json::read(&path).map_err(failure)?;
        self.manifest
            .original_revision(&self.session.root, &source, &pool)
            .map_err(failure)
    }

    fn record(&mut self, units: Vec<DiscoveredUnit>) -> Result<Vec<Recording>, SideError> {
        self.manifest.ensure_current().map_err(failure)?;
        units
            .into_iter()
            .map(|unit| self.record_unit(unit).map_err(failure))
            .collect()
    }

    fn run_scenarios(
        &mut self,
        unit: String,
        source: String,
        scenarios: Vec<Scenario>,
    ) -> Result<(String, ExecutionReply), SideError> {
        self.manifest.ensure_current().map_err(failure)?;
        self.run_unit_scenarios(&unit, &source, &scenarios)
            .map_err(failure)
    }
}

impl ToolOriginal {
    fn run_unit_scenarios(
        &self,
        unit: &str,
        source: &str,
        scenarios: &[Scenario],
    ) -> Result<(String, ExecutionReply), String> {
        let pool = self.manifest.pool(unit)?;
        let bytes = json::read(&pool)?;
        let revision = self
            .manifest
            .original_revision(&self.session.root, source, &bytes)?;
        let original = self.manifest.source_driver(source)?;
        let reply = execute(
            &self.manifest,
            original,
            self.manifest.driver_bindings(original, None)?,
            "original",
            &self.session.root,
            scenarios,
        )?;
        Ok((revision, reply))
    }

    fn record_unit(&self, unit: DiscoveredUnit) -> Result<Recording, String> {
        let pool = self.manifest.pool(&unit.id)?;
        let bytes = json::read(&pool)?;
        let revision = self
            .manifest
            .original_revision(&self.session.root, &unit.source, &bytes)?;
        let scenarios = read_pool(&bytes).map_err(|err| format!("{}: {err}", pool.display()))?;
        let original = self.manifest.source_driver(&unit.source)?;
        let reply = execute(
            &self.manifest,
            original,
            self.manifest.driver_bindings(original, None)?,
            "original",
            &self.session.root,
            &scenarios,
        )?;
        Ok(Recording {
            unit: unit.id,
            source: unit.source,
            revision,
            scenarios,
            reply,
        })
    }
}

/// Read an input-only scenario pool: one ADR-016 record per line.
fn read_pool(bytes: &[u8]) -> Result<Vec<Scenario>, String> {
    let mut lines = bytes.split(|&byte| byte == b'\n').peekable();
    let mut scenarios = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
    let mut number = 0;
    while let Some(line) = lines.next() {
        number += 1;
        if line.is_empty() && lines.peek().is_none() {
            break;
        }
        let record = json::parse(line).map_err(|err| format!("line {number}: {err}"))?;
        let scenario =
            Scenario::from_json(&record).map_err(|err| format!("line {number}: {err}"))?;
        if !ids.insert(scenario.scenario_id.clone()) {
            return Err(format!(
                "line {number}: repeated scenario {}",
                scenario.scenario_id
            ));
        }
        scenarios.push(scenario);
    }
    if scenarios.is_empty() {
        return Err("scenario pool must contain at least one scenario".into());
    }
    Ok(scenarios)
}
