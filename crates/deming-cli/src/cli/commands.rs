//! CLI command dispatch and execution handlers.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::CommandFactory;
use deming_archive::{LogSearchFilter, RunArchiveReader};
use deming_auth::{create_offline_account, AccountStore, MsaClient, StoredAccount};
use deming_core::{DemingConfig, TestJobSpec};
use deming_ipc::{IpcClient, IpcMessage};
use deming_runner::AbortHandle;
use serde_json::json;

use super::args::{
    AccountAction, AccountCommand, AddArgs, BisectArgs, BotsAction, BotsCommand, Cli, Commands,
    ConfigAction, ConfigCommand, ConfigSetArgs, ReportFormatArg, RunAction, RunCommand, SearchArgs,
    SyncArgs, UpdateAction, UpdateCommand,
};
use crate::bisect::{run_bisect, BisectConfig};
use crate::bots::{build_bots_job_spec, run_bots_suite};
use crate::mcp;
use crate::orchestrator::{
    default_config_path, execute_job_with_ipc_options, JobExecutionOptions, DEFAULT_MSA_CLIENT_ID,
};
use crate::pack_ops::{add_mod_to_manifest, resolve_default_manifest_path, search_mods, sync_manifest};

/// Applies [`ConfigSetArgs`] to a [`DemingConfig`].
pub fn apply_config_updates(config: &mut DemingConfig, args: &ConfigSetArgs) {
    if let Some(ws) = &args.workspace {
        config.workspace_dir = ws.clone();
    }
    if let Some(max_ram) = args.max_ram_mb {
        config.global_limits.max_total_ram_mb = max_ram;
    }
    if let Some(max_conc) = args.max_concurrent {
        config.global_limits.max_concurrent_instances = max_conc;
    }
    if let Some(cores) = args.cpu_cores {
        config.global_limits.default_cpu_cores_per_instance = cores;
    }
    if let Some(def_ram) = args.default_ram_mb {
        config.global_limits.default_instance_ram_mb = def_ram;
    }
    if let Some(prio) = args.priority {
        config.global_limits.process_priority = prio.into();
    }
    if let Some(eng) = &args.manhattan_engine {
        config.manhattan_engine_path = if eng.as_os_str().is_empty() {
            None
        } else {
            Some(eng.clone())
        };
    }
}

/// Executes the parsed CLI command.
pub async fn dispatch(cli: Cli) -> Result<()> {
    let config_path = cli.config.unwrap_or_else(default_config_path);

    let Some(command) = cli.command else {
        Cli::command().print_help()?;
        println!();
        return Ok(());
    };

    if matches!(command, Commands::Mcp) {
        return mcp::run_stdio(config_path).await;
    }

    let mut config = DemingConfig::load_or_default(&config_path)
        .with_context(|| format!("failed to load config from {}", config_path.display()))?;

    match command {
        Commands::Config(cmd) => handle_config(cmd, &mut config, &config_path, cli.json)?,
        Commands::Account(cmd) => handle_account(cmd, &config, cli.json).await?,
        Commands::Run(cmd) => handle_run(cmd, &config, cli.json).await?,
        Commands::Search(args) => handle_search(args, &config, cli.json).await?,
        Commands::Add(args) => handle_add(args, cli.json)?,
        Commands::Sync(args) => handle_sync(args, &config, cli.json).await?,
        Commands::Bisect(args) => handle_bisect(args, &config, cli.json).await?,
        Commands::Bots(cmd) => handle_bots(cmd, &config, cli.json).await?,
        Commands::Update(cmd) => handle_update(cmd, &config, cli.json).await?,
        Commands::Mcp => unreachable!(),
    }

    Ok(())
}

