//! End-to-end test job orchestrator shared by CLI, MCP, and GUI.

pub(crate) mod engines;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;
use deming_archive::{apply_retention, BufferedRunLogWriter, RunArchiveWriter};
use deming_auth::AccountStore;
use deming_core::{
    is_server_end_line, CpuPolicy, DemingConfig, EngineGroupReport, FailureKind, InstanceResult, InstanceSpec,
    InstanceState, ManhattanRunReport, RunEvent, RunManifest, RunStatus, ServerOutputAccumulator, ServerSpec,
    TestCompletionRule, TestJobSpec,
};
use deming_fetch::{
    ensure_java_runtime_with_progress, required_java_version,
    resolve_and_install_loader_with_progress, resolve_mods_with_progress, LoaderSide,
    ModrinthClient,
};
use deming_ipc::{IpcClient, IpcMessage, IpcServer};
use deming_runner::{
    budget::Reservation, capture_instance_screenshot, evaluate_rule, index_screenshots, run_client, AbortHandle,
    BudgetLimits, BudgetRequest, ClientLaunchConfig, CpuSet, EvaluationContext, LineTap, MachineBudget, ResourceScheduler, ServerExit, ServerHooks,
    ServerLaunchConfig, ServerProcess,
};
use deming_core::telemetry::SERVER_PREFIX;
use deming_store::{Recorder, RunLabel, Store, Watched};
use tokio::sync::{mpsc, watch, Mutex, Semaphore};
use tokio::task::JoinSet;
use uuid::Uuid;

use self::engines::{EngineRun, EngineStop};
use crate::world::prepare_world;
use crate::helpers::{
    emit_instance_state, fail_result, make_progress_callback, resolve_account_token,
    strip_unexpanded_mojang_args,
};

/// Server properties that make a Manhattan bridge run a job and report its end on the log.
pub(crate) const BRIDGE_PROPERTIES: [&str; 3] =
    ["manhattan-suite-manifest", "manhattan-suite-batch", "manhattan-real-project"];

/// Time an Engine gets to leave by itself after the suite's end. A real job never tells it to.
const SUITE_EXIT_GRACE: Duration = Duration::from_secs(10);

/// Time a server gets to save its world.
const SERVER_STOP_TIMEOUT: Duration = Duration::from_secs(60);

/// Log lines that may wait for the event writer; more make the reader of the process wait.
const MAX_QUEUED_LOG_LINES: usize = 20_000;

fn is_bridge_failure(line: &str) -> bool {
    ["[Suite] cannot read batch", "[Real] cannot read project", "[SuiteBridge] Failed to load manifest"]
        .iter()
        .any(|m| line.contains(m))
}

/// RAM and CPUs of all processes of one job. They are reserved together, before the first process starts.
struct JobNeeds {
    request: BudgetRequest,
    client_ram_mb: u64,
}

/// What a job was granted, split over its processes. Dropping it gives everything back.
struct JobShare {
    _reservation: Reservation,
    client_ram_mb: u64,
    server_cpus: Option<CpuSet>,
    engine_cpus: HashMap<String, CpuSet>,
    client_cpus: Option<CpuSet>,
}

impl JobNeeds {
    fn of(config: &DemingConfig, job: &TestJobSpec) -> Self {
        let limits = &config.global_limits;
        let cores = |c: Option<usize>| c.unwrap_or(limits.default_cpu_cores_per_instance).max(1);
        let ram = |r: Option<u64>| r.unwrap_or(limits.default_instance_ram_mb);

        let server_ram = job.server.as_ref().map_or(0, |s| ram(s.ram_mb));
        let engine_ram: u64 = job.engines.iter().map(|e| e.effective_ram_mb()).sum();
        // as many clients at once as the limits allow: the rest wait for their turn within the job
        let mut client_rams: Vec<u64> = job.instances.iter().map(|i| ram(i.ram_mb)).collect();
        client_rams.sort_unstable_by(|a, b| b.cmp(a));
        let largest = client_rams.first().copied().unwrap_or(0);
        let at_once: u64 = client_rams.iter().take(limits.max_concurrent_instances).sum();
        let left = limits.max_total_ram_mb.saturating_sub(server_ram + engine_ram);
        let client_ram_mb = at_once.min(left).max(largest);

        let mut client_cores: Vec<usize> = job.instances.iter().map(|i| cores(i.cpu_cores)).collect();
        client_cores.sort_unstable_by(|a, b| b.cmp(a));
        let cpus = job.server.as_ref().map_or(0, |s| cores(s.cpu_cores))
            + job.engines.iter().map(|e| cores(e.cpu_cores)).sum::<usize>()
            + client_cores.iter().take(limits.max_concurrent_instances).sum::<usize>();
        Self {
            request: BudgetRequest {
                label: job.name.clone(),
                ram_mb: server_ram + engine_ram + client_ram_mb,
                cpus,
                pin: limits.cpu_policy == CpuPolicy::Disjoint,
            },
            client_ram_mb,
        }
    }

    fn split(&self, config: &DemingConfig, job: &TestJobSpec, reservation: Reservation) -> JobShare {
        let cores = |c: Option<usize>| c.unwrap_or(config.global_limits.default_cpu_cores_per_instance).max(1);
        let mut pool = reservation.cpus().cloned();
        let mut take = |n: usize| pool.as_mut().map(|p| p.take(n)).filter(|s| !s.is_empty());
        let server_cpus = job.server.as_ref().and_then(|s| take(cores(s.cpu_cores)));
        let engine_cpus =
            job.engines.iter().filter_map(|e| Some((e.id.clone(), take(cores(e.cpu_cores))?))).collect();
        JobShare {
            client_ram_mb: self.client_ram_mb,
            server_cpus,
            engine_cpus,
            client_cpus: pool.filter(|p| !p.is_empty()),
            _reservation: reservation,
        }
    }
}

/// CPUs one client holds while it runs.
struct PinnedCpus {
    pool: Arc<std::sync::Mutex<CpuSet>>,
    cpus: CpuSet,
}

impl PinnedCpus {
    fn take(pool: &Arc<std::sync::Mutex<CpuSet>>, n: usize) -> Option<Self> {
        let cpus = pool.lock().ok()?.take(n.max(1));
        (!cpus.is_empty()).then(|| Self { pool: Arc::clone(pool), cpus })
    }
}

impl Drop for PinnedCpus {
    fn drop(&mut self) {
        if let Ok(mut p) = self.pool.lock() {
            p.give_back(&self.cpus);
        }
    }
}

/// Callback invoked once a run's [`RunArchiveWriter`] directory has been created.
pub type RunInitializedCallback = Arc<dyn Fn(Uuid, &Path) + Send + Sync>;

