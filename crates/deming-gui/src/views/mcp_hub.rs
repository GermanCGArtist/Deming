//! AI / MCP Hub view: non-blocking MCP server capabilities, copyable client config, and live IPC telemetry.

use chrono::Utc;
use egui::{RichText, ScrollArea};

use crate::state::{StatusToast, UiState};
use crate::theme::{
    section_header, status_badge, term_button, themed_card_frame, ButtonTone, Palette,
};

pub fn render(ui: &mut egui::Ui, state: &mut UiState, palette: &Palette) {
    ScrollArea::vertical()
        .id_salt("mcp_hub_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            themed_card_frame(palette).show(ui, |ui| {
                ui.horizontal(|ui| {
                    section_header(ui, palette, "AI / MCP SERVER CAPABILITIES (STDIO JSON-RPC 2.0)");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        status_badge(ui, "NON-BLOCKING", palette.bot);
                        status_badge(ui, "MULTIMODAL PNG", palette.mr);
                        status_badge(ui, "SCHEMARS JSON", palette.focus);
                    });
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Deming exposes a concurrent stdio MCP server (`deming mcp`) with auto-generated JSON schemas, non-blocking bulk matrix runs, multimodal PNG screenshots, live server stdin commands, crash classification, run regression diffs, and automated mod bisection.",
                    )
                    .size(12.0)
                    .color(palette.ink_dim),
                );
                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    for (tool, col) in [
                        ("submit_test_run", palette.focus),
                        ("wait_for_run", palette.focus),
                        ("list_active_runs", palette.player),
                        ("send_server_command", palette.player),
                        ("capture_screenshot [PNG]", palette.bot),
                        ("analyze_crash_log", palette.danger),
                        ("bisect_mod_conflict", palette.danger),
                        ("compare_runs", palette.mr),
                        ("search_mods", palette.mr),
                        ("search_logs", palette.warn),
                        ("batch_update_mods", palette.cf),
                        ("resources: deming://", palette.bot),
                        ("prompts: 3", palette.bot),
                    ] {
                        status_badge(ui, tool, col);
                    }
                });
            });

            ui.add_space(10.0);

            themed_card_frame(palette).show(ui, |ui| {
                let exe_path = std::env::current_exe()
                    .map(|p| p.to_string_lossy().replace('\\', "\\\\"))
                    .unwrap_or_else(|_| "deming.exe".to_string());
                let snippet = format!(
                    "{{\n  \"mcpServers\": {{\n    \"deming\": {{\n      \"command\": \"{exe_path}\",\n      \"args\": [\"mcp\"]\n    }}\n  }}\n}}"
                );

                ui.horizontal(|ui| {
                    section_header(ui, palette, "MCP CLIENT CONFIGURATION SNIPPET");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if term_button(ui, palette, "COPY JSON", ButtonTone::Focus).clicked() {
                            ui.ctx().copy_text(snippet.clone());
                            state.toast = Some(StatusToast {
                                is_error: false,
                                text: "Copied Deming MCP JSON config to clipboard".to_string(),
                                created_at: Utc::now(),
                            });
                        }
                    });
                });
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(palette.bg)
                    .stroke(egui::Stroke::new(1.0_f32, palette.border))
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(&snippet)
                                .monospace()
                                .size(11.5)
                                .color(palette.ink_dim),
                        );
                    });
            });

            ui.add_space(10.0);

            themed_card_frame(palette).show(ui, |ui| {
                section_header(ui, palette, "LIVE IPC BUS & ACTIVE RUNS");
                ui.add_space(6.0);
                let ipc_label = match state.ipc_port {
                    Some(port) => format!("Listening on 127.0.0.1:{port} (CLI & MCP runs sync here live)"),
                    None => state
                        .ipc_error
                        .clone()
                        .unwrap_or_else(|| "IPC server starting...".to_string()),
                };
                ui.label(RichText::new(ipc_label).size(12.0).color(palette.mr));
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "Tracked runs in current session: {}",
                        state.dashboard.runs.len()
                    ))
                    .size(11.5)
                    .color(palette.ink_muted),
                );
            });
        });
}
