//! Manhattan Rust Bots (Engines) editor panel inside the Test Builder.

use deming_core::{EngineMode, ModLoader};
use egui::RichText;

use crate::preset::{CompletionRuleDraft, CompletionRuleKind, EngineDraft, ModEntryDraft};
use crate::state::UiState;
use crate::theme::{
    card_frame, danger_button, primary_button, status_badge, sub_card_frame, ACCENT_EMERALD,
    INFO_BLUE, TEXT_MUTED, TEXT_PRIMARY,
};

pub(super) fn render_engines_section(ui: &mut egui::Ui, state: &mut UiState) {
    card_frame().show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "Manhattan Rust Bots (Engines: {})",
                    state.builder.engines.len()
                ))
                .size(16.0)
                .strong()
                .color(ACCENT_EMERALD),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(primary_button("+ Add Bot Group")).clicked() {
                    let next_idx = state.builder.engines.len() + 1;
                    state
                        .builder
                        .engines
                        .push(EngineDraft::new_with_index(next_idx));
                }
                if ui.button("Preset: Clear Worker (4)").clicked() {
                    apply_manhattan_preset(state, EngineMode::Worker, Some("rust_clear_4"));
                }
                if ui.button("Preset: Fleet Probe (2)").clicked() {
                    apply_manhattan_preset(state, EngineMode::FleetProbe, None);
                }
                if ui.button("Preset: Join Probe (2)").clicked() {
                    apply_manhattan_preset(state, EngineMode::JoinProbe, None);
                }
            });
        });

        if state.builder.engines.is_empty() {
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "No Manhattan Rust bot groups configured. Add a bot group or pick a quick preset for 26.3 loopback testing.",
                )
                .size(12.0)
                .color(TEXT_MUTED),
            );
            return;
        }

        ui.add_space(6.0);
        let mut remove_idx: Option<usize> = None;
        for (idx, eng) in state.builder.engines.iter_mut().enumerate() {
            sub_card_frame().show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Engine ID:").strong().color(TEXT_PRIMARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut eng.id)
                            .desired_width(120.0)
                            .hint_text("engine_a"),
                    );

                    ui.label(RichText::new("Mode:").color(TEXT_MUTED));
                    egui::ComboBox::from_id_salt(format!("engine_mode_{idx}"))
                        .selected_text(eng.mode.label())
                        .show_ui(ui, |ui| {
                            for m in EngineMode::ALL {
                                if ui.selectable_label(eng.mode == m, m.label()).clicked() {
                                    eng.mode = m;
                                    eng.require_fleet = !matches!(m, EngineMode::JoinProbe);
                                    eng.require_lease = matches!(m, EngineMode::LeaseProbe);
                                }
                            }
                        });

                    status_badge(ui, eng.mode.as_cli_arg(), INFO_BLUE);

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(danger_button("Remove")).clicked() {
                            remove_idx = Some(idx);
                        }
                    });
                });

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Workers:").color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut eng.workers_text)
                            .desired_width(240.0)
                            .hint_text("Rust01, Rust02"),
                    );

                    ui.checkbox(&mut eng.require_fleet, "Fleet v5");
                    ui.checkbox(&mut eng.require_lease, "Lease Check");
                    ui.checkbox(&mut eng.use_custom_ram, "RAM (MiB):");
                    if eng.use_custom_ram {
                        ui.add(egui::DragValue::new(&mut eng.ram_mb).range(64..=16384));
                    }
                    ui.checkbox(&mut eng.use_worker_timeout, "Worker Timeout (s):");
                    if eng.use_worker_timeout {
                        ui.add(
                            egui::DragValue::new(&mut eng.worker_timeout_secs).range(10..=86400),
                        );
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Binary Override:").color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut eng.binary_path)
                            .desired_width(320.0)
                            .hint_text("Uses Config / MANHATTAN_ENGINE when blank"),
                    );
                    if ui.button("Browse").clicked() {
                        if let Some(file) = rfd::FileDialog::new().pick_file() {
                            eng.binary_path = file.to_string_lossy().to_string();
                        }
                    }
                });
            });
            ui.add_space(6.0);
        }

        if let Some(idx) = remove_idx {
            state.builder.engines.remove(idx);
        }
    });
}

