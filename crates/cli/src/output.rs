//! Human-readable and canonical-JSON rendering of kernel responses for the CLI.

use std::{
    borrow::Cow,
    io::{self, Write},
};

use ata_runtime::SourceDefaults;
use ata_types::{
    api::{ApiError, ProposalResponse, ProposeResponse},
    compare::{ComparisonInForce, ComparisonSource},
    contract::CompareSettings,
    decisions::DecisionMode,
    independence::IndependenceFacts,
    json::{canonical_json, serde_json::Value},
    policy::{ToolCheckerSpec, ToolPolicyDefaults},
    state::{Action, Proposal},
};

use crate::io_failure;

/// What to do after approving a proposal. A removal takes effect with the approval itself.
pub(crate) fn approved_next_hint(proposal: &Proposal) -> String {
    match proposal.action {
        Action::ReRecord => format!("ata start --again --part {}", proposal.unit),
        Action::RemoveInputs | Action::SetContract | Action::SetPolicy => {
            format!("ata --final {}", proposal.unit)
        }
    }
}

/// `text` with every character escaped that a person cannot see or cannot tell from a space,
/// or that changes the direction of the text, so that it cannot hide or imitate anything.
pub(crate) fn printable(text: &str) -> Cow<'_, str> {
    // Default-ignorable and format characters, blank signs, private use and noncharacters.
    let hides = |c: char| {
        c.is_control()
            || c.is_whitespace() && c != ' '
            || matches!(c,
                '\u{ad}' | '\u{34f}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}'
                | '\u{890}'..='\u{891}' | '\u{8e2}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{e000}'..='\u{f8ff}'
                | '\u{fdd0}'..='\u{fdef}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}'
                | '\u{fff0}'..='\u{fffb}' | '\u{fffe}'..='\u{ffff}' | '\u{110bd}' | '\u{110cd}'
                | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d159}'
                | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}' | '\u{f0000}'..='\u{10ffff}')
    };
    if !text.contains(hides) {
        return Cow::Borrowed(text);
    }
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if hides(c) {
            escaped.extend(c.escape_default());
        } else {
            escaped.push(c);
        }
    }
    Cow::Owned(escaped)
}

pub(crate) const fn mode_name(mode: DecisionMode) -> &'static str {
    match mode {
        DecisionMode::Ask => "ask",
        DecisionMode::Auto => "auto",
        DecisionMode::Skip => "skip",
    }
}

/// What a mode covers, in one sentence.
pub(crate) const fn mode_meaning(mode: DecisionMode) -> &'static str {
    match mode {
        DecisionMode::Ask => "Every proposal waits for you.",
        DecisionMode::Auto => {
            "Contract proposals take effect without you; removed inputs, gate policies and new recordings still wait."
        }
        DecisionMode::Skip => {
            "Every proposal takes effect without you, also removed inputs, gate policies and new recordings."
        }
    }
}

const fn action_name(action: Action) -> &'static str {
    match action {
        Action::ReRecord => "re-record",
        Action::RemoveInputs => "remove-inputs",
        Action::SetContract => "set-contract",
        Action::SetPolicy => "set-policy",
    }
}

/// A new proposal, and whether a decision mode already put it into effect.
pub(crate) fn write_proposed(out: &mut impl Write, response: &ProposeResponse) -> io::Result<()> {
    let proposal = &response.proposal;
    show_proposal(out, proposal)?;
    if let Some(mode) = response
        .decision
        .as_ref()
        .and_then(|decision| decision.mode)
    {
        writeln!(
            out,
            "It took effect at once under decision mode {}, without the user.",
            mode_name(mode)
        )?;
        return writeln!(out, "Next: ata --final {}", proposal.unit);
    }
    if let Some(rejected) = &response.rejected_before {
        writeln!(
            out,
            "It waits because you rejected {rejected} in this unit."
        )?;
    }
    writeln!(
        out,
        "It waits and changes nothing until it is approved. No work stops for it."
    )?;
    writeln!(
        out,
        "Next: go on with your work; at the end the user can decide it with ata decide"
    )
}

/// A proposal with its review, as the user reads it before deciding.
pub(crate) fn write_review(out: &mut impl Write, reviewed: &ProposalResponse) -> io::Result<()> {
    show_proposal(out, &reviewed.proposal)?;
    for line in &reviewed.review {
        writeln!(out, "  {}", printable(line))?;
    }
    Ok(())
}

