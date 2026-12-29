//! One run of the old program before anything is set up. Catching a forgotten file or variable
//! here saves a round trip through `ata start --again` and a re-record decision later.

use std::{
    collections::BTreeSet,
    env,
    path::{Path, PathBuf},
};

use ata_host::{STRIPPED_ENV, Tool};
use ata_types::{api::ApiError, scenario::PointObservation, sides::OriginalSide, value::Data};

use super::{
    Inputs,
    manifest::{MANIFEST, Plan, SOURCE, UNIT, is_reserved, one_holds_the_other, project_path},
};
use crate::{diff::invalid, proposals::changed_files_in, side_error, tool_session};

/// How the command driver shows the folder that a program runs in.
const RUN_DIRECTORY: &str = "/run-directory/";
/// How many lines at the end of an error text are searched for names.
const LINES: usize = 50;
/// How much of an error text is shown.
const WIDTH: usize = 200;

/// Run the old program of `plan` on `inputs` from the manifest at `path`. Returns what the user
/// should know and the project-relative paths seen in `changed_files`; an error when these results
/// could not be used.
pub(super) fn run(
    root: &Path,
    workspace: &Path,
    path: PathBuf,
    plan: &Plan,
    inputs: &Inputs,
) -> Result<(Vec<String>, BTreeSet<String>), ApiError> {
    let tool = Tool::load_manifest(path, None).map_err(|err| side_error(MANIFEST, None, err))?;
    tool.check_project_files(root, workspace)
        .map_err(|err| invalid(err.message))?;
    let (_, reply) = tool
        .original(tool_session(root, workspace, tool.target_name(), None))
        .run_scenarios(UNIT.into(), SOURCE.into(), inputs.scenarios.clone())
        .map_err(|err| invalid(format!("the old program could not run: {}", err.message)))?;
    if let Some(failure) = reply.failures.first() {
        let more = match reply.failures.len() - 1 {
            0 => String::new(),
            more => format!(" The same goes for {more} more."),
        };
        let hint = if failure.reason.contains("memory limit") {
            "Leave the input out, or raise the limit with --memory-mb (or --memory-mb 0 to turn it off)"
        } else {
            "Leave the input out, or give the program more time with --timeout-seconds"
        };
        return Err(invalid(format!(
            "the old program gave no result for the input {}: {}.{more} Nothing was set up. {hint}",
            inputs.shown(&failure.scenario_id),
            failure.reason
        )));
    }
    let observed_files = changed_files_in(&reply.observations);
    let mut failed = 0;
    let mut first_error = String::new();
    let (mut files, mut variables) = (BTreeSet::new(), BTreeSet::new());
    for record in &reply.observations {
        let Some(stderr) = failed_with(record) else {
            continue;
        };
        failed += 1;
        if first_error.is_empty() {
            first_error = last_line(&stderr);
        }
        let given = inputs.variables(&record.scenario_id);
        for name in Names::in_text(&stderr) {
            if let Some(file) = name.file(root, plan) {
                files.insert(file);
            }
            for word in name
                .text
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            {
                if !given.contains(&word) && is_kept_back(word, plan) {
                    variables.insert(word.to_owned());
                }
            }
        }
    }
    if failed == 0 {
        return Ok((Vec::new(), observed_files));
    }
    let error = match first_error.is_empty() {
        true => String::new(),
        false => format!(" It ended with: {first_error}."),
    };
    let every = failed == inputs.scenarios.len();
    let named: Vec<_> = files.into_iter().chain(variables.iter().cloned()).collect();
    if named.is_empty() {
        let warnings = match every {
            true => vec![format!(
                "The old program failed on every input, so failing is all that the new one has to do. Check the command and the inputs.{error}"
            )],
            false => Vec::new(),
        };
        return Ok((warnings, observed_files));
    }
    let options = named.iter().map(|name| match variables.contains(name) {
        true => format!("--pass-env {name}"),
        false => format!("--shared {name}"),
    });
    let options = options.collect::<Vec<_>>().join(" ");
    let named = named.join(", ");
    if every {
        return Err(invalid(format!(
            "the old program failed on every input, and its error names {named}, which exists here but which the program does not get.{error} Nothing was set up. Run the same command again with {options}"
        )));
    }
    Ok((
        vec![format!(
            "The old program failed on {failed} of {} inputs, and its error names {named}, which exists here but which the program does not get.{error} If that is why it failed, run ata start --again with {options} (and the commands); replacing recorded results still asks for a decision.",
            inputs.scenarios.len()
        )],
        observed_files,
    ))
}

