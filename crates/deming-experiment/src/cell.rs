//! Runs one cell in a directory of its own.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use deming_core::suite_plan::{loopback_properties, property_path};
use deming_core::{
    DemingConfig, EngineMode, EngineSpec, FailureKind, ModLoader, RunManifest, RunStatus, ServerSpec, TestJobSpec,
    WorldSource,
};
use deming_engine::world::ensure_disk_space;
use deming_engine::{execute_job_with_options, JobExecutionOptions, PreparedServer};
use deming_runner::AbortHandle;
use deming_store::{Recorder, RunLabel, Store};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::plan::{Cell, Side, Work};
use crate::provision::{build_server_dir, check_world, world_key, Pins};
use crate::spec::ExperimentSpec;

/// How a cell ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CellStatus {
    Passed,
    /// Manhattan failed at least one case, or the job.
    Failed,
    /// The time limit ended it.
    Timeout,
    /// Server crash, bots offline, disk full...: says nothing about the variant.
    Infra,
    /// Stopped by the user: to be run again.
    Aborted,
}

impl CellStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::Infra => "infra",
            Self::Aborted => "aborted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Self::Passed, Self::Failed, Self::Timeout, Self::Infra, Self::Aborted].into_iter().find(|v| v.as_str() == s)
    }
}

/// Result of one attempt at a cell.
#[derive(Debug, Clone)]
pub struct CellOutcome {
    pub status: CellStatus,
    pub reason: Option<String>,
    pub run_id: Uuid,
    pub wall_ms: u64,
    /// `None` when the run could not even begin.
    pub manifest: Option<RunManifest>,
    pub world_kept: bool,
}

/// What all cells of an experiment share.
pub struct Lab {
    pub spec: ExperimentSpec,
    pub pins: Pins,
    /// `<workspace>/experiments/<id>`
    pub dir: PathBuf,
    pub temp: PathBuf,
    config: DemingConfig,
    store: Store,
    kept_bytes: Mutex<u64>,
}

impl Lab {
    pub fn new(config: &DemingConfig, spec: ExperimentSpec, pins: Pins, dir: PathBuf, store: Store) -> Self {
        let mut own = config.clone();
        // runs of cells live in the experiment, beyond the reach of the workspace's run retention
        own.workspace_dir = dir.clone();
        own.retention.auto_prune = false;
        own.global_limits.cpu_policy = spec.limits.cpu_policy;
        own.global_limits.min_free_ram_mb = spec.limits.free_ram_mb;
        // the Engine groups of one cell; cells are limited by RAM and CPUs
        own.global_limits.max_concurrent_instances = spec.engine.processes.max(1);
        let temp = spec.server.temp_dir.clone().unwrap_or_else(|| config.workspace_dir.join("t"));
        let kept = std::fs::read_dir(dir.join("cells"))
            .into_iter()
            .flatten()
            .filter_map(|e| Some(folder_bytes(&e.ok()?.path().join("server").join("world"))))
            .sum();
        Self { spec, pins, dir, temp, config: own, store, kept_bytes: Mutex::new(kept) }
    }

    /// Folder of one attempt.
    pub fn cell_dir(&self, cell: &Cell, attempt: u32) -> PathBuf {
        let name = if attempt <= 1 { cell.dir_name() } else { format!("{}-{attempt}", cell.dir_name()) };
        self.dir.join("cells").join(name)
    }

    /// RAM and CPUs one cell reserves.
    pub fn cell_needs(&self, cell: &Cell) -> (u64, usize) {
        let e = &self.spec.engine;
        let engines = e.processes.min(cell.bots);
        (
            self.server_ram(cell) + e.ram_mb * engines as u64,
            self.spec.server.cpu_cores.max(1) + e.cpu_cores.max(1) * engines,
        )
    }

    fn server_ram(&self, cell: &Cell) -> u64 {
        self.spec.server.ram_mb.unwrap_or(match &*cell.work {
            Work::Suite { batch, .. } if batch.seed_text().is_none() => 2048,
            Work::Suite { .. } => 3072,
            Work::Real { .. } => 8192,
        })
    }