fn handle_config(
    cmd: ConfigCommand,
    config: &mut DemingConfig,
    config_path: &Path,
    json_out: bool,
) -> Result<()> {
    match cmd.action {
        ConfigAction::Get => {
            if json_out {
                println!("{}", serde_json::to_string_pretty(config)?);
            } else {
                println!("Config path: {}", config_path.display());
                println!("Workspace:   {}", config.workspace_dir.display());
                println!(
                    "Limits:      max_ram={} MiB, max_concurrent={}, default_ram={} MiB, cpu_cores={}, priority={:?}",
                    config.global_limits.max_total_ram_mb,
                    config.global_limits.max_concurrent_instances,
                    config.global_limits.default_instance_ram_mb,
                    config.global_limits.default_cpu_cores_per_instance,
                    config.global_limits.process_priority
                );
                println!(
                    "Manhattan:   {}",
                    config
                        .manhattan_engine_path
                        .as_deref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "(not set; uses MANHATTAN_ENGINE)".to_string())
                );
            }
        }
        ConfigAction::Set(args) => {
            apply_config_updates(config, &args);
            config
                .save(config_path)
                .with_context(|| format!("failed to save config to {}", config_path.display()))?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(config)?);
            } else {
                println!("Saved configuration to {}", config_path.display());
            }
        }
    }
    Ok(())
}

async fn handle_account(cmd: AccountCommand, config: &DemingConfig, json_out: bool) -> Result<()> {
    let store = AccountStore::from_config(config);

    match cmd.action {
        AccountAction::List => {
            let accounts = store.load()?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&accounts)?);
            } else if accounts.is_empty() {
                println!("No accounts stored.");
            } else {
                for acc in accounts {
                    let kind = match acc {
                        StoredAccount::Offline { .. } => "offline",
                        StoredAccount::Microsoft { .. } => "microsoft",
                    };
                    println!("{} ({}) [{}]", acc.username(), acc.uuid(), kind);
                }
            }
        }
        AccountAction::AddOffline { username } => {
            let offline = create_offline_account(username)?;
            let stored = StoredAccount::from_offline(&offline);
            store.upsert(stored.clone())?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&stored)?);
            } else {
                println!(
                    "Added offline account {} ({})",
                    offline.username,
                    offline.uuid_hyphenated()
                );
            }
        }
        AccountAction::LoginMsa { client_id } => {
            let cid = client_id
                .or_else(|| std::env::var("DEMING_MSA_CLIENT_ID").ok())
                .unwrap_or_else(|| DEFAULT_MSA_CLIENT_ID.to_string());
            let client = MsaClient::new(cid);
            let prompt = client.start_device_code().await?;
            if json_out {
                eprintln!("{}", serde_json::to_string(&prompt)?);
            } else {
                println!(
                    "Open {} and enter code: {}",
                    prompt.verification_uri, prompt.user_code
                );
                println!("Waiting for Microsoft authorization...");
            }
            let session = client.poll_and_complete_login(&prompt).await?;
            let stored = StoredAccount::from_msa(&session);
            store.upsert(stored.clone())?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&stored)?);
            } else {
                println!("Signed in as {} ({})", session.username, session.uuid);
            }
        }
        AccountAction::Remove { uuid } => {
            let removed = store.remove_by_uuid(&uuid)?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "uuid": uuid, "removed": removed }))?
                );
            } else if removed {
                println!("Removed account {uuid}");
            } else {
                println!("No account found with UUID {uuid}");
            }
        }
    }

    Ok(())
}

