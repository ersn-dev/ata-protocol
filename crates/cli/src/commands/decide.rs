//! The prompts of `ata decide`: the short view of a proposal, one decision, the walk through the
//! waiting ones, and the change of the decision mode. They read and write through what the caller
//! passes in.

use std::{
    borrow::Cow,
    collections::BTreeSet,
    io::{self, BufRead, Write},
};

use ata_runtime::{
    Runtime,
    example::{CoveredDifferences, CoveredExample, SeenBy},
    final_report::ValuePreview,
    inputs::InputBody,
};
use ata_types::{
    api::{
        ApiError, DecideRequest, DecideResponse, ErrorCode, ProposalRequest, ProposalResponse,
        SetModeRequest, SetModeResponse, UserDecisionApi,
    },
    decisions::{DecisionMode, UndecidedProposal},
    json::{parse_strict, serde_json::Value},
    state::{Action, Proposal},
};

use crate::{
    commands::diff::describe,
    invalid_request, io_failure,
    output::{mode_meaning, mode_name, printable, write_review},
};

/// How many inputs a short view lists, and how long one of their values may be.
const SHOWN_INPUTS: usize = 5;
const SHOWN_CHARS: usize = 200;
/// How many lines of one output an example shows.
const SHOWN_LINES: usize = 5;

/// A proposal as the prompts show it: the full review, and what the status says about it while
/// it waits.
struct Card {
    reviewed: ProposalResponse,
    entry: Option<UndecidedProposal>,
    /// Waiting proposals that approving this one drops, in the walk only.
    older: Vec<String>,
    /// What the latest check saw of the differences that a contract proposal would accept.
    covered: Option<CoveredDifferences>,
}

/// What the user chose for one proposal of the walk.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Approve,
    Reject,
    Leave,
}

/// One decision of the walk.
pub(crate) struct Walked {
    pub(crate) approved: bool,
    pub(crate) proposal: Proposal,
    pub(crate) response: DecideResponse,
}

/// Record one approval or rejection after the user typed the proposal id.
pub(crate) fn one(
    runtime: &mut Runtime,
    proposal: String,
    approve: bool,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
) -> Result<(DecideResponse, Proposal), ApiError> {
    let entry = runtime
        .waiting_proposals()?
        .into_iter()
        .find(|entry| entry.proposal == proposal);
    let covered = runtime.covered_differences(&proposal)?;
    let reviewed = runtime.api().proposal(ProposalRequest { proposal })?;
    let card = Card {
        reviewed,
        entry,
        older: Vec::new(),
        covered,
    };
    confirm_one(input, prompt, &card, approve)?;
    decide(runtime.api(), card, approve)
}

fn decide(
    api: &mut dyn UserDecisionApi,
    card: Card,
    approve: bool,
) -> Result<(DecideResponse, Proposal), ApiError> {
    let response = api.decide(DecideRequest {
        proposal: card.reviewed.proposal.id.clone(),
        proposal_digest: card.reviewed.proposal_digest,
        approve,
    })?;
    Ok((response, card.reviewed.proposal))
}

/// Show each waiting proposal and record what the user chooses.
pub(crate) fn walk(
    runtime: &mut Runtime,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
) -> Result<Vec<Walked>, ApiError> {
    let mut seen = BTreeSet::new();
    let mut decided = Vec::new();
    // Read again after each decision: an approval can make another proposal stale.
    let mut waiting = runtime.waiting_proposals()?;
    loop {
        let mut unseen = waiting
            .iter()
            .filter(|entry| !seen.contains(&entry.proposal));
        let Some(first) = unseen.next() else {
            break;
        };
        let total = seen.len() + 1 + unseen.clone().count();
        let mut card = read_card(runtime, first)?;
        // Of several for the same state the newest comes first; the log order is the age.
        let action = first.action;
        if action != Action::RemoveInputs {
            for entry in unseen.filter(|entry| entry.action == action) {
                let mut other = read_card(runtime, entry)?;
                if same_state(&card.reviewed.proposal, &other.reviewed.proposal) {
                    other.older = std::mem::take(&mut card.older);
                    other.older.push(card.reviewed.proposal.id);
                    card = other;
                }
            }
        }
        let id = card.reviewed.proposal.id.clone();
        seen.insert(id.clone());
        card.covered = runtime.covered_differences(&id)?;
        let approve = match ask(input, prompt, &card, (seen.len(), total)).map_err(io_failure)? {
            None => break,
            Some(Choice::Leave) => continue,
            Some(choice) => choice == Choice::Approve,
        };
        match decide(runtime.api(), card, approve) {
            Ok((response, proposal)) => {
                decided.push(Walked {
                    approved: approve,
                    proposal,
                    response,
                });
                let after = runtime.waiting_proposals()?;
                if approve {
                    write_stale(prompt, &id, &waiting, &after).map_err(io_failure)?;
                }
                waiting = after;
            }
            Err(error) if error.code == ErrorCode::ProposalChanged => {
                writeln!(prompt, "{}", error.message.escape_debug()).map_err(io_failure)?;
                waiting = runtime.waiting_proposals()?;
            }
            Err(error) => return Err(error),
        }
    }
    if seen.is_empty() {
        writeln!(prompt, "No proposal waits for a decision.").map_err(io_failure)?;
    }
    Ok(decided)
}

