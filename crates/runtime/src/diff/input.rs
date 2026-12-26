//! What `ata diff` runs: a command line per side, and the inputs both sides receive.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs, iter,
    path::{MAIN_SEPARATOR, Path, PathBuf},
};

use ata_host::{STRIPPED_ENV, search_path};
use ata_types::{
    api::ApiError,
    json::{
        parse_strict,
        serde_json::{Map, Value as Json, json},
    },
    scenario::Scenario,
    value::{Data, Value},
};

use super::{copies::leaves, invalid};

/// What a program is given for one run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ProgramInput {
    /// The sample file `stdin` was read from, relative to the samples folder.
    pub sample: Option<String>,
    /// Arguments after the ones in the command line.
    pub args: Vec<String>,
    /// Bytes given on stdin.
    pub stdin: Vec<u8>,
    /// Environment variables added for this run.
    pub env: BTreeMap<String, String>,
    /// Indexes in `args` whose value ATA may change. It cannot know which values are safe to
    /// change, so whoever writes the input says it.
    pub vary: Vec<usize>,
    /// Whether ATA may change stdin. A sample needs no mark of its own.
    pub vary_stdin: bool,
}

impl ProgramInput {
    /// The input of a recorded scenario that runs a program once, without marks; `None` for any
    /// other scenario.
    pub(crate) fn from_scenario(scenario: &Scenario) -> Option<Self> {
        let [step] = &scenario.body["steps"].as_array()?[..] else {
            return None;
        };
        if step["action"] != "run" {
            return None;
        }
        let Data::Map(members) = Value::from_json(&step["input"]).ok()?.data else {
            return None;
        };
        let text = |value: Value| match value.data {
            Data::String(text) => Some(text),
            _ => None,
        };
        let mut input = Self::default();
        for (name, value) in members {
            match (text(name)?.as_str(), value.data) {
                ("args", Data::List(args)) => {
                    input.args = args.into_iter().map(text).collect::<Option<_>>()?;
                }
                ("stdin", Data::Bytes(bytes)) => input.stdin = bytes,
                ("env", Data::Map(env)) => {
                    let env = env.into_iter();
                    let env = env.map(|(name, value)| Some((text(name)?, text(value)?)));
                    input.env = env.collect::<Option<_>>()?;
                }
                _ => return None,
            }
        }
        Some(input)
    }

    /// Whether the author marked something that ATA may change. A sample is not marked by that.
    pub(super) fn is_marked(&self) -> bool {
        !self.vary.is_empty() || (self.vary_stdin && self.sample.is_none())
    }

    /// How much there is to read in this input; the smallest one becomes the example.
    pub(super) fn size(&self) -> usize {
        let args = self.args.iter().map(|arg| arg.len() + 1).sum::<usize>();
        let env = self
            .env
            .iter()
            .map(|(name, value)| name.len() + value.len() + 1);
        args + self.stdin.len() + env.sum::<usize>()
    }

    /// Whether all of it can be typed on any keyboard.
    pub(super) fn is_ascii(&self) -> bool {
        self.stdin.is_ascii()
            && self.args.iter().all(|arg| arg.is_ascii())
            && self.env.values().all(|value| value.is_ascii())
    }

    /// Whether a program is given the same, whatever is marked.
    pub(super) fn runs_like(&self, other: &Self) -> bool {
        (&self.args, &self.stdin, &self.env) == (&other.args, &other.stdin, &other.env)
    }

    /// The input in the form [`read_inputs`] accepts, with its marks and without empty optional
    /// members.
    pub fn to_json(&self) -> Json {
        let mark = |value: Json, marked| match marked {
            true => json!({ "vary": value }),
            false => value,
        };
        let args = self.args.iter().enumerate();
        let args: Vec<_> = args
            .map(|(index, argument)| mark(json!(argument), self.vary.contains(&index)))
            .collect();
        let mut members = Map::new();
        members.insert("args".into(), json!(args));
        if !self.stdin.is_empty() {
            let stdin = mark(text_or_bytes(&self.stdin), self.vary_stdin);
            members.insert("stdin".into(), stdin);
        }
        if !self.env.is_empty() {
            members.insert("env".into(), json!(self.env));
        }
        Json::Object(members)
    }
}

/// The name of an option such as `-v` or `--size=10`; `None` for a value, a negative number or
/// a single `-`.
pub(super) fn option_name(argument: &str) -> Option<&str> {
    // `-inf` parses as a number, but is more likely `-i -n -f`.
    let is_number =
        argument.contains(|digit: char| digit.is_ascii_digit()) && argument.parse::<f64>().is_ok();
    let is_option = argument.len() > 1 && argument.starts_with('-') && !is_number;
    is_option.then(|| argument.split('=').next().unwrap_or(argument))
}