    /// The job of a cell. Both sides of a pair differ in the Engine's program and environment only.
    fn job(&self, cell: &Cell, cell_dir: &Path) -> Result<(TestJobSpec, u64)> {
        let spec = &self.spec;
        let timeout_secs = cell.timeout_secs();
        let (names, mut properties, ready_pattern, world, world_bytes);
        match &*cell.work {
            Work::Suite { batch, .. } => {
                let path = cell_dir.join("batch.json");
                std::fs::write(&path, serde_json::to_string(batch)?)?;
                names = batch.bots();
                properties = batch.server_properties(&path);
                ready_pattern = r"\[Suite\] world set up";
                world = None;
                world_bytes = 0;
            }
            Work::Real { project, world: source, start, minutes, properties: own } => {
                let project = &self.pins.projects[&*project.to_string_lossy()].path;
                names = (0..cell.bots).map(|i| format!("T{i:02}")).collect();
                properties = real_properties(&property_path(project), cell.bots, start, *minutes);
                properties.extend(own.clone());
                ready_pattern = r"Done \(";
                let pinned = self.pins.worlds.get(&world_key(source));
                if let Some(w) = pinned {
                    check_world(w)?;
                }
                world_bytes = pinned.map_or(0, |w| w.bytes);
                world = Some(match pinned {
                    Some(w) => WorldSource::Folder { path: w.path.clone(), exclude: w.exclude.clone() },
                    None => source.clone(),
                });
            }
        }
        properties.extend(spec.server.properties.clone());
        // not negotiable: the bots are offline accounts
        properties.insert("server-ip".to_string(), "127.0.0.1".to_string());
        properties.insert("level-name".to_string(), "world".to_string());

        let variant = spec.variant(cell.side);
        let binary = match cell.side {
            Side::A => &self.pins.engine_a.path,
            Side::B => &self.pins.engine_b.path,
        };
        let groups = spec.engine.processes.min(names.len()).max(1);
        let engines = (0..groups)
            .map(|g| {
                let mut env = spec.engine.env.clone();
                env.extend(variant.env.clone());
                EngineSpec {
                    id: format!("engine_{g}"),
                    workers: names.iter().skip(g).step_by(groups).cloned().collect(),
                    mode: Some(EngineMode::Worker),
                    binary_path: Some(binary.clone()),
                    ram_mb: Some(spec.engine.ram_mb),
                    // Deming ends the run first
                    worker_timeout_secs: Some(timeout_secs + 600),
                    env,
                    restarts: spec.engine.restarts,
                    cpu_cores: Some(spec.engine.cpu_cores),
                    priority: Some(spec.engine.priority),
                    ..EngineSpec::default()
                }
            })
            .collect();
        let job = TestJobSpec {
            name: format!("{} {} {}", spec.name, cell.scenario, cell.dir_name()),
            engines,
            instances: Vec::new(),
            matrix: None,
            server: Some(ServerSpec {
                mc_version: spec.server.mc_version.clone(),
                loader: ModLoader::Fabric,
                server_properties: properties,
                ready_pattern: ready_pattern.to_string(),
                ram_mb: Some(self.server_ram(cell)),
                jvm_args: spec.server.jvm_args.clone(),
                env: spec.server.env.clone(),
                temp_dir: Some(self.temp_dir(cell)),
                world,
                cpu_cores: Some(spec.server.cpu_cores),
                priority: Some(spec.server.priority),
                ..ServerSpec::default()
            }),
            timeout_secs,
            fail_fast: false,
            cloak_windows: false,
        };
        Ok((job, world_bytes))
    }

    /// Short, and different for every cell that can run at the same time.
    fn temp_dir(&self, cell: &Cell) -> PathBuf {
        let exp = self.dir.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
        let tail = &exp[exp.len().saturating_sub(4)..];
        self.temp.join(format!("{tail}{}", cell.dir_name()))
    }

    /// Keeps or deletes the world of a finished cell. Returns whether it is still there.
    fn tidy(&self, server: &Path, status: CellStatus) -> bool {
        let limits = &self.spec.limits;
        let world = server.join("world");
        let keep = match status {
            CellStatus::Passed => limits.keep_passed_worlds,
            CellStatus::Aborted => false,
            _ if !limits.keep_failed_worlds => false,
            _ => {
                let bytes = folder_bytes(&world);
                self.kept_bytes.lock().is_ok_and(|mut kept| {
                    let fits = *kept + bytes <= limits.kept_worlds_mb << 20;
                    *kept += if fits { bytes } else { 0 };
                    fits
                })
            }
        };
        if !keep {
            // logs, results and settings stay
            for sub in ["world", "libraries", "versions", ".fabric", "mods", "server.jar"] {
                let p = server.join(sub);
                let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            }
        }
        keep && world.is_dir()
    }
}

