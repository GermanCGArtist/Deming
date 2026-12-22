//! Single runs against the fake server and Engine: they end promptly, and blame the right side.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Lab, CASES};
use deming_core::{FailureKind, InstanceState, RunStatus, TestCompletionRule};
use deming_runner::AbortHandle;

#[tokio::test(flavor = "multi_thread")]
async fn slot_suite_passes_and_leaves_nothing_behind() {
    let lab = Lab::new("ok");
    let job = lab.suite_job(&[], &[]);
    let start = Instant::now();
    let m = lab.run(&job).await.unwrap();
    assert_eq!(m.status, RunStatus::Passed, "{:?}", m.manhattan_report);
    assert!(start.elapsed() < Duration::from_secs(20));
    let suite = m.manhattan_report.unwrap().suite.unwrap();
    assert_eq!((suite.total, suite.passed, suite.unknown), (CASES, CASES, 0));
    // from suite-results.jsonl; the log lines do not have it
    assert!(suite.cases.iter().all(|c| c.blocks_moved == Some(7) && c.stuck_count.is_none()));
    lab.assert_no_process_left();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_engine_that_never_leaves_is_ended_after_the_result() {
    let lab = Lab::new("stays");
    let job = lab.real_job(&[], &[("FAKE_ENGINE_STAYS", "1")]);
    let start = Instant::now();
    let m = lab.run(&job).await.unwrap();
    assert_eq!(m.status, RunStatus::Passed, "{:?}", m.manhattan_report);
    assert!(start.elapsed() < Duration::from_secs(8), "took {:?}", start.elapsed());
    let report = m.manhattan_report.unwrap();
    assert_eq!(report.real_jobs.len(), 1);
    assert_eq!(report.real_jobs[0].tasks.len(), 1);
    assert_eq!(report.real_jobs[0].deaths, Some(1));
    lab.assert_no_process_left();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_crash_ends_the_run_at_once_as_infrastructure() {
    let lab = Lab::new("crash");
    let job = lab.suite_job(&[("FAKE_SERVER_MODE", "crash")], &[("FAKE_ENGINE_MODE", "hang")]);
    // the server only gets to its crash when an Engine works
    let mut job2 = job.clone();
    job2.engines[0].env.insert("FAKE_ENGINE_MODE".into(), "ok".into());
    let start = Instant::now();
    let m = lab.run(&job2).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(15), "took {:?}", start.elapsed());
    assert_eq!(m.status, RunStatus::Failed);
    let report = m.manhattan_report.unwrap();
    assert_eq!(report.failure_kind, Some(FailureKind::Infrastructure));
    assert!(report.failure_reason.unwrap().contains("crashed"));
    // what was finished before the crash is kept
    assert_eq!(report.suite.unwrap().total, CASES / 2);
    lab.assert_no_process_left();
}

#[tokio::test(flavor = "multi_thread")]
async fn cases_the_harness_could_not_judge_are_not_manhattans_fault() {
    let lab = Lab::new("infra");
    let m = lab.run(&lab.suite_job(&[("FAKE_SERVER_MODE", "infra")], &[])).await.unwrap();
    let report = m.manhattan_report.unwrap();
    assert_eq!(m.status, RunStatus::Failed);
    assert_eq!(report.failure_kind, Some(FailureKind::Infrastructure));
    let bad = report.suite.unwrap().cases.into_iter().find(|c| !c.passed).unwrap();
    assert!(bad.infra && bad.elapsed_ms.is_none());

    let m = lab.run(&lab.suite_job(&[("FAKE_FAIL_RATE", "1")], &[])).await.unwrap();
    assert_eq!(m.manhattan_report.unwrap().failure_kind, Some(FailureKind::Manhattan));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_engine_is_restarted_as_often_as_the_spec_allows() {
    let lab = Lab::new("restart");
    let mut job = lab.suite_job(&[], &[("FAKE_ENGINE_MODE", "crash_once")]);
    let m = lab.run(&job).await.unwrap();
    assert_eq!(m.status, RunStatus::Failed);
    assert_eq!(m.manhattan_report.unwrap().failure_kind, Some(FailureKind::Manhattan));

    job.engines[0].restarts = 1;
    let m = lab.run(&job).await.unwrap();
    assert_eq!(m.status, RunStatus::Passed, "{:?}", m.manhattan_report);
    assert_eq!(m.manhattan_report.unwrap().engines[0].restarts, 1);
    lab.assert_no_process_left();
}

#[tokio::test(flavor = "multi_thread")]
async fn timeout_and_abort_end_every_process() {
    let lab = Lab::new("timeout");
    let mut job = lab.suite_job(&[("FAKE_SERVER_MODE", "hang")], &[]);
    job.timeout_secs = 3;
    let m = lab.run(&job).await.unwrap();
    assert_eq!(m.instances[0].state, InstanceState::TimedOut);
    assert_eq!(m.manhattan_report.unwrap().failure_kind, Some(FailureKind::Timeout));
    lab.assert_no_process_left();

    job.timeout_secs = 120;
    let abort = Arc::new(AbortHandle::new());
    let stop = Arc::clone(&abort);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        stop.abort().unwrap();
    });
    let start = Instant::now();
    let m = lab.run_with(&job, abort).await.unwrap();
    assert_eq!(m.status, RunStatus::Aborted);
    assert!(start.elapsed() < Duration::from_secs(20));
    lab.assert_no_process_left();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_never_gets_ready_fails_and_ends() {
    let lab = Lab::new("noready");
    let mut job = lab.suite_job(&[("FAKE_SERVER_MODE", "noready")], &[]);
    job.timeout_secs = 1; // startup has at least 30 s: abort instead
    let abort = Arc::new(AbortHandle::new());
    let stop = Arc::clone(&abort);
    let pids = lab.pids();
    tokio::spawn(async move {
        while std::fs::read_dir(&pids).map_or(0, |d| d.count()) == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        stop.abort().unwrap();
    });
    assert!(lab.run_with(&job, abort).await.is_err());
    lab.assert_no_process_left();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_noisy_log_loses_no_result() {
    let lab = Lab::new("noise");
    let mut job = lab.suite_job(&[("FAKE_LOG_LINES", "60000")], &[]);
    job.server.as_mut().unwrap().test_rule =
        Some(TestCompletionRule::LogPattern { success_regex: "Done \\(".into(), failure_regex: None });
    let m = lab.run(&job).await.unwrap();
    // "Done (" left the memory tail long ago, but the rule can still see it
    assert_eq!(m.status, RunStatus::Passed, "{:?}", m.manhattan_report);
    assert_eq!(m.manhattan_report.unwrap().suite.unwrap().total, CASES);
    let log = lab.config.runs_dir().join(lab.run_dir_name(m.run_id)).join("server/latest.log");
    assert!(std::fs::read_to_string(log).unwrap().lines().count() > 60_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_server_gets_its_own_copy_of_the_world() {
    let lab = Lab::new("world");
    let src = lab.root.join("src");
    std::fs::create_dir_all(src.join("region")).unwrap();
    std::fs::write(src.join("level.dat"), "level").unwrap();
    std::fs::write(src.join("region/r.0.0.mca"), "original").unwrap();
    std::fs::write(src.join("manhattan-fleet.json"), "old job").unwrap();
    let mut job = lab.suite_job(&[], &[]);
    job.server.as_mut().unwrap().world =
        Some(deming_core::WorldSource::Folder { path: src.clone(), exclude: vec!["manhattan-fleet".into()] });
    let (a, b) = tokio::join!(lab.run(&job), lab.run(&job));
    for m in [a.unwrap(), b.unwrap()] {
        assert_eq!(m.status, RunStatus::Passed);
        let world = lab.config.servers_dir().join(m.run_id.to_string()).join("world");
        let region = std::fs::read_to_string(world.join("region/r.0.0.mca")).unwrap();
        assert!(region.starts_with("original"), "{region}");
        assert!(region.contains("written by"));
        assert!(!world.join("manhattan-fleet.json").exists());
    }
    assert_eq!(std::fs::read_to_string(src.join("region/r.0.0.mca")).unwrap(), "original");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_beyond_the_ram_limit_is_refused_before_anything_starts() {
    let mut lab = Lab::new("ram");
    lab.config.global_limits.max_total_ram_mb = 700; // the server alone would fit
    let err = lab.run(&lab.suite_job(&[], &[])).await.unwrap_err();
    assert!(format!("{err:#}").contains("max_total_ram_mb"), "{err:#}");
    assert!(!lab.pids().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_wait_for_each_others_ram_and_cpus() {
    let mut lab = Lab::new("queue");
    lab.config.global_limits.max_total_ram_mb = 1000; // one job needs 512 + 256
    lab.config.global_limits.cpu_policy = deming_core::CpuPolicy::Disjoint;
    let job = lab.suite_job(&[("FAKE_CASE_MS", "150")], &[]);
    let (a, b) = tokio::join!(lab.run(&job), lab.run(&job));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!((a.status, b.status), (RunStatus::Passed, RunStatus::Passed));
    let span = |m: &deming_core::RunManifest| (m.instances[0].started_at.unwrap(), m.instances[0].finished_at.unwrap());
    let ((a0, a1), (b0, b1)) = (span(&a), span(&b));
    assert!(a1 <= b0 || b1 <= a0, "the runs overlapped: {a0}..{a1} and {b0}..{b1}");
}
