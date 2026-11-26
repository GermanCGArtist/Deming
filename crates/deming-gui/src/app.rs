//! Root `eframe::App` implementation for Deming GUI.

use std::path::PathBuf;

use chrono::Utc;
use deming_auth::AccountStore;
use deming_core::{DemingConfig, RunStatus};
use egui::{Color32, RichText};

use crate::preset::{BuilderState, InstanceDraft, ModEntryDraft};
use crate::runner_bridge::{default_config_path, BridgeMessage, GuiBridge};
use crate::state::{
    AccountsState, ActiveTab, CommandPaletteState, DashboardState, HistoryState, LiveRunCard,
    ModSyncDiagnosticsState, SettingsDraft, StatusToast, UiState, UpdaterUiState,
};
use crate::theme::{
    apply_theme, monogram_badge, paint_dot_grid_backdrop, pixel_segments, section_header,
    status_badge, term_button, ButtonTone, Palette, ThemePreset,
};
use crate::views;

pub struct DemingApp {
    state: UiState,
    bridge: GuiBridge,
    header_icon: Option<egui::TextureHandle>,
    theme_applied: bool,
}

impl DemingApp {
    pub fn new(cc: &eframe::CreationContext<'_>, config_path_override: Option<PathBuf>) -> Self {
        deming_fetch::cleanup_old_update_files();

        let config_path = config_path_override.unwrap_or_else(default_config_path);
        let config = DemingConfig::load_or_default(&config_path).unwrap_or_default();
        let theme_preset = ThemePreset::from_id(&config.theme_preset);
        let accounts = AccountStore::from_config(&config).load().unwrap_or_default();

        let header_icon = crate::load_embedded_icon_rgba().ok().map(|(w, h, rgba)| {
            let image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
            cc.egui_ctx
                .load_texture("deming_header_icon", image, egui::TextureOptions::LINEAR)
        });

        let bridge = GuiBridge::new();
        bridge.start_ipc_server(config.workspace_dir.clone());

        let builder = BuilderState::default();
        let initial_target_id = builder
            .instances
            .first()
            .map(|i| i.id.clone())
            .unwrap_or_else(|| "client-1".to_string());

        let mut state = UiState {
            active_tab: ActiveTab::Dashboard,
            config_path,
            settings: SettingsDraft::from_config(&config),
            config,
            ipc_port: None,
            ipc_error: None,
            toast: None,
            dashboard: DashboardState::default(),
            builder,
            history: HistoryState::default(),
            accounts: AccountsState {
                accounts,
                ..Default::default()
            },
            diagnostics: ModSyncDiagnosticsState {
                target_instance_id: initial_target_id,
                ..Default::default()
            },
            theme_preset,
            updater: UpdaterUiState {
                branch: "main".to_string(),
                ..Default::default()
            },
            cmd_palette: CommandPaletteState::default(),
        };

        views::history::refresh_runs(&mut state);

        Self {
            state,
            bridge,
            header_icon,
            theme_applied: false,
        }
    }