async fn handle_run(cmd: RunCommand, config: &DemingConfig, json_out: bool) -> Result<()> {
    let reader = RunArchiveReader::new(config.runs_dir());

    match cmd.action {
        RunAction::Submit {
            job_file,
            run_id,
            cloak,
            engine_bin,
            report_md,
            report_json,
        } => {
            let raw = std::fs::read_to_string(&job_file)
                .with_context(|| format!("failed to read job file {}", job_file.display()))?;
            let mut job: TestJobSpec = serde_json::from_str(&raw)
                .with_context(|| format!("invalid TestJobSpec JSON in {}", job_file.display()))?;
            if cloak {
                job.cloak_windows = true;
            }
            deming_engine::apply_engine_binary_override(&mut job, engine_bin.as_deref());

            let manifest = execute_submitted_job(config, &job, run_id).await?;
            write_optional_report_files(
                &manifest,
                manifest.manhattan_report.as_ref(),
                report_md.as_deref(),
                report_json.as_deref(),
            )?;

            if json_out {
                println!("{}", serde_json::to_string_pretty(&manifest)?);
            } else {
                print_run_summary(&manifest);
            }
        }
        RunAction::Report {
            run_id,
            format,
            out,
        } => {
            let run = reader.find_run(&run_id)?;
            let manifest = reader.load_manifest(&run.path)?;
            let manhattan = reader.load_manhattan_report(&run.path)?;
            let eff_format = if json_out && matches!(format, ReportFormatArg::Text) {
                ReportFormatArg::Json
            } else {
                format
            };
            let rendered = render_run_report(&manifest, manhattan.as_ref(), eff_format)?;
            if let Some(out_path) = out {
                if let Some(parent) = out_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)?;
                    }
                }
                std::fs::write(&out_path, &rendered)?;
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "run_id": manifest.run_id,
                            "path": out_path,
                            "format": format!("{eff_format:?}").to_ascii_lowercase(),
                        }))?
                    );
                } else {
                    println!("Wrote report to {}", out_path.display());
                }
            } else {
                print!("{rendered}");
                if !rendered.ends_with('\n') {
                    println!();
                }
            }
        }
        RunAction::Capture { pid, out } => {
            let path = deming_runner::capture_pid_to_png(pid, &out)?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&json!({ "pid": pid, "path": path }))?);
            } else {
                println!("Captured screenshot: {}", path.display());
            }
        }
        RunAction::Status { run_id } => {
            let run = reader.find_run(&run_id)?;
            let manifest = reader.load_manifest(&run.path)?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&manifest)?);
            } else {
                println!(
                    "Run {} ({}): {:?}",
                    manifest.run_id, manifest.job_name, manifest.status
                );
                for inst in &manifest.instances {
                    println!(
                        "  - {}: {:?} (passed={}, exit_code={:?})",
                        inst.instance_id, inst.state, inst.passed, inst.exit_code
                    );
                }
                if let Some(report) = manifest
                    .manhattan_report
                    .clone()
                    .or_else(|| reader.load_manhattan_report(&run.path).ok().flatten())
                {
                    println!();
                    print!("{}", report.render_text_summary());
                }
            }
        }
        RunAction::Logs {
            run_id,
            instance,
            grep,
        } => {
            let run = reader.find_run(&run_id)?;
            let filter = LogSearchFilter {
                instance_id: instance,
                log_file: None,
                regex: grep,
                case_sensitive: false,
                include_server: true,
                limit: Some(500),
            };
            let matches = reader.search_logs(&run.path, &filter)?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&matches)?);
            } else {
                for m in matches {
                    println!("[{}/{}:{}] {}", m.source, m.log_file, m.line_number, m.line);
                }
            }
        }
        RunAction::Screenshot {
            run_id,
            instance_id,
        } => {
            if let Ok(ipc) = IpcClient::connect(&config.workspace_dir).await {
                if ipc.is_connected() {
                    let _ = ipc
                        .send(&IpcMessage::RequestScreenshot {
                            run_id: run_id.clone(),
                            instance_id: instance_id.clone(),
                        })
                        .await;
                    if let Ok(Some(IpcMessage::ScreenshotResult { path, error, .. })) =
                        ipc.recv_timeout(Duration::from_secs(5)).await
                    {
                        if let Some(err) = error {
                            anyhow::bail!("screenshot capture failed: {err}");
                        }
                        if let Some(p) = path {
                            if json_out {
                                println!(
                                    "{}",
                                    serde_json::to_string_pretty(&json!({
                                        "run_id": run_id,
                                        "instance_id": instance_id,
                                        "path": p
                                    }))?
                                );
                            } else {
                                println!("Captured screenshot: {p}");
                            }
                            return Ok(());
                        }
                    }
                }
            }

            let run = reader.find_run(&run_id)?;
            let shots = reader.list_screenshots(&run.path, Some(&instance_id))?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&shots)?);
            } else if shots.is_empty() {
                println!("No screenshots found for instance '{instance_id}' in run {run_id}.");
            } else {
                for s in shots {
                    println!("{} ({} bytes)", s.relative_path, s.size_bytes);
                }
            }
        }
        RunAction::Abort { run_id } => {
            let ipc = IpcClient::connect(&config.workspace_dir).await?;
            let sent = if let Some(ref rid) = run_id {
                ipc.abort_run(rid).await?
            } else {
                ipc.abort_all().await?
            };
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "aborted": sent,
                        "run_id": run_id,
                    }))?
                );
            } else if sent {
                println!("Abort signal sent.");
            } else {
                println!("No active IPC server found in workspace.");
            }
        }
        RunAction::List => {
            let runs = reader.list_runs()?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&runs)?);
            } else if runs.is_empty() {
                println!("No runs found.");
            } else {
                for r in runs {
                    println!(
                        "{} | {} | {:?} | compressed={}",
                        r.id.map(|u| u.to_string()).unwrap_or_else(|| r.name.clone()),
                        r.job_name.as_deref().unwrap_or("-"),
                        r.status,
                        r.is_compressed
                    );
                }
            }
        }
    }

    Ok(())
}

