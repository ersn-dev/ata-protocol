//! Working files in `.ata/work`: what `ata diff` remembers between runs. They are notes and no
//! evidence: no gate or comparison reads them, and what shows them says that nothing protects them.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use ata_host::{DEFAULT_MEMORY_MB, MAX_MEMORY_MB, multiply::RunMarks, store::FsStore};
use ata_types::{
    api::{AgentInputs, ApiError, ErrorCode},
    json::{
        canonical_json, parse_strict,
        serde_json::{Map, Value as Json, json},
    },
    scenario::Scenario,
};

use crate::{
    diff::{ProgramInput, Verdict, invalid, join, value_start},
    start::MANIFEST,
};

const SAVED: &str = "diff.json";
const LAST: &str = "last-diff.json";

/// Said when the commands were not saved and [`SavedDiff::load`] read them from the manifest.
pub(crate) const NOT_SAVED: &str = "The options and marks for ata diff are not in this copy of the project, because .ata/work is not in Git; only the commands are known. To save them again, run the first ata start command again.";

/// What `ata diff` runs when it is given no commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedDiff {
    /// Command line of the program that defines the behavior. Empty for a migration set up with a
    /// manifest that ATA did not write.
    pub old: String,
    /// Command line of the program that must behave the same.
    pub new: String,
    /// Time limit for each run, in seconds.
    pub timeout_seconds: u64,
    /// Memory limit for each run, in MiB (`0` turns it off).
    pub memory_mb: u64,
    /// Files and folders whose changes do not count.
    pub ignore_files: Vec<String>,
    /// `PATTERN=COMMAND`: files of which a command shows the content.
    pub readers: Vec<String>,
    /// Whether a difference in stderr alone counts as the same.
    pub ignore_stderr: bool,
    /// What a recorded input cannot hold, by scenario id.
    pub marks: BTreeMap<String, Marks>,
    /// Commands that print more inputs, by unit.
    pub generators: BTreeMap<String, Vec<String>>,
}

impl Default for SavedDiff {
    fn default() -> Self {
        Self {
            old: String::new(),
            new: String::new(),
            timeout_seconds: 0,
            memory_mb: DEFAULT_MEMORY_MB,
            ignore_files: Vec::new(),
            readers: Vec::new(),
            ignore_stderr: false,
            marks: BTreeMap::new(),
            generators: BTreeMap::new(),
        }
    }
}

/// What the author of an input said about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    /// Indexes of the arguments explicitly marked `vary`.
    pub args: Vec<usize>,
    /// Indexes of the arguments explicitly marked `fixed`.
    pub fixed_args: Vec<usize>,
    /// Whether `stdin` was explicitly marked `vary`.
    pub stdin: bool,
    /// Whether `stdin` was explicitly marked `fixed`.
    pub fixed_stdin: bool,
    /// Per-input file paths explicitly marked `vary`.
    pub vary_files: BTreeSet<String>,
    /// Per-input file paths explicitly marked `fixed`.
    pub fixed_files: BTreeSet<String>,
    /// Environment variable names explicitly marked `vary`.
    pub vary_env: BTreeSet<String>,
    /// Environment variable names explicitly marked `fixed`.
    pub fixed_env: BTreeSet<String>,
    /// The sample file that stdin was read from.
    pub sample: Option<String>,
}

impl Marks {
    /// Add what is marked in `input`, which is the same input. Re-adding a position with the
    /// opposite mark (`vary` vs `fixed`) clears the conflicting mark. Only a sample that nobody
    /// marked keeps its name here.
    pub(crate) fn add(&mut self, input: &ProgramInput) {
        for &index in &input.vary {
            self.fixed_args.retain(|&fixed| fixed != index);
            if !self.args.contains(&index) {
                self.args.push(index);
            }
        }
        for &index in &input.fixed {
            self.args.retain(|&vary| vary != index);
            if !self.fixed_args.contains(&index) {
                self.fixed_args.push(index);
            }
        }
        self.args.sort_unstable();
        self.fixed_args.sort_unstable();
        if input.vary_stdin {
            let is_known_sample = !self.stdin || self.sample.is_some();
            self.sample = input.sample.clone().filter(|_| is_known_sample);
            self.stdin = true;
            self.fixed_stdin = false;
        } else if input.fixed_stdin {
            self.fixed_stdin = true;
            self.stdin = false;
        } else if input.sample.is_some() && self.sample.is_none() && !self.stdin {
            self.sample.clone_from(&input.sample);
        }
        for path in &input.vary_files {
            self.fixed_files.remove(path);
            self.vary_files.insert(path.clone());
        }
        for path in &input.fixed_files {
            self.vary_files.remove(path);
            self.fixed_files.insert(path.clone());
        }
        for name in &input.vary_env {
            self.fixed_env.remove(name);
            self.vary_env.insert(name.clone());
        }
        for name in &input.fixed_env {
            self.vary_env.remove(name);
            self.fixed_env.insert(name.clone());
        }
    }

