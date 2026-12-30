//! Built-in language-neutral fuzzer host command (`ata fuzzer default`).

use std::{
    collections::BTreeSet,
    io::{self, BufRead},
    time::{SystemTime, UNIX_EPOCH},
};

use ata_host::{
    host_identity_digest,
    multiply::{self, DEFAULT_PRODUCER_NAME, DEFAULT_PRODUCER_VERSION},
};
use ata_types::{
    api::{ApiError, ErrorCode},
    json::{canonical_json, parse_strict},
    scenario::{ProducerIdentity, Scenario},
};
use clap::Subcommand;

use crate::output::print;

#[derive(Subcommand)]
pub(crate) enum Name {
    /// Mutate canonical scenario JSONL read on stdin and emit fuzzed scenario JSONL on stdout.
    Default {
        /// Maximum number of fuzzed scenarios to emit.
        #[arg(long, default_value_t = 80)]
        count: usize,
        /// Optional deterministic PRNG seed.
        #[arg(long)]
        seed: Option<u64>,
    },
}

pub(crate) fn run(name: Name) -> Result<bool, ApiError> {
    match name {
        Name::Default { count, seed } => run_default(count, seed),
    }
}

fn run_default(count: usize, seed: Option<u64>) -> Result<bool, ApiError> {
    let stdin = io::stdin();
    let mut seeds = Vec::new();
    let mut exclude = BTreeSet::new();
    for (idx, line) in stdin.lock().lines().enumerate() {
        let line = line.map_err(|err| ApiError {
            code: ErrorCode::StorageFailure,
            message: format!("stdin read failed: {err}"),
        })?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let json = parse_strict(trimmed).map_err(|err| ApiError {
            code: ErrorCode::InvalidRequest,
            message: format!("line {}: {err}", idx + 1),
        })?;
        let scenario = Scenario::from_json(&json).map_err(|err| ApiError {
            code: ErrorCode::InvalidRequest,
            message: format!("line {}: {err}", idx + 1),
        })?;
        exclude.insert(scenario.scenario_id.clone());
        seeds.push(scenario);
    }
    let digest = host_identity_digest().map_err(|err| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("cannot compute host fuzzer identity: {err}"),
    })?;
    let producer = ProducerIdentity {
        name: DEFAULT_PRODUCER_NAME.to_owned(),
        version: DEFAULT_PRODUCER_VERSION.to_owned(),
        digest,
    };
    let seed = seed.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64)
    });
    let generated = multiply::generate(&seeds, count, seed, producer, &exclude);
    let mut lines = String::new();
    for scenario in generated {
        let text = canonical_json(&scenario.to_json()).map_err(|err| ApiError {
            code: ErrorCode::StorageFailure,
            message: format!("cannot serialize fuzzed scenario: {err}"),
        })?;
        lines.push_str(&text);
        lines.push('\n');
    }
    print(lines.as_bytes())?;
    Ok(true)
}
