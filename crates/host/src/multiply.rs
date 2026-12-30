//! Unified language-neutral input maker for both `ata diff` and `ata --final` (issue #127).
//!
//! Preserves structural tokens (HTTP methods, `bind` declarations, `{placeholder}` / `{{placeholder}}`
//! links, static route segments, structural HTTP headers, CLI `--flag` names, subcommands, filenames
//! matching per-input `files`, function names, and map keys) while automatically varying data values
//! using cross-language edge cases (integer overflow, IEEE 754 rounding, Unicode/case expansion,
//! dates, line endings, and byte flips). Callers can override defaults per input via [`RunMarks`]
//! (`fixed` / `vary`).

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use ata_types::{
    api::ApiError,
    json::serde_json::Value as Json,
    scenario::{ProducerIdentity, ProvenanceRecord, Scenario},
    value::{Data, Int, Value},
};

use crate::store::entropy;

/// Built-in input maker producer name stamped in scenario provenance.
pub const DEFAULT_PRODUCER_NAME: &str = "default";

/// Built-in input maker producer version stamped in scenario provenance.
pub const DEFAULT_PRODUCER_VERSION: &str = "0.1.0";

/// Largest nonnegative safe integer (`2^53 - 1`) allowed for provenance seeds.
const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

/// An input stream or file larger than this is not mutated in place.
pub const LARGE_INPUT: usize = 256 << 10;

/// Days that programs count wrong: no leap year in 1900, a leap day, the first day of Unix
/// time, a day in summer time, the last day of a year, and one that does not exist.
pub const DATES: [&str; 6] = [
    "1900-03-01",
    "2024-02-29",
    "1970-01-01",
    "2024-07-15",
    "2024-12-31",
    "2023-02-30",
];

/// Number of deterministic mutations offered per numeric token by [`change_number`].
pub const NUMBER_CHANGES: usize = 30;
/// The kind that gives a number twice, with the character that separates it from its neighbor.
const NUMBER_REPEATED: usize = 29;
/// The kind of [`change_number`] that changes the sign.
pub const NEGATED: usize = 1;

/// Number of deterministic mutations offered per word token by [`change_word`].
pub const WORD_CHANGES: usize = 15;
/// The kind that gives a word twice, as [`NUMBER_REPEATED`] does.
const WORD_REPEATED: usize = 14;
/// The kind of [`change_word`] that gives `null`.
const NULL_WORD: usize = 11;

/// Number of deterministic line-level mutations offered by [`change_lines`].
pub const LINE_CHANGES: usize = 16;

/// Structural HTTP headers whose values are not automatically mutated.
const STRUCTURAL_HEADERS: [&str; 6] = [
    "content-type",
    "accept",
    "host",
    "content-length",
    "authorization",
    "connection",
];

/// Deterministic SplitMix64 PRNG (zero external dependencies).
pub struct Rng(u64);

impl Rng {
    /// The same `seed` always gives the same numbers.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// Next pseudorandom `u64`.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number below `bound`; `0` when `bound <= 1`.
    pub fn usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    /// Random boolean.
    pub fn bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }
}

/// Optional per-scenario `vary` and `fixed` overrides for CLI (`action: "run"`) inputs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunMarks {
    /// Argument indexes explicitly marked `vary` (mutated even if auto-fixed).
    pub vary_args: BTreeSet<usize>,
    /// Argument indexes explicitly marked `fixed` (locked even if auto-varied).
    pub fixed_args: BTreeSet<usize>,
    /// Whether `stdin` was explicitly marked `vary`.
    pub vary_stdin: bool,
    /// Whether `stdin` was explicitly marked `fixed`.
    pub fixed_stdin: bool,
    /// Per-input file paths explicitly marked `vary`.
    pub vary_files: BTreeSet<String>,
    /// Per-input file paths explicitly marked `fixed`.
    pub fixed_files: BTreeSet<String>,
    /// Environment variable names explicitly marked `vary`.
    pub vary_env: BTreeSet<String>,
    /// Environment variable names explicitly marked `fixed`.
    pub fixed_env: BTreeSet<String>,
}

impl RunMarks {
    /// Whether this mark set carries any explicit `fixed` override.
    pub fn has_fixed(&self) -> bool {
        !self.fixed_args.is_empty()
            || self.fixed_stdin
            || !self.fixed_files.is_empty()
            || !self.fixed_env.is_empty()
    }

    /// Whether this mark set carries any explicit `vary` or `fixed` override.
    pub fn is_empty(&self) -> bool {
        self.vary_args.is_empty()
            && self.fixed_args.is_empty()
            && !self.vary_stdin
            && !self.fixed_stdin
            && self.vary_files.is_empty()
            && self.fixed_files.is_empty()
            && self.vary_env.is_empty()
            && self.fixed_env.is_empty()
    }
}

/// The name of a CLI option such as `-v` or `--size=10`; `None` for a value, a negative number,
/// or a single `-`.
pub fn option_name(argument: &str) -> Option<&str> {
    // `-inf` parses as a number, but is more likely `-i -n -f`.
    let is_number =
        argument.contains(|digit: char| digit.is_ascii_digit()) && argument.parse::<f64>().is_ok();
    let is_option = argument.len() > 1 && argument.starts_with('-') && !is_number;
    is_option.then(|| argument.split('=').next().unwrap_or(argument))
}

/// Where the value in an argument starts: at `0`, or after the `=` of `--name=value`. `None` for
/// an option without an inline value.
pub fn value_start(argument: &str) -> Option<usize> {
    match option_name(argument) {
        Some(name) => (name.len() < argument.len()).then_some(name.len() + 1),
        None => Some(0),
    }
}

/// Whether `args[index]` looks like a CLI subcommand (`args[0]` followed by more arguments,
/// matching `^[a-z][a-z0-9_-]*$`).
pub fn is_likely_subcommand(args: &[String], index: usize) -> bool {
    if index != 0 || args.len() < 2 {
        return false;
    }
    let arg = &args[0];
    let mut chars = arg.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '_' | '-'))
}