    /// Convert persisted marks to [`RunMarks`] for [`ata_host::multiply`].
    pub fn to_run_marks(&self) -> RunMarks {
        RunMarks {
            vary_args: self.args.iter().copied().collect(),
            fixed_args: self.fixed_args.iter().copied().collect(),
            vary_stdin: self.stdin,
            fixed_stdin: self.fixed_stdin,
            vary_files: self.vary_files.clone(),
            fixed_files: self.fixed_files.clone(),
            vary_env: self.vary_env.clone(),
            fixed_env: self.fixed_env.clone(),
        }
    }

    /// Whether any position is explicitly marked `fixed`.
    pub fn has_fixed(&self) -> bool {
        !self.fixed_args.is_empty()
            || self.fixed_stdin
            || !self.fixed_files.is_empty()
            || !self.fixed_env.is_empty()
    }
}

impl SavedDiff {
    /// What was saved for a migration whose manifest ATA wrote. When nothing was, as in a fresh
    /// clone, the commands are read from the manifest in `root`, and the second value is true.
    pub(crate) fn load(store: &FsStore, root: &Path) -> Result<(Self, bool), ApiError> {
        if let Some(saved) = Self::read(store)? {
            return Ok((saved, false));
        }
        let text = fs::read_to_string(root.join(MANIFEST)).ok();
        let manifest = text.and_then(|text| parse_strict(&text).ok());
        let saved = manifest.and_then(|manifest| Self::from_manifest(&manifest));
        saved.map(|saved| (saved, true)).ok_or_else(|| {
            invalid(format!(
                "the commands of this migration are not saved here, because .ata/work is not in Git, and {MANIFEST} cannot be read. Restore it, or run the first ata start command again"
            ))
        })
    }

    pub(crate) fn from_manifest(manifest: &Json) -> Option<Self> {
        let slots = |side: &str| manifest.pointer(&format!("/{side}/driver/slots"));
        let command = |side: &str| {
            let words = slots(side)?["program"].as_array()?.iter();
            let words = words.map(|word| match &word["run_file"] {
                // A bare name would be looked up on PATH.
                Json::String(path) if !path.contains('/') => Some(format!("./{path}")),
                Json::String(path) => Some(path.clone()),
                _ => word.as_str().map(str::to_owned),
            });
            Some(join(&words.collect::<Option<Vec<_>>>()?))
        };
        let memory_mb = memory_mb(slots("sources/old")?.get("memory_mb"))?;
        Some(Self {
            old: command("sources/old")?,
            new: command("targets/new")?,
            timeout_seconds: seconds(&slots("sources/old")?["timeout_seconds"])?,
            memory_mb,
            ..Self::default()
        })
    }

    /// The recorded input with its marks, when it is one run of a program.
    pub(crate) fn input(&self, scenario: &Scenario) -> Option<ProgramInput> {
        let mut input = ProgramInput::from_scenario(scenario)?;
        if let Some(marks) = self.marks.get(&scenario.scenario_id) {
            // The file can be changed by hand.
            let has_value = |index: &&usize| {
                let argument = input.args.get(**index);
                argument.is_some_and(|argument| value_start(argument).is_some())
            };
            input.vary = marks.args.iter().filter(has_value).copied().collect();
            input.fixed = marks
                .fixed_args
                .iter()
                .filter(|&&index| index < input.args.len())
                .copied()
                .collect();
            input.vary_stdin = marks.stdin;
            input.fixed_stdin = marks.fixed_stdin;
            input.vary_files = marks
                .vary_files
                .iter()
                .filter(|path| input.files.contains_key(*path))
                .cloned()
                .collect();
            input.fixed_files = marks
                .fixed_files
                .iter()
                .filter(|path| input.files.contains_key(*path))
                .cloned()
                .collect();
            input.vary_env = marks
                .vary_env
                .iter()
                .filter(|name| input.env.contains_key(*name))
                .cloned()
                .collect();
            input.fixed_env = marks
                .fixed_env
                .iter()
                .filter(|name| input.env.contains_key(*name))
                .cloned()
                .collect();
            input.sample.clone_from(&marks.sample);
        }
        Some(input)
    }

