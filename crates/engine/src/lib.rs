//! Draft-0 tool composition: the Scenario Engine side of the original and port roles.
//!
//! The engine reads a unit's scenario pool (ADR-016 records, `scenario_id` checked against
//! the body), launches the manifest's driver for the side and executes the selection with the
//! driver's declared shape: `batch` (one `execute`) or `sequence` (`begin` and one `step` per
//! step, ADR-018). Either way the host receives point-keyed observations and scenario
//! failures; the kernel never sees steps or the execution shape. No IDL is synthesized:
//! discovery returns the tool's opaque unit ids.
//!
//! Tool manifests use `x-scenario-pools` (unit to input JSONL file binding),
//! `x-original-files` (file bindings relative to the session root) and `x-env`
//! (driver environment additions). The host checks the common `observations`
//! slot and that `value_codec` names one of the driver's file bindings, then
//! passes the slots unchanged. Driver `initialize` carries `bindings`: the
//! driver's `files` and declared `inputs` resolved to absolute paths; input `artifacts`
//! (port driver only) are resolved in `out` after `prepare`. Before launch the engine refuses a
//! scenario that declares a component the driver does not declare.
//! The original driver resolves its paths against the repository root; the
//! port driver resolves them against `out`. Prepare is for prebuilt artefacts,
//! not builds. Their bytes are bound in the target revision. A prepared path
//! may refer to a symlink in `out`; these processes are not a sandbox.
//!
//! A tool may select one of its `components.engines` with `components.engine`
//! (see `engine_command`); both sides then run through that engine command
//! instead of the built-in exchange, and the engine's identity enters the
//! source revision. Operations run in `default`, `own` or `refine` mode; a `plan` operation
//! is available through [`Tool::plan`]; without one, planning is unavailable. `diagnose`
//! and `switch` are refused when declared.

mod batch;
mod contribution;
mod driver;
mod engine_command;
mod manifest;
mod operation;
mod sequence;
mod wire;

use std::{path::PathBuf, sync::Arc};

use ata_types::{
    json::serde_json::{Value as Json, json},
    protocol::{
        Check, ComponentIdentity, EvidenceItem, Recording, RoleError, RoleIdentity, SourceRole,
        TargetRole, VerifierCheckRequest,
    },
    scenario::{ExecutionReply, Scenario},
};

use crate::{
    driver::Client,
    manifest::{Driver, Manifest},
};

/// Filename of an installed draft-0 tool manifest.
pub const MANIFEST_FILE: &str = "ata-tool.json";

/// A validated tool manifest, ready to bind to session roles.
pub struct Tool(Arc<Manifest>);

/// Session information provided to tool operations.
#[derive(Clone)]
pub struct ToolSession {
    /// Absolute repository path.
    pub root: PathBuf,
    /// Absolute target workspace path.
    pub out: PathBuf,
    /// Selected original role identifier.
    pub original: String,
    /// Selected target identity, including unsupported discovery candidates.
    pub target: String,
}

/// The tool's discover, revision and record implementation.
pub struct ToolSource {
    manifest: Arc<Manifest>,
    session: ToolSession,
}

/// The tool's prebuilt prepare and replay implementation.
pub struct ToolTarget {
    manifest: Arc<Manifest>,
    session: ToolSession,
    prepared: Option<Prepared>,
}

struct Prepared {
    unit: String,
    revision: String,
    output: manifest::PreparedOutput,
}

impl Tool {
    /// Read a manifest at an installed path and validate its name and draft-0 subset.
    pub fn load(path: PathBuf, name: String) -> Result<Self, RoleError> {
        let path = std::path::absolute(path).map_err(|err| failure(err.to_string()))?;
        let manifest = Manifest::read(path.clone(), &name)
            .map_err(|err| failure(format!("{}: {err}", path.display())))?;
        Ok(Self(Arc::new(manifest)))
    }

    /// Bind the manifest's original side to the session's opaque source side ID. Like the
    /// target side ID, it is never compared with a literal (tool protocol §3.1).
    pub fn source(&self, session: ToolSession) -> ToolSource {
        ToolSource {
            manifest: Arc::clone(&self.0),
            session,
        }
    }