/// Whether `args[index]` auto-varies when unmarked.
pub fn arg_auto_varies(args: &[String], index: usize, file_names: &BTreeSet<String>) -> bool {
    let Some(arg) = args.get(index) else {
        return false;
    };
    let Some(start) = value_start(arg) else {
        return false;
    };
    if is_likely_subcommand(args, index) {
        return false;
    }
    let value = &arg[start..];
    !(file_names.contains(value) || file_names.contains(arg))
}

/// Whether `args[index]` may vary after applying `marks` on top of auto-vary defaults.
pub fn arg_varies(
    args: &[String],
    index: usize,
    file_names: &BTreeSet<String>,
    marks: &RunMarks,
) -> bool {
    let Some(arg) = args.get(index) else {
        return false;
    };
    if value_start(arg).is_none() {
        return false;
    }
    if marks.fixed_args.contains(&index) {
        return false;
    }
    if marks.vary_args.contains(&index) {
        return true;
    }
    arg_auto_varies(args, index, file_names)
}

/// Whether `stdin` may vary after applying `marks`.
pub fn stdin_varies(stdin: &[u8], marks: &RunMarks) -> bool {
    (marks.vary_stdin || !stdin.is_empty()) && !marks.fixed_stdin
}

/// Whether per-input file `path` may vary after applying `marks`.
pub fn file_varies(path: &str, marks: &RunMarks) -> bool {
    !marks.fixed_files.contains(path)
}

/// Whether environment variable `name` may vary after applying `marks`.
pub fn env_varies(name: &str, marks: &RunMarks) -> bool {
    !marks.fixed_env.contains(name)
}

/// Generate scenarios from a fresh secret OS CSPRNG seed, with no seed recorded in provenance.
pub fn generate_secret(
    seeds: &[Scenario],
    count: usize,
    producer: ProducerIdentity,
    exclude_ids: &BTreeSet<String>,
) -> Result<Vec<Scenario>, ApiError> {
    generate_secret_with_marks(seeds, count, producer, exclude_ids, &BTreeMap::new())
}

/// Generate scenarios from a fresh secret OS CSPRNG seed while respecting caller-declared
/// `RunMarks` (`fixed` / `vary`) keyed by `scenario_id`.
pub fn generate_secret_with_marks(
    seeds: &[Scenario],
    count: usize,
    producer: ProducerIdentity,
    exclude_ids: &BTreeSet<String>,
    marks: &BTreeMap<String, RunMarks>,
) -> Result<Vec<Scenario>, ApiError> {
    let mut seed = [0; 8];
    entropy(&mut seed)?;
    let mut generated = generate_with_marks(
        seeds,
        count,
        u64::from_le_bytes(seed),
        producer,
        exclude_ids,
        marks,
    );
    for record in generated
        .iter_mut()
        .flat_map(|scenario| scenario.provenance.iter_mut().flatten())
    {
        record.seed = None;
    }
    Ok(generated)
}

/// Generate up to `count` unique valid scenarios by mutating `seeds` deterministically from `seed`.
pub fn generate(
    seeds: &[Scenario],
    count: usize,
    seed: u64,
    producer: ProducerIdentity,
    exclude_ids: &BTreeSet<String>,
) -> Vec<Scenario> {
    generate_with_marks(seeds, count, seed, producer, exclude_ids, &BTreeMap::new())
}

/// Deterministic variant of [`generate_secret_with_marks`].
pub fn generate_with_marks(
    seeds: &[Scenario],
    count: usize,
    seed: u64,
    producer: ProducerIdentity,
    exclude_ids: &BTreeSet<String>,
    marks: &BTreeMap<String, RunMarks>,
) -> Vec<Scenario> {
    if seeds.is_empty() || count == 0 {
        return Vec::new();
    }
    let mut seen: BTreeSet<String> = exclude_ids.clone();
    for s in seeds {
        seen.insert(s.scenario_id.clone());
    }
    let empty_marks = RunMarks::default();
    let mut master = Rng::new(seed);
    let mut out = Vec::with_capacity(count);
    let max_attempts = count.saturating_mul(25).max(80);
    for _ in 0..max_attempts {
        if out.len() >= count {
            break;
        }
        let scenario_seed = master.next_u64() & MAX_SAFE_INT;
        let base = &seeds[master.usize(seeds.len())];
        let base_marks = marks.get(&base.scenario_id).unwrap_or(&empty_marks);
        let mut step_rng = Rng::new(scenario_seed);
        let Some(mutated_body) = mutate_body(&base.body, base_marks, &mut step_rng) else {
            continue;
        };
        let Ok(mut scenario) = Scenario::from_body(mutated_body) else {
            continue;
        };
        if seen.insert(scenario.scenario_id.clone()) {
            scenario.provenance = Some(vec![ProvenanceRecord {
                producer: producer.clone(),
                seed: Some(scenario_seed),
            }]);
            out.push(scenario);
        }
    }
    out
}

fn mutate_body(body: &Json, marks: &RunMarks, rng: &mut Rng) -> Option<Json> {
    let mut body = body.clone();
    let steps = body.get_mut("steps").and_then(Json::as_array_mut)?;
    if steps.is_empty() {
        return None;
    }
    // Mutate one chosen step at a time (occasionally a second step on multi-step sequences).
    let tries = if steps.len() > 1 && rng.usize(5) == 0 {
        2
    } else {
        1
    };
    let mut changed = false;
    for _ in 0..tries {
        let mut order: Vec<usize> = (0..steps.len()).collect();
        while !order.is_empty() {
            let pick = order.swap_remove(rng.usize(order.len()));
            let Some(members) = steps[pick].as_object_mut() else {
                continue;
            };
            let action = members
                .get("action")
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_owned();
            let Some(raw_input) = members.get("input") else {
                continue;
            };
            let Ok(input) = Value::from_json(raw_input) else {
                continue;
            };
            let mutated = match action.as_str() {
                "call" => mutate_call_input(input, rng),
                "run" => mutate_run_input(input, marks, rng),
                "request" => mutate_request_input(input, rng),
                _ => mutate_generic_value(input, rng, 0),
            };
            if let Some(mutated) = mutated {
                members.insert("input".to_owned(), mutated.to_json());
                changed = true;
                break;
            }
        }
    }
    changed.then_some(body)
}