/// Where the value in an argument starts: at 0, or after the `=` of `--name=value`. `None` for
/// an option without a value.
pub(crate) fn value_start(argument: &str) -> Option<usize> {
    match option_name(argument) {
        Some(name) => (name.len() < argument.len()).then_some(name.len() + 1),
        None => Some(0),
    }
}

/// UTF-8 text as a string, any other bytes as `{"$bytes": "<base64>"}` (data model §1.2).
pub(crate) fn text_or_bytes(bytes: &[u8]) -> Json {
    let data = match std::str::from_utf8(bytes) {
        Ok(text) => Data::String(text.to_owned()),
        Err(_) => Data::Bytes(bytes.to_owned()),
    };
    Value { data, native: None }.to_json()
}

/// Every file in `directory` and its subfolders as one input given on stdin, in path order.
pub fn read_samples(directory: &Path) -> Result<Vec<ProgramInput>, ApiError> {
    let mut files = Vec::new();
    collect(directory, &mut files)?;
    if files.is_empty() {
        return Err(invalid(format!("{}: no sample files", directory.display())));
    }
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let stdin = fs::read(&path).map_err(|err| failed(&path, &err))?;
            let name = path.strip_prefix(directory).unwrap_or(&path);
            Ok(ProgramInput {
                sample: Some(name.to_string_lossy().replace(MAIN_SEPARATOR, "/")),
                stdin,
                vary_stdin: true,
                ..ProgramInput::default()
            })
        })
        .collect()
}

fn collect(directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), ApiError> {
    for entry in fs::read_dir(directory).map_err(|err| failed(directory, &err))? {
        let entry = entry.map_err(|err| failed(directory, &err))?;
        let path = entry.path();
        // A linked file is a sample; a linked folder could lead back here.
        let linked = entry.file_type().map_err(|err| failed(&path, &err))?;
        let kind = fs::metadata(&path).map_err(|err| failed(&path, &err))?;
        if kind.is_file() {
            files.push(path);
        } else if linked.is_dir() {
            collect(&path, files)?;
        } else {
            return Err(invalid(format!(
                "{}: a sample must be a regular file",
                path.display()
            )));
        }
    }
    Ok(())
}