/// Callback invoked when an instance is registered so callers (e.g. GUI) can attach per-instance controls.
pub type InstanceRegisteredCallback = Arc<dyn Fn(&str, AbortHandle, &Path) + Send + Sync>;

/// A server that is ready to start: nothing is downloaded or installed for it.
#[derive(Debug, Clone)]
pub struct PreparedServer {
    /// Directory that already holds the server's files; `None` for `servers/<run id>`.
    pub dir: Option<PathBuf>,
    /// The program to start.
    pub java_exe: PathBuf,
    /// Server jar, or `None` when `jvm_args` name a class path.
    pub server_jar: Option<PathBuf>,
    pub jvm_args: Vec<String>,
    pub program_args: Vec<String>,
}

/// Optional hooks and overrides for [`execute_job_with_options`] and [`execute_job_with_ipc_options`].
#[derive(Clone, Default)]
pub struct JobExecutionOptions {
    /// Pre-assigned run identifier (generates a random UUID v4 when `None`).
    pub run_id: Option<Uuid>,
    /// Optional live [`RunEvent`] sink (in addition to `RunArchiveWriter` and `IpcClient`).
    pub event_tx: Option<mpsc::UnboundedSender<RunEvent>>,
    /// Invoked once the run archive directory and initial `manifest.json` are created.
    pub on_initialized: Option<RunInitializedCallback>,
    /// Invoked for each instance before launch with its dedicated [`AbortHandle`] and working directory.
    pub on_instance_registered: Option<InstanceRegisteredCallback>,
    /// Starts this server instead of installing one from the job's `server` section.
    pub prepared_server: Option<PreparedServer>,
    /// Database rows of this run; `None` records it as an ordinary run in the workspace's database.
    pub recorder: Option<Recorder>,
    /// Keeps log lines out of `events.jsonl`: they are in the log files anyway.
    pub short_events: bool,
}

/// Executes [`execute_job`] while ensuring an IPC endpoint is active in `config.workspace_dir`.
///
/// If no GUI [`IpcServer`] is already running, binds a temporary [`IpcServer`] for the duration
/// of the job so `deming run abort` or MCP `abort_run` can abort CLI-launched runs.
pub async fn execute_job_with_ipc(
    config: &DemingConfig,
    job: &TestJobSpec,
    abort: Arc<AbortHandle>,
) -> Result<RunManifest> {
    execute_job_with_ipc_options(config, job, abort, JobExecutionOptions::default()).await
}

/// Executes [`execute_job_with_options`] while ensuring an IPC endpoint is active in `config.workspace_dir`.
pub async fn execute_job_with_ipc_options(
    config: &DemingConfig,
    job: &TestJobSpec,
    abort: Arc<AbortHandle>,
    options: JobExecutionOptions,
) -> Result<RunManifest> {
    let mut abs_ws = config.workspace_dir.clone();
    if abs_ws.is_relative() {
        abs_ws = std::env::current_dir()
            .context("failed to determine current working directory")?
            .join(&abs_ws);
    }

    let existing_client = IpcClient::connect(&abs_ws).await.ok();
    let has_existing_server = existing_client.as_ref().is_some_and(|c| c.is_connected());

    let mut local_server_task = None;
    let mut local_server_stop = None;
    let mut active_client = existing_client;

    if !has_existing_server {
        if let Ok(mut server) = IpcServer::bind(&abs_ws).await {
            let port = server.local_addr().port();
            active_client = IpcClient::connect_to_port(port).await.ok();
            let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
            let abort_clone = Arc::clone(&abort);
            let task = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = &mut stop_rx => break,
                        msg = server.recv() => {
                            match msg {
                                Some(IpcMessage::AbortAll) | Some(IpcMessage::AbortRun { .. }) => {
                                    let _ = abort_clone.abort();
                                }
                                None => break,
                                _ => {}
                            }
                        }
                    }
                }
                server.stop().await;
            });
            local_server_task = Some(task);
            local_server_stop = Some(stop_tx);
        }
    }

    let result =
        execute_job_with_options(config, job, abort, active_client.as_ref(), options).await;

    if let Some(tx) = local_server_stop {
        let _ = tx.send(());
    }
    if let Some(task) = local_server_task {
        let _ = task.await;
    }

    result
}

/// Executes a [`TestJobSpec`] end-to-end with default [`JobExecutionOptions`].
pub async fn execute_job(
    config: &DemingConfig,
    job: &TestJobSpec,
    abort: Arc<AbortHandle>,
    ipc: Option<&IpcClient>,
) -> Result<RunManifest> {
    execute_job_with_options(config, job, abort, ipc, JobExecutionOptions::default()).await
}