    /// Bind the manifest's port driver to the session's selected target identity.
    /// Discovery, not role binding, decides which target identities are supported.
    pub fn target(&self, session: ToolSession) -> ToolTarget {
        ToolTarget {
            manifest: Arc::clone(&self.0),
            session,
            prepared: None,
        }
    }

    /// Run the tool's `plan` operation for a unit and return its stamped contribution
    /// (`items`, `text`, `data`) to the agent-context envelope.
    /// The command's stdout, including the reply envelope, is limited to 1 MiB.
    pub fn plan(&self, session: ToolSession, unit: String) -> Result<Json, RoleError> {
        let input = session.operation_input().map_err(failure)?;
        let payload = self.0.plan(&input, &unit).map_err(failure)?;
        contribution::stamp(&self.0.name, "plan", payload).map_err(failure)
    }

    /// Run the optional `context` operation against the ATA envelope and return only
    /// the tool's stamped contribution. A configured operation failure is not optional.
    pub fn context(
        &self,
        session: ToolSession,
        unit: String,
        envelope: Json,
    ) -> Result<Option<Json>, RoleError> {
        self.0
            .context(&session, unit, envelope)
            .map_err(|err| failure(format!("tool context: {err}")))
    }
}

impl ToolSession {
    fn operation_input(&self) -> Result<Json, String> {
        Ok(
            json!({"root":self.root.to_str().ok_or("session root must be UTF-8")?,
            "out":self.out.to_str().ok_or("session out must be UTF-8")?,
            "original":self.original,"target":self.target}),
        )
    }
}

impl SourceRole for ToolSource {
    fn identity(&self) -> RoleIdentity {
        identity(&self.manifest, &self.session.original, Vec::new())
    }

    fn discover(&mut self) -> Result<Vec<String>, RoleError> {
        let session = self.session.operation_input().map_err(failure)?;
        let reply = self.manifest.discover(&session).map_err(failure)?;
        Ok(reply["units"]
            .as_array()
            .expect("validated unit list")
            .iter()
            .map(|unit| unit.as_str().expect("validated unit id").to_owned())
            .collect())
    }

    fn revision(&mut self, unit: String) -> Result<String, RoleError> {
        self.manifest.ensure_current().map_err(failure)?;
        let path = self.manifest.pool(&unit).map_err(failure)?;
        let pool = wire::read(&path).map_err(failure)?;
        self.manifest
            .source_revision(&self.session.root, &pool)
            .map_err(failure)
    }

    fn record(&mut self, units: Vec<String>) -> Result<Vec<Recording>, RoleError> {
        self.manifest.ensure_current().map_err(failure)?;
        units
            .into_iter()
            .map(|unit| self.record_unit(unit).map_err(failure))
            .collect()
    }
}

impl ToolSource {
    fn record_unit(&self, unit: String) -> Result<Recording, String> {
        let pool = self.manifest.pool(&unit)?;
        let bytes = wire::read(&pool)?;
        let revision = self.manifest.source_revision(&self.session.root, &bytes)?;
        let scenarios = read_pool(&bytes).map_err(|err| format!("{}: {err}", pool.display()))?;
        let original = &self.manifest.original;
        let reply = execute(
            &self.manifest,
            original,
            self.manifest.driver_bindings(original, None)?,
            "original",
            &self.session.root,
            &scenarios,
        )?;
        Ok(Recording {
            unit,
            revision,
            scenarios,
            reply,
        })
    }
}

impl TargetRole for ToolTarget {
    fn identity(&self) -> RoleIdentity {
        identity(
            &self.manifest,
            &self.session.target,
            self.manifest.port.observations.clone(),
        )
    }