    /// Saved `RunMarks` keyed by `scenario_id`, for [`ata_host::multiply::generate_secret_with_marks`].
    pub(crate) fn run_marks(&self) -> BTreeMap<String, RunMarks> {
        self.marks
            .iter()
            .filter_map(|(id, marks)| {
                let run_marks = marks.to_run_marks();
                (!run_marks.is_empty()).then(|| (id.clone(), run_marks))
            })
            .collect()
    }

    /// Forget the marks of inputs that are not in `shown`: an id here must not tell of a hidden
    /// one. Returns whether there were some.
    pub(crate) fn keep_shown(&mut self, shown: &AgentInputs) -> bool {
        let shown = shown.scenarios.iter();
        let shown: BTreeSet<_> = shown.map(|input| input.scenario_id.as_str()).collect();
        let before = self.marks.len();
        self.marks.retain(|id, _| shown.contains(id.as_str()));
        self.marks.len() < before
    }

    /// Read what was saved; `None` when nothing was.
    pub fn read(store: &FsStore) -> Result<Option<Self>, ApiError> {
        let Some(text) = store.read_work(SAVED)? else {
            return Ok(None);
        };
        let saved = parse_strict(&text).ok();
        let saved = saved.and_then(|json| Self::from_json(&json));
        saved.map(Some).ok_or_else(|| ApiError {
            code: ErrorCode::InvalidStateFile,
            message: format!(
                ".ata/work/{SAVED} cannot be read. It holds only the commands and options of ata diff, so delete it and run the first ata start command again"
            ),
        })
    }

    /// Replace what was saved.
    pub fn write(&self, store: &FsStore) -> Result<(), ApiError> {
        write(store, SAVED, &self.to_json())
    }

    fn to_json(&self) -> Json {
        let marks = self.marks.iter().map(|(id, marks)| {
            let mut obj = Map::new();
            obj.insert("args".into(), json!(marks.args));
            obj.insert("stdin".into(), json!(marks.stdin));
            obj.insert("sample".into(), json!(marks.sample));
            if !marks.fixed_args.is_empty() {
                obj.insert("fixed_args".into(), json!(marks.fixed_args));
            }
            if marks.fixed_stdin {
                obj.insert("fixed_stdin".into(), json!(true));
            }
            if !marks.vary_files.is_empty() {
                obj.insert("vary_files".into(), json!(marks.vary_files));
            }
            if !marks.fixed_files.is_empty() {
                obj.insert("fixed_files".into(), json!(marks.fixed_files));
            }
            if !marks.vary_env.is_empty() {
                obj.insert("vary_env".into(), json!(marks.vary_env));
            }
            if !marks.fixed_env.is_empty() {
                obj.insert("fixed_env".into(), json!(marks.fixed_env));
            }
            (id.clone(), Json::Object(obj))
        });
        json!({
            "old": self.old,
            "new": self.new,
            "timeout_seconds": self.timeout_seconds,
            "memory_mb": self.memory_mb,
            "ignore_files": self.ignore_files,
            "readers": self.readers,
            "ignore_stderr": self.ignore_stderr,
            "marks": marks.collect::<Map<_, _>>(),
            "generators": self.generators,
        })
    }

