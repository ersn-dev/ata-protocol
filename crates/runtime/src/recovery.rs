//! `ata recover`: shows what the pinned copy of the tool from before a recovery runs, starts the
//! new trusted history, and pins the copy again once the person has confirmed it.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use ata_host::{DEFAULT_MEMORY_MB, MANIFEST_FILE, Tool};
use ata_kernel::Kernel;
use ata_types::{
    api::{
        ApiError, ErrorCode, RecoverRequest, RecoverResponse, SnapshotCommit, SnapshotRequest,
        UserDecisionApi,
    },
    json::{
        digest,
        serde_json::{Map, Value as Json},
    },
    state::{Session, SnapshotFileEntry, Store as _, ToolSnapshot},
};

use crate::{
    CheckBudget, RuntimeConfig,
    diff::{invalid, join},
    open::{
        kernel_for_tool, load_copy, load_live_tool, open, project_root, read_session, store_for,
    },
    snapshot::{MaterializedTool, UntrustedCopy, untrusted_copy, untrusted_digest},
    start::{after_recover, is_generated_manifest},
    work::SavedDiff,
    workspace::resolve,
};

/// A migration whose history is not trusted, before the person has confirmed anything.
pub struct Recovery {
    project: PathBuf,
    config: RuntimeConfig,
    kernel: Kernel,
    /// What was read to be shown, and has to be there still when it is confirmed.
    reviewed: RecoverRequest,
    /// The manifest or the installed tool that the migration was set up from.
    pub tool: String,
    /// The folder of the new program, from the project folder.
    pub workspace: String,
    /// The target that the session runs.
    pub target: String,
    /// The source that the session is fixed to, if it is.
    pub source: Option<String>,
    /// The pinned copy that the untrusted history names.
    pub pinned: Pinned,
    /// Holds the files of a readable copy.
    _files: Option<MaterializedTool>,
}

/// The pinned copy of the tool that the untrusted history names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pinned {
    /// The migration runs the live files, so there is no copy; what they run now, as in
    /// [`PinnedCopy::runs`].
    Live(Vec<(String, String)>),
    /// It can be pinned again.
    Readable(PinnedCopy),
    /// It is missing or damaged, for this reason.
    Unusable(String),
}

/// What a person has to know of a pinned copy before it runs again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedCopy {
    /// Digest of the copy, which is also what gets pinned again.
    pub digest: String,
    /// Where the pinned manifest can be read, from the project folder.
    pub manifest: String,
    /// What the copy runs and on which files: a name and a command line or paths.
    pub runs: Vec<(String, String)>,
    /// Where it differs from the files that are there now; the error when these cannot be read.
    pub differences: Result<Vec<String>, String>,
}

/// What a confirmed recovery did.
#[derive(Debug)]
pub struct Recovered {
    /// The answer of the kernel.
    pub response: RecoverResponse,
    /// Whether the trusted history now names the copy from before.
    pub pinned: bool,
    /// What to do next.
    pub next: String,
}

/// Read what `ata recover` has to show. Runs nothing and changes nothing.
pub fn review(project: PathBuf, config: RuntimeConfig) -> Result<Recovery, ApiError> {
    let root = project_root(project)?;
    let store = store_for(root.clone(), &config);
    let session = read_session(&store)?.ok_or_else(|| ApiError {
        code: ErrorCode::NoSession,
        message: "nothing is set up here yet; run `ata start` first".into(),
    })?;
    let history = store.lock()?.history()?;
    if history.trusted_from.is_some() {
        return Err(invalid("local history is trusted; recovery is not needed"));
    }
    let reviewed = RecoverRequest {
        session: digest(session.to_canonical()),
        snapshot: untrusted_digest(&history),
    };
    let workspace = resolve(&root, &session.workspace, ErrorCode::InvalidStateFile)?;
    let live = load_live_tool(&root, &session, &config);
    let (tool, pinned, files) = if session.is_snapshotted() {
        let copy = untrusted_copy(&store, reviewed.snapshot.as_deref()).and_then(|copy| {
            let tool = load_copy(copy.files.manifest_path(), &session)?;
            Ok((copy, tool))
        });
        match (copy, live) {
            (Ok((copy, tool)), live) => {
                let shown = PinnedCopy::new(&copy, &tool, &session, live);
                (tool, Pinned::Readable(shown), Some(copy.files))
            }
            // Nothing of it runs here: the kernel needs a tool only to be there.
            (Err(err), Ok(live)) => (live, Pinned::Unusable(err.message), None),
            (Err(pinned), Err(live)) => {
                return Err(ApiError {
                    code: live.code,
                    message: format!(
                        "the pinned copy cannot be used ({}), and {} cannot be read either: {}. Repair it, then run ata recover again",
                        pinned.message,
                        session.tool_reference(),
                        live.message
                    ),
                });
            }
        }
    } else {
        let live = live?;
        let shown = runs(live.manifest(), &session.target);
        (live, Pinned::Live(shown), None)
    };
    let kernel = kernel_for_tool(
        store,
        &root,
        &workspace,
        &tool,
        session.source.as_deref(),
        &CheckBudget::new(config.check_budget),
    );
    Ok(Recovery {
        project: root,
        config,
        kernel,
        reviewed,
        tool: session.tool_reference().to_owned(),
        workspace: session.workspace,
        target: session.target,
        source: session.source,
        pinned,
        _files: files,
    })
}

