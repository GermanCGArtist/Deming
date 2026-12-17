//! MCP tool execution handlers, non-blocking run management, and workspace path sandboxing.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use base64::Engine;
use chrono::Utc;
use deming_archive::{LogSearchFilter, RunArchiveReader};
use deming_auth::{create_offline_account, AccountStore, StoredAccount};
use deming_core::{
    DemingConfig, ModLoader, ModSource, ModsManifest, ProcessPriority, RunManifest, TestJobSpec,
};
use deming_ipc::{IpcClient, IpcMessage};
use deming_runner::AbortHandle;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::watch;
use uuid::Uuid;

use super::{ActiveRunHandle, McpServer, ToolOutput};
use crate::bisect::{run_bisect, BisectConfig};
use crate::crash_analyzer::{analyze_crash_text, analyze_instance_crash};
use crate::orchestrator::{execute_job_with_ipc_options, JobExecutionOptions};
use crate::pack_ops::{save_manifest_auto, search_mods, sync_manifest, SearchSource};

/// Single operation in `batch_update_mods`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BatchModOp {
    Add {
        slug: String,
        #[serde(default)]
        version_id: Option<String>,
    },
    Remove {
        target: String,
    },
    Enable {
        filename: String,
    },
    Disable {
        filename: String,
    },
}