fn real_properties(project: &str, bots: usize, start: &str, minutes: u64) -> BTreeMap<String, String> {
    // as real_run.py sets them
    let mut p = loopback_properties();
    for (k, v) in [
        ("view-distance", "8"),
        ("simulation-distance", "6"),
        ("difficulty", "normal"),
        ("gamemode", "survival"),
        ("entity-broadcast-range-percentage", "100"),
        ("manhattan-real-retries", "3"),
        ("manhattan-real-drops", "true"),
        ("manhattan-real-raid", "0"),
        ("manhattan-real-kit", "full"),
        ("manhattan-real-keep-inventory", "true"),
        ("manhattan-real-project", project),
        ("manhattan-real-start", start),
    ] {
        p.insert(k.to_string(), v.to_string());
    }
    p.insert("manhattan-real-bots".to_string(), bots.to_string());
    p.insert("manhattan-real-timeout".to_string(), (minutes * 60).to_string());
    p
}

/// Size of all files below `dir`; 0 when it does not exist.
pub fn folder_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => folder_bytes(&e.path()),
            Ok(_) => e.metadata().map_or(0, |m| m.len()),
            Err(_) => 0,
        })
        .sum()
}

/// Runs one attempt at a cell. Every failure is an outcome: an error in one cell must not end the experiment.
///
/// `cell_id` is the cell's row in the database.
pub async fn run_cell(lab: &Arc<Lab>, cell: &Cell, cell_id: Option<i64>, attempt: u32, abort: Arc<AbortHandle>) -> CellOutcome {
    let run_id = Uuid::new_v4();
    let start = Instant::now();
    let dir = lab.cell_dir(cell, attempt);
    let result = execute(lab, cell, &dir, run_id, RunLabel { cell_id, attempt: Some(attempt) }, &abort).await;
    let wall_ms = start.elapsed().as_millis() as u64;
    let (status, reason, manifest) = match result {
        Err(_) if abort.is_aborted() => (CellStatus::Aborted, None, None),
        Err(e) => (CellStatus::Infra, Some(format!("{e:#}")), None),
        Ok(m) => {
            let report = m.manhattan_report.as_ref();
            let status = match (m.status, report.and_then(|r| r.failure_kind)) {
                (RunStatus::Aborted, _) => CellStatus::Aborted,
                (RunStatus::Passed, _) => CellStatus::Passed,
                (_, Some(FailureKind::Infrastructure)) => CellStatus::Infra,
                (_, Some(FailureKind::Timeout)) => CellStatus::Timeout,
                _ => CellStatus::Failed,
            };
            (status, report.and_then(|r| r.failure_reason.clone()), Some(m))
        }
    };
    let (lab2, cell2) = (Arc::clone(lab), cell.clone());
    let world_kept = tokio::task::spawn_blocking(move || {
        let _ = std::fs::remove_dir_all(lab2.temp_dir(&cell2));
        lab2.tidy(&dir.join("server"), status)
    })
    .await
    .unwrap_or(false);
    CellOutcome { status, reason, run_id, wall_ms, manifest, world_kept }
}

async fn execute(
    lab: &Arc<Lab>,
    cell: &Cell,
    dir: &Path,
    run_id: Uuid,
    label: RunLabel,
    abort: &Arc<AbortHandle>,
) -> Result<RunManifest> {
    let (lab2, cell2, dir2) = (Arc::clone(lab), cell.clone(), dir.to_path_buf());
    let job = tokio::task::spawn_blocking(move || {
        // what an interrupted attempt left behind
        if dir2.exists() {
            std::fs::remove_dir_all(&dir2).with_context(|| format!("cannot clear {}", dir2.display()))?;
        }
        std::fs::create_dir_all(&dir2)?;
        let (job, world_bytes) = lab2.job(&cell2, &dir2)?;
        ensure_disk_space(&dir2, world_bytes, lab2.spec.limits.free_disk_mb << 20)?;
        build_server_dir(&lab2.pins, &dir2.join("server"))?;
        anyhow::Ok(job)
    })
    .await??;
    let options = JobExecutionOptions {
        run_id: Some(run_id),
        recorder: Some(Recorder::new(lab.store.clone(), run_id, label)),
        short_events: true,
        prepared_server: Some(PreparedServer {
            dir: Some(dir.join("server")),
            java_exe: lab.pins.java.path.clone(),
            server_jar: Some(dir.join("server").join("server.jar")),
            jvm_args: Vec::new(),
            program_args: vec!["nogui".to_string()],
        }),
        ..JobExecutionOptions::default()
    };
    execute_job_with_options(&lab.config, &job, Arc::clone(abort), None, options).await
}
