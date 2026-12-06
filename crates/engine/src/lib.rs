//! Draft-0 tool composition with a batch driver and the stage-1 kernel roles.
//!
//! The adapter accepts one `call` step and one `after-call` point, with the Python
//! function driver's four components. Its IDL describes one positional call-map
//! argument. The case preserves the input `fn`/`args`/optional `kwargs` map as
//! that argument, and `x-scenario-id` links its distinct Case ID to the pool. The
//! post-call argument is the same map shape, with the observed positional list
//! and full keyword map (empty if none). Driver stdout is the trace's bytes
//! channel. Error kinds stay exact; message and native notes are diagnostic.
//!
//! The adapter is not a general scenario engine. It refuses sequences, other
//! points and observation declarations, and calls that would collapse to the
//! same case. It cannot expose effects outside the declared components (e.g.
//! stderr, writes directly to fd 1, or state changes not visible in subsequent
//! calls). The projection does not compare native notes or error messages, and
//! does not distinguish omission of kwargs from an empty *post-call* kwargs map.
//! This prototype has no kernel-owned held-out partition; its two units are
//! independently recorded and gated.
//!
//! Tool manifests use `x-scenario-pools` (unit to input JSONL file binding),
//! `x-original-files` (file bindings relative to the session root) and `x-env`
//! (driver environment additions). The host checks the common `observations`
//! slot and that `value_codec` names one of the driver's file bindings, then
//! passes the slots unchanged. Driver `initialize` carries `bindings`: the
//! driver's own `files` resolved to absolute paths, with empty `lock_files` and
//! `artifacts`; a driver `inputs` member is refused.
//! The original driver resolves its imports against the repository root; the
//! port driver resolves them against `out`. Prepare is for prebuilt artefacts,
//! not builds. Their bytes are bound in the target revision. A prepared path
//! may refer to a symlink in `out`; these processes are not a sandbox.
//!
//! A tool may select one of its `components.engines` with `components.engine`
//! (see `engine_command`); both sides then run through that engine command
//! instead of the built-in batch exchange, and the engine's identity enters the
//! source revision. An `own` or `default` `plan` operation is available through
//! [`Tool::plan`]; without one, planning is unavailable.

mod adapter;
mod contribution;
mod driver;
mod engine_command;
mod manifest;
mod operation;
mod wire;

use std::{path::PathBuf, sync::Arc};

use ata_types::{
    idl::{Idl, Unit},
    json::serde_json::{Value as Json, json},
    protocol::{Check, RoleError, RoleIdentity, RunCase, SourceRole, TargetRole},
    trace::{CompareSettings, Header, Observed, Trace},
};

use crate::{
    adapter::{Batch, Scenario},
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
    artifacts: std::collections::BTreeMap<String, PathBuf>,
}

impl Tool {
    /// Read a manifest at an installed path and validate its name and draft-0 subset.
    pub fn load(path: PathBuf, name: String) -> Result<Self, RoleError> {
        let path = std::path::absolute(path).map_err(|err| failure(err.to_string()))?;
        let manifest = Manifest::read(path.clone(), &name)
            .map_err(|err| failure(format!("{}: {err}", path.display())))?;
        Ok(Self(Arc::new(manifest)))
    }

    /// Bind the manifest's `original` role to the selected session.
    pub fn source(&self, session: ToolSession) -> Result<ToolSource, RoleError> {
        if session.original != "original" {
            return Err(failure("tool source role must be original"));
        }
        Ok(ToolSource {
            manifest: Arc::clone(&self.0),
            session,
        })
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
    pub fn plan(&self, session: ToolSession, unit: String) -> Result<Json, RoleError> {
        let input = session.operation_input().map_err(failure)?;
        let payload = self.0.plan(&input, &unit).map_err(failure)?;
        contribution::stamp(&self.0.name, "plan", &payload).map_err(failure)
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
        identity(&self.manifest, &self.session.original, "python", Vec::new())
    }

    fn discover(&mut self) -> Result<Idl, RoleError> {
        let session = self.session.operation_input().map_err(failure)?;
        let reply = self.manifest.discover(&session).map_err(failure)?;
        adapter::idl(reply["units"].as_array().expect("validated unit list")).map_err(failure)
    }

    fn revision(&mut self, unit: String) -> Result<String, RoleError> {
        self.manifest.ensure_current().map_err(failure)?;
        let path = self.manifest.pool(&unit).map_err(failure)?;
        let pool = wire::read(&path).map_err(failure)?;
        self.manifest
            .source_revision(&self.session.root, &pool)
            .map_err(failure)
    }

    fn record(&mut self, units: Vec<String>) -> Result<Vec<String>, RoleError> {
        self.manifest.ensure_current().map_err(failure)?;
        units
            .into_iter()
            .map(|unit| self.record_unit(unit).map_err(failure))
            .collect()
    }
}

impl ToolSource {
    fn record_unit(&self, unit: String) -> Result<String, String> {
        let pool = self.manifest.pool(&unit)?;
        let bytes = wire::read(&pool)?;
        let revision = self.manifest.source_revision(&self.session.root, &bytes)?;
        let mut scenarios =
            adapter::pool(&bytes).map_err(|err| format!("{}: {err}", pool.display()))?;
        let batch = run(
            &self.manifest,
            &self.manifest.original,
            "original",
            &self.session.root,
            &mut scenarios,
        )?;
        let cases = scenarios
            .into_iter()
            .zip(batch)
            .map(|(scenario, observed)| match observed {
                Some(Ok(observation)) => Ok(scenario.case(observation)),
                Some(Err(reason)) => Err(format!("original scenario {}: {reason}", scenario.id())),
                None => Err(format!(
                    "original driver omitted scenario {}",
                    scenario.id()
                )),
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Trace {
            header: Header {
                unit,
                lang: self.identity().lang,
                revision,
                compare: CompareSettings {
                    key_order: true,
                    messages: false,
                },
                observes: adapter::observes(),
                extensions: Default::default(),
            },
            cases,
        }
        .to_canonical())
    }
}

impl TargetRole for ToolTarget {
    fn identity(&self) -> RoleIdentity {
        identity(
            &self.manifest,
            &self.session.target,
            &self.session.target,
            adapter::observes(),
        )
    }