fn read_card(runtime: &mut Runtime, entry: &UndecidedProposal) -> Result<Card, ApiError> {
    let proposal = entry.proposal.clone();
    Ok(Card {
        reviewed: runtime.api().proposal(ProposalRequest { proposal })?,
        entry: Some(entry.clone()),
        older: Vec::new(),
        covered: None,
    })
}

/// Whether two proposals ask for the same kind of change of the same state, so that approving
/// one drops the other. Removals never compete.
fn same_state(a: &Proposal, b: &Proposal) -> bool {
    a.unit == b.unit
        && a.action == b.action
        && a.action != Action::RemoveInputs
        && a.prior_contract_digest == b.prior_contract_digest
        && a.prior_policy_digest == b.prior_policy_digest
        && a.replaces == b.replaces
}

/// Name what waited before the approval of `approved` and no longer does.
fn write_stale(
    out: &mut impl Write,
    approved: &str,
    before: &[UndecidedProposal],
    after: &[UndecidedProposal],
) -> io::Result<()> {
    for entry in before {
        let id = &entry.proposal;
        if id != approved && !after.iter().any(|kept| kept.proposal == *id) {
            writeln!(out, "{id} became stale and no longer waits.")?;
        }
    }
    Ok(())
}

/// The line the user typed, without its end; `details` shows the full reviews and asks again.
/// `None` when the input ended.
fn answer<'a>(
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    question: std::fmt::Arguments<'_>,
    cards: impl Iterator<Item = &'a Card> + Clone,
) -> io::Result<Option<String>> {
    loop {
        write!(prompt, "{question}")?;
        prompt.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        line.truncate(line.trim_end_matches(['\r', '\n']).len());
        if line != "details" {
            return Ok(Some(line));
        }
        for card in cards.clone() {
            writeln!(prompt)?;
            write_review(prompt, &card.reviewed)?;
        }
    }
}

/// `None` when the input ended. Only an empty line leaves the proposal waiting; anything else
/// that decides nothing is asked again.
fn ask(
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    card: &Card,
    position: (usize, usize),
) -> io::Result<Option<Choice>> {
    writeln!(prompt)?;
    write_short(prompt, card, Some(position))?;
    loop {
        let line = answer(
            input,
            prompt,
            format_args!(
                "Type approve or reject, details for everything, or press Enter to decide later: "
            ),
            std::iter::once(card),
        )?;
        let Some(line) = line else {
            return Ok(None);
        };
        match line.as_str() {
            "approve" => return Ok(Some(Choice::Approve)),
            "reject" => return Ok(Some(Choice::Reject)),
            "" => return Ok(Some(Choice::Leave)),
            _ => writeln!(prompt, "{line:?} is not an answer.")?,
        }
    }
}

fn confirm_one(
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    card: &Card,
    approve: bool,
) -> Result<(), ApiError> {
    let id = &card.reviewed.proposal.id;
    let action = if approve { "approve" } else { "reject" };
    let line = write_short(prompt, card, None)
        .and_then(|()| {
            answer(
                input,
                prompt,
                format_args!("Type {id} to {action}, or details for everything: "),
                std::iter::once(card),
            )
        })
        .map_err(io_failure)?;
    if line.as_ref() != Some(id) {
        return Err(invalid_request(
            "proposal id did not match; no decision recorded",
        ));
    }
    Ok(())
}

