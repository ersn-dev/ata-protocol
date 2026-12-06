use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

use ata_types::json::{
    digest,
    serde_json::{Map, Value as Json, json},
};

use crate::{
    engine_command::ATTEMPT_LOG_ENV,
    operation,
    wire::{self, Argv},
};

const SCHEMA: &str = "urn:ata-protocol:schema:manifest:draft-0";
const OPERATION_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) struct Manifest {
    pub(crate) name: String,
    pub(crate) version: String,
    path: PathBuf,
    directory: PathBuf,
    canonical_digest: String,
    discover: Argv,
    prepare: Argv,
    plan: Option<Argv>,
    pub(crate) original: Driver,
    pub(crate) port: Driver,
    /// The selected scenario engine; `None` runs the built-in exchange.
    pub(crate) engine: Option<Engine>,
    files: Bindings,
    locks: Bindings,
    originals: Bindings,
    pools: BTreeMap<String, String>,
}

pub(crate) struct Driver {
    pub(crate) name: String,
    pub(crate) version: String,
    /// `batch` or `sequence`: read only by the engine, never by the kernel.
    pub(crate) execution: String,
    /// Observation components declared in the `observations` slot.
    pub(crate) observations: Vec<String>,
    command: Argv,
    files: BTreeSet<String>,
    pub(crate) slots: Json,
    /// `initialize` bindings: this driver's files, resolved to absolute paths.
    pub(crate) bindings: Json,
    env: BTreeMap<String, String>,
    /// `x-attempt-log`: the driver appends one record per scenario attempt to the file
    /// named by `ATA_X_ATTEMPT_LOG`, and a selected engine's reply is checked against it.
    pub(crate) attempt_log: bool,
    config_digest: String,
}

/// A scenario engine component (`components.engines` entry), invoked as a command.
pub(crate) struct Engine {
    pub(crate) name: String,
    pub(crate) version: String,
    command: Argv,
    files: BTreeSet<String>,
    pub(crate) slots: Json,
    pub(crate) bindings: Json,
    config_digest: String,
}

type Bindings = BTreeMap<String, PathBuf>;

impl Manifest {
    pub(crate) fn read(path: PathBuf, expected: &str) -> Result<Self, String> {
        let json = wire::parse(&wire::read(&path)?)?;
        let fields = wire::fields(
            &json,
            &[
                "schema",
                "name",
                "version",
                "operations",
                "components",
                "files",
            ],
            &["lock_files", "required_commands"],
            true,
        )?;
        if fields["schema"] != SCHEMA {
            return Err("unsupported tool manifest schema".into());
        }
        if fields["name"] != expected || !wire::name(expected) {
            return Err(format!(
                "manifest name must match the installed name {expected:?}"
            ));
        }
        require_empty(fields.get("required_commands"), "required_commands")?;
        let directory = path
            .parent()
            .ok_or("manifest needs a parent directory")?
            .to_owned();
        let files = bindings(&fields["files"])?;
        let locks = fields
            .get("lock_files")
            .map(bindings)
            .transpose()?
            .unwrap_or_default();
        let operations = wire::fields(
            &fields["operations"],
            &["discover", "prepare"],
            &["context", "diagnose", "plan", "switch"],
            true,
        )?;
        let discover = operation(&operations["discover"], &directory, &files, &locks)?;
        let prepare = operation(&operations["prepare"], &directory, &files, &locks)?;
        let plan = operations
            .get("plan")
            .map(|plan| operation(plan, &directory, &files, &locks))
            .transpose()?;
        let components = wire::fields(
            &fields["components"],
            &["drivers"],
            &["generators", "verifiers", "engines", "engine"],
            true,
        )?;
        require_empty(components.get("generators"), "components.generators")?;
        require_empty(components.get("verifiers"), "components.verifiers")?;
        let engine = match (components.get("engines"), components.get("engine")) {
            (None, None) => None,
            (Some(engines), Some(selected)) => Some(select_engine(
                engines,
                wire::text(selected, "components.engine")?,
                &directory,
                &files,
            )?),
            _ => return Err("components.engines and components.engine occur together".into()),
        };
        let drivers = wire::fields(&components["drivers"], &["original", "port"], &[], true)?;
        let original = Driver::read(&drivers["original"], &directory, &files)
            .map_err(|err| format!("original driver: {err}"))?;
        let port = Driver::read(&drivers["port"], &directory, &files)
            .map_err(|err| format!("port driver: {err}"))?;
        if engine.is_some() && (original.execution != "batch" || port.execution != "batch") {
            return Err("a selected engine requires batch execution on both drivers".into());
        }
        let originals = fields
            .get("x-original-files")
            .map(bindings)
            .transpose()?
            .unwrap_or_default();
        if originals.values().any(|path| !relative(path)) {
            return Err("x-original-files paths must be relative to the session root".into());
        }
        let mut pools = BTreeMap::new();
        for (unit, binding) in fields
            .get("x-scenario-pools")
            .and_then(Json::as_object)
            .ok_or("expected an x-scenario-pools map of unit ids to file bindings")?
        {
            let binding = wire::text(binding, "scenario pool file binding")?;
            if !wire::name(unit) || !files.contains_key(binding) {
                return Err(format!(
                    "invalid unit or unknown pool binding for {unit:?}: {binding:?}"
                ));
            }
            pools.insert(unit.clone(), binding.to_owned());
        }
        Ok(Self {
            name: expected.to_owned(),
            version: wire::text(&fields["version"], "version")?.to_owned(),
            canonical_digest: wire::json_digest(&json)?,
            path,
            directory,
            discover,
            prepare,
            plan,
            original,
            port,
            engine,
            files,
            locks,
            originals,
            pools,
        })
    }