/// `function-call` profile (`action == "call"`): preserve `fn`, outer map keys (`fn`, `args`,
/// `kwargs`), `kwargs` keys, and `args` arity; mutate one chosen argument or kwarg value.
fn mutate_call_input(mut value: Value, rng: &mut Rng) -> Option<Value> {
    let Data::Map(entries) = &mut value.data else {
        return mutate_generic_value(value, rng, 0);
    };
    let mut spots: Vec<(usize, Option<usize>)> = Vec::new();
    for (entry_idx, (k, v)) in entries.iter().enumerate() {
        let key = match &k.data {
            Data::String(s) => Some(s.as_str()),
            _ => None,
        };
        match key {
            Some("fn") => {}
            Some("args") => {
                if let Data::List(items) = &v.data {
                    for arg_idx in 0..items.len() {
                        spots.push((entry_idx, Some(arg_idx)));
                    }
                }
            }
            Some("kwargs") => {
                if let Data::Map(kw) = &v.data {
                    for kw_idx in 0..kw.len() {
                        spots.push((entry_idx, Some(kw_idx)));
                    }
                }
            }
            _ => spots.push((entry_idx, None)),
        }
    }
    while !spots.is_empty() {
        let (entry_idx, inner) = spots.swap_remove(rng.usize(spots.len()));
        let v = &mut entries[entry_idx].1;
        let mutated = match (&mut v.data, inner) {
            (Data::List(items), Some(idx)) => {
                let taken = std::mem::replace(
                    &mut items[idx],
                    Value {
                        data: Data::Null,
                        native: None,
                    },
                );
                let result = mutate_generic_value(taken.clone(), rng, 0);
                match result {
                    Some(next) => {
                        items[idx] = next;
                        true
                    }
                    None => {
                        items[idx] = taken;
                        false
                    }
                }
            }
            (Data::Map(kw), Some(idx)) => {
                let taken = std::mem::replace(
                    &mut kw[idx].1,
                    Value {
                        data: Data::Null,
                        native: None,
                    },
                );
                let result = mutate_generic_value(taken.clone(), rng, 0);
                match result {
                    Some(next) => {
                        kw[idx].1 = next;
                        true
                    }
                    None => {
                        kw[idx].1 = taken;
                        false
                    }
                }
            }
            (_, None) => {
                let taken = std::mem::replace(
                    v,
                    Value {
                        data: Data::Null,
                        native: None,
                    },
                );
                match mutate_generic_value(taken.clone(), rng, 0) {
                    Some(next) => {
                        *v = next;
                        true
                    }
                    None => {
                        *v = taken;
                        false
                    }
                }
            }
            _ => false,
        };
        if mutated {
            return Some(value);
        }
    }
    None
}