pub(crate) fn describe_settings(settings: CompareSettings) -> String {
    if settings.is_exact() {
        "exact (key_order=true, messages=true, error_native=true)".into()
    } else {
        format!(
            "key_order={}, messages={}, error_native={}",
            settings.key_order, settings.messages, settings.error_native
        )
    }
}

pub(crate) fn format_comparison_in_force(
    comparison_in_force: Option<ComparisonInForce>,
    contract_digest: Option<&str>,
    errors_checked_by_kind_only: u64,
) -> String {
    let base = match comparison_in_force {
        Some(ComparisonInForce {
            settings,
            source: ComparisonSource::Default,
        }) => format!("default {}", describe_settings(settings)),
        Some(ComparisonInForce {
            settings,
            source: ComparisonSource::Tool,
        }) => format!("tool combination: {}", describe_settings(settings)),
        Some(ComparisonInForce {
            settings,
            source: ComparisonSource::Contract,
        }) => match contract_digest {
            Some(digest) => format!("unit contract {digest}: {}", describe_settings(settings)),
            None => format!("unit contract: {}", describe_settings(settings)),
        },
        None => match contract_digest {
            Some(digest) => format!("unit contract {digest}"),
            None => format!("default {}", describe_settings(CompareSettings::default())),
        },
    };
    let kind_only =
        comparison_in_force.is_some_and(|c| !c.settings.messages && !c.settings.error_native);
    if errors_checked_by_kind_only > 0 || kind_only {
        let noun = if errors_checked_by_kind_only == 1 {
            "error"
        } else {
            "errors"
        };
        format!("{base}, {errors_checked_by_kind_only} {noun} checked by kind only")
    } else {
        base
    }
}

pub(crate) fn write_policy_defaults(
    out: &mut impl Write,
    prefix: &str,
    policy: &ToolPolicyDefaults,
) -> io::Result<()> {
    if let Some(hidden) = policy.hidden_count {
        writeln!(out, "{prefix}hidden_count: {hidden}")?;
    }
    if let Some(sealed) = policy.sealed {
        let mut parts = Vec::new();
        if let Some(batch) = sealed.batch_size {
            parts.push(format!("batch_size={batch}"));
        }
        if let Some(strict_batch) = sealed.strict_batch_size {
            parts.push(format!("strict_batch_size={strict_batch}"));
        }
        if !parts.is_empty() {
            writeln!(out, "{prefix}sealed: {}", parts.join(", "))?;
        }
    }
    if let Some(cs) = &policy.copy_scan {
        if cs.enabled == Some(false) {
            writeln!(out, "{prefix}copy_scan: disabled (tool default)")?;
        }
        if let Some(ignore) = &cs.ignore
            && !ignore.is_empty()
        {
            writeln!(out, "{prefix}copy_scan.ignore: {}", ignore.join(", "))?;
        }
    }
    Ok(())
}

pub(crate) fn write_init(
    out: &mut impl Write,
    workspace: &str,
    accepted_sources: &[SourceDefaults],
    checkers: &[ToolCheckerSpec],
    snapshot_digest: Option<&str>,
    target: &str,
) -> io::Result<()> {
    writeln!(out, "Initialized migration into {workspace:?}")?;
    match snapshot_digest {
        Some(digest) => writeln!(out, "Tool snapshot: pinned ({digest})")?,
        None => writeln!(
            out,
            "Tool snapshot: unpinned (--no-snapshot); the tool files can change without notice"
        )?,
    }
    for entry in accepted_sources {
        let source = &entry.source;
        match entry.compare {
            Some(settings) => writeln!(
                out,
                "Comparison ({source} -> {target}, tool combination): {}",
                describe_settings(settings)
            )?,
            None => writeln!(
                out,
                "Comparison ({source} -> {target}, default): {}",
                describe_settings(CompareSettings::default())
            )?,
        }
        for rule in &entry.may_differ {
            writeln!(
                out,
                "  may-differ ({source} -> {target}): {} ({})",
                rule.id,
                rule.path.render()
            )?;
        }
        if let Some(policy) = &entry.policy {
            write_policy_defaults(out, &format!("  policy ({source} -> {target}): "), policy)?;
        }
    }
    for checker in checkers {
        let mode_label = if checker.optional {
            "optional (--strict)"
        } else {
            "default"
        };
        writeln!(
            out,
            "Checker: {} (kind={}, {}, {mode_label})",
            checker.name, checker.kind, checker.identity.digest
        )?;
    }
    writeln!(
        out,
        "To override defaults for a unit, submit a contract or policy with `ata propose` and approve it with `ata decide`."
    )
}

