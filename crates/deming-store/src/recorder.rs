//! Writes one run.

use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use deming_core::telemetry::{parse_event, LedgerCheck, Telemetry, SERVER_PREFIX};
use deming_core::{parse_real_progress, Result, RunManifest};
use rusqlite::params;
use serde_json::Value;
use uuid::Uuid;

use crate::sampler::{self, Watched};
use crate::Store;

/// Longest part of a broken line that is stored.
const MAX_LINE: usize = 1000;

/// The experiment cell a run belongs to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunLabel {
    pub cell_id: Option<i64>,
    pub attempt: Option<u32>,
}

/// Records the measurements of one run.
#[derive(Debug, Clone)]
pub struct Recorder {
    store: Store,
    label: RunLabel,
    run_id: Uuid,
    ledgers: Arc<Mutex<LedgerCheck>>,
}

fn json(v: &impl serde::Serialize) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// Name of a plain enum value.
fn name_of(v: &impl serde::Serialize) -> String {
    json(v).trim_matches('"').to_string()
}

impl Recorder {
    pub fn new(store: Store, run_id: Uuid, label: RunLabel) -> Self {
        Self { store, label, run_id, ledgers: Arc::default() }
    }

    fn id(&self) -> String {
        self.run_id.to_string()
    }

    /// The run exists from now on; all other rows refer to it.
    pub async fn begin(&self, name: &str, dir: &Path, at: DateTime<Utc>) {
        let (id, l, name, dir) = (self.id(), self.label, name.to_string(), dir.to_string_lossy().into_owned());
        self.store
            .push(move |c| {
                c.prepare_cached(
                    "INSERT INTO runs (id, cell_id, attempt, name, status, started_at, dir) VALUES (?1,?2,?3,?4,'running',?5,?6)",
                )?
                .execute(params![id, l.cell_id, l.attempt, name, at.to_rfc3339(), dir])
                .map(|_| ())
            })
            .await;
    }

    /// Takes one line of an Engine's stdout.
    pub async fn engine_line(&self, source: &str, line: &str, event: Option<&Value>) {
        match event {
            None => self.malformed(source, "not JSON", line).await,
            Some(e) => self.event(source, line, e).await,
        }
    }

    /// Takes one line of the server's log.
    pub async fn server_line(&self, line: &str) {
        if let Some(i) = line.find(SERVER_PREFIX) {
            let text = line[i + SERVER_PREFIX.len()..].trim();
            match serde_json::from_str::<Value>(text) {
                Ok(e) if parse_event(&e).is_some() => self.event("server", text, &e).await,
                Ok(_) => self.malformed("server", "no version 1 event", text).await,
                Err(e) => self.malformed("server", &e.to_string(), text).await,
            }
        } else if let Some(values) = parse_real_progress(line) {
            let ts_ms = values.get("min").map(|m| (m * 60_000.0) as i64);
            for (name, value) in values.into_iter().filter(|(k, _)| k != "min") {
                self.metric("server", ts_ms, format!("real.{name}"), value, None, "{}".to_string()).await;
            }
        }
    }

