//! Makes sealed inputs for the final check: varies known inputs and keeps those that the original
//! answers completely and in the same way twice.

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use ata_host::{
    host_identity_digest,
    multiply::{self, DEFAULT_PRODUCER_NAME, DEFAULT_PRODUCER_VERSION, RunMarks},
};
use ata_kernel::compare::BuiltinComparator;
use ata_types::{
    compare::{Comparator as _, CompareRequest, PlannedPoint},
    contract::Contract,
    json::reader_digest,
    scenario::{ExecutionReply, PointObservation, ProducerIdentity, Scenario},
    sealed::{BaselineKind, SealedEntry},
    sides::{MadeBatch, MadeFrom, MakeBatch, OriginalSide, SealedInputs, SideError},
};

/// How long one check may go on making inputs beyond the minimum, over all its units.
pub const DEFAULT_CHECK_BUDGET: Duration = Duration::from_secs(30);

/// The most inputs in one batch, unless the minimum is higher.
const DEFAULT_MAXIMUM: usize = 200;

/// When to stop making one batch, even below the minimum.
const DEFAULT_HARD_STOP: Duration = Duration::from_secs(5 * 60);

/// The most candidates to try for each input a batch needs.
const DEFAULT_CANDIDATES_PER_INPUT: usize = 10;

/// The most candidates in one round.
const ROUND: usize = 20;

/// How many candidates to ask for, at least, before an empty answer means that there are none.
const LAST_ASK: usize = 64;

/// The time that one check has for making inputs beyond the minimum. Clones share it.
#[derive(Debug, Clone)]
pub struct CheckBudget(Rc<Cell<Duration>>);

impl CheckBudget {
    /// A budget of `time` for one whole check.
    pub fn new(time: Duration) -> Self {
        Self(Rc::new(Cell::new(time)))
    }

    /// Give this budget and all its clones `time` again, for a new check.
    pub(crate) fn renew(&self, time: Duration) {
        self.0.set(time);
    }

    /// How many candidates fit into what is left when `tried` ones took `time`.
    fn fitting(&self, tried: usize, time: Duration) -> usize {
        let fitting = self.0.get().as_nanos() * tried as u128 / time.as_nanos().max(1);
        usize::try_from(fitting).unwrap_or(usize::MAX)
    }

    fn spend(&self, time: Duration) {
        self.0.set(self.0.get().saturating_sub(time));
    }
}

impl Default for CheckBudget {
    fn default() -> Self {
        Self::new(DEFAULT_CHECK_BUDGET)
    }
}

/// Limits for making one batch.
#[derive(Debug, Clone)]
pub struct MakeLimits {
    /// The most inputs in one batch, unless the minimum is higher.
    pub maximum: usize,
    /// When to stop, even below the minimum. A run that has started is not cut off.
    pub hard_stop: Duration,
    /// The most candidates to try for each needed input: the minimum needs its own number of
    /// inputs, and after it `maximum` counts.
    pub candidates_per_input: usize,
}

impl Default for MakeLimits {
    fn default() -> Self {
        Self {
            maximum: DEFAULT_MAXIMUM,
            hard_stop: DEFAULT_HARD_STOP,
            candidates_per_input: DEFAULT_CANDIDATES_PER_INPUT,
        }
    }
}

/// Configuration for running registered custom generators during `MadeFrom::Generator` batches.
struct GeneratorConfig {
    root: PathBuf,
    generators: BTreeMap<String, Vec<String>>,
    allow_plain_cli: bool,
    timeout: Duration,
    memory_mb: u64,
}

/// Makes sealed inputs with the built-in fuzzer or registered custom generators and two runs on
/// the original.
pub struct InputMaker {
    original: Box<dyn OriginalSide>,
    budget: CheckBudget,
    limits: MakeLimits,
    /// Optional caller-declared `fixed` / `vary` marks keyed by `scenario_id`.
    marks: BTreeMap<String, RunMarks>,
    /// Optional registered custom generators for `MadeFrom::Generator` batches.
    generators: Option<GeneratorConfig>,
    /// Computed once, because it reads a whole executable.
    producer: Option<ProducerIdentity>,
}

impl InputMaker {
    /// Make inputs with `original`. Makers of the same check get clones of one `budget`.
    pub fn new(original: Box<dyn OriginalSide>, budget: CheckBudget, limits: MakeLimits) -> Self {
        Self {
            original,
            budget,
            limits,
            marks: BTreeMap::new(),
            generators: None,
            producer: None,
        }
    }