/// Text of a review line without digests, which tell a person nothing. Preserves any
/// `expecting <canonical_json>` value verbatim.
fn without_digests(line: &str) -> Cow<'_, str> {
    if let Some((before, after)) = line.split_once(" expecting ") {
        return match without_digests(before) {
            Cow::Borrowed(_) => Cow::Borrowed(line),
            Cow::Owned(prefix) => Cow::Owned(format!("{prefix} expecting {after}")),
        };
    }
    if !line.contains("sha256:") {
        return Cow::Borrowed(line);
    }
    let mut parts = line.split("sha256:");
    let mut text = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        if text.ends_with("input ") {
            text.truncate(text.len() - "input ".len());
        }
        text.push_str("one input");
        text.push_str(part.trim_start_matches(|c: char| c.is_ascii_hexdigit()));
    }
    Cow::Owned(text)
}

fn cut(text: &str) -> Cow<'_, str> {
    match text.char_indices().nth(SHOWN_CHARS) {
        Some((end, _)) => Cow::Owned(format!("{}...", &text[..end])),
        None => Cow::Borrowed(text),
    }
}

/// The step inputs of a `removed input` review line, or its whole text when it has none.
fn input_of(body: &str) -> String {
    let inputs = parse_strict(body).ok().and_then(|body| {
        let steps = body.get("steps")?.as_array()?;
        let inputs: Vec<_> = steps
            .iter()
            .filter_map(|step| step.get("input").map(Value::to_string))
            .collect();
        (!inputs.is_empty()).then(|| inputs.join(", then "))
    });
    inputs.unwrap_or_else(|| body.to_owned())
}

/// The inputs a removal takes out, with their recorded results.
fn write_removed(out: &mut impl Write, review: &[String]) -> io::Result<()> {
    let mut inputs = 0;
    for line in review {
        if let Some(rest) = line.strip_prefix("removed input ") {
            inputs += 1;
            if inputs <= SHOWN_INPUTS {
                let body = rest.split_once(": ").map_or(rest, |(_, body)| body);
                writeln!(out, "  Input: {}", printable(&cut(&input_of(body))))?;
            }
        } else if inputs <= SHOWN_INPUTS
            && let Some((_, result)) = line
                .strip_prefix("  recorded result at ")
                .and_then(|rest| rest.split_once(": "))
        {
            writeln!(out, "    recorded result: {}", printable(&cut(result)))?;
        }
    }
    if inputs > SHOWN_INPUTS {
        writeln!(out, "  and {} more inputs", inputs - SHOWN_INPUTS)?;
    }
    Ok(())
}

/// How many recorded results a replacement changes, with one example.
fn write_replaced(out: &mut impl Write, review: &[String]) -> io::Result<()> {
    let count = |start: &str| review.iter().filter(|line| line.starts_with(start)).count();
    writeln!(out, "  Results that change: {}", count("changed result "))?;
    if let Some((_, example)) = review
        .iter()
        .find_map(|line| line.strip_prefix("changed result ")?.split_once(": "))
    {
        writeln!(out, "    for example {}", printable(&cut(example)))?;
    }
    let new = count("new input ");
    if new > 0 {
        writeln!(out, "  New inputs: {new}")?;
    }
    let uncompared = count("result ");
    if uncompared > 0 || count("former baseline: ") > 0 {
        writeln!(
            out,
            "  The former results cannot be compared: they are unavailable or not trusted."
        )?;
    }
    Ok(())
}

