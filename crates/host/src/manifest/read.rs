//! Reading a tool manifest: its JSON parsed into the validated `Manifest`, `Driver` and `Checker`.

use super::*;

impl Manifest {
    pub(crate) fn read(
        path: PathBuf,
        expected: Option<&str>,
        target: Option<&str>,
    ) -> Result<Self, String> {
        let json = json::parse(&json::read(&path)?)?;
        validate_plain(&json)?;
        let fields = json::fields(
            &json,
            &[
                "schema",
                "name",
                "version",
                "operations",
                "sources",
                "targets",
                "files",
                "scenario_pools",
            ],
            &["lock_files", "required_commands", "original_files"],
            true,
        )?;
        if fields["schema"] != SCHEMA {
            return Err("unsupported tool manifest schema".into());
        }
        let manifest_name = json::text(&fields["name"], "manifest name")?;
        if let Some(expected) = expected {
            if manifest_name != expected || !is_name(expected) {
                return Err(format!(
                    "manifest name must match the installed name {expected:?}"
                ));
            }
        } else if !is_name(manifest_name) {
            return Err(format!("invalid manifest name {manifest_name:?}"));
        }
        require_empty(fields.get("required_commands"), "required_commands")?;
        let directory = path
            .parent()
            .ok_or("manifest needs a parent directory")?
            .to_owned();
        let mut bound_rel_paths = BTreeSet::new();
        let files = bindings(
            &fields["files"],
            Some(&directory),
            Some(&mut bound_rel_paths),
        )?;
        let locks = fields
            .get("lock_files")
            .map(|value| bindings(value, Some(&directory), Some(&mut bound_rel_paths)))
            .transpose()?
            .unwrap_or_default();
        let operations = json::fields(&fields["operations"], &["discover"], &["context"], false)?;
        let operation = |name: &str| {
            operations
                .get(name)
                .map(|entry| operation_entry(entry, name == "context", &directory, &files, &locks))
                .transpose()
                .map_err(|err| format!("{name} operation: {err}"))
        };
        let discover = operation("discover")?.expect("required operation");
        let context = operation("context")?;

        let raw_sources = fields["sources"]
            .as_object()
            .ok_or("sources must be an object")?;
        if raw_sources.is_empty() {
            return Err("sources must declare at least one source".into());
        }
        let mut sources = BTreeMap::new();
        for (source_name, source_value) in raw_sources {
            if !is_name(source_name) {
                return Err(format!("invalid source name {source_name:?}"));
            }
            let source_fields = json::fields(source_value, &["driver"], &[], true)
                .map_err(|err| format!("source {source_name:?}: {err}"))?;
            let driver = Driver::read(&source_fields["driver"], &directory, &files, &locks)
                .map_err(|err| format!("source {source_name:?} driver: {err}"))?;
            if !driver.artifacts.is_empty() {
                return Err(format!(
                    "source {source_name:?} driver: inputs cannot name prepared artifacts"
                ));
            }
            sources.insert(source_name.clone(), driver);
        }

        let targets = fields["targets"]
            .as_object()
            .ok_or("targets must be an object")?;
        if let Some(name) = targets.keys().find(|name| !is_name(name)) {
            return Err(format!("invalid target name {name:?}"));
        }
        let declared = || targets.keys().cloned().collect::<Vec<_>>().join(", ");
        let target_name = match target {
            Some(name) if targets.contains_key(name) => name.to_owned(),
            Some(name) => {
                return Err(format!(
                    "target {name:?} is not declared; declared targets: {}",
                    declared()
                ));
            }
            None if targets.len() == 1 => targets.keys().next().expect("one target").clone(),
            None if targets.is_empty() => return Err("targets must declare a target".into()),
            None => {
                return Err(format!(
                    "the manifest declares several targets; choose one of: {}",
                    declared()
                ));
            }
        };
        let section = json::fields(
            &targets[&target_name],
            &["prepare", "driver"],
            &["checkers", "files", "lock_files", "sources", "policy"],
            true,
        )
        .map_err(|err| format!("target {target_name:?}: {err}"))?;
        let in_target = |err: String| format!("target {target_name:?}: {err}");
        let target_policy = section
            .get("policy")
            .map(read_policy_defaults)
            .transpose()
            .map_err(|err| in_target(format!("policy: {err}")))?;
        let mut accepted_sources = BTreeMap::new();
        if let Some(accepted) = section.get("sources") {
            let accepted = accepted
                .as_object()
                .ok_or_else(|| in_target("sources must be an object".into()))?;
            for (name, combination) in accepted {
                if !sources.contains_key(name) {
                    return Err(in_target(format!(
                        "sources names undeclared source {name:?}"
                    )));
                }
                let combo =
                    json::fields(combination, &[], &["compare", "may_differ", "policy"], true)
                        .map_err(|err| in_target(format!("source {name:?}: {err}")))?;
                let compare = combo
                    .get("compare")
                    .map(CompareSettings::from_json)
                    .transpose()
                    .map_err(|err| in_target(format!("source {name:?}: compare: {err}")))?;
                let may_differ = combo
                    .get("may_differ")
                    .map(read_may_differ)
                    .transpose()
                    .map_err(|err| in_target(format!("source {name:?}: may_differ: {err}")))?
                    .unwrap_or_default();
                let policy = combo
                    .get("policy")
                    .map(read_policy_defaults)
                    .transpose()
                    .map_err(|err| in_target(format!("source {name:?}: policy: {err}")))?;
                accepted_sources.insert(
                    name.clone(),
                    SourceCombination {
                        compare,
                        may_differ,
                        policy,
                    },
                );
            }
            if accepted_sources.is_empty() {
                return Err(in_target(
                    "sources must accept at least one declared source".into(),
                ));
            }
        } else {
            for name in sources.keys() {
                accepted_sources.insert(name.clone(), SourceCombination::default());
            }
        }
        let mut visible = |member: &str, top: &Bindings| -> Result<Bindings, String> {
            let mut merged = top.clone();
            let Some(value) = section.get(member) else {
                return Ok(merged);
            };
            for (key, path) in
                bindings(value, Some(&directory), Some(&mut bound_rel_paths)).map_err(in_target)?
            {
                if merged.insert(key.clone(), path).is_some() {
                    return Err(in_target(format!(
                        "{member} key {key:?} repeats a top-level key"
                    )));
                }
            }
            Ok(merged)
        };
        let visible_files = visible("files", &files)?;
        let visible_locks = visible("lock_files", &locks)?;
        let prepare = operation_entry(
            &section["prepare"],
            false,
            &directory,
            &visible_files,
            &visible_locks,
        )
        .map_err(|err| in_target(format!("prepare operation: {err}")))?;
        let target = Driver::read(
            &section["driver"],
            &directory,
            &visible_files,
            &visible_locks,
        )
        .map_err(|err| in_target(format!("driver: {err}")))?;
        let checkers = section
            .get("checkers")
            .map(|entries| read_checkers(entries, &directory, &visible_files, &visible_locks))
            .transpose()
            .map_err(in_target)?
            .unwrap_or_default();
        let originals = fields
            .get("original_files")
            .map(|value| bindings(value, None, None))
            .transpose()?
            .unwrap_or_default();
        let single_source =
            (sources.len() == 1).then(|| sources.keys().next().expect("nonempty sources").clone());
        let mut pools = BTreeMap::new();
        for (unit, entry) in fields["scenario_pools"]
            .as_object()
            .ok_or("expected a scenario_pools map of unit ids to file bindings")?
        {
            if !is_name(unit) {
                return Err(format!("invalid unit name in scenario_pools: {unit:?}"));
            }
            let (binding, source) = if let Some(binding) = entry.as_str() {
                let Some(source) = &single_source else {
                    return Err(format!(
                        "scenario_pools entry for {unit:?} must specify {{\"pool\", \"source\"}} when multiple sources are declared"
                    ));
                };
                if binding.is_empty() {
                    return Err(format!(
                        "scenario pool file binding for {unit:?} must be a nonempty string"
                    ));
                }
                (binding.to_owned(), source.clone())
            } else if entry.is_object() {
                let obj = json::fields(entry, &["pool", "source"], &[], true)
                    .map_err(|err| format!("scenario_pools[{unit:?}]: {err}"))?;
                let binding = json::text(&obj["pool"], "scenario pool file binding")?.to_owned();
                let source = json::text(&obj["source"], "scenario pool source")?.to_owned();
                if !sources.contains_key(&source) {
                    return Err(format!(
                        "scenario_pools[{unit:?}] names undeclared source {source:?}"
                    ));
                }
                (binding, source)
            } else {
                return Err(format!(
                    "scenario_pools[{unit:?}] must be a file binding name or {{\"pool\", \"source\"}} object"
                ));
            };
            if !files.contains_key(&binding) {
                return Err(format!(
                    "invalid unit or unknown pool binding for {unit:?}: {binding:?}"
                ));
            }
            pools.insert(unit.clone(), PoolEntry { binding, source });
        }
        // Only the manifest view is parsed, so this covers exactly its commands.
        let names_host = [&discover, &prepare]
            .into_iter()
            .chain(&context)
            .any(Operation::names_host)
            || sources
                .values()
                .chain(std::iter::once(&target))
                .any(|driver| driver.command.names_host())
            || checkers
                .values()
                .any(|checker| checker.command.names_host());
        let host = names_host.then(host_command::executable).transpose()?;
        let version = json::text(&fields["version"], "version")?.to_owned();
        let name = manifest_name.to_owned();
        Ok(Self {
            name,
            version,
            sources,
            view_digest: view_digest(json, &target_name)?,
            target_name,
            target_policy,
            accepted_sources,
            path,
            directory,
            discover,
            prepare,
            context,
            target,
            checkers,
            files: visible_files,
            locks: visible_locks,
            bound_rel_paths,
            originals,
            pools,
            host,
        })
    }
}

