//! Project, tool-installation and runtime fixture shared by the `textkit-pyo3` tool tests.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use ata_host::{MANIFEST_FILE, Tool, ToolSession, ToolTarget};
use ata_runtime::{InitOptions, Runtime, RuntimeConfig, ToolSource, open};
use ata_types::{
    api::{ApiError, RecordRequest, UnitRequest},
    compare::Status,
    json::{canonical_json, parse_strict, serde_json::json},
    scenario::Outcome,
};

pub(crate) const TOOL: &str = "textkit-pyo3";
pub(crate) const SOURCE: &str = "python";
pub(crate) const TARGET: &str = "rust-pyo3";
pub(crate) const ORIGINAL_FILES: [&str; 3] = ["__init__.py", "stack.py", "words.py"];

pub(crate) struct Fixture {
    pub(crate) root: PathBuf,
    pub(crate) tools: PathBuf,
    pub(crate) workspace: PathBuf,
    pub(crate) key: PathBuf,
    pub(crate) original: PathBuf,
    pub(crate) source_tool: PathBuf,
    pub(crate) _temp: tempfile::TempDir,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let tools = temp.path().join("tools");
        let workspace = root.join("migrated");
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let original = checkout.join("examples/python-function/tests/fixtures/textkit/src/textkit");
        let source_tool = checkout.join("tools").join(TOOL);
        copy_files(&original, &root.join("src/textkit"), &ORIGINAL_FILES);
        fs::create_dir_all(&workspace).unwrap();
        Self {
            root,
            tools,
            workspace,
            key: temp.path().join("keys"),
            original,
            source_tool,
            _temp: temp,
        }
    }

    pub(crate) fn install_tool(&self, python_target: bool) {
        let tool = self.tools.join(TOOL);
        copy_files(&self.source_tool, &tool, &["discover.py", "prepare.py"]);
        let vendor_source = self.source_tool.join("vendor/python-function");
        let vendor_target = tool.join("vendor/python-function");
        copy_files(&vendor_source, &vendor_target, &["driver.py"]);
        copy_files(
            &vendor_source.join("codecs"),
            &vendor_target.join("codecs"),
            &["default.py", "rust_anything.py"],
        );
        let mut manifest =
            parse_strict(&fs::read_to_string(self.source_tool.join(MANIFEST_FILE)).unwrap())
                .unwrap();
        let pool = fs::read_to_string(self.source_tool.join("pools/textkit.jsonl")).unwrap();
        let small = pool
            .split_terminator('\n')
            .enumerate()
            .filter(|(i, _)| matches!(i + 1, 1 | 494 | 496))
            .map(|(_, row)| row)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(tool.join("small.jsonl"), small).unwrap();
        manifest["files"]["textkit-pool"] = json!("small.jsonl");
        manifest["files"]["textkit-extra-pool"] = json!("small.jsonl");
        if python_target {
            // Exercise the actual tool's discovery and real driver with the standard
            // value codec, not an imitation of the native target or a runner fallback.
            copy_files(
                &self.original,
                &self.workspace.join("python/textkit"),
                &ORIGINAL_FILES,
            );
            fs::write(
                tool.join("prepare-python.py"),
                r#"
import json
import sys
request = json.load(sys.stdin)
print(json.dumps({'ok': {'artifacts': {
    'package': 'python/textkit/__init__.py',
    'stack': 'python/textkit/stack.py',
    'words': 'python/textkit/words.py',
}}}))
"#,
            )
            .unwrap();
            let target = &mut manifest["targets"][TARGET];
            target["prepare"]["command"][1] = json!("prepare-python.py");
            target["files"]["prepare"] = json!("prepare-python.py");
            target["driver"]["slots"]["module"] = json!("textkit.words");
            for (section, name) in [("sources", SOURCE), ("targets", TARGET)] {
                let driver = &mut manifest[section][name]["driver"];
                driver["slots"]
                    .as_object_mut()
                    .unwrap()
                    .remove("value_codec");
                driver["files"] = json!(["python-function", "default-codec"]);
            }
            manifest["files"]
                .as_object_mut()
                .unwrap()
                .remove("rust-anything-codec");
        }
        fs::write(tool.join(MANIFEST_FILE), canonical_json(&manifest).unwrap()).unwrap();
    }

    pub(crate) fn config(&self) -> RuntimeConfig {
        RuntimeConfig {
            tool_roots: vec![self.tools.clone()],
            allow_direct: false,
            key_dir: Some(self.key.clone()),
            authority_dir: None,
            separate: false,
        }
    }

    pub(crate) fn init(&self, target: Option<&str>) -> Result<Runtime, ApiError> {
        Runtime::init(
            self.root.clone(),
            InitOptions {
                tool: ToolSource::Installed(TOOL.into()),
                source: None,
                target: target.map(str::to_owned),
                workspace: "migrated".into(),
                snapshot: false,
            },
            self.config(),
        )
    }

    pub(crate) fn open(&self) -> Runtime {
        open(self.root.clone(), self.config()).unwrap()
    }

    pub(crate) fn runtime(&self) -> Runtime {
        let mut runtime = self.init(None).unwrap();
        runtime.api().discover().unwrap();
        runtime
    }

    pub(crate) fn target(&self) -> ToolTarget {
        Tool::load(
            self.tools.join(TOOL).join(MANIFEST_FILE),
            TOOL.into(),
            Some(TARGET),
        )
        .unwrap()
        .target(ToolSession {
            root: self.root.clone(),
            workspace: self.workspace.clone(),
            target: TARGET.into(),
        })
    }

    pub(crate) fn run(&self) -> String {
        let mut runtime = self.init(Some(TARGET)).unwrap();
        let units: Vec<String> = runtime
            .api()
            .discover()
            .unwrap()
            .units
            .into_iter()
            .map(|u| u.id)
            .collect();
        assert_eq!(units, ["textkit", "textkit-extra"]);
        runtime.api().record(RecordRequest { units: None }).unwrap();
        let baseline = runtime.api().baseline(unit("textkit")).unwrap();
        assert_eq!(baseline.observations.len(), 3);
        assert!(
            matches!(&baseline.observations[0].observation.result, Some(Outcome::Ok(value)) if value.to_json() == "ae\u{301}b")
        );
        assert!(
            matches!(&baseline.observations[1].observation.result, Some(Outcome::Error(info)) if info.kind == "error" && info.native.as_deref() == Some("ValueError"))
        );
        let compare = runtime.api().compare(unit("textkit")).unwrap();
        assert_eq!(
            compare
                .comparison
                .points
                .iter()
                .map(|point| point.verdict())
                .collect::<Vec<_>>(),
            [Status::Match; 3]
        );
        for id in ["textkit", "textkit-extra"] {
            let event = runtime.api().gate(unit(id)).unwrap().event;
            assert!(event.passed, "{id}: {:?}", event.reasons);
            assert_eq!(event.counts["match"], 3);
            assert_eq!(
                event.target_revision.as_deref(),
                Some(compare.target_revision.as_str())
            );
        }
        compare.target_revision
    }
}

pub(crate) fn unit(id: &str) -> UnitRequest {
    UnitRequest { unit: id.into() }
}

pub(crate) fn copy_files(source: &Path, dest: &Path, files: &[&str]) {
    fs::create_dir_all(dest).unwrap();
    for file in files {
        fs::copy(source.join(file), dest.join(file)).unwrap();
    }
}