/// One input per line: a JSON object with `args` and optional `stdin` and `env`. An argument is
/// a string and `stdin` a string or, for bytes that are not UTF-8, `{"$bytes": "<base64>"}`.
/// Either can stand in `{"vary": …}` when ATA may change it.
pub fn read_inputs(text: &str) -> Result<Vec<ProgramInput>, ApiError> {
    let inputs = text
        .lines()
        .zip(1..)
        .map(|(line, number)| {
            read_input(line).map_err(|err| invalid(format!("inputs line {number}: {err}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if inputs.is_empty() {
        return Err(invalid("the inputs are empty"));
    }
    Ok(inputs)
}

/// One line of [`read_inputs`].
pub(crate) fn read_input(line: &str) -> Result<ProgramInput, String> {
    if line.trim().is_empty() {
        return Err("expected a JSON object".into());
    }
    let json = parse_strict(line).map_err(|err| err.to_string())?;
    let members = json.as_object().ok_or("expected a JSON object")?;
    let mut input = ProgramInput::default();
    let mut has_args = false;
    for (name, value) in members {
        match name.as_str() {
            "args" => {
                has_args = true;
                let args = value.as_array().ok_or(ARGS)?;
                for (index, argument) in args.iter().enumerate() {
                    let marked = marked(argument);
                    let text = plain_text(marked.unwrap_or(argument)).ok_or(ARGS)?;
                    if marked.is_some() {
                        if value_start(&text).is_none() {
                            return Err(format!(
                                "{text} is an option; mark a value with vary, not an option"
                            ));
                        }
                        input.vary.push(index);
                    }
                    input.args.push(text);
                }
            }
            "stdin" => {
                let marked = marked(value);
                input.vary_stdin = marked.is_some();
                let value = marked.unwrap_or(value);
                input.stdin = match Value::from_json(value).map(|value| value.data) {
                    Ok(Data::String(text)) => text.into_bytes(),
                    Ok(Data::Bytes(bytes)) => bytes,
                    _ => {
                        return Err(
                            "stdin must be a string or {\"$bytes\": \"<base64>\"}; {\"vary\": …} around it lets ATA change it"
                                .into(),
                        );
                    }
                };
            }
            "env" => {
                input.env = value
                    .as_object()
                    .and_then(|env| {
                        env.iter()
                            .map(|(name, value)| {
                                let valid = !name.is_empty() && !name.contains(['=', '\0']);
                                valid.then(|| Some((name.clone(), plain_text(value)?)))?
                            })
                            .collect()
                    })
                    .ok_or("env must map variable names to strings")?;
                let removed = |name: &&String| {
                    STRIPPED_ENV
                        .iter()
                        .any(|stripped| name.eq_ignore_ascii_case(stripped))
                };
                if let Some(name) = input.env.keys().find(removed) {
                    return Err(format!(
                        "env cannot set {name}, which ATA removes from every program it runs"
                    ));
                }
            }
            _ => return Err(format!("unknown member {name:?}")),
        }
    }
    if !has_args {
        return Err("args is missing; use [] for none".into());
    }
    Ok(input)
}

/// What stands in `{"vary": …}`.
fn marked(value: &Json) -> Option<&Json> {
    let members = value.as_object().filter(|members| members.len() == 1)?;
    members.get("vary")
}

const ARGS: &str =
    "args must be a list of strings without NUL; {\"vary\": \"2.5\"} marks a value ATA may change";

fn plain_text(value: &Json) -> Option<String> {
    let text = value.as_str()?;
    (!text.contains('\0')).then(|| text.to_owned())
}

/// One side's command line, ready to launch without a shell.
#[derive(Debug)]
pub(super) struct Program {
    pub(super) side: &'static str,
    pub(super) executable: PathBuf,
    pub(super) arguments: Vec<String>,
}

impl Program {
    /// Split `line` and find its executable: a bare name on `PATH`, a path from `directory`.
    pub(super) fn resolve(
        side: &'static str,
        line: &str,
        directory: &Path,
    ) -> Result<Self, ApiError> {
        let error = |err: String| invalid(format!("{side} program: {err}"));
        let mut words = split(line).map_err(error)?.into_iter();
        let name = words
            .next()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| error("the command is empty".into()))?;
        let is_path = name.contains('/') || (cfg!(windows) && name.contains('\\'));
        let executable = if is_path {
            let path = directory.join(&name);
            if !path.is_file() {
                return Err(error(format!("{name:?} is not a file")));
            }
            path
        } else {
            search_path(&name, &env::var_os("PATH").unwrap_or_default()).map_err(|err| {
                if directory.join(&name).is_file() {
                    error(format!("{err}; to run the file here, write \"./{name}\""))
                } else {
                    error(err)
                }
            })?
        };
        let arguments: Vec<_> = words.collect();
        // Better now than a program that finds nothing on every input.
        if let Some(path) = arguments.iter().find_map(|word| beside(word, directory)) {
            return Err(error(format!(
                "{path} is outside the project folder, and the programs run in a copy of only that; write {}",
                directory
                    .join(path)
                    .canonicalize()
                    .unwrap_or_default()
                    .display()
            )));
        }
        Ok(Self {
            side,
            executable,
            arguments,
        })
    }

    /// How the program can name its own files in the project in `directory`, longest first.
    pub(super) fn names(&self, directory: &Path) -> Vec<String> {
        let mut names = Vec::new();
        let words = self.arguments.iter().map(Path::new);
        for word in iter::once(self.executable.as_path()).chain(words) {
            let path = directory.join(word);
            let Ok(inner) = path.strip_prefix(directory) else {
                continue;
            };
            if path.is_file()
                && let Some(name) = path.file_name()
            {
                let full = directory.join(inner);
                let forms = [&path, &full, word, inner, Path::new(name)];
                names.extend(forms.map(|form| form.to_string_lossy().into_owned()));
            }
        }
        names.sort_unstable_by(|one, other| other.len().cmp(&one.len()).then(one.cmp(other)));
        names.dedup();
        names
    }
}

/// The path in an argument when it leads out of `directory` to something that exists.
fn beside<'a>(argument: &'a str, directory: &Path) -> Option<&'a str> {
    let path = &argument[value_start(argument)?..];
    let path_ends_in_name = Path::new(path).file_name().is_some();
    // `..` alone is more likely a text to work on.
    (path_ends_in_name && leaves(Path::new(path)) && directory.join(path).exists()).then_some(path)
}

/// What the arguments of `inputs` name outside `directory`, each once.
pub(super) fn outside(inputs: &[ProgramInput], directory: &Path) -> Vec<String> {
    let arguments = inputs.iter().flat_map(|input| &input.args);
    let paths = arguments.filter_map(|argument| beside(argument, directory));
    let paths: BTreeSet<_> = paths.collect();
    paths.into_iter().map(str::to_owned).collect()
}

/// Characters a shell would act on. Passing them to the program would compare something else
/// than what was written, so they are refused unless they are quoted.
const SHELL: [char; 7] = ['|', '&', ';', '<', '>', '$', '`'];

/// Split a command line at spaces. Single or double quotes keep a word together and pass on
/// the characters of [`SHELL`]; a backslash in a Windows path stays as it is.
pub(crate) fn split(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for character in line.chars() {
        match quote {
            Some(open) if character == open => quote = None,
            Some(_) => word.get_or_insert_default().push(character),
            None if character == '"' || character == '\'' => {
                quote = Some(character);
                word.get_or_insert_default();
            }
            None if character.is_whitespace() => words.extend(word.take()),
            None if SHELL.contains(&character) => {
                return Err(format!(
                    "{character} needs a shell and commands run without one; put it in a script, or quote it to pass it on"
                ));
            }
            None if character == '\0' => return Err("the command contains NUL".into()),
            None => word.get_or_insert_default().push(character),
        }
    }
    if let Some(open) = quote {
        return Err(format!("the quote {open} is not closed"));
    }
    words.extend(word);
    Ok(words)
}

/// The command line that [`split`] reads as `words`.
pub(crate) fn join(words: &[String]) -> String {
    let quoted = words.iter().map(|word| {
        let is_plain = |character: char| {
            !character.is_whitespace() && !SHELL.contains(&character) && !"'\"".contains(character)
        };
        match !word.is_empty() && word.chars().all(is_plain) {
            true => word.clone(),
            // A double quote cannot stand in double quotes.
            false => format!("\"{}\"", word.replace('"', r#""'"'""#)),
        }
    });
    quoted.collect::<Vec<_>>().join(" ")
}

fn failed(path: &Path, error: &std::io::Error) -> ApiError {
    invalid(format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_line_is_split_without_shell_rules() {
        for (line, expected) in [
            ("python3 old.py", vec!["python3", "old.py"]),
            ("  node   'my app.js' ", vec!["node", "my app.js"]),
            (r#"app --name="a b" """#, vec!["app", "--name=a b", ""]),
            (
                r"C:\bin\app.exe '$HOME' '|' x",
                vec![r"C:\bin\app.exe", "$HOME", "|", "x"],
            ),
        ] {
            let words = split(line).unwrap();
            assert_eq!(words, expected, "{line}");
            assert_eq!(split(&join(&words)).unwrap(), words, "{line}");
        }
        let both = ["it's \"quoted\"".to_owned(), "\"".to_owned()];
        assert_eq!(split(&join(&both)).unwrap(), both);
        assert!(split("app 'open").unwrap_err().contains("not closed"));
        for shell in [
            "old | sort",
            "old |sort",
            "a && b",
            "a; b",
            "old < in.txt",
            "old 2>/dev/null",
            "old >out",
            "old $HOME/x",
            "old `date`",
        ] {
            assert!(
                split(shell).unwrap_err().contains("needs a shell"),
                "{shell}"
            );
        }
    }

    #[test]
    fn inputs_round_trip_and_broken_lines_are_named() {
        let text = concat!(
            r#"{"args":["-n","2"],"stdin":"héllo\n","env":{"LANG":"C"}}"#,
            "\n",
            r#"{"args":[],"stdin":{"$bytes":"/w=="}}"#,
            "\n",
            r#"{"args":["round",{"vary":"-2.5"},{"vary":"--size=10"}],"stdin":{"vary":"a"}}"#,
            "\n",
            r#"{"args":[],"stdin":{"vary":{"$bytes":"/w=="}}}"#,
            "\n",
            r#"{"args":[]}"#,
            "\n",
        );
        let inputs = read_inputs(text).unwrap();
        assert_eq!(inputs[0].args, ["-n", "2"]);
        assert_eq!(inputs[0].stdin, "héllo\n".as_bytes());
        assert_eq!(inputs[0].env["LANG"], "C");
        assert_eq!(inputs[1].stdin, [0xff]);
        assert_eq!(inputs[2].args, ["round", "-2.5", "--size=10"]);
        assert_eq!(
            (&inputs[2].vary[..], inputs[2].vary_stdin),
            (&[1, 2][..], true)
        );
        assert!(!inputs[1].vary_stdin && inputs[3].vary_stdin);
        assert!(inputs[1].runs_like(&inputs[3]));
        for (line, input) in text.lines().zip(&inputs) {
            assert_eq!(parse_strict(line).unwrap(), input.to_json());
        }
        for (broken, expected) in [
            ("", "the inputs are empty"),
            (
                "{\"args\":[]}\n\n{\"args\":[]}",
                "inputs line 2: expected a JSON object",
            ),
            ("[]", "inputs line 1: expected a JSON object"),
            ("{}", "inputs line 1: args is missing"),
            (r#"{"args":[1]}"#, "inputs line 1: args must be"),
            (r#"{"args":[{"vary":1}]}"#, "inputs line 1: args must be"),
            (
                r#"{"args":[{"vary":"1","x":"2"}]}"#,
                "inputs line 1: args must be",
            ),
            (
                r#"{"args":[{"vary":"--dry-run"}]}"#,
                "inputs line 1: --dry-run is an option",
            ),
            (
                r#"{"args":[{"vary":"-inf"}]}"#,
                "inputs line 1: -inf is an option",
            ),
            (r#"{"args":["a\u0000"]}"#, "inputs line 1: args must be"),
            (r#"{"args":[],"stdin":1}"#, "inputs line 1: stdin must be"),
            (
                r#"{"args":[],"stdin":{"vary":{"vary":"a"}}}"#,
                "inputs line 1: stdin must be",
            ),
            (
                r#"{"args":[],"env":{"A=B":"x"}}"#,
                "inputs line 1: env must map",
            ),
            (r#"{"args":[],"input":""}"#, "inputs line 1: unknown member"),
            (
                r#"{"args":[],"env":{"xdg_data_home":"/x"}}"#,
                "inputs line 1: env cannot set xdg_data_home",
            ),
            (r#"{"args":[],"args":[]}"#, "inputs line 1: "),
            ("not json", "inputs line 1: "),
        ] {
            let message = read_inputs(broken).unwrap_err().message;
            assert!(message.starts_with(expected), "{broken:?}: {message}");
        }
    }

    #[test]
    fn every_file_in_the_samples_folder_is_an_input() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            read_samples(root.path())
                .unwrap_err()
                .message
                .contains("no sample files")
        );
        assert!(read_samples(&root.path().join("missing")).is_err());
        fs::create_dir(root.path().join("more")).unwrap();
        fs::write(root.path().join("b.txt"), "b").unwrap();
        fs::write(root.path().join("more/a.bin"), [0xff]).unwrap();
        let samples = read_samples(root.path()).unwrap();
        let names: Vec<_> = samples
            .iter()
            .map(|input| input.sample.as_deref())
            .collect();
        assert_eq!(names, [Some("b.txt"), Some("more/a.bin")]);
        assert_eq!(samples[1].stdin, [0xff]);
        assert!(samples.iter().all(|input| input.args.is_empty()));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_folder_is_refused_instead_of_skipped() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("a"), "a").unwrap();
        std::os::unix::fs::symlink(root.path(), root.path().join("loop")).unwrap();
        let message = read_samples(root.path()).unwrap_err().message;
        assert!(
            message.ends_with("a sample must be a regular file"),
            "{message}"
        );
    }

    #[test]
    fn a_program_is_a_name_on_path_or_a_path_from_the_folder() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("tool"), "").unwrap();
        let resolve = |line: &str| Program::resolve("old", line, root.path());
        let program = resolve("./tool -x").unwrap();
        assert!(program.executable.is_file() && program.executable.is_absolute());
        assert_eq!(program.arguments, ["-x"]);
        let names = program.names(root.path());
        let full = root.path().join("tool").to_str().unwrap().to_owned();
        assert!(
            names.contains(&full) && names.last().unwrap() == "tool",
            "{names:?}"
        );
        assert!(
            resolve("tool")
                .unwrap_err()
                .message
                .contains("write \"./tool\"")
        );
        assert!(
            resolve("./none")
                .unwrap_err()
                .message
                .contains("is not a file")
        );
        assert!(
            resolve(&format!(
                "./tool ../{}",
                root.path().file_name().unwrap().display()
            ))
            .unwrap_err()
            .message
            .contains("is outside the project folder")
        );
        assert!(resolve("./tool ..").is_ok());
        assert!(resolve("./tool ../no-such-file-here --x=./tool").is_ok());
        assert!(
            resolve(" ")
                .unwrap_err()
                .message
                .contains("the command is empty")
        );
    }
}