async fn handle_search(args: SearchArgs, config: &DemingConfig, json_out: bool) -> Result<()> {
    let hits = search_mods(
        config,
        &args.query,
        args.mc_version.as_deref(),
        args.loader.map(Into::into),
        args.source.into(),
        args.limit,
    )
    .await?;

    if json_out {
        println!("{}", serde_json::to_string_pretty(&hits)?);
    } else if hits.is_empty() {
        println!("No mods found matching '{}'.", args.query);
    } else {
        for h in hits {
            println!(
                "{} ({}) — {} [{} downloads]",
                h.title, h.slug, h.description, h.downloads
            );
        }
    }
    Ok(())
}

fn handle_add(args: AddArgs, json_out: bool) -> Result<()> {
    let manifest_path = resolve_default_manifest_path(args.manifest);
    let manifest = add_mod_to_manifest(
        &manifest_path,
        &args.slug,
        args.mc_version.as_deref(),
        args.loader.map(Into::into),
        args.version_id.as_deref(),
    )?;

    if json_out {
        println!("{}", serde_json::to_string_pretty(&manifest)?);
    } else {
        println!(
            "Updated {} ({} mods, MC {}, {:?})",
            manifest_path.display(),
            manifest.mods.len(),
            manifest.mc_version,
            manifest.loader
        );
    }
    Ok(())
}

async fn handle_sync(args: SyncArgs, config: &DemingConfig, json_out: bool) -> Result<()> {
    let manifest_path = resolve_default_manifest_path(args.manifest);
    let instance_dir = args
        .instance
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let plan = sync_manifest(config, &manifest_path, &instance_dir, args.dry_run, None).await?;

    if json_out {
        println!("{}", serde_json::to_string_pretty(&plan)?);
    } else {
        let prefix = if args.dry_run { "[dry-run] " } else { "" };
        println!(
            "{}Sync complete: +{} added, ~{} updated, -{} removed, {} unchanged",
            prefix,
            plan.added.len(),
            plan.updated.len(),
            plan.removed.len(),
            plan.unchanged.len()
        );
    }
    Ok(())
}

async fn handle_bisect(args: BisectArgs, config: &DemingConfig, json_out: bool) -> Result<()> {
    let mods_dir = if args.mods_dir.join("mods").is_dir() {
        args.mods_dir.join("mods")
    } else {
        args.mods_dir
    };
    let bisect_cfg = BisectConfig {
        mc_version: args.mc_version,
        loader: args.loader.into(),
        mods_dir,
        success_regex: args.success_regex,
        failure_regex: Some(args.failure_regex),
        timeout_secs: args.timeout_secs,
        cloak: args.cloak,
        dry_run: args.dry_run,
    };
    let res = run_bisect(config, &bisect_cfg).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        println!("{}", res.notes);
        if !res.culprit_mods.is_empty() {
            println!("Culprit mod(s): {}", res.culprit_mods.join(", "));
        }
    }
    Ok(())
}