/// Resolves `input` relative to `workspace_dir` (or validates an absolute `input`),
/// rejecting any path traversal (`..`) or symlink that escapes `workspace_dir`.
pub fn resolve_sandboxed_path(workspace_dir: &Path, input: &Path) -> Result<PathBuf> {
    if input.as_os_str().is_empty() {
        anyhow::bail!("path cannot be empty");
    }

    let ws_abs = if workspace_dir.is_absolute() {
        workspace_dir.to_path_buf()
    } else {
        std::env::current_dir()?.join(workspace_dir)
    };
    let ws_canon = ws_abs
        .canonicalize()
        .unwrap_or_else(|_| lexical_normalize(&ws_abs));

    let candidate = if input.is_absolute() {
        input.to_path_buf()
    } else {
        ws_canon.join(input)
    };

    let normalized = lexical_normalize(&candidate);
    if !normalized.starts_with(&ws_canon) {
        anyhow::bail!(
            "access denied: path '{}' escapes workspace '{}'",
            input.display(),
            ws_canon.display()
        );
    }

    let mut probe = normalized.as_path();
    while !probe.exists() {
        match probe.parent() {
            Some(p) => probe = p,
            None => break,
        }
    }
    if probe.exists() {
        let probe_canon = probe.canonicalize()?;
        if !probe_canon.starts_with(&ws_canon) {
            anyhow::bail!(
                "access denied: symlinked path '{}' escapes workspace '{}'",
                input.display(),
                ws_canon.display()
            );
        }
    }

    Ok(normalized)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

fn parse_loader(s: &str) -> Result<ModLoader> {
    match s.trim().to_ascii_lowercase().as_str() {
        "vanilla" => Ok(ModLoader::Vanilla),
        "fabric" => Ok(ModLoader::Fabric),
        "neoforge" => Ok(ModLoader::NeoForge),
        "forge" => Ok(ModLoader::Forge),
        "quilt" => Ok(ModLoader::Quilt),
        other => anyhow::bail!("unknown loader '{other}'"),
    }
}

impl McpServer {
    pub(crate) async fn call_tool(&self, name: &str, args: Value) -> Result<ToolOutput> {
        match name {
            "get_config" => {
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                Ok(ToolOutput::Json(serde_json::to_value(cfg)?))
            }
            "set_config" => {
                let mut cfg = DemingConfig::load_or_default(&self.config_path)?;
                if let Some(ws) = args.get("workspace_dir").and_then(|v| v.as_str()) {
                    cfg.workspace_dir = PathBuf::from(ws);
                }
                if let Some(v) = args.get("max_total_ram_mb").and_then(|v| v.as_u64()) {
                    cfg.global_limits.max_total_ram_mb = v;
                }
                if let Some(v) = args
                    .get("max_concurrent_instances")
                    .and_then(|v| v.as_u64())
                {
                    cfg.global_limits.max_concurrent_instances = v as usize;
                }
                if let Some(v) = args.get("default_instance_ram_mb").and_then(|v| v.as_u64()) {
                    cfg.global_limits.default_instance_ram_mb = v;
                }
                if let Some(v) = args
                    .get("default_cpu_cores_per_instance")
                    .and_then(|v| v.as_u64())
                {
                    cfg.global_limits.default_cpu_cores_per_instance = v as usize;
                }
                if let Some(p) = args.get("process_priority").and_then(|v| v.as_str()) {
                    cfg.global_limits.process_priority = match p {
                        "below_normal" | "below-normal" => ProcessPriority::BelowNormal,
                        "normal" => ProcessPriority::Normal,
                        "above_normal" | "above-normal" => ProcessPriority::AboveNormal,
                        "high" => ProcessPriority::High,
                        other => anyhow::bail!("invalid process_priority '{other}'"),
                    };
                }
                if let Some(theme) = args.get("theme_preset").and_then(|v| v.as_str()) {
                    cfg.theme_preset = theme.to_string();
                }
                if let Some(eng) = args.get("manhattan_engine_path").and_then(|v| v.as_str()) {
                    let trimmed = eng.trim();
                    cfg.manhattan_engine_path = if trimmed.is_empty() {
                        None
                    } else {
                        Some(PathBuf::from(trimmed))
                    };
                }
                cfg.save(&self.config_path)?;
                Ok(ToolOutput::Json(serde_json::to_value(cfg)?))
            }
            "list_accounts" => {
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let store = AccountStore::from_config(&cfg);
                let accounts = store.load()?;
                Ok(ToolOutput::Json(serde_json::to_value(accounts)?))
            }
            "add_offline_account" => {
                let username = args
                    .get("username")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'username'"))?;
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let store = AccountStore::from_config(&cfg);
                let offline = create_offline_account(username)?;
                let stored = StoredAccount::from_offline(&offline);
                store.upsert(stored.clone())?;
                Ok(ToolOutput::Json(serde_json::to_value(stored)?))
            }
            "submit_test_run" => self.handle_submit_test_run(args).await,
            "wait_for_run" => self.handle_wait_for_run(args).await,
            "list_active_runs" => {
                let runs = self.active_runs.lock().await;
                let items: Vec<Value> = runs
                    .values()
                    .map(|h| {
                        let done = h.done_rx.borrow().is_some();
                        json!({
                            "run_id": h.run_id,
                            "job_name": h.job_name,
                            "started_at": h.started_at,
                            "finished": done,
                            "aborted": h.abort.is_aborted(),
                        })
                    })
                    .collect();
                Ok(ToolOutput::Json(json!({ "active_runs": items })))
            }
            "send_server_command" => {
                let run_id = args
                    .get("run_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'run_id'"))?;
                let command = args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'command'"))?;
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let ipc = IpcClient::connect(&cfg.workspace_dir).await?;
                let sent = ipc.send_server_command(run_id, command).await?;
                Ok(ToolOutput::Json(json!({
                    "run_id": run_id,
                    "command": command,
                    "sent": sent,
                })))
            }
            "search_mods" => {
                let query = args
                    .get("query")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'query'"))?;
                let mc_version = args.get("mc_version").and_then(|v| v.as_str());
                let loader = match args.get("loader").and_then(|v| v.as_str()) {
                    Some(l) => Some(parse_loader(l)?),
                    None => None,
                };
                let source = match args
                    .get("source")
                    .and_then(|v| v.as_str())
                    .unwrap_or("modrinth")
                {
                    "curseforge" => SearchSource::CurseForge,
                    _ => SearchSource::Modrinth,
                };
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(10) as usize;
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let hits = search_mods(&cfg, query, mc_version, loader, source, limit).await?;
                Ok(ToolOutput::Json(serde_json::to_value(hits)?))
            }
            "apply_modpack" => {
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let manifest_raw = args
                    .get("manifest_path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'manifest_path'"))?;
                let instance_raw = args
                    .get("instance_dir")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'instance_dir'"))?;
                let dry_run = args
                    .get("dry_run")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let manifest_path =
                    resolve_sandboxed_path(&cfg.workspace_dir, Path::new(manifest_raw))?;
                let instance_dir =
                    resolve_sandboxed_path(&cfg.workspace_dir, Path::new(instance_raw))?;
                let plan =
                    sync_manifest(&cfg, &manifest_path, &instance_dir, dry_run, None).await?;
                Ok(ToolOutput::Json(json!({
                    "dry_run": dry_run,
                    "plan": plan,
                })))
            }
            "update_mod_state" => {
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let instance_raw = args
                    .get("instance_dir")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'instance_dir'"))?;
                let filename = args
                    .get("filename")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'filename'"))?;
                let state = args
                    .get("state")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'state'"))?;
                let dry_run = args
                    .get("dry_run")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                let instance_dir =
                    resolve_sandboxed_path(&cfg.workspace_dir, Path::new(instance_raw))?;
                let mods_dir = instance_dir.join("mods");
                let clean_name = Path::new(filename)
                    .file_name()
                    .ok_or_else(|| anyhow::anyhow!("invalid mod filename '{filename}'"))?;
                let target_path = resolve_sandboxed_path(&mods_dir, Path::new(clean_name))?;

                Ok(ToolOutput::Json(apply_mod_file_state(
                    &mods_dir,
                    &target_path,
                    state,
                    dry_run,
                )?))
            }
            "delete_instance" => {
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let instance_raw = args
                    .get("instance_dir")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'instance_dir'"))?;
                let dry_run = args
                    .get("dry_run")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                let instance_dir =
                    resolve_sandboxed_path(&cfg.workspace_dir, Path::new(instance_raw))?;
                let exists = instance_dir.exists();
                if !dry_run && exists {
                    std::fs::remove_dir_all(&instance_dir)?;
                }
                Ok(ToolOutput::Json(json!({
                    "dry_run": dry_run,
                    "instance_dir": instance_dir,
                    "existed": exists,
                    "deleted": !dry_run && exists,
                })))
            }
            "analyze_crash_log" => {
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                if let Some(raw_text) = args.get("log_text").and_then(|v| v.as_str()) {
                    let analysis = analyze_crash_text(raw_text);
                    return Ok(ToolOutput::Json(serde_json::to_value(analysis)?));
                }
                if let Some(run_id) = args.get("run_id").and_then(|v| v.as_str()) {
                    let reader = RunArchiveReader::new(cfg.runs_dir());
                    let run = reader.find_run(run_id)?;
                    let instance_id = args
                        .get("instance_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("server");
                    let lines = reader.tail_logs(&run.path, instance_id, None, 2000)?;
                    let analysis = analyze_crash_text(&lines.join("\n"));
                    return Ok(ToolOutput::Json(serde_json::to_value(analysis)?));
                }
                let dir_raw = args
                    .get("instance_dir")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "missing 'run_id', 'instance_dir', or 'log_text' parameter"
                        )
                    })?;
                let dir = resolve_sandboxed_path(&cfg.workspace_dir, Path::new(dir_raw))?;
                let analysis = analyze_instance_crash(&dir)?;
                Ok(ToolOutput::Json(serde_json::to_value(analysis)?))
            }
            "batch_update_mods" => Ok(ToolOutput::Json(self.handle_batch_update_mods(args)?)),
            "get_run_status" => {
                let run_id = args
                    .get("run_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'run_id'"))?;
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let reader = RunArchiveReader::new(cfg.runs_dir());
                if let Ok(run) = reader.find_run(run_id) {
                    let manifest = reader.load_manifest(&run.path)?;
                    return Ok(ToolOutput::Json(serde_json::to_value(manifest)?));
                }
                let active = self.active_runs.lock().await;
                if let Some(handle) = active.get(run_id) {
                    return Ok(ToolOutput::Json(json!({
                        "run_id": handle.run_id,
                        "job_name": handle.job_name,
                        "status": "running",
                        "started_at": handle.started_at,
                        "aborted": handle.abort.is_aborted(),
                    })));
                }
                anyhow::bail!("run '{run_id}' not found");
            }
            "get_run_report" => {
                let run_id = args
                    .get("run_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'run_id'"))?;
                let format = args
                    .get("format")
                    .and_then(|v| v.as_str())
                    .unwrap_or("json");
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let reader = RunArchiveReader::new(cfg.runs_dir());
                let run = reader.find_run(run_id)?;
                let manifest = reader.load_manifest(&run.path)?;
                let report = reader.load_manhattan_report(&run.path)?;
                let markdown = report.as_ref().map(|r| {
                    r.render_markdown(manifest.run_id, &manifest.job_name, manifest.status)
                });
                let mut payload = json!({
                    "run_id": manifest.run_id,
                    "job_name": manifest.job_name,
                    "status": manifest.status,
                    "has_manhattan_report": report.is_some(),
                    "manhattan_report": report,
                });
                if format == "markdown" {
                    payload["markdown"] = json!(markdown);
                }
                Ok(ToolOutput::Json(payload))
            }
            "list_runs" => {
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let reader = RunArchiveReader::new(cfg.runs_dir());
                let runs = reader.list_runs()?;
                Ok(ToolOutput::Json(serde_json::to_value(runs)?))
            }
            "compare_runs" => {
                let base_id = args
                    .get("baseline_run_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        anyhow::anyhow!("missing required parameter 'baseline_run_id'")
                    })?;
                let target_id = args
                    .get("target_run_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'target_run_id'"))?;
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let reader = RunArchiveReader::new(cfg.runs_dir());
                let base_manifest = reader.load_manifest(&reader.find_run(base_id)?.path)?;
                let target_manifest = reader.load_manifest(&reader.find_run(target_id)?.path)?;
                Ok(ToolOutput::Json(diff_manifests(
                    &base_manifest,
                    &target_manifest,
                )))
            }
            "tail_instance_logs" => {
                let run_id = args
                    .get("run_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'run_id'"))?;
                let instance_id = args
                    .get("instance_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("server");
                let log_file = args.get("log_file").and_then(|v| v.as_str());
                let max_lines = args
                    .get("max_lines")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(100) as usize;

                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let reader = RunArchiveReader::new(cfg.runs_dir());
                let run = reader.find_run(run_id)?;
                let lines = reader.tail_logs(&run.path, instance_id, log_file, max_lines)?;
                Ok(ToolOutput::Json(json!({
                    "run_id": run_id,
                    "source": instance_id,
                    "lines": lines,
                })))
            }
            "search_logs" => {
                let run_id = args
                    .get("run_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'run_id'"))?;
                let regex = args
                    .get("regex")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'regex'"))?;
                let instance_id = args
                    .get("instance_id")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let case_sensitive = args
                    .get("case_sensitive")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let limit = args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(200) as usize;

                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let reader = RunArchiveReader::new(cfg.runs_dir());
                let run = reader.find_run(run_id)?;
                let filter = LogSearchFilter {
                    instance_id,
                    log_file: None,
                    regex: Some(regex.to_string()),
                    case_sensitive,
                    include_server: true,
                    limit: Some(limit),
                };
                let matches = reader.search_logs(&run.path, &filter)?;
                Ok(ToolOutput::Json(json!({
                    "run_id": run_id,
                    "regex": regex,
                    "match_count": matches.len(),
                    "matches": matches,
                })))
            }
            "capture_screenshot" => self.handle_capture_screenshot(args).await,
            "abort_run" => {
                let run_id = args.get("run_id").and_then(|v| v.as_str());
                let mut local_aborted = false;
                {
                    let active = self.active_runs.lock().await;
                    if let Some(rid) = run_id {
                        if let Some(h) = active.get(rid) {
                            let _ = h.abort.abort();
                            local_aborted = true;
                        }
                    } else {
                        for h in active.values() {
                            let _ = h.abort.abort();
                            local_aborted = true;
                        }
                    }
                }

                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let ipc_sent = if let Ok(ipc) = IpcClient::connect(&cfg.workspace_dir).await {
                    if let Some(rid) = run_id {
                        ipc.abort_run(rid).await.unwrap_or(false)
                    } else {
                        ipc.abort_all().await.unwrap_or(false)
                    }
                } else {
                    false
                };
                Ok(ToolOutput::Json(json!({
                    "aborted": local_aborted || ipc_sent,
                    "local_aborted": local_aborted,
                    "ipc_sent": ipc_sent,
                    "run_id": run_id,
                })))
            }
            "bisect_mod_conflict" => {
                let cfg = DemingConfig::load_or_default(&self.config_path)?;
                let mc_version = args
                    .get("mc_version")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'mc_version'"))?
                    .to_string();
                let loader_str = args
                    .get("loader")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'loader'"))?;
                let loader = parse_loader(loader_str)?;
                let dir_raw = args
                    .get("instance_dir")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("missing required parameter 'instance_dir'"))?;
                let instance_dir =
                    resolve_sandboxed_path(&cfg.workspace_dir, Path::new(dir_raw))?;
                let mods_dir = if instance_dir.join("mods").is_dir() {
                    instance_dir.join("mods")
                } else {
                    instance_dir
                };

                let bisect_cfg = BisectConfig {
                    mc_version,
                    loader,
                    mods_dir,
                    success_regex: args
                        .get("success_regex")
                        .and_then(|v| v.as_str())
                        .unwrap_or(r"Sound engine started|Created: .* atlas|Done \(")
                        .to_string(),
                    failure_regex: Some(
                        args.get("failure_regex")
                            .and_then(|v| v.as_str())
                            .unwrap_or(
                                r"FATAL|Crash report|MixinApplyError|ModResolutionException",
                            )
                            .to_string(),
                    ),
                    timeout_secs: args
                        .get("timeout_secs")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(120),
                    cloak: args.get("cloak").and_then(|v| v.as_bool()).unwrap_or(true),
                    dry_run: args
                        .get("dry_run")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                };

                let res = run_bisect(&cfg, &bisect_cfg).await?;
                Ok(ToolOutput::Json(serde_json::to_value(res)?))
            }
            unknown => anyhow::bail!("unknown tool: {unknown}"),
        }
    }

    async fn handle_submit_test_run(&self, args: Value) -> Result<ToolOutput> {
        let cfg = DemingConfig::load_or_default(&self.config_path)?;
        let dry_run = args
            .get("dry_run")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let wait = args.get("wait").and_then(|v| v.as_bool()).unwrap_or(false);
        let wait_timeout_secs = args.get("wait_timeout_secs").and_then(|v| v.as_u64());
        let job_val = args.get("job").cloned().unwrap_or(args);
        let job: TestJobSpec = serde_json::from_value(job_val)?;
        let expanded = job.expanded();

        if dry_run {
            let total_bot_workers: usize = expanded.engines.iter().map(|e| e.workers.len()).sum();
            return Ok(ToolOutput::Json(json!({
                "dry_run": true,
                "valid": true,
                "job_name": expanded.name,
                "instance_count": expanded.instances.len(),
                "engine_count": expanded.engines.len(),
                "total_bot_workers": total_bot_workers,
                "has_server": expanded.server.is_some(),
                "fail_fast": expanded.fail_fast,
                "cloak_windows": expanded.cloak_windows,
                "timeout_secs": expanded.timeout_secs,
                "expanded_instance_ids": expanded.instances.iter().map(|i| &i.id).collect::<Vec<_>>(),
                "expanded_engine_ids": expanded.engines.iter().map(|e| &e.id).collect::<Vec<_>>(),
            })));
        }

        let run_id = Uuid::new_v4();
        let run_id_str = run_id.to_string();
        let abort = Arc::new(AbortHandle::new());
        let (done_tx, mut done_rx) =
            watch::channel::<Option<std::result::Result<RunManifest, String>>>(None);

        let handle = ActiveRunHandle {
            run_id: run_id_str.clone(),
            job_name: expanded.name.clone(),
            started_at: Utc::now(),
            abort: Arc::clone(&abort),
            done_rx: done_rx.clone(),
        };
        {
            let mut active = self.active_runs.lock().await;
            active.insert(run_id_str.clone(), handle);
        }

        let job_for_task = expanded.clone();
        let cfg_for_task = cfg.clone();
        let abort_for_task = Arc::clone(&abort);
        tokio::spawn(async move {
            let options = JobExecutionOptions {
                run_id: Some(run_id),
                ..JobExecutionOptions::default()
            };
            let res =
                execute_job_with_ipc_options(&cfg_for_task, &job_for_task, abort_for_task, options)
                    .await
                    .map_err(|e| format!("{e:#}"));
            let _ = done_tx.send(Some(res));
        });

        if !wait {
            let total_bot_workers: usize = expanded.engines.iter().map(|e| e.workers.len()).sum();
            return Ok(ToolOutput::Json(json!({
                "run_id": run_id_str,
                "job_name": expanded.name,
                "status": "running",
                "instance_count": expanded.instances.len(),
                "engine_count": expanded.engines.len(),
                "total_bot_workers": total_bot_workers,
                "has_server": expanded.server.is_some(),
                "non_blocking": true,
                "hint": "Use get_run_status, get_run_report, wait_for_run, tail_instance_logs, capture_screenshot, or abort_run with this run_id."
            })));
        }

        let wait_fut = async {
            while done_rx.borrow().is_none() {
                if done_rx.changed().await.is_err() {
                    break;
                }
            }
            done_rx.borrow().clone()
        };

        let outcome = if let Some(secs) = wait_timeout_secs {
            match tokio::time::timeout(Duration::from_secs(secs), wait_fut).await {
                Ok(v) => v,
                Err(_) => {
                    return Ok(ToolOutput::Json(json!({
                        "run_id": run_id_str,
                        "status": "running",
                        "timed_out_waiting": true,
                    })));
                }
            }
        } else {
            wait_fut.await
        };

        match outcome {
            Some(Ok(manifest)) => Ok(ToolOutput::Json(serde_json::to_value(manifest)?)),
            Some(Err(err)) => anyhow::bail!("{err}"),
            None => anyhow::bail!("run '{run_id_str}' ended without producing a manifest"),
        }
    }

    async fn handle_wait_for_run(&self, args: Value) -> Result<ToolOutput> {
        let run_id = args
            .get("run_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing required parameter 'run_id'"))?;
        let timeout_secs = args
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(60);

        let mut rx = {
            let active = self.active_runs.lock().await;
            active.get(run_id).map(|h| h.done_rx.clone())
        };

        if let Some(ref mut done_rx) = rx {
            let wait_fut = async {
                while done_rx.borrow().is_none() {
                    if done_rx.changed().await.is_err() {
                        break;
                    }
                }
                done_rx.borrow().clone()
            };
            match tokio::time::timeout(Duration::from_secs(timeout_secs), wait_fut).await {
                Ok(Some(Ok(manifest))) => {
                    return Ok(ToolOutput::Json(serde_json::to_value(manifest)?));
                }
                Ok(Some(Err(err))) => anyhow::bail!("{err}"),
                Ok(None) => anyhow::bail!("run '{run_id}' exited without manifest"),
                Err(_) => {
                    return Ok(ToolOutput::Json(json!({
                        "run_id": run_id,
                        "status": "running",
                        "timed_out_waiting": true,
                    })));
                }
            }
        }

        // Fall back to archived run manifest if already finished.
        let cfg = DemingConfig::load_or_default(&self.config_path)?;
        let reader = RunArchiveReader::new(cfg.runs_dir());
        let run = reader.find_run(run_id)?;
        let manifest = reader.load_manifest(&run.path)?;
        Ok(ToolOutput::Json(serde_json::to_value(manifest)?))
    }

    async fn handle_capture_screenshot(&self, args: Value) -> Result<ToolOutput> {
        let run_id = args
            .get("run_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing required parameter 'run_id'"))?;
        let instance_id = args
            .get("instance_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing required parameter 'instance_id'"))?;
        let include_image = args
            .get("include_image")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let cfg = DemingConfig::load_or_default(&self.config_path)?;
        if let Ok(ipc) = IpcClient::connect(&cfg.workspace_dir).await {
            if ipc.is_connected() {
                let _ = ipc
                    .send(&IpcMessage::RequestScreenshot {
                        run_id: run_id.to_string(),
                        instance_id: instance_id.to_string(),
                    })
                    .await;
                if let Ok(Some(IpcMessage::ScreenshotResult { path, error, .. })) =
                    ipc.recv_timeout(Duration::from_secs(5)).await
                {
                    if let Some(err) = error {
                        anyhow::bail!("screenshot capture failed: {err}");
                    }
                    if let Some(p) = path {
                        let meta = json!({
                            "run_id": run_id,
                            "instance_id": instance_id,
                            "path": p,
                            "live": true,
                        });
                        if include_image {
                            if let Ok(bytes) = std::fs::read(&p) {
                                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                                return Ok(ToolOutput::ImageAndJson {
                                    mime_type: "image/png".to_string(),
                                    base64_data: b64,
                                    metadata: meta,
                                });
                            }
                        }
                        return Ok(ToolOutput::Json(meta));
                    }
                }
            }
        }

        let reader = RunArchiveReader::new(cfg.runs_dir());
        let run = reader.find_run(run_id)?;
        let shots = reader.list_screenshots(&run.path, Some(instance_id))?;
        let meta = json!({
            "run_id": run_id,
            "instance_id": instance_id,
            "live": false,
            "screenshots": shots,
        });

        if include_image {
            if let Some(last) = shots.last() {
                let full_path = run.path.join(&last.relative_path);
                if let Ok(bytes) = std::fs::read(&full_path) {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    return Ok(ToolOutput::ImageAndJson {
                        mime_type: "image/png".to_string(),
                        base64_data: b64,
                        metadata: meta,
                    });
                }
            }
        }

        Ok(ToolOutput::Json(meta))
    }

    fn handle_batch_update_mods(&self, args: Value) -> Result<Value> {
        let cfg = DemingConfig::load_or_default(&self.config_path)?;
        let instance_raw = args
            .get("instance_dir")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing required parameter 'instance_dir'"))?;
        let instance_dir = resolve_sandboxed_path(&cfg.workspace_dir, Path::new(instance_raw))?;
        let mods_dir = instance_dir.join("mods");
        let dry_run = args
            .get("dry_run")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let manifest_path = if let Some(m_raw) = args.get("manifest_path").and_then(|v| v.as_str())
        {
            Some(resolve_sandboxed_path(
                &cfg.workspace_dir,
                Path::new(m_raw),
            )?)
        } else {
            None
        };

        let ops_val = args
            .get("operations")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("missing required parameter 'operations'"))?;
        let ops: Vec<BatchModOp> = serde_json::from_value(ops_val)?;

        let mut manifest = if let Some(ref mp) = manifest_path {
            if mp.exists() {
                ModsManifest::load_auto(mp)?
            } else {
                ModsManifest {
                    mc_version: args
                        .get("mc_version")
                        .and_then(|v| v.as_str())
                        .unwrap_or("1.21.4")
                        .to_string(),
                    loader: ModLoader::Fabric,
                    loader_version: None,
                    mods: Vec::new(),
                }
            }
        } else {
            ModsManifest {
                mc_version: "1.21.4".to_string(),
                loader: ModLoader::Fabric,
                loader_version: None,
                mods: Vec::new(),
            }
        };

        let mut results = Vec::new();
        for op in ops {
            match op {
                BatchModOp::Add { slug, version_id } => {
                    let exists = manifest.mods.iter().any(|m| match m {
                        ModSource::Modrinth {
                            project_id_or_slug, ..
                        } => project_id_or_slug.eq_ignore_ascii_case(&slug),
                        _ => false,
                    });
                    if !exists {
                        manifest.mods.push(ModSource::Modrinth {
                            project_id_or_slug: slug.clone(),
                            version_id: version_id.clone(),
                        });
                    }
                    results.push(json!({
                        "action": "add",
                        "slug": slug,
                        "added": !exists,
                    }));
                }
                BatchModOp::Remove { target } => {
                    let before = manifest.mods.len();
                    manifest.mods.retain(|m| match m {
                        ModSource::Modrinth {
                            project_id_or_slug, ..
                        } => !project_id_or_slug.eq_ignore_ascii_case(&target),
                        ModSource::LocalPath(p) => {
                            p.file_name().and_then(|s| s.to_str()) != Some(target.as_str())
                        }
                    });
                    let removed_from_manifest = manifest.mods.len() != before;
                    let file_res =
                        if let Ok(p) = resolve_sandboxed_path(&mods_dir, Path::new(&target)) {
                            apply_mod_file_state(&mods_dir, &p, "remove", dry_run)
                                .unwrap_or_else(|_| json!({ "removed": false }))
                        } else {
                            json!({ "removed": false })
                        };
                    results.push(json!({
                        "action": "remove",
                        "target": target,
                        "removed_from_manifest": removed_from_manifest,
                        "file": file_res,
                    }));
                }
                BatchModOp::Enable { filename } => {
                    let clean = Path::new(&filename)
                        .file_name()
                        .ok_or_else(|| anyhow::anyhow!("invalid filename '{filename}'"))?;
                    let p = resolve_sandboxed_path(&mods_dir, Path::new(clean))?;
                    results.push(apply_mod_file_state(&mods_dir, &p, "enable", dry_run)?);
                }
                BatchModOp::Disable { filename } => {
                    let clean = Path::new(&filename)
                        .file_name()
                        .ok_or_else(|| anyhow::anyhow!("invalid filename '{filename}'"))?;
                    let p = resolve_sandboxed_path(&mods_dir, Path::new(clean))?;
                    results.push(apply_mod_file_state(&mods_dir, &p, "disable", dry_run)?);
                }
            }
        }

        if !dry_run {
            if let Some(ref mp) = manifest_path {
                save_manifest_auto(mp, &manifest)?;
            }
        }

        Ok(json!({
            "dry_run": dry_run,
            "results": results,
            "manifest_mod_count": manifest.mods.len(),
        }))
    }
}

