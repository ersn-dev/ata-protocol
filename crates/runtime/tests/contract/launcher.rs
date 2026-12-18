//! Agent invocation contract: canonical invoke requests, launcher reply parsing, and the
//! `AGENT_RULES` mirror in `docs/agents.md`.

use std::collections::BTreeMap;

use ata_runtime::launcher::{
    AGENT_RULES, AgentTask, InvocationResult, McpLaunch, invoke_request, parse_invoke_reply,
};

#[test]
fn invoke_request_builds_canonical_json_and_instruction_digest() {
    let mcp = McpLaunch {
        command: vec!["/fixture/ata-mcp".into(), "--stdio".into()],
        env: BTreeMap::from([(
            "ATA_CONTEXT_DELIVERY_LOG".into(),
            "/fixture/delivery".into(),
        )]),
    };
    let request = invoke_request(
        AgentTask {
            unit: "inc".into(),
            workspace: "relative migrated".into(),
        },
        mcp,
        std::num::NonZeroU32::MIN,
    )
    .unwrap();
    let instruction = format!(
        "You are migrating unit inc; the target workspace is relative migrated.\n\n{AGENT_RULES}"
    );
    let expected = format!(
        r#"{{"deadline_seconds":1,"instruction":{},"mcp":{{"command":["/fixture/ata-mcp","--stdio"],"cwd":".","env":{{"ATA_CONTEXT_DELIVERY_LOG":"/fixture/delivery"}}}},"schema":"urn:ata-protocol:schema:agent-invoke:0","unit":"inc","workspace":"relative migrated"}}"#,
        ata_types::json::canonical_json(&instruction.as_str().into()).unwrap()
    );
    assert_eq!(request.json, expected);
    assert_eq!(
        request.instruction_digest,
        ata_types::json::digest(&instruction)
    );
}

#[test]
fn agents_doc_repeats_agent_rules_verbatim() {
    let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/agents.md"))
        .unwrap();
    assert!(
        doc.contains(AGENT_RULES),
        "docs/agents.md must contain AGENT_RULES verbatim"
    );
}

#[test]
fn parse_invoke_reply_accepts_finished_and_failed_and_rejects_malformed() {
    let finished = br#"{"schema":"urn:ata-protocol:schema:agent-invoke-result:0","outcome":"finished","agent":{"cli":"fixture","cli_version":"1","model":"test"},"transcript":"tr.log"}"#;
    let Some(InvocationResult::Finished(provenance)) = parse_invoke_reply(finished.to_vec()) else {
        panic!("expected finished reply");
    };
    assert_eq!(provenance.agent.cli, "fixture");
    assert_eq!(provenance.agent.cli_version, "1");
    assert_eq!(provenance.agent.model, "test");
    assert_eq!(provenance.transcript, "tr.log");

    let failed = br#"{"schema":"urn:ata-protocol:schema:agent-invoke-result:0","outcome":"failed","agent":{"cli":"fixture","cli_version":"2","model":"m"},"transcript":"fail.log"}"#;
    let Some(InvocationResult::Failed(provenance)) = parse_invoke_reply(failed.to_vec()) else {
        panic!("expected failed reply");
    };
    assert_eq!(provenance.agent.cli, "fixture");
    assert_eq!(provenance.agent.cli_version, "2");
    assert_eq!(provenance.agent.model, "m");
    assert_eq!(provenance.transcript, "fail.log");

    let valid_str = std::str::from_utf8(finished).unwrap();
    let malformed: Vec<Vec<u8>> = vec![
        vec![0xff],
        Vec::new(),
        b"[]".to_vec(),
        format!("{valid_str}{valid_str}").into_bytes(),
        valid_str
            .replace("invoke-result:0", "invoke-result:1")
            .into_bytes(),
        valid_str
            .replace(r#""outcome":"finished""#, r#""outcome":"timeout""#)
            .into_bytes(),
        valid_str
            .replace(
                r#""transcript":"tr.log""#,
                r#""transcript":"tr.log","extra":1"#,
            )
            .into_bytes(),
        valid_str
            .replace(r#""model":"test""#, r#""model":"test","extra":"x""#)
            .into_bytes(),
        valid_str
            .replace(
                r#""agent":{"cli":"fixture","cli_version":"1","model":"test"}"#,
                r#""agent":"fixture""#,
            )
            .into_bytes(),
        valid_str
            .replace(r#""model":"test""#, r#""model":"first","model":"test""#)
            .into_bytes(),
        valid_str.replace("tr.log", "").into_bytes(),
        valid_str.replace("tr.log", "   ").into_bytes(),
        valid_str.replace("tr.log", "tr\\u0000.log").into_bytes(),
        valid_str
            .replace(r#""cli":"fixture""#, r#""cli":123"#)
            .into_bytes(),
    ];
    for case in malformed {
        assert!(
            parse_invoke_reply(case.clone()).is_none(),
            "expected None for {:?}",
            String::from_utf8_lossy(&case)
        );
    }
}