/// The full expected value of every rule that the contract sets or changes.
fn write_expected(
    out: &mut impl Write,
    review: &[String],
    changes: &[Cow<'_, str>],
) -> io::Result<()> {
    let mut changed = "";
    for line in review {
        if line.starts_with("changed rule ") {
            changed = line;
        }
        if !line.contains(" expecting ") || changes.iter().any(|change| change == line) {
            continue;
        }
        if line.starts_with("added rule ") {
            writeln!(out, "  {}", printable(line))?;
        } else if let Some(new) = line.strip_prefix("  new: ") {
            writeln!(out, "  {} {}", printable(changed), printable(new))?;
        }
    }
    Ok(())
}

/// The input of an example, then what was there before and what the new program gave.
fn write_example<'a>(out: &mut impl Write, example: &'a CoveredExample) -> io::Result<()> {
    match &example.input {
        InputBody::Program(input) => {
            writeln!(out, "    Input: {}", printable(&describe(input)))?;
        }
        InputBody::Scenario(body) => {
            let input = input_of(&body.to_string());
            writeln!(out, "    Input: {}", printable(&cut(&input)))?;
        }
    }
    let difference = &example.difference;
    let old = if example.required {
        "Required now"
    } else {
        "Old"
    };
    let text = |value: &'a Option<ValuePreview>| {
        let value = value.as_ref();
        value.map_or("(nothing)", |value| value.text.as_str())
    };
    let (was, is) = (text(&difference.expected), text(&difference.actual));
    for (name, own, other) in [(old, was, is), ("New", is, was)] {
        write!(out, "    {name} {}:", printable(&difference.location))?;
        write_value(out, own, other)?;
    }
    Ok(())
}

/// The value after its label: in the same line, or as indented lines when it has several. Of many
/// lines a few are shown, from where they first differ from those of `other`.
fn write_value(out: &mut impl Write, text: &str, other: &str) -> io::Result<()> {
    let body = text.strip_suffix('\n').unwrap_or(text);
    if !body.contains('\n') {
        return writeln!(out, " {}", printable(text));
    }
    writeln!(out)?;
    let others = other.strip_suffix('\n').unwrap_or(other).split('\n');
    let lines = body.split('\n').count();
    let equal = body.split('\n').zip(others).take_while(|(a, b)| a == b);
    let equal = equal.count();
    // One equal line before the first different one.
    let first = match equal < SHOWN_LINES {
        true => 0,
        false => equal.min(lines - 1) - 1,
    };
    if first > 0 {
        writeln!(out, "      … {first} lines before")?;
    }
    for line in body.split('\n').skip(first).take(SHOWN_LINES) {
        writeln!(out, "      | {}", printable(&cut(line)))?;
    }
    match lines.saturating_sub(first + SHOWN_LINES) {
        0 if body == text && other.ends_with('\n') => {
            writeln!(out, "      (no line break at the end)")
        }
        0 => Ok(()),
        more => writeln!(out, "      … {more} more lines"),
    }
}

/// What the latest check saw of the differences that the proposal would accept, so that the
/// person need not rely on the reason.
fn write_covered(out: &mut impl Write, covered: &CoveredDifferences) -> io::Result<()> {
    if covered.rules.is_empty() && covered.relaxed.is_empty() {
        return Ok(());
    }
    let seen = covered.seen_by != SeenBy::NoCheck && !covered.withheld;
    let note = match covered.seen_by {
        SeenBy::NoCheck => {
            "No final check has run yet, so there is no example. `ata --final` runs one."
        }
        _ if covered.withheld => {
            "The inputs are withheld until a final check chooses the hidden ones, so there is no example. `ata --final` runs one."
        }
        SeenBy::CurrentCheck => "Seen by the last final check. Hidden inputs are not counted.",
        SeenBy::OlderCheck => {
            "Seen by a final check from before the last change; `ata --final` checks the present state. Hidden inputs are not counted."
        }
        SeenBy::MaybeOlderCheck => {
            "Seen by the last final check. ATA builds nothing here, so it cannot tell whether the new program changed since; `ata --final` can. Hidden inputs are not counted."
        }
    };
    writeln!(out, "  {note}")?;
    for rule in &covered.rules {
        write!(
            out,
            "  Rule {:?} covers {}",
            rule.rule,
            printable(&rule.location)
        )?;
        match rule.inputs {
            _ if !seen => writeln!(out)?,
            0 => writeln!(out, ": no difference seen there")?,
            1 => writeln!(out, ": a difference on 1 input")?,
            inputs => writeln!(out, ": a difference on {inputs} inputs")?,
        }
        if let Some(example) = &rule.example {
            write_example(out, example)?;
        }
    }
    for relaxed in &covered.relaxed {
        writeln!(out, "  No longer compared: {}", relaxed.setting)?;
        match &relaxed.example {
            Some(example) => write_example(out, example)?,
            None if seen => writeln!(
                out,
                "    The report cannot show this for each input, so there is no example."
            )?,
            None => {}
        }
    }
    Ok(())
}