impl Driver {
    pub(super) fn read(
        json: &Json,
        directory: &Path,
        files: &Bindings,
        locks: &Bindings,
    ) -> Result<Self, String> {
        let fields = json::fields(
            json,
            &["name", "version", "execution", "command", "files"],
            &["slots", "inputs"],
            true,
        )?;
        let name = json::text(&fields["name"], "driver name")?.to_owned();
        let execution = json::text(&fields["execution"], "driver execution")?.to_owned();
        if !is_name(&name) || crate::driver::protocol(&execution).is_none() {
            return Err("expected a named driver with batch or sequence execution".into());
        }
        let version = json::text(&fields["version"], "driver version")?.to_owned();
        let (mut bound, mut resolved) =
            component_files(&fields["files"], files, "driver", &fields["command"])?;
        let inputs = match fields.get("inputs") {
            None => Inputs::default(),
            Some(inputs) => read_inputs(inputs, files, locks, "driver")?,
        };
        for key in inputs.files {
            resolved.insert(key.clone(), json!(utf8_path(&files[&key], &key)?));
            bound.insert(key);
        }
        let mut resolved_locks = Map::new();
        for key in &inputs.lock_files {
            resolved_locks.insert(key.clone(), json!(utf8_path(&locks[key], key)?));
        }
        let command = Argv::read(
            &fields["command"],
            directory,
            &Scope {
                files: bound
                    .iter()
                    .map(|key| (key.as_str(), &files[key]))
                    .collect(),
                paths: Vec::new(),
                artifacts: Some(&inputs.artifacts),
            },
        )?;
        let slots = fields.get("slots").cloned().unwrap_or_else(|| json!({}));
        let slots_map = slots.as_object().ok_or("driver slots must be an object")?;
        let mut observations = BTreeSet::new();
        if let Some(supported) = slots_map.get("observations") {
            for item in json::list(supported, "declared observations")? {
                let item = json::text(item, "observation")?;
                if !ata_types::scenario::is_component_name(item) || !observations.insert(item) {
                    return Err(format!("invalid or repeated declared observation {item:?}"));
                }
            }
        }
        if let Some(codec) = slots_map.get("value_codec") {
            let binding = json::text(codec, "value_codec binding")?;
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
                let key = if cfg!(windows) && key.eq_ignore_ascii_case("PATH") {
                    "PATH"
                } else {
                    key
                };
                if env.insert(key.to_owned(), value.into()).is_some() {
                    return Err(format!("duplicate environment variable {key:?}"));
                }
            }
        }
        // Use the process builder's Windows key equivalence, not a second case-folding rule.
        if cfg!(windows) && Command::new("").envs(&env).get_envs().count() != env.len() {
            return Err("driver x-env has duplicate case-insensitive names on Windows".into());
        }
        Ok(Self {
            name,
            version,
            execution,
            observations: observations.into_iter().map(str::to_owned).collect(),
            command,
            files: bound,
            locks: inputs.lock_files,
            artifacts: inputs.artifacts,
            slots,
            bindings: json!({"files": resolved, "lock_files": resolved_locks, "artifacts": {}}),
            env,
            config_digest: json::json_digest(json)?,
        })
    }
}

