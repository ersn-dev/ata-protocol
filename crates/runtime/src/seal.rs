//! Fuzzed-scenario sealing: record-time auto-sealing and `ata seal`, double-running
//! candidates on the original side and keeping only complete, deterministic ones.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ata_host::{
    Tool,
    fuzzer::{self, DEFAULT_FUZZER_NAME, DEFAULT_FUZZER_VERSION},
    host_identity_digest,
};
use ata_kernel::Kernel;
use ata_types::{
    api::{
        ApiError, ErrorCode, KernelApi, RecordRequest, RecordResponse, SealRequest, SealResponse,
        UnitRequest, UserDecisionApi,
    },
    scenario::{PointObservation, ProducerIdentity, Scenario},
    sealed::{BaselineKind, SealedEntry},
    sides::OriginalSide,
    state::Session,
};

use crate::{Runtime, open::kernel_for_tool, side_error, store_for, tool_session};

/// Default sealed pool target count per unit.
pub const DEFAULT_SEAL_COUNT: usize = 80;

/// Default record-time sealing budget per unit.
pub const DEFAULT_SEAL_BUDGET: Duration = Duration::from_secs(30);

/// Options controlling baseline recording and automatic sealing on [`Runtime::record_with_options`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordOptions {
    /// Target number of fuzzed scenarios to auto-seal per newly recorded unit (`0` skips sealing).
    pub seal_count: usize,
    /// Per-unit time budget for automatic sealing.
    pub seal_budget: Duration,
}

impl Default for RecordOptions {
    fn default() -> Self {
        Self {
            seal_count: DEFAULT_SEAL_COUNT,
            seal_budget: DEFAULT_SEAL_BUDGET,
        }
    }
}

/// Outcome of [`Runtime::record_with_options`], combining optional auto-discovery,
/// baseline recording, and per-unit auto-sealing results.
#[derive(Debug)]
pub struct RecordRun {
    /// Number of units discovered if `record` auto-ran discovery on an empty session.
    pub auto_discovered: Option<usize>,
    /// Kernel record response.
    pub response: RecordResponse,
    /// Best-effort auto-sealing outcome for each newly recorded unit, in recording order.
    pub seals: Vec<(String, Result<SealUnitReport, ApiError>)>,
}

/// Summary of sealing fuzzed scenarios for one unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealUnitReport {
    /// Kernel seal response.
    pub response: SealResponse,
    /// Candidates dropped in run 1 due to failures, crashes, timeouts, or incomplete observations.
    pub dropped_failures: u64,
    /// Candidates dropped in run 2 because the two runs disagreed (nondeterminism).
    pub dropped_nondeterministic: u64,
    /// Whether sealing stopped because the time budget was reached.
    pub budget_reached: bool,
}

impl Runtime {
    /// Record baselines with explicit auto-sealing options, returning discovery and sealing details.
    pub fn record_with_options(
        &mut self,
        request: RecordRequest,
        options: RecordOptions,
    ) -> Result<RecordRun, ApiError> {
        let auto_discovered = if !self.kernel.has_discovered_units()? {
            Some(self.kernel.discover()?.units.len())
        } else {
            None
        };
        let response = self.kernel.record(request)?;
        let mut seals = Vec::new();
        if options.seal_count > 0 && !response.recorded.is_empty() {
            // When bound to the agent channel, use a local non-agent kernel for automatic sealing
            // so direct agent-channel `seal`/`seal_info` calls stay blocked.
            let mut local_seal_kernel = self.agent_channel.then(|| {
                let store = store_for(self.root.clone(), &self.config);
                kernel_for_tool(store, &self.root, &self.workspace, &self.tool)
            });
            for entry in &response.recorded {
                let seal_kernel = local_seal_kernel.as_mut().unwrap_or(&mut self.kernel);
                let result = Self::seal_unit_with_kernel(
                    seal_kernel,
                    &self.tool,
                    &self.session,
                    &self.root,
                    &self.workspace,
                    &entry.unit,
                    options.seal_count,
                    None,
                    options.seal_budget,
                );
                seals.push((entry.unit.clone(), result));
            }
        }
        Ok(RecordRun {
            auto_discovered,
            response,
            seals,
        })
    }

