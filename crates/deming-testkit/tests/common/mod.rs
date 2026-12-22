//! A Deming workspace of its own per test, and jobs that use the fake programs.
#![allow(dead_code, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use deming_core::{DemingConfig, EngineMode, EngineSpec, ModLoader, RunManifest, ServerSpec, TestJobSpec};
use deming_engine::{execute_job_with_options, JobExecutionOptions, PreparedServer};
use deming_runner::AbortHandle;
use serde_json::json;
use uuid::Uuid;

/// Cases of [`Lab::batch`].
pub const CASES: usize = 6;

pub fn fake_server() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-server"))
}

pub fn fake_engine() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-engine"))
}

pub struct Lab {
    pub root: PathBuf,
    pub config: DemingConfig,
}

impl Drop for Lab {
    fn drop(&mut self) {
        if !std::thread::panicking() && std::env::var_os("KEEP_LAB").is_none() {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

fn env_of(pairs: &[(&str, &str)], pids: &Path) -> BTreeMap<String, String> {
    let mut m: BTreeMap<String, String> = pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
    m.insert("FAKE_PID_DIR".into(), pids.to_string_lossy().into_owned());
    m
}

impl Lab {
    pub fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("deming-lab-{name}-{}", &Uuid::new_v4().simple().to_string()[..8]));
        std::fs::create_dir_all(&root).unwrap();
        // tests must neither wait for nor block the real runs of this machine
        std::env::set_var("DEMING_BUDGET_DIR", root.join("budget"));
        let config = DemingConfig {
            workspace_dir: root.join("ws"),
            manhattan_engine_path: Some(fake_engine()),
            ..DemingConfig::default()
        };
        Self { root, config }
    }

    pub fn pids(&self) -> PathBuf {
        self.root.join("pids")
    }

    /// A batch of two slots with three cases each.
    pub fn batch(&self) -> PathBuf {
        let path = self.root.join("batch.json");
        let slot = |b: usize| {
            json!({"bot": format!("S00B0{b}"), "cases": (0..CASES / 2)
                .map(|c| json!({"id": format!("fam_{b}/{c:03}"), "family": format!("fam_{b}"), "limit_s": 10 + c}))
                .collect::<Vec<_>>()})
        };
        std::fs::write(&path, json!({"night": false, "seed": null, "slots": [slot(0), slot(1)]}).to_string()).unwrap();
        path
    }

    fn job(&self, props: &[(&str, String)], server: &[(&str, &str)], engine: &[(&str, &str)]) -> TestJobSpec {
        let mut server_properties: BTreeMap<String, String> =
            props.iter().map(|(k, v)| ((*k).into(), v.clone())).collect();
        server_properties.insert("server-ip".into(), "127.0.0.1".into());
        TestJobSpec {
            name: "lab".into(),
            engines: vec![EngineSpec {
                id: "engine".into(),
                workers: vec!["S00B00".into(), "S00B01".into()],
                mode: Some(EngineMode::Worker),
                env: env_of(engine, &self.pids()),
                ..EngineSpec::default()
            }],
            instances: Vec::new(),
            matrix: None,
            server: Some(ServerSpec {
                mc_version: "26.3".into(),
                loader: ModLoader::Fabric,
                server_properties,
                env: env_of(server, &self.pids()),
                ram_mb: Some(512),
                ..ServerSpec::default()
            }),
            timeout_secs: 60,
            fail_fast: true,
            cloak_windows: false,
        }
    }

    pub fn suite_job(&self, server: &[(&str, &str)], engine: &[(&str, &str)]) -> TestJobSpec {
        let batch = self.batch().to_string_lossy().replace('\\', "/").replace(':', "\\:");
        self.job(&[("manhattan-suite-batch", batch)], server, engine)
    }

    pub fn real_job(&self, server: &[(&str, &str)], engine: &[(&str, &str)]) -> TestJobSpec {
        self.job(&[("manhattan-real-project", "p.mproj".into()), ("manhattan-real-bots", "2".into())], server, engine)
    }

    /// Files of an installed server, cases on disk and a world, for experiments.
    pub fn experiment_files(&self) {
        let r = &self.root;
        for d in ["files/libraries/org", "files/versions/26.3", "files/.fabric/server", "cases", "world/region"] {
            std::fs::create_dir_all(r.join(d)).unwrap();
        }
        for (f, text) in [
            ("files/libraries/org/lib.jar", "library"),
            ("files/versions/26.3/server-26.3.jar", "server"),
            ("files/.fabric/server/remapped.jar", "remapped"),
            ("launcher.jar", "launcher"),
            ("fleet.jar", "fleet mod"),
            ("job.mproj", "project"),
            ("world/level.dat", "level"),
            ("world/region/r.0.0.mca", "original"),
            ("world/session.lock", ""),
        ] {
            std::fs::write(r.join(f), text).unwrap();
        }
        for i in 0..12 {
            let fam = if i % 2 == 0 { "clear_box" } else { "goto_far" };
            let case = json!({"id": format!("{fam}/{i:03}"), "family": fam, "limit_s": 20 + i, "world_seed": null,
                              "setup": ["fill 1 2 3 4 5 6 stone"], "script": ["goto(pos(1, 2, 3))"], "checks": []});
            std::fs::write(r.join(format!("cases/c{i:03}.json")), case.to_string()).unwrap();
        }
    }

    /// An experiment on the fake programs; `extra` replaces top-level keys.
    pub fn experiment_json(&self, server: &[(&str, &str)], a: &[(&str, &str)], b: &[(&str, &str)], extra: serde_json::Value) -> serde_json::Value {
        let pids = self.pids();
        let mut spec = json!({
            "name": "lab",
            "a": {"engine": fake_engine(), "env": env_of(a, &pids)},
            "b": {"engine": fake_engine(), "env": env_of(b, &pids)},
            "server": {"java": fake_server(), "jar": "launcher.jar", "files": "files", "ram_mb": 256,
                       "mods": [{"local_path": "fleet.jar"}], "env": env_of(server, &pids)},
            "engine": {"ram_mb": 128, "restarts": 0},
            "scenarios": [{"kind": "suite_cases", "id": "suite", "cases": "cases", "servers": 1, "slots": 4}],
            "limits": {"on_busy": "ignore", "free_ram_mb": 0, "free_disk_mb": 1},
            "analysis": {"bootstrap_samples": 2000}
        });
        for (k, v) in extra.as_object().unwrap() {
            spec[k] = v.clone();
        }
        spec
    }

    pub fn write_spec(&self, spec: &serde_json::Value) -> PathBuf {
        let path = self.root.join("experiment.json");
        std::fs::write(&path, spec.to_string()).unwrap();
        path
    }

    pub async fn run(&self, job: &TestJobSpec) -> anyhow::Result<RunManifest> {
        self.run_with(job, Arc::new(AbortHandle::new())).await
    }

    pub async fn run_with(&self, job: &TestJobSpec, abort: Arc<AbortHandle>) -> anyhow::Result<RunManifest> {
        let options = JobExecutionOptions {
            prepared_server: Some(PreparedServer {
                dir: None,
                java_exe: fake_server(),
                server_jar: None,
                jvm_args: Vec::new(),
                program_args: Vec::new(),
            }),
            ..JobExecutionOptions::default()
        };
        execute_job_with_options(&self.config, job, abort, None, options).await
    }

    /// Name of the run's folder below `runs/`.
    pub fn run_dir_name(&self, run_id: Uuid) -> String {
        let id = run_id.to_string();
        std::fs::read_dir(self.config.runs_dir())
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .find(|n| n.contains(&id) || n.contains(&id[..8]))
            .unwrap()
    }

    /// Every fake process left a file with its id: none of them may still run.
    pub fn assert_no_process_left(&self) {
        let left = || -> Vec<String> {
            let running = running_fakes();
            std::fs::read_dir(self.pids())
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .filter(|n| n.rsplit('-').next().and_then(|p| p.parse().ok()).is_some_and(|p| running.contains(&p)))
                .collect()
        };
        assert!(std::fs::read_dir(self.pids()).unwrap().count() > 0, "no fake process has run");
        let start = Instant::now();
        while !left().is_empty() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(left().is_empty(), "still running: {:?}", left());
    }
}

/// Process ids of all running fake programs (ids are reused, so the name counts too).
fn running_fakes() -> Vec<u32> {
    let out = std::process::Command::new("tasklist").args(["/FO", "CSV", "/NH"]).output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.starts_with("\"fake-"))
        .filter_map(|l| l.split("\",\"").nth(1)?.parse().ok())
        .collect()
}