async fn handle_update(cmd: UpdateCommand, config: &DemingConfig, json_out: bool) -> Result<()> {
    let token = config
        .github_token
        .clone()
        .or_else(|| std::env::var("DEMING_GITHUB_TOKEN").ok());

    match cmd.action {
        UpdateAction::Check { branch } => {
            let check = deming_fetch::check_for_updates(token.as_deref(), Some(&branch)).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&check)?);
            } else {
                println!("Current version: {}", check.current_version);
                if let Some(rel) = &check.latest_release_version {
                    println!(
                        "Latest release:  {} (update_available={})",
                        rel, check.release_update_available
                    );
                } else {
                    println!("Latest release:  none published yet");
                }
                if let Some(sha) = &check.latest_commit_sha {
                    println!(
                        "Branch '{}': {} ({})",
                        check.branch,
                        sha,
                        check.latest_commit_message.as_deref().unwrap_or("")
                    );
                }
            }
        }
        UpdateAction::Install => {
            let check = deming_fetch::check_for_updates(token.as_deref(), None).await?;
            let prog: deming_fetch::ProgressCallback = Arc::new(|done, total, msg| {
                eprintln!("[update {done}/{total}] {msg}");
            });
            let res =
                deming_fetch::download_and_install_release(&check, token.as_deref(), Some(&prog))
                    .await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                println!(
                    "Installed Deming {} ({} binary/binaries updated).",
                    res.new_version,
                    res.updated_binaries.len()
                );
            }
        }
        UpdateAction::Build { git_ref, repo_dir } => {
            let target_repo = repo_dir
                .or_else(|| config.source_repo_dir.clone())
                .unwrap_or_else(|| config.workspace_dir.join("src").join("deming"));
            let prog: deming_fetch::ProgressCallback = Arc::new(|done, total, msg| {
                eprintln!("[build {done}/{total}] {msg}");
            });
            let res = deming_fetch::fetch_and_build_from_github(
                &target_repo,
                Some(&git_ref),
                token.as_deref(),
                Some(&prog),
            )
            .await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                println!(
                    "Built and installed Deming {} from {} ({} binary/binaries swapped).",
                    res.new_version,
                    target_repo.display(),
                    res.updated_binaries.len()
                );
            }
        }
    }
    Ok(())
}

async fn execute_submitted_job(
    config: &DemingConfig,
    job: &TestJobSpec,
    run_id: Option<uuid::Uuid>,
) -> Result<deming_core::RunManifest> {
    let abort = Arc::new(AbortHandle::new());
    let abort_for_sig = Arc::clone(&abort);
    let sig_task = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = abort_for_sig.abort();
        }
    });
    let options = JobExecutionOptions {
        run_id,
        ..JobExecutionOptions::default()
    };
    let manifest = execute_job_with_ipc_options(config, job, abort, options).await?;
    sig_task.abort();
    Ok(manifest)
}

fn print_run_summary(manifest: &deming_core::RunManifest) {
    println!(
        "Run {} ({}) finished with status {:?}",
        manifest.run_id, manifest.job_name, manifest.status
    );
    for inst in &manifest.instances {
        println!(
            "  - {}: {:?} (passed={}) {}",
            inst.instance_id,
            inst.state,
            inst.passed,
            inst.reason.as_deref().unwrap_or("")
        );
    }
    if let Some(ref report) = manifest.manhattan_report {
        println!();
        print!("{}", report.render_text_summary());
    }
}