impl Checker {
    pub(super) fn read(
        name: &str,
        json: &Json,
        directory: &Path,
        files: &Bindings,
        locks: &Bindings,
    ) -> Result<Self, String> {
        if !is_name(name) {
            return Err("invalid checker name".into());
        }
        let fields = json::fields(
            json,
            &["version", "command", "files"],
            &["slots", "inputs", "kind", "optional", "scenarios", "bound"],
            true,
        )?;
        let version = json::text(&fields["version"], "checker version")?.to_owned();
        let kind = match fields.get("kind") {
            None => format!("x-{name}"),
            Some(value) => {
                let kind = json::text(value, "checker kind")?;
                if kind != "differential" && !json::is_extension_name(kind) {
                    return Err(format!(
                        "checker kind must be \"differential\" or an x- extension name, got {kind:?}"
                    ));
                }
                kind.to_owned()
            }
        };
        let optional = match fields.get("optional") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or("checker optional must be a boolean")?,
        };
        let scenarios = match fields.get("scenarios") {
            None => CheckScenarios::Selection,
            Some(Json::String(s)) if s == "selection" => CheckScenarios::Selection,
            Some(Json::Array(items)) if !items.is_empty() => {
                let mut ids = Vec::with_capacity(items.len());
                let mut seen = BTreeSet::new();
                for item in items {
                    let id = item
                        .as_str()
                        .filter(|s| json::is_digest(s))
                        .ok_or("checker scenarios entries must be sha256 digests")?;
                    if !seen.insert(id) {
                        return Err(format!("duplicate checker scenario id {id:?}"));
                    }
                    ids.push(id.to_owned());
                }
                CheckScenarios::Explicit(ids)
            }
            Some(_) => {
                return Err(
                    "checker scenarios must be \"selection\" or a non-empty array of unique sha256 digests"
                        .into(),
                );
            }
        };
        let (bound, _) = component_files(&fields["files"], files, "checker", &fields["command"])?;
        let inputs = match fields.get("inputs") {
            None => Inputs::default(),
            Some(inputs) => read_inputs(inputs, files, locks, "checker")?,
        };
        let bound_explicit = fields.get("bound").is_some();
        let bound_keys = match fields.get("bound") {
            None => {
                let mut keys = Vec::new();
                for key in &inputs.files {
                    keys.push(format!("file.{key}"));
                }
                for key in &inputs.lock_files {
                    keys.push(format!("lock.{key}"));
                }
                for key in &inputs.artifacts {
                    keys.push(format!("prepared.{key}"));
                }
                keys.push("target-artifact".to_owned());
                keys
            }
            Some(raw_bound) => {
                let items = json::list(raw_bound, "checker bound")?;
                let mut keys = Vec::with_capacity(items.len());
                let mut seen = BTreeSet::new();
                for item in items {
                    let key = item
                        .as_str()
                        .filter(|k| is_binding_key(k))
                        .ok_or_else(|| format!("invalid checker binding key {item}"))?;
                    if !seen.insert(key) {
                        return Err(format!("duplicate checker binding key {key:?}"));
                    }
                    keys.push(key.to_owned());
                }
                keys
            }
        };
        let command = Argv::read(
            &fields["command"],
            directory,
            &Scope {
                files: bound
                    .iter()
                    .chain(&inputs.files)
                    .map(|key| (key.as_str(), &files[key]))
                    .collect(),
                paths: Vec::new(),
                artifacts: None,
            },
        )?;
        let slots = fields.get("slots").cloned().unwrap_or_else(|| json!({}));
        if !slots.is_object() {
            return Err("checker slots must be an object".into());
        }
        Ok(Self {
            name: name.to_owned(),
            version,
            kind,
            optional,
            scenarios,
            bound: bound_keys,
            bound_explicit,
            command,
            files: bound,
            input_files: inputs.files,
            input_locks: inputs.lock_files,
            input_artifacts: inputs.artifacts,
            slots,
            entry: json.clone(),
        })
    }
}

