//! What a run leaves in the database.
#![allow(clippy::unwrap_used)]

mod common;

use common::Lab;
use deming_core::RunStatus;
use deming_store::rusqlite::Connection;
use deming_store::Store;

fn db(lab: &Lab) -> Connection {
    Store::open(&lab.config.workspace_dir).unwrap().connection().unwrap()
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_is_recorded_with_all_its_measurements() {
    let lab = Lab::new("record");
    let job = lab.suite_job(&[("FAKE_CASE_MS", "400")], &[]);
    let m = lab.run(&job).await.unwrap();
    assert_eq!(m.status, RunStatus::Passed);
    let c = db(&lab);
    assert_eq!(count(&c, "SELECT count(*) FROM runs WHERE status='passed' AND wall_ms > 0"), 1);
    assert_eq!(count(&c, "SELECT count(*) FROM cases WHERE passed AND elapsed_ms > 0 AND deaths = 0"), 6);
    // the bridge did not measure these: null, not 0
    assert_eq!(count(&c, "SELECT count(*) FROM cases WHERE stuck_count IS NULL"), 6);
    assert_eq!(count(&c, "SELECT count(*) FROM metrics WHERE source='server' AND name='mspt' AND value=12.5"), 1);
    assert_eq!(count(&c, "SELECT count(*) FROM metrics WHERE name='path_ms'"), 2);
    // two workers, two ledgers each, without a gap
    assert_eq!(count(&c, "SELECT count(*) FROM ledgers WHERE gap=0 AND total=1200"), 4);
    assert_eq!(count(&c, "SELECT sum(ticks) FROM ledger_ticks WHERE state='dig'"), 2 * (700 + 900));
    // the new and the old form
    assert_eq!(count(&c, "SELECT count(*) FROM fights WHERE outcome='killed'"), 2);
    assert_eq!(count(&c, "SELECT count(*) FROM fights WHERE outcome IS NULL AND raw LIKE '%hurt_by%'"), 2);
    assert_eq!(count(&c, "SELECT count(*) FROM deaths WHERE cause='arrow'"), 2);
    assert_eq!(count(&c, "SELECT count(*) FROM malformed_events"), 0);
    // the run took more than 2 s
    let engine = &job.engines[0].id;
    for p in ["server", engine] {
        let n = count(&c, &format!("SELECT count(*) FROM process_samples WHERE process='{p}' AND ram_mb > 0"));
        assert!(n >= 1, "{p}: {n} samples");
    }
    assert!(count(&c, "SELECT count(*) FROM machine_samples WHERE ram_total_mb > 1000") >= 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn broken_events_are_kept_apart_and_harm_nothing() {
    let lab = Lab::new("broken");
    let mode = [("FAKE_ENGINE_MODE", "malformed")];
    let m = lab.run(&lab.suite_job(&[("FAKE_SERVER_MODE", "malformed")], &mode)).await.unwrap();
    assert_eq!(m.status, RunStatus::Passed, "{:?}", m.manhattan_report);
    let c = db(&lab);
    assert_eq!(count(&c, "SELECT count(*) FROM cases"), 6);
    // engine: half a line, a text as number, version 7; server: half a line
    assert_eq!(count(&c, "SELECT count(*) FROM malformed_events WHERE source='server'"), 1);
    assert_eq!(count(&c, "SELECT count(*) FROM malformed_events WHERE source<>'server'"), 3);
    assert_eq!(count(&c, "SELECT count(*) FROM ledgers WHERE gap=100"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_real_job_leaves_its_progress() {
    let lab = Lab::new("progress");
    let m = lab.run(&lab.real_job(&[], &[])).await.unwrap();
    assert_eq!(m.status, RunStatus::Passed);
    let c = db(&lab);
    assert_eq!(count(&c, "SELECT count(*) FROM real_jobs WHERE passed AND deaths=1 AND end='DONE'"), 1);
    assert_eq!(count(&c, "SELECT CAST(value AS INTEGER) FROM metrics WHERE name='real.solid_left' AND ts_ms=240000"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn old_run_folders_go_but_their_history_stays() {
    let mut lab = Lab::new("retention");
    lab.config.retention.auto_prune = true;
    lab.config.retention.max_runs = 1;
    for _ in 0..3 {
        lab.run(&lab.suite_job(&[], &[])).await.unwrap();
    }
    assert_eq!(std::fs::read_dir(lab.config.runs_dir()).unwrap().count(), 1);
    let c = db(&lab);
    assert_eq!(count(&c, "SELECT count(*) FROM runs"), 3);
    assert_eq!(count(&c, "SELECT count(*) FROM cases"), 18);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_start_is_recorded_too() {
    let lab = Lab::new("failstart");
    let mut job = lab.suite_job(&[], &[]);
    job.server.as_mut().unwrap().ram_mb = Some(1 << 30);
    assert!(lab.run(&job).await.is_err());
    assert_eq!(count(&db(&lab), "SELECT count(*) FROM runs WHERE status='failed' AND finished_at IS NOT NULL"), 1);
}
