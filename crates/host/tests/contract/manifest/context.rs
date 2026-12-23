//! Context operation: contribution composition, limits and authority checks.

use std::fs;

use ata_types::json::serde_json::Value as Json;

use super::*;
use crate::MAX_CONTEXT_BYTES;
use ata_host::ToolSession;

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn write(&self, path: &str, contents: impl AsRef<[u8]>) {
        fs::write(self.0.path().join(path), contents).unwrap();
    }

    fn load(&self, operation: Option<Json>) -> Result<Tool, ata_types::sides::SideError> {
        let mut manifest =
            json::parse(include_bytes!("../../../../../tools/calc/ata-tool.json")).unwrap();
        manifest["files"]["context-doc"] = json!("context.md");
        manifest["files"]["context-script"] = json!("context.py");
        if let Some(operation) = operation {
            manifest["operations"]["context"] = operation;
        }
        self.write(MANIFEST_FILE, manifest.to_string());
        Tool::load(self.0.path().join(MANIFEST_FILE), "calc".into(), None)
    }

    fn context(&self, operation: Json) -> Result<Option<Json>, ata_types::sides::SideError> {
        self.call(&self.load(Some(operation))?)
    }

    fn call(&self, tool: &Tool) -> Result<Option<Json>, ata_types::sides::SideError> {
        let root = self.0.path().canonicalize().unwrap();
        tool.context(
            ToolSession {
                workspace: root.join("work"),
                root,
                target: "python".into(),
            },
            "calc".into(),
            json!({"unit":"calc", "data":{"ata":{"workspace":"work"}}}),
        )
    }
}

#[test]
fn context_modes_compose_without_replacing_ata() {
    let fixture = Fixture::new();
    assert!(
        fixture
            .call(&fixture.load(None).unwrap())
            .unwrap()
            .is_none()
    );
    fixture.write(
        "context.py",
        r#"
import json, pathlib, sys
request = json.load(sys.stdin)
assert request == {
    'operation': 'context',
    'unit': 'calc',
    'session': {'root': str(pathlib.Path.cwd()), 'workspace': str(pathlib.Path.cwd() / 'work'),
                'target': 'python'},
    'agent_context': {'unit': 'calc', 'data': {'ata': {'workspace': 'work'}}},
    'slots': {'hint': 1},
    **({'default_output': {'text': ['base']}} if sys.argv[1] == 'refine' else {}),
}
if sys.argv[1] == 'base':
    result = {'text': ['base']}
else:
    result = {
        'text': ['replacement'],
        'items': [{'severity': 'info', 'category': 'note', 'message': 'suggestion',
                   'location': {'scenario_id': 's1', 'point': 'after-call',
                                'path': 'after-call:$.result.ok[1]'},
                   'contract': {'category': 'preserve', 'result': 'mismatch'},
                   'evidence': [{'kind': 'target', 'value': '[1,2]'}]},
                  {'severity': 'error', 'category': 'repair', 'message': 'repair hint'}],
        'data': {'ata': {'workspace': 'not-authoritative'}},
    }
print(json.dumps({'ok': result}))
"#,
    );
    fixture.write("context.md", "bound text\n");
    let command = |stage| json!(["python3", "context.py", stage]);
    for operation in [
        json!({"mode":"default", "command":command("single"), "slots":{"hint":1}}),
        json!({"mode":"own", "command":command("single"), "slots":{"hint":1}}),
        json!({"mode":"refine", "base":command("base"), "command":command("refine"), "slots":{"hint":1}}),
    ] {
        let contribution = fixture.context(operation).unwrap().unwrap();
        assert_eq!(
            contribution["text"],
            json!([{"source":"tool:calc", "body":"replacement"}])
        );
        assert_eq!(contribution["items"][0]["id"], "tool:calc/context/0");
        assert_eq!(contribution["items"][0]["category"], "tool:calc/repair");
        assert_eq!(contribution["items"][1]["source"], "tool:calc");
        assert_eq!(
            contribution["items"][1]["location"]["path"],
            "after-call:$.result.ok[1]"
        );
        assert_eq!(contribution["items"][1]["contract"]["result"], "mismatch");
        assert_eq!(contribution["items"][1]["evidence"][0]["value"], "[1,2]");
        assert_eq!(
            contribution["data"],
            json!({"tool:calc":{"ata":{"workspace":"not-authoritative"}}})
        );
    }
    let contribution = fixture
        .context(json!({"mode":"refine", "base":command("base"), "append":"missing/../context.md", "slots":{"hint":1}}))
        .unwrap()
        .unwrap();
    assert_eq!(contribution["text"][0]["body"], "base");
    assert_eq!(contribution["text"][1]["body"], "bound text\n");
    let Err(err) = fixture.load(Some(json!({
        "mode":"refine", "base":command("base"), "append":"unbound.md"
    }))) else {
        panic!("accepted an unbound append path");
    };
    assert!(err.message.contains("no file binding"));
}