    fn process_bridge_messages(&mut self) {
        let messages = self.bridge.drain_messages();
        for msg in messages {
            match msg {
                BridgeMessage::IpcServerStarted { port, .. } => {
                    self.state.ipc_port = Some(port);
                    self.state.ipc_error = None;
                }
                BridgeMessage::IpcServerError(err) => {
                    self.state.ipc_port = None;
                    self.state.ipc_error = Some(err);
                }
                BridgeMessage::IpcRunStarted { run_id, name } => {
                    if !self.state.dashboard.runs.iter().any(|r| r.run_id == run_id) {
                        self.state
                            .dashboard
                            .runs
                            .insert(0, LiveRunCard::from_ipc(run_id, name));
                    }
                }
                BridgeMessage::LocalRunInitialized {
                    run_id,
                    job_name,
                    spec,
                    ..
                } => {
                    let id_str = run_id.to_string();
                    if !self.state.dashboard.runs.iter().any(|r| r.run_id == id_str) {
                        self.state.dashboard.runs.insert(
                            0,
                            LiveRunCard::from_local_spec(id_str, job_name, &spec, &self.state.config),
                        );
                    }
                }
                BridgeMessage::RunEventReceived { run_id, event } => {
                    let defaults = &self.state.config.global_limits;
                    if let Some(card) = self
                        .state
                        .dashboard
                        .runs
                        .iter_mut()
                        .find(|r| r.run_id == run_id)
                    {
                        card.apply_event(&event, defaults);
                    } else {
                        let mut card = LiveRunCard::from_ipc(run_id, "External Run".to_string());
                        card.apply_event(&event, defaults);
                        self.state.dashboard.runs.insert(0, card);
                    }
                }
                BridgeMessage::ScreenshotResult {
                    run_id,
                    instance_id,
                    path,
                    error,
                } => {
                    if let Some(p) = path {
                        self.state.toast = Some(StatusToast {
                            is_error: false,
                            text: format!("Screenshot saved for {instance_id}: {p}"),
                            created_at: Utc::now(),
                        });
                    } else if let Some(err) = error {
                        self.state.toast = Some(StatusToast {
                            is_error: true,
                            text: format!(
                                "Screenshot failed ({}/{instance_id}): {err}",
                                &run_id[..run_id.len().min(8)]
                            ),
                            created_at: Utc::now(),
                        });
                    }
                }
                BridgeMessage::LocalRunFinished { run_id, result } => {
                    let id_str = run_id.to_string();
                    match result {
                        Ok(manifest) => {
                            if let Some(card) = self
                                .state
                                .dashboard
                                .runs
                                .iter_mut()
                                .find(|r| r.run_id == id_str)
                            {
                                card.status = manifest.status;
                                card.finished_at = manifest.finished_at;
                            }
                            self.state.toast = Some(StatusToast {
                                is_error: manifest.status == RunStatus::Failed,
                                text: format!(
                                    "Run '{}' finished: {:?}",
                                    manifest.job_name, manifest.status
                                ),
                                created_at: Utc::now(),
                            });
                        }
                        Err(err) => {
                            if let Some(card) = self
                                .state
                                .dashboard
                                .runs
                                .iter_mut()
                                .find(|r| r.run_id == id_str)
                            {
                                if matches!(card.status, RunStatus::Running | RunStatus::Pending) {
                                    card.status = RunStatus::Failed;
                                    card.finished_at = Some(Utc::now());
                                }
                            }
                            self.state.toast = Some(StatusToast {
                                is_error: true,
                                text: err,
                                created_at: Utc::now(),
                            });
                        }
                    }
                    views::history::refresh_runs(&mut self.state);
                }
                BridgeMessage::MsaDeviceCodeReady(res) => match res {
                    Ok(prompt) => {
                        self.state.accounts.msa_prompt = Some(prompt);
                        self.state.accounts.msa_is_error = false;
                        self.state.accounts.msa_status_msg =
                            Some("Waiting for browser authorization...".to_string());
                    }
                    Err(err) => {
                        self.state.accounts.msa_polling = false;
                        self.state.accounts.msa_prompt = None;
                        self.state.accounts.msa_is_error = true;
                        self.state.accounts.msa_status_msg = Some(err);
                    }
                },
                BridgeMessage::MsaLoginFinished(res) => {
                    self.state.accounts.msa_polling = false;
                    self.state.accounts.msa_prompt = None;
                    match res {
                        Ok(session) => {
                            self.state.accounts.msa_is_error = false;
                            self.state.accounts.msa_status_msg = Some(format!(
                                "Signed in as {} ({})",
                                session.username, session.uuid
                            ));
                            views::accounts::refresh_accounts(&mut self.state);
                            self.state.toast = Some(StatusToast {
                                is_error: false,
                                text: format!("Signed in with Microsoft as {}", session.username),
                                created_at: Utc::now(),
                            });
                        }
                        Err(err) => {
                            self.state.accounts.msa_is_error = true;
                            self.state.accounts.msa_status_msg = Some(err);
                        }
                    }
                }
                BridgeMessage::MsaBrowserLoginFinished(res) => {
                    self.state.accounts.browser_login_in_flight = false;
                    match res {
                        Ok(session) => {
                            self.state.accounts.browser_code_input.clear();
                            self.state.accounts.browser_is_error = false;
                            self.state.accounts.browser_status_msg = Some(format!(
                                "Signed in as {} ({})",
                                session.username, session.uuid
                            ));
                            views::accounts::refresh_accounts(&mut self.state);
                            self.state.toast = Some(StatusToast {
                                is_error: false,
                                text: format!("Signed in with Microsoft as {}", session.username),
                                created_at: Utc::now(),
                            });
                        }
                        Err(err) => {
                            self.state.accounts.browser_is_error = true;
                            self.state.accounts.browser_status_msg = Some(err);
                        }
                    }
                }
                BridgeMessage::MsaPopupLoginFinished(res) => {
                    self.state.accounts.popup_login_in_flight = false;
                    match res {
                        Ok(session) => {
                            self.state.accounts.popup_is_error = false;
                            self.state.accounts.popup_status_msg = Some(format!(
                                "Signed in as {} ({})",
                                session.username, session.uuid
                            ));
                            views::accounts::refresh_accounts(&mut self.state);
                            self.state.toast = Some(StatusToast {
                                is_error: false,
                                text: format!("Signed in with Microsoft as {}", session.username),
                                created_at: Utc::now(),
                            });
                        }
                        Err(err) => {
                            self.state.accounts.popup_is_error = true;
                            self.state.accounts.popup_status_msg = Some(err);
                        }
                    }
                }
                BridgeMessage::ModpackImported(res) => {
                    self.state.diagnostics.in_flight = false;
                    match res {
                        Ok(payload) => {
                            if self.state.builder.instances.is_empty() {
                                self.state
                                    .builder
                                    .instances
                                    .push(InstanceDraft::new_with_index(1));
                            }
                            if let Some(inst) = self.state.builder.instances.first_mut() {
                                inst.mc_version = payload.manifest.mc_version.clone();
                                inst.loader = payload.manifest.loader;
                                inst.loader_version =
                                    payload.manifest.loader_version.clone().unwrap_or_default();
                                inst.mods = payload
                                    .manifest
                                    .mods
                                    .iter()
                                    .map(ModEntryDraft::from_mod_source)
                                    .collect();
                            }
                            if self.state.builder.job_name.trim().is_empty()
                                || self.state.builder.job_name == "mod-smoke-test"
                            {
                                self.state.builder.job_name = payload.pack_name.clone();
                            }
                            self.state.diagnostics.last_manifest = Some(payload.manifest);
                            self.state.diagnostics.last_lockfile = payload.lockfile;
                            self.state.diagnostics.last_pack_summary =
                                Some(payload.summary.clone());
                            self.state.diagnostics.last_error = if payload.warnings.is_empty() {
                                None
                            } else {
                                Some(payload.warnings.join("\n"))
                            };
                            self.state.toast = Some(StatusToast {
                                is_error: !payload.warnings.is_empty(),
                                text: payload.summary,
                                created_at: Utc::now(),
                            });
                        }
                        Err(err) => {
                            self.state.diagnostics.last_error = Some(err.clone());
                            self.state.toast = Some(StatusToast {
                                is_error: true,
                                text: format!("Modpack import failed: {err}"),
                                created_at: Utc::now(),
                            });
                        }
                    }
                }
                BridgeMessage::ModpackExported(res) => {
                    self.state.diagnostics.in_flight = false;
                    match res {
                        Ok(path) => {
                            self.state.diagnostics.last_error = None;
                            self.state.toast = Some(StatusToast {
                                is_error: false,
                                text: format!("Exported .mrpack to {}", path.display()),
                                created_at: Utc::now(),
                            });
                        }
                        Err(err) => {
                            self.state.diagnostics.last_error = Some(err.clone());
                            self.state.toast = Some(StatusToast {
                                is_error: true,
                                text: format!("Modpack export failed: {err}"),
                                created_at: Utc::now(),
                            });
                        }
                    }
                }
                BridgeMessage::ModsSynced { dry_run, result } => {
                    self.state.diagnostics.in_flight = false;
                    match result {
                        Ok(plan) => {
                            self.state.diagnostics.last_error = None;
                            self.state.diagnostics.last_lockfile = Some(plan.lockfile.clone());
                            let summary = format!(
                                "{} sync: +{} added, ~{} updated, -{} removed, ={} unchanged",
                                if dry_run { "Dry-run" } else { "Applied" },
                                plan.added.len(),
                                plan.updated.len(),
                                plan.removed.len(),
                                plan.unchanged.len()
                            );
                            self.state.diagnostics.last_sync_plan = Some(plan);
                            self.state.toast = Some(StatusToast {
                                is_error: false,
                                text: summary,
                                created_at: Utc::now(),
                            });
                        }
                        Err(err) => {
                            self.state.diagnostics.last_error = Some(err.clone());
                            self.state.toast = Some(StatusToast {
                                is_error: true,
                                text: format!("Mod sync failed: {err}"),
                                created_at: Utc::now(),
                            });
                        }
                    }
                }
                BridgeMessage::UpdateChecked(res) => {
                    self.state.updater.in_flight = false;
                    match res {
                        Ok(check) => {
                            let summary = format!(
                                "GitHub check ok: release={} | {}@{}",
                                check.latest_release_version.as_deref().unwrap_or("none"),
                                check.branch,
                                check.latest_commit_sha.as_deref().unwrap_or("?")
                            );
                            self.state.updater.last_check = Some(check);
                            self.state.updater.last_error = None;
                            self.state.toast = Some(StatusToast {
                                is_error: false,
                                text: summary,
                                created_at: Utc::now(),
                            });
                        }
                        Err(err) => {
                            self.state.updater.last_error = Some(err.clone());
                            self.state.toast = Some(StatusToast {
                                is_error: true,
                                text: format!("Update check failed: {err}"),
                                created_at: Utc::now(),
                            });
                        }
                    }
                }
                BridgeMessage::UpdateProgress(line) => {
                    self.state.updater.progress_lines.push(line);
                    if self.state.updater.progress_lines.len() > 200 {
                        let drain = self.state.updater.progress_lines.len() - 200;
                        self.state.updater.progress_lines.drain(..drain);
                    }
                }
                BridgeMessage::UpdateInstalled(res) => {
                    self.state.updater.in_flight = false;
                    match res {
                        Ok(installed) => {
                            let msg = format!(
                                "Update {} installed ({}). Click RELAUNCH DEMING in Config & Updates.",
                                installed.new_version, installed.mode
                            );
                            self.state.updater.last_installed = Some(installed);
                            self.state.updater.last_error = None;
                            self.state.toast = Some(StatusToast {
                                is_error: false,
                                text: msg,
                                created_at: Utc::now(),
                            });
                        }
                        Err(err) => {
                            self.state.updater.last_error = Some(err.clone());
                            self.state.toast = Some(StatusToast {
                                is_error: true,
                                text: format!("Update failed: {err}"),
                                created_at: Utc::now(),
                            });
                        }
                    }
                }
            }
        }
    }