/// `command` profile (`action == "run"`): preserve flags, subcommands, filenames matching
/// per-input `files`, env keys, and explicit `fixed` marks; vary one chosen value spot.
fn mutate_run_input(mut value: Value, marks: &RunMarks, rng: &mut Rng) -> Option<Value> {
    let Data::Map(entries) = &mut value.data else {
        return None;
    };
    let mut args_list: Vec<String> = Vec::new();
    let mut file_names: BTreeSet<String> = BTreeSet::new();
    let mut args_entry = None;
    let mut stdin_entry = None;
    let mut env_entry = None;
    let mut files_entry = None;
    for (idx, (k, v)) in entries.iter().enumerate() {
        let Data::String(key) = &k.data else {
            continue;
        };
        match key.as_str() {
            "args" => {
                args_entry = Some(idx);
                if let Data::List(items) = &v.data {
                    args_list = items
                        .iter()
                        .filter_map(|item| match &item.data {
                            Data::String(s) => Some(s.clone()),
                            _ => None,
                        })
                        .collect();
                }
            }
            "stdin" => stdin_entry = Some(idx),
            "env" => env_entry = Some(idx),
            "files" => {
                files_entry = Some(idx);
                if let Data::Map(files) = &v.data {
                    for (fk, _) in files {
                        if let Data::String(path) = &fk.data {
                            file_names.insert(path.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    enum RunSpot {
        Arg(usize, usize),
        Stdin,
        Env(usize),
        File(usize),
    }

    let mut spots = Vec::new();
    if args_entry.is_some() {
        for (index, arg) in args_list.iter().enumerate() {
            if arg_varies(&args_list, index, &file_names, marks)
                && let Some(start) = value_start(arg)
            {
                spots.push(RunSpot::Arg(index, start));
            }
        }
    }
    if let Some(idx) = stdin_entry {
        let len = match &entries[idx].1.data {
            Data::Bytes(bytes) => bytes.len(),
            Data::String(s) => s.len(),
            _ => 0,
        };
        if (marks.vary_stdin || len > 0) && len <= LARGE_INPUT && !marks.fixed_stdin {
            spots.push(RunSpot::Stdin);
        }
    }
    if let Some(idx) = env_entry
        && let Data::Map(vars) = &entries[idx].1.data
    {
        for (var_idx, (vk, vv)) in vars.iter().enumerate() {
            if let (Data::String(name), Data::String(_)) = (&vk.data, &vv.data)
                && env_varies(name, marks)
            {
                spots.push(RunSpot::Env(var_idx));
            }
        }
    }
    if let Some(idx) = files_entry
        && let Data::Map(files) = &entries[idx].1.data
    {
        for (file_idx, (fk, fv)) in files.iter().enumerate() {
            if let (Data::String(path), Data::Bytes(bytes)) = (&fk.data, &fv.data)
                && bytes.len() <= LARGE_INPUT
                && file_varies(path, marks)
            {
                spots.push(RunSpot::File(file_idx));
            }
        }
    }

    while !spots.is_empty() {
        match spots.swap_remove(rng.usize(spots.len())) {
            RunSpot::Arg(arg_idx, start) => {
                let entry_idx = args_entry?;
                if let Data::List(items) = &mut entries[entry_idx].1.data
                    && let Some(Value {
                        data: Data::String(s),
                        ..
                    }) = items.get_mut(arg_idx)
                {
                    let mut candidate = s.clone();
                    let next = change_text(&candidate[start..], rng);
                    candidate.replace_range(start.., &next);
                    if candidate != *s && value_start(&candidate) == Some(start) {
                        *s = candidate;
                        return Some(value);
                    }
                }
            }
            RunSpot::Stdin => {
                let entry_idx = stdin_entry?;
                match &mut entries[entry_idx].1.data {
                    Data::Bytes(bytes) => {
                        let next = mutate_stream_bytes(bytes, rng);
                        if next != *bytes && next.len() <= LARGE_INPUT {
                            *bytes = next;
                            return Some(value);
                        }
                    }
                    Data::String(s) => {
                        let next = change_text(s, rng);
                        if next != *s && next.len() <= LARGE_INPUT {
                            *s = next;
                            return Some(value);
                        }
                    }
                    _ => {}
                }
            }
            RunSpot::Env(var_idx) => {
                let entry_idx = env_entry?;
                if let Data::Map(vars) = &mut entries[entry_idx].1.data
                    && let Some((
                        _,
                        Value {
                            data: Data::String(s),
                            ..
                        },
                    )) = vars.get_mut(var_idx)
                {
                    let next = change_text(s, rng);
                    if next != *s && !next.contains('\0') {
                        *s = next;
                        return Some(value);
                    }
                }
            }
            RunSpot::File(file_idx) => {
                let entry_idx = files_entry?;
                if let Data::Map(files) = &mut entries[entry_idx].1.data
                    && let Some((
                        _,
                        Value {
                            data: Data::Bytes(bytes),
                            ..
                        },
                    )) = files.get_mut(file_idx)
                {
                    let next = mutate_stream_bytes(bytes, rng);
                    if next != *bytes && next.len() <= LARGE_INPUT {
                        *bytes = next;
                        return Some(value);
                    }
                }
            }
        }
    }
    None
}

/// `http-sequence` profile (`action == "request"`): preserve `method`, `bind`, `{placeholder}` /
/// `{{placeholder}}` templates, static route segments, and structural headers; mutate query
/// values, numeric/ID path segments, JSON body values, or custom header values.
fn mutate_request_input(mut value: Value, rng: &mut Rng) -> Option<Value> {
    let Data::Map(entries) = &mut value.data else {
        return None;
    };

    enum HttpSpot {
        Path(usize),
        Body(usize),
        Header(usize, usize),
    }

    let mut spots = Vec::new();
    for (idx, (k, v)) in entries.iter().enumerate() {
        let Data::String(key) = &k.data else {
            continue;
        };
        match key.as_str() {
            "method" | "bind" => {}
            "path" => {
                if let Data::String(path) = &v.data
                    && has_mutable_http_path_part(path)
                {
                    spots.push(HttpSpot::Path(idx));
                }
            }
            "body" => {
                // Weight JSON body mutations higher since HTTP bodies often hold multiple fields.
                spots.push(HttpSpot::Body(idx));
                spots.push(HttpSpot::Body(idx));
            }
            "headers" => {
                if let Data::Map(headers) = &v.data {
                    for (h_idx, (hk, hv)) in headers.iter().enumerate() {
                        if let (Data::String(name), Data::String(val)) = (&hk.data, &hv.data)
                            && !is_structural_header(name)
                            && !has_placeholder(val)
                        {
                            spots.push(HttpSpot::Header(idx, h_idx));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    while !spots.is_empty() {
        match spots.swap_remove(rng.usize(spots.len())) {
            HttpSpot::Path(idx) => {
                if let Data::String(path) = &mut entries[idx].1.data
                    && let Some(next) = mutate_http_path(path, rng)
                    && next != *path
                {
                    *path = next;
                    return Some(value);
                }
            }
            HttpSpot::Body(idx) => {
                let taken = std::mem::replace(
                    &mut entries[idx].1,
                    Value {
                        data: Data::Null,
                        native: None,
                    },
                );
                match mutate_generic_value(taken.clone(), rng, 0) {
                    Some(next) => {
                        entries[idx].1 = next;
                        return Some(value);
                    }
                    None => {
                        entries[idx].1 = taken;
                    }
                }
            }
            HttpSpot::Header(idx, h_idx) => {
                if let Data::Map(headers) = &mut entries[idx].1.data
                    && let Some((
                        _,
                        Value {
                            data: Data::String(val),
                            ..
                        },
                    )) = headers.get_mut(h_idx)
                {
                    let next = sanitize_header_value(&change_text(val, rng));
                    if next != *val && !has_placeholder(&next) {
                        *val = next;
                        return Some(value);
                    }
                }
            }
        }
    }
    None
}

fn is_structural_header(name: &str) -> bool {
    STRUCTURAL_HEADERS
        .iter()
        .any(|header| name.eq_ignore_ascii_case(header))
}

fn sanitize_header_value(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !matches!(ch, '\r' | '\n' | '\0'))
        .collect()
}

/// Whether `text` contains a `{name}` or `{{name}}` binding placeholder.
pub fn has_placeholder(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let start = if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                i + 2
            } else {
                i + 1
            };
            let mut end = start;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'-' | b'.'))
            {
                end += 1;
            }
            if end > start && end < bytes.len() && bytes[end] == b'}' {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn is_id_path_segment(segment: &str) -> bool {
    if segment.is_empty() || has_placeholder(segment) {
        return false;
    }
    // Numeric ID (including negative), or UUID-like hex/hyphen token containing digits.
    let digits_only = segment
        .strip_prefix('-')
        .unwrap_or(segment)
        .chars()
        .all(|c| c.is_ascii_digit())
        && segment.chars().any(|c| c.is_ascii_digit());
    let uuid_like = segment.len() >= 16
        && segment.contains('-')
        && segment.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && segment.chars().any(|c| c.is_ascii_digit());
    digits_only || uuid_like
}

fn has_mutable_http_path_part(path: &str) -> bool {
    let (route, query) = match path.split_once('?') {
        Some((route, query)) => (route, Some(query)),
        None => (path, None),
    };
    if route.split('/').any(is_id_path_segment) {
        return true;
    }
    query.is_some_and(|q| {
        q.split('&').any(|pair| {
            pair.split_once('=')
                .is_some_and(|(_, val)| !has_placeholder(val))
        })
    })
}

fn mutate_http_path(path: &str, rng: &mut Rng) -> Option<String> {
    let (route, query) = match path.split_once('?') {
        Some((route, query)) => (route, Some(query)),
        None => (path, None),
    };
    let mut route_segments: Vec<&str> = route.split('/').collect();
    let id_indices: Vec<usize> = route_segments
        .iter()
        .enumerate()
        .filter(|(_, seg)| is_id_path_segment(seg))
        .map(|(i, _)| i)
        .collect();
    let mut query_pairs: Vec<(&str, Option<&str>)> = query
        .map(|q| {
            q.split('&')
                .map(|pair| match pair.split_once('=') {
                    Some((k, v)) => (k, Some(v)),
                    None => (pair, None),
                })
                .collect()
        })
        .unwrap_or_default();
    let query_indices: Vec<usize> = query_pairs
        .iter()
        .enumerate()
        .filter(|(_, (_, val))| val.is_some_and(|v| !has_placeholder(v)))
        .map(|(i, _)| i)
        .collect();

    let total = id_indices.len() + query_indices.len();
    if total == 0 {
        return None;
    }
    let choice = rng.usize(total);
    if choice < id_indices.len() {
        let seg_idx = id_indices[choice];
        let mutated = percent_safe_segment(&change_text(route_segments[seg_idx], rng));
        if mutated.is_empty() || mutated == route_segments[seg_idx] {
            return None;
        }
        let owned: Vec<String> = route_segments
            .iter_mut()
            .enumerate()
            .map(|(i, s)| {
                if i == seg_idx {
                    mutated.clone()
                } else {
                    (*s).to_owned()
                }
            })
            .collect();
        let new_route = owned.join("/");
        return Some(match query {
            Some(q) => format!("{new_route}?{q}"),
            None => new_route,
        });
    }
    let q_idx = query_indices[choice - id_indices.len()];
    let current = query_pairs[q_idx].1?;
    let mutated = percent_encode_query_value(&change_text(current, rng));
    if mutated == current {
        return None;
    }
    let rebuilt: Vec<String> = query_pairs
        .iter_mut()
        .enumerate()
        .map(|(i, (k, v))| {
            if i == q_idx {
                format!("{k}={mutated}")
            } else if let Some(v) = v {
                format!("{k}={v}")
            } else {
                (*k).to_owned()
            }
        })
        .collect();
    Some(format!("{route}?{}", rebuilt.join("&")))
}

fn percent_safe_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn percent_encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b',') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Generic ADR-015 value mutator: preserves map keys and `{placeholder}` strings; mutates one
/// chosen leaf or list element at a time using cross-language edge cases.
pub fn mutate_generic_value(mut value: Value, rng: &mut Rng, depth: usize) -> Option<Value> {
    if depth > 16 {
        return None;
    }
    match &mut value.data {
        Data::Null => {
            // Occasionally replace null with a concrete edge value so nullable fields get tested.
            value.data = match rng.usize(4) {
                0 => Data::Int(Int::from_i64(0)),
                1 => Data::String(String::new()),
                2 => Data::Bool(false),
                _ => Data::List(Vec::new()),
            };
            Some(value)
        }
        Data::Bool(b) => {
            *b = !*b;
            Some(value)
        }
        Data::Int(int) => {
            let next = mutate_int(int, rng);
            if next == *int {
                return None;
            }
            *int = next;
            Some(value)
        }
        Data::Float(f) => {
            let next = mutate_float(*f, rng);
            if next.to_bits() == f.to_bits() {
                return None;
            }
            *f = next;
            Some(value)
        }
        Data::String(s) => {
            if has_placeholder(s) || s.len() > LARGE_INPUT {
                return None;
            }
            let next = change_text(s, rng);
            if next == *s {
                return None;
            }
            *s = next;
            Some(value)
        }
        Data::Bytes(bytes) => {
            if bytes.len() > LARGE_INPUT {
                return None;
            }
            let next = mutate_stream_bytes(bytes, rng);
            if next == *bytes {
                return None;
            }
            *bytes = next;
            Some(value)
        }
        Data::List(items) => {
            if items.is_empty() {
                items.push(Value {
                    data: Data::Int(Int::from_i64(0)),
                    native: None,
                });
                return Some(value);
            }
            match rng.usize(5) {
                0 if items.len() >= 2 => {
                    let i = rng.usize(items.len());
                    let j = (i + 1 + rng.usize(items.len() - 1)) % items.len();
                    items.swap(i, j);
                    Some(value)
                }
                1 if items.len() < 16 => {
                    let idx = rng.usize(items.len());
                    let cloned = items[idx].clone();
                    let next =
                        mutate_generic_value(cloned.clone(), rng, depth + 1).unwrap_or(cloned);
                    items.push(next);
                    Some(value)
                }
                2 => {
                    let idx = rng.usize(items.len());
                    items.remove(idx);
                    Some(value)
                }
                _ => {
                    let mut order: Vec<usize> = (0..items.len()).collect();
                    while !order.is_empty() {
                        let idx = order.swap_remove(rng.usize(order.len()));
                        let taken = std::mem::replace(
                            &mut items[idx],
                            Value {
                                data: Data::Null,
                                native: None,
                            },
                        );
                        match mutate_generic_value(taken.clone(), rng, depth + 1) {
                            Some(next) => {
                                items[idx] = next;
                                return Some(value);
                            }
                            None => items[idx] = taken,
                        }
                    }
                    None
                }
            }
        }
        Data::Map(entries) => {
            if entries.is_empty() {
                return None;
            }
            let mut order: Vec<usize> = (0..entries.len()).collect();
            while !order.is_empty() {
                let idx = order.swap_remove(rng.usize(order.len()));
                let taken = std::mem::replace(
                    &mut entries[idx].1,
                    Value {
                        data: Data::Null,
                        native: None,
                    },
                );
                match mutate_generic_value(taken.clone(), rng, depth + 1) {
                    Some(next) => {
                        entries[idx].1 = next;
                        return Some(value);
                    }
                    None => entries[idx].1 = taken,
                }
            }
            None
        }
        Data::Extension { .. } => None,
    }
}

fn mutate_int(int: &Int, rng: &mut Rng) -> Int {
    const BOUNDARIES: &[i64] = &[
        0,
        1,
        -1,
        2,
        -2,
        7,
        -7,
        42,
        -42,
        100,
        -100,
        1024,
        -1024,
        i32::MAX as i64,
        i32::MIN as i64,
        2_147_483_648,
        9_007_199_254_740_991,
        -9_007_199_254_740_991,
    ];
    let current = int.as_str().parse::<i64>().unwrap_or(0);
    let next = match rng.usize(5) {
        0 => BOUNDARIES[rng.usize(BOUNDARIES.len())],
        1 => {
            let delta = (rng.next_u64() % 21) as i64 - 10;
            let delta = if delta == 0 { 1 } else { delta };
            current.saturating_add(delta)
        }
        2 => current.saturating_neg(),
        3 => current
            .saturating_mul(2)
            .saturating_add(if rng.bool() { 1 } else { -1 }),
        _ => (rng.next_u64() % 2001) as i64 - 1000,
    };
    Int::from_i64(next)
}

fn mutate_float(f: f64, rng: &mut Rng) -> f64 {
    const INTERESTING: &[f64] = &[
        0.0,
        -0.0,
        1.0,
        -1.0,
        0.1,
        0.125,
        0.5,
        -0.5,
        1.005,
        2.5,
        -2.5,
        1e-6,
        1e6,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    match rng.usize(4) {
        0 => INTERESTING[rng.usize(INTERESTING.len())],
        1 if f.is_finite() => {
            let delta = ((rng.next_u64() % 200) as f64 - 100.0) / 10.0;
            f + delta
        }
        2 if f.is_finite() => -f,
        _ => ((rng.next_u64() % 10_000) as f64 - 5_000.0) / 100.0,
    }
}

fn mutate_stream_bytes(bytes: &[u8], rng: &mut Rng) -> Vec<u8> {
    if bytes.is_empty() {
        return b"a\n".to_vec();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) if !text.is_empty() && rng.usize(4) == 0 => {
            let count = text.split_inclusive('\n').count().max(1);
            change_lines(text, rng.usize(LINE_CHANGES), rng.usize(count))
        }
        Ok(text) => change_text(text, rng).into_bytes(),
        Err(_) => change_bytes(bytes.to_vec(), rng),
    }
}

/// Whether `token` ends with an ASCII digit (and thus is treated as numeric).
pub fn ends_with_digit(token: &str) -> bool {
    token.ends_with(|last: char| last.is_ascii_digit())
}

/// The dates `YYYY-MM-DD` in `text`.
pub fn dates(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let is_date = |date: &[u8]| {
        date.iter().enumerate().all(|(at, byte)| match at {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
    };
    let digit = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
    (0..bytes.len().saturating_sub(9))
        .filter(|&at| is_date(&bytes[at..at + 10]))
        .filter(|&at| !digit(at + 10) && (at == 0 || !digit(at - 1)))
        .map(|at| at..at + 10)
        .collect()
}

/// Make every number in `text` large, negative, or zero.
pub fn change_numbers(text: &str, kind: usize) -> String {
    let mut made = text.to_owned();
    for token in tokens(text).into_iter().rev() {
        let number = &text[token.clone()];
        if ends_with_digit(number) {
            let changed = match kind {
                0 => "9999999999".into(),
                1 => change_number(number, NEGATED),
                _ => "0".into(),
            };
            made.replace_range(token, &changed);
        }
    }
    made
}

/// Change one number or word in `text`, or sometimes `text` as a whole.
pub fn change_text(text: &str, rng: &mut Rng) -> String {
    let found = tokens(text);
    if found.is_empty() || rng.usize(5) == 0 {
        return match rng.usize(6) {
            0 => String::new(),
            1 => format!(" {text}"),
            2 => format!("{text} "),
            3 => format!("{text}{text}"),
            4 => format!("{text}\""),
            _ => "abc".into(),
        };
    }
    let token = found[rng.usize(found.len())].clone();
    let mut made = text.to_owned();
    change_token(&mut made, token, rng.usize(NUMBER_CHANGES * WORD_CHANGES));
    made
}

/// Change the number or word at `at` in the way `kind` picks.
pub fn change_token(text: &mut String, at: Range<usize>, kind: usize) {
    let token = &text[at.clone()];
    let is_number = ends_with_digit(token);
    let is_repeated = if is_number {
        kind % NUMBER_CHANGES == NUMBER_REPEATED
    } else {
        kind % WORD_CHANGES == WORD_REPEATED
    };
    let changed = if is_repeated {
        let Some(sep) = separator(text, &at) else {
            return;
        };
        format!("{token}{sep}{token}")
    } else if is_number {
        change_number(token, kind % NUMBER_CHANGES)
    } else if kind % WORD_CHANGES == NULL_WORD
        && text[..at.start].ends_with('"')
        && text[at.end..].starts_with('"')
    {
        // In JSON, a text becomes null only without its quotes.
        text.replace_range(at.start - 1..at.end + 1, "null");
        return;
    } else {
        change_word(token, kind % WORD_CHANGES)
    };
    text.replace_range(at, &changed);
}

/// What stands between the token at `at` and the next one on its line, or else the one before.
fn separator(text: &str, at: &Range<usize>) -> Option<char> {
    let after = text[at.end..].chars().next();
    let before = text[..at.start].chars().next_back();
    let separates = |character: &char| {
        !character.is_alphanumeric() && !matches!(character, '\r' | '\n' | '"' | '\'')
    };
    after.filter(separates).or(before.filter(separates))
}

/// The numbers (`12`, `-0.5`) and words in `text`. A `-` is a sign only where a number starts,
/// so `2024-01-31` holds three numbers.
pub fn tokens(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut rest = text.char_indices().peekable();
    let mut before = None;
    while let Some((start, first)) = rest.next() {
        let mut end = start + first.len_utf8();
        let mut last = first;
        let follows = |at: usize| text[at..].starts_with(|next: char| next.is_ascii_digit());
        let signed = first == '-' && follows(end) && !before.is_some_and(char::is_alphanumeric);
        if first.is_ascii_digit() || signed {
            let mut fraction = false;
            while let Some((at, next)) = rest.next_if(|&(at, next)| {
                next.is_ascii_digit() || (next == '.' && !fraction && follows(at + 1))
            }) {
                fraction |= next == '.';
                last = next;
                end = at + 1;
            }
            found.push(start..end);
        } else if first.is_alphabetic() {
            while let Some((at, next)) = rest.next_if(|(_, next)| next.is_alphabetic()) {
                last = next;
                end = at + next.len_utf8();
            }
            found.push(start..end);
        }
        before = Some(last);
    }
    found
}

/// A number near `number`, or one that languages treat differently: how they round and divide,
/// how large their numbers get, and which ways to write a number they accept.
pub fn change_number(number: &str, kind: usize) -> String {
    let (sign, digits) = match number.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", number),
    };
    let (whole, fraction) = match digits.split_once('.') {
        Some((whole, fraction)) => (whole, format!(".{fraction}")),
        None => (digits, String::new()),
    };
    let step = |by: i128| {
        let width = whole.len();
        match whole
            .parse::<i128>()
            .ok()
            .and_then(|whole| whole.checked_add(by))
        {
            Some(-1) => format!("-1{fraction}"),
            Some(next) => format!("{sign}{next:0width$}{fraction}"),
            None => format!("{sign}{whole}{whole}{fraction}"),
        }
    };
    match kind {
        0 => "0".into(),
        // Division and remainder of negative numbers go down or towards zero.
        1 if sign.is_empty() => format!("-{digits}"),
        1 => digits.into(),
        // Halves are rounded up, away from zero or to even.
        2 => format!("{sign}{whole}.5"),
        // One more than 32 bits, a double without loss, and 64 bits hold.
        3 => "2147483648".into(),
        4 => "9007199254740993".into(),
        5 => "9223372036854775808".into(),
        6 => step(1),
        7 => step(-1),
        8 if fraction.is_empty() => format!("{number}.0"),
        8 => format!("{sign}{whole}"),
        9 => String::new(),
        10 => format!("{number}abc"),
        11 => format!("{number}0"),
        12 => "1".into(),
        13 => "-0".into(),
        14 => format!("{sign}0{digits}"),
        15 => format!("{sign}{whole}e3"),
        16 => format!("+{digits}"),
        17 => format!(" {number}"),
        18 => "1_000".into(),
        19 => "0x10".into(),
        20 => "NaN".into(),
        21 => "1e400".into(),
        22 => format!("{sign}{whole},5"),
        23 => ".5".into(),
        24 => "0.1".into(),
        // Exactly between two numbers with two decimals, and not quite.
        25 => "0.125".into(),
        26 => "1.005".into(),
        // A digit, but not an ASCII one.
        27 => "٣".into(),
        // One digit less: sorted as text, 95 comes after 120.
        _ => format!(
            "{sign}{}{fraction}",
            &whole[..whole.len().saturating_sub(1)]
        ),
    }
}

/// A word that languages treat differently: how they count characters, change their case, and
/// split at spaces.
pub fn change_word(word: &str, kind: usize) -> String {
    match kind {
        0 => String::new(),
        // Length 1, 2 or 4, counted in characters, UTF-16 or bytes.
        1 => format!("{word}😀"),
        2 => format!("{word}é"),
        3 => word.to_uppercase(),
        4 => word.to_lowercase(),
        // The same letter as `é`, written as two characters.
        5 => format!("{word}e\u{301}"),
        // Their other case has another length.
        6 => format!("{word}İß"),
        7 => format!("{word}\u{a0}{word}"),
        8 => format!("{word}{word}"),
        9 => word.chars().take(1).collect(),
        10 => "0".into(),
        NULL_WORD => "null".into(),
        12 => "é".into(),
        _ => "True".into(),
    }
}

/// Change which lines there are, how they end, or put something in line `index` that languages
/// read differently.
pub fn change_lines(text: &str, kind: usize, index: usize) -> Vec<u8> {
    let mut lines: Vec<_> = text.split_inclusive('\n').collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let index = index.min(lines.len() - 1);
    let line = lines[index];
    let end = line.trim_end_matches(['\r', '\n']).len();
    let with = |before: &str, after: &str| {
        let (line, end) = line.split_at(end);
        format!("{before}{line}{after}{end}")
    };
    let changed;
    match kind {
        0 => return text.replace("\r\n", "\n").replace('\n', "\r\n").into(),
        1 => {
            return match text.strip_suffix('\n') {
                Some(text) => text.into(),
                None => format!("{text}\n").into(),
            };
        }
        2 => lines.insert(index, "\n"),
        3 => return Vec::new(),
        4 => drop(lines.remove(index)),
        5 => lines.insert(index, line),
        6 => lines.swap(0, index),
        7 => return format!("\u{feff}{text}").into(),
        8 => {
            changed = with("  ", "\t");
            lines[index] = &changed;
        }
        9 => {
            changed = with("\0", "");
            lines[index] = &changed;
        }
        // Some languages end a line at these too.
        10 => {
            changed = with("", "\u{2028}x\x0cx\rx");
            lines[index] = &changed;
        }
        11 => return text.replace(' ', "\t").into(),
        // More lines, so that sorting and grouping have something to do.
        12 => {
            let end = if text.ends_with('\n') { "" } else { "\n" };
            return format!("{text}{end}").repeat(8).into();
        }
        13 => lines.swap(index, index.saturating_sub(1)),
        // Longer than the buffer some programs read a line into.
        14 => {
            changed = with("", &"x".repeat(70_000));
            lines[index] = &changed;
        }
        // Not UTF-8.
        _ => return [text.as_bytes(), b"\xff"].concat(),
    }
    lines.concat().into()
}

/// Flip a bit, truncate, or remove a byte from non-UTF-8 bytes.
pub fn change_bytes(mut bytes: Vec<u8>, rng: &mut Rng) -> Vec<u8> {
    if bytes.is_empty() {
        return vec![0];
    }
    let index = rng.usize(bytes.len());
    match rng.usize(3) {
        0 => bytes[index] ^= 1 << rng.usize(8),
        1 => bytes.truncate(index),
        _ => drop(bytes.remove(index)),
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use ata_types::json::serde_json::json;

    fn test_producer() -> ProducerIdentity {
        ProducerIdentity {
            name: DEFAULT_PRODUCER_NAME.into(),
            version: DEFAULT_PRODUCER_VERSION.into(),
            digest: format!("sha256:{}", "a".repeat(64)),
        }
    }

    #[test]
    fn http_request_preserves_methods_binds_placeholders_and_headers() {
        let seed = Scenario::from_body(json!({
            "steps": [
                {
                    "action": "request",
                    "input": {
                        "$map": [
                            ["method", "POST"],
                            ["path", "/drafts?limit=10"],
                            ["headers", {"$map": [["content-type", "application/json"], ["x-tag", "v1"]]}],
                            ["body", {"$map": [["title", "Hello"], ["count", 5]]}],
                            ["bind", {"$map": [["draft", ["id"]]]}]
                        ]
                    }
                },
                {
                    "action": "request",
                    "input": {
                        "$map": [
                            ["method", "GET"],
                            ["path", "/drafts/{draft}"]
                        ]
                    }
                }
            ],
            "points": {
                "created": {"after_step": 0, "components": ["result"]},
                "read": {"after_step": 1, "components": ["result"]}
            }
        }))
        .unwrap();

        let generated = generate(&[seed], 40, 42, test_producer(), &BTreeSet::new());
        assert_eq!(generated.len(), 40);
        for scenario in &generated {
            let steps = scenario.body["steps"].as_array().unwrap();
            let s0 = Value::from_json(&steps[0]["input"]).unwrap();
            let Data::Map(m0) = s0.data else {
                panic!("map");
            };
            assert!(matches!(&m0[0].1.data, Data::String(m) if m == "POST"));
            let Data::String(path0) = &m0[1].1.data else {
                panic!("path");
            };
            assert!(path0.starts_with("/drafts?limit="), "{path0}");
            let Data::Map(headers) = &m0[2].1.data else {
                panic!("headers");
            };
            assert!(matches!(&headers[0].1.data, Data::String(ct) if ct == "application/json"));
            // Bind preserved verbatim.
            assert!(matches!(&m0[4].0.data, Data::String(k) if k == "bind"));
            let s1 = Value::from_json(&steps[1]["input"]).unwrap();
            let Data::Map(m1) = s1.data else {
                panic!("map");
            };
            assert!(matches!(&m1[0].1.data, Data::String(m) if m == "GET"));
            assert!(matches!(&m1[1].1.data, Data::String(p) if p == "/drafts/{draft}"));
        }
    }

    #[test]
    fn http_numeric_path_segment_is_varied_without_breaking_route() {
        let seed = Scenario::from_body(json!({
            "steps": [{
                "action": "request",
                "input": {
                    "$map": [
                        ["method", "GET"],
                        ["path", "/drafts/42"]
                    ]
                }
            }],
            "points": {"done": {"after_step": 0, "components": ["result"]}}
        }))
        .unwrap();

        let generated = generate(&[seed], 15, 7, test_producer(), &BTreeSet::new());
        assert_eq!(generated.len(), 15);
        for scenario in &generated {
            let input = Value::from_json(&scenario.body["steps"][0]["input"]).unwrap();
            let Data::Map(entries) = input.data else {
                panic!("map");
            };
            assert!(matches!(&entries[0].1.data, Data::String(m) if m == "GET"));
            let Data::String(path) = &entries[1].1.data else {
                panic!("path");
            };
            assert!(path.starts_with("/drafts/"), "{path}");
            assert_ne!(path, "/drafts/42");
        }
    }

    #[test]
    fn command_auto_varies_values_and_respects_fixed_subcommand_and_files() {
        let seed = Scenario::from_body(json!({
            "steps": [{
                "action": "run",
                "input": {
                    "$map": [
                        ["args", ["eval", "--flag", "rules.txt", "42"]],
                        ["files", {"$map": [["rules.txt", {"$bytes": "YWxsb3cgMTAuMC4wLjAvOAo="}]]}]
                    ]
                }
            }],
            "points": {"done": {"after_step": 0, "components": ["stdout", "exit_code"]}}
        }))
        .unwrap();

        let mut marks = BTreeMap::new();
        marks.insert(
            seed.scenario_id.clone(),
            RunMarks {
                fixed_args: BTreeSet::from([3]),
                ..RunMarks::default()
            },
        );
        let generated = generate_with_marks(
            std::slice::from_ref(&seed),
            12,
            99,
            test_producer(),
            &BTreeSet::new(),
            &marks,
        );
        assert_eq!(generated.len(), 12);
        for scenario in &generated {
            let input = Value::from_json(&scenario.body["steps"][0]["input"]).unwrap();
            let Data::Map(entries) = input.data else {
                panic!("map");
            };
            let Data::List(args) = &entries[0].1.data else {
                panic!("args");
            };
            // Subcommand, flag, filename matching `files`, and explicitly fixed arg all stay fixed!
            assert!(matches!(&args[0].data, Data::String(s) if s == "eval"));
            assert!(matches!(&args[1].data, Data::String(s) if s == "--flag"));
            assert!(matches!(&args[2].data, Data::String(s) if s == "rules.txt"));
            assert!(matches!(&args[3].data, Data::String(s) if s == "42"));
            // Only the file content changed.
            let Data::Map(files) = &entries[1].1.data else {
                panic!("files");
            };
            assert!(matches!(&files[0].0.data, Data::String(s) if s == "rules.txt"));
            assert!(
                matches!(&files[0].1.data, Data::Bytes(b) if b.as_slice() != b"allow 10.0.0.0/8\n")
            );
        }
    }

    #[test]
    fn function_call_and_generic_profiles_preserve_structure() {
        let seed = Scenario::from_body(json!({
            "steps": [{
                "action": "call",
                "input": {
                    "$map": [
                        ["fn", "add"],
                        ["args", [1, "hello"]],
                        ["kwargs", {"$map": [["strict", true]]}]
                    ]
                }
            }],
            "points": {"after-call": {"after_step": 0, "components": ["result"]}}
        }))
        .unwrap();

        let generated = generate(&[seed], 10, 12345, test_producer(), &BTreeSet::new());
        assert_eq!(generated.len(), 10);
        for s in &generated {
            let input = Value::from_json(&s.body["steps"][0]["input"]).unwrap();
            let Data::Map(entries) = input.data else {
                panic!("map");
            };
            assert!(matches!(&entries[0].1.data, Data::String(s) if s == "add"));
            let Data::List(args) = &entries[1].1.data else {
                panic!("args");
            };
            assert_eq!(args.len(), 2);
        }
    }
}
