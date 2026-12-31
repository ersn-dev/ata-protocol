//! The manifest that `ata start` writes for two command lines: which folder belongs to which
//! program, what both of them get, and how the command driver starts them.

use std::{
    collections::BTreeSet,
    env, fs,
    path::{Component, Path, PathBuf},
};

use ata_host::{
    STRIPPED_ENV,
    folder::{overlap, slash_path},
    search_path,
};
use ata_types::{
    api::ApiError,
    json::serde_json::{Map, Value as Json, json},
};

use super::Commands;
use crate::diff::{inside, invalid, join, leaves, matches, split, value_start};

/// The folder for the files that `ata start` writes.
pub(super) const FOLDER: &str = "ata";
pub(crate) const MANIFEST: &str = "ata/ata-manifest.json";
pub(super) const POOL: &str = "ata/inputs.jsonl";
/// The only unit and the only source of a manifest written here.
pub(crate) const UNIT: &str = "main";
pub(super) const SOURCE: &str = "old";
/// The name of every manifest written here.
pub(super) const NAME: &str = "migration";
/// What the driver observes of every run.
pub(super) const OBSERVED: [&str; 4] = ["stdout", "stderr", "exit_code", "changed_files"];
/// The member that a person may add to a manifest written here.
const NOTE: &str = "note";
/// Caches that a program makes by itself. Folders such as `node_modules` are not here: what is
/// left out is not copied, and programs need them.
const CACHES: [&str; 4] = ["__pycache__", ".mypy_cache", ".pytest_cache", ".ruff_cache"];
/// Folders that no program can have for itself.
const RESERVED: [&str; 3] = [".ata", ".git", FOLDER];

/// What two command lines come to. Paths are relative to the project folder, with `/`.
#[derive(Debug)]
pub(super) struct Plan {
    /// The folder or the only file of the old program.
    pub(super) old: String,
    /// The folder of the new program, which need not exist yet.
    pub(super) new: String,
    /// What both programs get.
    pub(super) shared: Vec<String>,
    /// The variables that are passed on.
    pub(super) pass_env: Vec<String>,
    pub(super) manifest: Json,
}

impl Plan {
    /// Read the commands. Stops instead of guessing when they do not say which files belong to
    /// which program. Writes nothing.
    pub(super) fn new(root: &Path, commands: &Commands) -> Result<Self, ApiError> {
        if commands.memory_mb > super::MAX_MEMORY_MB {
            return Err(invalid(format!(
                "--memory-mb must be at most {}",
                super::MAX_MEMORY_MB
            )));
        }
        let mut shared = Vec::new();
        for text in &commands.shared {
            expand(root, text, &mut shared)?;
        }
        let pass_env = pass_env(&commands.pass_env)?;
        let old_program = Program::read(root, "old", &commands.old)?;
        let new_program = Program::read(root, "new", &commands.new)?;
        let old = old_program.folder(root, commands.old_dir.as_deref(), &shared)?;
        let new = new_program.folder(root, commands.new_dir.as_deref(), &shared)?;
        if one_holds_the_other(&old, &new) {
            return Err(invalid(format!(
                "the old program is {old} and the new one {new}: one holds the other, and the new program must not receive the old one. Put the new one in a folder of its own, or name them with --old-dir (a folder or one file) and --new-dir (a folder)"
            )));
        }
        for path in &shared {
            let program = [&old, &new]
                .into_iter()
                .find(|program| one_holds_the_other(&path.path, program));
            if let Some(program) = program
                && !path.by_pattern
            {
                return Err(invalid(format!(
                    "--shared {} and the program in {program} overlap; share only what both programs read",
                    path.path
                )));
            }
        }
        shared.retain(|path| {
            ![&old, &new]
                .iter()
                .any(|of| one_holds_the_other(&path.path, of))
        });
        let shared = outermost(shared);
        old_program.require_known(root, &old, &new, &shared)?;
        new_program.require_known(root, &new, &old, &shared)?;
        let build = commands.build.as_deref();
        let build = build.map(|line| build_words(root, line)).transpose()?;

        let given = |own: Json| {
            let mut files = Map::new();
            for (key, path) in keyed(&shared) {
                files.insert(path.clone(), json!({ "shared_file": key }));
            }
            for (path, reference) in own.as_object().into_iter().flatten() {
                files.insert(path.clone(), reference.clone());
            }
            files
        };
        let driver = |own: (&str, &str), program: Json, run_files: Map<String, Json>| {
            let keys: Vec<_> = keyed(&shared).map(|(key, _)| key).collect();
            let mut slots = json!({
                "program": program,
                "run_files": run_files,
                "pass_env": pass_env,
                "timeout_seconds": commands.timeout_seconds,
                "observations": OBSERVED,
            });
            if commands.memory_mb != super::DEFAULT_MEMORY_MB {
                slots["memory_mb"] = json!(commands.memory_mb);
            }
            json!({
                "name": "command",
                "version": "0.1.0",
                "execution": "batch",
                "command": ["ata", "driver", "command"],
                "files": [],
                "inputs": {own.0: [own.1], "shared_files": keys},
                "slots": slots,
            })
        };
        // Of a program that is built, only the result is run. Its folder can hold much more.
        let built = build.is_some() && commands.new_dir.is_none();
        let artifact = built.then(|| new_program.only_file(&new)).flatten();
        let artifact_at = match &artifact {
            Some(file) => format!("{new}/{file}"),
            None => new.clone(),
        };
        let mut prepare = Map::new();
        if artifact.is_some() {
            prepare.insert("target_artifact".into(), json!("new"));
        }
        prepare.insert(
            "artifacts".into(),
            json!({"new": artifact.as_deref().unwrap_or(".")}),
        );
        if let Some(build) = build {
            prepare.insert("build".into(), json!(build));
        }
        let original = json!({&old: {"original_file": "old"}});
        let target = json!({artifact_at: {"artifact": "new"}});
        let manifest = json!({
            "schema": "urn:ata-protocol:schema:manifest:0",
            "name": NAME,
            "version": "0.1.0",
            "operations": {"discover": {
                "mode": "default", "command": ["ata", "operation", "discover"],
            }},
            "sources": {SOURCE: {
                "driver": driver(("original_files", "old"), old_program.argv(), given(original)),
            }},
            "targets": {"new": {
                "prepare": {
                    "mode": "default", "command": ["ata", "operation", "prepare"],
                    "slots": prepare,
                },
                "driver": driver(("artifacts", "new"), new_program.argv(), given(target)),
            }},
            "files": {"inputs": "inputs.jsonl"},
            "original_files": {"old": old},
            "shared_files": keyed(&shared).collect::<std::collections::BTreeMap<_, _>>(),
            "ignored_names": CACHES,
            "scenario_pools": {UNIT: "inputs"},
        });
        Ok(Self {
            old,
            new,
            shared,
            pass_env,
            manifest,
        })
    }

