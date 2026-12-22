//! The experiment file (JSON or TOML).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use deming_core::{CpuPolicy, ModSource, ProcessPriority, WorldSource};
use serde::{Deserialize, Serialize};

fn yes() -> bool {
    true
}

/// Engine A against Engine B. Everything but the variant is the same for both.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentSpec {
    /// Format version of this file.
    #[serde(default = "version")]
    pub version: u32,
    pub name: String,
    /// The baseline.
    pub a: Variant,
    /// The candidate: verdicts are about B.
    pub b: Variant,
    #[serde(default)]
    pub server: ServerSetup,
    #[serde(default)]
    pub engine: EngineSetup,
    pub scenarios: Vec<Scenario>,
    /// World seeds, for scenarios with a generated world. Empty: the scenario's own seed.
    #[serde(default)]
    pub seeds: Vec<String>,
    /// Bot counts, for scenarios that can choose. Empty: the scenario's own count.
    #[serde(default)]
    pub bots: Vec<usize>,
    /// Pairs (one A cell and one B cell) per scenario, seed and bot count.
    #[serde(default = "one")]
    pub repeats: u32,
    /// Cells at once. From 2 on, the two cells of a pair always run side by side.
    #[serde(default = "two")]
    pub parallel: usize,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub analysis: Analysis,
}

fn version() -> u32 {
    1
}
fn one() -> u32 {
    1
}
fn two() -> usize {
    2
}

/// What differs between A and B.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    /// The `manhattan-engine` program. A pinned copy of it runs, so it may be rebuilt meanwhile.
    pub engine: PathBuf,
    /// Name in reports.
    #[serde(default)]
    pub label: Option<String>,
    /// Extra environment of this variant's Engine.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// The dedicated servers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServerSetup {
    pub mc_version: String,
    /// Fabric loader version, used when `jar` is not given.
    pub loader_version: String,
    pub mods: Vec<ModSource>,
    /// `java` program; `None`: Deming's own runtime.
    pub java: Option<PathBuf>,
    /// Fabric server launcher; `None`: downloaded once.
    pub jar: Option<PathBuf>,
    /// Folder with an installed server's `libraries`, `versions` and `.fabric/server`. It is only read.
    /// `None`: the launcher installs them once into Deming's cache.
    pub files: Option<PathBuf>,
    /// Heap in MiB; `None`: 2048 for flat suites, 3072 for terrain, 8192 for real jobs.
    pub ram_mb: Option<u64>,
    pub jvm_args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Extra `server.properties`; they win over the scenario's.
    pub properties: BTreeMap<String, String>,
    pub cpu_cores: usize,
    pub priority: ProcessPriority,
    /// Parent of the short temp directories (one per cell); `None`: `<workspace>/t`.
    pub temp_dir: Option<PathBuf>,
}

impl Default for ServerSetup {
    fn default() -> Self {
        Self {
            mc_version: "26.3".to_string(),
            loader_version: "0.20.1".to_string(),
            mods: Vec::new(),
            java: None,
            jar: None,
            files: None,
            ram_mb: None,
            jvm_args: Vec::new(),
            env: BTreeMap::new(),
            properties: BTreeMap::new(),
            cpu_cores: 2,
            priority: ProcessPriority::BelowNormal,
            temp_dir: None,
        }
    }
}

/// How each cell runs its bots, whatever the variant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct EngineSetup {
    /// Engine processes per server; the bots are split between them.
    pub processes: usize,
    /// How often a dead Engine is started again.
    pub restarts: u32,
    pub ram_mb: u64,
    pub cpu_cores: usize,
    pub priority: ProcessPriority,
    pub env: BTreeMap<String, String>,
}

impl Default for EngineSetup {
    fn default() -> Self {
        Self {
            processes: 1,
            restarts: 5,
            ram_mb: 1024,
            cpu_cores: 2,
            priority: ProcessPriority::Normal,
            env: BTreeMap::new(),
        }
    }
}

/// A kind of work.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Scenario {
    /// Generated suite cases, split into servers the way Manhattan's `server_run.py` does it.
    SuiteCases {
        id: String,
        cases: PathBuf,
        #[serde(default)]
        families: Vec<String>,
        /// Only cases whose id contains one of these.
        #[serde(default)]
        only: Vec<String>,
        /// Only this many cases, spread over the families.
        #[serde(default)]
        total: Option<usize>,
        /// Servers for the flat cases. Every terrain seed gets one more.
        #[serde(default = "one_server")]
        servers: usize,
        /// Bots per server, unless `bots` lists counts.
        #[serde(default = "slots")]
        slots: usize,
        #[serde(default)]
        timeout_secs: Option<u64>,
    },
    /// A ready `batch.json` for one server.
    SuiteBatch {
        id: String,
        batch: PathBuf,
        #[serde(default)]
        timeout_secs: Option<u64>,
    },
    /// One real Fleet job on a copy of a world.
    RealJob {
        id: String,
        project: PathBuf,
        world: WorldSource,
        #[serde(default = "real_bots")]
        bots: usize,
        /// Start position, `"x y z"`.
        start: String,
        /// Time limit of the job.
        #[serde(default = "real_minutes")]
        minutes: u64,
        /// Extra `server.properties`, e.g. `manhattan-real-raid`.
        #[serde(default)]
        properties: BTreeMap<String, String>,
    },
}