    pub(crate) fn discover(&self, session: &Json) -> Result<Json, String> {
        let reply = self.invoke("discover", &self.discover, session, None)?;
        let result = wire::fields(&reply, &["units"], &[], true)?;
        for unit in wire::list(&result["units"], "discovered units")? {
            self.pool(wire::text(unit, "unit id")?)?;
        }
        Ok(reply)
    }

    pub(crate) fn prepare(&self, session: &Json, unit: &str) -> Result<Bindings, String> {
        let reply = self.invoke("prepare", &self.prepare, session, Some(unit))?;
        let result = wire::fields(&reply, &["artifacts"], &[], true)?;
        let artifacts = bindings(&result["artifacts"])?;
        if artifacts.is_empty() || artifacts.values().any(|path| !relative(path)) {
            return Err("prepare must return artifact file paths relative to out".into());
        }
        Ok(artifacts)
    }

    /// Run the tool's `plan` operation and return its validated `ok` payload.
    pub(crate) fn plan(&self, session: &Json, unit: &str) -> Result<Json, String> {
        let command = self
            .plan
            .as_ref()
            .ok_or_else(|| format!("tool {:?} offers no plan operation", self.name))?;
        self.invoke("plan", command, session, Some(unit))
    }

    fn invoke(
        &self,
        operation: &str,
        command: &Argv,
        session: &Json,
        unit: Option<&str>,
    ) -> Result<Json, String> {
        self.ensure_current()?;
        self.ensure_files(operation, command)?;
        let mut request = json!({"operation":operation,"session":session});
        if let Some(unit) = unit {
            request["unit"] = json!(unit);
        }
        let output = operation::run(
            &mut command.command(&self.directory),
            operation,
            request,
            OPERATION_TIMEOUT,
            (operation == "plan").then_some(crate::contribution::MAX_REPLY_BYTES),
        )?;
        reply(operation, &output)
    }