    /// Take over the note that the author of the `pinned` manifest wrote for the agent.
    pub(super) fn keep_note(&mut self, pinned: Option<&Json>) {
        if let Some(note) = pinned.and_then(|manifest| manifest.get(NOTE)) {
            self.manifest[NOTE] = note.clone();
        }
    }

    /// Whether `there` is what ATA writes for these commands, whatever its note says.
    pub(super) fn is_written_as(&self, mut there: Json) -> bool {
        if let Some(members) = there.as_object_mut() {
            members.remove(NOTE);
        }
        there == self.manifest
    }

    /// The options that say something else than the manifest `saved` in the project.
    pub(super) fn differences(&self, saved: &Json) -> Vec<&'static str> {
        const OPTIONS: [(&str, &str); 8] = [
            ("--old", "/sources/old/driver/slots/program"),
            ("--old-dir", "/original_files"),
            ("--new", "/targets/new/driver/slots/program"),
            ("--build", "/targets/new/prepare/slots"),
            ("--shared", "/shared_files"),
            ("--pass-env", "/sources/old/driver/slots/pass_env"),
            (
                "--timeout-seconds",
                "/sources/old/driver/slots/timeout_seconds",
            ),
            ("--memory-mb", "/sources/old/driver/slots/memory_mb"),
        ];
        if self.is_written_as(saved.clone()) {
            return Vec::new();
        }
        let options = OPTIONS.iter();
        let differing: Vec<_> = options
            .filter(|(_, member)| self.manifest.pointer(member) != saved.pointer(member))
            .map(|(option, _)| *option)
            .collect();
        match differing.is_empty() {
            true => vec!["the rest of the manifest"],
            false => differing,
        }
    }
}

/// The `ata start --again` command, as a shell reads it, that gives the generated `manifest` with
/// `more` files shared; `None` when the options of the manifest cannot be told.
pub(crate) fn again_command(
    root: &Path,
    manifest: &Json,
    workspace: &str,
    more: &[&str],
) -> Option<String> {
    let mut saved = manifest.clone();
    saved.as_object_mut()?.remove(NOTE);
    let slots = |side: &str| manifest.pointer(&format!("/{side}/driver/slots"));
    let strings = |json: &Json| -> Option<Vec<String>> {
        let items = json.as_array()?.iter();
        items.map(|item| item.as_str().map(str::to_owned)).collect()
    };
    let words = |side: &str| {
        let words = slots(side)?["program"].as_array()?.iter();
        let words = words.map(|word| match &word["run_file"] {
            // A bare name would be looked up on PATH.
            Json::String(path) if !path.contains('/') => Some(format!("./{path}")),
            Json::String(path) => Some(path.clone()),
            _ => word.as_str().map(str::to_owned),
        });
        Some(join(&words.collect::<Option<Vec<_>>>()?))
    };
    let shared = manifest["shared_files"].as_object()?.values();
    let build = manifest.pointer("/targets/new/prepare/slots/build");
    let mut pass_env = strings(&slots("sources/old")?["pass_env"])?;
    pass_env.retain(|name| name != "PATH");
    let timeout = slots("sources/old")?["timeout_seconds"].to_string();
    let memory_mb = match slots("sources/old")?.get("memory_mb") {
        Some(value) => value.as_u64()?,
        None => super::DEFAULT_MEMORY_MB,
    };
    let mut commands = Commands {
        old: words("sources/old")?,
        new: words("targets/new")?,
        build: match build {
            Some(words) => Some(join(&strings(words)?)),
            None => None,
        },
        shared: shared
            .map(|path| path.as_str().map(str::to_owned))
            .collect::<Option<_>>()?,
        old_dir: None,
        new_dir: None,
        pass_env,
        timeout_seconds: timeout.parse().ok()?,
        memory_mb,
    };
    let old_dir = PathBuf::from(manifest.pointer("/original_files/old")?.as_str()?);
    // A folder is named only where the commands do not show it.
    let gives_it = |commands: &Commands| {
        Plan::new(root, commands).is_ok_and(|plan| plan.is_written_as(saved.clone()))
    };
    let folders = [(false, false), (true, false), (false, true), (true, true)];
    folders.into_iter().find(|&(old, new)| {
        commands.old_dir = old.then(|| old_dir.clone());
        commands.new_dir = new.then(|| workspace.into());
        gives_it(&commands)
    })?;

    let mut line = String::from("ata start --again");
    let mut option = |name: &str, value: &str| {
        line.push_str(&format!(" {name} {}", shell_word(value)));
    };
    option("--old", &commands.old);
    option("--new", &commands.new);
    if let Some(build) = &commands.build {
        option("--build", build);
    }
    if let Some(folder) = &commands.old_dir {
        option("--old-dir", &slash_path(folder));
    }
    if let Some(folder) = &commands.new_dir {
        option("--new-dir", &slash_path(folder));
    }
    for name in &commands.pass_env {
        option("--pass-env", name);
    }
    if commands.timeout_seconds != super::DEFAULT_TIMEOUT_SECONDS {
        option("--timeout-seconds", &timeout);
    }
    if commands.memory_mb != super::DEFAULT_MEMORY_MB {
        option("--memory-mb", &commands.memory_mb.to_string());
    }
    for path in commands
        .shared
        .iter()
        .map(String::as_str)
        .chain(more.iter().copied())
    {
        match path.starts_with('-') {
            true => option("--shared", &format!("./{path}")),
            false => option("--shared", path),
        }
    }
    Some(line)
}