/// Executes a [`TestJobSpec`] end-to-end with custom [`JobExecutionOptions`].
pub async fn execute_job_with_options(
    config: &DemingConfig,
    job: &TestJobSpec,
    abort: Arc<AbortHandle>,
    ipc: Option<&IpcClient>,
    options: JobExecutionOptions,
) -> Result<RunManifest> {
    let expanded_job = job.expanded();
    let job = &expanded_job;
    let engine_binaries = engines::validate(config, job)?;

    let mut abs_config = config.clone();
    if abs_config.workspace_dir.is_relative() {
        abs_config.workspace_dir = std::env::current_dir()
            .context("failed to determine current working directory")?
            .join(&abs_config.workspace_dir);
    }
    let config = &abs_config;

    let run_id = options.run_id.unwrap_or_else(Uuid::new_v4);
    let created_at = Utc::now();

    let archive = Arc::new(Mutex::new(
        RunArchiveWriter::with_timestamp(config.runs_dir(), run_id, created_at)
            .context("failed to initialize RunArchiveWriter")?,
    ));

    let initial_instances: Vec<InstanceResult> = job
        .instances
        .iter()
        .map(|inst| &inst.id)
        .chain(job.engines.iter().map(|engine| &engine.id))
        .map(|id| InstanceResult {
            instance_id: id.clone(),
            state: InstanceState::Queued,
            exit_code: None,
            passed: false,
            reason: None,
            started_at: None,
            finished_at: None,
            log_path: None,
            screenshots: Vec::new(),
            duration_ms: None,
            attempts: 0,
        })
        .collect();

    let mut manifest = RunManifest {
        run_id,
        job_name: job.name.clone(),
        status: RunStatus::Running,
        created_at,
        started_at: Some(created_at),
        finished_at: None,
        spec: job.clone(),
        instances: initial_instances,
        server_log_path: None,
        bundle_path: None,
        manhattan_report: None,
    };

    {
        let writer = archive.lock().await;
        writer
            .write_manifest(&manifest)
            .context("failed to write initial manifest.json")?;
        if let Some(ref cb) = options.on_initialized {
            cb(run_id, writer.run_dir());
        }
    }

    let must_record = options.recorder.is_some();
    let recorder = options.recorder.clone().or_else(|| match Store::open(&config.workspace_dir) {
        Ok(s) => Some(Recorder::new(s, run_id, RunLabel::default())),
        Err(e) => {
            eprintln!("warning: this run is not recorded: {e}");
            None
        }
    });
    if let Some(r) = &recorder {
        let dir = archive.lock().await.run_dir().to_path_buf();
        r.begin(&job.name, &dir, created_at).await;
    }

    let run_started_event = RunEvent::RunStarted {
        run_id,
        job_name: job.name.clone(),
        timestamp: created_at,
    };
    {
        let mut writer = archive.lock().await;
        writer.append_event(&run_started_event)?;
    }
    if let Some(ref sink) = options.event_tx {
        let _ = sink.send(run_started_event.clone());
    }
    if let Some(client) = ipc {
        let _ = client.run_started(run_id.to_string(), &job.name).await;
        let _ = client
            .publish_event(run_id.to_string(), run_started_event)
            .await;
    }

    // Event forwarding task: persists RunEvents via persistent buffered handles, forwards to optional live sink, and broadcasts over IPC.
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<RunEvent>();
    let log_permits = Arc::new(Semaphore::new(MAX_QUEUED_LOG_LINES));
    let permits_back = Arc::clone(&log_permits);
    let base_archive_for_events = {
        let guard = archive.lock().await;
        guard.clone()
    };
    let ipc_for_events = ipc.cloned();
    let live_sink = options.event_tx.clone();
    let run_id_str = run_id.to_string();
    let short_events = options.short_events;
    let event_task = tokio::spawn(async move {
        let mut log_writer = BufferedRunLogWriter::new(base_archive_for_events);
        let mut flush_tick = tokio::time::interval(Duration::from_millis(250));
        flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut dirty = false;

        loop {
            tokio::select! {
                maybe_event = event_rx.recv() => {
                    let Some(event) = maybe_event else {
                        break;
                    };
                    if !(short_events && matches!(event, RunEvent::LogLine { .. })) {
                        let _ = log_writer.append_event(&event);
                    }
                    let is_log_line = if let RunEvent::LogLine { source, line, .. } = &event {
                        // client lines take no permit: the surplus is harmless, but must not grow for ever
                        if permits_back.available_permits() < MAX_QUEUED_LOG_LINES {
                            permits_back.add_permits(1);
                        }
                        if source == "server" {
                            let _ = log_writer.append_server_line(line);
                        } else {
                            let _ = log_writer.append_instance_line(source, line);
                        }
                        true
                    } else {
                        false
                    };
                    if is_log_line {
                        dirty = true;
                    } else {
                        let _ = log_writer.flush_all();
                        dirty = false;
                    }
                    if let Some(ref sink) = live_sink {
                        let _ = sink.send(event.clone());
                    }
                    if let Some(ref client) = ipc_for_events {
                        let _ = client.publish_event(&run_id_str, event).await;
                    }
                }
                _ = flush_tick.tick(), if dirty => {
                    let _ = log_writer.flush_all();
                    dirty = false;
                }
            }
        }
        let _ = log_writer.flush_all();
    });

    // Track live instance PIDs + working dirs for headless IPC RequestScreenshot support.
    let live_pids: Arc<Mutex<HashMap<String, (u32, PathBuf)>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let (srv_cmd_tx, mut srv_cmd_rx) = mpsc::unbounded_channel::<String>();

    // Optional IPC command listener for remote AbortRun / AbortAll / RequestScreenshot / SendServerCommand.
    let ipc_listener_task = ipc.filter(|c| c.is_connected()).cloned().map(|client| {
        let abort_clone = Arc::clone(&abort);
        let target_run_id = run_id.to_string();
        let pids_ref = Arc::clone(&live_pids);
        let srv_tx = srv_cmd_tx.clone();
        tokio::spawn(async move {
            while let Ok(Some(msg)) = client.recv().await {
                match msg {
                    IpcMessage::AbortAll => {
                        let _ = abort_clone.abort();
                        break;
                    }
                    IpcMessage::AbortRun { run_id: rid } if rid == target_run_id => {
                        let _ = abort_clone.abort();
                        break;
                    }
                    IpcMessage::RequestScreenshot {
                        run_id: rid,
                        instance_id,
                    } if rid == target_run_id => {
                        let lookup = {
                            let guard = pids_ref.lock().await;
                            guard.get(&instance_id).cloned()
                        };
                        match lookup {
                            Some((pid, dir)) => {
                                match capture_instance_screenshot(pid, &dir, Some("live")) {
                                    Ok(path) => {
                                        let _ = client
                                            .screenshot_result(
                                                rid,
                                                instance_id,
                                                Some(path.to_string_lossy().into_owned()),
                                                None,
                                            )
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = client
                                            .screenshot_result(
                                                rid,
                                                instance_id,
                                                None,
                                                Some(err.to_string()),
                                            )
                                            .await;
                                    }
                                }
                            }
                            None => {
                                let _ = client
                                    .screenshot_result(
                                        rid,
                                        instance_id,
                                        None,
                                        Some("instance PID not currently running".to_string()),
                                    )
                                    .await;
                            }
                        }
                    }
                    IpcMessage::SendServerCommand {
                        run_id: rid,
                        command,
                    } if rid == target_run_id => {
                        let ok = srv_tx.send(command).is_ok();
                        let _ = client
                            .send(&IpcMessage::ServerCommandResult {
                                run_id: rid,
                                accepted: ok,
                                error: if ok {
                                    None
                                } else {
                                    Some("server command channel closed".to_string())
                                },
                            })
                            .await;
                    }
                    _ => {}
                }
            }
        })
    });

    let account_store = AccountStore::from_config(config);

    struct PrepState {
        modrinth: ModrinthClient,
        server_process: Option<ServerProcess>,
        connect_target: Option<(String, u16)>,
        share: JobShare,
    }

    // A Manhattan bridge prints a line when its work is over; other servers run until their clients are done.
    let bridge_job = job.server.as_ref().is_some_and(|srv| {
        BRIDGE_PROPERTIES.iter().any(|k| srv.server_properties.contains_key(*k))
    });
    let (tap_tx, mut tap_rx) = mpsc::channel::<String>(1024);
    let server_recorder = recorder.clone();
    let server_output_task = tokio::spawn(async move {
        let mut acc = ServerOutputAccumulator::default();
        while let Some(line) = tap_rx.recv().await {
            if let Some(r) = &server_recorder {
                r.server_line(&line).await;
            }
            acc.push_line(&line);
        }
        acc
    });

    let server_dir = options
        .prepared_server
        .as_ref()
        .and_then(|p| p.dir.clone())
        .unwrap_or_else(|| config.servers_dir().join(run_id.to_string()));

    // Resolve mods client & optional dedicated server.
    let prep_result: Result<PrepState> = async {
        let modrinth = ModrinthClient::new().context("failed to initialize ModrinthClient")?;
        let mut server_process: Option<ServerProcess> = None;
        let mut connect_target: Option<(String, u16)> = None;

        let needs = JobNeeds::of(config, job);
        let budget = MachineBudget::shared(BudgetLimits::from_config(&config.global_limits));
        budget.check(&needs.request)?;
        let reserve = || async {
            let waiting = |why: &str| {
                let _ = event_tx.send(RunEvent::Progress {
                    timestamp: Utc::now(),
                    run_id: run_id.to_string(),
                    instance_id: None,
                    phase: "waiting_for_budget".to_string(),
                    completed: 0,
                    total: 0,
                    message: Some(why.to_string()),
                });
            };
            anyhow::Ok(needs.split(config, job, budget.reserve(needs.request.clone(), &abort, waiting).await?))
        };
        let share;

        if let Some(server_spec) = &job.server {
            let mut server_spec = server_spec.clone();
            tokio::fs::create_dir_all(&server_dir).await?;

            let ram_mb = server_spec
                .ram_mb
                .unwrap_or(config.global_limits.default_instance_ram_mb);
            let prepared = match &options.prepared_server {
                Some(p) => p.clone(),
                None => {
                    install_server(config, run_id, &server_spec, ram_mb, &server_dir, &modrinth, &event_tx).await?
                }
            };

            if server_spec.world.is_some() {
                let (dir, cache) = (server_dir.clone(), config.cache_dir());
                server_spec = tokio::task::spawn_blocking(move || {
                    prepare_world(&mut server_spec, &dir, &cache).map(|()| server_spec)
                })
                .await?
                .context("failed to prepare the server's world")?;
            }

            share = reserve().await?;
            let priority = server_spec.priority.unwrap_or(config.global_limits.process_priority);
            let auto_connect = server_spec.auto_connect_clients;
            let server_cfg = ServerLaunchConfig {
                run_id,
                java_exe: prepared.java_exe,
                server_dir: server_dir.clone(),
                server_jar: prepared.server_jar,
                jvm_args: prepared.jvm_args,
                program_args: prepared.program_args,
                spec: server_spec,
                ram_mb,
                cpus: share.server_cpus.clone(),
                priority,
                startup_timeout_secs: job.timeout_secs.max(30),
                hooks: ServerHooks {
                    is_end_line: bridge_job.then_some(is_server_end_line as fn(&str) -> bool),
                    is_fatal_line: Some(is_bridge_failure),
                    tap: Some(LineTap { filter: is_result_line, tx: tap_tx.clone() }),
                    log_permits: Some(Arc::clone(&log_permits)),
                },
            };

            let proc = ServerProcess::start(server_cfg, &abort, Some(event_tx.clone()))
                .await
                .context("failed to start dedicated server")?;
            let port = proc.port();
            if auto_connect {
                connect_target = Some(("127.0.0.1".to_string(), port));
            }
            server_process = Some(proc);
        } else {
            share = reserve().await?;
        }

        Ok(PrepState {
            modrinth,
            server_process,
            connect_target,
            share,
        })
    }
    .await;

    let PrepState {
        modrinth,
        server_process,
        connect_target,
        mut share,
    } = match prep_result {
        Ok(vals) => vals,
        Err(e) => {
            let finished_at = Utc::now();
            manifest.status = if abort.is_aborted() {
                RunStatus::Aborted
            } else {
                RunStatus::Failed
            };
            manifest.finished_at = Some(finished_at);
            let _ = event_tx.send(RunEvent::RunFinished {
                run_id,
                status: manifest.status,
                timestamp: finished_at,
            });
            drop(event_tx);
            let _ = event_task.await;
            if let Some(listener) = ipc_listener_task {
                listener.abort();
            }
            let writer = archive.lock().await;
            let _ = writer.write_manifest(&manifest);
            if let Some(r) = &recorder {
                let _ = r.finish(&manifest).await;
            }
            return Err(e);
        }
    };

    drop(tap_tx);
    let server_watch = recorder
        .as_ref()
        .zip(server_process.as_ref().and_then(ServerProcess::pid))
        .map(|(r, pid)| r.watch("server", pid));
    let (server_exit, server_end) = match &server_process {
        Some(p) => (Some(p.exited()), Some(p.end_line())),
        None => (None, None),
    };
    let server_handle = server_process.map(|p| Arc::new(Mutex::new(p)));
    let srv_cmd_task = server_handle.as_ref().map(|srv_arc| {
        let srv_clone = Arc::clone(srv_arc);
        tokio::spawn(async move {
            while let Some(cmd) = srv_cmd_rx.recv().await {
                let mut guard = srv_clone.lock().await;
                let _ = guard.send_command(&cmd).await;
            }
        })
    });

    if server_handle.is_some() {
        manifest.server_log_path = Some(PathBuf::from("server").join("latest.log"));
    }

    // Schedule and run all client instances and Manhattan Engine groups in parallel.
    let (stop_tx, stop_rx) = watch::channel::<Option<EngineStop>>(None);
    // aborted with the run, and when the server crashes
    let client_abort = Arc::new(AbortHandle::new());
    let client_abort_link = {
        let (run, clients) = (Arc::clone(&abort), Arc::clone(&client_abort));
        tokio::spawn(async move {
            run.cancelled().await;
            let _ = clients.abort();
        })
    };
    let scheduler = Arc::new(ResourceScheduler::new(
        share.client_ram_mb,
        config.global_limits.max_concurrent_instances,
    ));
    let client_cpus = share.client_cpus.take().map(|c| Arc::new(std::sync::Mutex::new(c)));
    enum TaskOutcome {
        Client(InstanceResult),
        Engine(InstanceResult, EngineGroupReport),
    }
    let mut join_set: JoinSet<TaskOutcome> = JoinSet::new();

    if !job.engines.is_empty() {
        let port = connect_target
            .as_ref()
            .context("missing local server for Manhattan Engine job")?
            .1;
        let instances_root = archive.lock().await.instances_dir();
        for engine in job.engines.clone() {
            let binary = engine_binaries
                .get(&engine.id)
                .cloned()
                .context("missing validated Manhattan Engine binary path")?;
            let root_clone = instances_root.clone();
            let abort_clone = Arc::clone(&abort);
            let tx_clone = event_tx.clone();
            let on_inst_cb = options.on_instance_registered.clone();
            let timeout_secs = job.timeout_secs;
            let run = EngineRun {
                run_id,
                priority: engine.priority.unwrap_or(config.global_limits.process_priority),
                cpus: share.engine_cpus.remove(&engine.id),
                spec: engine,
                binary,
                port,
                instances_root: root_clone,
                timeout_secs,
                abort: abort_clone,
                stop: stop_rx.clone(),
                event_tx: tx_clone,
                log_permits: Some(Arc::clone(&log_permits)),
                recorder: recorder.clone(),
                on_registered: on_inst_cb,
            };
            join_set.spawn(async move {
                let (res, report) = run.run().await;
                TaskOutcome::Engine(res, report)
            });
        }
    }

    for inst in job.instances.clone() {
        let cfg_clone = config.clone();
        let abort_clone = Arc::clone(&client_abort);
        let scheduler_clone = Arc::clone(&scheduler);
        let archive_clone = Arc::clone(&archive);
        let event_tx_clone = event_tx.clone();
        let modrinth_clone = modrinth.clone();
        let store_clone = account_store.clone();
        let connect_clone = connect_target.clone();
        let timeout_secs = job.timeout_secs;
        let on_inst_cb = options.on_instance_registered.clone();
        let pids_clone = Arc::clone(&live_pids);
        let cpus_clone = client_cpus.clone();
        let recorder = recorder.clone();

        join_set.spawn(async move {
            TaskOutcome::Client(
                run_single_instance(
                    run_id,
                    &cfg_clone,
                    inst,
                    timeout_secs,
                    connect_clone,
                    abort_clone,
                    scheduler_clone,
                    archive_clone,
                    event_tx_clone,
                    modrinth_clone,
                    store_clone,
                    on_inst_cb,
                    pids_clone,
                    cpus_clone,
                    recorder,
                )
                .await,
            )
        });
    }

    let mut results = Vec::with_capacity(job.instances.len() + job.engines.len());
    let mut engine_reports = Vec::with_capacity(job.engines.len());
    let mut server_exit = std::pin::pin!(maybe(server_exit));
    let mut server_end = std::pin::pin!(maybe(server_end));
    let mut crash: Option<ServerExit> = None;
    // fail_fast ends the other processes, but the run has failed, not been aborted
    let mut failed_fast = false;
    let (mut watch_exit, mut watch_end) = (true, bridge_job);
    loop {
        let joined = tokio::select! {
            biased;
            _ = &mut server_end, if watch_end => {
                watch_end = false;
                let real = job.server.as_ref().is_some_and(|s| s.server_properties.contains_key("manhattan-real-project"));
                let grace = if real { Duration::ZERO } else { SUITE_EXIT_GRACE };
                let _ = stop_tx.send(Some(EngineStop::Finished { grace }));
                continue;
            }
            exit = &mut server_exit, if watch_exit => {
                watch_exit = false;
                // its last lines may still be on their way
                if watch_end && tokio::time::timeout(Duration::from_secs(2), &mut server_end).await.is_ok() {
                    watch_end = false;
                    let _ = stop_tx.send(Some(EngineStop::Finished { grace: Duration::ZERO }));
                } else if watch_end || exit.code != Some(0) && stop_tx.borrow().is_none() {
                    crash = Some(exit);
                    let _ = stop_tx.send(Some(EngineStop::ServerGone));
                    let _ = client_abort.abort();
                }
                continue;
            }
            joined = join_set.join_next() => match joined {
                Some(j) => j,
                None => break,
            },
        };
        match joined {
            Ok(TaskOutcome::Client(res)) => {
                let failed = crash.is_none() && !res.passed && res.state != InstanceState::Aborted;
                results.push(res);
                if job.fail_fast && failed && !abort.is_aborted() {
                    failed_fast = true;
                    let _ = abort.abort();
                }
            }
            Ok(TaskOutcome::Engine(res, report)) => {
                let failed = crash.is_none() && !res.passed && res.state != InstanceState::Aborted;
                results.push(res);
                engine_reports.push(report);
                if job.fail_fast && failed && !abort.is_aborted() {
                    failed_fast = true;
                    let _ = abort.abort();
                }
            }
            Err(e) => {
                results.push(InstanceResult {
                    instance_id: "unknown".to_string(),
                    state: InstanceState::Failed,
                    exit_code: None,
                    passed: false,
                    reason: Some(format!("instance task panicked: {e}")),
                    started_at: None,
                    finished_at: Some(Utc::now()),
                    log_path: None,
                    screenshots: Vec::new(),
                    duration_ms: None,
                    attempts: 1,
                });
                if job.fail_fast && !abort.is_aborted() {
                    failed_fast = true;
                    let _ = abort.abort();
                }
            }
        }
    }

    client_abort_link.abort();
    drop(srv_cmd_tx);
    if let Some(t) = srv_cmd_task {
        t.abort();
    }

    // a server-only job has nothing else to wait for: give its rule the job's time to come true
    if let (true, Some(srv), Some(rule)) =
        (results.is_empty(), &server_handle, job.server.as_ref().and_then(|s| s.test_rule.as_ref()))
    {
        wait_for_rule(srv, rule, &abort, Duration::from_secs(job.timeout_secs.max(1))).await;
    }

    // Evaluate optional server completion rule (supports server-only and Manhattan jobs).
    let mut server_passed = true;
    let mut rule_failure: Option<String> = None;
    if let Some(srv_arc) = server_handle {
        let mut srv = srv_arc.lock().await;
        let srv_exit = srv.shutdown(SERVER_STOP_TIMEOUT).await.ok().flatten();
        drop(server_watch);
        let srv_logs = srv.logs();
        if let Some(server_spec) = &job.server {
            if let Some(rule) = &server_spec.test_rule {
                let eval_ctx = EvaluationContext {
                    exit_code: srv_exit,
                    timed_out: false,
                    aborted: abort.is_aborted(),
                    logs: srv_logs,
                    instance_dir: server_dir.clone(),
                };
                match evaluate_rule(rule, &eval_ctx) {
                    Ok(eval_res) => {
                        server_passed = eval_res.passed;
                        if !eval_res.passed {
                            rule_failure = Some(eval_res.reason.clone());
                        }
                        let _ = event_tx.send(RunEvent::TestEvaluated {
                            run_id,
                            instance_id: "server".to_string(),
                            passed: eval_res.passed,
                            reason: eval_res.reason,
                            timestamp: Utc::now(),
                        });
                    }
                    Err(e) => {
                        server_passed = false;
                        rule_failure = Some(e.to_string());
                        let _ = event_tx.send(RunEvent::TestEvaluated {
                            run_id,
                            instance_id: "server".to_string(),
                            passed: false,
                            reason: format!("server rule evaluation error: {e}"),
                            timestamp: Utc::now(),
                        });
                    }
                }
            }
        }
    }
    // the bridge's own result file wins over its log lines
    let results_file = server_dir.join("suite-results.jsonl");
    let server_output = server_output_task
        .await
        .unwrap_or_default()
        .finish(tokio::fs::read_to_string(&results_file).await.ok().as_deref());

    if let Some(listener) = ipc_listener_task {
        listener.abort();
    }

    let mut report = ManhattanRunReport::from_output(engine_reports, server_output);
    let aborted = !failed_fast
        && (abort.is_aborted()
            || crash.is_none() && results.iter().any(|r| r.state == InstanceState::Aborted));
    let failure = if let Some(exit) = crash {
        Some((FailureKind::Infrastructure, format!("the server crashed (exit code {:?})", exit.code)))
    } else {
        judge(bridge_job, report.as_ref(), &results, rule_failure)
    };
    let final_status = if aborted {
        RunStatus::Aborted
    } else if failure.is_none() && server_passed && (!results.is_empty() || job.server.is_some()) {
        RunStatus::Passed
    } else {
        RunStatus::Failed
    };
    if let (false, Some((kind, reason)), Some(report)) = (aborted, failure, report.as_mut()) {
        report.failure_kind = Some(kind);
        report.failure_reason = Some(reason);
    }

    let finished_at = Utc::now();
    manifest.instances = results;
    manifest.status = final_status;
    manifest.finished_at = Some(finished_at);
    manifest.manhattan_report = report;

    let _ = event_tx.send(RunEvent::RunFinished {
        run_id,
        status: final_status,
        timestamp: finished_at,
    });
    drop(event_tx);
    let _ = event_task.await;

    {
        let writer = archive.lock().await;
        writer
            .write_manifest(&manifest)
            .context("failed to write final manifest.json")?;
        if let Some(ref report) = manifest.manhattan_report {
            writer
                .write_manhattan_report(report, &manifest.job_name, manifest.status)
                .context("failed to write Manhattan run report")?;
        }
    }

    if let Some(r) = &recorder {
        match r.finish(&manifest).await {
            Err(e) if must_record => return Err(e).context("the run is not fully recorded"),
            Err(e) => eprintln!("warning: the run is not fully recorded: {e}"),
            Ok(()) => {}
        }
    }

    if config.retention.auto_prune {
        if let Err(e) = apply_retention(config.runs_dir(), &config.retention) {
            eprintln!("warning: failed to apply retention policy: {e}");
        }
    }

    Ok(manifest)
}