/// A component's declared `inputs` (tool protocol §2.2).
#[derive(Default)]
struct Inputs {
    files: BTreeSet<String>,
    lock_files: BTreeSet<String>,
    artifacts: BTreeSet<String>,
}

fn read_policy_defaults(value: &Json) -> Result<ToolPolicyDefaults, String> {
    let fields = json::fields(value, &[], &["hidden_count", "sealed", "copy_scan"], true)?;
    let hidden_count = match fields.get("hidden_count") {
        None => None,
        Some(v) => Some(
            safe_uint(v)
                .ok_or_else(|| "hidden_count must be a nonnegative safe integer".to_owned())?,
        ),
    };
    let sealed = match fields.get("sealed") {
        None => None,
        Some(v) => {
            let sfields = json::fields(v, &[], &["batch_size", "strict_batch_size"], true)
                .map_err(|err| format!("sealed: {err}"))?;
            let batch_size = match sfields.get("batch_size") {
                None => None,
                Some(n) => Some(safe_uint(n).ok_or_else(|| {
                    "sealed: batch_size must be a nonnegative safe integer".to_owned()
                })?),
            };
            let strict_batch_size = match sfields.get("strict_batch_size") {
                None => None,
                Some(n) => Some(safe_uint(n).ok_or_else(|| {
                    "sealed: strict_batch_size must be a nonnegative safe integer".to_owned()
                })?),
            };
            Some(ToolSealedDefaults {
                batch_size,
                strict_batch_size,
            })
        }
    };
    let copy_scan = match fields.get("copy_scan") {
        None => None,
        Some(v) => {
            let cfields = json::fields(v, &[], &["enabled", "ignore"], true)
                .map_err(|err| format!("copy_scan: {err}"))?;
            let enabled = match cfields.get("enabled") {
                None => None,
                Some(b) => Some(
                    b.as_bool()
                        .ok_or_else(|| "copy_scan: enabled must be a boolean".to_owned())?,
                ),
            };
            let ignore = match cfields.get("ignore") {
                None => None,
                Some(raw_ignore) => {
                    let items = raw_ignore.as_array().ok_or_else(|| {
                        "copy_scan: ignore must be an array of strings".to_owned()
                    })?;
                    let mut list = Vec::with_capacity(items.len());
                    let mut seen = BTreeSet::new();
                    for item in items {
                        let entry = item.as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
                            "copy_scan: ignore entries must be non-empty strings".to_owned()
                        })?;
                        if !seen.insert(entry) {
                            return Err(format!("copy_scan: duplicate ignore entry {entry:?}"));
                        }
                        list.push(entry.to_owned());
                    }
                    Some(list)
                }
            };
            Some(ToolCopyScanDefaults { enabled, ignore })
        }
    };
    Ok(ToolPolicyDefaults {
        hidden_count,
        sealed,
        copy_scan,
    })
}