/// `value` as one word of a command line that a person runs.
fn shell_word(value: &str) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "_-./=:,+@".contains(c);
    if !value.is_empty() && value.chars().all(is_plain) {
        value.into()
    } else if cfg!(windows) {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

/// Whether `manifest` strictly matches the exact grammar that `ata start --old ... --new ...`
/// generates, with or without a note: no checkers, target policies, source overrides, custom
/// drivers/operations, other extra members, or `x-` extensions.
pub(crate) fn is_generated_manifest(manifest: &Json) -> bool {
    let exact_keys = |obj: &Map<String, Json>, expected: &[&str]| {
        obj.len() == expected.len() && expected.iter().all(|key| obj.contains_key(*key))
    };
    let Some(top) = manifest.as_object() else {
        return false;
    };
    const MEMBERS: [&str; 11] = [
        "schema",
        "name",
        "version",
        "operations",
        "sources",
        "targets",
        "files",
        "original_files",
        "shared_files",
        "ignored_names",
        "scenario_pools",
    ];
    let has_note = top.get(NOTE).is_some_and(Json::is_string);
    if top.len() != MEMBERS.len() + usize::from(has_note)
        || !MEMBERS.iter().all(|member| top.contains_key(*member))
    {
        return false;
    }
    if top["schema"] != json!("urn:ata-protocol:schema:manifest:0")
        || top["name"] != json!(NAME)
        || top["version"] != json!("0.1.0")
        || top["files"] != json!({"inputs": "inputs.jsonl"})
        || top["ignored_names"] != json!(CACHES)
        || top["scenario_pools"] != json!({UNIT: "inputs"})
    {
        return false;
    }
    let Some(original_files) = top["original_files"].as_object() else {
        return false;
    };
    if !exact_keys(original_files, &["old"])
        || original_files["old"].as_str().is_none_or(str::is_empty)
    {
        return false;
    }
    let Some(shared_files) = top["shared_files"].as_object() else {
        return false;
    };
    if !shared_files.values().all(Json::is_string) {
        return false;
    }
    let Some(operations) = top["operations"].as_object() else {
        return false;
    };
    if !exact_keys(operations, &["discover"]) {
        return false;
    }
    let Some(discover) = operations["discover"].as_object() else {
        return false;
    };
    if !exact_keys(discover, &["mode", "command"])
        || discover["mode"] != json!("default")
        || discover["command"] != json!(["ata", "operation", "discover"])
    {
        return false;
    }
    let Some(sources) = top["sources"].as_object() else {
        return false;
    };
    if !exact_keys(sources, &[SOURCE]) {
        return false;
    }
    let Some(old_source) = sources[SOURCE].as_object() else {
        return false;
    };
    if !exact_keys(old_source, &["driver"])
        || !is_generated_driver(&old_source["driver"], ("original_files", "old"))
    {
        return false;
    }
    let Some(targets) = top["targets"].as_object() else {
        return false;
    };
    if !exact_keys(targets, &["new"]) {
        return false;
    }
    let Some(new_target) = targets["new"].as_object() else {
        return false;
    };
    if !exact_keys(new_target, &["prepare", "driver"])
        || !is_generated_driver(&new_target["driver"], ("artifacts", "new"))
        || old_source["driver"]["slots"].get("memory_mb")
            != new_target["driver"]["slots"].get("memory_mb")
    {
        return false;
    }
    let Some(prepare) = new_target["prepare"].as_object() else {
        return false;
    };
    if !exact_keys(prepare, &["mode", "command", "slots"])
        || prepare["mode"] != json!("default")
        || prepare["command"] != json!(["ata", "operation", "prepare"])
    {
        return false;
    }
    let Some(prepare_slots) = prepare["slots"].as_object() else {
        return false;
    };
    prepare_slots.contains_key("artifacts")
        && prepare_slots
            .keys()
            .all(|key| matches!(key.as_str(), "artifacts" | "target_artifact" | "build"))
}

fn is_generated_driver(driver: &Json, own: (&str, &str)) -> bool {
    let exact_keys = |obj: &Map<String, Json>, expected: &[&str]| {
        obj.len() == expected.len() && expected.iter().all(|key| obj.contains_key(*key))
    };
    let Some(driver) = driver.as_object() else {
        return false;
    };
    if !exact_keys(
        driver,
        &[
            "name",
            "version",
            "execution",
            "command",
            "files",
            "inputs",
            "slots",
        ],
    ) {
        return false;
    }
    if driver["name"] != json!("command")
        || driver["version"] != json!("0.1.0")
        || driver["execution"] != json!("batch")
        || driver["command"] != json!(["ata", "driver", "command"])
        || driver["files"] != json!([])
    {
        return false;
    }
    let Some(inputs) = driver["inputs"].as_object() else {
        return false;
    };
    if !exact_keys(inputs, &[own.0, "shared_files"])
        || inputs[own.0] != json!([own.1])
        || inputs["shared_files"]
            .as_array()
            .is_none_or(|list| !list.iter().all(Json::is_string))
    {
        return false;
    }
    let Some(slots) = driver["slots"].as_object() else {
        return false;
    };
    const REQUIRED: [&str; 5] = [
        "program",
        "run_files",
        "pass_env",
        "timeout_seconds",
        "observations",
    ];
    let has_memory_mb = match slots.get("memory_mb") {
        Some(value) if value.as_u64().is_some_and(|mb| mb <= super::MAX_MEMORY_MB) => true,
        Some(_) => return false,
        None => false,
    };
    slots.len() == REQUIRED.len() + usize::from(has_memory_mb)
        && REQUIRED.iter().all(|key| slots.contains_key(*key))
        && slots["observations"] == json!(OBSERVED)
}

/// The key of every shared path.
fn keyed(shared: &[String]) -> impl Iterator<Item = (String, &String)> {
    let numbered = shared.iter().zip(1..);
    numbered.map(|(path, number)| (format!("s{number}"), path))
}

pub(super) fn one_holds_the_other(one: &str, other: &str) -> bool {
    overlap(Path::new(one), Path::new(other))
}

/// Whether nothing in this path can belong to a program.
pub(super) fn is_reserved(path: &str) -> bool {
    let first = path.split('/').next();
    first.is_some_and(|first| RESERVED.contains(&first))
}

/// The variables to pass on: `PATH` and `names`, each once.
pub(super) fn pass_env(names: &[String]) -> Result<Vec<String>, ApiError> {
    for name in names {
        if name.is_empty() || name.contains(['=', '\0']) {
            return Err(invalid(format!(
                "--pass-env {name}: write only the name of the variable"
            )));
        }
        if STRIPPED_ENV.iter().any(|no| name.eq_ignore_ascii_case(no)) {
            return Err(invalid(format!(
                "--pass-env {name}: ATA keeps this variable from every program"
            )));
        }
    }
    let names: BTreeSet<_> = names.iter().map(String::as_str).chain(["PATH"]).collect();
    Ok(names.into_iter().map(str::to_owned).collect())
}

/// The words of `--build`, which the default `prepare` runs in the folder of the new program.
fn build_words(root: &Path, line: &str) -> Result<Vec<String>, ApiError> {
    let words = split(line).map_err(|err| invalid(format!("--build: {err}")))?;
    let name = words.first().filter(|name| !name.is_empty());
    let name = name.ok_or_else(|| invalid("--build: the command is empty"))?;
    if name.contains(['/', '\\']) {
        return Err(invalid(format!(
            "--build: {name} is a path, but the command must start with a program on PATH, as in sh build.sh; it runs in the folder of the new program"
        )));
    }
    require_on_path(root, name).map_err(|err| invalid(format!("--build: {err}")))?;
    Ok(words)
}

fn require_on_path(root: &Path, name: &str) -> Result<(), String> {
    let found = search_path(name, &env::var_os("PATH").unwrap_or_default());
    found.map(drop).map_err(|err| {
        if root.join(name).is_file() {
            format!("{err}; to run the file here, write ./{name}")
        } else {
            err
        }
    })
}

/// A path that `--shared` names.
#[derive(Debug)]
struct Shared {
    path: String,
    /// Found with `*`, so it may be left out where it belongs to a program.
    by_pattern: bool,
}

/// Add what one `--shared` names. `*` stands for anything but `/`; as in a shell, a name that
/// starts with a dot is matched only by a pattern that does.
fn expand(root: &Path, text: &str, shared: &mut Vec<Shared>) -> Result<(), ApiError> {
    let path = project_path(root, Path::new(text)).ok_or_else(|| {
        invalid(format!(
            "--shared {text} is outside the project folder; ATA gives the programs only files from inside it, so put a copy there"
        ))
    })?;
    if is_reserved(&path) {
        return Err(invalid(format!(
            "--shared {text}: ATA or Git keeps its own files there"
        )));
    }
    if root.join(&path).exists() {
        shared.push(Shared {
            path,
            by_pattern: false,
        });
        return Ok(());
    }
    let mut found = vec![String::new()];
    for segment in path.split('/') {
        let mut next = Vec::new();
        for folder in &found {
            let join = |name: &str| match folder.is_empty() {
                true => name.to_owned(),
                false => format!("{folder}/{name}"),
            };
            if !segment.contains('*') {
                let path = join(segment);
                next.extend(root.join(&path).exists().then_some(path));
                continue;
            }
            // A file has no entries.
            for entry in fs::read_dir(root.join(folder)).into_iter().flatten() {
                let Ok(name) = entry.map(|entry| entry.file_name()) else {
                    continue;
                };
                let Some(name) = name.to_str() else { continue };
                let is_hidden = name.starts_with('.') && !segment.starts_with('.');
                if matches(segment, name) && !is_hidden && !is_reserved(&join(name)) {
                    next.push(join(name));
                }
            }
        }
        found = next;
    }
    if found.is_empty() {
        return Err(invalid(format!(
            "--shared {text}: no such file or folder in the project"
        )));
    }
    shared.extend(found.into_iter().map(|path| Shared {
        path,
        by_pattern: true,
    }));
    Ok(())
}

/// Every path once and in order, without those inside another one.
fn outermost(shared: Vec<Shared>) -> Vec<String> {
    let paths: BTreeSet<_> = shared.into_iter().map(|shared| shared.path).collect();
    let is_inside = |path: &String| {
        let mut others = paths.iter().filter(|other| *other != path);
        others.any(|other| Path::new(path).starts_with(other))
    };
    let outer = paths.iter().filter(|path| !is_inside(path));
    outer.cloned().collect()
}

/// `path` from the project folder with `/`; `None` when it is not inside or holds `..`.
pub(crate) fn project_path(root: &Path, path: &Path) -> Option<String> {
    // The project folder may be named through a link.
    let resolved = path
        .is_absolute()
        .then(|| {
            let folder = path.parent()?.canonicalize().ok()?;
            Some(folder.join(path.file_name()?))
        })
        .flatten()
        .filter(|resolved| !path.starts_with(root) && resolved.starts_with(root));
    inside(root, resolved.as_deref().unwrap_or(path)).map(|path| slash_path(&path))
}

/// One side's command line.
struct Program {
    side: &'static str,
    /// As the driver starts it: paths into the project are relative.
    words: Vec<String>,
    /// Whether the first word is a file of the project.
    starts_file: bool,
    /// The paths in the project that the words name.
    paths: Vec<String>,
}

impl Program {
    fn read(root: &Path, side: &'static str, line: &str) -> Result<Self, ApiError> {
        let error = |reason: String| invalid(format!("{side} program: {reason}"));
        let mut words = split(line).map_err(error)?;
        if words.first().is_none_or(String::is_empty) {
            return Err(error("the command is empty".into()));
        }
        let mut paths = Vec::new();
        let mut starts_file = false;
        for (index, word) in words.iter_mut().enumerate() {
            let is_program = index == 0;
            let start = match value_start(word) {
                _ if is_program => 0,
                Some(start) => start,
                None => continue,
            };
            let text = word[start..].to_owned();
            let path = Path::new(&text);
            let there = root.join(path);
            if !text.contains('/') && !(cfg!(windows) && text.contains('\\')) {
                if is_program {
                    require_on_path(root, &text).map_err(error)?;
                } else if !text.is_empty() && there.is_file() {
                    paths.push(text);
                }
                continue;
            }
            // `./` alone is the folder that the program runs in.
            if path.components().all(|part| part == Component::CurDir) {
                continue;
            }
            let exists = there.is_file() || there.is_dir();
            let Some(inner) = project_path(root, path) else {
                if is_program {
                    *word = name_on_path(path).ok_or_else(|| {
                        error(format!(
                            "{text} is outside the project folder; ATA starts a program in the project, or one that is found on PATH by its name"
                        ))
                    })?;
                } else if exists {
                    let outside = path.is_absolute() || leaves(path);
                    let reason = match outside {
                        true => {
                            "outside the project folder, where ATA could not notice a change; put it in the project and name it with --shared"
                        }
                        false => "written with ..; write it from the project folder",
                    };
                    return Err(error(format!("{text} is {reason}")));
                }
                continue;
            };
            if is_program {
                if side == "old" && !there.is_file() {
                    return Err(error(format!("{text} is not a file")));
                }
                starts_file = true;
                word.clone_from(&inner);
            } else if path.is_absolute() {
                word.replace_range(start.., &inner);
            }
            // The new program need not be written yet.
            if exists || side == "new" && looks_like_a_path(&inner) {
                paths.push(inner);
            }
        }
        Ok(Self {
            side,
            words,
            starts_file,
            paths,
        })
    }

    /// The folder that holds the program: the given one, or the first one in the paths of its
    /// command.
    fn folder(
        &self,
        root: &Path,
        given: Option<&Path>,
        shared: &[Shared],
    ) -> Result<String, ApiError> {
        let side = self.side;
        let folder = match given {
            Some(given) => {
                let shown = given.display();
                let path = project_path(root, given).ok_or_else(|| {
                    invalid(format!(
                        "--{side}-dir {shown} is not a folder inside the project folder"
                    ))
                })?;
                let there = root.join(&path);
                if side == "old" && !there.exists() {
                    return Err(invalid(format!(
                        "--old-dir {shown}: no such file or folder"
                    )));
                }
                if side == "new" && there.exists() && !there.is_dir() {
                    return Err(invalid(format!(
                        "--new-dir {shown} is a file; the new program needs a folder of its own"
                    )));
                }
                path
            }
            None => self.first_folder(root, shared)?,
        };
        if is_reserved(&folder) {
            return Err(invalid(format!(
                "the {side} program cannot be in {folder}, where ATA or Git keeps its own files"
            )));
        }
        Ok(folder)
    }

    fn first_folder(&self, root: &Path, shared: &[Shared]) -> Result<String, ApiError> {
        let side = self.side;
        let is_shared = |path: &str| {
            let path = Path::new(path);
            shared.iter().any(|shared| path.starts_with(&shared.path))
        };
        let mut own: Vec<_> = self.paths.iter().filter(|path| !is_shared(path)).collect();
        if own.is_empty() {
            // A pattern can match the program as well.
            own.extend(&self.paths);
        }
        let in_root = own
            .iter()
            .find(|path| !path.contains('/') && !root.join(path).is_dir());
        if let Some(file) = in_root {
            return Err(invalid(match side {
                "old" => format!(
                    "{file} is in the project folder itself, so ATA cannot tell what else belongs to the old program. If nothing does, add --old-dir {file}; if a folder does, name that"
                ),
                _ => format!(
                    "{file} is in the project folder itself; the new program needs a folder of its own, as in port/{file}, which --new-dir can name"
                ),
            }));
        }
        let folder = |path: &str| path.split('/').next().unwrap_or(path).to_owned();
        let Some(first) = own.first() else {
            return Err(invalid(format!(
                "the command of the {side} program names no file of the project, so ATA cannot tell which files belong to it; name their folder with --{side}-dir"
            )));
        };
        if let Some(other) = own.iter().find(|path| folder(path) != folder(first)) {
            return Err(invalid(format!(
                "the command of the {side} program names {first} and {other}, which are in different folders; name the folder of the program with --{side}-dir, and what both programs read with --shared"
            )));
        }
        Ok(folder(first))
    }

    /// Refuse a file in the command that the program would not find when it runs.
    fn require_known(
        &self,
        root: &Path,
        own: &str,
        other: &str,
        shared: &[String],
    ) -> Result<(), ApiError> {
        let side = self.side;
        for path in self.paths.iter().filter(|path| root.join(path).exists()) {
            let known = shared.iter().map(String::as_str).chain([own]);
            if known
                .into_iter()
                .any(|known| one_holds_the_other(path, known))
            {
                continue;
            }
            return Err(invalid(if one_holds_the_other(path, other) {
                format!(
                    "the command of the {side} program names {path}, which belongs to the other program; keep what both read in a folder of its own and name it with --shared"
                )
            } else {
                format!(
                    "the command of the {side} program names {path}, which is not in {own}, so the program would not find it; add --shared {path}"
                )
            }));
        }
        Ok(())
    }

    /// The path of the program from its `folder` when its command names no other file there.
    fn only_file(&self, folder: &str) -> Option<String> {
        let mut own = self.paths.iter().filter_map(|path| {
            let path = Path::new(path).strip_prefix(folder).ok()?;
            Some(slash_path(path))
        });
        let file = own.next().filter(|_| self.starts_file)?;
        own.next().is_none().then_some(file)
    }

    /// The slot `program` of the command driver.
    fn argv(&self) -> Json {
        let mut argv: Vec<_> = self.words.iter().map(|word| json!(word)).collect();
        if self.starts_file {
            argv[0] = json!({"run_file": self.words[0]});
        }
        json!(argv)
    }
}

/// The name of a program outside the project when `PATH` leads to the same one.
fn name_on_path(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let found = search_path(name, &env::var_os("PATH").unwrap_or_default()).ok()?;
    // Only the folder is resolved: the `python` of an environment is a link to another one, and
    // still not the same program.
    let folder = |path: &Path| -> Option<PathBuf> { path.parent()?.canonicalize().ok() };
    let is_same = path.is_file() && folder(&found).is_some() && folder(&found) == folder(path);
    is_same.then(|| name.to_owned())
}

/// Whether a word with `/` that names nothing yet can be meant as a path.
fn looks_like_a_path(word: &str) -> bool {
    word.chars()
        .all(|character| character.is_alphanumeric() || "/._-+@~ ".contains(character))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, PathBuf) {
        let project = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        for folder in ["src/data", "data/deep", "port"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in [
            "src/old.rs",
            "src/run",
            "src/data/a.csv",
            "data/a.json",
            "data/b.json",
            "data/.hidden.json",
            "data/deep/c.json",
            "port/new.rs",
            "old.rs",
        ] {
            fs::write(root.join(file), "").unwrap();
        }
        (project, root)
    }

    fn commands(old: &str, new: &str) -> Commands {
        Commands {
            old: old.into(),
            new: new.into(),
            build: None,
            shared: Vec::new(),
            old_dir: None,
            new_dir: None,
            pass_env: Vec::new(),
            timeout_seconds: 10,
            memory_mb: super::super::DEFAULT_MEMORY_MB,
        }
    }

    /// `rustc` is on `PATH` wherever these tests run, on every platform.
    #[test]
    fn folders_come_from_the_commands_or_the_answer_asks_for_them() {
        let (_project, root) = project();
        let full = format!("rustc {}", root.join("src/old.rs").display());
        for (old, new, old_dir, new_dir, expected) in [
            ("rustc src/old.rs", "rustc port/new.rs", "", "", "src port"),
            ("rustc --in=src/old.rs", "port/not/yet", "", "", "src port"),
            ("./src/run", "rustc ./port/new.rs", "", "", "src port"),
            (&full, "port/app", "", "", "src port"),
            ("rustc old.rs", "port/app", "old.rs", "", "old.rs port"),
            (
                "rustc src/old.rs",
                "src/new/app",
                "src/old.rs",
                "src/new",
                "src/old.rs src/new",
            ),
            ("rustc --edition 2024", "port/app", "src", "", "src port"),
        ] {
            let mut commands = commands(old, new);
            let dir = |dir: &str| (!dir.is_empty()).then(|| PathBuf::from(dir));
            (commands.old_dir, commands.new_dir) = (dir(old_dir), dir(new_dir));
            let plan = Plan::new(&root, &commands).unwrap();
            assert_eq!(format!("{} {}", plan.old, plan.new), expected, "{old}");
        }
        for (old, new, expected) in [
            ("rustc --version", "port/app", "--old-dir"),
            ("rustc src/old.rs", "rustc main", "--new-dir"),
            ("rustc old.rs", "port/app", "--old-dir old.rs"),
            ("rustc src/old.rs", "rustc old.rs", "--new-dir"),
            (
                "rustc src/old.rs data/a.json",
                "port/app",
                "different folders",
            ),
            ("rustc src/old.rs", "src/app", "one holds the other"),
            ("rustc ../x", "port/app", "names no file"),
            ("rustc src/../old.rs", "port/app", "written with .."),
            ("src/missing", "port/app", "src/missing is not a file"),
            (
                "rustc src/old.rs",
                "/no/such/program",
                "outside the project",
            ),
            ("rustc src/old.rs", "no-such-program-here", "not on PATH"),
            ("rustc src/old.rs | x", "port/app", "needs a shell"),
        ] {
            let message = Plan::new(&root, &commands(old, new)).unwrap_err().message;
            assert!(message.contains(expected), "{old} {new}: {message}");
        }
    }

    #[test]
    fn shared_paths_are_found_once_and_never_hold_a_program() {
        let (_project, root) = project();
        let shared = |paths: &[&str]| {
            let mut commands = commands("rustc src/old.rs", "port/app");
            commands.shared = paths.iter().map(|&path| path.to_owned()).collect();
            Plan::new(&root, &commands).map(|plan| plan.shared)
        };
        for (paths, expected) in [
            (&["data"][..], &["data"][..]),
            (&["data/deep", "./data/", "data"], &["data"]),
            (&["data/*.json"], &["data/a.json", "data/b.json"]),
            (&["data/*/*.json"], &["data/deep/c.json"]),
            // Only what belongs to no program.
            (&["*"], &["data", "old.rs"]),
        ] {
            assert_eq!(shared(paths).unwrap(), expected, "{paths:?}");
        }
        for (path, expected) in [
            ("../x", "outside the project"),
            ("/", "outside the project"),
            ("data/../../x", "outside the project"),
            ("data/*.csv", "no such file"),
            ("src", "overlap"),
            ("src/data", "overlap"),
            (".ata", "keeps its own files"),
        ] {
            let message = shared(&[path]).unwrap_err().message;
            assert!(message.contains(expected), "{path}: {message}");
        }
    }

    #[test]
    fn a_file_that_the_program_would_not_find_is_named() {
        let (_project, root) = project();
        let mut both = commands("rustc src/old.rs data/a.json", "port/app data/a.json");
        both.old_dir = Some("src".into());
        both.new_dir = Some("port".into());
        let message = Plan::new(&root, &both).unwrap_err().message;
        assert!(message.ends_with("--shared data/a.json"), "{message}");
        both.shared = vec!["data/a.json".into()];
        (both.old_dir, both.new_dir) = (None, None);
        let plan = Plan::new(&root, &both).unwrap();
        assert_eq!((plan.old.as_str(), plan.new.as_str()), ("src", "port"));

        let mut foreign = commands("rustc src/old.rs", "port/app src/data/a.csv");
        foreign.new_dir = Some("port".into());
        let message = Plan::new(&root, &foreign).unwrap_err().message;
        assert!(
            message.contains("belongs to the other program"),
            "{message}"
        );
    }

    #[test]
    fn only_the_result_of_a_build_is_run() {
        let (_project, root) = project();
        let slots = |build: Option<&str>, new: &str| {
            let mut commands = commands("rustc src/old.rs", new);
            commands.build = build.map(str::to_owned);
            Plan::new(&root, &commands).map(|plan| {
                let target = &plan.manifest["targets"]["new"];
                let files = target["driver"]["slots"]["run_files"].clone();
                (target["prepare"]["slots"].clone(), files)
            })
        };
        let (prepare, files) = slots(Some("rustc x.rs"), "port/target/app").unwrap();
        assert_eq!(
            prepare,
            json!({"build": ["rustc", "x.rs"], "artifacts": {"new": "target/app"}, "target_artifact": "new"})
        );
        assert_eq!(files, json!({"port/target/app": {"artifact": "new"}}));
        for (build, new) in [
            (None, "port/target/app"),
            (Some("rustc x.rs"), "rustc port/new.rs"),
            (Some("rustc x.rs"), "port/target/app port/new.rs"),
        ] {
            let (prepare, files) = slots(build, new).unwrap();
            assert_eq!(prepare["artifacts"], json!({"new": "."}), "{new}");
            assert_eq!(files, json!({"port": {"artifact": "new"}}));
        }
        let message = slots(Some("./build.sh"), "port/app").unwrap_err().message;
        assert!(message.contains("sh build.sh"), "{message}");
    }

    #[test]
    fn a_note_keeps_a_manifest_generated() {
        let (_project, root) = project();
        let plan = Plan::new(&root, &commands("rustc src/old.rs", "rustc port/new.rs")).unwrap();
        let mut noted = plan.manifest.clone();
        noted["note"] = json!("Keep the exit codes.");
        assert!(is_generated_manifest(&noted));
        assert_eq!(plan.differences(&noted), Vec::<&str>::new());
        noted["note"] = json!(1);
        assert!(!is_generated_manifest(&noted));
    }

    #[test]
    fn generated_manifest_validator_rejects_custom_or_hardened_fields() {
        let (_project, root) = project();
        let plan = Plan::new(&root, &commands("rustc src/old.rs", "rustc port/new.rs")).unwrap();
        assert!(is_generated_manifest(&plan.manifest));

        for mutate in [
            |m: &mut Json| {
                m["x-custom"] = json!(true);
            },
            |m: &mut Json| {
                m["targets"]["new"]["checkers"] = json!({});
            },
            |m: &mut Json| {
                m["targets"]["new"]["policy"] = json!({"hidden_count": 1});
            },
            |m: &mut Json| {
                m["targets"]["new"]["sources"] =
                    json!({"old": {"compare": {"key_order": false, "messages": false}}});
            },
            |m: &mut Json| {
                m["targets"]["new"]["driver"]["slots"]["observations"] = json!(["stdout"]);
            },
            |m: &mut Json| {
                m["sources"]["old"]["driver"]["command"] = json!(["python3", "custom.py"]);
            },
            |m: &mut Json| {
                m["sources"]["old"]["driver"]["slots"]["memory_mb"] = json!(-1);
            },
            |m: &mut Json| {
                m["targets"]["new"]["driver"]["slots"]["memory_mb"] = json!("2048");
            },
            |m: &mut Json| {
                m["sources"]["old"]["driver"]["slots"]["memory_mb"] = json!(2048);
                m["targets"]["new"]["driver"]["slots"]["memory_mb"] = json!(0);
            },
            |m: &mut Json| {
                let over = super::super::MAX_MEMORY_MB + 1;
                m["sources"]["old"]["driver"]["slots"]["memory_mb"] = json!(over);
                m["targets"]["new"]["driver"]["slots"]["memory_mb"] = json!(over);
            },
        ] {
            let mut copy = plan.manifest.clone();
            mutate(&mut copy);
            assert!(!is_generated_manifest(&copy), "{copy}");
        }
        let mut too_high = commands("rustc src/old.rs", "rustc port/new.rs");
        too_high.memory_mb = super::super::MAX_MEMORY_MB + 1;
        assert!(Plan::new(&root, &too_high).is_err());
    }

    #[test]
    fn memory_mb_is_omitted_at_default_and_round_trips_when_non_default() {
        let (_project, root) = project();
        let default_plan =
            Plan::new(&root, &commands("rustc src/old.rs", "rustc port/new.rs")).unwrap();
        assert!(
            default_plan
                .manifest
                .pointer("/sources/old/driver/slots/memory_mb")
                .is_none()
        );
        assert!(
            default_plan
                .manifest
                .pointer("/targets/new/driver/slots/memory_mb")
                .is_none()
        );
        let default_again = again_command(&root, &default_plan.manifest, "port", &[]).unwrap();
        assert!(!default_again.contains("--memory-mb"), "{default_again}");

        for mb in [0u64, 2048] {
            let mut custom = commands("rustc src/old.rs", "rustc port/new.rs");
            custom.memory_mb = mb;
            let plan = Plan::new(&root, &custom).unwrap();
            assert_eq!(
                plan.manifest.pointer("/sources/old/driver/slots/memory_mb"),
                Some(&json!(mb))
            );
            assert_eq!(
                plan.manifest.pointer("/targets/new/driver/slots/memory_mb"),
                Some(&json!(mb))
            );
            assert!(is_generated_manifest(&plan.manifest));
            assert_eq!(plan.differences(&default_plan.manifest), ["--memory-mb"]);
            assert_eq!(default_plan.differences(&plan.manifest), ["--memory-mb"]);
            let again = again_command(&root, &plan.manifest, "port", &[]).unwrap();
            assert!(again.contains(&format!("--memory-mb {mb}")), "{again}");
        }
    }
}
