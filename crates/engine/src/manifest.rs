use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

use ata_types::json::{
    digest,
    serde_json::{Value as Json, json},
};

use crate::{
    adapter::COMPONENTS,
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
    pub(crate) original: Driver,
    pub(crate) port: Driver,
    files: Bindings,
    locks: Bindings,
    originals: Bindings,
    pools: BTreeMap<String, String>,
}

pub(crate) struct Driver {
    pub(crate) name: String,
    pub(crate) version: String,
    command: Argv,
    files: BTreeSet<String>,
    pub(crate) slots: Json,
    env: BTreeMap<String, String>,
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
        let components = wire::fields(
            &fields["components"],
            &["drivers"],
            &["generators", "verifiers", "engines", "engine"],
            true,
        )?;
        require_empty(components.get("generators"), "components.generators")?;
        require_empty(components.get("verifiers"), "components.verifiers")?;
        if components.contains_key("engine") || components.contains_key("engines") {
            return Err(
                "selecting another scenario engine is not supported by the stage-1 tool adapter"
                    .into(),
            );
        }
        let drivers = wire::fields(&components["drivers"], &["original", "port"], &[], true)?;
        let original = Driver::read(&drivers["original"], &directory, &files, &locks)
            .map_err(|err| format!("original driver: {err}"))?;
        let port = Driver::read(&drivers["port"], &directory, &files, &locks)
            .map_err(|err| format!("port driver: {err}"))?;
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
            original,
            port,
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

    fn invoke(
        &self,
        operation: &str,
        command: &Argv,
        session: &Json,
        unit: Option<&str>,
    ) -> Result<Json, String> {
        self.ensure_current()?;
        for path in command.file_paths() {
            if !self.directory.join(path).is_file() {
                return Err(format!(
                    "{operation} command file {} is missing",
                    path.display()
                ));
            }
        }
        let mut request = json!({"operation":operation,"session":session});
        if let Some(unit) = unit {
            request["unit"] = json!(unit);
        }
        let output = operation::run(
            &mut command.command(&self.directory),
            operation,
            request,
            OPERATION_TIMEOUT,
        )?;
        let mut reply =
            wire::parse(&output).map_err(|err| format!("invalid {operation} reply: {err}"))?;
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
        command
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
            let (role, path) = match self.files.get(key) {
                Some(path) => ("file", path),
                None => ("lock", &self.locks[key]),
            };
            original.insert(
                format!("{role}.{key}"),
                byte_digest(&self.directory.join(path))?,
            );
        }
        wire::json_digest(
            &json!({"adapter":"call-case/0", "driver":self.original.config_digest, "files":original, "scenario-pool":digest(pool)}),
        )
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
            &json!({"adapter":"call-case/0", "manifest":self.canonical_digest, "bound":bound, "artifact-paths":artifacts}),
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
    fn read(
        json: &Json,
        directory: &Path,
        files: &Bindings,
        locks: &Bindings,
    ) -> Result<Self, String> {
        let fields = wire::fields(
            json,
            &["name", "version", "execution", "command", "files", "slots"],
            &[],
            true,
        )?;
        let name = wire::text(&fields["name"], "driver name")?.to_owned();
        if !wire::name(&name) || fields["execution"] != "batch" {
            return Err("expected a named driver with batch execution".into());
        }
        let version = wire::text(&fields["version"], "driver version")?.to_owned();
        let command = Argv::read(&fields["command"])?;
        let mut bound = BTreeSet::new();
        for item in wire::list(&fields["files"], "driver files")? {
            let key = wire::text(item, "driver file binding")?;
            match (files.contains_key(key), locks.contains_key(key)) {
                (false, false) => return Err(format!("unknown driver file binding {key:?}")),
                (true, true) => return Err(format!("ambiguous driver file binding {key:?}")),
                _ if !bound.insert(key.to_owned()) => {
                    return Err(format!("duplicate driver file binding {key:?}"));
                }
                _ => (),
            }
        }
        if bound.is_empty() {
            return Err("driver files must not be empty".into());
        }
        bound_command(
            &command,
            directory,
            bound
                .iter()
                .filter_map(|key| files.get(key).or_else(|| locks.get(key))),
        )?;
        let mut slots = fields["slots"].clone();
        let slots_map = slots
            .as_object_mut()
            .ok_or("driver slots must be an object")?;
        let supported = slots_map
            .remove("observations")
            .ok_or("driver must declare its observations")?;
        let mut observations = BTreeSet::new();
        for item in wire::list(&supported, "declared observations")? {
            let item = wire::text(item, "observation")?;
            if !(item == "result" || ata_types::trace::is_observation_name(item))
                || !observations.insert(item)
            {
                return Err(format!("invalid or repeated declared observation {item:?}"));
            }
        }
        if let Some(missing) = COMPONENTS.iter().find(|name| !observations.contains(*name)) {
            return Err(format!(
                "driver is missing declared observation {missing:?}"
            ));
        }
        if let Some(codec) = slots_map.get_mut("value_codec") {
            let binding = wire::text(codec, "value_codec binding")?;
            if !bound.contains(binding) {
                return Err(format!(
                    "value_codec refers to unbound driver file {binding:?}"
                ));
            }
            let path = files
                .get(binding)
                .or_else(|| locks.get(binding))
                .expect("validated binding");
            *codec = json!(
                directory
                    .join(path)
                    .to_str()
                    .ok_or("value_codec path must be UTF-8")?
            );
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
        Ok(Self {
            name,
            version,
            command,
            files: bound,
            slots,
            env,
            config_digest: wire::json_digest(json)?,
        })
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
