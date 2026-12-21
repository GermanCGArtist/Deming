use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use deming_core::{
    parse_engine_output, AccountRef, EngineGroupReport, EngineMode, EngineOutputAccumulator,
    EngineSpec, InstanceResult, InstanceState, RunEvent, TestJobSpec,
};
use deming_runner::JobHandle;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};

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
                if let Some(manifest) = srv.server_properties.get("manhattan-suite-manifest") {
                    ensure!(
                        !manifest.trim().is_empty(),
                        "manhattan-suite-manifest server property cannot be empty"
                    );
                }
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

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run(
    run_id: Uuid,
    spec: EngineSpec,
    binary: PathBuf,
    port: u16,
    run_instances_root: PathBuf,
    timeout_secs: u64,
    scheduler: Arc<ResourceScheduler>,
    run_abort: Arc<AbortHandle>,
    event_tx: mpsc::UnboundedSender<RunEvent>,
    on_instance_registered: Option<InstanceRegisteredCallback>,
) -> (InstanceResult, EngineGroupReport) {
    let dir = run_instances_root.join(&spec.id);
    let eng_abort = AbortHandle::new();
    if let Some(ref cb) = on_instance_registered {
        cb(&spec.id, eng_abort.clone(), &dir);
    }

    let run_abort_link = Arc::clone(&run_abort);
    let eng_abort_link = eng_abort.clone();
    let abort_link_task = tokio::spawn(async move {
        run_abort_link.cancelled().await;
        let _ = eng_abort_link.abort();
    });

    let mode = spec.resolved_mode();
    let ram_mb = spec.effective_ram_mb();
    let start = Utc::now();

    emit_instance_state(
        &event_tx,
        run_id,
        &spec.id,
        InstanceState::Starting,
        Some(format!(
            "acquiring scheduler slot ({ram_mb} MiB) for Manhattan {} ({} worker(s))",
            mode.as_cli_arg(),
            spec.workers.len()
        )),
    );

    let _permit = match scheduler.acquire(ram_mb, Some(&eng_abort)).await {
        Ok(p) => p,
        Err(e) => {
            abort_link_task.abort();
            let reason = format!("scheduler acquire failed: {e}");
            let state = if eng_abort.is_aborted() || run_abort.is_aborted() {
                InstanceState::Aborted
            } else {
                InstanceState::Failed
            };
            let end = Utc::now();
            emit_instance_state(&event_tx, run_id, &spec.id, state, Some(reason.clone()));
            let (group, _) = parse_engine_output(&spec, "", None, Some(0), Some(reason.clone()));
            let res = InstanceResult {
                instance_id: spec.id,
                state,
                exit_code: None,
                passed: false,
                reason: Some(reason),
                started_at: Some(start),
                finished_at: Some(end),
                log_path: None,
                screenshots: Vec::new(),
                duration_ms: Some((end - start).num_milliseconds().max(0) as u64),
                attempts: 1,
            };
            return (res, group);
        }
    };

    if let Err(e) = std::fs::create_dir_all(&dir) {
        abort_link_task.abort();
        let reason = format!("failed to create engine dir {}: {e}", dir.display());
        emit_instance_state(
            &event_tx,
            run_id,
            &spec.id,
            InstanceState::Failed,
            Some(reason.clone()),
        );
        let (group, _) = parse_engine_output(&spec, "", None, Some(0), Some(reason.clone()));
        let end = Utc::now();
        return (
            InstanceResult {
                instance_id: spec.id,
                state: InstanceState::Failed,
                exit_code: None,
                passed: false,
                reason: Some(reason),
                started_at: Some(start),
                finished_at: Some(end),
                log_path: None,
                screenshots: Vec::new(),
                duration_ms: Some((end - start).num_milliseconds().max(0) as u64),
                attempts: 1,
            },
            group,
        );
    }

    let mut cmd = tokio::process::Command::new(&binary);
    cmd.arg(mode.as_cli_arg())
        .arg(port.to_string())
        .args(&spec.workers)
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    if mode == EngineMode::Worker && !spec.env.contains_key("MANHATTAN_WORKER_TIMEOUT_SECS") {
        let worker_timeout = spec.worker_timeout_secs.unwrap_or(timeout_secs);
        cmd.env("MANHATTAN_WORKER_TIMEOUT_SECS", worker_timeout.to_string());
    }
    if !spec.env.is_empty() {
        cmd.envs(&spec.env);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            abort_link_task.abort();
            let reason = format!("failed to spawn '{}': {e}", binary.display());
            emit_instance_state(
                &event_tx,
                run_id,
                &spec.id,
                InstanceState::Failed,
                Some(reason.clone()),
            );
            let (group, _) = parse_engine_output(&spec, "", None, Some(0), Some(reason.clone()));
            let end = Utc::now();
            return (
                InstanceResult {
                    instance_id: spec.id,
                    state: InstanceState::Failed,
                    exit_code: None,
                    passed: false,
                    reason: Some(reason),
                    started_at: Some(start),
                    finished_at: Some(end),
                    log_path: None,
                    screenshots: Vec::new(),
                    duration_ms: Some((end - start).num_milliseconds().max(0) as u64),
                    attempts: 1,
                },
                group,
            );
        }
    };

    let job_handle = JobHandle::new().ok();
    if let Some(ref jh) = job_handle {
        let _ = jh.assign_tokio_child(&child);
    }

    let pid = child.id();
    emit_instance_state(
        &event_tx,
        run_id,
        &spec.id,
        InstanceState::Running,
        Some(match pid {
            Some(p) => format!("running {} (pid {p})", mode.as_cli_arg()),
            None => format!("running {}", mode.as_cli_arg()),
        }),
    );

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let total_workers = spec.workers.len() as u64;

    let tx_out = event_tx.clone();
    let id_out = spec.id.clone();
    let mut accumulator = EngineOutputAccumulator::new(&spec);
    let stdout_task = tokio::spawn(async move {
        let mut ready_workers = HashSet::new();
        let mut done_workers = HashSet::new();
        let mut chunks_done = 0u64;
        if let Some(out) = stdout_pipe {
            let mut reader = BufReader::new(out).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                accumulator.push_line(&line);
                emit_live_progress(
                    &tx_out,
                    run_id,
                    &id_out,
                    &line,
                    total_workers,
                    &mut ready_workers,
                    &mut done_workers,
                    &mut chunks_done,
                );
                let _ = tx_out.send(RunEvent::LogLine {
                    run_id,
                    source: id_out.clone(),
                    line,
                    timestamp: Utc::now(),
                });
            }
        }
        accumulator
    });

    let tx_err = event_tx.clone();
    let id_err = spec.id.clone();
    let stderr_log_path = dir.join("stderr.log");
    let stderr_task = tokio::spawn(async move {
        let mut stderr_file = std::fs::File::create(&stderr_log_path)
            .ok()
            .map(|f| std::io::BufWriter::with_capacity(64 * 1024, f));
        if let Some(err) = stderr_pipe {
            let mut reader = BufReader::new(err).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if let Some(ref mut f) = stderr_file {
                    let _ = writeln!(f, "{line}");
                }
                let _ = tx_err.send(RunEvent::LogLine {
                    run_id,
                    source: id_err.clone(),
                    line,
                    timestamp: Utc::now(),
                });
            }
        }
        if let Some(ref mut f) = stderr_file {
            let _ = f.flush();
        }
    });

    let mut exit_code: Option<i32> = None;
    let mut timed_out = false;
    let mut aborted = false;
    let mut process_err: Option<String> = None;

    let deadline = tokio::time::sleep(Duration::from_secs(timeout_secs.max(1)));
    tokio::pin!(deadline);

    tokio::select! {
        wait_res = child.wait() => {
            match wait_res {
                Ok(status) => {
                    exit_code = status.code();
                    if !status.success() {
                        process_err = Some(format!("Engine exited with {status}"));
                    }
                }
                Err(e) => {
                    process_err = Some(format!("Engine wait error: {e}"));
                }
            }
        }
        _ = eng_abort.cancelled() => {
            aborted = true;
            process_err = Some("aborted".to_string());
            if let Some(ref jh) = job_handle {
                let _ = jh.terminate_all();
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        _ = &mut deadline => {
            timed_out = true;
            process_err = Some(format!("Engine timed out after {timeout_secs}s"));
            if let Some(ref jh) = job_handle {
                let _ = jh.terminate_all();
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }

    abort_link_task.abort();

    let accumulator = stdout_task
        .await
        .unwrap_or_else(|_| EngineOutputAccumulator::new(&spec));
    let _ = stderr_task.await;

    let end = Utc::now();
    let duration_ms = (end - start).num_milliseconds().max(0) as u64;

    let (group_report, eval_res) =
        accumulator.finish(exit_code, Some(duration_ms), process_err);

    let passed = eval_res.is_ok();
    let reason = eval_res.err();
    let state = if aborted || run_abort.is_aborted() {
        InstanceState::Aborted
    } else if timed_out {
        InstanceState::TimedOut
    } else if passed {
        InstanceState::Passed
    } else {
        InstanceState::Failed
    };

    let eval_msg = reason
        .clone()
        .unwrap_or_else(|| format!("{} worker(s) passed", group_report.workers.len()));
    let _ = event_tx.send(RunEvent::TestEvaluated {
        run_id,
        instance_id: spec.id.clone(),
        passed,
        reason: eval_msg.clone(),
        timestamp: end,
    });
    emit_instance_state(&event_tx, run_id, &spec.id, state, Some(eval_msg));

    let res = InstanceResult {
        instance_id: spec.id,
        state,
        exit_code,
        passed,
        reason,
        started_at: Some(start),
        finished_at: Some(end),
        log_path: Some(Path::new("instances").join(&group_report.engine_id).join("latest.log")),
        screenshots: Vec::new(),
        duration_ms: Some(duration_ms),
        attempts: 1,
    };
    (res, group_report)
}

#[allow(clippy::too_many_arguments)]
fn emit_live_progress(
    tx: &mpsc::UnboundedSender<RunEvent>,
    run_id: Uuid,
    engine_id: &str,
    line: &str,
    total_workers: u64,
    ready_workers: &mut HashSet<String>,
    done_workers: &mut HashSet<String>,
    chunks_done: &mut u64,
) {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return;
    };
    let Some(event) = val.get("event").and_then(Value::as_str) else {
        return;
    };
    let worker = val.get("worker").and_then(Value::as_str).unwrap_or("");
    match event {
        "ready" => {
            if !worker.is_empty() {
                ready_workers.insert(worker.to_string());
            }
            let _ = tx.send(RunEvent::Progress {
                timestamp: Utc::now(),
                run_id: run_id.to_string(),
                instance_id: Some(engine_id.to_string()),
                phase: "workers_ready".to_string(),
                completed: ready_workers.len() as u64,
                total: total_workers,
                message: Some(format!("{}/{} bot(s) ready", ready_workers.len(), total_workers)),
            });
        }
        "chunk_done" => {
            *chunks_done = chunks_done.saturating_add(1);
            let key = val.get("chunkKey").and_then(Value::as_str).unwrap_or("");
            let _ = tx.send(RunEvent::Progress {
                timestamp: Utc::now(),
                run_id: run_id.to_string(),
                instance_id: Some(engine_id.to_string()),
                phase: "chunks_done".to_string(),
                completed: *chunks_done,
                total: 0,
                message: Some(format!("{worker} completed chunk {key}")),
            });
        }
        "suite_run" => {
            let case_id = val.get("caseId").and_then(Value::as_str).unwrap_or("");
            let _ = tx.send(RunEvent::Progress {
                timestamp: Utc::now(),
                run_id: run_id.to_string(),
                instance_id: Some(engine_id.to_string()),
                phase: "suite_case".to_string(),
                completed: 0,
                total: 0,
                message: Some(format!("{worker} running {case_id}")),
            });
        }
        "probe_passed" | "worker_done" => {
            if !worker.is_empty() {
                done_workers.insert(worker.to_string());
            }
            let _ = tx.send(RunEvent::Progress {
                timestamp: Utc::now(),
                run_id: run_id.to_string(),
                instance_id: Some(engine_id.to_string()),
                phase: "workers_done".to_string(),
                completed: done_workers.len() as u64,
                total: total_workers,
                message: Some(format!("{}/{} bot(s) finished", done_workers.len(), total_workers)),
            });
        }
        _ => {}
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
        };

        let scheduler = Arc::new(ResourceScheduler::from_limits(
            &deming_core::GlobalResourceLimits::default(),
        ));
        let abort = Arc::new(AbortHandle::new());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let run_id = Uuid::new_v4();

        let (res, report) = run(
            run_id,
            spec,
            bin,
            25565,
            temp_dir.join("instances"),
            30,
            scheduler,
            abort,
            tx,
            None,
        )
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
