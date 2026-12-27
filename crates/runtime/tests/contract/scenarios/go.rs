//! The textkit Go target, gated through `tools/textkit-go` against its own recorded baseline.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use ata_host::{MANIFEST_FILE, Tool, ToolSession};
use ata_runtime::{InitOptions, Runtime, RuntimeConfig, ToolSource};
use ata_types::{
    api::RecordRequest,
    compare::{ComparisonSource, DiffKind, Status},
    json::{canonical_json, parse_strict, serde_json::json},
    sides::{OriginalSide as _, TargetSide as _},
};

use crate::{checkout, copy_files, unit};

const GO_TOOL: &str = "textkit-go";
const PYO3_TOOL: &str = "textkit-pyo3";
const ORIGINAL_FILES: [&str; 3] = ["__init__.py", "stack.py", "words.py"];
/// A planted slugify migration mistake (see the target fixture's package doc comment).
const SLUGIFY_MUTANT: &str = "mutant_m01";
/// A planted wrong-error-kind mutant (raises TypeError instead of ValueError).
const WRONG_ERROR_KIND_MUTANT: &str = "mutant_wrong_err_kind";
/// Pool rows kept per function, in pool order.
const ROWS_PER_FUNCTION: usize = 12;

fn copy_tree(source: &Path, dest: &Path) {
    fs::create_dir_all(dest).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = dest.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A project holding the frozen textkit original under `src/textkit`.
fn original_project(root: &Path) {
    let original = checkout().join("drivers/python-function/tests/fixtures/textkit/src/textkit");
    copy_files(&original, &root.join("src/textkit"), &ORIGINAL_FILES);
    fs::create_dir_all(root.join("migrated")).unwrap();
}

fn canonical_manifest(tool: &str) -> String {
    let path = checkout().join("tools").join(tool).join(MANIFEST_FILE);
    canonical_json(&parse_strict(&fs::read_to_string(path).unwrap()).unwrap()).unwrap()
}

#[test]
fn textkit_go_original_revision_is_invariant_to_target_combination_compare() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    original_project(&root);
    copy_tree(
        &checkout().join("crates/testkit/fixtures/textkit-go-target"),
        &root.join("migrated/go"),
    );
    let manifest_path = checkout().join("tools").join(GO_TOOL).join(MANIFEST_FILE);
    let session = ToolSession {
        root: root.clone(),
        workspace: root.join("migrated"),
        target: "go".into(),
        source: None,
    };

    let original_rev = |path: &Path, id: &str| {
        Tool::load(path.to_path_buf(), GO_TOOL.into(), Some("go"))
            .unwrap()
            .original(session.clone())
            .revision(id.into(), "python".into())
            .unwrap()
    };
    let target_rev = |path: &Path, id: &str| {
        Tool::load(path.to_path_buf(), GO_TOOL.into(), Some("go"))
            .unwrap()
            .target(session.clone())
            .revision(id.into())
            .unwrap()
    };

    // Clone the tool directory and flip targets.go.sources.python.compare.
    let copy_dir = temp.path().join("tools").join(GO_TOOL);
    copy_tree(&checkout().join("tools").join(GO_TOOL), &copy_dir);
    let copied_manifest = copy_dir.join(MANIFEST_FILE);
    let mut parsed = parse_strict(&fs::read_to_string(&copied_manifest).unwrap()).unwrap();
    parsed["targets"]["go"]["sources"]["python"]["compare"]["messages"] = json!(true);
    fs::write(&copied_manifest, canonical_json(&parsed).unwrap()).unwrap();

    for id in ["textkit", "textkit-extra"] {
        assert_eq!(
            original_rev(&manifest_path, id),
            original_rev(&copied_manifest, id),
            "{id}: original revision must not depend on target combination compare"
        );
        assert_ne!(
            target_rev(&manifest_path, id),
            target_rev(&copied_manifest, id),
            "{id}: target revision must bind target combination compare"
        );
    }
    assert_ne!(canonical_manifest(GO_TOOL), canonical_manifest(PYO3_TOOL));
}