    fn ensure_files(&self, operation: &str, command: &Argv) -> Result<(), String> {
        for path in command.file_paths() {
            if !self.directory.join(path).is_file() {
                return Err(format!(
                    "{operation} command file {} is missing",
                    path.display()
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn pool(&self, unit: &str) -> Result<PathBuf, String> {
        let key = self
            .pools
            .get(unit)
            .ok_or_else(|| format!("no scenario pool for unit {unit:?}"))?;
        Ok(self.directory.join(&self.files[key]))
    }

    pub(crate) fn command(&self, driver: &Driver) -> Command {
        let mut command = driver.command.command(&self.directory);
        command.envs(&driver.env);
        // The attempt log belongs to one engine invocation, never to an inherited setting.
        command.env_remove(ATTEMPT_LOG_ENV);
        command
    }

    /// The selected engine's command, in the manifest directory. The engine launches the
    /// driver in the engine's environment, so the driver's environment additions go here.
    pub(crate) fn engine_command(
        &self,
        engine: &Engine,
        driver: &Driver,
    ) -> Result<Command, String> {
        self.ensure_files("engine", &engine.command)?;
        let mut command = engine.command.command(&self.directory);
        command.envs(&driver.env);
        Ok(command)
    }

    /// The driver's argument vector with an absolute executable, and its working directory.
    /// A bare executable name is searched as the built-in launch would: on the driver's
    /// effective `PATH` (its `x-env` value, else the session's), with relative entries
    /// taken from the manifest directory, for an executable regular file.
    pub(crate) fn driver_launch(&self, driver: &Driver) -> Result<(Vec<String>, String), String> {
        self.ensure_files("driver", &driver.command)?;
        let command = driver.command.command(&self.directory);
        let program = Path::new(command.get_program());
        let executable = if program.is_absolute() {
            program.to_owned()
        } else {
            let search = driver
                .env
                .get("PATH")
                .map(std::ffi::OsString::from)
                .or_else(|| std::env::var_os("PATH"))
                .unwrap_or_default();
            std::env::split_paths(&search)
                .map(|dir| self.directory.join(dir).join(program))
                .find(|path| executable(path))
                .ok_or_else(|| format!("driver executable {} is not on PATH", program.display()))?
        };
        let utf8 = |text: &std::ffi::OsStr| {
            text.to_str()
                .map(str::to_owned)
                .ok_or("driver command must be UTF-8")
        };
        let argv = std::iter::once(executable.as_os_str())
            .chain(command.get_args())
            .map(utf8)
            .collect::<Result<_, _>>()?;
        Ok((argv, utf8(self.directory.as_os_str())?))
    }

    pub(crate) fn ensure_current(&self) -> Result<(), String> {
        let digest = wire::json_digest(&wire::parse(&wire::read(&self.path)?)?)?;
        if digest != self.canonical_digest {
            return Err("tool manifest changed after binding".into());
        }
        Ok(())
    }

    pub(crate) fn source_revision(&self, root: &Path, pool: &[u8]) -> Result<String, String> {
        let mut original = BTreeMap::new();
        hash_bindings(&mut original, &self.originals, root, "original.")?;
        for key in &self.original.files {
            original.insert(
                format!("file.{key}"),
                byte_digest(&self.directory.join(&self.files[key]))?,
            );
        }
        let mut revision = json!({"engine":"point/0", "driver":self.original.config_digest, "files":original, "scenario-pool":digest(pool)});
        if let Some(engine) = &self.engine {
            // The engine runs the original side too: its identity is part of the recording.
            let mut files = BTreeMap::new();
            for key in &engine.files {
                files.insert(
                    key.clone(),
                    byte_digest(&self.directory.join(&self.files[key]))?,
                );
            }
            revision["engine"] = json!({"name":engine.name, "version":engine.version,
                "config":engine.config_digest, "digest":wire::json_digest(&json!(files))?});
        }
        wire::json_digest(&revision)
    }

    pub(crate) fn target_revision(
        &self,
        out: &Path,
        artifacts: &Bindings,
    ) -> Result<String, String> {
        let mut bound = BTreeMap::new();
        hash_bindings(&mut bound, &self.files, &self.directory, "file.")?;
        hash_bindings(&mut bound, &self.locks, &self.directory, "lock.")?;
        hash_bindings(&mut bound, artifacts, out, "prepared.")?;
        wire::json_digest(
            &json!({"engine":"point/0", "manifest":self.canonical_digest, "bound":bound, "artifact-paths":artifacts}),
        )
    }
}

fn require_empty(value: Option<&Json>, field: &str) -> Result<(), String> {
    if let Some(value) = value {
        let entries = value
            .as_object()
            .ok_or_else(|| format!("{field} must be an object"))?;
        if !entries.is_empty() {
            return Err(format!(
                "{field} are not supported by the stage-1 tool adapter"
            ));
        }
    }
    Ok(())
}

impl Driver {
    fn read(json: &Json, directory: &Path, files: &Bindings) -> Result<Self, String> {
        let fields = wire::fields(
            json,
            &["name", "version", "execution", "command", "files", "slots"],
            &[],
            true,
        )?;
        let name = wire::text(&fields["name"], "driver name")?.to_owned();
        let execution = wire::text(&fields["execution"], "driver execution")?.to_owned();
        if !wire::name(&name) || crate::driver::protocol(&execution).is_none() {
            return Err("expected a named driver with batch or sequence execution".into());
        }
        let version = wire::text(&fields["version"], "driver version")?.to_owned();
        let command = Argv::read(&fields["command"])?;
        let (bound, resolved) = component_files(&fields["files"], directory, files, "driver")?;
        bound_command(&command, directory, bound.iter().map(|key| &files[key]))?;
        let slots = fields["slots"].clone();
        let slots_map = slots.as_object().ok_or("driver slots must be an object")?;
        let supported = slots_map
            .get("observations")
            .ok_or("driver must declare its observations")?;
        let mut observations = BTreeSet::new();
        for item in wire::list(supported, "declared observations")? {
            let item = wire::text(item, "observation")?;
            if !ata_types::scenario::is_component_name(item) || !observations.insert(item) {
                return Err(format!("invalid or repeated declared observation {item:?}"));
            }
        }
        if let Some(codec) = slots_map.get("value_codec") {
            let binding = wire::text(codec, "value_codec binding")?;
            if !bound.contains(binding) {
                return Err(format!(
                    "value_codec refers to unbound driver file {binding:?}"
                ));
            }
        }
        let mut env = BTreeMap::new();
        if let Some(vars) = fields.get("x-env") {
            for (key, value) in vars.as_object().ok_or("driver x-env must be an object")? {
                let value = value.as_str().ok_or("environment values must be strings")?;
                if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
                    return Err(format!("invalid environment variable {key:?}"));
                }
                env.insert(key.clone(), value.into());
            }
        }
        let attempt_log = match fields.get("x-attempt-log") {
            None => false,
            Some(flag) => flag
                .as_bool()
                .ok_or("driver x-attempt-log must be a boolean")?,
        };
        Ok(Self {
            name,
            version,
            execution,
            observations: observations.into_iter().map(str::to_owned).collect(),
            command,
            files: bound,
            slots,
            bindings: json!({"files": resolved, "lock_files": {}, "artifacts": {}}),
            env,
            attempt_log,
            config_digest: wire::json_digest(json)?,
        })
    }
}

impl Engine {
    fn read(name: &str, json: &Json, directory: &Path, files: &Bindings) -> Result<Self, String> {
        let fields = wire::fields(
            json,
            &["version", "command", "files"],
            &["slots", "inputs"],
            true,
        )?;
        if !wire::name(name) {
            return Err("invalid engine name".into());
        }
        require_empty(fields.get("inputs"), "engine inputs")?;
        let version = wire::text(&fields["version"], "engine version")?.to_owned();
        let command = Argv::read(&fields["command"])?;
        let (bound, resolved) = component_files(&fields["files"], directory, files, "engine")?;
        bound_command(&command, directory, bound.iter().map(|key| &files[key]))?;
        let slots = fields.get("slots").cloned().unwrap_or_else(|| json!({}));
        if !slots.is_object() {
            return Err("engine slots must be an object".into());
        }
        Ok(Self {
            name: name.to_owned(),
            version,
            command,
            files: bound,
            slots,
            bindings: json!({"files": resolved, "lock_files": {}, "artifacts": {}}),
            config_digest: wire::json_digest(json)?,
        })
    }
}

/// Validate every engine entry, but keep only the selected one: unselected engines never run.
fn select_engine(
    engines: &Json,
    selected: &str,
    directory: &Path,
    files: &Bindings,
) -> Result<Engine, String> {
    let mut chosen = None;
    for (name, entry) in engines
        .as_object()
        .ok_or("components.engines must be an object")?
    {
        let engine = Engine::read(name, entry, directory, files)
            .map_err(|err| format!("engine {name:?}: {err}"))?;
        if name == selected {
            chosen = Some(engine);
        }
    }
    chosen.ok_or_else(|| format!("selected engine {selected:?} is not in components.engines"))
}

/// A component's file binding keys and their resolved absolute paths (`bindings.files`).
fn component_files(
    list: &Json,
    directory: &Path,
    files: &Bindings,
    what: &str,
) -> Result<(BTreeSet<String>, Map<String, Json>), String> {
    let mut bound = BTreeSet::new();
    let mut resolved = Map::new();
    for item in wire::list(list, &format!("{what} files"))? {
        let key = wire::text(item, &format!("{what} file binding"))?;
        let path = files
            .get(key)
            .ok_or_else(|| format!("unknown {what} file binding {key:?}"))?;
        if !bound.insert(key.to_owned()) {
            return Err(format!("duplicate {what} file binding {key:?}"));
        }
        let path = directory.join(path);
        let path = path
            .to_str()
            .ok_or_else(|| format!("{what} file binding {key:?} path must be UTF-8"))?;
        resolved.insert(key.to_owned(), json!(path));
    }
    if bound.is_empty() {
        return Err(format!("{what} files must not be empty"));
    }
    Ok((bound, resolved))
}

/// Decode a one-object command reply: the `ok` payload, or the command's `error`.
pub(crate) fn reply(operation: &str, output: &[u8]) -> Result<Json, String> {
    let mut reply =
        wire::parse(output).map_err(|err| format!("invalid {operation} reply: {err}"))?;
    let members = wire::fields(&reply, &[], &["ok", "error"], true)?;
    match (members.contains_key("ok"), members.get("error")) {
        (true, None) => Ok(reply["ok"].take()),
        (false, Some(error)) => {
            let error = wire::fields(error, &["code", "message"], &[], true)?;
            let code = wire::text(&error["code"], "operation error code")?;
            if !wire::name(code) {
                return Err(format!("invalid {operation} error code {code:?}"));
            }
            let msg = wire::text(&error["message"], "operation error message")?;
            Err(format!("{operation}: {code}: {msg}"))
        }
        _ => Err(format!(
            "{operation} reply must contain exactly one of ok or error"
        )),
    }
}

fn bindings(value: &Json) -> Result<Bindings, String> {
    value
        .as_object()
        .ok_or("file bindings must be an object")?
        .iter()
        .map(|(name, value)| {
            if !wire::name(name) {
                return Err(format!("invalid file binding name {name:?}"));
            }
            Ok((name.clone(), wire::path(value, name)?))
        })
        .collect()
}

fn operation(
    value: &Json,
    directory: &Path,
    files: &Bindings,
    locks: &Bindings,
) -> Result<Argv, String> {
    let fields = wire::fields(value, &["mode", "command"], &[], true)?;
    if !matches!(fields["mode"].as_str(), Some("own" | "default")) {
        return Err("stage-1 tool operations require own or default command mode".into());
    }
    let command = Argv::read(&fields["command"])?;
    bound_command(&command, directory, files.values().chain(locks.values()))?;
    Ok(command)
}

fn bound_command<'a>(
    command: &Argv,
    directory: &Path,
    files: impl Iterator<Item = &'a PathBuf> + Clone,
) -> Result<(), String> {
    for path in command.file_paths() {
        let resolved = directory.join(path);
        if !files.clone().any(|file| directory.join(file) == resolved) {
            return Err(format!(
                "command path {} has no file binding",
                path.display()
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable(path: &Path) -> bool {
    path.is_file()
}

fn relative(path: &Path) -> bool {
    path.components()
        .all(|part| matches!(part, Component::Normal(_)))
}

fn byte_digest(path: &Path) -> Result<String, String> {
    wire::read(path).map(digest)
}

fn hash_bindings(
    bound: &mut BTreeMap<String, String>,
    files: &Bindings,
    root: &Path,
    prefix: &str,
) -> Result<(), String> {
    for (key, path) in files {
        bound.insert(format!("{prefix}{key}"), byte_digest(&root.join(path))?);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