fn one_server() -> usize {
    1
}
fn slots() -> usize {
    32
}
fn real_bots() -> usize {
    16
}
fn real_minutes() -> u64 {
    60
}

impl Scenario {
    pub fn id(&self) -> &str {
        match self {
            Self::SuiteCases { id, .. } | Self::SuiteBatch { id, .. } | Self::RealJob { id, .. } => id,
        }
    }
}

/// What to do when other servers or Engines run on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnBusy {
    /// Wait until they are gone.
    #[default]
    Wait,
    /// Stop with an error.
    Fail,
    /// Measure anyway.
    Ignore,
}

/// Use of the machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Limits {
    pub on_busy: OnBusy,
    pub cpu_policy: CpuPolicy,
    /// RAM that must stay free on the machine, in MiB.
    pub free_ram_mb: u64,
    /// Disk space that must stay free, in MiB.
    pub free_disk_mb: u64,
    /// Keep the world of a passed cell too.
    pub keep_passed_worlds: bool,
    /// Keep the worlds of failed cells...
    #[serde(default = "yes")]
    pub keep_failed_worlds: bool,
    /// ...until they use this much disk space in MiB. The first ones stay.
    pub kept_worlds_mb: u64,
    /// How often a cell runs again after an infrastructure failure.
    pub infra_retries: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            on_busy: OnBusy::Wait,
            cpu_policy: CpuPolicy::None,
            free_ram_mb: 8 * 1024,
            free_disk_mb: 10 * 1024,
            keep_passed_worlds: false,
            keep_failed_worlds: true,
            kept_worlds_mb: 40 * 1024,
            infra_retries: 1,
        }
    }
}

/// How the verdict is reached.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Analysis {
    /// Fewer complete pairs than this give no verdict.
    pub min_pairs: usize,
    /// Time differences below this share are not worth a verdict.
    pub min_effect: f64,
    pub bootstrap_samples: usize,
    /// Seed of the bootstrap: the same data gives the same report.
    pub bootstrap_seed: u64,
}

impl Default for Analysis {
    fn default() -> Self {
        Self { min_pairs: 8, min_effect: 0.02, bootstrap_samples: 10_000, bootstrap_seed: 1 }
    }
}

impl ExperimentSpec {
    /// Reads and checks an experiment file. Relative paths in it are relative to the file.
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        let toml = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml"));
        let mut spec: Self = if toml { toml::from_str(&text)? } else { serde_json::from_str(&text)? };
        let base = std::path::absolute(path)?.parent().map(Path::to_path_buf).unwrap_or_default();
        spec.resolve_paths(&base);
        spec.check()?;
        Ok(spec)
    }

    fn resolve_paths(&mut self, base: &Path) {
        let fix = |p: &mut PathBuf| {
            if p.is_relative() {
                *p = base.join(&*p);
            }
        };
        fix(&mut self.a.engine);
        fix(&mut self.b.engine);
        for p in [&mut self.server.java, &mut self.server.jar, &mut self.server.files, &mut self.server.temp_dir]
            .into_iter()
            .flatten()
        {
            fix(p);
        }
        for m in &mut self.server.mods {
            if let ModSource::LocalPath(p) = m {
                fix(p);
            }
        }
        for s in &mut self.scenarios {
            match s {
                Scenario::SuiteCases { cases, .. } => fix(cases),
                Scenario::SuiteBatch { batch, .. } => fix(batch),
                Scenario::RealJob { project, world, .. } => {
                    fix(project);
                    match world {
                        WorldSource::Folder { path, .. } => fix(path),
                        WorldSource::Snapshot { archive, .. } => fix(archive),
                        WorldSource::Generated { .. } => {}
                    }
                }
            }
        }
    }

    /// Finds mistakes before anything is copied or started.
    pub fn check(&self) -> Result<()> {
        ensure!(self.version == 1, "experiment version {} is not supported (this Deming knows 1)", self.version);
        ensure!(!self.name.trim().is_empty(), "the experiment needs a name");
        ensure!(!self.scenarios.is_empty(), "the experiment has no scenarios");
        ensure!(self.repeats >= 1 && self.parallel >= 1, "repeats and parallel must be at least 1");
        ensure!(self.engine.processes >= 1, "engine.processes must be at least 1");
        ensure!(self.bots.iter().all(|b| (1..=100).contains(b)), "bot counts must be between 1 and 100");
        ensure!(
            self.analysis.min_pairs >= 2 && self.analysis.bootstrap_samples >= 1000,
            "analysis needs min_pairs >= 2 and bootstrap_samples >= 1000"
        );
        let mut ids = std::collections::HashSet::new();
        for s in &self.scenarios {
            let id = s.id();
            ensure!(
                !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
                "scenario id '{id}' may only have letters, digits, '-', '_' and '.'"
            );
            ensure!(ids.insert(id), "scenario id '{id}' is used twice");
        }
        for v in [&self.a, &self.b] {
            ensure!(v.engine.is_file(), "Engine {} does not exist", v.engine.display());
        }
        Ok(())
    }

    /// Name of a variant in reports.
    pub fn label(&self, side: crate::plan::Side) -> String {
        let v = self.variant(side);
        v.label.clone().unwrap_or_else(|| side.letter().to_string())
    }

    pub fn variant(&self, side: crate::plan::Side) -> &Variant {
        match side {
            crate::plan::Side::A => &self.a,
            crate::plan::Side::B => &self.b,
        }
    }
}