/// Computes a structured regression/improvement diff between two [`RunManifest`]s.
pub fn diff_manifests(baseline: &RunManifest, target: &RunManifest) -> Value {
    let base_map: BTreeMap<&str, _> = baseline
        .instances
        .iter()
        .map(|i| (i.instance_id.as_str(), i))
        .collect();
    let target_map: BTreeMap<&str, _> = target
        .instances
        .iter()
        .map(|i| (i.instance_id.as_str(), i))
        .collect();

    let mut regressions = Vec::new();
    let mut improvements = Vec::new();
    let mut unchanged = Vec::new();
    let mut duration_deltas = Vec::new();

    for (id, t_inst) in &target_map {
        if let Some(b_inst) = base_map.get(id) {
            if b_inst.passed && !t_inst.passed {
                regressions.push(json!({
                    "instance_id": id,
                    "baseline_state": b_inst.state,
                    "target_state": t_inst.state,
                    "reason": t_inst.reason,
                }));
            } else if !b_inst.passed && t_inst.passed {
                improvements.push(json!({
                    "instance_id": id,
                    "baseline_state": b_inst.state,
                    "target_state": t_inst.state,
                }));
            } else {
                unchanged.push((*id).to_string());
            }
            if let (Some(b_ms), Some(t_ms)) = (b_inst.duration_ms, t_inst.duration_ms) {
                duration_deltas.push(json!({
                    "instance_id": id,
                    "baseline_ms": b_ms,
                    "target_ms": t_ms,
                    "delta_ms": (t_ms as i64) - (b_ms as i64),
                }));
            }
        }
    }

    let base_passed = baseline.instances.iter().filter(|i| i.passed).count();
    let target_passed = target.instances.iter().filter(|i| i.passed).count();

    let manhattan_diff = match (&baseline.manhattan_report, &target.manhattan_report) {
        (Some(b), Some(t)) => {
            let b_suite: BTreeMap<&str, bool> = b
                .suite
                .as_ref()
                .map(|s| s.cases.iter().map(|c| (c.id.as_str(), c.passed)).collect())
                .unwrap_or_default();
            let t_suite: BTreeMap<&str, bool> = t
                .suite
                .as_ref()
                .map(|s| s.cases.iter().map(|c| (c.id.as_str(), c.passed)).collect())
                .unwrap_or_default();
            let mut suite_regressions = Vec::new();
            let mut suite_improvements = Vec::new();
            for (cid, &tp) in &t_suite {
                if let Some(&bp) = b_suite.get(cid) {
                    if bp && !tp {
                        suite_regressions.push((*cid).to_string());
                    } else if !bp && tp {
                        suite_improvements.push((*cid).to_string());
                    }
                }
            }
            Some(json!({
                "baseline_workers_passed": b.passed_workers,
                "target_workers_passed": t.passed_workers,
                "baseline_chunks_completed": b.total_chunks_completed,
                "target_chunks_completed": t.total_chunks_completed,
                "chunks_delta": (t.total_chunks_completed as i64) - (b.total_chunks_completed as i64),
                "suite_regressions": suite_regressions,
                "suite_improvements": suite_improvements,
            }))
        }
        _ => None,
    };

    json!({
        "baseline_run_id": baseline.run_id,
        "target_run_id": target.run_id,
        "baseline_status": baseline.status,
        "target_status": target.status,
        "baseline_passed": base_passed,
        "target_passed": target_passed,
        "regressions": regressions,
        "improvements": improvements,
        "unchanged_count": unchanged.len(),
        "duration_deltas": duration_deltas,
        "manhattan_diff": manhattan_diff,
    })
}

