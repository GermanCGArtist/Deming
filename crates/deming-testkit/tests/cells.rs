//! Isolated cells on several servers at once.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;

use common::Lab as TestLab;
use deming_core::CpuPolicy;
use deming_experiment::{expand, provision, run_cell, Cell, CellOutcome, CellStatus, ExperimentSpec, Lab, Side, Work};
use deming_runner::AbortHandle;
use deming_store::Store;
use serde_json::json;

fn store(t: &TestLab) -> Store {
    Store::open(&t.config.workspace_dir).unwrap()
}

async fn lab(t: &TestLab, spec: serde_json::Value) -> (Arc<Lab>, Vec<Cell>) {
    t.experiment_files();
    let spec = ExperimentSpec::load(&t.write_spec(&spec)).unwrap();
    let cells = expand(&spec).unwrap();
    let pins = provision(&t.config, &spec, &cells, &|_| {}).await.unwrap();
    (Arc::new(Lab::new(&t.config, spec, pins, t.root.join("ws/experiments/e"), store(t))), cells)
}

async fn run_all(lab: &Arc<Lab>, cells: &[Cell]) -> Vec<CellOutcome> {
    let mut set = tokio::task::JoinSet::new();
    for c in cells.iter().cloned() {
        let lab = Arc::clone(lab);
        set.spawn(async move { (c.index, run_cell(&lab, &c, None, 1, Arc::new(AbortHandle::new())).await) });
    }
    let mut out = set.join_all().await;
    out.sort_by_key(|o| o.0);
    out.into_iter().map(|o| o.1).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn cells_run_at_once_and_share_nothing_writable() {
    let t = TestLab::new("cells");
    let spec = t.experiment_json(
        &[("FAKE_CASE_MS", "20")],
        &[],
        &[],
        json!({"repeats": 2, "scenarios": [
            {"kind": "suite_cases", "id": "suite", "cases": "cases", "servers": 2, "slots": 4},
            {"kind": "real_job", "id": "trench", "project": "job.mproj", "world": {"folder": {"path": "world"}},
             "bots": 3, "start": "1 2 3", "minutes": 1}]}),
    );
    let (lab, cells) = lab(&t, spec).await;
    // 2 suite servers + 1 job, 2 sides, 2 repeats
    assert_eq!(cells.len(), 12);
    let order: String = cells.iter().filter(|c| c.scenario == "trench").map(|c| c.side.letter()).collect();
    assert_eq!(order, "ABBA");
    for p in cells.chunks(2) {
        assert_eq!((p[0].pair, p[0].side), (p[1].pair, p[1].side.other()));
        assert_eq!(p[0].work, p[1].work);
    }

    let out = run_all(&lab, &cells).await;
    for (c, o) in cells.iter().zip(&out) {
        assert_eq!(o.status, CellStatus::Passed, "{}: {:?}", c.scenario, o.reason);
        let server = lab.cell_dir(c, 1).join("server");
        assert!(!o.world_kept && !server.join("world").exists() && !server.join("libraries").exists());
        assert!(server.join("server.properties").is_file());
        if let Work::Suite { .. } = &*c.work {
            let suite = o.manifest.as_ref().unwrap().manhattan_report.as_ref().unwrap().suite.as_ref().unwrap();
            assert_eq!(suite.total, 6);
            assert!(server.join("suite-results.jsonl").is_file());
        }
    }
    // neither the source world nor the pinned files have changed
    assert_eq!(std::fs::read_to_string(t.root.join("world/region/r.0.0.mca")).unwrap(), "original");
    assert_eq!(std::fs::read_to_string(lab.pins.mods[0].path.clone()).unwrap(), "fleet mod");
    assert_eq!(std::fs::read_dir(&lab.temp).unwrap().count(), 0, "temp folders are left");
    t.assert_no_process_left();
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_worlds_are_kept_up_to_a_limit() {
    let t = TestLab::new("keep");
    let spec = t.experiment_json(&[("FAKE_FAIL_RATE", "1")], &[], &[], json!({"repeats": 1}));
    let (lab, cells) = lab(&t, spec).await;
    let out = run_all(&lab, &cells).await;
    assert!(out.iter().all(|o| o.status == CellStatus::Failed && o.world_kept));
    assert!(lab.cell_dir(&cells[0], 1).join("server/world/region/r.0.0.mca").is_file());

    let mut spec = lab.spec.clone();
    spec.limits.kept_worlds_mb = 0;
    let strict = Arc::new(Lab::new(&t.config, spec, lab.pins.clone(), t.root.join("ws/experiments/f"), store(&t)));
    let out = run_all(&strict, &cells[..1]).await;
    assert!(!out[0].world_kept);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_world_stops_the_cell() {
    let t = TestLab::new("pin");
    let spec = t.experiment_json(&[], &[], &[], json!({"scenarios": [
        {"kind": "real_job", "id": "j", "project": "job.mproj", "world": {"folder": {"path": "world"}}, "start": "1 2 3"}]}));
    let (lab, cells) = lab(&t, spec).await;
    std::fs::write(t.root.join("world/region/r.0.0.mca"), "somebody played here").unwrap();
    let out = run_cell(&lab, &cells[0], None, 1, Arc::new(AbortHandle::new())).await;
    assert_eq!(out.status, CellStatus::Infra);
    assert!(out.reason.unwrap().contains("changed since"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_is_infrastructure_and_pinned_cells_get_their_own_cpus() {
    let t = TestLab::new("crashcell");
    let crash = t.root.join("crash").to_string_lossy().into_owned();
    let spec = t.experiment_json(&[("FAKE_CRASH_DIR", &crash)], &[], &[], json!({}));
    let (lab, cells) = lab(&t, spec).await;
    let mut spec = lab.spec.clone();
    spec.limits.cpu_policy = CpuPolicy::Disjoint;
    let lab = Arc::new(Lab::new(&t.config, spec, lab.pins.clone(), lab.dir.clone(), store(&t)));
    let out = run_all(&lab, &cells).await;
    let mut status: Vec<_> = out.iter().map(|o| o.status.as_str()).collect();
    status.sort_unstable();
    assert_eq!(status, ["infra", "passed"]);
    assert_eq!(cells[0].side, Side::A);
    t.assert_no_process_left();
}

#[test]
fn mistakes_in_the_file_are_found_first() {
    let t = TestLab::new("spec");
    t.experiment_files();
    let bad = |extra: serde_json::Value| {
        let e = ExperimentSpec::load(&t.write_spec(&t.experiment_json(&[], &[], &[], extra))).unwrap_err();
        format!("{e:#}")
    };
    assert!(bad(json!({"repeat": 3})).contains("repeat"));
    assert!(bad(json!({"version": 2})).contains("version 2"));
    assert!(bad(json!({"a": {"engine": "missing.exe"}})).contains("missing.exe"));
    assert!(bad(json!({"scenarios": []})).contains("no scenarios"));
}
