//! Normative ADR-029 checker identity digest conformance vectors against `ata-host`.

use std::{collections::BTreeMap, fs, path::Path};

use ata_host::{MANIFEST_FILE, Tool, ToolSession};
use ata_types::{
    json::{
        parse_strict,
        serde_json::{Map, Value as Json, json},
    },
    sides::TargetSide,
};

const CASES: &str = include_str!("../../../conformance/policy/cases.json");

fn write_relative(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content.as_bytes()).unwrap();
}

#[test]
fn checker_identity_conformance_vectors() {
    let fixture = parse_strict(CASES).unwrap();
    let vectors = fixture["checker_identities"].as_array().unwrap();
    assert!(
        !vectors.is_empty(),
        "checker_identities vectors must not be empty"
    );

    let mut digests_by_name = BTreeMap::new();

    for vector in vectors {
        let name = vector["name"].as_str().unwrap();
        let linked = vector["files"]
            .as_object()
            .unwrap()
            .values()
            .any(|spec| spec.get("link").is_some());
        if linked && !cfg!(unix) {
            continue; // creating symbolic links needs a privilege on Windows
        }
        let checker_name = vector["checker"].as_str().unwrap();
        let entry = &vector["entry"];
        let expected_digest = vector["digest"].as_str().unwrap();

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("migrated");
        fs::create_dir_all(&workspace).unwrap();
        write_relative(
            dir.path(),
            "stub.py",
            "import sys; sys.stdin.read(); print('{\"ok\":{}}')\n",
        );
        write_relative(dir.path(), "pool.jsonl", "{}\n");

        let mut files_map = Map::new();
        files_map.insert("stub".to_owned(), json!("stub.py"));
        files_map.insert("pool".to_owned(), json!("pool.jsonl"));
        for (key, spec) in vector["files"].as_object().unwrap() {
            let rel = spec["path"].as_str().unwrap();
            let content = spec["content"].as_str().unwrap();
            match spec.get("link").and_then(Json::as_str) {
                None => write_relative(dir.path(), rel, content),
                Some(link) => {
                    write_relative(dir.path(), link, content);
                    let path = dir.path().join(rel);
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(dir.path().join(link), path).unwrap();
                }
            }
            files_map.insert(key.clone(), json!(rel));
        }

        let mut locks_map = Map::new();
        if let Some(locks) = vector.get("lock_files").and_then(Json::as_object) {
            for (key, spec) in locks {
                let rel = spec["path"].as_str().unwrap();
                let content = spec["content"].as_str().unwrap();
                write_relative(dir.path(), rel, content);
                locks_map.insert(key.clone(), json!(rel));
            }
        }

        let mut checkers_map = Map::new();
        checkers_map.insert(checker_name.to_owned(), entry.clone());

        let manifest = json!({
            "schema": "urn:ata-protocol:schema:manifest:0",
            "name": "policy-conformance",
            "version": "0.0.0",
            "files": files_map,
            "lock_files": locks_map,
            "operations": {
                "discover": {"mode": "own", "command": ["python3", "stub.py"]},
                "prepare": {"mode": "own", "command": ["python3", "stub.py"]}
            },
            "components": {
                "drivers": {
                    "original": {
                        "name": "stub-orig",
                        "version": "1",
                        "execution": "batch",
                        "command": ["python3", "stub.py"],
                        "files": ["stub"],
                        "slots": {"observations": ["result"]}
                    },
                    "target": {
                        "name": "stub-target",
                        "version": "1",
                        "execution": "batch",
                        "command": ["python3", "stub.py"],
                        "files": ["stub"],
                        "slots": {"observations": ["result"]}
                    }
                },
                "checkers": checkers_map
            },
            "scenario_pools": {"unit": "pool"}
        });

        let manifest_path = dir.path().join(MANIFEST_FILE);
        fs::write(&manifest_path, manifest.to_string()).unwrap();

        let tool = Tool::load(manifest_path, "policy-conformance".into())
            .unwrap_or_else(|err| panic!("{name}: Tool::load failed: {}", err.message));
        let session = ToolSession {
            root: dir.path().canonicalize().unwrap(),
            workspace: workspace.canonicalize().unwrap(),
            original: "original".into(),
            target: "target".into(),
        };
        let ids = tool
            .target(session)
            .checkers()
            .unwrap_or_else(|err| panic!("{name}: checkers() failed: {}", err.message));

        assert_eq!(ids.len(), 1, "{name}: expected 1 checker identity");
        assert_eq!(ids[0].name, checker_name, "{name}: checker name");
        assert_eq!(
            ids[0].version,
            entry["version"].as_str().unwrap(),
            "{name}: checker version"
        );
        assert_eq!(ids[0].digest, expected_digest, "{name}: checker digest");
        digests_by_name.insert(name.to_owned(), ids[0].digest.clone());
    }

    // Verify sensitivity and invariance relationships across vectors.
    let base = &digests_by_name["minimal single-file checker"];
    for sensitive in [
        "file content sensitivity (one byte changed in implementation file)",
        "command sensitivity (adding argument changes digest)",
        "slots sensitivity (adding slots changes digest)",
        "version sensitivity (changing version changes digest)",
        "extension sensitivity (adding x-extension changes digest)",
        "inputs declaration sensitivity (adding inputs changes digest)",
    ] {
        assert_ne!(
            &digests_by_name[sensitive], base,
            "{sensitive}: must differ from base checker digest"
        );
    }
    assert_eq!(
        digests_by_name["input file and lock file content invariance"],
        digests_by_name["multi-file checker with unsorted keys, inputs, slots, and extension"],
        "changing input/lock file bytes must not alter checker identity digest"
    );
    let reference = &digests_by_name["file reference in the command"];
    assert_ne!(reference, base, "a reference is part of the declared entry");
    let moved = "file reference invariance (the referenced file moved)";
    assert_eq!(&digests_by_name[moved], reference, "{moved}");
    #[cfg(unix)]
    {
        let linked = "symlink invariance (the referenced file is a symlink to its bytes)";
        assert_eq!(&digests_by_name[linked], reference, "{linked}");
    }
}