    fn scaffold(&mut self, unit: String) -> Result<Vec<String>, RoleError> {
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

    fn revision(&mut self, unit: String) -> Result<String, RoleError> {
        self.inspect(unit)
            .map(|prepared| prepared.revision)
            .map_err(failure)
    }

    fn prepare(&mut self, unit: String) -> Result<String, RoleError> {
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
    ) -> Result<ExecutionReply, RoleError> {
        self.replay(unit, revision, &scenarios).map_err(failure)
    }

    fn check(&mut self, _unit: String, _revision: String) -> Result<Vec<Check>, RoleError> {
        Ok(Vec::new())
    }

    fn verifiers(&self) -> Result<Vec<ComponentIdentity>, RoleError> {
        self.manifest.verifiers().map_err(failure)
    }

    fn run_check(
        &mut self,
        unit: String,
        revision: String,
        request: VerifierCheckRequest,
    ) -> Result<EvidenceItem, RoleError> {
        self.execute_check(unit, revision, &request)
            .map_err(failure)
    }
}

impl ToolTarget {
    fn inspect(&self, unit: String) -> Result<Prepared, String> {
        let output = self
            .manifest
            .prepare(&self.session.operation_input()?, &unit)?;
        let revision = self.manifest.target_revision(&self.session.out, &output)?;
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
        let port = &self.manifest.port;
        let bindings = self
            .manifest
            .driver_bindings(port, Some((&self.session.out, &prepared.output)))?;
        let reply = execute(
            &self.manifest,
            port,
            bindings,
            "port",
            &self.session.out,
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
            .target_revision(&self.session.out, &prepared.output)?;
        if actual != prepared.revision {
            return Err("target revision changed after prepare".into());
        }
        Ok(())
    }

    fn execute_check(
        &self,
        unit: String,
        revision: String,
        request: &VerifierCheckRequest,
    ) -> Result<EvidenceItem, String> {
        let prepared = self
            .prepared
            .as_ref()
            .filter(|p| p.unit == unit && p.revision == revision)
            .ok_or("target revision was not prepared for this unit")?;
        self.ensure_revision(prepared)?;
        let item =
            self.manifest
                .run_verifier(&unit, &self.session.out, &prepared.output, request)?;
        // Reinspect the prebuilt workspace: a file added or changed during verifier
        // execution invalidates the run, just as during replay.
        if self.inspect(unit)?.revision != prepared.revision {
            return Err("target revision changed after prepare".into());
        }
        Ok(item)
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
        let record = wire::parse(line).map_err(|err| format!("line {number}: {err}"))?;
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

/// Launch the side's driver with its resolved `bindings` and execute the selection with its
/// declared shape.
fn execute(
    manifest: &Manifest,
    driver: &Driver,
    bindings: Json,
    side: &str,
    root: &std::path::Path,
    scenarios: &[Scenario],
) -> Result<ExecutionReply, String> {
    for scenario in scenarios {
        for point in scenario.points() {
            if let Some(missing) = point
                .components
                .iter()
                .find(|c| !driver.observations.contains(c))
            {
                return Err(format!(
                    "{side} driver does not declare observation {missing:?} required by {}:{}",
                    scenario.scenario_id, point.name
                ));
            }
        }
    }
    if let Some(engine) = &manifest.engine {
        let invocation = engine_command::Invocation {
            manifest,
            engine,
            driver,
            bindings: &bindings,
            side,
            root,
        };
        return batch::run(scenarios, |params, decode| {
            invocation.run(scenarios, params, decode)
        });
    }
    let mut client = Client::start(&mut manifest.command(driver)?)?;
    client.initialize(
        side,
        root,
        driver.slots.clone(),
        bindings,
        &driver.name,
        &driver.version,
        &driver.execution,
        &driver.observations,
    )?;
    let reply = match driver.execution.as_str() {
        "batch" => batch::run(scenarios, |params, decode| {
            client.call("execute", params, decode)
        })?,
        _ => sequence::run(&mut client, scenarios)?,
    };
    client.finish()?;
    Ok(reply)
}

fn failure(message: impl Into<String>) -> RoleError {
    RoleError {
        message: message.into(),
    }
}

fn identity(manifest: &Manifest, role: &str, observes: Vec<String>) -> RoleIdentity {
    RoleIdentity {
        plugin: manifest.name.clone(),
        version: manifest.version.clone(),
        role: role.to_owned(),
        checks: Vec::new(),
        observes,
    }
}
