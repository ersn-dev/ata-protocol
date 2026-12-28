//! Files of the project that the old program names and that neither program gets, in a migration
//! set up from two commands: a `--shared` that was forgotten. Only names are looked at; no file
//! outside the old program is opened.

use std::{
    collections::{BTreeSet, HashSet},
    ffi::OsStr,
    fs,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

use ata_host::{folder::slash_path, store::FsStore};
use ata_types::{
    api::{ApiError, KernelApi as _, UnitRequest},
    json::{
        parse_strict,
        serde_json::{Value as Json, json},
    },
};

use crate::{
    Runtime,
    diff::IGNORED,
    open::store_for,
    proposals::changed_files_in,
    snapshot::active_snapshot_manifest,
    start::{UNIT, again_command, project_path},
};

/// The working file that names what holds inputs.
const WORK: &str = "not-inputs.json";
/// Folders that are not looked into, besides [`IGNORED`]: dependencies and build results.
const LEFT_OUT: [&str; 3] = ["target", "vendor", "venv"];
/// The most entries of the project that are looked at, and how deep.
const ENTRIES: usize = 10_000;
const DEPTH: usize = 8;
/// The most that is read of one file of the old program, and of all of them.
const FILE_BYTES: u64 = 1 << 20;
const ALL_BYTES: u64 = 8 << 20;
/// The most files that are found, and how many of them are named.
const FOUND: usize = 200;
const SHOWN: usize = 5;
/// The most names with other characters than [`in_word`] that are searched one by one.
const ODD_NAMES: usize = 100;

/// Files that the old program names and the programs do not get.
struct Unshared {
    /// The first of them, from the project folder.
    files: Vec<String>,
    /// How many more there are.
    more: usize,
}

impl Unshared {
    fn list(&self) -> String {
        let files = self.files.join(", ");
        match self.more {
            0 => files,
            more => format!("{files} and {more} more"),
        }
    }
}

/// Keep that `paths` hold inputs, which are not data of the programs.
pub(crate) fn keep_inputs(root: &Path, store: &FsStore, paths: &[PathBuf]) -> Result<(), ApiError> {
    let mut known = inputs(store);
    let before = known.len();
    let inside = paths.iter().filter_map(|path| {
        // The folder of a path need not be written as the project folder is.
        project_path(root, &std::path::absolute(path).ok()?)
    });
    known.extend(inside);
    if known.len() == before {
        return Ok(());
    }
    store.write_work(WORK, &json!(known).to_string())
}

fn inputs(store: &FsStore) -> BTreeSet<String> {
    let text = store.read_work(WORK).ok().flatten();
    let json = text.and_then(|text| parse_strict(&text).ok());
    let list = json.as_ref().and_then(Json::as_array);
    let paths = list.into_iter().flatten().filter_map(Json::as_str);
    paths.map(str::to_owned).collect()
}

impl Runtime {
    /// The warning of `ata start`, with the command that shares the files. `created` holds what
    /// the old program was seen to change before anything was recorded.
    pub(crate) fn unshared_warning(&mut self, created: &BTreeSet<String>) -> Option<String> {
        let found = self.unshared(created)?;
        let store = store_for(self.root.clone(), &self.config);
        let manifest = active_snapshot_manifest(&store).ok().flatten()?;
        let options: Vec<_> = found.files.iter().map(String::as_str).collect();
        let command = again_command(&self.root, &manifest, &self.session.workspace, &options)
            .unwrap_or_else(|| {
                "ata start --again with your --old, --new and other options, and --shared FILE"
                    .into()
            });
        Some(format!(
            "The programs do not get {}, which the text of the old program names. If the old program reads any of this, run: {command}",
            found.list()
        ))
    }

    /// The one line that `ata` and `ata --final` keep for it.
    pub(crate) fn unshared_line(&mut self) -> Option<String> {
        let found = self.unshared(&BTreeSet::new())?;
        Some(format!(
            "Note, not new work: the programs do not get {}, named in the old program (ata start shows how to share).",
            found.list()
        ))
    }

    fn unshared(&mut self, created: &BTreeSet<String>) -> Option<Unshared> {
        if !self.is_generated() {
            return None;
        }
        let store = store_for(self.root.clone(), &self.config);
        let request = UnitRequest { unit: UNIT.into() };
        // Without a recording, the program has created nothing that is known.
        let recorded = self.kernel.baseline(request).ok();
        let mut written = recorded
            .map(|set| changed_files_in(&set.observations))
            .unwrap_or_default();
        written.extend(created.iter().cloned());

        let paths = |files: Vec<(String, PathBuf)>| files.into_iter().map(|(_, path)| path);
        let old: Vec<_> = paths(self.tool.original_file_paths()).collect();
        let mut left_out: Vec<_> = paths(self.tool.shared_file_paths()).collect();
        left_out.extend(old.iter().cloned());
        left_out.push(project_path(&self.root, Path::new(&self.session.workspace))?.into());
        left_out.push("ata".into());
        left_out.extend(inputs(&store).into_iter().map(PathBuf::from));

        let mut candidates = Vec::new();
        walk(&self.root, &left_out, is_secret, |path| {
            let has_name = path
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.chars().count() >= 4 && path.extension().is_some());
            if has_name {
                candidates.push(slash_path(path));
            }
        });
        candidates.retain(|path| !written.contains(path));
        if candidates.is_empty() {
            return None;
        }

        let mut texts = Vec::new();
        let mut budget = ALL_BYTES;
        for start in &old {
            let mut read = |path: &Path| {
                if let Some(text) = text(&self.root.join(path), budget) {
                    budget -= text.len() as u64;
                    texts.push(text);
                }
            };
            if self.root.join(start).is_file() {
                read(start);
            } else {
                // The old program is read whole; a module of it may be called `tokens`.
                let folder = self.root.join(start);
                walk(&folder, &[], |_| false, |path| read(&start.join(path)));
            }
        }
        let mut found = named(&texts, candidates);
        found.sort_unstable();
        found.truncate(FOUND);
        drop_ignored_by_git(&self.root, &mut found);
        let more = found.len().saturating_sub(SHOWN);
        found.truncate(SHOWN);
        (!found.is_empty()).then_some(Unshared { files: found, more })
    }
}

