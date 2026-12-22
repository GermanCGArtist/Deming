use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use deming_core::{
    AccountRef, EngineGroupReport, EngineMode, EngineOutputAccumulator, EngineSpec, InstanceResult,
    InstanceState, ProcessPriority, RunEvent, TestJobSpec,
};
use deming_runner::{configure_tokio_child, CpuSet, JobHandle};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{watch, Semaphore};

use super::*;

fn identifier(s: &str) -> bool {
    (1..=16).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// Resolves the `manhattan-engine` binary using:
/// 1) explicit override (`EngineSpec::binary_path` or CLI `--engine-bin`),
/// 2) `MANHATTAN_ENGINE` environment variable,
/// 3) `DemingConfig::manhattan_engine_path`.
pub fn resolve_engine_binary(
    config: &DemingConfig,
    override_path: Option<&Path>,
) -> Result<PathBuf> {
    let candidate = if let Some(p) = override_path {
        p.to_path_buf()
    } else if let Some(env_val) = std::env::var_os("MANHATTAN_ENGINE") {
        if !env_val.is_empty() {
            PathBuf::from(env_val)
        } else if let Some(ref cfg_path) = config.manhattan_engine_path {
            cfg_path.clone()
        } else {
            anyhow::bail!(
                "Manhattan Engine binary not configured: set MANHATTAN_ENGINE, pass --engine-bin, or run `deming config set --manhattan-engine <PATH>`"
            );
        }
    } else if let Some(ref cfg_path) = config.manhattan_engine_path {
        cfg_path.clone()
    } else {
        anyhow::bail!(
            "Manhattan Engine binary not configured: set MANHATTAN_ENGINE, pass --engine-bin, or run `deming config set --manhattan-engine <PATH>`"
        );
    };

    ensure!(
        candidate.is_absolute() && candidate.is_file(),
        "Manhattan Engine path '{}' must be an existing absolute executable file",
        candidate.display()
    );
    Ok(candidate)
}

fn check(config: &DemingConfig, job: &TestJobSpec) -> Result<HashMap<String, PathBuf>> {
    let srv = job
        .server
        .as_ref()
        .context("engine tests require a dedicated server")?;
    ensure!(
        (srv.mc_version == "26.3" || srv.mc_version.starts_with("26.3."))
            && !srv.online_mode
            && srv.port.is_none()
            && srv.auto_connect_clients
            && srv.server_properties.get("server-ip").map(String::as_str) == Some("127.0.0.1"),
        "engine tests require an auto-connected offline loopback 26.3 server on a dynamic port"
    );

    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    for client in &job.instances {
        ids.insert(client.id.to_ascii_lowercase());
        let AccountRef::Offline { username } = &client.account else {
            anyhow::bail!("only offline clients allowed in Manhattan Engine jobs")
        };
        ensure!(
            names.insert(username.to_ascii_lowercase()),
            "duplicate offline identity '{username}'"
        );
    }

    let mut binaries = HashMap::with_capacity(job.engines.len());
    for e in &job.engines {
        let mode = e.resolved_mode();
        match mode {
            EngineMode::JoinProbe | EngineMode::FleetProbe => {}
            EngineMode::LeaseProbe => {
                ensure!(
                    e.effective_require_fleet()
                        && srv
                            .server_properties
                            .get("manhattan-fleet-bench")
                            .map(String::as_str)
                            == Some("rust_leases_4")
                        && srv.test_rule.is_some(),
                    "lease-probe requires require_fleet, manhattan-fleet-bench=rust_leases_4, and a server test_rule"
                );
            }
            EngineMode::Worker => {
                ensure!(
                    e.effective_require_fleet(),
                    "worker mode requires require_fleet=true"
                );
                for key in super::BRIDGE_PROPERTIES {
                    if let Some(value) = srv.server_properties.get(key) {
                        ensure!(!value.trim().is_empty(), "{key} server property cannot be empty");
                    }
                }
                // between two projects the bridge waits for a file only Manhattan's own harness writes
                ensure!(
                    !srv.server_properties.get("manhattan-real-project").is_some_and(|p| p.contains(';')),
                    "manhattan-real-project must name one project"
                );
            }
        }

        ensure!(
            identifier(&e.id) && ids.insert(e.id.to_ascii_lowercase()),
            "invalid or duplicate engine id '{}'",
            e.id
        );
        ensure!(!e.workers.is_empty(), "engine '{}' has no workers", e.id);
        for w in &e.workers {
            ensure!(
                identifier(w) && names.insert(w.to_ascii_lowercase()),
                "invalid or duplicate worker '{w}'"
            );
        }

        let bin = resolve_engine_binary(config, e.binary_path.as_deref())?;
        binaries.insert(e.id.clone(), bin);
    }

    if job.engines.iter().any(|e| {
        matches!(
            e.resolved_mode(),
            EngineMode::LeaseProbe | EngineMode::Worker
        )
    }) {
        let limits = ResourceScheduler::from_limits(&config.global_limits);
        let required_ram: u64 = job.engines.iter().map(EngineSpec::effective_ram_mb).sum();
        ensure!(
            limits.max_concurrent_instances() >= job.engines.len()
                && limits.max_total_ram_mb() >= required_ram,
            "Manhattan Engine job requires max_concurrent_instances >= {} and max_total_ram_mb >= {} MiB",
            job.engines.len(),
            required_ram
        );
    }

    Ok(binaries)
}

pub(crate) fn validate(config: &DemingConfig, job: &TestJobSpec) -> Result<HashMap<String, PathBuf>> {
    if job.engines.is_empty() {
        return Ok(HashMap::new());
    }
    check(config, job)
}

/// Applies optional CLI/runtime engine binary overrides across all engines in a [`TestJobSpec`].
pub fn apply_engine_binary_override(job: &mut TestJobSpec, binary: Option<&Path>) {
    if let Some(bin) = binary {
        for engine in &mut job.engines {
            if engine.binary_path.is_none() {
                engine.binary_path = Some(bin.to_path_buf());
            }
        }
    }
}

/// Why the orchestrator ends the Engines before they exit by themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EngineStop {
    /// The server reported its result: exit within the grace period.
    Finished { grace: Duration },
    /// The server is gone.
    ServerGone,
}