    fn from_json(json: &Json) -> Option<Self> {
        let optional = |value: &Json| match value {
            Json::Null => Some(None),
            value => value.as_str().map(|text| Some(text.to_owned())),
        };
        let optional_usizes = |value: Option<&Json>| match value {
            None => Some(Vec::new()),
            Some(value) => value
                .as_array()?
                .iter()
                .map(|index| usize::try_from(index.as_u64()?).ok())
                .collect(),
        };
        let optional_string_set = |value: Option<&Json>| match value {
            None => Some(BTreeSet::new()),
            Some(value) => Some(strings(value)?.into_iter().collect()),
        };
        let marks = json["marks"].as_object()?.iter().map(|(id, marks)| {
            let args = optional_usizes(Some(&marks["args"]))?;
            let fixed_args = optional_usizes(marks.get("fixed_args"))?;
            let fixed_stdin = match marks.get("fixed_stdin") {
                None => false,
                Some(value) => value.as_bool()?,
            };
            let marks = Marks {
                args,
                fixed_args,
                stdin: marks["stdin"].as_bool()?,
                fixed_stdin,
                vary_files: optional_string_set(marks.get("vary_files"))?,
                fixed_files: optional_string_set(marks.get("fixed_files"))?,
                vary_env: optional_string_set(marks.get("vary_env"))?,
                fixed_env: optional_string_set(marks.get("fixed_env"))?,
                sample: optional(&marks["sample"])?,
            };
            Some((id.clone(), marks))
        });
        let generators = json["generators"].as_object()?.iter();
        let generators = generators.map(|(unit, list)| Some((unit.clone(), strings(list)?)));
        let memory_mb = memory_mb(json.get("memory_mb"))?;
        Some(Self {
            old: json["old"].as_str()?.to_owned(),
            new: json["new"].as_str()?.to_owned(),
            timeout_seconds: seconds(&json["timeout_seconds"])?,
            memory_mb,
            ignore_files: strings(&json["ignore_files"])?,
            readers: strings(&json["readers"])?,
            ignore_stderr: json["ignore_stderr"].as_bool()?,
            marks: marks.collect::<Option<_>>()?,
            generators: generators.collect::<Option<_>>()?,
        })
    }
}

const VERDICTS: [(Verdict, &str); 3] = [
    (Verdict::NoDifference, "no-difference"),
    (Verdict::Difference, "difference"),
    (Verdict::NotChecked, "not-checked"),
];

/// The name of a verdict in the note of the last `ata diff`.
pub(crate) fn verdict_name(verdict: Verdict) -> &'static str {
    let named = VERDICTS.iter().find(|(known, _)| *known == verdict);
    named.map_or("not-checked", |(_, name)| name)
}

/// Keep the last answer of `ata diff`, for the commands that show how the work stands.
pub fn write_last(store: &FsStore, answer: &Json) -> Result<(), ApiError> {
    write(store, LAST, answer)
}

/// The last answer of `ata diff`, as [`write_last`] kept it. Anyone can change the file, so it is a
/// working result and no evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastDiff {
    /// When it ended.
    pub at: String,
    /// The unit that was compared.
    pub part: String,
    /// What came out.
    pub result: LastResult,
}

/// What the last `ata diff` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LastResult {
    /// The programs were compared.
    Compared {
        /// What the answer said as a whole. The counts alone do not say it: nothing is proven
        /// when, for example, the programs changed files of the project.
        verdict: Verdict,
        /// How many inputs ran, made and generated ones included.
        inputs: u64,
        /// On how many of them both programs did the same.
        same: u64,
        /// On how many they differed.
        different: u64,
        /// How many could not be compared.
        not_checked: u64,
        /// The first group of differences.
        first: Option<FirstDifference>,
    },
    /// Nothing was compared, for this reason.
    Stopped(String),
}

/// The first group of differences of the last `ata diff`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstDifference {
    /// On how many inputs it was seen.
    pub count: u64,
    /// What differs, such as `stdout`.
    pub differs: Vec<String>,
    /// The smallest input, as a line that `ata add` takes. A policy that came later may hide it, so
    /// it is not for display when the policy hides inputs.
    pub input: Json,
}

impl LastDiff {
    /// The last answer that was kept. `None` when there is none that can be read: a damaged note
    /// must not stop a command that only shows it.
    pub fn read(store: &FsStore) -> Option<Self> {
        let text = store.read_work(LAST).ok()??;
        Self::from_json(&parse_strict(&text).ok()?)
    }

