//! The manifest schema accepts every shipped tool manifest and refuses malformed ones.

use std::{fs, path::Path};

use ata_types::json::{
    parse_strict,
    serde_json::{Value, json},
};

fn validator() -> jsonschema::Validator {
    let schema = parse_strict(include_str!("../../../../schemas/manifest.schema.json")).unwrap();
    jsonschema::options().build(&schema).unwrap()
}

fn base_manifest() -> Value {
    json!({
        "schema": "urn:ata-protocol:schema:manifest:0",
        "name": "calc",
        "version": "0.1.0",
        "operations": {
            "discover": {"mode": "own", "command": ["python3", "discover.py"]}
        },
        "sources": {
            "python": {
                "driver": {
                    "name": "python-function",
                    "version": "0.1.0",
                    "execution": "batch",
                    "command": ["python3", {"file": "python-function"}],
                    "files": ["python-function", "default-codec"],
                    "slots": {
                        "module": "calc",
                        "import_root": "src",
                        "observations": ["result", "args_after", "stdout", "x-kwargs-after"]
                    },
                    "env": {"PYTHONHASHSEED": "0", "PYTHONDONTWRITEBYTECODE": "1"}
                }
            }
        },
        "targets": {
            "python": {
                "prepare": {"mode": "own", "command": ["python3", "prepare.py"]},
                "driver": {
                    "name": "python-function",
                    "version": "0.1.0",
                    "execution": "batch",
                    "command": ["python3", {"file": "python-function"}],
                    "files": ["python-function", "default-codec"],
                    "slots": {
                        "module": "calc",
                        "import_root": "calc",
                        "observations": ["result", "args_after", "stdout", "x-kwargs-after"]
                    },
                    "env": {"PYTHONHASHSEED": "0", "PYTHONDONTWRITEBYTECODE": "1"}
                },
                "files": {"prepare": "prepare.py"}
            }
        },
        "files": {
            "discover": "discover.py",
            "python-function": "vendor/python-function/driver.py",
            "default-codec": "vendor/python-function/codecs/default.py",
            "calc-pool": "pools/calc.jsonl",
            "calc-extra-pool": "pools/calc-extra.jsonl"
        },
        "original_files": {"calc": "src/calc.py"},
        "scenario_pools": {"calc": "calc-pool", "calc-extra": "calc-extra-pool"}
    })
}