/// Installs Java, the loader and the mods of a server and says how to start it.
async fn install_server(
    config: &DemingConfig,
    run_id: Uuid,
    server_spec: &ServerSpec,
    ram_mb: u64,
    server_dir: &Path,
    modrinth: &ModrinthClient,
    event_tx: &mpsc::UnboundedSender<RunEvent>,
) -> Result<PreparedServer> {
    let java_ver = required_java_version(&server_spec.mc_version);
    let java = ensure_java_runtime_with_progress(
        &config.cache_dir(),
        java_ver,
        Some(make_progress_callback(
            event_tx.clone(),
            run_id,
            None,
            "java",
        )),
    )
    .await
    .context("failed to provision Java runtime for server")?;

    let profile = resolve_and_install_loader_with_progress(
        config,
        &server_spec.mc_version,
        server_spec.loader,
        server_spec.loader_version.as_deref(),
        LoaderSide::Server,
        server_dir,
        Some(&java.executable),
        Some(make_progress_callback(
            event_tx.clone(),
            run_id,
            None,
            "loader",
        )),
    )
    .await
    .context("failed to resolve/install server loader")?;

    resolve_mods_with_progress(
        modrinth,
        &server_spec.mods,
        &server_spec.mc_version,
        server_spec.loader,
        &config.cache_dir(),
        &server_dir.join("mods"),
        Some(make_progress_callback(
            event_tx.clone(),
            run_id,
            None,
            "mods",
        )),
    )
    .await
    .context("failed to resolve server mods")?;

    let (jvm_args, program_args) = if profile.server_jar.is_some() {
        let mut prog = profile.game_args.clone();
        if !prog.iter().any(|a| a == "nogui") {
            prog.push("nogui".to_string());
        }
        (profile.jvm_args.clone(), prog)
    } else {
        let mut jvm = Vec::new();
        if ram_mb > 0 {
            let xms = ram_mb.min(512).max(128.min(ram_mb));
            jvm.push(format!("-Xms{xms}M"));
            jvm.push(format!("-Xmx{ram_mb}M"));
        }
        jvm.extend(profile.jvm_args.iter().cloned());
        if !profile.classpath.is_empty() {
            let sep = if cfg!(windows) { ";" } else { ":" };
            let cp = profile
                .classpath
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(sep);
            jvm.push("-cp".to_string());
            jvm.push(cp);
        }
        let mut prog = Vec::new();
        if !profile.main_class.is_empty() {
            prog.push(profile.main_class.clone());
        }
        prog.extend(profile.game_args.iter().cloned());
        if !prog.iter().any(|a| a == "nogui") {
            prog.push("nogui".to_string());
        }
        (jvm, prog)
    };
    Ok(PreparedServer {
        dir: None,
        java_exe: java.executable,
        server_jar: profile.server_jar,
        jvm_args,
        program_args,
    })
}