    fn from_json(json: &Json) -> Option<Self> {
        let result = match (json.get("result"), json.get("error")) {
            (Some(result), None) => {
                let first = result["groups"].as_array()?.first().map(|group| {
                    Some(FirstDifference {
                        count: group["count"].as_u64()?,
                        differs: strings(&group["differs"])?,
                        input: group["example"]["input"].clone(),
                    })
                });
                let verdict = VERDICTS
                    .iter()
                    .find(|(_, name)| json["verdict"] == *name)?
                    .0;
                LastResult::Compared {
                    verdict,
                    inputs: result["inputs"].as_u64()?,
                    same: result["same"].as_u64()?,
                    different: result["different"].as_u64()?,
                    not_checked: result["not_checked"].as_array()?.len() as u64,
                    first: match first {
                        Some(first) => Some(first?),
                        None => None,
                    },
                }
            }
            (None, Some(error)) => LastResult::Stopped(error["message"].as_str()?.to_owned()),
            _ => return None,
        };
        Some(Self {
            at: json["at"].as_str()?.to_owned(),
            part: json["part"].as_str()?.to_owned(),
            result,
        })
    }

    /// Encode it for an answer; only the counts with `counts_only`.
    pub(crate) fn to_json(&self, counts_only: bool) -> Json {
        let mut value = json!({ "at": self.at, "protected": false });
        match &self.result {
            LastResult::Compared {
                verdict,
                inputs,
                same,
                different,
                not_checked,
                first,
            } => {
                value["verdict"] = json!(verdict_name(*verdict));
                value["inputs"] = json!(inputs);
                value["same"] = json!(same);
                value["different"] = json!(different);
                value["not_checked"] = json!(not_checked);
                if let Some(first) = first.as_ref().filter(|_| !counts_only) {
                    value["first"] = json!({
                        "count": first.count,
                        "differs": first.differs,
                        "input": first.input,
                    });
                }
            }
            LastResult::Stopped(_) if counts_only => value["stopped"] = json!(true),
            LastResult::Stopped(reason) => value["stopped"] = json!(reason),
        }
        value
    }
}

fn write(store: &FsStore, name: &str, json: &Json) -> Result<(), ApiError> {
    let mut text = canonical_json(json).map_err(crate::storage_failure)?;
    text.push('\n');
    store.write_work(name, &text)
}

fn seconds(value: &Json) -> Option<u64> {
    let seconds = value.as_u64()?;
    (1..=u32::MAX.into()).contains(&seconds).then_some(seconds)
}

fn memory_mb(value: Option<&Json>) -> Option<u64> {
    match value {
        None => Some(DEFAULT_MEMORY_MB),
        Some(value) => value.as_u64().filter(|&mb| mb <= MAX_MEMORY_MB),
    }
}

