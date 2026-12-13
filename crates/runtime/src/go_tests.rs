//! The textkit Go target, gated through `tools/textkit-go` against the textkit-pyo3 baseline.

use std::{collections::BTreeMap, process::Command};

use ata_types::{
    api::{DecideRequest, ProposalRequest, ProposeContractRequest, RecordRequest, UnitRequest},
    compare::Status,
    json::{canonical_json, parse_strict, serde_json::json},
    sides::OriginalSide as _,
};

use super::*;

const GO_TOOL: &str = "textkit-go";
const PYO3_TOOL: &str = "textkit-pyo3";
const ORIGINAL_FILES: [&str; 3] = ["__init__.py", "stack.py", "words.py"];
/// A planted slugify migration mistake (see the target fixture's package doc comment).
const SLUGIFY_MUTANT: &str = "mutant_m01";
/// Pool rows kept per function, in pool order.
const ROWS_PER_FUNCTION: usize = 12;

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn unit(id: &str) -> UnitRequest {
    UnitRequest { unit: id.into() }
}

fn copy_files(source: &Path, dest: &Path, files: &[&str]) {
    fs::create_dir_all(dest).unwrap();
    for file in files {
        fs::copy(source.join(file), dest.join(file)).unwrap();
    }
}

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
fn textkit_go_original_revision_equals_textkit_pyo3() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    original_project(&root);
    let revision = |tool: &str, target: &str, id: &str| {
        let manifest = checkout().join("tools").join(tool).join(MANIFEST_FILE);
        Tool::load(manifest, tool.into())
            .unwrap()
            .original(ToolSession {
                root: root.clone(),
                workspace: root.join("migrated"),
                original: "original".into(),
                target: target.into(),
            })
            .revision(id.into())
            .unwrap()
    };
    for id in ["textkit", "textkit-hidden"] {
        assert_eq!(
            revision(GO_TOOL, "go", id),
            revision(PYO3_TOOL, "rust-pyo3", id),
            "{id}"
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
        let driver = "drivers/python-function";
        let driver_source = checkout().join(driver);
        let driver_target = temp.path().join(driver);
        copy_files(&driver_source, &driver_target, &["driver.py"]);
        copy_files(
            &driver_source.join("codecs"),
            &driver_target.join("codecs"),
            &["default.py", "rust_anything.py"],
        );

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
            let count = kept.entry(function.clone()).or_default();
            if *count < ROWS_PER_FUNCTION {
                *count += 1;
                functions.insert(json["scenario_id"].as_str().unwrap().to_owned(), function);
                small.push(row);
            }
        }
        assert_eq!(kept.len(), 5);
        let small = small.join("\n");

        let tools = temp.path().join("tools");
        for tool in [GO_TOOL, PYO3_TOOL] {
            let installed = tools.join(tool);
            copy_files(
                &source_tools.join(tool),
                &installed,
                &["discover.py", "prepare.py"],
            );
            if tool == GO_TOOL {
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
            manifest["files"]["textkit-hidden-pool"] = json!("small.jsonl");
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
    fn session(&self, project: &str, tool: &str, target: &str) -> (Kernel, PathBuf) {
        let root = self.temp.path().join(project);
        original_project(&root);
        let workspace = root.join("migrated");
        let original = SideBinding {
            tool: tool.into(),
            side: "original".into(),
        };
        let target = SideBinding {
            tool: tool.into(),
            side: target.into(),
        };
        let mut kernel = bind_in(
            FsStore::with_key_dir(root.clone(), self.keys.join(project)),
            &root,
            &original,
            &target,
            &workspace,
            std::slice::from_ref(&self.tools),
            false,
        )
        .unwrap()
        .0;
        kernel
            .init(InitRequest {
                original,
                target,
                workspace: "migrated".into(),
            })
            .unwrap();
        assert_eq!(
            kernel.discover().unwrap().units,
            ["textkit", "textkit-hidden"]
        );
        kernel.record(RecordRequest { units: None }).unwrap();
        (kernel, workspace)
    }
}

/// Approve a rule-free contract for `unit` that compares error kinds, not native names or
/// CPython message text.
fn approve_kind_only_contract(kernel: &mut Kernel, unit: &str) {
    let api: &mut dyn UserDecisionApi = kernel;
    // CPython's exception message text and Go's native error names are not the Go target's contract.
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": unit,
        "revision": 1,
        "compare": {"key_order": true, "messages": false, "error_native": false},
        "rules": {}
    });
    let proposal = api
        .propose_contract(ProposeContractRequest {
            unit: unit.into(),
            contract: contract.to_string(),
            reason: "compare Python exception kinds, not CPython message text".into(),
        })
        .unwrap()
        .proposal;
    let reviewed = api
        .proposal(ProposalRequest {
            proposal: proposal.id.clone(),
        })
        .unwrap();
    api.decide(DecideRequest {
        proposal: proposal.id,
        proposal_digest: reviewed.proposal_digest,
        approve: true,
    })
    .unwrap();
}

#[test]
fn textkit_go_target_gates_and_mutant_is_caught() {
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
    let baseline = go.baseline(unit("textkit")).unwrap();
    assert_eq!(baseline.observations.len(), rows);

    // Without relaxing error_native, the Go target's "*textkit.pyErr" fails on Python's "ValueError".
    let strict = go.compare(unit("textkit")).unwrap();
    assert!(
        strict.comparison.points.iter().any(|point| {
            point.outcomes.iter().any(|outcome| {
                outcome
                    .differences
                    .iter()
                    .any(|diff| diff.path == "after-call:$.result.error.native")
            })
        }),
        "expected default error_native: true to catch ValueError vs *textkit.pyErr"
    );

    for id in ["textkit", "textkit-hidden"] {
        approve_kind_only_contract(&mut go, id);
    }

    let compare = go.compare(unit("textkit")).unwrap();
    let mismatched = compare
        .comparison
        .points
        .iter()
        .filter(|point| point.verdict() != Status::Match)
        .map(|point| (&point.scenario_id, &point.point))
        .collect::<Vec<_>>();
    assert!(mismatched.is_empty(), "{mismatched:?}");
    assert_eq!(compare.comparison.points.len(), rows);
    for id in ["textkit", "textkit-hidden"] {
        let event = go.gate(unit(id)).unwrap().event;
        assert!(event.passed, "{id}: {:?}", event.reasons);
        assert_eq!(event.counts["match"], rows as u64, "{id}");
        assert_eq!(
            event.target_revision.as_deref(),
            Some(compare.target_revision.as_str())
        );
    }

    // The same original and pool recorded through textkit-pyo3 is the same baseline.
    let (mut pyo3, _) = install.session("pyo3-project", PYO3_TOOL, "rust-pyo3");
    for id in ["textkit", "textkit-hidden"] {
        assert_eq!(
            pyo3.baseline(unit(id)).unwrap().digest(),
            go.baseline(unit(id)).unwrap().digest(),
            "{id}"
        );
    }

    fs::write(target.join("build-tags"), format!("{SLUGIFY_MUTANT}\n")).unwrap();
    let mutant = go.compare(unit("textkit")).unwrap();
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
        assert_eq!(install.functions[&point.scenario_id], "slugify");
    }
    let gate = go.gate(unit("textkit")).unwrap().event;
    assert!(!gate.passed);
    assert_eq!(gate.counts["mismatch"], caught.len() as u64);
    assert_eq!(
        gate.target_revision.as_deref(),
        Some(mutant.target_revision.as_str())
    );
}
