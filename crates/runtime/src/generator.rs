//! Custom input generators for `ata diff` and `ata --final`: content digests, provenance, and
//! subprocess execution.

use std::{collections::BTreeMap, fs, path::Path, process::Command, time::Duration};

use ata_host::{
    ProgramRun, STRIPPED_ENV, exit_code, folder::slash_path, memory_bytes_of_mb, run_program,
};
use ata_types::{
    api::ApiError,
    json::{canonical_json, digest, reader_digest, serde_json::json},
    scenario::{ProducerIdentity, ProvenanceRecord, Scenario, is_name},
};

use crate::{
    diff::{MAX_CAPTURE, Program, invalid, leaves, split, value_start},
    start::Inputs,
};

/// Environment variable passing the deterministic (`0` in `ata diff`) or secret CSPRNG (`ata --final`) seed.
pub(crate) const SEED_ENV: &str = "ATA_SEED";

/// Environment variable passing the maximum number of inputs requested from the generator.
pub(crate) const COUNT_ENV: &str = "ATA_COUNT";

/// Identity of a registered custom generator: its command line and content digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratorIdentity {
    /// Command line as registered with `ata add --as generator`.
    pub command: String,
    /// Deterministic `sha256:` digest of the command words and project-local files.
    pub digest: String,
}

/// Compute the deterministic content digest for generator command `line` rooted at `root`.
///
/// Covers the parsed command words and every resolved project-local regular file referenced by
/// the command (local executable paths and any word resolving to a regular file inside `root`).
/// Rejects empty commands, relative paths escaping `root`, and unreadable local files; allows
/// external system executables (e.g. `python3`, `/usr/bin/python3`) without hashing them.
pub fn generator_identity(line: &str, root: &Path) -> Result<GeneratorIdentity, ApiError> {
    let words = split(line).map_err(|err| invalid(format!("generator program: {err}")))?;
    if words.first().is_none_or(String::is_empty) {
        return Err(invalid("generator program: the command is empty"));
    }
    let canonical_root =
        fs::canonicalize(root).map_err(|err| invalid(format!("{}: {err}", root.display())))?;
    let mut files = BTreeMap::new();

    for (index, word) in words.iter().enumerate() {
        if word.is_empty() {
            continue;
        }
        let raw = Path::new(word);
        if raw.is_relative() && leaves(raw) {
            return Err(invalid(format!(
                "generator {line}: path {word:?} escapes the project folder"
            )));
        }
        if index == 0 {
            let is_path = word.contains('/') || (cfg!(windows) && word.contains('\\'));
            if !is_path {
                // Bare command resolved on PATH (e.g. `python3`): allowed without hashing.
                continue;
            }
            let candidate = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                canonical_root.join(raw)
            };
            let canon = match fs::canonicalize(&candidate) {
                Ok(path) => path,
                Err(err) if raw.is_relative() => {
                    return Err(invalid(format!(
                        "generator {line}: cannot resolve {word:?}: {err}"
                    )));
                }
                Err(_) => continue,
            };
            match canon.strip_prefix(&canonical_root) {
                Ok(rel) => {
                    if !canon.is_file() {
                        return Err(invalid(format!(
                            "generator {line}: {word:?} is not a regular file"
                        )));
                    }
                    let file_digest = hash_file(&canon, line, word)?;
                    files.insert(slash_path(rel), file_digest);
                }
                Err(_) if raw.is_relative() => {
                    return Err(invalid(format!(
                        "generator {line}: path {word:?} escapes the project folder"
                    )));
                }
                Err(_) => {
                    // External absolute executable (e.g. `/usr/bin/python3`): allowed without hashing.
                }
            }
            continue;
        }

        let mut tokens = vec![word.as_str()];
        if let Some(offset) = value_start(word)
            && offset > 0
            && offset < word.len()
        {
            tokens.push(&word[offset..]);
        }
        for token in tokens {
            let raw = Path::new(token);
            if raw.is_relative() && leaves(raw) {
                return Err(invalid(format!(
                    "generator {line}: path {word:?} escapes the project folder"
                )));
            }
            let candidate = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                canonical_root.join(raw)
            };
            match fs::symlink_metadata(&candidate) {
                Ok(_) => {
                    let canon = fs::canonicalize(&candidate).map_err(|err| {
                        invalid(format!("generator {line}: cannot resolve {word:?}: {err}"))
                    })?;
                    match canon.strip_prefix(&canonical_root) {
                        Ok(rel) => {
                            if canon.is_file() {
                                let file_digest = hash_file(&canon, line, word)?;
                                files.insert(slash_path(rel), file_digest);
                            }
                        }
                        Err(_) => {
                            return Err(invalid(format!(
                                "generator {line}: path {word:?} escapes the project folder"
                            )));
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotADirectory => {}
                Err(err)
                    if raw.is_relative() && err.kind() == std::io::ErrorKind::PermissionDenied =>
                {
                    return Err(invalid(format!(
                        "generator {line}: cannot read {word:?}: {err}"
                    )));
                }
                Err(_) => {}
            }
        }
    }

    let doc = json!({
        "command": words,
        "files": files,
    });
    let canonical =
        canonical_json(&doc).map_err(|err| invalid(format!("generator {line}: {err}")))?;
    Ok(GeneratorIdentity {
        command: line.to_owned(),
        digest: digest(&canonical),
    })
}

fn hash_file(path: &Path, line: &str, word: &str) -> Result<String, ApiError> {
    let file = fs::File::open(path)
        .map_err(|err| invalid(format!("generator {line}: cannot read {word:?}: {err}")))?;
    reader_digest(file)
        .map_err(|err| invalid(format!("generator {line}: cannot read {word:?}: {err}")))
}

/// Build the `scenario:0` [`ProducerIdentity`] for a custom generator.
///
/// The returned `name` always satisfies [`ata_types::scenario::is_name`].
pub(crate) fn producer_identity(identity: &GeneratorIdentity) -> ProducerIdentity {
    ProducerIdentity {
        name: producer_name(&identity.command),
        version: "custom".to_owned(),
        digest: identity.digest.clone(),
    }
}

pub(crate) fn producer_name(command: &str) -> String {
    let words = split(command).unwrap_or_default();
    let token = words
        .iter()
        .skip(1)
        .find(|word| !word.is_empty() && !word.starts_with('-'))
        .or_else(|| words.first())
        .map(String::as_str)
        .unwrap_or_default();
    let short = Path::new(token)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(token);
    let mut sanitized = String::new();
    for ch in short.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || matches!(lower, '.' | '_' | '-')
        {
            sanitized.push(lower);
        } else {
            sanitized.push('-');
        }
    }
    let trimmed = sanitized.trim_matches(|ch: char| !ch.is_ascii_alphanumeric());
    if !trimmed.is_empty() {
        let candidate = format!("generator.{trimmed}");
        if is_name(&candidate) {
            return candidate;
        }
    }
    "generator".to_owned()
}