fn read_may_differ(value: &Json) -> Result<Vec<Rule>, String> {
    let entries = value
        .as_object()
        .ok_or("may_differ must be an object mapping rule ids to paths")?;
    let mut rules = Vec::with_capacity(entries.len());
    for (id, raw_path) in entries {
        if !is_name(id) {
            return Err(format!("invalid may_differ rule id {id:?}"));
        }
        let path_str = raw_path
            .as_str()
            .ok_or_else(|| format!("may_differ.{id}: path must be a string"))?;
        let path =
            ContractPath::parse(path_str).map_err(|err| format!("may_differ.{id}: {err}"))?;
        if path.segments.is_empty() {
            return Err(format!(
                "may_differ.{id}: may-differ cannot select a whole point root"
            ));
        }
        rules.push(Rule::may_differ(id, path));
    }
    Ok(rules)
}

fn read_checkers(
    checkers: &Json,
    directory: &Path,
    files: &Bindings,
    locks: &Bindings,
) -> Result<BTreeMap<String, Checker>, String> {
    let mut map = BTreeMap::new();
    for (name, entry) in checkers.as_object().ok_or("checkers must be an object")? {
        let checker = Checker::read(name, entry, directory, files, locks)
            .map_err(|err| format!("checker {name:?}: {err}"))?;
        map.insert(name.clone(), checker);
    }
    Ok(map)
}