/// Everything one Engine process group needs.
pub(crate) struct EngineRun {
    pub run_id: Uuid,
    pub spec: EngineSpec,
    pub binary: PathBuf,
    pub port: u16,
    pub instances_root: PathBuf,
    pub timeout_secs: u64,
    pub cpus: Option<CpuSet>,
    pub priority: ProcessPriority,
    pub abort: Arc<AbortHandle>,
    pub stop: watch::Receiver<Option<EngineStop>>,
    pub event_tx: mpsc::UnboundedSender<RunEvent>,
    pub log_permits: Option<Arc<Semaphore>>,
    pub recorder: Option<Recorder>,
    pub on_registered: Option<InstanceRegisteredCallback>,
}

/// How one Engine process ended.
enum ProcessEnd {
    Exited(std::process::ExitStatus),
    WaitError(std::io::Error),
    Stopped(EngineStop),
    Aborted,
    TimedOut,
}

/// State of one engine group that outlives a restart of its process.
struct EngineOutput {
    acc: EngineOutputAccumulator,
    progress: LiveProgress,
}

impl EngineRun {
    fn state(&self, state: InstanceState, message: impl Into<String>) {
        emit_instance_state(&self.event_tx, self.run_id, &self.spec.id, state, Some(message.into()));
    }

    fn command(&self, dir: &Path) -> tokio::process::Command {
        let mode = self.spec.resolved_mode();
        let mut cmd = tokio::process::Command::new(&self.binary);
        cmd.arg(mode.as_cli_arg())
            .arg(self.port.to_string())
            .args(&self.spec.workers)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if mode == EngineMode::Worker && !self.spec.env.contains_key("MANHATTAN_WORKER_TIMEOUT_SECS") {
            let secs = self.spec.worker_timeout_secs.unwrap_or(self.timeout_secs);
            cmd.env("MANHATTAN_WORKER_TIMEOUT_SECS", secs.to_string());
        }
        cmd.envs(&self.spec.env);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        cmd
    }

    async fn log_line(&self, line: String) {
        if let Some(permits) = &self.log_permits {
            if let Ok(p) = permits.acquire().await {
                p.forget();
            }
        }
        let _ = self.event_tx.send(RunEvent::LogLine {
            run_id: self.run_id,
            source: self.spec.id.clone(),
            line,
            timestamp: Utc::now(),
        });
    }