impl Recovery {
    /// Start the new trusted history, unless the session, the copy that the log names or the live
    /// manifest changed since [`review`]. With `pin` the trusted history names the shown copy;
    /// otherwise nothing of it runs. The caller has asked the person.
    pub fn confirm(mut self, pin: bool) -> Result<Recovered, ApiError> {
        let response = self.kernel.recover(self.reviewed)?;
        let copy = match self.pinned {
            Pinned::Readable(copy) if pin => Some(copy),
            Pinned::Live(_) => None,
            Pinned::Readable(_) | Pinned::Unusable(_) => {
                return Ok(Recovered {
                    response,
                    pinned: false,
                    next: format!(
                        "check {} as it is now, then pin it in a terminal with ata snapshot, and go on with ata start",
                        self.tool
                    ),
                });
            }
        };
        let pinned = copy.is_some();
        if let Some(copy) = copy {
            self.kernel.replace_snapshot(SnapshotRequest {
                commit: SnapshotCommit {
                    snapshot_digest: copy.digest,
                    // They are stored already.
                    objects: Vec::new(),
                },
            })?;
        }
        Ok(Recovered {
            response,
            pinned,
            next: after_recover(&open(self.project, self.config)?)?,
        })
    }
}

impl PinnedCopy {
    /// `tool` is the copy as it was loaded, the one that runs once it is pinned again.
    fn new(
        copy: &UntrustedCopy,
        tool: &Tool,
        session: &Session,
        live: Result<Tool, ApiError>,
    ) -> Self {
        let differences = live.map_err(|err| err.message).and_then(|live| {
            let (snapshot, _) = live.capture_snapshot().map_err(|err| err.message)?;
            Ok(differences(
                (&copy.descriptor, tool.manifest()),
                (&snapshot, live.manifest()),
            ))
        });
        Self {
            digest: copy.digest.clone(),
            manifest: object_path(&copy.descriptor.manifest),
            runs: runs(tool.manifest(), &session.target),
            differences,
        }
    }
}

/// Where an object is, from the project folder.
fn object_path(digest: &str) -> String {
    format!(".ata/objects/{}", digest.trim_start_matches("sha256:"))
}

