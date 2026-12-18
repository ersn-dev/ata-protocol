//! Contract: side prerequisites (`required_commands`, tool protocol §2.1) through the public
//! `ata_host` API: their validation, their checks, the baseline binding and executable pins.

use std::{fs, path::Path};

use ata_host::{MANIFEST_FILE, Tool, ToolSession};
use ata_types::{
    json::serde_json::{Value, json},
    sides::OriginalSide as _,
};

use crate::json;

/// The `inc` fixture manifest in a fresh directory with stub bytes for every bound file.
fn fixture(edit: impl FnOnce(&mut Value, &Path)) -> (tempfile::TempDir, Result<Tool, String>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for file in [
        "operation.py",
        "driver.py",
        "codecs/default.py",
        "pool.jsonl",
        "src/subject.py",
    ] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, file).unwrap();
    }
    fs::create_dir(root.join("migrated")).unwrap();
    let mut manifest = json::parse(ata_testkit::INC_MANIFEST_JSON.as_bytes()).unwrap();
    edit(&mut manifest, &root);
    let path = root.join(MANIFEST_FILE);
    fs::write(&path, manifest.to_string()).unwrap();
    let tool = Tool::load(path, "inc-fixture".into(), None).map_err(|err| err.message);
    (temp, tool)
}

fn session(root: &Path) -> ToolSession {
    ToolSession {
        root: root.canonicalize().unwrap(),
        workspace: root.canonicalize().unwrap().join("migrated"),
        target: "target".into(),
    }
}

/// Set a driver's `x-env` `PATH` to `directories`, in order.
fn driver_path(driver: &mut Value, directories: &[&Path]) {
    let path = std::env::join_paths(directories).unwrap();
    driver["x-env"]["PATH"] = json!(path.to_str().unwrap());
}

#[test]
fn required_commands_belong_to_a_side_and_name_a_bare_executable() {
    let (_temp, tool) = fixture(|manifest, _| {
        manifest["required_commands"] = json!({});
    });
    let err = tool.err().expect("top-level required_commands");
    assert!(
        err.contains("unexpected member \"required_commands\""),
        "{err}"
    );

    let valid = json!({
        "python": {"check": ["python3", "--version"], "identity": "Python 3"},
        "node": {"check": ["node", "--version"], "version": ">=20 <23"},
        "gcc": {"check": ["gcc", "--version"], "pattern": "(?m)^gcc .* (?<version>\\d+(\\.\\d+)+)$", "version": ">=13"},
    });
    let (_temp, tool) = fixture(|manifest, _| {
        manifest["sources"]["original"]["required_commands"] = valid.clone();
        manifest["targets"]["target"]["required_commands"] = valid.clone();
    });
    tool.unwrap();

    for (entries, expected) in [
        (json!({"tool": {"check": []}}), "must not be empty"),
        (json!({"tool": {"check": ["ata"]}}), "bare command name"),
        (json!({"tool": {"check": [""]}}), "bare command name"),
        (
            json!({"tool": {"check": ["bin/tool"]}}),
            "bare command name",
        ),
        (
            json!({"tool": {"check": ["bin\\tool"]}}),
            "bare command name",
        ),
        (
            json!({"tool": {"check": ["tool.CMD"]}}),
            "bare command name",
        ),
        (
            json!({"tool": {"check": ["tool.bat"]}}),
            "bare command name",
        ),
        (
            json!({"tool": {"check": ["tool", 1]}}),
            "strings without NUL",
        ),
        (
            json!({"tool": {"check": ["tool", "a\0"]}}),
            "strings without NUL",
        ),
        (json!({"tool": {"check": "tool"}}), "must be an array"),
        (
            json!({"tool": {"check": ["tool"], "identity": 1}}),
            "identity must be a string",
        ),
        (
            json!({"tool": {"check": ["tool"], "x-note": 1}}),
            "unexpected member",
        ),
        (json!({"tool": {}}), "missing member \"check\""),
        (
            json!({"tool": {"check": ["tool"], "identity": "tool 1", "version": ">=1"}}),
            "identity must not be combined",
        ),
        (
            json!({"tool": {"check": ["tool"], "identity": "tool 1", "pattern": "tool"}}),
            "identity must not be combined",
        ),
        (
            json!({"tool": {"check": ["tool"], "version": 3}}),
            "version must be a string",
        ),
        (
            json!({"tool": {"check": ["tool"], "pattern": true}}),
            "pattern must be a string",
        ),
        (
            json!({"tool": {"check": ["tool"], "pattern": ""}}),
            "pattern must not be empty",
        ),
        (
            json!({"tool": {"check": ["tool"], "pattern": "(unclosed"}}),
            "invalid pattern",
        ),
        (
            json!({"tool": {"check": ["tool"], "pattern": "(?=look)ahead"}}),
            "invalid pattern",
        ),
        (
            json!({"tool": {"check": ["tool"], "version": ">="}}),
            "invalid version range",
        ),
        (
            json!({"tool": {"check": ["tool"], "version": ">=3.x"}}),
            "invalid version range",
        ),
        (
            json!({"tool": {"check": ["tool"], "version": "=>3"}}),
            "invalid version range",
        ),
        (
            json!({"tool": {"check": ["tool"], "version": ">=3  <4"}}),
            "invalid version range",
        ),
        (
            json!({"Tool": {"check": ["tool"]}}),
            "invalid prerequisite name",
        ),
        (json!(["tool"]), "must be an object"),
    ] {
        let (_temp, tool) = fixture(|manifest, _| {
            manifest["sources"]["original"]["required_commands"] = entries.clone();
        });
        let err = tool.err().unwrap_or_else(|| panic!("accepted {entries}"));
        assert!(
            err.contains("source \"original\"") && err.contains(expected),
            "{entries}: {err}"
        );
        let (_temp, tool) = fixture(|manifest, _| {
            manifest["targets"]["target"]["required_commands"] = entries.clone();
        });
        let err = tool.err().unwrap_or_else(|| panic!("accepted {entries}"));
        assert!(
            err.contains("target \"target\"") && err.contains(expected),
            "{entries}: {err}"
        );
    }
}