fn strings(list: &Json) -> Option<Vec<String>> {
    let items = list.as_array()?.iter();
    items.map(|item| item.as_str().map(str::to_owned)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_answer_is_read_and_a_damaged_one_is_no_answer() {
        let root = tempfile::tempdir().unwrap();
        let store = FsStore::with_key_dir(root.path().to_owned(), root.path().join("keys"));
        assert_eq!(LastDiff::read(&store), None);
        let input = json!({"args": ["secret"]});
        let answer = json!({"at": "t", "part": "main", "verdict": "difference", "result": {
            "inputs": 5, "same": 3, "different": 1, "not_checked": [{"reason": "late"}],
            "groups": [{"count": 1, "differs": ["stdout"], "example": {"input": input}}],
        }});
        write_last(&store, &answer).unwrap();
        let last = LastDiff::read(&store).unwrap();
        assert_eq!((last.at.as_str(), last.part.as_str()), ("t", "main"));
        let shown = last.to_json(false);
        assert_eq!(
            (&shown["different"], &shown["not_checked"]),
            (&json!(1), &json!(1))
        );
        assert_eq!(shown["first"]["input"], input);
        assert!(!last.to_json(true).to_string().contains("secret"));

        let stopped = json!({"at": "t", "part": "main", "error": {"code": "x", "message": "no"}});
        write_last(&store, &stopped).unwrap();
        let last = LastDiff::read(&store).unwrap();
        assert_eq!(last.result, LastResult::Stopped("no".into()));
        for damaged in ["{", "{}", r#"{"at":"t","part":"main","result":{}}"#] {
            store.write_work(LAST, damaged).unwrap();
            assert_eq!(LastDiff::read(&store), None, "{damaged}");
        }
    }

    #[test]
    fn what_was_saved_is_read_again() {
        let root = tempfile::tempdir().unwrap();
        let store = FsStore::with_key_dir(root.path().to_owned(), root.path().join("keys"));
        assert_eq!(SavedDiff::read(&store).unwrap(), None);
        let mut saved = SavedDiff {
            old: "python3 old.py".into(),
            new: "node new.js".into(),
            timeout_seconds: 10,
            ..SavedDiff::default()
        };
        for mb in [DEFAULT_MEMORY_MB, 2048, 0] {
            saved.memory_mb = mb;
            saved.write(&store).unwrap();
            assert_eq!(SavedDiff::read(&store).unwrap().as_ref(), Some(&saved));
            saved.ignore_files = vec!["log".into()];
            saved.readers = vec!["a.db=sqlite3 {} .dump".into()];
            saved.ignore_stderr = true;
            let marks = Marks {
                args: vec![0, 2],
                fixed_args: vec![1],
                stdin: true,
                fixed_stdin: false,
                vary_files: BTreeSet::from(["in.txt".into()]),
                fixed_files: BTreeSet::from(["cfg.json".into()]),
                vary_env: BTreeSet::new(),
                fixed_env: BTreeSet::from(["MODE".into()]),
                sample: Some("a.txt".into()),
            };
            saved.marks.insert("sha256:1".into(), marks);
            saved.generators.insert("main".into(), vec!["gen".into()]);
        }
        // Older diff.json without `memory_mb` or new `fixed_*` / `*_files` / `*_env` mark fields
        // loads cleanly with defaults.
        let legacy = json!({
            "old": "python3 old.py",
            "new": "node new.js",
            "timeout_seconds": 10,
            "ignore_files": [],
            "readers": [],
            "ignore_stderr": false,
            "marks": {
                "sha256:legacy": {"args": [1], "stdin": true, "sample": null}
            },
            "generators": {},
        });
        store.write_work(SAVED, &legacy.to_string()).unwrap();
        let read_legacy = SavedDiff::read(&store).unwrap().unwrap();
        assert_eq!(read_legacy.memory_mb, DEFAULT_MEMORY_MB);
        assert_eq!(
            read_legacy.marks["sha256:legacy"],
            Marks {
                args: vec![1],
                stdin: true,
                ..Marks::default()
            }
        );

        // Values above MAX_MEMORY_MB are rejected.
        let mut over = legacy;
        over["memory_mb"] = json!(MAX_MEMORY_MB + 1);
        store.write_work(SAVED, &over.to_string()).unwrap();
        assert!(SavedDiff::read(&store).is_err());

        store.write_work(SAVED, r#"{"old":1}"#).unwrap();
        let message = SavedDiff::read(&store).unwrap_err().message;
        assert!(message.contains("delete it"), "{message}");
    }

    #[test]
    fn adding_vary_clears_conflicting_fixed_marks_and_vice_versa() {
        let mut marks = Marks::default();
        let locked = ProgramInput {
            args: vec!["sub".into(), "42".into()],
            fixed: vec![1],
            fixed_stdin: true,
            fixed_files: BTreeSet::from(["rules.txt".into()]),
            fixed_env: BTreeSet::from(["MODE".into()]),
            ..ProgramInput::default()
        };
        marks.add(&locked);
        assert!(marks.has_fixed());
        assert_eq!(marks.fixed_args, [1]);
        assert!(marks.fixed_stdin);
        assert!(marks.fixed_files.contains("rules.txt"));
        assert!(marks.fixed_env.contains("MODE"));

        let unlocked = ProgramInput {
            args: vec!["sub".into(), "42".into()],
            vary: vec![1],
            vary_stdin: true,
            vary_files: BTreeSet::from(["rules.txt".into()]),
            vary_env: BTreeSet::from(["MODE".into()]),
            ..ProgramInput::default()
        };
        marks.add(&unlocked);
        assert!(!marks.has_fixed());
        assert_eq!(marks.args, [1]);
        assert!(marks.stdin);
        assert!(marks.vary_files.contains("rules.txt"));
        assert!(marks.vary_env.contains("MODE"));

        // Re-fixing clears vary again.
        marks.add(&locked);
        assert!(marks.has_fixed());
        assert!(marks.args.is_empty());
        assert!(!marks.stdin);
        assert!(marks.vary_files.is_empty());
        assert!(marks.vary_env.is_empty());
    }
}