    /// Generate, double-run filter, and seal fuzzed scenarios for `unit` against its active `B0`.
    pub fn seal_unit(
        &mut self,
        unit: &str,
        count: usize,
        seed: Option<u64>,
        budget: Duration,
    ) -> Result<SealUnitReport, ApiError> {
        Self::seal_unit_with_kernel(
            &mut self.kernel,
            &self.tool,
            &self.session,
            &self.root,
            &self.workspace,
            unit,
            count,
            seed,
            budget,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn seal_unit_with_kernel(
        kernel: &mut Kernel,
        tool: &Tool,
        session: &Session,
        root: &Path,
        workspace: &Path,
        unit: &str,
        count: usize,
        seed: Option<u64>,
        budget: Duration,
    ) -> Result<SealUnitReport, ApiError> {
        let info = kernel.seal_info(UnitRequest {
            unit: unit.to_owned(),
        })?;
        let mut original = tool.original(tool_session(root, workspace, &session.target));
        let current_rev = original
            .revision(unit.to_owned(), info.source.clone())
            .map_err(|err| side_error(session.tool_reference(), None, err))?;
        if current_rev != info.revision {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!(
                    "original revision {current_rev} does not match active baseline revision {}",
                    info.revision
                ),
            });
        }
        let current_commands = original
            .required_commands(&info.source)
            .map_err(|err| side_error(session.tool_reference(), None, err))?;
        if let Some(name) = info
            .required_commands
            .keys()
            .chain(current_commands.keys())
            .find(|name| info.required_commands.get(*name) != current_commands.get(*name))
        {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!(
                    "source prerequisite {name:?} does not match the active baseline's recorded stdout"
                ),
            });
        }
        if count == 0 || info.scenarios.is_empty() {
            let response = kernel.seal(SealRequest {
                unit: unit.to_owned(),
                entries: Vec::new(),
            })?;
            return Ok(SealUnitReport {
                response,
                dropped_failures: 0,
                dropped_nondeterministic: 0,
                budget_reached: false,
            });
        }
        let host_digest = host_identity_digest()
            .or_else(|_| {
                let current = env::current_exe().map_err(|err| err.to_string())?;
                let file = fs::File::open(&current).map_err(|err| err.to_string())?;
                ata_types::json::reader_digest(file).map_err(|err| err.to_string())
            })
            .map_err(|msg| ApiError {
                code: ErrorCode::StorageFailure,
                message: format!("cannot compute host fuzzer identity: {msg}"),
            })?;
        let producer = ProducerIdentity {
            name: DEFAULT_FUZZER_NAME.to_owned(),
            version: DEFAULT_FUZZER_VERSION.to_owned(),
            digest: host_digest,
        };
        let base_seed = seed.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(1, |d| d.as_nanos() as u64)
        });
        let started = Instant::now();
        let mut exclude_ids: BTreeSet<String> = info.known_ids;
        let mut collected: Vec<SealedEntry> = Vec::new();
        let mut dropped_failures = 0u64;
        let mut dropped_nondeterministic = 0u64;
        let mut budget_reached = false;
        let mut round = 0u64;
        const BATCH_SIZE: usize = 20;
        const MAX_ROUNDS: u64 = 16;

        while collected.len() < count && round < MAX_ROUNDS {
            if started.elapsed() >= budget {
                budget_reached = true;
                break;
            }
            let remaining_needed = count - collected.len();
            let batch_target = remaining_needed.min(BATCH_SIZE);
            let round_seed = base_seed.wrapping_add(round.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            round += 1;

            let candidates = fuzzer::generate(
                &info.scenarios,
                batch_target,
                round_seed,
                producer.clone(),
                &exclude_ids,
            );
            if candidates.is_empty() {
                break;
            }
            for candidate in &candidates {
                exclude_ids.insert(candidate.scenario_id.clone());
            }

            // Run 1: drop candidates that fail, crash, time out, or lack complete observations.
            let (rev1, reply1) = match original.run_scenarios(
                unit.to_owned(),
                info.source.clone(),
                candidates.clone(),
            ) {
                Ok(res) => res,
                Err(_) => {
                    dropped_failures += candidates.len() as u64;
                    continue;
                }
            };
            if rev1 != info.revision {
                return Err(ApiError {
                    code: ErrorCode::InvalidRequest,
                    message: "original revision changed while sealing".into(),
                });
            }
            let (survivors, run1_obs, run1_dropped) =
                extract_complete_observations(&candidates, reply1);
            dropped_failures += run1_dropped;
            if survivors.is_empty() {
                continue;
            }
            if started.elapsed() >= budget {
                budget_reached = true;
                break;
            }

            // Run 2: only run survivors; keep candidates whose two runs agree canonically.
            let (rev2, reply2) = match original.run_scenarios(
                unit.to_owned(),
                info.source.clone(),
                survivors.clone(),
            ) {
                Ok(res) => res,
                Err(_) => {
                    dropped_failures += survivors.len() as u64;
                    continue;
                }
            };
            if rev2 != info.revision {
                return Err(ApiError {
                    code: ErrorCode::InvalidRequest,
                    message: "original revision changed while sealing".into(),
                });
            }
            let (survivors2, run2_obs, run2_dropped) =
                extract_complete_observations(&survivors, reply2);
            dropped_failures += run2_dropped;

            for scenario in survivors2 {
                if collected.len() >= count {
                    break;
                }
                let Some(obs1) = run1_obs.get(&scenario.scenario_id) else {
                    continue;
                };
                let Some(obs2) = run2_obs.get(&scenario.scenario_id) else {
                    continue;
                };
                if observations_equal(obs1, obs2) {
                    collected.push(SealedEntry {
                        scenario,
                        baseline_kind: BaselineKind::Reproduced,
                        observations: obs1.clone(),
                    });
                } else {
                    dropped_nondeterministic += 1;
                }
            }
        }

        let response = kernel.seal(SealRequest {
            unit: unit.to_owned(),
            entries: collected,
        })?;
        Ok(SealUnitReport {
            response,
            dropped_failures,
            dropped_nondeterministic,
            budget_reached,
        })
    }
}