    /// Respect caller-declared `RunMarks` (`fixed` / `vary`) keyed by `scenario_id`.
    pub fn with_marks(mut self, marks: BTreeMap<String, RunMarks>) -> Self {
        self.marks = marks;
        self
    }

    /// Configure registered custom generators for `MadeFrom::Generator` batches.
    pub fn with_generators(
        mut self,
        root: PathBuf,
        generators: BTreeMap<String, Vec<String>>,
        allow_plain_cli: bool,
        timeout: Duration,
        memory_mb: u64,
    ) -> Self {
        self.generators = Some(GeneratorConfig {
            root,
            generators,
            allow_plain_cli,
            timeout,
            memory_mb,
        });
        self
    }

    fn producer(&mut self) -> Result<ProducerIdentity, SideError> {
        if let Some(producer) = &self.producer {
            return Ok(producer.clone());
        }
        let digest = host_identity_digest()
            .or_else(|_| {
                let current = env::current_exe().map_err(|err| err.to_string())?;
                let file = fs::File::open(&current).map_err(|err| err.to_string())?;
                reader_digest(file).map_err(|err| err.to_string())
            })
            .map_err(|err| failure(format!("cannot compute host fuzzer identity: {err}")))?;
        let producer = ProducerIdentity {
            name: DEFAULT_PRODUCER_NAME.to_owned(),
            version: DEFAULT_PRODUCER_VERSION.to_owned(),
            digest,
        };
        Ok(self.producer.insert(producer).clone())
    }

    /// Up to `wanted` new inputs; none only when no more can be made.
    fn candidates(
        &mut self,
        inputs: &[Scenario],
        wanted: usize,
        seen: &BTreeSet<String>,
    ) -> Result<Vec<Scenario>, SideError> {
        let producer = self.producer()?;
        let ask = |count| {
            multiply::generate_secret_with_marks(inputs, count, producer.clone(), seen, &self.marks)
                .map_err(|err| failure(err.message))
        };
        let mut found = ask(wanted)?;
        if found.is_empty() {
            // The fuzzer varies inputs picked by chance and makes a limited number of attempts
            // for each candidate asked for. A small request can miss the few inputs that are
            // left, so only an empty answer to a large one counts.
            found = ask(inputs.len().max(LAST_ASK))?;
            found.truncate(wanted);
        }
        Ok(found)
    }

    /// Run `scenarios` on the original and return those it answered completely, each with its
    /// records in point order. A run that fails as a whole answers none.
    fn run(
        &mut self,
        request: &MakeBatch,
        scenarios: Vec<Scenario>,
    ) -> Result<Vec<(Scenario, Vec<PointObservation>)>, SideError> {
        let Ok((revision, reply)) = self.original.run_scenarios(
            request.unit.clone(),
            request.source.clone(),
            scenarios.clone(),
        ) else {
            return Ok(Vec::new());
        };
        require_revision(request, &revision)?;
        Ok(complete(scenarios, reply))
    }