/// Run custom generator `line` in `root`, requesting up to `count` inputs with `ATA_SEED` and
/// `ATA_COUNT`, and return the parsed scenarios stamped with generator provenance.
pub(crate) fn run_generator(
    line: &str,
    root: &Path,
    count: usize,
    seed: u64,
    allow_plain_cli: bool,
    timeout: Duration,
    memory_mb: u64,
) -> Result<Vec<Scenario>, String> {
    let identity = generator_identity(line, root).map_err(|err| err.message)?;
    let program = Program::resolve("generator", line, root).map_err(|err| err.message)?;
    let mut command = Command::new(&program.executable);
    for var in STRIPPED_ENV {
        command.env_remove(var);
    }
    command
        .args(&program.arguments)
        .arg(count.to_string())
        .env(SEED_ENV, seed.to_string())
        .env(COUNT_ENV, count.to_string())
        .env("PWD", root)
        .current_dir(root);

    let run = run_program(
        &mut command,
        Vec::new(),
        timeout,
        MAX_CAPTURE,
        memory_bytes_of_mb(memory_mb),
    )
    .map_err(|err| format!("generator {line}: could not run: {err}"))?;

    let (status, stdout, stderr) = match run {
        ProgramRun::Finished {
            status,
            stdout,
            stderr,
        } => (status, stdout, stderr),
        ProgramRun::TimedOut => {
            return Err(format!(
                "generator {line}: did not finish within {} s",
                timeout.as_secs()
            ));
        }
        ProgramRun::MemoryLimit => {
            return Err(format!(
                "generator {line}: exceeded the memory limit ({memory_mb} MiB)"
            ));
        }
    };

    for (name, capture) in [("stdout", &stdout), ("stderr", &stderr)] {
        if capture.truncated {
            return Err(format!(
                "generator {line}: wrote more than {MAX_CAPTURE} bytes to {name}"
            ));
        }
    }

    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(unix))]
    let signal: Option<i32> = None;
    let ended_badly = match (exit_code(status), signal) {
        (Some(0), _) => None,
        (Some(code), _) => Some(format!("ended with exit code {code}")),
        (None, Some(sig)) => Some(format!("was ended by signal {sig}")),
        (None, None) => Some("ended without a status".to_owned()),
    };
    if let Some(reason) = ended_badly {
        let stderr_text = String::from_utf8_lossy(&stderr.bytes);
        let tail = match stderr_text.trim_end().lines().last() {
            Some(tail) if !tail.trim().is_empty() => format!(": {}", tail.trim()),
            _ => String::new(),
        };
        return Err(format!("generator {line}: {reason}{tail}"));
    }

    let text = String::from_utf8(stdout.bytes)
        .map_err(|_| format!("generator {line}: printed something that is not UTF-8"))?;
    let non_empty: Vec<&str> = text
        .lines()
        .filter(|entry| !entry.trim().is_empty())
        .collect();
    if non_empty.len() > count {
        return Err(format!(
            "generator {line}: printed {} inputs, more than the {count} it was asked for",
            non_empty.len()
        ));
    }
    if non_empty.is_empty() {
        return Ok(Vec::new());
    }

    let joined = non_empty.join("\n");
    let parsed = Inputs::new(Vec::new(), Some(&joined))
        .map_err(|err| format!("generator {line}: invalid JSONL output: {}", err.message))?;
    if !allow_plain_cli && !parsed.plain.is_empty() {
        return Err(format!(
            "generator {line}: plain CLI input lines are not allowed on custom manifests; print scenario:0 bodies instead"
        ));
    }

    let producer = producer_identity(&identity);
    let mut scenarios = parsed.scenarios;
    for scenario in &mut scenarios {
        scenario.provenance = Some(vec![ProvenanceRecord {
            producer: producer.clone(),
            seed: None,
        }]);
    }
    Ok(scenarios)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_python3() -> bool {
        Command::new("python3")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    }

    #[test]
    fn identity_hashes_local_files_and_changes_on_edit() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("gen.py");
        fs::write(&script, "print('v1')\n").unwrap();

        let id1 = generator_identity("python3 gen.py", dir.path()).unwrap();
        let id2 = generator_identity("python3 gen.py", dir.path()).unwrap();
        assert_eq!(id1, id2);
        assert!(id1.digest.starts_with("sha256:"));

        fs::write(&script, "print('v2')\n").unwrap();
        let id3 = generator_identity("python3 gen.py", dir.path()).unwrap();
        assert_ne!(id1.digest, id3.digest);

        let id_args = generator_identity("python3 gen.py --flag", dir.path()).unwrap();
        assert_ne!(id3.digest, id_args.digest);

        // Inline `--flag=path` local files are hashed and change the digest when edited.
        let cfg = dir.path().join("cfg.json");
        fs::write(&cfg, "{\"k\":1}\n").unwrap();
        let id_cfg1 = generator_identity("python3 gen.py --config=cfg.json", dir.path()).unwrap();
        fs::write(&cfg, "{\"k\":2}\n").unwrap();
        let id_cfg2 = generator_identity("python3 gen.py --config=cfg.json", dir.path()).unwrap();
        assert_ne!(id_cfg1.digest, id_cfg2.digest);
    }

    #[test]
    fn identity_rejects_empty_and_escaping_paths() {
        let outer = tempfile::tempdir().unwrap();
        let project = outer.path().join("proj");
        fs::create_dir(&project).unwrap();
        let outside = outer.path().join("outside.py");
        fs::write(&outside, "print(1)\n").unwrap();

        assert!(generator_identity("", &project).is_err());
        assert!(generator_identity("   ", &project).is_err());
        for cmd in [
            "python3 ../outside.py".to_owned(),
            "../outside.sh".to_owned(),
            "python3 gen.py --config=../outside.py".to_owned(),
            format!("python3 {}", outside.display()),
            format!("python3 gen.py --config={}", outside.display()),
        ] {
            let escaped = generator_identity(&cmd, &project).unwrap_err();
            assert!(
                escaped.message.contains("escapes"),
                "{cmd}: {}",
                escaped.message
            );
        }
    }

    #[test]
    fn producer_name_always_satisfies_is_name() {
        for cmd in [
            "python3 gen.py",
            "python3 scripts/My:Weird Script!.py",
            "python3 -c 'print(1)'",
            "./bin/gen",
            "python3 ???",
        ] {
            let name = producer_name(cmd);
            assert!(is_name(&name), "{cmd:?} -> {name:?}");
            assert!(!name.contains(':'), "{cmd:?} -> {name:?}");
        }
    }

    #[test]
    fn run_generator_passes_env_and_arg_and_stamps_provenance() {
        if !has_python3() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("gen.py"),
            concat!(
                "import json, os, sys\n",
                "n = int(sys.argv[-1])\n",
                "seed = os.environ['ATA_SEED']\n",
                "count = os.environ['ATA_COUNT']\n",
                "for i in range(n):\n",
                "    print(json.dumps({'args': [seed, count, str(i)]}))\n",
            ),
        )
        .unwrap();

        let scenarios = run_generator(
            "python3 gen.py",
            dir.path(),
            3,
            42,
            true,
            Duration::from_secs(10),
            ata_host::DEFAULT_MEMORY_MB,
        )
        .unwrap();
        assert_eq!(scenarios.len(), 3);
        for scenario in &scenarios {
            let prov = scenario.provenance.as_ref().expect("provenance");
            assert_eq!(prov.len(), 1);
            assert!(prov[0].seed.is_none());
            assert!(is_name(&prov[0].producer.name));
            assert_eq!(prov[0].producer.version, "custom");
            assert!(prov[0].producer.digest.starts_with("sha256:"));
        }

        // Custom manifests reject plain CLI input lines.
        let err = run_generator(
            "python3 gen.py",
            dir.path(),
            2,
            42,
            false,
            Duration::from_secs(10),
            ata_host::DEFAULT_MEMORY_MB,
        )
        .unwrap_err();
        assert!(err.contains("python3 gen.py"), "{err}");
        assert!(err.contains("scenario:0"), "{err}");
    }

    #[test]
    fn run_generator_accepts_scenario_bodies_on_custom_manifests() {
        if !has_python3() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("http_gen.py"),
            concat!(
                "import json, os, sys\n",
                "n = int(sys.argv[-1])\n",
                "seed = os.environ['ATA_SEED']\n",
                "for i in range(n):\n",
                "    body = {'steps': [{'action': 'call', 'input': {'$map': [['seed', seed], ['i', i]]}}], 'points': {'after': {'after_step': 0, 'components': ['result']}}}\n",
                "    print(json.dumps(body))\n",
            ),
        )
        .unwrap();

        let scenarios = run_generator(
            "python3 http_gen.py",
            dir.path(),
            2,
            99,
            false,
            Duration::from_secs(10),
            ata_host::DEFAULT_MEMORY_MB,
        )
        .unwrap();
        assert_eq!(scenarios.len(), 2);
        assert!(scenarios[0].provenance.as_ref().unwrap()[0].seed.is_none());
    }

    #[test]
    fn run_generator_reports_strict_errors() {
        if !has_python3() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();

        // Non-zero exit
        fs::write(
            dir.path().join("fail.py"),
            "import sys\nsys.stderr.write('boom\\n')\nsys.exit(2)\n",
        )
        .unwrap();
        let err = run_generator(
            "python3 fail.py",
            dir.path(),
            2,
            0,
            true,
            Duration::from_secs(10),
            ata_host::DEFAULT_MEMORY_MB,
        )
        .unwrap_err();
        assert!(
            err.contains("python3 fail.py") && err.contains("exit code 2") && err.contains("boom"),
            "{err}"
        );

        // Too many lines
        fs::write(
            dir.path().join("many.py"),
            "for i in range(5): print('{\"args\":[str(' + str(i) + ')]}')\n",
        )
        .unwrap();
        let err = run_generator(
            "python3 many.py",
            dir.path(),
            2,
            0,
            true,
            Duration::from_secs(10),
            ata_host::DEFAULT_MEMORY_MB,
        )
        .unwrap_err();
        assert!(err.contains("more than the 2"), "{err}");

        // Non-UTF-8
        fs::write(
            dir.path().join("bin.py"),
            "import sys\nsys.stdout.buffer.write(b'\\xff\\xfe\\n')\n",
        )
        .unwrap();
        let err = run_generator(
            "python3 bin.py",
            dir.path(),
            2,
            0,
            true,
            Duration::from_secs(10),
            ata_host::DEFAULT_MEMORY_MB,
        )
        .unwrap_err();
        assert!(err.contains("not UTF-8"), "{err}");

        // Invalid JSONL
        fs::write(dir.path().join("bad.py"), "print('not json')\n").unwrap();
        let err = run_generator(
            "python3 bad.py",
            dir.path(),
            2,
            0,
            true,
            Duration::from_secs(10),
            ata_host::DEFAULT_MEMORY_MB,
        )
        .unwrap_err();
        assert!(err.contains("invalid JSONL"), "{err}");

        // Timeout
        fs::write(dir.path().join("slow.py"), "import time; time.sleep(5)\n").unwrap();
        let err = run_generator(
            "python3 slow.py",
            dir.path(),
            1,
            0,
            true,
            Duration::from_millis(100),
            ata_host::DEFAULT_MEMORY_MB,
        )
        .unwrap_err();
        assert!(err.contains("did not finish"), "{err}");
    }
}