/// Installed copies of both textkit tools sharing one small pool and the Python driver.
struct Install {
    tools: PathBuf,
    keys: PathBuf,
    /// Scenario id to the function each pool row calls.
    functions: BTreeMap<String, String>,
    temp: tempfile::TempDir,
}

impl Install {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let source_tools = checkout().join("tools");

        let pool =
            fs::read_to_string(source_tools.join("textkit-pyo3/pools/textkit.jsonl")).unwrap();
        let mut kept = BTreeMap::<String, usize>::new();
        let mut functions = BTreeMap::new();
        let mut small = Vec::new();
        for row in pool.split_terminator('\n') {
            let json = parse_strict(row).unwrap();
            let function = json["body"]["steps"][0]["input"]["$map"][0][1]
                .as_str()
                .unwrap()
                .to_owned();
            // Python 3.12 changed how `sum` rounds floats. The Go target follows the new way, so with
            // an older Python a made input can show a difference.
            if function == "mean" {
                continue;
            }
            let count = kept.entry(function.clone()).or_default();
            if *count < ROWS_PER_FUNCTION {
                *count += 1;
                functions.insert(json["scenario_id"].as_str().unwrap().to_owned(), function);
                small.push(row);
            }
        }
        assert_eq!(kept.len(), 4);
        let small = small.join("\n");

        let tools = temp.path().join("tools");
        for tool in [GO_TOOL, PYO3_TOOL] {
            let installed = tools.join(tool);
            copy_files(
                &source_tools.join(tool),
                &installed,
                &["discover.py", "prepare.py"],
            );
            copy_tree(
                &source_tools.join(tool).join("vendor"),
                &installed.join("vendor"),
            );
            if tool == GO_TOOL {
                copy_files(&source_tools.join(tool), &installed, &["codec.py"]);
                for module in ["build", "driver"] {
                    copy_tree(
                        &source_tools.join(tool).join(module),
                        &installed.join(module),
                    );
                }
            }
            fs::write(installed.join("small.jsonl"), &small).unwrap();
            let mut manifest = parse_strict(
                &fs::read_to_string(source_tools.join(tool).join(MANIFEST_FILE)).unwrap(),
            )
            .unwrap();
            manifest["files"]["textkit-pool"] = json!("small.jsonl");
            manifest["files"]["textkit-extra-pool"] = json!("small.jsonl");
            fs::write(
                installed.join(MANIFEST_FILE),
                canonical_json(&manifest).unwrap(),
            )
            .unwrap();
        }
        Self {
            tools,
            keys: temp.path().join("keys"),
            functions,
            temp,
        }
    }

    /// A recorded session of `tool`'s `target` side in a fresh project named `project`.
    fn session(&self, project: &str, tool: &str, target: &str) -> (Runtime, PathBuf) {
        let root = self.temp.path().join(project);
        original_project(&root);
        let workspace = root.join("migrated");
        let config = RuntimeConfig {
            tool_roots: vec![self.tools.clone()],
            allow_direct: false,
            key_dir: Some(self.keys.join(project)),
            authority_dir: None,
            separate: false,
            check_budget: std::time::Duration::ZERO,
        };
        let mut runtime = Runtime::init(
            root,
            InitOptions {
                tool: ToolSource::Installed(tool.into()),
                source: None,
                target: Some(target.into()),
                workspace: "migrated".into(),
                snapshot: false,
            },
            config,
        )
        .unwrap();
        let discovered: Vec<String> = runtime
            .api()
            .discover()
            .unwrap()
            .units
            .into_iter()
            .map(|u| u.id)
            .collect();
        assert_eq!(discovered, ["textkit", "textkit-extra"]);
        runtime.api().record(RecordRequest { units: None }).unwrap();
        (runtime, workspace)
    }
}