fn apply_mod_file_state(
    mods_dir: &Path,
    target_path: &Path,
    state: &str,
    dry_run: bool,
) -> Result<Value> {
    let fname = target_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("invalid mod filename"))?;

    let (base_jar, disabled_jar) = if let Some(enabled_name) = fname.strip_suffix(".disabled") {
        (mods_dir.join(enabled_name), target_path.to_path_buf())
    } else {
        (
            target_path.to_path_buf(),
            mods_dir.join(format!("{fname}.disabled")),
        )
    };

    match state {
        "disable" => {
            let can_disable = base_jar.exists();
            if !dry_run && can_disable {
                std::fs::rename(&base_jar, &disabled_jar)?;
            }
            Ok(json!({
                "action": "disable",
                "dry_run": dry_run,
                "from": base_jar,
                "to": disabled_jar,
                "changed": can_disable,
            }))
        }
        "enable" => {
            let can_enable = disabled_jar.exists();
            if !dry_run && can_enable {
                std::fs::rename(&disabled_jar, &base_jar)?;
            }
            Ok(json!({
                "action": "enable",
                "dry_run": dry_run,
                "from": disabled_jar,
                "to": base_jar,
                "changed": can_enable,
            }))
        }
        "remove" => {
            let removed = if base_jar.exists() {
                if !dry_run {
                    std::fs::remove_file(&base_jar)?;
                }
                true
            } else if disabled_jar.exists() {
                if !dry_run {
                    std::fs::remove_file(&disabled_jar)?;
                }
                true
            } else {
                false
            };
            Ok(json!({
                "action": "remove",
                "dry_run": dry_run,
                "changed": removed,
            }))
        }
        other => anyhow::bail!("invalid mod state '{other}'; expected enable, disable, or remove"),
    }
}
