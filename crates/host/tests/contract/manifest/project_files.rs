//! Project files (tool protocol §2.1, §2.2, §5.3): `original_files`, `shared_files` and
//! `ignored_names`, what they add to revisions, and what a driver is told about them.

use std::{fs, path::PathBuf};

use ata_host::ToolSession;
use ata_types::{
    json::serde_json::{Value, json},
    scenario::Scenario,
    sides::{OriginalSide as _, TargetSide as _},
};

use super::inc_fixture;
use crate::json;

/// Answers `prepare` with the content of `artifacts.json`.
const OPERATION: &str = "import sys; sys.stdin.read()\n\
    print('{\"ok\":' + open('artifacts.json').read() + '}')\n";

/// Writes the `initialize` request to `seen.json` and gives up.
const DRIVER: &str = "import sys; open('seen.json', 'w').write(sys.stdin.readline())\n";

/// A project with the `inc` tool in its root and the target workspace `migrated`.
struct Project {
    temp: tempfile::TempDir,
    root: PathBuf,
    tool: Result<ata_host::Tool, String>,
}

impl Project {
    fn new(edit: impl FnOnce(&mut Value)) -> Self {
        let (temp, tool) = inc_fixture(edit);
        let project = Self {
            root: temp.path().canonicalize().unwrap(),
            temp,
            tool,
        };
        project.write("operation.py", OPERATION);
        project.write("driver.py", DRIVER);
        project.write("migrated/app.py", "app");
        project.write("artifacts.json", r#"{"artifacts":{"app":"app.py"}}"#);
        project
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.temp.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn session(&self) -> ToolSession {
        ToolSession {
            root: self.root.clone(),
            workspace: self.root.join("migrated"),
            target: "target".into(),
            source: None,
        }
    }

    fn tool(&self) -> &ata_host::Tool {
        self.tool.as_ref().map_err(String::as_str).unwrap()
    }

    fn original(&self) -> Result<String, String> {
        self.tool()
            .original(self.session())
            .revision("inc".into(), "original".into())
            .map_err(|err| err.message)
    }

    fn target(&self) -> Result<String, String> {
        self.tool()
            .target(self.session())
            .prepare("inc".into())
            .map_err(|err| err.message)
    }

    /// The `bindings` that the driver of a side gets in `initialize`.
    fn bindings(&self, side: &str) -> Value {
        let scenario = Scenario::from_body(json!({
            "steps": [{"action": "call"}],
            "points": {"end": {"after_step": 0, "components": ["result"]}},
        }))
        .unwrap();
        let failed = if side == "original" {
            self.tool()
                .original(self.session())
                .run_scenarios("inc".into(), "original".into(), vec![scenario])
                .err()
        } else {
            let mut target = self.tool().target(self.session());
            let revision = target.prepare("inc".into()).unwrap();
            target.run("inc".into(), revision, vec![scenario]).err()
        };
        let seen = fs::read(self.root.join("seen.json"))
            .unwrap_or_else(|_| panic!("the driver was not started: {failed:?}"));
        json::parse(&seen).unwrap()["params"].take()
    }

    fn path(&self, path: &str) -> String {
        self.root.join(path).to_str().unwrap().to_owned()
    }
}

#[test]
fn a_manifest_without_the_new_members_keeps_its_revisions_and_initialize_params() {
    // A changed value here makes every recording of an unchanged tool stale.
    let project = Project::new(|_| ());
    assert_eq!(
        project.original().unwrap(),
        "sha256:93f99417358395f0853fbfb04f7c3822a6caab8541715cd637e3a79c8504874d"
    );
    assert_eq!(
        project.target().unwrap(),
        "sha256:06fab48bc6b52a5fec015ece22d742bb4c275c994dbb9a0b6cff41d7983645a5"
    );
    for (side, root) in [("original", ""), ("target", "migrated")] {
        let params = project.bindings(side);
        let members: Vec<_> = params.as_object().unwrap().keys().collect();
        assert_eq!(
            members,
            ["bindings", "protocols", "root", "side", "slots"],
            "{side}"
        );
        assert_eq!(
            params["root"],
            json!(project.path(root).trim_end_matches('/'))
        );
        assert_eq!(
            params["bindings"],
            json!({
                "files": {"codec": project.path("codecs/default.py"), "driver": project.path("driver.py")},
                "lock_files": {},
                "artifacts": {},
            }),
            "{side}"
        );
    }
}

/// Both maps, one entry each, and a driver on each side that asks for what it may have.
fn with_folders(manifest: &mut Value) {
    manifest["original_files"] = json!({"old": "src"});
    manifest["shared_files"] = json!({"data": "data"});
    manifest["ignored_names"] = json!(["cache"]);
    manifest["sources"]["original"]["driver"]["inputs"] =
        json!({"original_files": ["old"], "shared_files": ["data"]});
    manifest["targets"]["target"]["driver"]["inputs"] =
        json!({"shared_files": ["data"], "artifacts": ["app"]});
}

fn folders() -> Project {
    let project = Project::new(with_folders);
    project.write("src/lib/helper.py", "helper");
    project.write("data/rates/a.txt", "a");
    project
}

#[test]
fn a_changed_added_or_removed_file_changes_the_revisions_that_bind_it() {
    let project = folders();
    let revisions = || (project.original().unwrap(), project.target().unwrap());
    let before = revisions();
    for (folder, target_changes) in [("src/lib", false), ("data/rates", true)] {
        let name = if target_changes { "a.txt" } else { "helper.py" };
        let file = project.root.join(folder).join(name);
        let content = fs::read(&file).unwrap();
        let check = |what: &str| {
            let after = revisions();
            assert_ne!(after.0, before.0, "{what} in {folder}: original");
            assert_eq!(
                after.1 != before.1,
                target_changes,
                "{what} in {folder}: target"
            );
        };
        fs::write(&file, vec![b'~'; content.len()]).unwrap();
        check("changed");
        fs::write(&file, &content).unwrap();
        assert_eq!(revisions(), before);
        fs::write(file.with_extension("new"), "").unwrap();
        check("added");
        fs::remove_file(file.with_extension("new")).unwrap();
        fs::remove_file(&file).unwrap();
        check("removed");
        fs::write(&file, &content).unwrap();
        assert_eq!(revisions(), before);
    }
}

#[test]
fn a_left_out_name_changes_no_revision() {
    let project = folders();
    let revisions = || (project.original().unwrap(), project.target().unwrap());
    let before = revisions();
    for path in [
        "src/cache/x",
        "src/lib/cache",
        "data/.git/HEAD",
        "data/rates/.ata/x",
    ] {
        project.write(path, "left out");
    }
    assert_eq!(revisions(), before);
    project.write("data/rates/cached", "bound");
    assert_ne!(revisions(), before);
}

#[test]
fn ignored_names_bind_the_baseline_in_any_order_and_only_when_there_are_some() {
    let revision = |names: Option<Value>| {
        let project = Project::new(|manifest| {
            if let Some(names) = names {
                manifest["ignored_names"] = names;
            }
        });
        project.original().unwrap()
    };
    let none = revision(None);
    assert_eq!(revision(Some(json!([]))), none);
    let two = revision(Some(json!(["a", "b"])));
    assert_ne!(two, none);
    assert_eq!(revision(Some(json!(["b", "a"]))), two);
}

#[test]
fn drivers_receive_the_project_files_that_they_declare() {
    let project = folders();
    let original = &project.bindings("original")["bindings"];
    assert_eq!(
        original["original_files"],
        json!({"old": project.path("src")})
    );
    assert_eq!(
        original["shared_files"],
        json!({"data": project.path("data")})
    );
    assert_eq!(original["ignored_names"], json!(["cache"]));
    let target = &project.bindings("target")["bindings"];
    assert_eq!(
        target["shared_files"],
        json!({"data": project.path("data")})
    );
    assert_eq!(
        target["artifacts"],
        json!({"app": project.path("migrated/app.py")})
    );
    assert_eq!(target["ignored_names"], json!(["cache"]));
    assert!(target.get("original_files").is_none());
}

#[test]
fn every_driver_receives_the_declared_ignored_names() {
    let project = Project::new(|manifest| manifest["ignored_names"] = json!(["cache"]));
    for side in ["original", "target"] {
        let bindings = &project.bindings(side)["bindings"];
        assert_eq!(bindings["ignored_names"], json!(["cache"]), "{side}");
        assert!(bindings.get("shared_files").is_none(), "{side}");
    }
}

#[test]
fn an_artifact_can_be_a_folder_and_a_dot_is_the_whole_workspace() {
    let project = Project::new(|manifest| {
        manifest["targets"]["target"]["driver"]["inputs"] = json!({"artifacts": ["app"]});
    });
    project.write("migrated/pkg/mod.py", "mod");
    let mut seen = Vec::new();
    for (path, folder) in [("pkg", "migrated/pkg"), (".", "migrated")] {
        let reply = json!({"artifacts": {"app": path}});
        project.write("artifacts.json", &reply.to_string());
        let bindings = &project.bindings("target")["bindings"];
        assert_eq!(bindings["artifacts"], json!({"app": project.path(folder)}));
        assert_eq!(bindings["ignored_names"], json!([]));
        let before = project.target().unwrap();
        project.write("migrated/pkg/mod.py", "new");
        assert_ne!(project.target().unwrap(), before, "{path}");
        project.write("migrated/pkg/mod.py", "mod");
        seen.push(before);
    }
    assert_ne!(seen[0], seen[1]);

    for path in ["./pkg", "pkg/.", "..", "./"] {
        project.write(
            "artifacts.json",
            &json!({"artifacts": {"app": path}}).to_string(),
        );
        let err = project.target().unwrap_err();
        assert!(err.contains("invalid portable"), "{path}: {err}");
    }
    let designated = json!({"artifacts": {"app": "."}, "target_artifact": "app"});
    project.write("artifacts.json", &designated.to_string());
    let err = project.target().unwrap_err();
    assert!(err.contains("must be a file"), "{err}");
}

#[test]
fn a_command_cannot_launch_or_pass_a_folder() {
    for command in [
        json!([{"artifact": "app"}]),
        json!(["python3", {"artifact": "app"}]),
    ] {
        let project = Project::new(|manifest| {
            let driver = &mut manifest["targets"]["target"]["driver"];
            driver["inputs"] = json!({"artifacts": ["app"]});
            driver["command"] = command.clone();
        });
        project.write("artifacts.json", r#"{"artifacts":{"app":"."}}"#);
        let scenario = Scenario::from_body(json!({
            "steps": [{"action": "call"}],
            "points": {"end": {"after_step": 0, "components": ["result"]}},
        }))
        .unwrap();
        let mut target = project.tool().target(project.session());
        let revision = target.prepare("inc".into()).unwrap();
        let run = target.run("inc".into(), revision, vec![scenario]);
        let err = run.unwrap_err().message;
        assert!(err.starts_with("command "), "{command}: {err}");
        assert!(err.contains("is a folder"), "{command}: {err}");
        assert!(!project.root.join("seen.json").exists());
    }
}

#[test]
fn manifests_refuse_what_would_hand_the_original_to_the_target() {
    let refused = |edit: &dyn Fn(&mut Value)| {
        let project = Project::new(|manifest| {
            with_folders(manifest);
            edit(manifest);
        });
        project.tool.err().expect("a refused manifest")
    };
    for shared in ["src", "src/lib", "src/lib/helper.py"] {
        let err = refused(&|manifest| manifest["shared_files"]["more"] = json!(shared));
        assert!(
            err.contains("overlaps original_files \"old\" (src)"),
            "{err}"
        );
        assert!(err.contains(&format!("({shared})")), "{err}");
    }
    let err = refused(&|manifest| manifest["original_files"]["more"] = json!("data/a.txt"));
    assert!(
        err.contains("shared_files \"data\" (data) overlaps"),
        "{err}"
    );
    let err = refused(&|manifest| {
        manifest["targets"]["target"]["driver"]["inputs"] = json!({"original_files": ["old"]});
    });
    assert!(
        err.contains("only a source driver can have original_files"),
        "{err}"
    );
    for member in ["original_files", "shared_files"] {
        let err = refused(&|manifest| {
            manifest["targets"]["target"]["checkers"] = json!({"lint": {
                "version": "1", "command": ["python3", "driver.py"], "files": ["driver"],
                "inputs": {member: ["data"]},
            }});
        });
        assert!(err.contains("driver can have"), "{err}");
    }
    let err = refused(&|manifest| {
        manifest["sources"]["original"]["driver"]["inputs"] = json!({"shared_files": ["old"]});
    });
    assert!(
        err.contains("unknown driver input shared_file binding"),
        "{err}"
    );
    // A common beginning of two names is no overlap.
    Project::new(|manifest| {
        with_folders(manifest);
        manifest["shared_files"]["more"] = json!("src-data");
    })
    .tool
    .unwrap();
}

#[test]
fn ignored_names_are_distinct_names_and_no_paths() {
    for (names, expected) in [
        (json!("cache"), "must be an array"),
        (json!([1]), "nonempty string"),
        (json!([""]), "nonempty string"),
        (json!(["a", "a"]), "duplicate"),
        (json!(["."]), "not a path"),
        (json!([".."]), "not a path"),
        (json!(["a/b"]), "not a path"),
        (json!(["a\\b"]), "not a path"),
        (json!(["c:"]), "not a path"),
        (json!(["a\u{0}"]), "not a path"),
    ] {
        let project = Project::new(|manifest| manifest["ignored_names"] = names.clone());
        let err = project.tool.err().expect("refused ignored_names");
        assert!(err.contains(expected), "{names}: {err}");
    }
}

#[test]
fn project_files_that_overlap_the_workspace_are_refused_before_use() {
    for member in ["original_files", "shared_files"] {
        for path in ["migrated", "migrated/app.py"] {
            let project = Project::new(|manifest| {
                manifest["original_files"] = json!({});
                manifest[member] = json!({"key": path});
            });
            for err in [
                project.original().unwrap_err(),
                project.target().unwrap_err(),
            ] {
                assert!(err.contains(&format!("{member} \"key\" ({path})")), "{err}");
                assert!(err.contains("overlaps the target workspace"), "{err}");
            }
        }
    }
}

#[cfg(unix)]
mod links {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn a_link_cannot_make_two_paths_one() {
        let project = folders();
        fs::remove_dir_all(project.root.join("data")).unwrap();
        for place in ["src", "src/lib", "migrated"] {
            symlink(place, project.root.join("data")).unwrap();
            for err in [
                project.original().unwrap_err(),
                project.target().unwrap_err(),
            ] {
                assert!(
                    err.contains("shared_files \"data\" (data) overlaps"),
                    "{err}"
                );
            }
            fs::remove_file(project.root.join("data")).unwrap();
        }
    }

    #[test]
    fn a_link_may_lead_into_the_folder_or_out_of_the_project() {
        let outside = tempfile::tempdir().unwrap();
        let project = folders();
        let before = project.target().unwrap();
        let link = project.root.join("data/rates/link");
        for text in [
            "a.txt".to_owned(),
            "missing".to_owned(),
            "link".to_owned(),
            outside.path().to_str().unwrap().to_owned(),
        ] {
            symlink(&text, &link).unwrap();
            assert_ne!(project.target().unwrap(), before, "{text}");
            fs::remove_file(&link).unwrap();
        }
        // Only the text is bound, not what is there.
        symlink(outside.path(), &link).unwrap();
        let linked = project.target().unwrap();
        fs::write(outside.path().join("new"), "").unwrap();
        assert_eq!(project.target().unwrap(), linked);
    }

    #[test]
    fn an_absolute_link_into_the_project_is_refused() {
        let project = folders();
        let link = project.root.join("data/rates/link");
        for text in [
            project.path("data/rates/a.txt"),
            project.path("data/rates/missing"),
        ] {
            symlink(&text, &link).unwrap();
            for err in [
                project.original().unwrap_err(),
                project.target().unwrap_err(),
            ] {
                for part in ["link data/rates/link", "absolute path", "relative"] {
                    assert!(err.contains(part), "{text}: {err}");
                }
            }
            fs::remove_file(&link).unwrap();
        }
        // The same in an original folder.
        let src_link = project.root.join("src/link");
        for text in [
            project.path("src/lib/helper.py"),
            project.path("src/missing"),
        ] {
            symlink(&text, &src_link).unwrap();
            let err = project.original().unwrap_err();
            for part in ["link src/link", "absolute path", "relative"] {
                assert!(err.contains(part), "{text}: {err}");
            }
            fs::remove_file(&src_link).unwrap();
        }
        // And in an artifact folder (".").
        project.write("artifacts.json", r#"{"artifacts":{"app":"."}}"#);
        let art_link = project.root.join("migrated/link");
        for text in [
            project.path("migrated/app.py"),
            project.path("migrated/missing"),
        ] {
            symlink(&text, &art_link).unwrap();
            let err = project.target().unwrap_err();
            for part in ["link migrated/link", "absolute path", "relative"] {
                assert!(err.contains(part), "{text}: {err}");
            }
            fs::remove_file(&art_link).unwrap();
        }
    }

    #[test]
    fn a_link_to_another_place_in_the_project_is_refused() {
        let outside = tempfile::tempdir().unwrap();
        let project = folders();
        project.write("other/b.txt", "b");
        symlink(outside.path(), project.root.join("other/away")).unwrap();
        let link = project.root.join("data/rates/link");
        for (text, place) in [
            ("../../other/b.txt", "other/b.txt"),
            ("../../other/missing", "other/missing"),
            // This one leaves the project, but by a link that nothing binds.
            ("../../other/away", "other/away"),
        ] {
            symlink(text, &link).unwrap();
            for err in [
                project.original().unwrap_err(),
                project.target().unwrap_err(),
            ] {
                for part in ["link data/rates/link", place, "holds both"] {
                    assert!(err.contains(part), "{text}: {err}");
                }
            }
            fs::remove_file(&link).unwrap();
        }
        // The same in an original and in an artifact folder.
        symlink("../other/b.txt", project.root.join("src/link")).unwrap();
        let err = project.original().unwrap_err();
        assert!(err.contains("link src/link leads to other/b.txt"), "{err}");
        project.write("artifacts.json", r#"{"artifacts":{"app":"."}}"#);
        symlink("../other/b.txt", project.root.join("migrated/link")).unwrap();
        let err = project.target().unwrap_err();
        assert!(
            err.contains("link migrated/link leads to other/b.txt"),
            "{err}"
        );
    }

    #[test]
    fn a_relative_path_out_of_the_folder_is_refused_wherever_it_leads() {
        let project = folders();
        let outside = tempfile::tempdir_in(project.root.parent().unwrap()).unwrap();
        let name = outside.path().file_name().unwrap().to_str().unwrap();
        // One link that stays in the folder may lead out by another one that is absolute.
        symlink(outside.path(), project.root.join("data/away")).unwrap();
        symlink("../away", project.root.join("data/rates/in")).unwrap();
        project.target().unwrap();
        let link = project.root.join("data/rates/link");
        for text in [
            format!("../../../{name}"),
            format!("../../../{name}/missing"),
            // Back into the folder, but by the name that the project has here.
            "../../data/rates/a.txt".to_owned(),
        ] {
            symlink(&text, &link).unwrap();
            for err in [
                project.original().unwrap_err(),
                project.target().unwrap_err(),
            ] {
                assert!(err.contains("link data/rates/link leaves data"), "{err}");
                assert!(err.contains("relative path"), "{err}");
            }
            fs::remove_file(&link).unwrap();
        }
    }

    #[test]
    fn no_link_leads_the_target_to_original_files() {
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("old.py"), "old").unwrap();
        let project = folders();
        fs::remove_dir_all(project.root.join("src")).unwrap();
        // The original is outside the project, where links may lead otherwise.
        symlink(outside.path(), project.root.join("src")).unwrap();
        project.target().unwrap();
        let link = project.root.join("data/link");
        for place in [
            outside.path().to_owned(),
            outside.path().join("old.py"),
            outside.path().parent().unwrap().to_owned(),
        ] {
            symlink(&place, &link).unwrap();
            let err = project.target().unwrap_err();
            assert!(
                err.contains("link data/link leads to original files"),
                "{err}"
            );
            fs::remove_file(&link).unwrap();
        }
        // Traversing a symlink inside original files to an outside target is also refused.
        let elsewhere = tempfile::tempdir().unwrap();
        fs::write(elsewhere.path().join("other.txt"), "other").unwrap();
        symlink(
            elsewhere.path().join("other.txt"),
            outside.path().join("escape"),
        )
        .unwrap();
        symlink(outside.path().join("escape"), &link).unwrap();
        let err = project.target().unwrap_err();
        assert!(
            err.contains("link data/link leads to original files"),
            "{err}"
        );
        fs::remove_file(&link).unwrap();
    }

    #[test]
    fn an_absolute_link_inside_a_symlinked_external_folder_is_refused() {
        let outside = tempfile::tempdir().unwrap();
        let outside_dir = outside.path().canonicalize().unwrap();
        fs::write(outside_dir.join("a.txt"), "a").unwrap();
        symlink(outside_dir.join("a.txt"), outside_dir.join("link")).unwrap();
        let project = folders();
        fs::remove_dir_all(project.root.join("data")).unwrap();
        symlink(&outside_dir, project.root.join("data")).unwrap();
        for err in [
            project.original().unwrap_err(),
            project.target().unwrap_err(),
        ] {
            for part in ["link data/link", "absolute path", "relative"] {
                assert!(err.contains(part), "{err}");
            }
        }
    }

    #[test]
    fn a_socket_and_a_name_that_is_not_utf8_are_refused() {
        use std::os::unix::net::UnixListener;

        let project = folders();
        let socket = project.root.join("data/s");
        let listener = UnixListener::bind(&socket).unwrap();
        let err = project.target().unwrap_err();
        assert!(
            err.contains("data/s is neither a file, a folder nor a link"),
            "{err}"
        );
        drop(listener);
        fs::remove_file(socket).unwrap();
        // Other systems do not let a file have such a name.
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let name = std::ffi::OsStr::from_bytes(b"data/rates/\xff");
            fs::write(project.root.join(name), "").unwrap();
            let err = project.target().unwrap_err();
            assert!(
                err.contains("data/rates/") && err.contains("not UTF-8"),
                "{err}"
            );
        }
    }
}

#[test]
fn the_target_revision_at_rest_never_asks_the_tool() {
    let project = Project::new(|_| ());
    let mut target = project.tool().target(project.session());
    assert!(target.revision("inc".into()).is_ok());
    // Only the operation of the tool knows its artifacts, and running it is not allowed here.
    project.write("artifacts.json", "not JSON");
    assert_eq!(target.revision_at_rest("inc".into()).unwrap(), None);
}
