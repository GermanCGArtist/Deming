//! Schema and migrations of `deming.db`. Never change a published step: add one.

use rusqlite::{Connection, TransactionBehavior};

const STEPS: &[&str] = &["
CREATE TABLE experiments (
    id TEXT PRIMARY KEY, name TEXT NOT NULL, state TEXT NOT NULL,        -- running, interrupted, finished
    created_at TEXT NOT NULL, finished_at TEXT,
    dir TEXT NOT NULL, spec TEXT NOT NULL, pins TEXT NOT NULL,           -- JSON
    pins_digest TEXT NOT NULL
);
CREATE TABLE cells (
    id INTEGER PRIMARY KEY, experiment_id TEXT NOT NULL REFERENCES experiments(id),
    idx INTEGER NOT NULL, pair INTEGER NOT NULL, side TEXT NOT NULL,
    scenario TEXT NOT NULL, seed TEXT, bots INTEGER NOT NULL, repeat INTEGER NOT NULL,
    work_sha256 TEXT NOT NULL, cases_planned INTEGER NOT NULL,           -- equal work can be compared
    status TEXT NOT NULL,                                                -- pending, running, or how it ended
    attempts INTEGER NOT NULL DEFAULT 0, run_id TEXT, reason TEXT,       -- of the last attempt
    started_at TEXT, finished_at TEXT, wall_ms INTEGER, world_kept INTEGER,
    UNIQUE (experiment_id, idx)
);
CREATE TABLE runs (
    id TEXT PRIMARY KEY, cell_id INTEGER REFERENCES cells(id), attempt INTEGER,
    name TEXT NOT NULL, status TEXT NOT NULL, failure_kind TEXT, failure_reason TEXT,
    started_at TEXT NOT NULL, finished_at TEXT, wall_ms INTEGER, dir TEXT -- may be pruned; the rows stay
);
CREATE INDEX runs_cell ON runs(cell_id);
CREATE TABLE cases (
    run_id TEXT NOT NULL REFERENCES runs(id), case_id TEXT NOT NULL, family TEXT NOT NULL,
    passed INTEGER NOT NULL, infra INTEGER NOT NULL, script_pass INTEGER, checks TEXT, reason TEXT,
    elapsed_ms INTEGER, blocks_moved INTEGER, stuck_count INTEGER, interrupts_handled INTEGER, deaths INTEGER,
    PRIMARY KEY (run_id, case_id)
) WITHOUT ROWID;
CREATE TABLE real_jobs (
    run_id TEXT NOT NULL REFERENCES runs(id), passed INTEGER NOT NULL, end TEXT, seconds INTEGER, deaths INTEGER,
    fields TEXT NOT NULL, tasks TEXT NOT NULL                            -- JSON
);
CREATE INDEX real_jobs_run ON real_jobs(run_id);
CREATE TABLE metrics (
    run_id TEXT NOT NULL REFERENCES runs(id), source TEXT NOT NULL, ts_ms INTEGER,
    name TEXT NOT NULL, value REAL NOT NULL, unit TEXT, tags TEXT NOT NULL
);
CREATE INDEX metrics_run ON metrics(run_id, name);
CREATE TABLE ledgers (
    id INTEGER PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id), source TEXT NOT NULL,
    worker TEXT NOT NULL, ts_ms INTEGER, tick INTEGER NOT NULL, job TEXT, section TEXT,
    total INTEGER NOT NULL, gap INTEGER NOT NULL                         -- 0 when the ticks add up
);
CREATE INDEX ledgers_run ON ledgers(run_id);
CREATE TABLE ledger_ticks (
    ledger_id INTEGER NOT NULL REFERENCES ledgers(id), state TEXT NOT NULL, ticks INTEGER NOT NULL,
    PRIMARY KEY (ledger_id, state)
) WITHOUT ROWID;
CREATE TABLE fights (
    run_id TEXT NOT NULL REFERENCES runs(id), source TEXT NOT NULL, worker TEXT NOT NULL, ts_ms INTEGER,
    mob TEXT, outcome TEXT, health_lost REAL, ticks INTEGER, raw TEXT NOT NULL
);
CREATE INDEX fights_run ON fights(run_id);
CREATE TABLE deaths (
    run_id TEXT NOT NULL REFERENCES runs(id), source TEXT NOT NULL, worker TEXT NOT NULL, ts_ms INTEGER,
    cause TEXT, killer TEXT, raw TEXT NOT NULL
);
CREATE INDEX deaths_run ON deaths(run_id);
CREATE TABLE malformed_events (
    run_id TEXT NOT NULL REFERENCES runs(id), source TEXT NOT NULL, problem TEXT NOT NULL, line TEXT NOT NULL
);
CREATE INDEX malformed_run ON malformed_events(run_id);
CREATE TABLE process_samples (
    run_id TEXT NOT NULL REFERENCES runs(id), at_ms INTEGER NOT NULL,    -- Unix time
    process TEXT NOT NULL, pid INTEGER NOT NULL,
    cpu_ms INTEGER NOT NULL, ram_mb INTEGER NOT NULL,                    -- cpu, read and written since its start
    read_bytes INTEGER NOT NULL, written_bytes INTEGER NOT NULL
);
CREATE INDEX process_samples_run ON process_samples(run_id, process);
CREATE TABLE machine_samples (
    at_ms INTEGER NOT NULL, sampler_pid INTEGER NOT NULL,                -- the Deming process that measured
    cpu_pct REAL NOT NULL, ram_used_mb INTEGER NOT NULL, ram_total_mb INTEGER NOT NULL
);
CREATE INDEX machine_samples_at ON machine_samples(at_ms);
"];

/// Version of a database after all steps.
pub const VERSION: i64 = STEPS.len() as i64;

fn version(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("PRAGMA user_version", [], |r| r.get(0))
}

/// Brings a database up to date. Two processes may do this at once.
pub fn migrate(c: &mut Connection) -> Result<(), String> {
    let text = |e: rusqlite::Error| e.to_string();
    if version(c).map_err(text)? == VERSION {
        return Ok(());
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate).map_err(text)?;
    let have = version(&tx).map_err(text)?;
    if have > VERSION {
        return Err(format!("the database has version {have}, this Deming knows {VERSION}: update Deming"));
    }
    for step in &STEPS[have as usize..] {
        tx.execute_batch(step).map_err(text)?;
    }
    tx.pragma_update(None, "user_version", VERSION).map_err(text)?;
    tx.commit().map_err(text)
}
