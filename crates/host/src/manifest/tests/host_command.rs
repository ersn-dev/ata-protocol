//! Host commands (tool protocol §2.4, §5.3): `ata` launches the host executable, never a
//! `PATH` entry, and evidence binds the host identity wherever the host runs.

use std::{fs, os::unix::fs::PermissionsExt as _, path::Path, sync::Arc};

use ata_types::{
    json::serde_json::{Value as Json, json},
    sides::DiscoveredUnit,
};

use super::super::PreparedOutput;
use super::inc_fixture;
use crate::Tool;

/// Write an executable fake host, distinguished by `tag`, that discovers the fixture unit.
fn fake_host(path: &Path, tag: &str) {
    let script =
        format!("#!/bin/sh\n# {tag}\ncat >/dev/null\necho '{{\"ok\":{{\"units\":[\"inc\"]}}}}'\n");
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn use_host(tool: &mut Tool, path: &Path) {
    Arc::get_mut(&mut tool.0).unwrap().host = Some(path.to_owned());
}

#[test]
fn commands_named_ata_launch_the_host_executable_not_a_path_entry() {
    let decoy = tempfile::tempdir().unwrap();
    let decoy_ata = decoy.path().join("ata");
    fs::write(&decoy_ata, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&decoy_ata, fs::Permissions::from_mode(0o755)).unwrap();
    let path = decoy.path().to_str().unwrap().to_owned();
    let (temp, tool) = inc_fixture(|manifest| {
        manifest["operations"]["discover"]["command"] = json!(["ata", "discover"]);
        let original = &mut manifest["sources"]["original"]["driver"];
        original["command"] = json!(["ata", "driver", "command"]);
        original["x-env"]["PATH"] = json!(path);
    });
    let mut tool = tool.unwrap();

    // The resolved host executable is the `ata` beside the running one; this test binary has none.
    let err = tool.0.discover(&json!({})).unwrap_err();
    assert!(err.contains("host executable"), "{err}");

    let host = temp.path().join("host-ata");
    fake_host(&host, "host");
    use_host(&mut tool, &host);
    assert_eq!(
        tool.0.discover(&json!({})).unwrap(),
        vec![DiscoveredUnit {
            id: "inc".into(),
            source: "original".into(),
        }]
    );
    let command = tool
        .0
        .command(tool.0.source_driver("original").unwrap(), &json!({}))
        .unwrap();
    assert_eq!(command.get_program(), host.as_os_str());
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["driver", "command"]
    );
}

#[test]
fn evidence_binds_the_host_identity_where_the_host_runs() {
    let revisions = |edit: fn(&mut Json)| {
        let (temp, tool) = inc_fixture(edit);
        let mut tool = tool.unwrap();
        let host = temp.path().join("host-ata");
        use_host(&mut tool, &host);
        fs::write(temp.path().join("operation.py"), "operation").unwrap();
        let root = temp.path().canonicalize().unwrap();
        let workspace = root.join("migrated");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("a.bin"), "artifact").unwrap();
        let prepared = PreparedOutput {
            artifacts: [("a".to_owned(), "a.bin".into())].into(),
            target_artifact: None,
        };
        let mut seen = Vec::new();
        for tag in ["v1", "v2"] {
            fake_host(&host, tag);
            seen.push((
                tool.0
                    .original_revision(&root, "original", b"pool")
                    .unwrap(),
                tool.0.target_revision(&workspace, &prepared).unwrap(),
                tool.0.checkers().unwrap(),
            ));
        }
        seen
    };

    // A host operation binds the host in target evidence only: the baseline stays valid.
    let seen = revisions(|manifest| {
        manifest["operations"]["discover"]["command"] = json!(["ata", "discover"]);
    });
    assert_eq!(seen[0].0, seen[1].0);
    assert_ne!(seen[0].1, seen[1].1);

    // A host driver on the original side records with the host: its identity binds the baseline.
    let seen = revisions(|manifest| {
        manifest["sources"]["original"]["driver"]["command"] = json!(["ata", "driver", "command"]);
    });
    assert_ne!(seen[0].0, seen[1].0);
    assert_ne!(seen[0].1, seen[1].1);

    // A host checker's pinned identity changes with the host; a file-bound checker's does not.
    let seen = revisions(|manifest| {
        manifest["targets"]["target"]["checkers"] = json!({
            "host-check": {"version": "1", "command": ["ata", "check"], "files": []},
            "own-check": {"version": "1", "command": ["python3", "driver.py"], "files": ["driver"]}
        });
    });
    let digests = |index: usize| {
        seen[index]
            .2
            .iter()
            .map(|identity| (identity.name.clone(), identity.digest.clone()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let (before, after) = (digests(0), digests(1));
    assert_ne!(before["host-check"], after["host-check"]);
    assert_eq!(before["own-check"], after["own-check"]);
}