fn extract_complete_observations(
    scenarios: &[Scenario],
    reply: ata_types::scenario::ExecutionReply,
) -> (Vec<Scenario>, BTreeMap<String, Vec<PointObservation>>, u64) {
    let failed_ids: BTreeSet<String> = reply.failures.into_iter().map(|f| f.scenario_id).collect();
    let mut by_key: BTreeMap<(String, String), PointObservation> = BTreeMap::new();
    let mut duplicate_ids: BTreeSet<String> = BTreeSet::new();
    for mut record in reply.observations {
        if record.restore_received().is_err() {
            duplicate_ids.insert(record.scenario_id);
            continue;
        }
        let scenario_id = record.scenario_id.clone();
        let key = (scenario_id.clone(), record.point.clone());
        if by_key.insert(key, record).is_some() {
            duplicate_ids.insert(scenario_id);
        }
    }
    let mut survivors = Vec::new();
    let mut grouped: BTreeMap<String, Vec<PointObservation>> = BTreeMap::new();
    let mut dropped = 0u64;
    for scenario in scenarios {
        if failed_ids.contains(&scenario.scenario_id)
            || duplicate_ids.contains(&scenario.scenario_id)
        {
            dropped += 1;
            continue;
        }
        let mut obs = Vec::new();
        let mut ok = true;
        for decl in scenario.points() {
            let Some(record) = by_key.remove(&(scenario.scenario_id.clone(), decl.name.clone()))
            else {
                ok = false;
                break;
            };
            if !record.observation.has_exactly(&decl.components) {
                ok = false;
                break;
            }
            obs.push(record);
        }
        if ok {
            grouped.insert(scenario.scenario_id.clone(), obs);
            survivors.push(scenario.clone());
        } else {
            dropped += 1;
        }
    }
    (survivors, grouped, dropped)
}

fn observations_equal(a: &[PointObservation], b: &[PointObservation]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.embedded_json() == y.embedded_json())
}