/// Server log lines worth parsing.
fn is_result_line(line: &str) -> bool {
    ["SUITE_", "REAL_", "FLEET_BENCH_RESULT", SERVER_PREFIX].iter().any(|m| line.contains(m))
}

/// The future's value, or never when there is none.
async fn maybe<T>(f: Option<impl std::future::Future<Output = T>>) -> T {
    match f {
        Some(f) => f.await,
        None => std::future::pending().await,
    }
}

/// Waits until a pure log rule is decided, the server ends, or the time is up.
async fn wait_for_rule(
    server: &Mutex<ServerProcess>,
    rule: &TestCompletionRule,
    abort: &AbortHandle,
    limit: Duration,
) {
    if !matches!(rule, TestCompletionRule::LogPattern { .. }) {
        return;
    }
    let exited = server.lock().await.exited();
    let poll = async {
        loop {
            let ctx = EvaluationContext { logs: server.lock().await.logs(), ..Default::default() };
            match evaluate_rule(rule, &ctx) {
                Ok(r) if !r.passed && r.reason.starts_with("success_regex") => {}
                _ => return,
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    tokio::select! {
        () = poll => {}
        _ = exited => {}
        () = abort.cancelled() => {}
        () = tokio::time::sleep(limit) => {}
    }
}

/// Why the run did not pass and who is to blame; `None` when it passed.
fn judge(
    bridge_job: bool,
    report: Option<&ManhattanRunReport>,
    results: &[InstanceResult],
    rule_failure: Option<String>,
) -> Option<(FailureKind, String)> {
    // the cause first, not what fail_fast ended because of it
    let failed = results
        .iter()
        .find(|r| !r.passed && r.state != InstanceState::Aborted)
        .or_else(|| results.iter().find(|r| !r.passed));
    if let Some(r) = failed.filter(|r| r.state == InstanceState::TimedOut) {
        return Some((FailureKind::Timeout, r.reason.clone().unwrap_or_default()));
    }
    if bridge_job {
        if let Some(j) = report.and_then(|r| r.real_jobs.iter().find(|j| !j.passed)) {
            let end = j.end.as_deref().unwrap_or("?");
            let kind = if end == "timeout" { FailureKind::Timeout } else { FailureKind::Manhattan };
            return Some((kind, format!("the real job did not pass (end={end})")));
        }
        if let Some(s) = report.and_then(|r| r.suite.as_ref()) {
            let infra = s.cases.iter().filter(|c| c.infra).count() + s.unknown;
            let failed = s.failed.saturating_sub(s.cases.iter().filter(|c| c.infra).count());
            if failed > 0 {
                return Some((FailureKind::Manhattan, format!("{failed} suite case(s) failed")));
            }
            if infra > 0 {
                return Some((FailureKind::Infrastructure, format!("{infra} suite case(s) could not be judged")));
            }
        }
    }
    if let Some(r) = failed {
        return Some((FailureKind::Manhattan, r.reason.clone().unwrap_or_default()));
    }
    rule_failure.map(|r| (FailureKind::Manhattan, r))
}

#[allow(clippy::too_many_arguments)]
async fn run_single_instance(
    run_id: Uuid,
    config: &DemingConfig,
    inst: InstanceSpec,
    timeout_secs: u64,
    connect_server: Option<(String, u16)>,
    run_abort: Arc<AbortHandle>,
    scheduler: Arc<ResourceScheduler>,
    archive: Arc<Mutex<RunArchiveWriter>>,
    event_tx: mpsc::UnboundedSender<RunEvent>,
    modrinth: ModrinthClient,
    account_store: AccountStore,
    on_instance_registered: Option<InstanceRegisteredCallback>,
    live_pids: Arc<Mutex<HashMap<String, (u32, PathBuf)>>>,
    cpu_pool: Option<Arc<std::sync::Mutex<CpuSet>>>,
    recorder: Option<Recorder>,
) -> InstanceResult {
    let instance_dir = match &inst.game_dir {
        Some(dir) => dir.clone(),
        None => config
            .instances_dir()
            .join(run_id.to_string())
            .join(&inst.id),
    };

    let inst_abort = AbortHandle::new();
    if let Some(ref cb) = on_instance_registered {
        cb(&inst.id, inst_abort.clone(), &instance_dir);
    }

    let run_abort_link = Arc::clone(&run_abort);
    let inst_abort_link = inst_abort.clone();
    let abort_link_task = tokio::spawn(async move {
        run_abort_link.cancelled().await;
        let _ = inst_abort_link.abort();
    });

    // Phase 1 (Prepare): resolve Java, loader, mods, and account BEFORE acquiring a JVM RAM/slot permit.
    emit_instance_state(
        &event_tx,
        run_id,
        &inst.id,
        InstanceState::Preparing,
        Some("pre-warming runtime, loader, mods, and account".to_string()),
    );

    if let Err(e) = tokio::fs::create_dir_all(&instance_dir).await {
        abort_link_task.abort();
        return fail_result(&event_tx, run_id, &inst.id, format!("create dir failed: {e}"));
    }

    let java_ver = required_java_version(&inst.mc_version);
    let java = match ensure_java_runtime_with_progress(
        &config.cache_dir(),
        java_ver,
        Some(make_progress_callback(
            event_tx.clone(),
            run_id,
            Some(inst.id.clone()),
            "java",
        )),
    )
    .await
    {
        Ok(j) => j,
        Err(e) => {
            abort_link_task.abort();
            return fail_result(&event_tx, run_id, &inst.id, format!("Java error: {e}"));
        }
    };

    let profile = match resolve_and_install_loader_with_progress(
        config,
        &inst.mc_version,
        inst.loader,
        inst.loader_version.as_deref(),
        LoaderSide::Client,
        &instance_dir,
        Some(&java.executable),
        Some(make_progress_callback(
            event_tx.clone(),
            run_id,
            Some(inst.id.clone()),
            "loader",
        )),
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            abort_link_task.abort();
            return fail_result(&event_tx, run_id, &inst.id, format!("Loader error: {e}"));
        }
    };

    if let Err(e) = resolve_mods_with_progress(
        &modrinth,
        &inst.mods,
        &inst.mc_version,
        inst.loader,
        &config.cache_dir(),
        &instance_dir.join("mods"),
        Some(make_progress_callback(
            event_tx.clone(),
            run_id,
            Some(inst.id.clone()),
            "mods",
        )),
    )
    .await
    {
        abort_link_task.abort();
        return fail_result(&event_tx, run_id, &inst.id, format!("Mod error: {e}"));
    }

    let access_token = match resolve_account_token(&account_store, &inst.account).await {
        Ok(tok) => tok,
        Err(e) => {
            abort_link_task.abort();
            return fail_result(&event_tx, run_id, &inst.id, format!("Auth error: {e}"));
        }
    };

    let ram_mb = inst
        .ram_mb
        .unwrap_or(config.global_limits.default_instance_ram_mb);

    // Phase 2 (Execute): acquire RAM/slot permit only for JVM execution, with optional flake retries.
    let max_attempts = inst.retries.saturating_add(1);
    let mut last_result: Option<InstanceResult> = None;

    for attempt in 1..=max_attempts {
        if inst_abort.is_aborted() || run_abort.is_aborted() {
            break;
        }

        let _permit = match scheduler.acquire(ram_mb, Some(&inst_abort)).await {
            Ok(p) => p,
            Err(e) => {
                abort_link_task.abort();
                let state = if inst_abort.is_aborted() || run_abort.is_aborted() {
                    InstanceState::Aborted
                } else {
                    InstanceState::Failed
                };
                emit_instance_state(&event_tx, run_id, &inst.id, state, Some(e.to_string()));
                return InstanceResult {
                    instance_id: inst.id,
                    state,
                    exit_code: None,
                    passed: false,
                    reason: Some(e.to_string()),
                    started_at: None,
                    finished_at: Some(Utc::now()),
                    log_path: None,
                    screenshots: Vec::new(),
                    duration_ms: None,
                    attempts: attempt,
                };
            }
        };

        let cores = inst.cpu_cores.unwrap_or(config.global_limits.default_cpu_cores_per_instance);
        let pinned = cpu_pool.as_ref().and_then(|pool| PinnedCpus::take(pool, cores));

        let pid_tx = event_tx.clone();
        let pid_inst_id = inst.id.clone();
        let pids_for_cb = Arc::clone(&live_pids);
        let watched: Arc<std::sync::Mutex<Option<Watched>>> = Arc::default();
        let (watch_slot, watch_recorder) = (Arc::clone(&watched), recorder.clone());
        let dir_for_cb = instance_dir.clone();

        let launch_cfg = ClientLaunchConfig {
            run_id,
            java_exe: java.executable.clone(),
            instance_dir: instance_dir.clone(),
            spec: inst.clone(),
            main_class: if profile.main_class.is_empty() {
                None
            } else {
                Some(profile.main_class.clone())
            },
            classpath: profile.classpath.clone(),
            natives_dir: Some(profile.natives_dir.clone()),
            assets_dir: Some(profile.assets_dir.clone()),
            asset_index: Some(profile.asset_index.clone()),
            access_token: access_token.clone(),
            ram_mb,
            cpus: pinned.as_ref().map(|p| p.cpus.clone()),
            priority: config.global_limits.process_priority,
            connect_server: connect_server.clone(),
            timeout_secs,
            extra_jvm_args: strip_unexpanded_mojang_args(&profile.jvm_args),
            extra_game_args: strip_unexpanded_mojang_args(&profile.game_args),
            on_pid: Some(Arc::new(move |pid| {
                if let (Some(r), Ok(mut slot)) = (&watch_recorder, watch_slot.lock()) {
                    *slot = Some(r.watch(&pid_inst_id, pid));
                }
                let p_ref = Arc::clone(&pids_for_cb);
                let id_c = pid_inst_id.clone();
                let dir_c = dir_for_cb.clone();
                tokio::spawn(async move {
                    p_ref.lock().await.insert(id_c, (pid, dir_c));
                });
                let _ = pid_tx.send(RunEvent::InstanceStateChanged {
                    run_id,
                    instance_id: pid_inst_id.clone(),
                    state: InstanceState::Running,
                    message: Some(format!("pid={pid} (attempt {attempt}/{max_attempts})")),
                    timestamp: Utc::now(),
                });
            })),
        };

        let ended = run_client(launch_cfg, &inst_abort, Some(event_tx.clone())).await;
        drop(watched.lock().map(|mut w| w.take()));
        let outcome = match ended {
            Ok(o) => {
                live_pids.lock().await.remove(&inst.id);
                o
            }
            Err(e) => {
                live_pids.lock().await.remove(&inst.id);
                let state = if inst_abort.is_aborted() || run_abort.is_aborted() {
                    InstanceState::Aborted
                } else {
                    InstanceState::Failed
                };
                emit_instance_state(&event_tx, run_id, &inst.id, state, Some(e.to_string()));
                last_result = Some(InstanceResult {
                    instance_id: inst.id.clone(),
                    state,
                    exit_code: None,
                    passed: false,
                    reason: Some(e.to_string()),
                    started_at: None,
                    finished_at: Some(Utc::now()),
                    log_path: None,
                    screenshots: Vec::new(),
                    duration_ms: None,
                    attempts: attempt,
                });
                if state == InstanceState::Aborted || attempt >= max_attempts {
                    break;
                }
                continue;
            }
        };

        let mut archived_screenshots = Vec::new();
        {
            let mut writer = archive.lock().await;
            let _ = writer.write_instance_log(&inst.id, "stdout.log", &outcome.stdout_lines.join("\n"));
            let _ = writer.write_instance_log(&inst.id, "stderr.log", &outcome.stderr_lines.join("\n"));

            if let Ok(shots) = index_screenshots(&instance_dir) {
                for shot_path in shots {
                    if let Ok(bytes) = std::fs::read(&shot_path) {
                        let fname = shot_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("screenshot.png");
                        if let Ok(saved_path) = writer.save_screenshot(&inst.id, fname, &bytes) {
                            archived_screenshots.push(saved_path.clone());
                            let _ = event_tx.send(RunEvent::ScreenshotCaptured {
                                run_id,
                                instance_id: inst.id.clone(),
                                path: saved_path,
                                timestamp: Utc::now(),
                            });
                        }
                    }
                }
            }
        }

        let eval_ctx = EvaluationContext {
            exit_code: outcome.exit_code,
            timed_out: outcome.timed_out,
            aborted: outcome.aborted,
            logs: outcome.combined_logs,
            instance_dir: instance_dir.clone(),
        };

        let eval = match evaluate_rule(&inst.test_rule, &eval_ctx) {
            Ok(res) => res,
            Err(e) => deming_runner::EvaluationResult {
                passed: false,
                reason: format!("rule evaluation error: {e}"),
            },
        };

        let duration_ms = (outcome.finished_at - outcome.started_at)
            .num_milliseconds()
            .max(0) as u64;

        let final_state = if outcome.aborted {
            InstanceState::Aborted
        } else if outcome.timed_out {
            InstanceState::TimedOut
        } else if eval.passed {
            InstanceState::Passed
        } else {
            InstanceState::Failed
        };

        let log_rel = Path::new("instances").join(&inst.id).join("latest.log");
        let res = InstanceResult {
            instance_id: inst.id.clone(),
            state: final_state,
            exit_code: outcome.exit_code,
            passed: eval.passed,
            reason: Some(eval.reason.clone()),
            started_at: Some(outcome.started_at),
            finished_at: Some(outcome.finished_at),
            log_path: Some(log_rel),
            screenshots: archived_screenshots,
            duration_ms: Some(duration_ms),
            attempts: attempt,
        };

        if eval.passed || outcome.aborted || attempt >= max_attempts {
            let _ = event_tx.send(RunEvent::TestEvaluated {
                run_id,
                instance_id: inst.id.clone(),
                passed: eval.passed,
                reason: eval.reason.clone(),
                timestamp: Utc::now(),
            });
            emit_instance_state(
                &event_tx,
                run_id,
                &inst.id,
                final_state,
                Some(eval.reason),
            );
            abort_link_task.abort();
            return res;
        }

        emit_instance_state(
            &event_tx,
            run_id,
            &inst.id,
            InstanceState::Queued,
            Some(format!(
                "attempt {attempt}/{max_attempts} failed ({}); retrying...",
                eval.reason
            )),
        );
        last_result = Some(res);
    }

    abort_link_task.abort();
    last_result.unwrap_or_else(|| {
        fail_result(
            &event_tx,
            run_id,
            &inst.id,
            "instance aborted before execution".to_string(),
        )
    })
}