    fn switch_theme(&mut self, ctx: &egui::Context, preset: ThemePreset) {
        self.state.theme_preset = preset;
        self.state.settings.theme_preset = preset.id().to_string();
        self.state.config.theme_preset = preset.id().to_string();
        let _ = self.state.config.save(&self.state.config_path);
        apply_theme(ctx, preset);
        self.state.toast = Some(StatusToast {
            is_error: false,
            text: format!("Theme switched to {}", preset.name()),
            created_at: Utc::now(),
        });
    }

    fn select_tab(&mut self, tab: ActiveTab) {
        self.state.active_tab = tab;
        match tab {
            ActiveTab::RunHistory => views::history::refresh_runs(&mut self.state),
            ActiveTab::Accounts | ActiveTab::TestBuilder => {
                views::accounts::refresh_accounts(&mut self.state);
            }
            _ => {}
        }
    }

    fn draw_command_palette(&mut self, ctx: &egui::Context, palette: &Palette) {
        if !self.state.cmd_palette.open {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.state.cmd_palette.open = false;
            return;
        }

        let mut close_after = false;
        let mut chosen_action: Option<&'static str> = None;

        egui::Window::new("##deming_cmd_palette")
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 64.0))
            .fixed_size(egui::vec2(520.0, 300.0))
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(egui::Stroke::new(1.0_f32, palette.border_hi))
                    .corner_radius(egui::CornerRadius::ZERO)
                    .inner_margin(egui::Margin::same(10)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(">").strong().color(palette.focus));
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.state.cmd_palette.query)
                            .desired_width(420.0)
                            .hint_text("Search Deming commands... (Esc to close)"),
                    );
                    if self.state.cmd_palette.focus_input {
                        resp.request_focus();
                        self.state.cmd_palette.focus_input = false;
                    }
                    if term_button(ui, palette, "ESC", ButtonTone::Subtle).clicked() {
                        close_after = true;
                    }
                });
                ui.separator();

                let q = self.state.cmd_palette.query.trim().to_ascii_lowercase();
                let entries: &[(&str, &str, &str, Color32)] = &[
                    ("runs", "RUN", "Go to Live Runs Dashboard", palette.player),
                    ("builder", "MTX", "Open Bulk Test / Matrix Builder", palette.focus),
                    ("mcp", "MCP", "Open AI / MCP Hub & Config Snippet", palette.bot),
                    ("history", "HIS", "Open Run History & Archive", palette.mr),
                    ("accounts", "ACC", "Manage Offline & Microsoft Accounts", palette.meta),
                    ("settings", "CFG", "Open Config, Theme Presets & GitHub Updater", palette.warn),
                    ("theme", "THM", "Cycle Theme Preset (Synth / Gruvbox / Tokyo / Paper)", palette.focus),
                    ("abort", "KILL", "Emergency Abort All Active Runs", palette.danger),
                ];

                egui::ScrollArea::vertical().show(ui, |ui| {
                    for &(id, badge, label, col) in entries {
                        if !q.is_empty()
                            && !label.to_ascii_lowercase().contains(&q)
                            && !badge.to_ascii_lowercase().contains(&q)
                        {
                            continue;
                        }
                        ui.horizontal(|ui| {
                            status_badge(ui, badge, col);
                            if ui.selectable_label(false, RichText::new(label).color(palette.ink)).clicked() {
                                chosen_action = Some(id);
                            }
                        });
                    }
                });
            });

        if close_after {
            self.state.cmd_palette.open = false;
        }
        if let Some(act) = chosen_action {
            self.state.cmd_palette.open = false;
            match act {
                "runs" => self.select_tab(ActiveTab::Dashboard),
                "builder" => self.select_tab(ActiveTab::TestBuilder),
                "mcp" => self.select_tab(ActiveTab::McpHub),
                "history" => self.select_tab(ActiveTab::RunHistory),
                "accounts" => self.select_tab(ActiveTab::Accounts),
                "settings" => self.select_tab(ActiveTab::Settings),
                "theme" => {
                    let next = self.state.theme_preset.next();
                    self.switch_theme(ctx, next);
                }
                "abort" => {
                    self.bridge.abort_all();
                    self.state.toast = Some(StatusToast {
                        is_error: true,
                        text: "ABORT ALL signaled to all active runs".to_string(),
                        created_at: Utc::now(),
                    });
                }
                _ => {}
            }
        }
    }
}