/// Whether a file or folder with this name can hold a secret.
fn is_secret(name: &str) -> bool {
    const STARTS: [&str; 2] = [".env", "id_"];
    const ENDS: [&str; 6] = [".env", ".pem", ".key", ".netrc", ".npmrc", ".pypirc"];
    const HOLDS: [&str; 6] = [
        "password",
        "passwd",
        "token",
        "secret",
        "credential",
        "apikey",
    ];
    let name = name.to_ascii_lowercase();
    STARTS.iter().any(|start| name.starts_with(start))
        || ENDS.iter().any(|end| name.ends_with(end))
        || HOLDS.iter().any(|part| name.contains(part))
}

/// Call `found` with every file below `root`, as a path from there. Links, names that `skip`
/// takes, caches, dependencies and `left_out` are passed over.
fn walk(root: &Path, left_out: &[PathBuf], skip: fn(&str) -> bool, mut found: impl FnMut(&Path)) {
    let mut folders = vec![(PathBuf::new(), 0)];
    let mut seen = 0;
    while let Some((folder, depth)) = folders.pop() {
        for entry in fs::read_dir(root.join(&folder))
            .into_iter()
            .flatten()
            .flatten()
        {
            seen += 1;
            if seen > ENTRIES {
                return;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = folder.join(name);
            if skip(name) || left_out.iter().any(|no| path.starts_with(no)) {
                continue;
            }
            if kind.is_file() {
                found(&path);
            } else if kind.is_dir()
                && depth < DEPTH
                && !IGNORED.contains(&name)
                && !LEFT_OUT.contains(&name)
            {
                folders.push((path, depth + 1));
            }
        }
    }
}

/// The content of a file of at most `budget` bytes that is text.
fn text(path: &Path, budget: u64) -> Option<String> {
    let limit = FILE_BYTES.min(budget);
    let file = fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > limit {
        return None;
    }
    let mut text = String::new();
    file.take(limit).read_to_string(&mut text).ok()?;
    (!text.contains('\0')).then_some(text)
}

/// Whether the character belongs to a word that names a file.
fn in_word(character: char) -> bool {
    character.is_alphanumeric() || "_-./".contains(character)
}

/// Those of `paths` whose file name or whole path stands in one of the `texts` as a word.
fn named(texts: &[String], paths: Vec<String>) -> Vec<String> {
    let mut words = HashSet::new();
    for text in texts {
        for word in text.split(|c| !in_word(c)) {
            // A sentence can end with a dot.
            let mut word = word.trim_end_matches('.');
            words.insert(word);
            while let Some((_, rest)) = word.split_once('/') {
                words.insert(rest);
                word = rest;
            }
        }
    }
    let mut odd = 0;
    let mut is_named = |name: &str| {
        if name.chars().all(in_word) {
            return words.contains(name);
        }
        odd += 1;
        odd <= ODD_NAMES && texts.iter().any(|text| stands_in(text, name))
    };
    let paths = paths.into_iter();
    paths
        .filter(|path| {
            let name = path.rsplit('/').next().unwrap_or(path);
            is_named(name) || name != path && is_named(path)
        })
        .collect()
}

/// Whether `name`, which holds spaces or signs, stands in `text` as a whole word.
fn stands_in(text: &str, name: &str) -> bool {
    let joins = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    text.match_indices(name).any(|(start, _)| {
        let mut after = text[start + name.len()..].chars();
        let goes_on = match after.next() {
            Some('.') => after.next().is_some_and(joins),
            next => next.is_some_and(joins),
        };
        !goes_on && !text[..start].ends_with(|c| joins(c) || c == '.')
    })
}

/// Leave out what Git ignores. Without Git or a repository, nothing is.
fn drop_ignored_by_git(root: &Path, paths: &mut Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let child = Command::new("git")
        .args(["check-ignore", "-z", "--stdin"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return;
    };
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let list: String = paths.iter().map(|path| format!("{path}\0")).collect();
    // Git answers while it reads.
    let output = thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(list.as_bytes()));
        child.wait_with_output()
    });
    let Ok(output) = output else {
        return;
    };
    let ignored: HashSet<&[u8]> = output.stdout.split(|byte| *byte == 0).collect();
    paths.retain(|path| !ignored.contains(path.as_bytes()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_counts_only_as_a_whole_word() {
        let texts = vec![
            "open(\"stock.json\") # see data/rates.csv. Not mystock.txt, price.csv.bak; my list.txt"
                .to_owned(),
        ];
        let paths = [
            "stock.json",
            "a/stock.json",
            "data/rates.csv",
            "stock.txt",
            "price.csv",
            "my list.txt",
            "y list.txt",
        ];
        let paths = paths.map(str::to_owned).to_vec();
        assert_eq!(
            named(&texts, paths),
            [
                "stock.json",
                "a/stock.json",
                "data/rates.csv",
                "my list.txt"
            ]
        );
    }
}