    async fn read_stdout(&self, pipe: tokio::process::ChildStdout, out: &mut EngineOutput) {
        let mut reader = BufReader::new(pipe);
        let mut raw = Vec::new();
        while let Some(line) = next_line(&mut reader, &mut raw).await {
            let trimmed = line.trim();
            if trimmed.starts_with('{') {
                let event = serde_json::from_str::<Value>(trimmed).ok();
                if let Some(r) = &self.recorder {
                    r.engine_line(&self.spec.id, trimmed, event.as_ref()).await;
                }
                if let Some(event) = event {
                    out.acc.push_event(&event);
                    out.progress.push(self, &event);
                }
            }
            self.log_line(line).await;
        }
    }

    async fn read_stderr(&self, pipe: tokio::process::ChildStderr, path: &Path) {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()
            .map(|f| std::io::BufWriter::with_capacity(64 * 1024, f));
        let mut reader = BufReader::new(pipe);
        let mut raw = Vec::new();
        while let Some(line) = next_line(&mut reader, &mut raw).await {
            if let Some(f) = &mut file {
                let _ = writeln!(f, "{line}");
            }
            self.log_line(line).await;
        }
    }

    /// Runs one process to its end. Its output is read completely before this returns.
    async fn run_process(
        &self,
        dir: &Path,
        deadline: tokio::time::Instant,
        out: &mut EngineOutput,
    ) -> Result<ProcessEnd> {
        let mut child = self
            .command(dir)
            .spawn()
            .with_context(|| format!("failed to spawn '{}'", self.binary.display()))?;
        // without the Job Object a crash of Deming would leave the Engine behind
        let job = JobHandle::new().and_then(|j| j.assign_tokio_child(&child).map(|()| j));
        let job = match job.and_then(|j| {
            configure_tokio_child(&child, self.cpus.as_ref(), self.priority).map(|()| j)
        }) {
            Ok(j) => j,
            Err(e) => {
                // an Engine that already exited cannot be configured: its exit code says more
                if let Ok(Some(status)) = child.try_wait() {
                    return Ok(ProcessEnd::Exited(status));
                }
                let _ = child.kill().await;
                return Err(e.into());
            }
        };
        self.state(
            InstanceState::Running,
            match child.id() {
                Some(p) => format!("running {} (pid {p})", self.spec.resolved_mode().as_cli_arg()),
                None => format!("running {}", self.spec.resolved_mode().as_cli_arg()),
            },
        );

        let _watch = self.recorder.as_ref().zip(child.id()).map(|(r, pid)| r.watch(&self.spec.id, pid));

        let stdout = child.stdout.take().context("Engine stdout is not piped")?;
        let stderr = child.stderr.take().context("Engine stderr is not piped")?;
        let stderr_path = dir.join("stderr.log");
        let mut stop = self.stop.clone();

        let wait = async {
            let end = tokio::select! {
                status = child.wait() => match status {
                    Ok(s) => ProcessEnd::Exited(s),
                    Err(e) => ProcessEnd::WaitError(e),
                },
                () = self.abort.cancelled() => ProcessEnd::Aborted,
                () = tokio::time::sleep_until(deadline) => ProcessEnd::TimedOut,
                reason = stopped(&mut stop) => {
                    if let EngineStop::Finished { grace } = reason {
                        let _ = tokio::time::timeout(grace, child.wait()).await;
                    }
                    ProcessEnd::Stopped(reason)
                }
            };
            let _ = job.terminate_all();
            let _ = child.kill().await;
            end
        };
        let ((), (), end) = tokio::join!(
            self.read_stdout(stdout, out),
            self.read_stderr(stderr, &stderr_path),
            wait
        );
        Ok(end)
    }