    /// Run `candidates` twice and add the results to `batch`.
    fn round(
        &mut self,
        request: &MakeBatch,
        candidates: Vec<Scenario>,
        batch: &mut MadeBatch,
    ) -> Result<(), SideError> {
        let tried = candidates.len();
        let first = self.run(request, candidates)?;
        batch.failed += (tried - first.len()) as u64;
        if first.is_empty() {
            return Ok(());
        }
        let again = first.iter().map(|(scenario, _)| scenario.clone()).collect();
        let mut second: BTreeMap<String, Vec<PointObservation>> = self
            .run(request, again)?
            .into_iter()
            .map(|(scenario, records)| (scenario.scenario_id, records))
            .collect();
        for (scenario, observations) in first {
            let Some(repeated) = second.remove(&scenario.scenario_id) else {
                batch.failed += 1;
                continue;
            };
            if reproduces(&request.contract, &observations, repeated) {
                batch.entries.push(SealedEntry {
                    scenario,
                    baseline_kind: BaselineKind::Reproduced,
                    observations,
                });
            } else {
                batch.changing += 1;
            }
        }
        Ok(())
    }
    /// Run registered custom generators for `request.unit` across rounds, filtering each round
    /// with two runs on the original.
    fn make_from_generators(&mut self, mut request: MakeBatch) -> Result<MadeBatch, SideError> {
        let started = Instant::now();
        let revision = self
            .original
            .revision(request.unit.clone(), request.source.clone())?;
        require_revision(&request, &revision)?;

        let Some(cfg) = self.generators.as_ref() else {
            return Ok(MadeBatch {
                exhausted: true,
                ..MadeBatch::default()
            });
        };
        let Some(commands) = cfg
            .generators
            .get(&request.unit)
            .filter(|list| !list.is_empty())
        else {
            return Ok(MadeBatch {
                exhausted: true,
                ..MadeBatch::default()
            });
        };
        let root = cfg.root.clone();
        let commands = commands.clone();
        let allow_plain_cli = cfg.allow_plain_cli;
        let timeout = cfg.timeout;
        let memory_mb = cfg.memory_mb;

        let minimum = usize::try_from(request.minimum).unwrap_or(usize::MAX);
        let maximum = self.limits.maximum.max(minimum);
        let mut seen = std::mem::take(&mut request.known_ids);
        let mut tried = 0;
        let mut making = Duration::ZERO;
        let mut batch = MadeBatch::default();
        let mut rr_offset = 0;
        let mut unseen_initial: BTreeSet<usize> = (0..commands.len()).collect();

        loop {
            let kept = batch.entries.len();
            let beyond_minimum = kept >= minimum;
            let needed = if beyond_minimum { maximum } else { minimum };
            let attempts = needed.saturating_mul(self.limits.candidates_per_input);
            if kept >= needed || tried >= attempts || started.elapsed() >= self.limits.hard_stop {
                break;
            }
            let mut wanted = (needed - kept).min(attempts - tried).min(ROUND);
            if beyond_minimum {
                wanted = wanted.min(self.budget.fitting(tried, making));
                if wanted == 0 {
                    break;
                }
            }
            let round_started = Instant::now();
            let candidates = run_generator_round(
                &commands,
                &root,
                wanted,
                &seen,
                allow_plain_cli,
                timeout,
                memory_mb,
                &mut rr_offset,
                &mut unseen_initial,
            )?;
            let candidates = if candidates.is_empty() {
                let mut retry = run_generator_round(
                    &commands,
                    &root,
                    LAST_ASK.max(wanted),
                    &seen,
                    allow_plain_cli,
                    timeout,
                    memory_mb,
                    &mut rr_offset,
                    &mut unseen_initial,
                )?;
                retry.truncate(wanted);
                retry
            } else {
                candidates
            };
            if candidates.is_empty() {
                batch.exhausted = true;
                break;
            }
            tried += candidates.len();
            seen.extend(candidates.iter().map(|c| c.scenario_id.clone()));
            self.round(&request, candidates, &mut batch)?;
            let took = round_started.elapsed();
            making += took;
            if beyond_minimum {
                self.budget.spend(took);
            }
        }
        Ok(batch)
    }
}

impl SealedInputs for InputMaker {
    fn has_generators(&self, unit: &str) -> bool {
        self.generators
            .as_ref()
            .and_then(|cfg| cfg.generators.get(unit))
            .is_some_and(|list| !list.is_empty())
    }

    fn make(&mut self, mut request: MakeBatch) -> Result<MadeBatch, SideError> {
        if request.made_from == MadeFrom::Generator {
            return self.make_from_generators(request);
        }
        let started = Instant::now();
        let revision = self
            .original
            .revision(request.unit.clone(), request.source.clone())?;
        require_revision(&request, &revision)?;

        // Before the first round is timed, because it can read a whole executable.
        self.producer()?;

        let minimum = usize::try_from(request.minimum).unwrap_or(usize::MAX);
        let maximum = self.limits.maximum.max(minimum);
        let mut seen = std::mem::take(&mut request.known_ids);
        let mut tried = 0;
        let mut making = Duration::ZERO;
        let mut batch = MadeBatch::default();
        loop {
            let kept = batch.entries.len();
            let beyond_minimum = kept >= minimum;
            let needed = if beyond_minimum { maximum } else { minimum };
            let attempts = needed.saturating_mul(self.limits.candidates_per_input);
            if kept >= needed || tried >= attempts || started.elapsed() >= self.limits.hard_stop {
                break;
            }
            let mut wanted = (needed - kept).min(attempts - tried).min(ROUND);
            if beyond_minimum {
                wanted = wanted.min(self.budget.fitting(tried, making));
                if wanted == 0 {
                    break;
                }
            }
            let round_started = Instant::now();
            let candidates = self.candidates(&request.inputs, wanted, &seen)?;
            if candidates.is_empty() {
                batch.exhausted = true;
                break;
            }
            tried += candidates.len();
            seen.extend(candidates.iter().map(|c| c.scenario_id.clone()));
            self.round(&request, candidates, &mut batch)?;
            // What counts towards the shared budget: the whole time of each round that starts
            // with the minimum already reached, for making the candidates, both runs and the
            // comparison. The revision check and all rounds up to the minimum are free. Each
            // counted round is sized to fit into the budget at the average time per candidate
            // so far. It is not cut off, so it goes over when its candidates are slower.
            let took = round_started.elapsed();
            making += took;
            if beyond_minimum {
                self.budget.spend(took);
            }
        }
        Ok(batch)
    }
}