/// What the manifest runs for `target` and the project files it gives to the programs, and then
/// every other member that has a value, so that nothing in it takes effect unseen.
fn runs(manifest: &Json, target: &str) -> Vec<(String, String)> {
    let mut runs = Vec::new();
    // The members that the lines before the rest show.
    let mut shown = BTreeSet::new();
    let member = |path: &str| path.split('/').map(str::to_owned).collect::<Vec<_>>();
    let generated = is_generated_manifest(manifest)
        .then(|| SavedDiff::from_manifest(manifest))
        .flatten();
    if let Some(saved) = generated {
        runs.push(("old program".to_owned(), saved.old));
        runs.push(("new program".to_owned(), saved.new));
        shown.insert(member("sources/old/driver/slots/program"));
        shown.insert(member("targets/new/driver/slots/program"));
        let build = manifest.pointer("/targets/new/prepare/slots/build");
        if let Some(words) = build.and_then(Json::as_array) {
            runs.push(("build".to_owned(), command_line(words, manifest, target)));
            shown.insert(member("targets/new/prepare/slots/build"));
        }
        let variables = manifest.pointer("/sources/old/driver/slots/pass_env");
        let names = variables.and_then(Json::as_array);
        let names =
            names.and_then(|names| names.iter().map(Json::as_str).collect::<Option<Vec<_>>>());
        if let Some(names) = names {
            runs.push(("variables".to_owned(), names.join(", ")));
            shown.insert(member("sources/old/driver/slots/pass_env"));
        }
        if saved.memory_mb != DEFAULT_MEMORY_MB {
            let limit = match saved.memory_mb {
                0 => "off".to_owned(),
                mb => format!("{mb} MiB"),
            };
            runs.push(("memory limit".to_owned(), limit));
            shown.insert(member("sources/old/driver/slots/memory_mb"));
            shown.insert(member("targets/new/driver/slots/memory_mb"));
        }
    } else {
        for section in ["operations", "sources", "targets"] {
            for (name, entry) in manifest[section].as_object().into_iter().flatten() {
                // The session runs only its own target.
                if section != "targets" || name == target {
                    let mut path = vec![section.to_owned(), name.clone()];
                    find_commands(entry, &mut path, &mut |path, words| {
                        runs.push((path.join("."), command_line(words, manifest, target)));
                        shown.insert(path.to_vec());
                    });
                }
            }
        }
    }
    for (name, label) in [
        ("original_files", "files of the old program"),
        ("shared_files", "files that both programs get"),
    ] {
        let paths = manifest[name].as_object().into_iter().flatten();
        // Other members name these files by their keys.
        let paths: Vec<_> = paths
            .filter_map(|(key, path)| Some(format!("{key} = {}", path.as_str()?)))
            .collect();
        if !paths.is_empty() {
            runs.push((label.to_owned(), paths.join(", ")));
            shown.insert(member(name));
        }
    }
    if let Some(members) = manifest.as_object() {
        other_members(members, &mut Vec::new(), &shown, target, &mut runs);
    }
    runs
}

/// Each member below `path` that has a value and is not `shown`, as its JSON.
fn other_members(
    members: &Map<String, Json>,
    path: &mut Vec<String>,
    shown: &BTreeSet<Vec<String>>,
    target: &str,
    found: &mut Vec<(String, String)>,
) {
    for (name, value) in members {
        if path[..] == ["targets"] && name != target {
            continue;
        }
        path.push(name.clone());
        if !shown.contains(path) {
            let holds_shown = shown.iter().any(|shown| shown.starts_with(path));
            let is_empty = match value {
                Json::Null => true,
                Json::String(text) => text.is_empty(),
                Json::Array(items) => items.is_empty(),
                Json::Object(members) => members.is_empty(),
                Json::Bool(_) | Json::Number(_) => false,
            };
            match value.as_object() {
                // Every slot is a member of its own, also beside none that is shown.
                Some(members) if holds_shown || name == "slots" => {
                    other_members(members, path, shown, target, found);
                }
                _ if !is_empty => found.push((path.join("."), value.to_string())),
                _ => {}
            }
        }
        path.pop();
    }
}

/// The members that hold a command: of operations, drivers and checkers, of `required_commands`,
/// and of the shipped command driver and `prepare`.
const COMMANDS: [&str; 4] = ["command", "check", "program", "build"];

fn find_commands(
    section: &Json,
    path: &mut Vec<String>,
    found: &mut impl FnMut(&[String], &[Json]),
) {
    for (name, member) in section.as_object().into_iter().flatten() {
        path.push(name.clone());
        match member.as_array() {
            Some(words) if COMMANDS.contains(&name.as_str()) => found(path, words),
            _ => find_commands(member, path, found),
        }
        path.pop();
    }
}

/// A command of the manifest on one line. A reference to a bound file stands as its path, any
/// other one as its JSON, so that it is not taken for a word of the command.
fn command_line(words: &[Json], manifest: &Json, target: &str) -> String {
    let words = words.iter().map(|word| {
        let file = word["file"].as_str().and_then(|key| {
            let own = &manifest["targets"][target]["files"][key];
            own.as_str().or_else(|| manifest["files"][key].as_str())
        });
        match word.as_str().or(file) {
            Some(text) => join(&[text.to_owned()]),
            // Unquoted: a word of the same text would be quoted.
            None => word.to_string(),
        }
    });
    words.collect::<Vec<_>>().join(" ")
}

