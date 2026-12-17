//! Config, 4-Preset Theme Picker (ModsUndBots / Liskov), and GitHub Self-Updater view.

use chrono::Utc;
use deming_core::{DemingConfig, ProcessPriority};
use egui::{CornerRadius, RichText, ScrollArea, Stroke, Vec2};

use crate::runner_bridge::GuiBridge;
use crate::state::{SettingsDraft, StatusToast, UiState};
use crate::theme::{
    apply_theme, section_header, status_badge, term_button, themed_card_frame, ButtonTone, Palette,
    ThemePreset,
};

pub fn render(ui: &mut egui::Ui, state: &mut UiState, bridge: &GuiBridge, palette: &Palette) {
    ScrollArea::vertical()
        .id_salt("settings_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // 1. Theme Presets (Shared with ModsUndBots & Liskov)
            themed_card_frame(palette).show(ui, |ui| {
                section_header(ui, palette, "THEME PRESETS (MODSUNDBOTS & LISKOV)");
                ui.add_space(6.0);
                ui.columns(4, |cols| {
                    for (idx, preset) in ThemePreset::ALL.iter().enumerate() {
                        let active = state.theme_preset == *preset;
                        let col_ui = &mut cols[idx];
                        let resp = egui::Frame::new()
                            .fill(if active {
                                palette.focus_bg
                            } else {
                                palette.bg
                            })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if active { palette.focus } else { palette.border },
                            ))
                            .corner_radius(CornerRadius::ZERO)
                            .inner_margin(egui::Margin::same(8))
                            .show(col_ui, |ui| {
                                ui.horizontal(|ui| {
                                    for c in preset.swatch_colors() {
                                        let (r, _) =
                                            ui.allocate_exact_size(Vec2::new(16.0, 12.0), egui::Sense::hover());
                                        ui.painter().rect_filled(r, CornerRadius::ZERO, c);
                                    }
                                });
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(preset.name())
                                        .size(11.5)
                                        .strong()
                                        .color(if active { palette.focus } else { palette.ink }),
                                );
                                ui.label(
                                    RichText::new(preset.subtitle())
                                        .size(10.5)
                                        .color(palette.ink_muted),
                                );
                                ui.add_space(4.0);
                                term_button(
                                    ui,
                                    palette,
                                    if active { "[ACTIVE]" } else { "APPLY" },
                                    if active {
                                        ButtonTone::Focus
                                    } else {
                                        ButtonTone::Subtle
                                    },
                                )
                            });
                        if resp.inner.clicked() {
                            state.theme_preset = *preset;
                            state.settings.theme_preset = preset.id().to_string();
                            state.config.theme_preset = preset.id().to_string();
                            let _ = state.config.save(&state.config_path);
                            apply_theme(col_ui.ctx(), *preset);
                            state.toast = Some(StatusToast {
                                is_error: false,
                                text: format!("Theme switched to {}", preset.name()),
                                created_at: Utc::now(),
                            });
                        }
                    }
                });
            });

            ui.add_space(10.0);

            // 2. GitHub Self-Updater (Prebuilt Releases + Fetch & Build from GitHub)
            themed_card_frame(palette).show(ui, |ui| {
                ui.horizontal(|ui| {
                    section_header(ui, palette, "GITHUB SELF-UPDATER (GERMANCGARTIST/DEMING)");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        status_badge(
                            ui,
                            &format!("v{}", deming_fetch::CURRENT_VERSION),
                            palette.focus,
                        );
                        if state.updater.in_flight {
                            status_badge(ui, "WORKING...", palette.warn);
                        }
                    });
                });
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.label(RichText::new("Branch / Tag:").color(palette.ink_dim));
                    ui.add(
                        egui::TextEdit::singleline(&mut state.updater.branch)
                            .desired_width(120.0)
                            .hint_text("main"),
                    );
                    ui.label(RichText::new("Source Repo Dir:").color(palette.ink_dim));
                    ui.add(
                        egui::TextEdit::singleline(&mut state.settings.source_repo_dir)
                            .desired_width(240.0)
                            .hint_text("<workspace>/src/deming"),
                    );
                });
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.label(RichText::new("GitHub Token:").color(palette.ink_dim));
                    ui.add(
                        egui::TextEdit::singleline(&mut state.settings.github_token)
                            .password(!state.settings.show_github_token)
                            .desired_width(260.0)
                            .hint_text("Optional (for private repo / higher rate limit)"),
                    );
                    ui.checkbox(&mut state.settings.show_github_token, "Show");
                });
                ui.add_space(8.0);

                let token = {
                    let t = state.settings.github_token.trim();
                    if !t.is_empty() {
                        Some(t.to_string())
                    } else {
                        std::env::var("DEMING_GITHUB_TOKEN").ok()
                    }
                };
                let branch = if state.updater.branch.trim().is_empty() {
                    "main".to_string()
                } else {
                    state.updater.branch.trim().to_string()
                };

                ui.horizontal(|ui| {
                    if !state.updater.in_flight {
                        if term_button(ui, palette, "CHECK GITHUB", ButtonTone::Focus).clicked() {
                            state.updater.in_flight = true;
                            state.updater.last_error = None;
                            bridge.check_for_updates(token.clone(), branch.clone());
                        }
                        if term_button(ui, palette, "FETCH & BUILD FROM GITHUB", ButtonTone::Cta)
                            .clicked()
                        {
                            let repo_dir = if !state.settings.source_repo_dir.trim().is_empty() {
                                std::path::PathBuf::from(state.settings.source_repo_dir.trim())
                            } else {
                                state.config.workspace_dir.join("src").join("deming")
                            };
                            state.updater.in_flight = true;
                            state.updater.last_error = None;
                            state.updater.progress_lines.clear();
                            bridge.fetch_and_build_update(repo_dir, branch.clone(), token.clone());
                        }
                        if let Some(check) = state.updater.last_check.clone() {
                            if check.asset_download_url.is_some()
                                && term_button(ui, palette, "INSTALL RELEASE", ButtonTone::Ok)
                                    .clicked()
                            {
                                state.updater.in_flight = true;
                                state.updater.last_error = None;
                                state.updater.progress_lines.clear();
                                bridge.install_release_update(check, token.clone());
                            }
                        }
                    }
                    if state.updater.last_installed.is_some()
                        && term_button(ui, palette, "RELAUNCH DEMING", ButtonTone::Ok).clicked()
                    {
                        if let Err(e) = deming_fetch::spawn_updated_relaunch() {
                            state.updater.last_error = Some(e.to_string());
                        } else {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                });

                if let Some(ref check) = state.updater.last_check {
                    ui.add_space(6.0);
                    let rel_txt = check
                        .latest_release_version
                        .as_deref()
                        .unwrap_or("none published");
                    let commit_txt = check
                        .latest_commit_sha
                        .as_deref()
                        .unwrap_or("unknown");
                    let msg_txt = check.latest_commit_message.as_deref().unwrap_or("");
                    ui.label(
                        RichText::new(format!(
                            "Latest Release: {rel_txt} | Branch '{}': {commit_txt} ({msg_txt})",
                            check.branch
                        ))
                        .size(11.5)
                        .color(palette.mr),
                    );
                }

                if let Some(ref installed) = state.updater.last_installed {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "Installed {} ({}) — {} binary/binaries swapped. Click RELAUNCH DEMING.",
                            installed.new_version,
                            installed.mode,
                            installed.updated_binaries.len()
                        ))
                        .size(11.5)
                        .color(palette.mr),
                    );
                }

                if let Some(ref err) = state.updater.last_error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(err).size(11.5).color(palette.danger));
                }

                if !state.updater.progress_lines.is_empty() {
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(palette.bg)
                        .stroke(Stroke::new(1.0_f32, palette.border))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ScrollArea::vertical()
                                .id_salt("updater_log_scroll")
                                .max_height(110.0)
                                .stick_to_bottom(true)
                                .show(ui, |ui| {
                                    for line in &state.updater.progress_lines {
                                        ui.label(
                                            RichText::new(line)
                                                .monospace()
                                                .size(11.0)
                                                .color(palette.ink_dim),
                                        );
                                    }
                                });
                        });
                }
            });

            ui.add_space(10.0);

            // 3. Workspace & Resource Limits
            themed_card_frame(palette).show(ui, |ui| {
                section_header(ui, palette, "WORKSPACE, LIMITS & RETENTION");
                ui.label(
                    RichText::new(format!("Config file: {}", state.config_path.display()))
                        .size(11.0)
                        .color(palette.ink_muted),
                );
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.label("Workspace Directory:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.settings.workspace_dir)
                            .desired_width(360.0),
                    );
                    if term_button(ui, palette, "BROWSE", ButtonTone::Secondary).clicked() {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            state.settings.workspace_dir = folder.to_string_lossy().to_string();
                        }
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Manhattan Engine Bin:");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.settings.manhattan_engine_path)
                            .desired_width(360.0)
                            .hint_text("Optional path to manhattan-engine.exe (or MANHATTAN_ENGINE)"),
                    );
                    if term_button(ui, palette, "PICK BIN", ButtonTone::Secondary).clicked() {
                        if let Some(file) = rfd::FileDialog::new().pick_file() {
                            state.settings.manhattan_engine_path =
                                file.to_string_lossy().to_string();
                        }
                    }
                });

                ui.add_space(8.0);

                egui::Grid::new("settings_limits_grid")
                    .num_columns(2)
                    .spacing([18.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Max Total RAM Budget (MiB):");
                        ui.add(
                            egui::DragValue::new(&mut state.settings.max_total_ram_mb)
                                .range(512..=524_288)
                                .speed(256),
                        );
                        ui.end_row();

                        ui.label("Max Concurrent Instances:");
                        ui.add(
                            egui::DragValue::new(&mut state.settings.max_concurrent_instances)
                                .range(1..=64),
                        );
                        ui.end_row();

                        ui.label("Default Instance RAM (MiB):");
                        ui.add(
                            egui::DragValue::new(&mut state.settings.default_instance_ram_mb)
                                .range(256..=65_536)
                                .speed(128),
                        );
                        ui.end_row();

                        ui.label("Default CPU Cores per Instance:");
                        ui.add(
                            egui::DragValue::new(
                                &mut state.settings.default_cpu_cores_per_instance,
                            )
                            .range(1..=128),
                        );
                        ui.end_row();

                        ui.label("JVM Process Priority:");
                        egui::ComboBox::from_id_salt("settings_priority")
                            .selected_text(priority_label(state.settings.process_priority))
                            .show_ui(ui, |ui| {
                                for p in [
                                    ProcessPriority::BelowNormal,
                                    ProcessPriority::Normal,
                                    ProcessPriority::AboveNormal,
                                    ProcessPriority::High,
                                ] {
                                    ui.selectable_value(
                                        &mut state.settings.process_priority,
                                        p,
                                        priority_label(p),
                                    );
                                }
                            });
                        ui.end_row();

                        ui.label("Max Retained Runs:");
                        ui.add(egui::DragValue::new(&mut state.settings.max_runs).range(1..=10000));
                        ui.end_row();

                        ui.label("Compress to .zip After Runs:");
                        ui.add(
                            egui::DragValue::new(&mut state.settings.compress_after_runs)
                                .range(0..=10000),
                        );
                        ui.end_row();

                        ui.label("Auto-Prune After Each Run:");
                        ui.checkbox(&mut state.settings.auto_prune, "Enabled");
                        ui.end_row();

                        ui.label("CurseForge API Key:");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut state.settings.curseforge_api_key)
                                    .password(!state.settings.show_cf_api_key)
                                    .desired_width(260.0)
                                    .hint_text("Optional ($2a$10$...)"),
                            );
                            ui.checkbox(&mut state.settings.show_cf_api_key, "Show");
                        });
                        ui.end_row();
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if term_button(ui, palette, "SAVE SETTINGS", ButtonTone::Ok).clicked() {
                        match state.settings.to_config() {
                            Ok(new_cfg) => {
                                if let Err(e) = new_cfg.save(&state.config_path) {
                                    state.toast = Some(StatusToast {
                                        is_error: true,
                                        text: format!("Failed to save config: {e}"),
                                        created_at: Utc::now(),
                                    });
                                } else {
                                    let ws_changed =
                                        new_cfg.workspace_dir != state.config.workspace_dir;
                                    state.config = new_cfg;
                                    if ws_changed {
                                        bridge.start_ipc_server(state.config.workspace_dir.clone());
                                        crate::views::accounts::refresh_accounts(state);
                                        crate::views::history::refresh_runs(state);
                                    }
                                    state.toast = Some(StatusToast {
                                        is_error: false,
                                        text: format!(
                                            "Saved settings to {}",
                                            state.config_path.display()
                                        ),
                                        created_at: Utc::now(),
                                    });
                                }
                            }
                            Err(err) => {
                                state.toast = Some(StatusToast {
                                    is_error: true,
                                    text: err,
                                    created_at: Utc::now(),
                                });
                            }
                        }
                    }

                    if term_button(ui, palette, "RESET DEFAULTS", ButtonTone::Subtle).clicked() {
                        state.settings = SettingsDraft::from_config(&DemingConfig::default());
                    }
                });
            });
        });
}

fn priority_label(p: ProcessPriority) -> &'static str {
    match p {
        ProcessPriority::BelowNormal => "Below Normal",
        ProcessPriority::Normal => "Normal",
        ProcessPriority::AboveNormal => "Above Normal",
        ProcessPriority::High => "High",
    }
}