fn apply_manhattan_preset(state: &mut UiState, mode: EngineMode, scenario: Option<&str>) {
    state.builder.instances.clear();
    state.builder.fail_fast = true;
    state.builder.timeout_secs = match mode {
        EngineMode::Worker => 420,
        _ => 120,
    };
    state.builder.job_name = match scenario {
        Some(sc) => sc.replace('_', "-"),
        None => format!("manhattan-{}", mode.as_cli_arg()),
    };

    if matches!(mode, EngineMode::Worker) {
        state.builder.engines = vec![
            EngineDraft {
                id: "engine_a".into(),
                mode,
                workers_text: "Rust01, Rust02".into(),
                require_fleet: true,
                require_lease: false,
                binary_path: String::new(),
                use_custom_ram: false,
                ram_mb: 256,
                worker_timeout_secs: 420,
                use_worker_timeout: false,
                kept: None,
            },
            EngineDraft {
                id: "engine_b".into(),
                mode,
                workers_text: "Rust03, Rust04".into(),
                require_fleet: true,
                require_lease: false,
                binary_path: String::new(),
                use_custom_ram: false,
                ram_mb: 256,
                worker_timeout_secs: 420,
                use_worker_timeout: false,
                kept: None,
            },
        ];
    } else {
        state.builder.engines = vec![EngineDraft {
            id: "engine_a".into(),
            mode,
            workers_text: "Rust01, Rust02".into(),
            require_fleet: !matches!(mode, EngineMode::JoinProbe),
            require_lease: matches!(mode, EngineMode::LeaseProbe),
            binary_path: String::new(),
            use_custom_ram: false,
            ram_mb: 256,
            worker_timeout_secs: 120,
            use_worker_timeout: false,
            kept: None,
        }];
    }

    let is_join = matches!(mode, EngineMode::JoinProbe);
    let mut props = vec![
        "server-ip=127.0.0.1".to_string(),
        "level-type=minecraft:flat".to_string(),
        "view-distance=4".to_string(),
        "simulation-distance=4".to_string(),
        "enforce-secure-profile=false".to_string(),
        "pause-when-empty-seconds=0".to_string(),
        "difficulty=peaceful".to_string(),
        "white-list=false".to_string(),
        "enforce-whitelist=false".to_string(),
    ];
    if let Some(sc) = scenario {
        props.push(format!("manhattan-fleet-bench={sc}"));
    }

    state.builder.server.enabled = true;
    state.builder.server.mc_version = "26.3".to_string();
    state.builder.server.loader = if is_join {
        ModLoader::Vanilla
    } else {
        ModLoader::Fabric
    };
    state.builder.server.loader_version = if is_join {
        String::new()
    } else {
        "0.20.1".to_string()
    };
    state.builder.server.online_mode = false;
    state.builder.server.auto_port = true;
    state.builder.server.auto_connect_clients = true;
    state.builder.server.ready_pattern = r"Done \(".to_string();
    state.builder.server.use_custom_ram = true;
    state.builder.server.ram_mb = 2048;
    state.builder.server.properties_text = props.join("\n");
    state.builder.server.mods = if is_join {
        Vec::new()
    } else {
        vec![ModEntryDraft::modrinth("fabric-api", None)]
    };
    state.builder.server.test_rule = scenario.map(|sc| CompletionRuleDraft {
        kind: CompletionRuleKind::LogPattern,
        success_regex: format!("FLEET_BENCH_RESULT scenario={sc} pass=true"),
        failure_regex: format!("FLEET_BENCH_RESULT scenario={sc} pass=false"),
        ..Default::default()
    });
}