/// Where the pinned copy and the files that are there now differ, one sentence each.
fn differences(
    (pinned, pinned_manifest): (&ToolSnapshot, &Json),
    (live, live_manifest): (&ToolSnapshot, &Json),
) -> Vec<String> {
    let mut found = Vec::new();
    if pinned.manifest != live.manifest {
        differing_members("", Some(pinned_manifest), Some(live_manifest), &mut found);
        if found.is_empty() {
            found.push(format!(
                "{MANIFEST_FILE} is only formatted in another way; it says the same"
            ));
        }
    }
    let files = |snapshot: &ToolSnapshot| -> BTreeMap<String, SnapshotFileEntry> {
        let files = snapshot.files.iter();
        files
            .map(|file| (file.path.clone(), file.clone()))
            .collect()
    };
    let (pinned, live) = (files(pinned), files(live));
    for path in pinned.keys().chain(live.keys()).collect::<BTreeSet<_>>() {
        found.push(match (pinned.get(path), live.get(path)) {
            (Some(pinned), Some(live)) if pinned.digest != live.digest => format!(
                "{path} has other content; the pinned one is {}",
                object_path(&pinned.digest)
            ),
            (Some(pinned), Some(live)) if pinned.executable != live.executable => {
                format!("{path} is executable only on one side")
            }
            (Some(_), Some(_)) => continue,
            (Some(pinned), None) => format!(
                "{path} is only in the pinned copy: {}",
                object_path(&pinned.digest)
            ),
            (None, _) => format!("{path} is not in the pinned copy"),
        });
    }
    found
}

fn differing_members(
    path: &str,
    pinned: Option<&Json>,
    live: Option<&Json>,
    found: &mut Vec<String>,
) {
    if pinned == live {
        return;
    }
    if let (Some(Json::Object(pinned)), Some(Json::Object(live))) = (pinned, live) {
        let names = |members: &Map<String, Json>| members.keys().cloned().collect::<Vec<_>>();
        let names: BTreeSet<_> = names(pinned).into_iter().chain(names(live)).collect();
        for name in names {
            let member = match path {
                "" => name.clone(),
                path => format!("{path}.{name}"),
            };
            differing_members(&member, pinned.get(&name), live.get(&name), found);
        }
        return;
    }
    let text = |value: Option<&Json>| value.map_or("nothing".to_owned(), Json::to_string);
    found.push(format!(
        "{path}: pinned {}, now {}",
        text(pinned),
        text(live)
    ));
}

#[cfg(test)]
mod tests {
    use ata_types::json::{digest, serde_json::json};

    use super::*;

    fn snapshot(manifest: &Json, files: &[(&str, &str, bool)]) -> ToolSnapshot {
        ToolSnapshot {
            schema: String::new(),
            manifest: digest(manifest.to_string()),
            files: files
                .iter()
                .map(|(path, content, executable)| SnapshotFileEntry {
                    path: (*path).to_owned(),
                    digest: digest(content),
                    executable: *executable,
                })
                .collect(),
        }
    }