    fn required_checks(&self) -> Vec<String> {
        Vec::new()
    }

    fn scaffold(&mut self, unit: Unit) -> Result<Vec<String>, RoleError> {
        self.inspect(unit.id)
            .map(|prepared| {
                prepared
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
        unit: Unit,
        revision: String,
        observes: Vec<String>,
        cases: Vec<RunCase>,
    ) -> Result<Vec<Observed>, RoleError> {
        self.replay(unit, revision, observes, cases)
            .map_err(failure)
    }

    fn check(&mut self, _unit: String, _revision: String) -> Result<Vec<Check>, RoleError> {
        Ok(Vec::new())
    }
}

impl ToolTarget {
    fn inspect(&self, unit: String) -> Result<Prepared, String> {
        let artifacts = self
            .manifest
            .prepare(&self.session.operation_input()?, &unit)?;
        let revision = self
            .manifest
            .target_revision(&self.session.out, &artifacts)?;
        Ok(Prepared {
            unit,
            revision,
            artifacts,
        })
    }

    fn replay(
        &self,
        unit: Unit,
        revision: String,
        observes: Vec<String>,
        cases: Vec<RunCase>,
    ) -> Result<Vec<Observed>, String> {
        if !observes.iter().map(String::as_str).eq(adapter::OBSERVES) {
            return Err("tool case adapter requires args_after and stdout observations".into());
        }
        let prepared = self
            .prepared
            .as_ref()
            .filter(|p| p.unit == unit.id && p.revision == revision)
            .ok_or("target revision was not prepared for this unit")?;
        self.ensure_revision(prepared)?;
        let mut ids = Vec::with_capacity(cases.len());
        let mut scenarios = Vec::with_capacity(cases.len());
        for case in cases {
            ids.push(case.case_id);
            scenarios.push(Scenario::replay(case.args)?);
        }
        let batch = run(
            &self.manifest,
            &self.manifest.port,
            "port",
            &self.session.out,
            &mut scenarios,
        )?;
        // Reinspect the prebuilt workspace: a file added during execution can
        // affect import resolution even when all previous artefacts are intact.
        if self.inspect(unit.id)?.revision != prepared.revision {
            return Err("target revision changed after prepare".into());
        }
        // An unrunnable case is missing, not a program error or a match. The
        // kernel receives the actual observations and owns completeness.
        Ok(ids
            .into_iter()
            .zip(batch)
            .filter_map(|(case_id, item)| {
                item.and_then(Result::ok).map(|observation| Observed {
                    case_id,
                    observation,
                })
            })
            .collect())
    }

    fn ensure_revision(&self, prepared: &Prepared) -> Result<(), String> {
        self.manifest.ensure_current()?;
        let actual = self
            .manifest
            .target_revision(&self.session.out, &prepared.artifacts)?;
        if actual != prepared.revision {
            return Err("target revision changed after prepare".into());
        }
        Ok(())
    }
}

fn run(
    manifest: &Manifest,
    driver: &Driver,
    side: &str,
    root: &std::path::Path,
    scenarios: &mut [Scenario],
) -> Result<Batch, String> {
    if let Some(engine) = &manifest.engine {
        let invocation = engine_command::Invocation {
            manifest,
            engine,
            driver,
            side,
            root,
        };
        return adapter::run(scenarios, |params, decode| invocation.run(params, decode));
    }
    let mut client = Client::start(&mut manifest.command(driver))?;
    client.initialize(
        side,
        root,
        driver.slots.clone(),
        driver.bindings.clone(),
        &driver.name,
        &driver.version,
    )?;
    let batch = adapter::run(scenarios, |params, decode| {
        client.call("execute", params, decode)
    })?;
    client.finish()?;
    Ok(batch)
}

fn failure(message: impl Into<String>) -> RoleError {
    RoleError {
        message: message.into(),
    }
}

fn identity(manifest: &Manifest, role: &str, lang: &str, observes: Vec<String>) -> RoleIdentity {
    RoleIdentity {
        plugin: manifest.name.clone(),
        version: manifest.version.clone(),
        role: role.to_owned(),
        lang: lang.to_owned(),
        checks: Vec::new(),
        observes,
    }
}