fn read_inputs(
    inputs: &Json,
    files: &Bindings,
    locks: &Bindings,
    component: &str,
) -> Result<Inputs, String> {
    let fields = json::fields(inputs, &[], &["files", "lock_files", "artifacts"], true)?;
    let names = |member: &str, what: &str, known: Option<&Bindings>| match fields.get(member) {
        None => Ok(BTreeSet::new()),
        Some(list) => input_names(list, &format!("{component} input {what} binding"), known),
    };
    Ok(Inputs {
        files: names("files", "file", Some(files))?,
        lock_files: names("lock_files", "lock_file", Some(locks))?,
        artifacts: names("artifacts", "artifact", None)?,
    })
}

fn input_names(
    list: &Json,
    what: &str,
    known: Option<&Bindings>,
) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    for item in json::list(list, what)? {
        let key = json::text(item, what)?;
        if !is_name(key) {
            return Err(format!("invalid {what} name {key:?}"));
        }
        if let Some(known) = known
            && !known.contains_key(key)
        {
            return Err(format!("unknown {what} {key:?}"));
        }
        if !names.insert(key.to_owned()) {
            return Err(format!("duplicate {what} {key:?}"));
        }
    }
    Ok(names)
}

/// A component's file binding keys and their resolved absolute paths (`bindings.files`). Only
/// a host command (tool protocol §2.4) may bind no file: the host identity takes their place.
fn component_files(
    list: &Json,
    files: &Bindings,
    what: &str,
    command: &Json,
) -> Result<(BTreeSet<String>, Map<String, Json>), String> {
    let mut bound = BTreeSet::new();
    let mut resolved = Map::new();
    for item in json::list(list, &format!("{what} files"))? {
        let key = json::text(item, &format!("{what} file binding"))?;
        let path = files
            .get(key)
            .ok_or_else(|| format!("unknown {what} file binding {key:?}"))?;
        if !bound.insert(key.to_owned()) {
            return Err(format!("duplicate {what} file binding {key:?}"));
        }
        let path = path
            .to_str()
            .ok_or_else(|| format!("{what} file binding {key:?} path must be UTF-8"))?;
        resolved.insert(key.to_owned(), json!(path));
    }
    if bound.is_empty() && !host_command::named_by(command) {
        return Err(format!("{what} files must not be empty"));
    }
    Ok((bound, resolved))
}

pub(super) fn bindings(
    value: &Json,
    directory: Option<&Path>,
    rel_paths: Option<&mut BTreeSet<String>>,
) -> Result<Bindings, String> {
    let mut rel_paths = rel_paths;
    value
        .as_object()
        .ok_or("file bindings must be an object")?
        .iter()
        .map(|(name, value)| {
            if !is_name(name) {
                return Err(format!("invalid file binding name {name:?}"));
            }
            let text = json::text(value, name)?;
            let path = match directory {
                Some(directory) => json::manifest_path(directory, text),
                None => json::reply_path(text),
            }?;
            if let Some(set) = rel_paths.as_deref_mut() {
                set.insert(text.to_owned());
            }
            Ok((name.clone(), path))
        })
        .collect()
}

fn require_empty(value: Option<&Json>, field: &str) -> Result<(), String> {
    if let Some(value) = value {
        let entries = value
            .as_object()
            .ok_or_else(|| format!("{field} must be an object"))?;
        if !entries.is_empty() {
            return Err(format!("{field} are not supported"));
        }
    }
    Ok(())
}
