//! The scenario engine command boundary (ADR-018 "Scenario Engine and drivers").
//!
//! A tool can select one of its `components.engines` with `components.engine`. The host
//! then invokes that engine once per side and selection with one engine request on stdin
//! and reads one `{"ok":{"observations":[...],"failures":[...]}}` reply; the engine, not the
//! host, launches and talks to the driver. The reply is decoded exactly like a batch
//! driver's `execute` result, so unknown, repeated or doubly reported scenario ids fail the
//! invocation. The engine also forwards the driver's `initialize` result as
//! `x-driver-initialize`, checked exactly as the built-in exchange checks it. The reply is neither a completeness claim nor a verdict: the kernel still
//! pairs observations with its own case list and compares them.
//!
//! An engine's report is not evidence that the driver ran anything. A driver declaring
//! `x-attempt-log` appends one record per scenario attempt to the file named by
//! `ATA_X_ATTEMPT_LOG`, which the host sets in the engine's environment (the engine launches
//! the driver there). The host refuses a reply whose observations disagree with that log:
//! a scenario run more than once (a hidden retry) or observed without any attempt (a
//! fabrication). The log is driver-side evidence only as far as the engine leaves the
//! variable and the file alone; it is a behavioural check, not an isolation boundary.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ata_types::json::serde_json::{Value as Json, json};

use crate::{
    adapter::Batch,
    driver,
    manifest::{self, Driver, Engine, Manifest},
    operation, wire,
};

const SCHEMA: &str = "urn:ata-protocol:schema:engine-request:0";
const TIMEOUT: Duration = Duration::from_secs(300);
pub(crate) const ATTEMPT_LOG_ENV: &str = "ATA_X_ATTEMPT_LOG";
/// Reply member carrying the driver's `initialize` result (an `x-` extension of ADR-018).
const NEGOTIATION: &str = "x-driver-initialize";

pub(crate) struct Invocation<'a> {
    pub(crate) manifest: &'a Manifest,
    pub(crate) engine: &'a Engine,
    pub(crate) driver: &'a Driver,
    pub(crate) side: &'a str,
    pub(crate) root: &'a Path,
}

impl Invocation<'_> {
    /// Run the engine on the adapter's `execute` parameters and decode its reply.
    pub(crate) fn run(
        &self,
        mut params: Json,
        decode: &dyn Fn(Json) -> Result<Batch, String>,
    ) -> Result<Batch, String> {
        let Self {
            manifest,
            engine,
            driver,
            side,
            root,
        } = *self;
        manifest.ensure_current()?;
        let ids = params["scenarios"]
            .as_array()
            .expect("adapter builds a scenario list")
            .iter()
            .map(|scenario| {
                scenario["scenario_id"]
                    .as_str()
                    .expect("adapter id")
                    .to_owned()
            })
            .collect::<Vec<_>>();
        let (command, cwd) = manifest.driver_launch(driver)?;
        let root = root.to_str().ok_or("driver root must be UTF-8")?;
        let mut request = json!({
            "schema": SCHEMA, "side": side, "slots": engine.slots, "bindings": engine.bindings,
            "driver": {"name": driver.name, "version": driver.version, "execution": "batch",
                "command": command, "cwd": cwd, "root": root,
                "slots": driver.slots, "bindings": driver.bindings},
        });
        request["scenarios"] = params["scenarios"].take();
        let mut process = manifest.engine_command(engine, driver)?;
        let log = driver.attempt_log.then(AttemptLog::create).transpose()?;
        match &log {
            Some(log) => process.env(ATTEMPT_LOG_ENV, &log.0),
            None => process.env_remove(ATTEMPT_LOG_ENV),
        };
        let label = format!("engine {}", engine.name);
        let output = operation::run(&mut process, &label, request, TIMEOUT)?;
        let mut reply = manifest::reply(&label, &output)?;
        // The engine forwards the driver's `initialize` result verbatim, and the host applies
        // the built-in exchange's negotiation check to it. A forged result passes; a driver
        // the manifest does not describe is refused as it would be without an engine.
        let negotiated = reply
            .as_object_mut()
            .and_then(|members| members.remove(NEGOTIATION))
            .ok_or_else(|| format!("{label} reply must forward the driver's {NEGOTIATION}"))?;
        driver::negotiation(&negotiated, &driver.name, &driver.version)
            .map_err(|err| format!("{label}: driver initialize: {err}"))?;
        let batch = decode(reply).map_err(|err| format!("{label} reply: {err}"))?;
        if let Some(log) = log {
            log.check(&ids, &batch)?;
        }
        Ok(batch)
    }
}

/// A fresh, host-owned file the driver appends attempt records to; removed on drop.
struct AttemptLog(PathBuf);

impl AttemptLog {
    fn create() -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "ata-attempts-{}-{}-{nanos}.jsonl",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|err| format!("{}: {err}", path.display()))?;
        Ok(Self(path))
    }

    fn check(&self, ids: &[String], batch: &Batch) -> Result<(), String> {
        let mut attempts = BTreeMap::<String, usize>::new();
        for line in wire::read(&self.0)?.split(|&byte| byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            let record = wire::parse(line).map_err(|err| format!("driver attempt log: {err}"))?;
            let id = wire::text(&record["scenario_id"], "attempt scenario_id")?;
            *attempts.entry(id.to_owned()).or_default() += 1;
        }
        for (id, item) in ids.iter().zip(batch) {
            match attempts.remove(id).unwrap_or(0) {
                0 if matches!(item, Some(Ok(_))) => {
                    return Err(format!(
                        "driver attempt log: scenario {id} was reported observed but never attempted"
                    ));
                }
                0 | 1 => {}
                count => {
                    return Err(format!(
                        "driver attempt log: scenario {id} was attempted {count} times but reported once"
                    ));
                }
            }
        }
        match attempts.into_keys().next() {
            Some(id) => Err(format!(
                "driver attempt log: unassigned scenario {id} was attempted"
            )),
            None => Ok(()),
        }
    }
}

impl Drop for AttemptLog {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