#[test]
fn shipped_manifests_satisfy_the_manifest_schema() {
    let validator = validator();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut manifests: Vec<_> = fs::read_dir(root.join("examples"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("ata-manifest.json"))
        .filter(|path| path.is_file())
        .collect();
    manifests.push(root.join("crates/testkit/fixtures/inc/ata-manifest.json"));
    assert!(manifests.len() >= 3);
    for path in manifests {
        let manifest = parse_strict(&fs::read_to_string(&path).unwrap()).unwrap();
        let errors: Vec<_> = validator
            .iter_errors(&manifest)
            .map(|err| err.to_string())
            .collect();
        assert!(errors.is_empty(), "{}: {errors:?}", path.display());
    }
}

#[test]
fn manifest_schema_refuses_unknown_members_and_the_draft_identifier() {
    let validator = validator();
    let calc = base_manifest();
    for (member, value) in [
        ("schema", json!("urn:ata-protocol:schema:manifest:draft-0")),
        ("unexpected", json!(1)),
        (
            "operations",
            json!({"discover": {"mode": "own", "command": []}}),
        ),
    ] {
        let mut manifest = calc.clone();
        manifest[member] = value;
        assert!(!validator.is_valid(&manifest), "{member}");
    }
}

#[test]
fn manifest_schema_admits_file_references_everywhere_and_artifacts_in_drivers_only() {
    let validator = validator();
    let calc = base_manifest();
    let with = |pointer: &str, command| {
        let mut manifest = calc.clone();
        *manifest.pointer_mut(pointer).unwrap() = command;
        validator.is_valid(&manifest)
    };
    let operation = "/operations/discover/command";
    let driver = "/targets/python/driver/command";
    assert!(with(operation, json!(["python3", {"file": "discover"}])));
    assert!(with(
        driver,
        json!([{"artifact": "driver"}, {"file": "pool"}])
    ));
    for (pointer, command) in [
        (operation, json!([{"artifact": "driver"}])),
        (driver, json!([{"file": "a", "artifact": "b"}])),
        (driver, json!([{"path": "driver.py"}])),
        (driver, json!([{"file": "Not-A-Name"}])),
        (driver, json!([{}])),
    ] {
        assert!(!with(pointer, command.clone()), "{pointer}: {command}");
    }
}

#[test]
fn manifest_schema_validates_target_source_combination_compare() {
    let validator = validator();
    let calc = base_manifest();
    let with_combination = |combination| {
        let mut manifest = calc.clone();
        manifest["targets"]["python"]["sources"] = json!({"python": combination});
        validator.is_valid(&manifest)
    };
    assert!(with_combination(json!({})));
    assert!(with_combination(json!({
        "compare": {"key_order": true, "messages": false}
    })));
    assert!(with_combination(json!({
        "compare": {"key_order": true, "messages": false, "error_native": false, "x-note": "ok"}
    })));
    for invalid in [
        json!({"compare": {"key_order": true}}),
        json!({"compare": {"key_order": true, "messages": "no"}}),
        json!({"compare": {"key_order": true, "messages": false, "unknown": true}}),
        json!({"unknown": {}}),
    ] {
        assert!(!with_combination(invalid.clone()), "{invalid}");
    }
}

#[test]
fn manifest_schema_takes_extensions_where_the_reader_does() {
    let validator = validator();
    let calc = base_manifest();
    let with = |pointer: &str, member: &str, value| {
        let mut manifest = calc.clone();
        manifest.pointer_mut(pointer).unwrap()[member] = value;
        validator.is_valid(&manifest)
    };
    let pool = json!({"pool": "pool", "source": "python", "x-note": 1});
    assert!(with("/scenario_pools", "add", pool));
    assert!(with("/operations/discover", "x-note", json!(1)));
    let inputs = json!({"files": [], "x-note": 1});
    assert!(with("/sources/python/driver", "inputs", inputs.clone()));
    assert!(with("/targets/python/driver", "inputs", inputs));
    assert!(!with("/operations", "x-note", json!(1)));
    assert!(!with(
        "/operations",
        "context",
        calc["operations"]["discover"].clone()
    ));
    assert!(!with("/targets/python", "sources", json!({})));
}

#[test]
fn manifest_schema_takes_a_note_of_at_most_1000_characters() {
    let validator = validator();
    let calc = base_manifest();
    let with = |note| {
        let mut manifest = calc.clone();
        manifest["note"] = note;
        validator.is_valid(&manifest)
    };
    assert!(with(json!("ä".repeat(1000))));
    assert!(!with(json!("ä".repeat(1001))));
    assert!(!with(json!(1)));
}

#[test]
fn manifest_schema_checks_required_commands_rules_as_the_host_does() {
    let validator = validator();
    let calc = base_manifest();
    let with = |entry| {
        let mut manifest = calc.clone();
        manifest["sources"]["python"]["required_commands"] = json!({ "python": entry });
        validator.is_valid(&manifest)
    };
    let check = json!(["python3", "--version"]);
    for range in [
        ">=3.11",
        ">=20 <23",
        "<=01.099.9",
        "=1.100.1",
        ">3 <4 >=3.1",
    ] {
        assert!(with(json!({"check": check, "version": range})), "{range:?}");
    }
    // The strings `Range::parse` refuses.
    for range in [
        "", ">=", ">=3.x", "=>3", ">=3  <4", " >=3", ">=3 ", "3", "~3", ">=3.", ">=.3", ">=+3",
        ">=-3", "==3", ">= 3", ">=3,<4", ">=٣",
    ] {
        assert!(
            !with(json!({"check": check, "version": range})),
            "{range:?}"
        );
    }
    assert!(with(
        json!({"check": check, "pattern": "^Python (?<version>\\S+)", "version": ">=3.11"})
    ));
    for entry in [
        json!({"check": check, "identity": "Python 3.12.3", "version": ">=3.11"}),
        json!({"check": check, "identity": "Python 3.12.3", "pattern": "Python"}),
        json!({"check": check, "pattern": ""}),
    ] {
        assert!(!with(entry.clone()), "{entry}");
    }
}

#[test]
fn manifest_schema_checks_driver_env_names_and_values() {
    let validator = validator();
    let calc = base_manifest();
    let with = |env| {
        ["/sources/python/driver", "/targets/python/driver"]
            .into_iter()
            .map(|pointer| {
                let mut manifest = calc.clone();
                manifest.pointer_mut(pointer).unwrap()["env"] = json!(env);
                validator.is_valid(&manifest)
            })
            .collect::<Vec<_>>()
    };
    for env in [
        json!({}),
        json!({"PYTHONHASHSEED": "0", "PATH": "/usr/bin", "EMPTY": ""}),
        json!({"PYTHONPATH": "deps\nmore", "ATA_AUTHORITY_DIR_X": "1"}),
    ] {
        assert_eq!(with(env.clone()), [true, true], "{env}");
    }
    for env in [
        json!([]),
        json!({"": "1"}),
        json!({"A=B": "1"}),
        json!({"A\u{0}": "1"}),
        json!({"A": 1}),
        json!({"A": null}),
        json!({"A": "nul\u{0}"}),
        json!({"ATA_AUTHORITY_DIR": "/tmp/a"}),
        json!({"ata_authority_dir": "/tmp/a"}),
        json!({"XDG_DATA_HOME": "/tmp/d"}),
        json!({"Xdg_Data_Home": "/tmp/d"}),
    ] {
        assert_eq!(with(env.clone()), [false, false], "{env}");
    }
}

#[test]
fn manifest_schema_checks_project_files_and_who_may_receive_them() {
    let validator = validator();
    let calc = base_manifest();
    let with = |pointer: &str, member: &str, value| {
        let mut manifest = calc.clone();
        manifest.pointer_mut(pointer).unwrap()[member] = value;
        validator.is_valid(&manifest)
    };
    assert!(with("", "shared_files", json!({"data": "data"})));
    assert!(!with("", "shared_files", json!({"Data": "data"})));
    assert!(!with("", "shared_files", json!(["data"])));
    for names in [
        json!([]),
        json!(["__pycache__", ".venv", "...", "a b", "..a"]),
    ] {
        assert!(with("", "ignored_names", names.clone()), "{names}");
    }
    for names in [
        json!("cache"),
        json!([1]),
        json!([""]),
        json!(["a", "a"]),
        json!(["."]),
        json!([".."]),
        json!(["a/b"]),
        json!(["a\\b"]),
        json!(["a:"]),
        json!(["a\u{0}"]),
    ] {
        assert!(!with("", "ignored_names", names.clone()), "{names}");
    }
    let (source, target) = ("/sources/python/driver", "/targets/python/driver");
    let shared = json!({"shared_files": ["data"]});
    let original = json!({"original_files": ["old"]});
    assert!(with(source, "inputs", shared.clone()));
    assert!(with(source, "inputs", original.clone()));
    assert!(with(target, "inputs", shared.clone()));
    assert!(!with(target, "inputs", original.clone()));
    for (inputs, valid) in [
        (json!({"files": []}), true),
        (shared, false),
        (original, false),
    ] {
        let checker = json!({"lint": {
            "version": "1", "command": ["python3"], "files": ["pool"], "inputs": inputs,
        }});
        let accepted = with("/targets/python", "checkers", checker);
        assert_eq!(accepted, valid, "{inputs}");
    }
    let checker = json!({"lint": {
        "version": "1", "command": ["python3"], "files": ["pool"], "bound": ["shared.data"],
    }});
    assert!(with("/targets/python", "checkers", checker));
}

#[test]
fn manifest_schema_accepts_independence_kind_and_host_binding() {
    let validator = validator();
    let mut manifest = base_manifest();
    manifest["targets"]["python"]["checkers"] = json!({
        "no-orig": {
            "version": "1",
            "kind": "independence",
            "command": ["python3"],
            "files": ["pool"],
            "bound": ["host", "target-artifact"],
        }
    });
    let errors: Vec<_> = validator
        .iter_errors(&manifest)
        .map(|err| err.to_string())
        .collect();
    assert!(errors.is_empty(), "manifest errors: {errors:?}");
}