/// The error text of a run that did not end with 0.
fn failed_with(record: &PointObservation) -> Option<String> {
    let values = &record.observation.values;
    if let Some(Data::Int(code)) = values.get("exit_code").map(|value| &value.data)
        && code.to_string() == "0"
    {
        return None;
    }
    Some(match values.get("stderr").map(|value| &value.data) {
        Some(Data::Bytes(text)) => String::from_utf8_lossy(text).into_owned(),
        _ => String::new(),
    })
}

fn last_line(text: &str) -> String {
    let line = text.trim_end().lines().last().unwrap_or_default().trim();
    line.chars().take(WIDTH).collect()
}

/// Whether the variable is set here and not passed on.
fn is_kept_back(name: &str, plan: &Plan) -> bool {
    name.len() > 1
        && env::var_os(name).is_some()
        && !plan.pass_env.iter().any(|passed| passed == name)
        && !STRIPPED_ENV.contains(&name)
}

/// A word or a quoted part of an error text.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Names<'a> {
    text: &'a str,
    /// Written like a name, and not like one more word of a sentence.
    is_name: bool,
}

impl<'a> Names<'a> {
    /// Each one once.
    fn in_text(text: &'a str) -> BTreeSet<Self> {
        let mut names = BTreeSet::new();
        for line in text.lines().rev().take(LINES) {
            for quote in ['\'', '"', '`'] {
                // Every second part stands between two of them.
                let quoted = line.split(quote).skip(1).step_by(2);
                names.extend(quoted.map(|text| Self {
                    text,
                    is_name: true,
                }));
            }
            let words = line.split_inclusive(|c: char| c.is_whitespace() || ":=,;()[]".contains(c));
            names.extend(words.map(|word| {
                let text =
                    word.trim_matches(|c: char| c.is_whitespace() || ":=,;()[]<>'\"`".contains(c));
                Self {
                    text,
                    is_name: word.ends_with(':') || text.contains(['/', '.']),
                }
            }));
        }
        names
    }

    /// The path when it is in the project and the old program does not get it.
    fn file(&self, root: &Path, plan: &Plan) -> Option<String> {
        // A sentence can end with a dot.
        let texts = [self.text, self.text.trim_end_matches('.')];
        let mut paths = texts
            .into_iter()
            .filter(|_| self.is_name)
            .filter_map(|text| {
                let text = text.strip_prefix(RUN_DIRECTORY).unwrap_or(text);
                let path = Path::new(text);
                let path = path.is_relative().then(|| project_path(root, path))??;
                root.join(&path).exists().then_some(path)
            });
        let path = paths.next()?;
        // Neither program can share its own files.
        let mut known = plan.shared.iter().chain([&plan.old, &plan.new]);
        let is_known = is_reserved(&path) || known.any(|known| one_holds_the_other(&path, known));
        (!is_known).then_some(path)
    }
}

#[cfg(test)]
mod tests {
    use ata_types::json::serde_json::Value as Json;

    use super::*;

    #[test]
    fn an_error_text_names_files_of_the_project() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        for folder in ["src", "data", "test", "my data"] {
            std::fs::create_dir(root.join(folder)).unwrap();
            std::fs::write(root.join(folder).join("a.csv"), "").unwrap();
        }
        let plan = Plan {
            old: "src".into(),
            new: "port".into(),
            shared: vec!["test".into()],
            pass_env: Vec::new(),
            manifest: Json::Null,
        };
        std::fs::write(root.join("my data/one.csv"), "").unwrap();
        for (text, expected) in [
            ("No such file: 'data/a.csv'", &["data/a.csv"][..]),
            ("cat: data/a.csv: No such file", &["data/a.csv"]),
            ("cannot open /run-directory/data/a.csv.", &["data/a.csv"]),
            ("cannot open \"my data/one.csv\"", &["my data/one.csv"]),
            ("ls: data: not found", &["data"]),
            ("this data is wrong", &[]),
            ("in src/a.csv and test/a.csv, not in data/b.csv", &[]),
            ("see /data/a.csv or ../data/a.csv", &[]),
        ] {
            let names = Names::in_text(text);
            let files = names.iter().filter_map(|name| name.file(&root, &plan));
            let files: BTreeSet<_> = files.collect();
            assert!(files.iter().eq(expected), "{text}: {files:?}");
        }
    }
}