impl eframe::App for DemingApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.theme_applied {
            apply_theme(ctx, self.state.theme_preset);
            self.bridge.set_egui_ctx(ctx);
            self.theme_applied = true;
        }

        // Ctrl+P Command Palette shortcut (Liskov style)
        if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::P)) {
            self.state.cmd_palette.open = !self.state.cmd_palette.open;
            if self.state.cmd_palette.open {
                self.state.cmd_palette.query.clear();
                self.state.cmd_palette.focus_input = true;
            }
        }

        self.process_bridge_messages();

        let palette = Palette::for_preset(self.state.theme_preset);
        paint_dot_grid_backdrop(ctx, &palette);

        let active_runs = self
            .state
            .dashboard
            .runs
            .iter()
            .filter(|r| matches!(r.status, RunStatus::Running | RunStatus::Pending))
            .count();
        let max_slots = self.state.config.global_limits.max_concurrent_instances.max(1);
        let used_ram: u64 = self
            .state
            .dashboard
            .runs
            .iter()
            .filter(|r| matches!(r.status, RunStatus::Running))
            .map(|r| r.instances.iter().map(|i| i.ram_mb).sum::<u64>())
            .sum();
        let max_ram = self.state.config.global_limits.max_total_ram_mb.max(1);

        // Top Bar (ModsUndBots / Liskov terminal strip)
        egui::TopBottomPanel::top("deming_top_nav")
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(egui::Stroke::new(1.0_f32, palette.border))
                    .inner_margin(egui::Margin::symmetric(12, 7)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(ref icon_tex) = self.header_icon {
                        ui.add(
                            egui::Image::from_texture(icon_tex)
                                .fit_to_exact_size(egui::vec2(20.0, 20.0)),
                        );
                    } else {
                        monogram_badge(ui, "Dm", palette.mr, palette.mr_bg);
                    }
                    ui.label(
                        RichText::new("DEMING")
                            .size(15.0)
                            .strong()
                            .color(palette.ink),
                    );
                    status_badge(
                        ui,
                        &format!("v{}", deming_fetch::CURRENT_VERSION),
                        palette.ink_muted,
                    );
                    ui.add_space(10.0);

                    // Pixel-segmented slot & RAM telemetry
                    ui.label(RichText::new("SLOTS").size(10.5).color(palette.ink_muted));
                    pixel_segments(
                        ui,
                        &palette,
                        (active_runs as f32) / (max_slots as f32),
                        8,
                        palette.player,
                        56.0,
                        8.0,
                    );
                    ui.label(
                        RichText::new(format!("{active_runs}/{max_slots}"))
                            .size(11.0)
                            .color(palette.player),
                    );

                    ui.add_space(8.0);
                    ui.label(RichText::new("RAM").size(10.5).color(palette.ink_muted));
                    pixel_segments(
                        ui,
                        &palette,
                        (used_ram as f32) / (max_ram as f32),
                        10,
                        palette.warn,
                        68.0,
                        8.0,
                    );
                    ui.label(
                        RichText::new(format!(
                            "{:.1}/{:.0} GB",
                            used_ram as f64 / 1024.0,
                            max_ram as f64 / 1024.0
                        ))
                        .size(11.0)
                        .color(palette.warn),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if term_button(ui, &palette, "[!] ABORT ALL", ButtonTone::Danger).clicked()
                        {
                            self.bridge.abort_all();
                            self.state.toast = Some(StatusToast {
                                is_error: true,
                                text: "ABORT ALL signaled to all active runs".to_string(),
                                created_at: Utc::now(),
                            });
                        }

                        if term_button(
                            ui,
                            &palette,
                            self.state.theme_preset.name(),
                            ButtonTone::Focus,
                        )
                        .clicked()
                        {
                            let next = self.state.theme_preset.next();
                            self.switch_theme(ctx, next);
                        }

                        if term_button(ui, &palette, ">_ CMD (Ctrl+P)", ButtonTone::Subtle)
                            .clicked()
                        {
                            self.state.cmd_palette.open = true;
                            self.state.cmd_palette.query.clear();
                            self.state.cmd_palette.focus_input = true;
                        }
                    });
                });
            });

        // Bottom Status Bar
        egui::TopBottomPanel::bottom("deming_status_bar")
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(egui::Stroke::new(1.0_f32, palette.border))
                    .inner_margin(egui::Margin::symmetric(12, 4)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let ipc_txt = match self.state.ipc_port {
                        Some(p) => format!("IPC: 127.0.0.1:{p}"),
                        None => "IPC: offline".to_string(),
                    };
                    ui.label(RichText::new(ipc_txt).size(11.0).color(palette.mr));
                    ui.label(RichText::new("|").size(11.0).color(palette.border_hi));
                    ui.label(
                        RichText::new(format!(
                            "WORKSPACE: {}",
                            self.state.config.workspace_dir.display()
                        ))
                        .size(11.0)
                        .color(palette.ink_muted),
                    );

                    if let Some(toast) = self.state.toast.clone() {
                        let age_secs = (Utc::now() - toast.created_at).num_seconds();
                        if age_secs > 10 {
                            self.state.toast = None;
                        } else {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .small_button("x")
                                        .on_hover_text("Dismiss notification")
                                        .clicked()
                                    {
                                        self.state.toast = None;
                                    }
                                    ui.label(
                                        RichText::new(&toast.text).size(11.0).color(
                                            if toast.is_error {
                                                palette.danger
                                            } else {
                                                palette.mr
                                            },
                                        ),
                                    );
                                },
                            );
                        }
                    }
                });
            });

        // Left Vertical Navigation Rail (ModsUndBots / Liskov layout)
        egui::SidePanel::left("deming_nav_rail")
            .exact_width(196.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(egui::Stroke::new(1.0_f32, palette.border))
                    .inner_margin(egui::Margin::same(10)),
            )
            .show(ctx, |ui| {
                section_header(ui, &palette, "WORKBENCH");
                ui.add_space(6.0);

                for tab in ActiveTab::ALL {
                    let selected = self.state.active_tab == tab;
                    let tone = if selected {
                        ButtonTone::Focus
                    } else {
                        ButtonTone::Subtle
                    };
                    if term_button(ui, &palette, tab.label(), tone).clicked() {
                        self.select_tab(tab);
                    }
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for preset in ThemePreset::ALL {
                            let active = self.state.theme_preset == preset;
                            let short = preset.name().split_whitespace().next().unwrap_or("THEME");
                            if term_button(
                                ui,
                                &palette,
                                short,
                                if active {
                                    ButtonTone::Focus
                                } else {
                                    ButtonTone::Subtle
                                },
                            )
                            .clicked()
                            {
                                self.switch_theme(ctx, preset);
                            }
                        }
                    });
                    ui.add_space(4.0);
                    section_header(ui, &palette, "THEME PRESETS");
                });
            });

        // Main Workspace Area (transparent over dot-grid backdrop)
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(Color32::TRANSPARENT)
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ctx, |ui| match self.state.active_tab {
                ActiveTab::Dashboard => views::dashboard::render(ui, &mut self.state, &self.bridge),
                ActiveTab::TestBuilder => {
                    views::builder::render(ui, &mut self.state, &self.bridge);
                }
                ActiveTab::McpHub => views::mcp_hub::render(ui, &mut self.state, &palette),
                ActiveTab::RunHistory => views::history::render(ui, &mut self.state),
                ActiveTab::Accounts => views::accounts::render(ui, &mut self.state, &self.bridge),
                ActiveTab::Settings => {
                    views::settings::render(ui, &mut self.state, &self.bridge, &palette)
                }
            });

        self.draw_command_palette(ctx, &palette);
    }
}