fn write_optional_report_files(
    manifest: &deming_core::RunManifest,
    manhattan: Option<&deming_core::ManhattanRunReport>,
    report_md: Option<&Path>,
    report_json: Option<&Path>,
) -> Result<()> {
    if let Some(md_path) = report_md {
        let md = render_run_report(manifest, manhattan, ReportFormatArg::Markdown)?;
        if let Some(parent) = md_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(md_path, md)?;
    }
    if let Some(json_path) = report_json {
        let json_str = render_run_report(manifest, manhattan, ReportFormatArg::Json)?;
        if let Some(parent) = json_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(json_path, json_str)?;
    }
    Ok(())
}

fn render_run_report(
    manifest: &deming_core::RunManifest,
    manhattan: Option<&deming_core::ManhattanRunReport>,
    format: ReportFormatArg,
) -> Result<String> {
    match format {
        ReportFormatArg::Json => {
            let val = json!({
                "run_id": manifest.run_id,
                "job_name": manifest.job_name,
                "status": manifest.status,
                "instances": manifest.instances,
                "manhattan_report": manhattan,
            });
            Ok(serde_json::to_string_pretty(&val)?)
        }
        ReportFormatArg::Markdown => {
            if let Some(report) = manhattan {
                Ok(report.render_markdown(manifest.run_id, &manifest.job_name, manifest.status))
            } else {
                let mut md = format!(
                    "# Run Report: {}\n\n- **Run ID:** `{}`\n- **Status:** `{:?}`\n\n| Instance | State | Passed | Reason |\n| --- | --- | :---: | --- |\n",
                    manifest.job_name, manifest.run_id, manifest.status
                );
                for inst in &manifest.instances {
                    md.push_str(&format!(
                        "| {} | {:?} | {} | {} |\n",
                        inst.instance_id,
                        inst.state,
                        if inst.passed { "yes" } else { "no" },
                        inst.reason.as_deref().unwrap_or("-")
                    ));
                }
                Ok(md)
            }
        }
        ReportFormatArg::Text => {
            let mut out = format!(
                "Run {} ({}) — {:?}\n",
                manifest.run_id, manifest.job_name, manifest.status
            );
            for inst in &manifest.instances {
                out.push_str(&format!(
                    "  - {}: {:?} (passed={}) {}\n",
                    inst.instance_id,
                    inst.state,
                    inst.passed,
                    inst.reason.as_deref().unwrap_or("")
                ));
            }
            if let Some(report) = manhattan {
                out.push('\n');
                out.push_str(&report.render_text_summary());
            }
            Ok(out)
        }
    }
}

async fn handle_bots(cmd: BotsCommand, config: &DemingConfig, json_out: bool) -> Result<()> {
    match cmd.action {
        BotsAction::Check { engine_bin } => {
            let resolved = deming_engine::resolve_engine_binary(config, engine_bin.as_deref())?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "valid": true,
                        "manhattan_engine_path": resolved,
                    }))?
                );
            } else {
                println!("Manhattan Engine binary OK: {}", resolved.display());
            }
        }
        BotsAction::Run(args) => {
            let job = build_bots_job_spec(&args)?;
            if args.dry_run {
                if json_out {
                    println!("{}", serde_json::to_string_pretty(&job)?);
                } else {
                    println!(
                        "[dry-run] Prepared Manhattan bot job '{}' with {} engine group(s):",
                        job.name,
                        job.engines.len()
                    );
                    for eng in &job.engines {
                        println!(
                            "  - {} [{}]: workers={:?}",
                            eng.id,
                            eng.resolved_mode().as_cli_arg(),
                            eng.workers
                        );
                    }
                }
                return Ok(());
            }
            let manifest = execute_submitted_job(config, &job, None).await?;
            write_optional_report_files(
                &manifest,
                manifest.manhattan_report.as_ref(),
                args.report_md.as_deref(),
                args.report_json.as_deref(),
            )?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&manifest)?);
            } else {
                print_run_summary(&manifest);
            }
        }
        BotsAction::Suite(args) => {
            run_bots_suite(config, &args, json_out).await?;
        }
    }
    Ok(())
}