    #[test]
    fn every_command_of_a_manifest_that_a_person_wrote_is_shown() {
        let manifest = json!({
            "operations": {"discover": {"mode": "own", "command": ["python3", {"file": "op"}]}},
            "sources": {"py": {
                "required_commands": {"python": {"check": ["python3", "--version"]}},
                "driver": {"command": ["ata", "driver", "command"], "slots": {"program": ["a b"]}},
            }},
            "targets": {
                "rs": {
                    "prepare": {"command": ["p"], "slots": {"build": ["cargo", "build"]}},
                    "driver": {"command": [{"artifact": "bin"}]},
                    "checkers": {"lint": {"command": ["sh", {"file": "own"}]}},
                    "files": {"own": "lint.sh"},
                },
                "go": {"driver": {"command": ["never"]}},
            },
            "files": {"op": "op.py"},
            "original_files": {"src": "src"},
        });
        let shown = runs(&manifest, "rs");
        let shown: Vec<_> = shown
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("operations.discover.command", "python3 op.py"),
                ("sources.py.driver.command", "ata driver command"),
                ("sources.py.driver.slots.program", "\"a b\""),
                (
                    "sources.py.required_commands.python.check",
                    "python3 --version"
                ),
                ("targets.rs.checkers.lint.command", "sh lint.sh"),
                ("targets.rs.driver.command", r#"{"artifact":"bin"}"#),
                ("targets.rs.prepare.command", "p"),
                ("targets.rs.prepare.slots.build", "cargo build"),
                ("files of the old program", "src = src"),
                ("files", r#"{"op":"op.py"}"#),
                ("operations.discover.mode", r#""own""#),
                ("targets.rs.files", r#"{"own":"lint.sh"}"#),
            ]
        );
    }

    #[test]
    fn a_difference_names_the_member_or_the_file() {
        let one = json!({"env": {"A": "1"}, "same": [1]});
        let other = json!({"env": {"A": "2", "B": "3"}, "same": [1]});
        let pinned = snapshot(
            &one,
            &[("a", "x", false), ("b", "x", false), ("c", "x", true)],
        );
        let live = snapshot(
            &other,
            &[("a", "y", false), ("c", "x", false), ("d", "x", false)],
        );
        let found = differences((&pinned, &one), (&live, &other));
        assert_eq!(found[0], "env.A: pinned \"1\", now \"2\"");
        assert_eq!(found[1], "env.B: pinned nothing, now \"3\"");
        assert!(found[2].starts_with("a has other content"), "{found:?}");
        assert!(found[3].starts_with("b is only in the pinned copy"));
        assert_eq!(found[4], "c is executable only on one side");
        assert_eq!(found[5], "d is not in the pinned copy");
        assert_eq!(found.len(), 6);
        assert!(differences((&pinned, &one), (&pinned, &one)).is_empty());
    }

    #[test]
    fn generated_manifest_shows_non_default_memory_limit_in_recovery() {
        let manifest = |memory_mb: Option<u64>| {
            let mut slots = json!({
                "program": ["python3", "old/app.py"],
                "run_files": {"old": {"original_file": "old"}},
                "pass_env": ["PATH"],
                "timeout_seconds": 10,
                "observations": ["stdout", "stderr", "exit_code", "changed_files"],
            });
            let mut new_slots = json!({
                "program": ["python3", "new/app.py"],
                "run_files": {"new": {"artifact": "new"}},
                "pass_env": ["PATH"],
                "timeout_seconds": 10,
                "observations": ["stdout", "stderr", "exit_code", "changed_files"],
            });
            if let Some(mb) = memory_mb {
                slots["memory_mb"] = json!(mb);
                new_slots["memory_mb"] = json!(mb);
            }
            json!({
                "schema": "urn:ata-protocol:schema:manifest:0",
                "name": "migration",
                "version": "0.1.0",
                "operations": {"discover": {"mode": "default", "command": ["ata", "operation", "discover"]}},
                "sources": {"old": {"driver": {
                    "name": "command", "version": "0.1.0", "execution": "batch",
                    "command": ["ata", "driver", "command"], "files": [],
                    "inputs": {"original_files": ["old"], "shared_files": []},
                    "slots": slots,
                }}},
                "targets": {"new": {
                    "prepare": {"mode": "default", "command": ["ata", "operation", "prepare"], "slots": {"artifacts": {"new": "."}}},
                    "driver": {
                        "name": "command", "version": "0.1.0", "execution": "batch",
                        "command": ["ata", "driver", "command"], "files": [],
                        "inputs": {"artifacts": ["new"], "shared_files": []},
                        "slots": new_slots,
                    },
                }},
                "files": {"inputs": "inputs.jsonl"},
                "original_files": {"old": "old"},
                "shared_files": {},
                "ignored_names": ["__pycache__", ".mypy_cache", ".pytest_cache", ".ruff_cache"],
                "scenario_pools": {"main": "inputs"},
            })
        };
        let default_runs = runs(&manifest(None), "new");
        assert!(!default_runs.iter().any(|(k, _)| k == "memory limit"));
        let custom_runs = runs(&manifest(Some(2048)), "new");
        assert!(
            custom_runs
                .iter()
                .any(|(k, v)| k == "memory limit" && v == "2048 MiB")
        );
        assert!(
            !custom_runs
                .iter()
                .any(|(k, _)| k.contains("slots.memory_mb"))
        );
        let off_runs = runs(&manifest(Some(0)), "new");
        assert!(
            off_runs
                .iter()
                .any(|(k, v)| k == "memory limit" && v == "off")
        );

        // Asymmetric memory_mb across old/new is not a generated manifest and must never hide
        // the target's setting behind `shown`.
        let mut asymmetric = manifest(Some(2048));
        asymmetric["targets"]["new"]["driver"]["slots"]["memory_mb"] = json!(0);
        assert!(!is_generated_manifest(&asymmetric));
        let asymmetric_runs = runs(&asymmetric, "new");
        assert!(!asymmetric_runs.iter().any(|(k, _)| k == "memory limit"));
        assert!(
            asymmetric_runs
                .iter()
                .any(|(k, v)| k == "targets.new.driver.slots.memory_mb" && v == "0"),
            "{asymmetric_runs:?}"
        );
    }
}
