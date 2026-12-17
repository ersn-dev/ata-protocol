//! Scripted original and target sides for kernel tests.

use ata_types::scenario::{ExecutionReply, Scenario};
use ata_types::sides::{DiscoveredUnit, OriginalSide, Recording, SideError, SideIdentity};

/// Original side stub that panics if any execution method is ever invoked.
pub struct PanickingOriginal;

impl OriginalSide for PanickingOriginal {
    fn identity_for(&self, source: &str) -> SideIdentity {
        SideIdentity {
            tool: "calc-tool".into(),
            version: "1.0.0".into(),
            name: source.to_owned(),
            observations: Vec::new(),
        }
    }

    fn discover(&mut self) -> Result<Vec<DiscoveredUnit>, SideError> {
        panic!("original.discover must not be called in --env separate");
    }

    fn revision(&mut self, _unit: String, _source: String) -> Result<String, SideError> {
        panic!("original.revision must not be called in --env separate");
    }

    fn record(&mut self, _units: Vec<DiscoveredUnit>) -> Result<Vec<Recording>, SideError> {
        panic!("original.record must not be called in --env separate");
    }

    fn run_scenarios(
        &mut self,
        _unit: String,
        _source: String,
        _scenarios: Vec<Scenario>,
    ) -> Result<(String, ExecutionReply), SideError> {
        panic!("original.run_scenarios must not be called in --env separate");
    }
}