#[test]
fn textkit_go_target_gates_without_approvals_and_catches_wrong_error_kind() {
    if !Command::new("go")
        .arg("version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        eprintln!("skipping textkit Go target: no `go` on PATH");
        return;
    }
    let install = Install::new();
    let rows = install.functions.len();

    let (mut go, workspace) = install.session("go-project", GO_TOOL, "go");
    let target = workspace.join("go");
    copy_tree(
        &checkout().join("crates/testkit/fixtures/textkit-go-target"),
        &target,
    );
    let baseline = go.api().baseline(unit("textkit")).unwrap();
    assert_eq!(baseline.observations.len(), rows);

    // With targets.go.sources.python.compare in the manifest, both units pass compare and gate
    // with no per-unit contract approvals, checking errors by shared x- kinds.
    let compare = go.api().compare(unit("textkit")).unwrap();
    assert_eq!(compare.contract_digest, None);
    assert_eq!(compare.comparison_in_force.source, ComparisonSource::Tool);
    assert!(compare.comparison_in_force.settings.key_order);
    assert!(!compare.comparison_in_force.settings.messages);
    assert!(!compare.comparison_in_force.settings.error_native);
    assert!(
        compare.errors_checked_by_kind_only > 0,
        "expected error scenarios to be checked by kind only"
    );
    let mismatched = compare
        .comparison
        .points
        .iter()
        .filter(|point| point.verdict() != Status::Match)
        .map(|point| (&point.scenario_id, &point.point))
        .collect::<Vec<_>>();
    assert!(mismatched.is_empty(), "{mismatched:?}");
    assert_eq!(compare.comparison.points.len(), rows);

    for id in ["textkit", "textkit-extra"] {
        let gated = go.api().gate(unit(id)).unwrap();
        assert!(gated.event.passed, "{id}: {:?}", gated.event.reasons);
        assert_eq!(gated.event.contract_digest, None);
        assert_eq!(gated.comparison_in_force.source, ComparisonSource::Tool);
        assert!(gated.errors_checked_by_kind_only > 0, "{id}");
        assert!(
            gated.event.counts["match"] >= rows as u64 + 30,
            "{id}: the recorded inputs and a sealed batch"
        );
        assert_eq!(
            gated.event.target_revision.as_deref(),
            Some(compare.target_revision.as_str())
        );
    }

    // A port that raises the wrong error kind still fails under kind-only comparison.
    fs::write(
        target.join("build-tags"),
        format!("{WRONG_ERROR_KIND_MUTANT}\n"),
    )
    .unwrap();
    let wrong_kind = go.api().gate(unit("textkit")).unwrap();
    assert!(!wrong_kind.event.passed);
    let wrong_report = wrong_kind
        .comparison
        .as_ref()
        .expect("wrong error kind reaches comparison");
    let kinds: Vec<_> = wrong_report
        .points
        .iter()
        .flat_map(|point| &point.outcomes)
        .filter(|outcome| outcome.status == Status::Mismatch)
        .flat_map(|outcome| &outcome.differences)
        .map(|difference| (difference.kind, difference.path.as_str()))
        .collect();
    assert!(!kinds.is_empty());
    assert!(
        kinds.iter().all(|(kind, path)| {
            *kind == DiffKind::ErrorKind && !path.ends_with(".result.error.native")
        }),
        "{kinds:?}"
    );

    // Value mutant M01 is still caught as well.
    fs::write(target.join("build-tags"), format!("{SLUGIFY_MUTANT}\n")).unwrap();
    let mutant = go.api().compare(unit("textkit")).unwrap();
    assert_ne!(mutant.target_revision, compare.target_revision);
    let caught = mutant
        .comparison
        .points
        .iter()
        .filter(|point| point.verdict() == Status::Mismatch)
        .collect::<Vec<_>>();
    assert!(!caught.is_empty(), "{SLUGIFY_MUTANT} was not caught");
    for point in &caught {
        assert_eq!(point.point, "after-call");
        // Inputs that an earlier gate made and revealed have no recorded name.
        if let Some(function) = install.functions.get(&point.scenario_id) {
            assert_eq!(function, "slugify");
        }
    }
    let gate = go.api().gate(unit("textkit")).unwrap().event;
    assert!(!gate.passed);
    assert_eq!(gate.counts["mismatch"], caught.len() as u64);
    assert_eq!(
        gate.target_revision.as_deref(),
        Some(mutant.target_revision.as_str())
    );
}