    async fn event(&self, source: &str, line: &str, event: &Value) {
        let parsed = match parse_event(event) {
            None => return,
            Some(Err(problem)) => return self.malformed(source, &problem, line).await,
            Some(Ok(t)) => t,
        };
        let (id, source, raw) = (self.id(), source.to_string(), line.trim().to_string());
        match parsed {
            Telemetry::Metric { name, value, unit, ts_ms, tags } => {
                let tags = serde_json::to_string(&tags).unwrap_or_default();
                self.metric(&source, ts_ms, name, value, unit, tags).await;
            }
            Telemetry::Ledger { worker, ts_ms, tick, job, section, ticks } => {
                let gap = self.ledgers.lock().map_or(0, |mut l| l.gap(&worker, tick, &ticks));
                self.store
                    .push(move |c| {
                        c.prepare_cached(
                            "INSERT INTO ledgers (run_id, source, worker, ts_ms, tick, job, section, total, gap) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                        )?
                        .execute(params![id, source, worker, ts_ms, tick, job, section, ticks.values().sum::<i64>(), gap])?;
                        let ledger = c.last_insert_rowid();
                        let mut insert = c.prepare_cached("INSERT INTO ledger_ticks VALUES (?1,?2,?3)")?;
                        for (state, n) in &ticks {
                            insert.execute(params![ledger, state, n])?;
                        }
                        Ok(())
                    })
                    .await;
            }
            Telemetry::Fight { worker, ts_ms, mob, outcome, health_lost, ticks } => {
                self.store
                    .push(move |c| {
                        c.prepare_cached("INSERT INTO fights VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)")?
                            .execute(params![id, source, worker, ts_ms, mob, outcome, health_lost, ticks, raw])
                            .map(|_| ())
                    })
                    .await;
            }
            Telemetry::Death { worker, ts_ms, cause, killer } => {
                self.store
                    .push(move |c| {
                        c.prepare_cached("INSERT INTO deaths VALUES (?1,?2,?3,?4,?5,?6,?7)")?
                            .execute(params![id, source, worker, ts_ms, cause, killer, raw])
                            .map(|_| ())
                    })
                    .await;
            }
        }
    }

    async fn metric(&self, source: &str, ts_ms: Option<i64>, name: String, value: f64, unit: Option<String>, tags: String) {
        let (id, source) = (self.id(), source.to_string());
        self.store
            .push(move |c| {
                c.prepare_cached("INSERT INTO metrics VALUES (?1,?2,?3,?4,?5,?6,?7)")?
                    .execute(params![id, source, ts_ms, name, value, unit, tags])
                    .map(|_| ())
            })
            .await;
    }

    async fn malformed(&self, source: &str, problem: &str, line: &str) {
        let (id, source, problem) = (self.id(), source.to_string(), problem.to_string());
        let line: String = line.chars().take(MAX_LINE).collect();
        self.store
            .push(move |c| {
                c.prepare_cached("INSERT INTO malformed_events VALUES (?1,?2,?3,?4)")?
                    .execute(params![id, source, problem, line])
                    .map(|_| ())
            })
            .await;
    }

    /// Samples a process once a second until the result is dropped.
    pub fn watch(&self, process: &str, pid: u32) -> Watched {
        sampler::watch(self.store.clone(), self.id(), process.to_string(), pid)
    }

    /// Writes the outcome, and waits until all rows of the run are on disk.
    pub async fn finish(&self, m: &RunManifest) -> Result<()> {
        let id = self.id();
        let status = name_of(&m.status);
        let report = m.manhattan_report.clone();
        let kind = report.as_ref().and_then(|r| r.failure_kind).map(|k| name_of(&k));
        let reason = report.as_ref().and_then(|r| r.failure_reason.clone());
        let finished = m.finished_at.map(|t| t.to_rfc3339());
        let wall = m.finished_at.zip(m.started_at).map(|(b, a)| (b - a).num_milliseconds());
        self.store
            .push(move |c| {
                c.execute(
                    "UPDATE runs SET status=?2, failure_kind=?3, failure_reason=?4, finished_at=?5, wall_ms=?6 WHERE id=?1",
                    params![id, status, kind, reason, finished, wall],
                )?;
                let Some(r) = report else { return Ok(()) };
                let mut insert = c.prepare_cached("INSERT INTO cases VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)")?;
                for k in r.suite.iter().flat_map(|s| &s.cases) {
                    insert.execute(params![
                        id, k.id, k.family, k.passed, k.infra, k.script_pass, k.checks, k.reason, k.elapsed_ms,
                        k.blocks_moved, k.stuck_count, k.interrupts_handled, k.deaths
                    ])?;
                }
                for j in &r.real_jobs {
                    let (fields, tasks) = (json(&j.fields), json(&j.tasks));
                    c.execute(
                        "INSERT INTO real_jobs VALUES (?1,?2,?3,?4,?5,?6,?7)",
                        params![id, j.passed, j.end, j.seconds, j.deaths, fields, tasks],
                    )?;
                }
                Ok(())
            })
            .await;
        self.store.flush().await
    }
}