    /// Runs the group, restarting a dead Engine as often as its spec allows.
    pub(crate) async fn run(mut self) -> (InstanceResult, EngineGroupReport) {
        let dir = self.instances_root.join(&self.spec.id);
        let run_abort = Arc::clone(&self.abort);
        let own_abort = Arc::new(AbortHandle::new());
        if let Some(cb) = &self.on_registered {
            cb(&self.spec.id, (*own_abort).clone(), &dir);
        }
        let link = {
            let own = Arc::clone(&own_abort);
            tokio::spawn(async move {
                run_abort.cancelled().await;
                let _ = own.abort();
            })
        };
        self.abort = own_abort;

        let start = Utc::now();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(self.timeout_secs.max(1));
        let mut out = EngineOutput {
            acc: EngineOutputAccumulator::new(&self.spec),
            progress: LiveProgress::default(),
        };
        let mut restarts = 0;
        self.state(
            InstanceState::Starting,
            format!(
                "starting Manhattan {} ({} worker(s))",
                self.spec.resolved_mode().as_cli_arg(),
                self.spec.workers.len()
            ),
        );
        let end = loop {
            let end = match std::fs::create_dir_all(&dir) {
                Ok(()) => self.run_process(&dir, deadline, &mut out).await,
                Err(e) => Err(anyhow::Error::from(e).context(format!("engine dir {}", dir.display()))),
            };
            let died = matches!(end, Ok(ProcessEnd::Exited(_) | ProcessEnd::WaitError(_)));
            if !died || restarts >= self.spec.restarts || self.server_ended().await {
                break end;
            }
            restarts += 1;
            let code = match &end {
                Ok(ProcessEnd::Exited(s)) => s.to_string(),
                _ => "unknown".to_string(),
            };
            self.state(InstanceState::Starting, format!("Engine ended ({code}), restart {restarts}"));
        };
        link.abort();
        self.report(out.acc, end, restarts, start, self.server_result_seen())
    }

    fn server_result_seen(&self) -> bool {
        matches!(*self.stop.borrow(), Some(EngineStop::Finished { .. }))
    }

    /// Whether the server has nothing left to do for a restarted Engine. The Engine often exits a moment before
    /// the server's last line is read.
    async fn server_ended(&self) -> bool {
        let mut stop = self.stop.clone();
        tokio::time::timeout(Duration::from_secs(1), stopped(&mut stop)).await.is_ok()
    }

    fn report(
        &self,
        acc: EngineOutputAccumulator,
        end: Result<ProcessEnd>,
        restarts: u32,
        start: chrono::DateTime<Utc>,
        result_seen: bool,
    ) -> (InstanceResult, EngineGroupReport) {
        let finished_at = Utc::now();
        let duration_ms = (finished_at - start).num_milliseconds().max(0) as u64;
        let mut exit_code = None;
        let error = match &end {
            Ok(ProcessEnd::Exited(status)) => {
                exit_code = status.code();
                (!status.success()).then(|| format!("Engine exited with {status}"))
            }
            Ok(ProcessEnd::WaitError(e)) => Some(format!("Engine wait error: {e}")),
            Ok(ProcessEnd::Stopped(EngineStop::ServerGone)) => Some("the server exited".to_string()),
            Ok(ProcessEnd::Stopped(EngineStop::Finished { .. })) => None,
            Ok(ProcessEnd::Aborted) => Some("aborted".to_string()),
            Ok(ProcessEnd::TimedOut) => Some(format!("Engine timed out after {}s", self.timeout_secs)),
            Err(e) => Some(format!("{e:#}")),
        };
        let (mut group, verified) = acc.finish(exit_code, Some(duration_ms), error);
        group.restarts = restarts;
        // once the server has judged the work, a missing farewell from the Engine means nothing
        let judged = result_seen && !matches!(end, Ok(ProcessEnd::Aborted | ProcessEnd::TimedOut));
        if judged {
            group.passed = true;
            group.reason = None;
        }
        let passed = judged || verified.is_ok();
        let reason = if judged { None } else { verified.err() };
        let state = match &end {
            Ok(ProcessEnd::Aborted) => InstanceState::Aborted,
            Ok(ProcessEnd::TimedOut) => InstanceState::TimedOut,
            _ if passed => InstanceState::Passed,
            _ => InstanceState::Failed,
        };
        let message = reason.clone().unwrap_or_else(|| {
            if judged {
                "the server reported its result".to_string()
            } else {
                format!("{} worker(s) passed", group.workers.len())
            }
        });
        let _ = self.event_tx.send(RunEvent::TestEvaluated {
            run_id: self.run_id,
            instance_id: self.spec.id.clone(),
            passed,
            reason: message.clone(),
            timestamp: finished_at,
        });
        self.state(state, message);
        let result = InstanceResult {
            instance_id: self.spec.id.clone(),
            state,
            exit_code,
            passed,
            reason,
            started_at: Some(start),
            finished_at: Some(finished_at),
            log_path: Some(Path::new("instances").join(&self.spec.id).join("latest.log")),
            screenshots: Vec::new(),
            duration_ms: Some(duration_ms),
            attempts: restarts + 1,
        };
        (result, group)
    }
}