/// What a person needs to decide: the request, its reason, what changes, and every line of the
/// review that says something gets looser or is lost.
fn write_short(
    out: &mut impl Write,
    card: &Card,
    position: Option<(usize, usize)>,
) -> io::Result<()> {
    let proposal = &card.reviewed.proposal;
    let review = &card.reviewed.review;
    let request = match proposal.action {
        Action::SetContract => "accept a difference",
        Action::RemoveInputs => "remove inputs",
        Action::SetPolicy => "change the final check",
        Action::ReRecord => "replace recorded results",
    };
    write!(out, "Proposal ")?;
    match position {
        Some((index, total)) => write!(out, "{index} of {total} ({})", proposal.id)?,
        None => write!(out, "{}", proposal.id)?,
    }
    writeln!(out, ": {request} in {:?}", proposal.unit)?;
    // The kernel words the reason of a replacement itself.
    let label = match proposal.action {
        Action::ReRecord => "Reason given",
        _ => "Reason given by the proposer, not checked",
    };
    writeln!(out, "  {label}: {:?}", proposal.reason)?;
    let changes = card
        .entry
        .as_ref()
        .and_then(|entry| entry.changes.as_deref())
        .unwrap_or_default();
    let changes: Vec<_> = changes.iter().map(|line| without_digests(line)).collect();
    for change in &changes {
        writeln!(out, "  What changes: {}", printable(change))?;
    }
    match proposal.action {
        Action::RemoveInputs => write_removed(out, review)?,
        Action::ReRecord => write_replaced(out, review)?,
        Action::SetContract => write_expected(out, review, &changes)?,
        Action::SetPolicy => {}
    }
    // The same text for several inputs is shown once, with its count.
    let mut flagged: Vec<(Cow<'_, str>, usize)> = Vec::new();
    for line in review {
        let line = line.trim_start();
        let flag = [
            "warning:",
            "weakened:",
            "relaxed:",
            "widened:",
            "lost:",
            "accepted under ",
            "UNAUTHENTICATED",
        ]
        .iter()
        .any(|start| line.starts_with(start))
            || line.contains("(weakened:")
            || line.ends_with("would no longer apply")
            || line == "the unit's last gate failed";
        if !flag {
            continue;
        }
        let line = without_digests(line);
        if changes.contains(&line) {
            continue;
        }
        match flagged.iter_mut().find(|(text, _)| *text == line) {
            Some((_, times)) => *times += 1,
            None => flagged.push((line, 1)),
        }
    }
    for (line, times) in flagged {
        write!(out, "  {}", printable(&line))?;
        if times > 1 {
            write!(out, " ({times} times)")?;
        }
        writeln!(out)?;
    }
    if let Some(covered) = &card.covered {
        write_covered(out, covered)?;
    }
    if let Some(rejected) = card
        .entry
        .as_ref()
        .and_then(|entry| entry.rejected_before.as_ref())
    {
        writeln!(
            out,
            "  It waits because you rejected {rejected} in this unit"
        )?;
    }
    if let Some((last, rest)) = card.older.split_last() {
        let (older, ask) = if rest.is_empty() {
            (last.clone(), "asks")
        } else {
            (format!("{} and {last}", rest.join(", ")), "ask")
        };
        writeln!(
            out,
            "  Newer than {older}, which {ask} for the same kind of change; approving this one drops {older}"
        )?;
    }
    Ok(())
}

/// Set the decision mode after the user typed its name. Returns also the proposals that were
/// listed as the ones it accepts.
pub(crate) fn set_mode(
    runtime: &mut Runtime,
    mode: DecisionMode,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
) -> Result<(SetModeResponse, Vec<ProposalResponse>), ApiError> {
    let current = runtime.decision_mode()?;
    let mut waiting = runtime.waiting_proposals()?;
    let mut cards = Vec::new();
    for reviewed in runtime.would_accept(mode)? {
        let id = &reviewed.proposal.id;
        let index = waiting.iter().position(|entry| entry.proposal == *id);
        let entry = index.map(|index| waiting.swap_remove(index));
        let covered = runtime.covered_differences(id)?;
        cards.push(Card {
            reviewed,
            entry,
            older: Vec::new(),
            covered,
        });
    }
    confirm_mode(input, prompt, current, mode, &cards)?;
    let response = runtime.api().set_mode(SetModeRequest { mode })?;
    Ok((
        response,
        cards.into_iter().map(|card| card.reviewed).collect(),
    ))
}

fn confirm_mode(
    input: &mut impl BufRead,
    prompt: &mut impl Write,
    current: DecisionMode,
    new: DecisionMode,
    cards: &[Card],
) -> Result<(), ApiError> {
    let name = mode_name(new);
    let line = (|| {
        writeln!(
            prompt,
            "Mode in force: {}. {}",
            mode_name(current),
            mode_meaning(current)
        )?;
        writeln!(prompt, "New mode: {name}. {}", mode_meaning(new))?;
        if cards.is_empty() {
            writeln!(prompt, "No waiting proposal is accepted by this change.")?;
        } else {
            writeln!(prompt, "These waiting proposals are accepted at once:")?;
            for (index, card) in cards.iter().enumerate() {
                writeln!(prompt)?;
                write_short(prompt, card, Some((index + 1, cards.len())))?;
            }
        }
        answer(
            input,
            prompt,
            format_args!("Type {name} to continue, or details for everything: "),
            cards.iter(),
        )
    })()
    .map_err(io_failure)?;
    if line.as_deref() != Some(name) {
        return Err(invalid_request("not confirmed; nothing recorded"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";

    fn card(reason: &str, review: &[&str], changes: &[&str], rejected: Option<&str>) -> Card {
        let owned = |lines: &[&str]| lines.iter().map(|line| (*line).to_owned()).collect();
        Card {
            reviewed: ProposalResponse {
                proposal: Proposal {
                    id: "p-2".into(),
                    at: "2026-01-01T00:00:00Z".into(),
                    unit: "calc".into(),
                    action: Action::SetContract,
                    reason: reason.into(),
                    candidate_digest: None,
                    replaces: None,
                    scenario_ids: None,
                    root: None,
                    contract_digest: None,
                    prior_contract_digest: None,
                    policy_digest: None,
                    prior_policy_digest: None,
                },
                proposal_digest: DIGEST.into(),
                review: owned(review),
            },
            entry: Some(UndecidedProposal {
                proposal: "p-2".into(),
                action: Action::SetContract,
                reason: reason.into(),
                changes: Some(owned(changes)),
                rejected_before: rejected.map(str::to_owned),
            }),
            older: Vec::new(),
            covered: None,
        }
    }

    fn shown(screen: Vec<u8>) -> String {
        String::from_utf8(screen).unwrap()
    }

    #[test]
    fn a_mode_is_set_only_by_typing_its_name() {
        for (typed, confirmed) in [
            ("skip\n", true),
            ("skip\r\n", true),
            ("details\nskip\n", true),
            ("y\n", false),
            ("auto\n", false),
            ("\n", false),
            ("", false),
        ] {
            let result = confirm_mode(
                &mut typed.as_bytes(),
                &mut Vec::new(),
                DecisionMode::Ask,
                DecisionMode::Skip,
                &[],
            );
            assert_eq!(result.is_ok(), confirmed, "{typed:?}");
        }
    }

    #[test]
    fn a_waiting_proposal_is_left_unless_a_word_decides_it() {
        for (typed, choice) in [
            ("approve\n", Some(Choice::Approve)),
            ("reject\n", Some(Choice::Reject)),
            ("details\nreject\n", Some(Choice::Reject)),
            ("\n", Some(Choice::Leave)),
            ("y\napprove\n", Some(Choice::Approve)),
            ("aprove\nreject\n", Some(Choice::Reject)),
            ("y\n", None),
            ("", None),
        ] {
            let card = card("why", &["line"], &[], None);
            let answer = ask(&mut typed.as_bytes(), &mut Vec::new(), &card, (1, 1));
            assert_eq!(answer.unwrap(), choice, "{typed:?}");
        }
    }

    #[test]
    fn the_short_view_keeps_every_loosening_and_leaves_the_rest_to_details() {
        let lost = format!("lost: input {DIGEST} would no longer be compared");
        let card = card(
            "the new result is intended",
            &[
                "compare settings: key_order true -> true",
                "relaxed: error messages are no longer compared",
                "warning: rule \"r\" excludes a whole point",
                "widened: rule \"r\" now selects an ancestor",
                "weakened: hidden count reduced from 2 to 0",
                "removed rule \"old\": must-change x (weakened: the assertion is removed)",
                &lost,
                &lost,
                "full document: {}",
            ],
            &["relaxed: error messages are no longer compared"],
            Some("p-1"),
        );
        let mut screen = Vec::new();
        ask(&mut "\n".as_bytes(), &mut screen, &card, (1, 2)).unwrap();
        let short = shown(screen);
        for part in [
            "Proposal 1 of 2 (p-2): accept a difference in \"calc\"\n",
            "Reason given by the proposer, not checked: \"the new result is intended\"",
            "What changes: relaxed: error messages are no longer compared",
            "warning: rule \"r\" excludes a whole point",
            "widened: rule \"r\" now selects an ancestor",
            "weakened: hidden count reduced from 2 to 0",
            "(weakened: the assertion is removed)",
            "lost: one input would no longer be compared (2 times)",
            "It waits because you rejected p-1 in this unit",
        ] {
            assert!(short.contains(part), "{part}: {short}");
        }
        for part in ["sha256:", "true -> true", "full document"] {
            assert!(!short.contains(part), "{part}: {short}");
        }

        let mut screen = Vec::new();
        confirm_one(&mut "details\np-2\n".as_bytes(), &mut screen, &card, true).unwrap();
        let full = shown(screen);
        assert!(
            full.contains("true -> true") && full.contains("full document"),
            "{full}"
        );
    }

    #[test]
    fn the_short_view_shows_every_expected_value_in_full() {
        let long = "x".repeat(SHOWN_CHARS + 1);
        let added = format!("added rule \"a\": must-change p expecting \"{long}\u{202e}\"");
        let card = card(
            "why",
            &[
                &added,
                "changed rule \"b\":",
                "  old: must-change q expecting 1",
                "  new: must-change q expecting 2",
            ],
            &[],
            None,
        );
        let mut screen = Vec::new();
        write_short(&mut screen, &card, None).unwrap();
        let short = shown(screen);
        assert!(short.contains(&format!("{long}\\u{{202e}}")), "{short}");
        assert!(
            short.contains("changed rule \"b\": must-change q expecting 2"),
            "{short}"
        );
        assert!(!short.contains("expecting 1"), "{short}");
    }

    #[test]
    fn the_short_view_preserves_accepted_under_expectations_verbatim() {
        let line = format!(
            "accepted under auto in p-1: added rule \"bad\": must-change after-call:$.result.ok in input {DIGEST} expecting {{\"result\":{{\"ok\":\"{DIGEST}\"}}}}"
        );
        let card = card("tidy", &[&line], &[], None);
        let mut screen = Vec::new();
        write_short(&mut screen, &card, None).unwrap();
        let short = shown(screen);
        assert!(
            short.contains(&format!(
                "accepted under auto in p-1: added rule \"bad\": must-change after-call:$.result.ok in one input expecting {{\"result\":{{\"ok\":\"{DIGEST}\"}}}}"
            )),
            "{short}"
        );
    }

    #[test]
    fn text_from_a_proposal_cannot_rewrite_the_screen() {
        let hostile = "a\u{1b}[2K\rb\u{202e}c\nType approve";
        let flagged = format!("warning: {hostile}");
        let mut screen = Vec::new();
        confirm_mode(
            &mut "details\nauto\n".as_bytes(),
            &mut screen,
            DecisionMode::Ask,
            DecisionMode::Auto,
            &[card(hostile, &[&flagged], &[hostile], None)],
        )
        .unwrap();
        let screen = shown(screen);
        assert!(!screen.contains(['\u{1b}', '\r', '\u{202e}']), "{screen:?}");
        assert!(!screen.contains("\nType approve"), "{screen:?}");
    }
}