/// The independence checks of a final check, one per line, with what none of them covers.
/// `show` makes text from the report safe to print.
pub(crate) fn write_checks(
    out: &mut impl Write,
    facts: &IndependenceFacts,
    tool_snapshotted: bool,
    indent: &str,
    show: impl Fn(&str) -> String,
) -> io::Result<()> {
    writeln!(out, "{indent}independence checks:")?;
    for check in &facts.checks {
        writeln!(
            out,
            "{indent}  {}: {} ({})",
            check.check.as_str().replace('-', " "),
            check.status.as_str(),
            show(&check.reason)
        )?;
        for item in &check.evidence {
            writeln!(out, "{indent}    {}", show(item))?;
        }
    }
    writeln!(out, "{indent}  {}", facts.not_checked)?;
    if !tool_snapshotted {
        writeln!(
            out,
            "{indent}  The tool is not pinned by a snapshot, so its files can change between runs."
        )?;
    }
    Ok(())
}

pub(crate) struct Output {
    pub(crate) json: bool,
}

impl Output {
    /// Print one answer, as canonical JSON or as text for a person.
    pub(crate) fn emit(
        &self,
        wire: impl FnOnce() -> Value,
        human: impl FnOnce(&mut Vec<u8>) -> io::Result<()>,
    ) -> Result<(), ApiError> {
        let mut answer = Vec::new();
        if self.json {
            writeln!(answer, "{}", canonical(wire()))
        } else {
            human(&mut answer)
        }
        .map_err(io_failure)?;
        print(&answer)
    }
}

/// Write a whole answer to stdout. A reader such as `head` that has seen enough is no failure.
pub(crate) fn print(answer: &[u8]) -> Result<(), ApiError> {
    let mut out = io::stdout().lock();
    match out.write_all(answer).and_then(|()| out.flush()) {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        written => written.map_err(io_failure),
    }
}

pub(crate) fn canonical(value: Value) -> String {
    canonical_json(&value).expect("kernel responses contain valid JSON numbers")
}

pub(crate) fn show_proposal(out: &mut impl Write, proposal: &Proposal) -> io::Result<()> {
    writeln!(
        out,
        "Proposal {}: {} for {:?}",
        proposal.id,
        action_name(proposal.action),
        proposal.unit
    )?;
    writeln!(out, "  proposed: {}", proposal.at)?;
    if let Some(candidate) = &proposal.candidate_digest {
        writeln!(out, "  candidate baseline: {candidate}")?;
    }
    if let Some(replaces) = &proposal.replaces {
        match replaces {
            Some(seq) => writeln!(out, "  replaces record event {seq}")?,
            None => writeln!(out, "  replaces no trusted record")?,
        }
    }
    for id in proposal.scenario_ids.iter().flatten() {
        writeln!(out, "  removes input: {}", printable(id))?;
    }
    if let Some(root) = proposal.root {
        writeln!(out, "  baseline root: record event {root}")?;
    }
    if let Some(contract) = &proposal.contract_digest {
        writeln!(out, "  contract: {contract}")?;
    }
    if let Some(prior) = &proposal.prior_contract_digest {
        writeln!(
            out,
            "  prior contract: {}",
            prior.as_deref().unwrap_or("none")
        )?;
    }
    if let Some(policy) = &proposal.policy_digest {
        writeln!(out, "  policy: {policy}")?;
    }
    if let Some(prior) = &proposal.prior_policy_digest {
        writeln!(
            out,
            "  prior policy: {}",
            prior.as_deref().unwrap_or("none")
        )?;
    }
    writeln!(out, "  reason: {:?}", proposal.reason)
}

#[cfg(test)]
mod tests {
    use ata_types::state::Decision;

    use super::*;

    #[test]
    fn init_output_describes_default_and_tool_comparison() {
        let mut buf = Vec::new();
        write_init(
            &mut buf,
            "migrated",
            &[SourceDefaults {
                source: "python".into(),
                compare: None,
                may_differ: Vec::new(),
                policy: None,
            }],
            &[],
            Some("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            "rust",
        )
        .unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(
            text.contains("Initialized migration into \"migrated\""),
            "{text}"
        );
        assert!(text.contains("Tool snapshot: pinned"), "{text}");
        assert!(text.contains("python -> rust, default"), "{text}");
        assert!(text.contains("exact"), "{text}");
        assert!(text.contains("ata propose"), "{text}");
        assert!(text.contains("ata decide"), "{text}");

        let mut buf = Vec::new();
        write_init(
            &mut buf,
            "migrated",
            &[SourceDefaults {
                source: "python".into(),
                compare: Some(CompareSettings {
                    key_order: true,
                    messages: false,
                    error_native: false,
                }),
                may_differ: Vec::new(),
                policy: None,
            }],
            &[],
            None,
            "rust",
        )
        .unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("Tool snapshot: unpinned"), "{text}");
        assert!(text.contains("python -> rust, tool combination"), "{text}");
        assert!(
            text.contains("key_order=true, messages=false, error_native=false"),
            "{text}"
        );
    }