fn failure(message: String) -> SideError {
    SideError { message }
}

fn random_seed() -> Result<u64, SideError> {
    let mut bytes = [0u8; 8];
    ata_host::store::entropy(&mut bytes).map_err(|err| failure(err.message))?;
    Ok(u64::from_le_bytes(bytes))
}

#[allow(clippy::too_many_arguments)]
fn run_generator_round(
    commands: &[String],
    root: &Path,
    wanted: usize,
    seen: &BTreeSet<String>,
    allow_plain_cli: bool,
    timeout: Duration,
    memory_mb: u64,
    rr_offset: &mut usize,
    unseen_initial: &mut BTreeSet<usize>,
) -> Result<Vec<Scenario>, SideError> {
    let count = commands.len();
    let base = wanted / count;
    let rem = wanted % count;
    let start = *rr_offset % count;
    *rr_offset = (start + rem) % count;

    let mut candidates = Vec::new();
    let mut round_seen = BTreeSet::new();

    for offset in 0..count {
        let ask = base + usize::from(offset < rem);
        if ask == 0 {
            continue;
        }
        let idx = (start + offset) % count;
        let cmd = &commands[idx];
        let seed = random_seed()?;
        let produced = crate::generator::run_generator(
            cmd,
            root,
            ask,
            seed,
            allow_plain_cli,
            timeout,
            memory_mb,
        )
        .map_err(failure)?;
        if unseen_initial.remove(&idx) && produced.is_empty() {
            return Err(failure(format!("generator {cmd} printed 0 inputs")));
        }
        for scenario in produced {
            if !seen.contains(&scenario.scenario_id)
                && round_seen.insert(scenario.scenario_id.clone())
            {
                candidates.push(scenario);
            }
        }
    }
    Ok(candidates)
}

fn require_revision(request: &MakeBatch, current: &str) -> Result<(), SideError> {
    if current == request.revision {
        return Ok(());
    }
    Err(failure(format!(
        "original revision {current:?} does not match active baseline revision {:?}",
        request.revision
    )))
}

/// The scenarios with exactly one usable record for each declared point and no other record.
fn complete(
    scenarios: Vec<Scenario>,
    reply: ExecutionReply,
) -> Vec<(Scenario, Vec<PointObservation>)> {
    let mut unusable: BTreeSet<String> =
        reply.failures.into_iter().map(|f| f.scenario_id).collect();
    let mut received: BTreeMap<String, Vec<PointObservation>> = BTreeMap::new();
    for mut record in reply.observations {
        if record.restore_received().is_err() {
            unusable.insert(record.scenario_id);
        } else {
            received
                .entry(record.scenario_id.clone())
                .or_default()
                .push(record);
        }
    }
    scenarios
        .into_iter()
        .filter_map(|scenario| {
            if unusable.contains(&scenario.scenario_id) {
                return None;
            }
            let mut records = received.remove(&scenario.scenario_id)?;
            let points = scenario.points();
            records.sort_by(|a, b| a.point.cmp(&b.point));
            let usable = records.len() == points.len()
                && points.iter().all(|point| {
                    records.iter().any(|record| {
                        record.point == point.name
                            && record.observation.has_exactly(&point.components)
                    })
                });
            usable.then_some((scenario, records))
        })
        .collect()
}

/// Whether `second` repeats `first` by the rules of baseline reproduction: exact, except for
/// what an `excluded` rule covers, and for the value where a `match-type` rule keeps the type.
fn reproduces(
    contract: &Contract,
    first: &[PointObservation],
    second: Vec<PointObservation>,
) -> bool {
    let plan = first
        .iter()
        .map(|record| PlannedPoint {
            scenario_id: record.scenario_id.clone(),
            point: record.point.clone(),
            components: record.observation.names(),
            baseline: Some(record.observation.clone()),
        })
        .collect();
    let report = BuiltinComparator.reproduce(CompareRequest {
        plan,
        contract: contract.clone(),
        reply: Some(ExecutionReply {
            observations: second,
            failures: Vec::new(),
        }),
    });
    report.complete() && report.no_mismatch()
}