#[test]
fn context_rejects_failed_stages_and_forged_authority() {
    let fixture = Fixture::new();
    let command = json!(["python3", "context.py", "base"]);
    let refine =
        json!({"mode":"refine", "base":command, "command":["python3", "context.py", "refine"]});
    for (payload, error) in [
        (
            json!({"error":{"code":"blocked", "message":"no reply"}}),
            "blocked",
        ),
        (
            json!({"ok":{"items":[{"severity":"info", "category":"note", "message":"forged", "source":"ata"}]}}),
            "unexpected member",
        ),
        (
            json!({"ok":{"items":[{"severity":"info", "category":"ata/note", "message":"forged"}]}}),
            "invalid severity or category",
        ),
        (
            json!({"ok":{"items":[{"severity":"info", "category":"note", "message":"location", "location":{"file":"../outside"}}]}}),
            "invalid portable reply path",
        ),
    ] {
        fixture.write("reply.json", payload.to_string());
        fixture.write(
            "context.py",
            r#"
import pathlib, sys
sys.stdin.read()
if sys.argv[1] == 'refine':
    pathlib.Path('refined').touch()
    print('{"ok": {}}')
else:
    print(pathlib.Path('reply.json').read_text(encoding='utf-8'))
"#,
        );
        let err = fixture.context(refine.clone()).unwrap_err();
        assert!(err.message.contains(error), "{err:?}");
        assert!(!fixture.0.path().join("refined").exists());
    }
    fixture.write("context.py", "import sys\nsys.stdin.read()\nsys.exit(2)\n");
    let err = fixture
        .context(json!({"mode":"own", "command":command}))
        .unwrap_err();
    assert!(err.message.contains("exited"));
}

#[test]
fn context_limits_canonical_bytes_before_refinement_and_after_append() {
    let fixture = Fixture::new();
    fixture.write(
        "context.py",
        r#"
import json, sys
sys.stdin.read()
# Deliberate whitespace: only the canonical payload counts toward the 64 KiB limit.
print(json.dumps({'ok': {'text': ['x' * int(sys.argv[1])]}}, indent=2))
"#,
    );
    let overhead = r#"{"text":[""]}"#.len();
    let command = |len: usize| json!(["python3", "context.py", len.to_string()]);
    let limit = MAX_CONTEXT_BYTES - overhead;
    let own = |len| json!({"mode":"own", "command":command(len)});
    let contribution = fixture.context(own(limit)).unwrap().unwrap();
    assert_eq!(
        contribution["text"][0]["body"].as_str().unwrap().len(),
        limit
    );
    let from_context = |err: ata_types::sides::SideError| {
        assert!(
            err.message
                .contains("canonical contribution exceeds 65536 bytes"),
            "{err:?}"
        );
    };
    from_context(fixture.context(own(limit + 1)).unwrap_err());
    from_context(
        fixture
            .context(json!({
                "mode":"refine", "base":command(limit + 1), "command":command(1),
            }))
            .unwrap_err(),
    );
    fixture.write("context.md", "x");
    let append = json!({"mode":"refine", "base":command(limit), "append":"context.md"});
    from_context(fixture.context(append.clone()).unwrap_err());
    fixture.write("context.md", [0xff]);
    let err = fixture.context(append).unwrap_err();
    assert!(err.message.contains("must be UTF-8"));
}

#[test]
fn context_rejects_malformed_observation_locations_and_advisory_evidence() {
    let fixture = Fixture::new();
    fixture.write(
        "context.py",
        "import pathlib, sys\nsys.stdin.read()\nprint(pathlib.Path('reply.json').read_text())\n",
    );
    let own = json!({"mode":"own", "command":["python3", "context.py"]});
    for (field, value, error) in [
        (
            "location",
            json!({"scenario_id":"s1", "point":"first", "path":"$.result.ok"}),
            "must start",
        ),
        (
            "location",
            json!({"scenario_id":"s1", "point":"second", "path":"first:$"}),
            "must match",
        ),
        (
            "location",
            json!({"scenario_id":"s1", "path":"first:$"}),
            "must match",
        ),
        (
            "location",
            json!({"point":"first", "path":"first:$"}),
            "requires a scenario",
        ),
        (
            "location",
            json!({"scenario_id":"s1", "point":"first", "path":"first:$.result.ok[01]"}),
            "path",
        ),
        (
            "contract",
            json!({"category":"preserve", "result":"verified"}),
            "invalid contract result",
        ),
        (
            "contract",
            json!({"category":"preserve", "result":"mismatch", "authority":"ata"}),
            "unexpected member",
        ),
        (
            "evidence",
            json!([{"kind":"private", "value":"null"}]),
            "invalid evidence kind",
        ),
        (
            "evidence",
            json!([{"kind":"target", "value":"[1, 2]"}]),
            "canonical JSON",
        ),
        (
            "evidence",
            json!([{"kind":"target", "value":{"x":1}}]),
            "must be a nonempty string",
        ),
    ] {
        let mut item = json!({"severity":"info", "category":"note", "message":"hint"});
        item[field] = value;
        fixture.write("reply.json", json!({"ok":{"items":[item]}}).to_string());
        let err = fixture.context(own.clone()).unwrap_err();
        assert!(err.message.contains(error), "{err:?}");
    }
}

#[test]
fn context_checks_bound_append_content_before_starting_base() {
    let fixture = Fixture::new();
    fixture.write(
        "context.py",
        "import pathlib, sys\nsys.stdin.read()\npathlib.Path('started').touch()\nprint('{\"ok\":{}}')\n",
    );
    let append = json!({
        "mode":"refine", "base":["python3", "context.py"], "append":"context.md",
    });
    let check = |error| {
        let err = fixture.context(append.clone()).unwrap_err();
        assert!(err.message.contains(error), "{err:?}");
        assert!(!fixture.0.path().join("started").exists());
    };
    check("missing or not a regular file");
    fixture.write("context.md", [0xff]);
    check("must be UTF-8");
    fixture.write("context.md", vec![b'x'; MAX_CONTEXT_BYTES + 1]);
    check("append file exceeds 65536 bytes");
    fixture.write("context.md", vec![b'\n'; MAX_CONTEXT_BYTES / 2]);
    check("canonical append contribution exceeds 65536 bytes");
}