    #[test]
    fn a_comparison_in_force_names_its_source_and_errors_checked_by_kind_only() {
        let kind_only = CompareSettings {
            key_order: true,
            messages: false,
            error_native: false,
        };
        let from = |source| ComparisonInForce {
            settings: kind_only,
            source,
        };
        assert_eq!(
            format_comparison_in_force(Some(ComparisonInForce::default()), None, 0),
            "default exact (key_order=true, messages=true, error_native=true)"
        );
        assert_eq!(
            format_comparison_in_force(Some(from(ComparisonSource::Contract)), Some("sha256:a"), 2),
            "unit contract sha256:a: key_order=true, messages=false, error_native=false, 2 errors checked by kind only"
        );
        assert_eq!(
            format_comparison_in_force(Some(from(ComparisonSource::Tool)), None, 1),
            "tool combination: key_order=true, messages=false, error_native=false, 1 error checked by kind only"
        );
    }

    fn text(write: impl FnOnce(&mut Vec<u8>) -> io::Result<()>) -> String {
        let mut out = Vec::new();
        write(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn removal_proposal_output_and_approved_next_hints() {
        let removal = Proposal {
            id: "p-4".into(),
            at: "2026-12-25T00:00:00Z".into(),
            unit: "calc".into(),
            action: Action::RemoveInputs,
            candidate_digest: None,
            replaces: None,
            scenario_ids: Some(vec!["sha256:a".into(), "sha256:b".into()]),
            root: Some(3),
            contract_digest: None,
            prior_contract_digest: None,
            policy_digest: None,
            prior_policy_digest: None,
            reason: "wrong inputs".into(),
        };
        let mut response = ProposeResponse {
            rejected_before: None,
            proposal: removal,
            decision: None,
        };
        let shown = text(|out| write_proposed(out, &response));
        for part in [
            "Proposal p-4: remove-inputs for \"calc\"\n",
            "  removes input: sha256:a\n  removes input: sha256:b\n",
            "  reason: \"wrong inputs\"\n",
            "at the end the user can decide it with ata decide\n",
        ] {
            assert!(shown.contains(part), "{shown}");
        }
        assert_eq!(approved_next_hint(&response.proposal), "ata --final calc");
        let mut re_record = response.proposal.clone();
        re_record.action = Action::ReRecord;
        assert_eq!(
            approved_next_hint(&re_record),
            "ata start --again --part calc"
        );

        response.decision = Some(Decision {
            proposal: "p-4".into(),
            proposal_digest: response.proposal.digest(),
            at: "2026-12-25T00:00:00Z".into(),
            mode: Some(DecisionMode::Skip),
        });
        let shown = text(|out| write_proposed(out, &response));
        assert!(
            shown.contains("took effect at once under decision mode skip"),
            "{shown}"
        );
        assert!(shown.contains("Next: ata --final calc\n"), "{shown}");
        assert!(!shown.contains("ata decide"), "{shown}");
    }

    #[test]
    fn what_cannot_be_seen_is_escaped_and_letters_stay() {
        for hidden in [
            '\u{ad}',
            '\u{34f}',
            '\u{61c}',
            '\u{a0}',
            '\u{115f}',
            '\u{180e}',
            '\u{2003}',
            '\u{2028}',
            '\u{202e}',
            '\u{2060}',
            '\u{2064}',
            '\u{2800}',
            '\u{3000}',
            '\u{3164}',
            '\u{fe0f}',
            '\u{ffa0}',
            '\u{e000}',
            '\u{1d173}',
            '\u{e0041}',
        ] {
            let text = format!("ol{hidden}d");
            assert_eq!(printable(&text), format!("ol{}d", hidden.escape_unicode()));
        }
        let visible = "eski kod/ğüş çalışır: Ω ж 中 한 ا क्षि e\u{301} 🙂";
        assert_eq!(printable(visible), visible);
    }
}