/// Waits for a stop order; pending forever when none can come any more.
async fn stopped(rx: &mut watch::Receiver<Option<EngineStop>>) -> EngineStop {
    loop {
        if let Some(s) = *rx.borrow_and_update() {
            return s;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Next output line. Invalid UTF-8 is replaced: it must not end the log.
async fn next_line(reader: &mut (impl AsyncBufReadExt + Unpin), raw: &mut Vec<u8>) -> Option<String> {
    raw.clear();
    match reader.read_until(b'\n', raw).await {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(String::from_utf8_lossy(raw).trim_end_matches(['\r', '\n']).to_string()),
    }
}

/// Counters behind the live progress events of one engine group.
#[derive(Default)]
struct LiveProgress {
    ready: HashSet<String>,
    done: HashSet<String>,
    chunks: u64,
}

impl LiveProgress {
    fn push(&mut self, run: &EngineRun, event: &Value) {
        let text = |key: &str| event.get(key).and_then(Value::as_str).unwrap_or("");
        let worker = text("worker");
        let total = run.spec.workers.len() as u64;
        let (phase, completed, total, message) = match text("event") {
            "ready" => {
                self.ready.insert(worker.to_string());
                let n = self.ready.len() as u64;
                ("workers_ready", n, total, format!("{n}/{total} bot(s) ready"))
            }
            "chunk_done" => {
                self.chunks += 1;
                ("chunks_done", self.chunks, 0, format!("{worker} completed chunk {}", text("chunkKey")))
            }
            "suite_run" => ("suite_case", 0, 0, format!("{worker} running {}", text("caseId"))),
            "probe_passed" | "worker_done" => {
                self.done.insert(worker.to_string());
                let n = self.done.len() as u64;
                ("workers_done", n, total, format!("{n}/{total} bot(s) finished"))
            }
            _ => return,
        };
        let _ = run.event_tx.send(RunEvent::Progress {
            timestamp: Utc::now(),
            run_id: run.run_id.to_string(),
            instance_id: Some(run.spec.id.clone()),
            phase: phase.to_string(),
            completed,
            total,
            message: Some(message),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deming_core::{ModLoader, ServerSpec, TestCompletionRule};
    use std::collections::BTreeMap;

    fn temp_dummy_exe(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("deming-engine-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(name);
        std::fs::write(&file, b"stub").unwrap();
        file
    }

    fn base_job(exe: &Path) -> TestJobSpec {
        TestJobSpec {
            name: "offline".into(),
            engines: vec![EngineSpec {
                id: "a".into(),
                workers: vec!["Rust01".into(), "Rust02".into()],
                require_fleet: false,
                require_lease: false,
                mode: None,
                binary_path: Some(exe.to_path_buf()),
                ram_mb: None,
                worker_timeout_secs: None,
                env: BTreeMap::new(),
                ..EngineSpec::default()
            }],
            instances: vec![],
            matrix: None,
            server: Some(ServerSpec {
                mc_version: "26.3".into(),
                loader: ModLoader::Vanilla,
                loader_version: None,
                mods: vec![],
                online_mode: false,
                port: None,
                server_properties: [("server-ip".into(), "127.0.0.1".into())].into(),
                ready_pattern: "Done".into(),
                auto_connect_clients: true,
                ram_mb: None,
                on_ready_commands: vec![],
                test_rule: None,
                ..ServerSpec::default()
            }),
            timeout_secs: 30,
            fail_fast: true,
            cloak_windows: false,
        }
    }

    #[test]
    fn private_only_and_modes_validation() {
        let exe = temp_dummy_exe("manhattan-engine.exe");
        let cfg = DemingConfig::default();

        let mut spec = base_job(&exe);
        assert!(check(&cfg, &spec).is_ok());

        spec.server.as_mut().unwrap().online_mode = true;
        assert!(check(&cfg, &spec).is_err());

        spec.server.as_mut().unwrap().online_mode = false;
        spec.server.as_mut().unwrap().server_properties.clear();
        assert!(check(&cfg, &spec).is_err());

        // Worker mode works for rust_clear_4 and suite manifests alike
        let mut worker_job = base_job(&exe);
        worker_job.engines[0].mode = Some(EngineMode::Worker);
        worker_job.engines[0].require_fleet = true;
        worker_job
            .server
            .as_mut()
            .unwrap()
            .server_properties
            .insert("manhattan-suite-manifest".into(), "batch.json".into());
        worker_job.server.as_mut().unwrap().test_rule = Some(TestCompletionRule::LogPattern {
            success_regex: "SUITE_BATCH_DONE".into(),
            failure_regex: None,
        });
        assert!(check(&cfg, &worker_job).is_ok());

        let _ = std::fs::remove_dir_all(exe.parent().unwrap());
    }

    #[test]
    fn reject_collisions_and_resolve_binary_from_config() {
        let exe = temp_dummy_exe("manhattan-engine.exe");
        let cfg = DemingConfig {
            manhattan_engine_path: Some(exe.clone()),
            ..DemingConfig::default()
        };

        let resolved = resolve_engine_binary(&cfg, None).unwrap();
        assert_eq!(resolved, exe);

        let mut spec = base_job(&exe);
        spec.engines[0].binary_path = None;
        spec.engines.push(EngineSpec {
            id: "b".into(),
            workers: vec!["rust01".into()],
            require_fleet: false,
            require_lease: false,
            mode: None,
            binary_path: None,
            ram_mb: None,
            worker_timeout_secs: None,
            env: BTreeMap::new(),
            ..EngineSpec::default()
        });
        assert!(check(&cfg, &spec).is_err());

        spec.engines[1].workers = vec!["Rust03".into()];
        assert!(check(&cfg, &spec).is_ok());

        spec.engines[1].id = "../escape".into();
        assert!(check(&cfg, &spec).is_err());

        let _ = std::fs::remove_dir_all(exe.parent().unwrap());
    }

    #[tokio::test]
    async fn run_streams_logs_and_parses_manhattan_events() {
        let temp_dir = std::env::temp_dir().join(format!("deming-eng-run-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).unwrap();

        #[cfg(windows)]
        let (bin, args_spec) = {
            let script = temp_dir.join("mock_engine.cmd");
            std::fs::write(
                &script,
                "@echo off\r\necho {\"event\":\"ready\",\"worker\":\"Rust01\",\"chunk\":true}\r\necho {\"event\":\"chunk_done\",\"worker\":\"Rust01\",\"chunkKey\":\"clear/8,8\",\"accepted\":true}\r\necho {\"event\":\"probe_passed\",\"worker\":\"Rust01\",\"fleet\":true,\"chunks\":1}\r\n",
            )
            .unwrap();
            (script, vec!["Rust01".to_string()])
        };

        #[cfg(not(windows))]
        let (bin, args_spec) = {
            use std::os::unix::fs::PermissionsExt;
            let script = temp_dir.join("mock_engine.sh");
            std::fs::write(
                &script,
                "#!/bin/sh\necho '{\"event\":\"ready\",\"worker\":\"Rust01\",\"chunk\":true}'\necho '{\"event\":\"chunk_done\",\"worker\":\"Rust01\",\"chunkKey\":\"clear/8,8\",\"accepted\":true}'\necho '{\"event\":\"probe_passed\",\"worker\":\"Rust01\",\"fleet\":true,\"chunks\":1}'\n",
            )
            .unwrap();
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).unwrap();
            (script, vec!["Rust01".to_string()])
        };

        let spec = EngineSpec {
            id: "eng1".into(),
            workers: args_spec,
            require_fleet: true,
            require_lease: false,
            mode: Some(EngineMode::Worker),
            binary_path: Some(bin.clone()),
            ram_mb: Some(256),
            worker_timeout_secs: Some(15),
            env: BTreeMap::new(),
            ..EngineSpec::default()
        };

        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_stop_tx, stop) = watch::channel(None);
        let (res, report) = EngineRun {
            run_id: Uuid::new_v4(),
            spec,
            binary: bin,
            port: 25565,
            instances_root: temp_dir.join("instances"),
            timeout_secs: 30,
            cpus: None,
            priority: ProcessPriority::Normal,
            abort: Arc::new(AbortHandle::new()),
            stop,
            event_tx: tx,
            log_permits: None,
            recorder: None,
            on_registered: None,
        }
        .run()
        .await;

        assert!(res.passed, "expected pass, got reason={:?}", res.reason);
        assert_eq!(res.state, InstanceState::Passed);
        assert!(report.passed);
        assert_eq!(report.workers[0].chunks_completed, 1);

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert!(events
            .iter()
            .any(|e| matches!(e, RunEvent::LogLine { source, .. } if source == "eng1")));
        assert!(events
            .iter()
            .any(|e| matches!(e, RunEvent::TestEvaluated { passed: true, .. })));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