#[test]
fn source_prerequisites_bind_the_baseline_and_target_prerequisites_do_not() {
    let revision = |source: Option<Value>, target: Option<Value>| {
        let (temp, tool) = fixture(|manifest, _| {
            if let Some(source) = source {
                manifest["sources"]["original"]["required_commands"] = source;
            }
            if let Some(target) = target {
                manifest["targets"]["target"]["required_commands"] = target;
            }
        });
        tool.unwrap()
            .original(session(temp.path()))
            .revision("inc".into(), "original".into())
            .unwrap()
    };
    let python =
        |identity: &str| json!({"python": {"check": ["python3", "-V"], "identity": identity}});
    let base = revision(None, None);
    // An empty map declares nothing: existing baselines stay valid.
    assert_eq!(revision(Some(json!({})), None), base);
    let declared = revision(Some(python("Python 3.12")), None);
    assert_ne!(declared, base);
    assert_ne!(revision(Some(python("Python 3.13")), None), declared);
    assert_eq!(revision(None, Some(python("Python 3.12"))), base);
}

#[cfg(unix)]
mod unix {
    use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt as _, path::Path};

    use ata_types::{
        json::serde_json::{Value, json},
        scenario::Scenario,
        sides::{DiscoveredUnit, OriginalSide as _, PrerequisiteResult, TargetSide as _},
    };

    use super::{driver_path, fixture, session};

    fn unruled(name: &str, stdout: &str) -> BTreeMap<String, PrerequisiteResult> {
        BTreeMap::from([(
            name.into(),
            PrerequisiteResult {
                stdout: stdout.into(),
                ruled: false,
            },
        )])
    }

    fn script(directory: &Path, name: &str, body: &str) {
        fs::create_dir_all(directory).unwrap();
        let path = directory.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn a_check_passes_on_exit_status_utf8_stdout_and_identity() {
        type Expected = Result<&'static str, &'static str>;
        let cases: [(Vec<&str>, Option<&str>, Expected); 9] = [
            (vec!["crlf"], Some("tool 1.0"), Ok("tool 1.0")),
            (vec!["crlf"], None, Ok("tool 1.0")),
            (vec!["args", "a b", "c"], Some("a b c"), Ok("a b c")),
            (vec!["args", "x"], Some("y"), Err("expected identity \"y\"")),
            // Only one final line ending is ignored.
            (vec!["twice"], Some("v"), Err("expected identity")),
            (vec!["fails"], None, Err("exited")),
            (vec!["binary"], None, Err("not valid UTF-8")),
            (vec!["missing"], None, Err("not on PATH")),
            // The driver's `x-env` PATH replaces the host's for resolution.
            (vec!["sh", "-c", "true"], None, Err("not on PATH")),
        ];
        for (check, identity, expected) in cases {
            let (temp, tool) = fixture(|manifest, root| {
                let bin = root.join("bin");
                script(&bin, "crlf", "printf 'tool 1.0\\r\\n'");
                script(&bin, "args", "echo \"$@\"");
                script(&bin, "twice", "printf 'v\\n\\n'");
                script(&bin, "fails", "echo v; exit 3");
                script(&bin, "binary", "printf '\\377'");
                let source = &mut manifest["sources"]["original"];
                driver_path(&mut source["driver"], &[&bin]);
                let mut entry = json!({"check": check});
                if let Some(identity) = identity {
                    entry["identity"] = json!(identity);
                }
                source["required_commands"] = json!({"tool": entry});
            });
            let result = tool
                .unwrap()
                .original(session(temp.path()))
                .required_commands("original")
                .map_err(|err| err.message);
            match (result, expected) {
                (Ok(stdout), Ok(expected)) => {
                    assert_eq!(stdout, unruled("tool", expected));
                }
                (Err(err), Err(expected)) => assert!(
                    err.starts_with("source \"original\" prerequisite \"tool\": ")
                        && err.contains(expected),
                    "{check:?}: {err}"
                ),
                (result, _) => panic!("{check:?}: {result:?}"),
            }
        }
    }

    #[test]
    fn version_and_pattern_rules_check_the_output_and_mark_the_result_ruled() {
        let gcc =
            "printf 'gcc (Ubuntu 13.3.0-6ubuntu2~24.04.1) 13.3.0\\r\\nCopyright (C) 2023\\r\\n'";
        let pattern = r"(?m)^gcc .* (?<version>\d+\.\d+\.\d+)$";
        type Expected = Result<(&'static str, bool), &'static str>;
        let cases: [(&str, Value, Expected); 8] = [
            (
                "echo v22.4.1",
                json!({"version": ">=20 <23"}),
                Ok(("v22.4.1", true)),
            ),
            (
                "echo v23.0.0",
                json!({"version": ">=20 <23"}),
                Err("version 23.0.0 does not satisfy \">=20 <23\""),
            ),
            (
                "echo tool 22",
                json!({"version": ">=1"}),
                Err("no version in stdout"),
            ),
            (
                "echo 'Apple clang version 21.0.0'",
                json!({"pattern": pattern, "version": ">=13"}),
                Err("stdout does not match pattern"),
            ),
            (
                gcc,
                json!({"pattern": pattern, "version": ">=13"}),
                Ok((
                    "gcc (Ubuntu 13.3.0-6ubuntu2~24.04.1) 13.3.0\r\nCopyright (C) 2023",
                    true,
                )),
            ),
            (
                gcc,
                json!({"pattern": pattern, "version": ">=14"}),
                Err("version 13.3.0 does not satisfy \">=14\""),
            ),
            // `$` under `(?m)` matches before a CRLF line's LF only once CRLF reads as LF.
            (
                gcc,
                json!({"pattern": "(?m)^Copyright \\(C\\) 2023$"}),
                Ok((
                    "gcc (Ubuntu 13.3.0-6ubuntu2~24.04.1) 13.3.0\r\nCopyright (C) 2023",
                    true,
                )),
            ),
            (
                "echo tool 1",
                json!({"identity": "tool 1"}),
                Ok(("tool 1", false)),
            ),
        ];
        for (body, rules, expected) in cases {
            let (temp, tool) = fixture(|manifest, root| {
                let bin = root.join("bin");
                script(&bin, "tool", body);
                let source = &mut manifest["sources"]["original"];
                driver_path(&mut source["driver"], &[&bin]);
                let mut entry = rules.clone();
                entry["check"] = json!(["tool"]);
                source["required_commands"] = json!({"tool": entry});
            });
            let result = tool
                .unwrap()
                .original(session(temp.path()))
                .required_commands("original")
                .map_err(|err| err.message);
            match (result, expected) {
                (Ok(results), Ok((stdout, ruled))) => assert_eq!(
                    results,
                    BTreeMap::from([(
                        "tool".into(),
                        PrerequisiteResult {
                            stdout: stdout.into(),
                            ruled
                        }
                    )]),
                    "{rules}"
                ),
                (Err(err), Err(expected)) => assert!(
                    err.starts_with("source \"original\" prerequisite \"tool\": ")
                        && err.contains(expected),
                    "{rules}: {err}"
                ),
                (result, _) => panic!("{rules}: {result:?}"),
            }
        }
    }

    #[test]
    fn target_commands_launch_the_checked_executable_and_a_failed_check_launches_nothing() {
        let run = |identity: &str| {
            let (temp, tool) = fixture(|manifest, root| {
                let marker = root.join("prepared");
                script(
                    &root.join("late"),
                    "tool",
                    "echo 'unpinned tool' >&2; exit 1",
                );
                script(
                    &root.join("checked"),
                    "tool",
                    &format!(
                        "if [ \"$1\" = --version ]; then echo 'tool 1'; exit 0; fi\n\
                         cat >/dev/null; touch '{}'; echo '{{\"ok\":{{\"artifacts\":{{}}}}}}'",
                        marker.display()
                    ),
                );
                let target = &mut manifest["targets"]["target"];
                target["prepare"]["command"] = json!(["tool", "prepare"]);
                target["required_commands"] =
                    json!({"tool": {"check": ["tool", "--version"], "identity": identity}});
                driver_path(
                    &mut target["driver"],
                    &[&root.join("late"), &root.join("checked")],
                );
                // `late` is searched first but holds no `tool` until the check has run.
                fs::rename(root.join("late/tool"), root.join("late-tool")).unwrap();
            });
            let root = temp.path().canonicalize().unwrap();
            let mut target = tool.unwrap().target(session(&root));
            let checked = target.required_commands().map_err(|err| err.message);
            if checked.is_ok() {
                fs::rename(root.join("late-tool"), root.join("late/tool")).unwrap();
            }
            let prepared = target.prepare("inc".into()).map_err(|err| err.message);
            (checked, prepared, root.join("prepared").exists())
        };

        let (checked, prepared, launched) = run("tool 1");
        assert_eq!(checked.unwrap(), unruled("tool", "tool 1"));
        // `prepare` resolves its executable on the host PATH, where no `tool` exists; it
        // launches the checked path rather than the one now first on the driver's PATH.
        prepared.unwrap();
        assert!(launched);

        let (checked, prepared, launched) = run("tool 2");
        let err = checked.unwrap_err();
        assert!(
            err.starts_with("target \"target\" prerequisite \"tool\": "),
            "{err}"
        );
        assert_eq!(prepared.unwrap_err(), err);
        assert!(!launched);
    }

    #[test]
    fn the_source_driver_launches_the_checked_executable() {
        let python =
            ata_host::search_path("python3", &std::env::var_os("PATH").unwrap_or_default())
                .unwrap();
        let drivers = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../drivers/python-function");
        let scenario = Scenario::from_body(json!({
            "steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [1]]]}}],
            "points": {"after-call": {"after_step": 0, "components": ["result"]}},
        }))
        .unwrap();
        let (temp, tool) = fixture(|manifest, root| {
            for file in ["driver.py", "codecs/default.py"] {
                fs::copy(drivers.join(file), root.join(file)).unwrap();
            }
            fs::write(
                root.join("src/subject.py"),
                "def inc(n):\n    return n + 1\n",
            )
            .unwrap();
            fs::write(root.join("pool.jsonl"), format!("{}\n", scenario.to_json())).unwrap();
            script(
                &root.join("checked"),
                "py",
                &format!(
                    "if [ \"$1\" = -V ]; then echo 'py 3'; exit 0; fi\nexec '{}' \"$@\"",
                    python.display()
                ),
            );
            let source = &mut manifest["sources"]["original"];
            source["driver"]["command"] = json!(["py", "driver.py"]);
            source["required_commands"] = json!({"python": {"check": ["py", "-V"]}});
            driver_path(
                &mut source["driver"],
                &[&root.join("late"), &root.join("checked")],
            );
        });
        let root = temp.path().canonicalize().unwrap();
        let mut original = tool.unwrap().original(session(&root));
        assert_eq!(
            original.required_commands("original").unwrap(),
            unruled("python", "py 3")
        );
        script(&root.join("late"), "py", "exit 1");
        let recordings = original
            .record(vec![DiscoveredUnit {
                id: "inc".into(),
                source: "original".into(),
            }])
            .unwrap();
        assert_eq!(
            recordings[0].reply.observations[0].observation.to_json(),
            json!({"result": {"ok": 2}})
        );
    }
}

#[cfg(windows)]
#[test]
fn a_batch_shim_does_not_satisfy_a_check() {
    let (temp, tool) = fixture(|manifest, root| {
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        for shim in ["tool.cmd", "tool.bat"] {
            fs::write(bin.join(shim), "@echo tool 1\r\n").unwrap();
        }
        let source = &mut manifest["sources"]["original"];
        driver_path(&mut source["driver"], &[&bin]);
        source["required_commands"] = json!({"tool": {"check": ["tool"]}});
    });
    let err = tool
        .unwrap()
        .original(session(temp.path()))
        .required_commands("original")
        .unwrap_err()
        .message;
    assert!(
        err.starts_with("source \"original\" prerequisite \"tool\": ")
            && err.contains("not on PATH"),
        "{err}"
    );
}
