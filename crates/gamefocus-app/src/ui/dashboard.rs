use std::cmp::Ordering;

use egui::{Align, Button, Layout, RichText, Rounding, ScrollArea, Stroke, Ui};
use egui_extras::{Column, TableBuilder};
use gamefocus_core::models::{BackgroundProcessInfo, GameProfileMode, ThrottledProcessInfo};
use gamefocus_core::native::win32::format_priority_name;

use crate::theme::AppPalette;
use crate::ui::app::GameFocusApp;
use crate::ui::{
    card_frame, draw_kpi_card, filter_chip, paint_dot, primary_button, secondary_button,
    small_action_button, styled_text_edit, DashboardSortMode, DashboardTableMode,
};

pub fn render_dashboard(app: &mut GameFocusApp, ui: &mut Ui, palette: &AppPalette) {
    let snap = app.snapshot.clone();
    let active_games_count = snap.active_games.len();
    let throttled_count = snap.throttled_processes.len();
    let throttled_ram: f64 = snap
        .throttled_processes
        .iter()
        .map(|p| p.working_set_mb)
        .sum();
    let enabled_games = app.enabled_games_count();

    let (status_badge, status_color) = status_badge_and_color(&snap, palette);
    let status_detail = build_status_detail(&snap, enabled_games);

    // 1. Status Banner
    card_frame(palette, 16.0, 14.0).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_max_width((ui.available_width() - 360.0).max(200.0));
                ui.horizontal(|ui| {
                    paint_dot(ui, 5.0, status_color);
                    ui.label(
                        RichText::new(&status_badge)
                            .size(17.0)
                            .strong()
                            .color(palette.text_strong),
                    );
                });
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(&status_detail)
                            .size(13.0)
                            .color(palette.text_secondary),
                    )
                    .wrap(),
                );
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let pause_text = if snap.is_monitoring_enabled {
                    "Пауза"
                } else {
                    "Возобновить"
                };
                if ui.add(secondary_button(palette, pause_text)).clicked() {
                    app.toggle_monitoring();
                }

                let temp_text = if let Some(rem) = snap.temporary_pause_remaining_seconds {
                    format!("Возобновить ({}:{:02})", rem / 60, rem % 60)
                } else {
                    "Пауза 5 мин".to_string()
                };
                if ui.add(secondary_button(palette, &temp_text)).clicked() {
                    app.toggle_temporary_pause();
                }

                let force_text = if snap.is_forced_game_mode {
                    "Выключить ручной"
                } else {
                    "Включить вручную"
                };
                if ui.add(primary_button(palette, force_text)).clicked() {
                    app.toggle_force_mode();
                }
            });
        });
    });

    // 2. Suggested Fullscreen Game Banner
    if let Some(ref sug) = snap.suggested_game {
        ui.add_space(10.0);
        card_frame(palette, 14.0, 10.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                let txt = format!(
                    "Обнаружена полноэкранная программа: {} ({}.exe)",
                    sug.display_name, sug.process_name
                );
                ui.label(
                    RichText::new(txt)
                        .strong()
                        .color(palette.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(secondary_button(palette, "Игнорировать")).clicked() {
                        app.dismiss_suggested_game();
                    }
                    if ui.add(primary_button(palette, "Добавить в игры")).clicked() {
                        app.accept_suggested_game();
                    }
                });
            });
        });
    }

    // 3. Detected Game Processes Strip
    if !snap.active_games.is_empty() || !snap.hidden_game_processes.is_empty() {
        ui.add_space(10.0);
        card_frame(palette, 14.0, 10.0).show(ui, |ui| {
            ui.label(
                RichText::new("Процессы отслеживаемых игр")
                    .size(13.5)
                    .strong()
                    .color(palette.text_strong),
            );
            ui.add_space(6.0);

            for g in snap
                .active_games
                .iter()
                .map(|g| (g.pid, g.name.as_str(), g.working_set_mb, "активна"))
                .chain(
                    snap.hidden_game_processes
                        .iter()
                        .map(|h| (h.pid, h.name.as_str(), h.working_set_mb, "висит в фоне без окна")),
                )
            {
                let (pid, name, ram_mb, tag) = g;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(name).strong().color(palette.text_primary));
                    ui.label(
                        RichText::new(format!("(PID {}) — {}", pid, tag))
                            .color(palette.text_secondary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(small_action_button(palette, "Завершить процесс"))
                            .clicked()
                        {
                            app.pending_kill_game = Some((pid, name.to_string()));
                        }
                        ui.label(
                            RichText::new(format!("{:.1} МБ", ram_mb))
                                .color(palette.text_secondary),
                        );
                    });
                });
            }
        });
    }

    ui.add_space(12.0);

    // 4. KPI Strip
    let avail_w = ui.available_width();
    let card_w = ((avail_w - 30.0) / 4.0).floor().max(110.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        draw_kpi_card(
            ui,
            palette,
            "Ограничено сейчас",
            &throttled_count.to_string(),
            card_w,
        );
        draw_kpi_card(
            ui,
            palette,
            "RAM ограниченных",
            &format!("{:.0} МБ", throttled_ram.round()),
            card_w,
        );
        draw_kpi_card(
            ui,
            palette,
            "Память ПК",
            &format!("{}%", snap.system_memory_load_percent),
            card_w,
        );
        draw_kpi_card(
            ui,
            palette,
            "Игр отслеживается",
            &enabled_games.to_string(),
            card_w,
        );
    });

    ui.add_space(12.0);

    // 5. Processes Card + Activity Log at bottom
    let log_height = 136.0;
    let table_card_height = (ui.available_height() - log_height - 14.0).max(195.0);

    card_frame(palette, 14.0, 14.0).show(ui, |ui| {
        ui.set_min_height(table_card_height - 28.0);
        ui.set_max_height(table_card_height - 28.0);

        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Процессы")
                    .size(14.5)
                    .strong()
                    .color(palette.text_strong),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // RAM Sort Toggle Button
                let ram_active = matches!(
                    app.dashboard_sort_mode,
                    DashboardSortMode::RamDesc | DashboardSortMode::RamAsc
                );
                let ram_label = match app.dashboard_sort_mode {
                    DashboardSortMode::RamDesc => "RAM ↓",
                    DashboardSortMode::RamAsc => "RAM ↑",
                    _ => "По RAM",
                };
                let ram_btn = Button::new(
                    RichText::new(ram_label)
                        .size(12.5)
                        .color(if ram_active {
                            palette.accent
                        } else {
                            palette.text_primary
                        }),
                )
                .fill(palette.bg_control)
                .stroke(Stroke::new(
                    1.0_f32,
                    if ram_active {
                        palette.accent
                    } else {
                        palette.border_subtle
                    },
                ))
                .rounding(Rounding::same(5.0))
                .min_size(egui::vec2(0.0, 26.0));
                if ui
                    .add(ram_btn)
                    .on_hover_text("Сортировать список процессов по использованию RAM")
                    .clicked()
                {
                    app.cycle_ram_sort();
                }

                ui.add_space(4.0);

                let all_lbl = format!("Все фоновые ({})", snap.background_processes.len());
                if filter_chip(
                    ui,
                    palette,
                    app.dashboard_table_mode == DashboardTableMode::All,
                    &all_lbl,
                ) {
                    app.dashboard_table_mode = DashboardTableMode::All;
                }

                let thr_lbl = format!("Ограниченные ({})", throttled_count);
                if filter_chip(
                    ui,
                    palette,
                    app.dashboard_table_mode == DashboardTableMode::Throttled,
                    &thr_lbl,
                ) {
                    app.dashboard_table_mode = DashboardTableMode::Throttled;
                }
            });
        });

        ui.add_space(8.0);

        match app.dashboard_table_mode {
            DashboardTableMode::Throttled => {
                if snap.throttled_processes.is_empty() {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new(
                                "Сейчас ограниченных процессов нет. Запустите игру, нажмите «Включить вручную» или переключитесь на «Все фоновые».",
                            )
                            .color(palette.text_secondary),
                        );
                    });
                } else {
                    render_throttled_table(app, ui, palette, &snap.throttled_processes);
                }
            }
            DashboardTableMode::All => {
                render_background_table(app, ui, palette, &snap.background_processes);
            }
        }
    });

    ui.add_space(10.0);

    // 6. Activity Log
    card_frame(palette, 14.0, 10.0).show(ui, |ui| {
        ui.set_min_height(log_height - 20.0);
        ui.set_max_height(log_height - 20.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Журнал событий")
                    .size(14.5)
                    .strong()
                    .color(palette.text_strong),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !app.log_search_text.is_empty()
                    && ui.add(small_action_button(palette, "×")).clicked()
                {
                    app.log_search_text.clear();
                }
                ui.add_sized(
                    [210.0, 24.0],
                    styled_text_edit(&mut app.log_search_text, "Поиск по журналу..."),
                );
            });
        });
        ui.add_space(4.0);
        let log_query = app.log_search_text.trim().to_lowercase();
        ScrollArea::vertical()
            .id_salt("dashboard_logs_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for entry in snap
                    .recent_logs
                    .iter()
                    .filter(|e| log_query.is_empty() || e.message.to_lowercase().contains(&log_query))
                    .take(60)
                {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(entry.timestamp.format("%H:%M:%S").to_string())
                                .monospace()
                                .size(12.0)
                                .color(palette.text_secondary),
                        );
                        ui.label(
                            RichText::new(&entry.message)
                                .size(12.5)
                                .color(palette.text_primary),
                        );
                    });
                }
            });
    });

    let _ = active_games_count;
}

fn render_throttled_table(
    app: &mut GameFocusApp,
    ui: &mut Ui,
    palette: &AppPalette,
    raw: &[ThrottledProcessInfo],
) {
    let mut rows: Vec<&ThrottledProcessInfo> = raw.iter().collect();
    sort_throttled_rows(&mut rows, app.dashboard_sort_mode);

    let mut whitelist_target: Option<String> = None;
    let mut exempt_target: Option<u32> = None;
    let sort_mode = app.dashboard_sort_mode;

    TableBuilder::new(ui)
        .id_salt("throttled_grid")
        .striped(true)
        .resizable(false)
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::remainder().at_least(100.0).clip(true))
        .column(Column::exact(54.0).clip(true))
        .column(Column::exact(54.0).clip(true))
        .column(Column::initial(105.0).at_least(85.0).clip(true))
        .column(Column::initial(105.0).at_least(85.0).clip(true))
        .column(Column::exact(72.0).clip(true))
        .column(Column::exact(140.0).clip(true))
        .header(28.0, |mut header| {
            header.col(|ui| {
                if sortable_header(ui, palette, "Процесс", sort_mode, DashboardSortMode::NameAsc, DashboardSortMode::NameDesc) {
                    app.toggle_column_sort("ProcessName");
                }
            });
            header.col(|ui| {
                if sortable_header(ui, palette, "PID", sort_mode, DashboardSortMode::PidAsc, DashboardSortMode::PidDesc) {
                    app.toggle_column_sort("Pid");
                }
            });
            header.col(|ui| {
                if sortable_header(ui, palette, "CPU", sort_mode, DashboardSortMode::CpuDesc, DashboardSortMode::CpuAsc) {
                    app.toggle_column_sort("CpuPercent");
                }
            });
            header.col(|ui| {
                ui.label(RichText::new("Приоритет").strong().size(12.5).color(palette.text_secondary));
            });
            header.col(|ui| {
                ui.label(RichText::new("Режим").strong().size(12.5).color(palette.text_secondary));
            });
            header.col(|ui| {
                if sortable_header(ui, palette, "RAM", sort_mode, DashboardSortMode::RamDesc, DashboardSortMode::RamAsc) {
                    app.toggle_column_sort("WorkingSetMb");
                }
            });
            header.col(|ui| {
                ui.label(RichText::new("Действие").strong().size(12.5).color(palette.text_secondary));
            });
        })
        .body(|mut body| {
            for proc_info in rows {
                let mut tags = Vec::new();
                if proc_info.is_suspended {
                    tags.push("Заморожен");
                } else {
                    if proc_info.eco_qos_enabled {
                        tags.push("EcoQoS");
                    }
                    if proc_info.io_priority_lowered {
                        tags.push("I/O");
                    }
                    if proc_info.affinity_restricted {
                        tags.push("Ядра");
                    }
                }
                if proc_info.memory_priority_lowered {
                    tags.push("RAM");
                }
                if proc_info.is_pro_balance {
                    tags.push("ProBalance");
                }
                if proc_info.reason_tag == "Session 0" {
                    tags.push("Session 0");
                }
                let badge = if tags.is_empty() {
                    "—".to_string()
                } else {
                    tags.join(" · ")
                };
                let state_text = if proc_info.is_suspended {
                    "Приостановлен".to_string()
                } else {
                    format_priority_name(proc_info.applied_priority_class)
                };

                body.row(32.0, |mut row| {
                    row.col(|ui| {
                        ui.add(egui::Label::new(format!("{}.exe", proc_info.process_name)).truncate());
                    });
                    row.col(|ui| {
                        ui.label(proc_info.pid.to_string());
                    });
                    row.col(|ui| {
                        ui.label(format!("{:.1}%", proc_info.cpu_percent));
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(state_text).truncate());
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(badge).truncate());
                    });
                    row.col(|ui| {
                        ui.label(format!("{:.1} МБ", proc_info.working_set_mb));
                    });
                    row.col(|ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if ui
                                .add(small_action_button(palette, "Снять"))
                                .on_hover_text("Снять ограничение только до конца текущей игровой сессии")
                                .clicked()
                            {
                                exempt_target = Some(proc_info.pid);
                            }
                            if ui
                                .add(small_action_button(palette, "В БС"))
                                .on_hover_text("Добавить процесс в постоянный белый список")
                                .clicked()
                            {
                                whitelist_target = Some(proc_info.process_name.clone());
                            }
                        });
                    });
                });
            }
        });

    if let Some(pid) = exempt_target {
        app.exempt_process_for_session(pid);
    }
    if let Some(name) = whitelist_target {
        app.whitelist_process_by_name(&name);
    }
}

fn render_background_table(
    app: &mut GameFocusApp,
    ui: &mut Ui,
    palette: &AppPalette,
    raw: &[BackgroundProcessInfo],
) {
    let mut rows: Vec<&BackgroundProcessInfo> = raw.iter().collect();
    sort_background_rows(&mut rows, app.dashboard_sort_mode);

    let mut toggle_target: Option<BackgroundProcessInfo> = None;
    let sort_mode = app.dashboard_sort_mode;

    TableBuilder::new(ui)
        .id_salt("all_background_grid")
        .striped(true)
        .resizable(false)
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::remainder().at_least(120.0).clip(true))
        .column(Column::exact(60.0).clip(true))
        .column(Column::exact(62.0).clip(true))
        .column(Column::initial(125.0).at_least(95.0).clip(true))
        .column(Column::exact(80.0).clip(true))
        .column(Column::exact(126.0).clip(true))
        .header(28.0, |mut header| {
            header.col(|ui| {
                if sortable_header(ui, palette, "Процесс", sort_mode, DashboardSortMode::NameAsc, DashboardSortMode::NameDesc) {
                    app.toggle_column_sort("ProcessName");
                }
            });
            header.col(|ui| {
                if sortable_header(ui, palette, "PID", sort_mode, DashboardSortMode::PidAsc, DashboardSortMode::PidDesc) {
                    app.toggle_column_sort("Pid");
                }
            });
            header.col(|ui| {
                if sortable_header(ui, palette, "CPU", sort_mode, DashboardSortMode::CpuDesc, DashboardSortMode::CpuAsc) {
                    app.toggle_column_sort("CpuPercent");
                }
            });
            header.col(|ui| {
                ui.label(RichText::new("Статус").strong().size(12.5).color(palette.text_secondary));
            });
            header.col(|ui| {
                if sortable_header(ui, palette, "RAM", sort_mode, DashboardSortMode::RamDesc, DashboardSortMode::RamAsc) {
                    app.toggle_column_sort("WorkingSetMb");
                }
            });
            header.col(|ui| {
                ui.label(RichText::new("Действие").strong().size(12.5).color(palette.text_secondary));
            });
        })
        .body(|mut body| {
            for bg in rows {
                let btn_text = if bg.is_whitelisted {
                    "Убрать из БС"
                } else {
                    "В белый список"
                };
                body.row(32.0, |mut row| {
                    row.col(|ui| {
                        ui.add(egui::Label::new(format!("{}.exe", bg.process_name)).truncate());
                    });
                    row.col(|ui| {
                        ui.label(bg.pid.to_string());
                    });
                    row.col(|ui| {
                        ui.label(format!("{:.1}%", bg.cpu_percent));
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(&bg.status_text).truncate());
                    });
                    row.col(|ui| {
                        ui.label(format!("{:.1} МБ", bg.working_set_mb));
                    });
                    row.col(|ui| {
                        if ui.add(small_action_button(palette, btn_text)).clicked() {
                            toggle_target = Some(bg.clone());
                        }
                    });
                });
            }
        });

    if let Some(bg) = toggle_target {
        app.toggle_whitelist_for_background(&bg);
    }
}

fn sortable_header(
    ui: &mut Ui,
    palette: &AppPalette,
    title: &str,
    current: DashboardSortMode,
    primary_dir: DashboardSortMode,
    secondary_dir: DashboardSortMode,
) -> bool {
    let suffix = if current == primary_dir {
        if matches!(primary_dir, DashboardSortMode::RamDesc | DashboardSortMode::CpuDesc) {
            " ↓"
        } else {
            " ↑"
        }
    } else if current == secondary_dir {
        if matches!(secondary_dir, DashboardSortMode::RamAsc | DashboardSortMode::CpuAsc) {
            " ↑"
        } else {
            " ↓"
        }
    } else {
        ""
    };
    let is_active = current == primary_dir || current == secondary_dir;
    let text = format!("{}{}", title, suffix);
    let resp = ui.add(
        Button::new(
            RichText::new(text)
                .strong()
                .size(12.5)
                .color(if is_active {
                    palette.accent
                } else {
                    palette.text_secondary
                }),
        )
        .frame(false),
    );
    resp.clicked()
}

fn sort_throttled_rows(rows: &mut Vec<&ThrottledProcessInfo>, mode: DashboardSortMode) {
    match mode {
        DashboardSortMode::Default => {}
        DashboardSortMode::RamDesc => rows.sort_by(|a, b| {
            cmp_f64_desc(a.working_set_mb, b.working_set_mb)
                .then_with(|| a.process_name.to_lowercase().cmp(&b.process_name.to_lowercase()))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        DashboardSortMode::RamAsc => rows.sort_by(|a, b| {
            cmp_f64_asc(a.working_set_mb, b.working_set_mb)
                .then_with(|| a.process_name.to_lowercase().cmp(&b.process_name.to_lowercase()))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        DashboardSortMode::CpuDesc => rows.sort_by(|a, b| {
            cmp_f64_desc(a.cpu_percent, b.cpu_percent)
                .then_with(|| cmp_f64_desc(a.working_set_mb, b.working_set_mb))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        DashboardSortMode::CpuAsc => rows.sort_by(|a, b| {
            cmp_f64_asc(a.cpu_percent, b.cpu_percent)
                .then_with(|| cmp_f64_asc(a.working_set_mb, b.working_set_mb))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        DashboardSortMode::NameAsc => rows.sort_by(|a, b| {
            a.process_name
                .to_lowercase()
                .cmp(&b.process_name.to_lowercase())
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        DashboardSortMode::NameDesc => rows.sort_by(|a, b| {
            b.process_name
                .to_lowercase()
                .cmp(&a.process_name.to_lowercase())
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        DashboardSortMode::PidAsc => rows.sort_by(|a, b| a.pid.cmp(&b.pid)),
        DashboardSortMode::PidDesc => rows.sort_by(|a, b| b.pid.cmp(&a.pid)),
    }
}

fn sort_background_rows(rows: &mut Vec<&BackgroundProcessInfo>, mode: DashboardSortMode) {
    match mode {
        DashboardSortMode::Default => {}
        DashboardSortMode::RamDesc => rows.sort_by(|a, b| {
            cmp_f64_desc(a.working_set_mb, b.working_set_mb)
                .then_with(|| a.process_name.to_lowercase().cmp(&b.process_name.to_lowercase()))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        DashboardSortMode::RamAsc => rows.sort_by(|a, b| {
            cmp_f64_asc(a.working_set_mb, b.working_set_mb)
                .then_with(|| a.process_name.to_lowercase().cmp(&b.process_name.to_lowercase()))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        DashboardSortMode::CpuDesc => rows.sort_by(|a, b| {
            cmp_f64_desc(a.cpu_percent, b.cpu_percent)
                .then_with(|| cmp_f64_desc(a.working_set_mb, b.working_set_mb))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        DashboardSortMode::CpuAsc => rows.sort_by(|a, b| {
            cmp_f64_asc(a.cpu_percent, b.cpu_percent)
                .then_with(|| cmp_f64_asc(a.working_set_mb, b.working_set_mb))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        DashboardSortMode::NameAsc => rows.sort_by(|a, b| {
            a.process_name
                .to_lowercase()
                .cmp(&b.process_name.to_lowercase())
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        DashboardSortMode::NameDesc => rows.sort_by(|a, b| {
            b.process_name
                .to_lowercase()
                .cmp(&a.process_name.to_lowercase())
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        DashboardSortMode::PidAsc => rows.sort_by(|a, b| a.pid.cmp(&b.pid)),
        DashboardSortMode::PidDesc => rows.sort_by(|a, b| b.pid.cmp(&a.pid)),
    }
}

fn cmp_f64_desc(a: f64, b: f64) -> Ordering {
    b.partial_cmp(&a).unwrap_or(Ordering::Equal)
}

fn cmp_f64_asc(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or(Ordering::Equal)
}

pub fn status_badge_and_color(
    snap: &gamefocus_core::models::MonitorSnapshot,
    palette: &AppPalette,
) -> (String, egui::Color32) {
    if snap.temporary_pause_remaining_seconds.is_some() {
        return ("Временная пауза".to_string(), palette.status_warning);
    }
    if !snap.is_monitoring_enabled {
        return ("Мониторинг на паузе".to_string(), palette.status_paused);
    }
    if snap.is_game_mode_active {
        if let Some(sec) = snap.restore_countdown_seconds {
            return (format!("Восстановление через {} с", sec), palette.status_warning);
        }
        return ("Игровой режим активен".to_string(), palette.status_active);
    }
    ("Ожидание игры".to_string(), palette.status_idle)
}

fn build_status_detail(
    snap: &gamefocus_core::models::MonitorSnapshot,
    enabled_games: usize,
) -> String {
    if let Some(rem) = snap.temporary_pause_remaining_seconds {
        return format!(
            "Все ограничения временно сняты. Мониторинг вернётся через {}:{:02}.",
            rem / 60,
            rem % 60
        );
    }
    if !snap.is_monitoring_enabled {
        return "Фоновые процессы не ограничиваются и работают в обычном режиме.".to_string();
    }
    if snap.is_game_mode_active {
        let mut names = Vec::new();
        for g in &snap.active_games {
            if !names.contains(&g.name) {
                names.push(g.name.clone());
            }
        }
        let game_text = if names.is_empty() {
            "Включён вручную".to_string()
        } else {
            names.join(", ")
        };

        let mut tags = Vec::new();
        match snap.active_profile {
            GameProfileMode::Competitive => tags.push("профиль: Макс"),
            GameProfileMode::Relaxed => tags.push("профиль: Мягкий"),
            GameProfileMode::Default => {}
        }
        if snap.is_on_battery {
            tags.push("от батареи");
        }
        if snap.boosted_games_count > 0 {
            tags.push("буст игры");
        }
        if snap.is_high_timer_active {
            tags.push("таймер 0,5 мс");
        }
        if snap.is_power_plan_switched {
            tags.push("схема питания");
        }
        if snap.is_do_not_disturb_active {
            tags.push("без уведомлений");
        }
        if snap.is_windows_update_paused {
            tags.push("WU пауза");
        }
        if snap.is_defender_deferred {
            tags.push("Defender пауза");
        }
        if snap.is_network_throttled {
            tags.push("QoS сети");
        }
        if snap.is_game_dscp_active {
            tags.push("DSCP 46");
        }
        if snap.is_torrent_controlled {
            tags.push("торрент");
        }

        let extras = if tags.is_empty() {
            String::new()
        } else {
            format!(" · {}", tags.join(" · "))
        };
        return format!("Игра: {}{}", game_text, extras);
    }

    let hidden_hint = if snap.hidden_game_processes.is_empty() {
        String::new()
    } else {
        let names: Vec<&str> = snap
            .hidden_game_processes
            .iter()
            .map(|h| h.name.as_str())
            .collect();
        format!(
            " (в фоне без окна: {} — нажмите выше для завершения)",
            names.join(", ")
        )
    };
    format!(
        "Отслеживается игр: {}. При запуске любой из них фон автоматически ограничится.{}",
        enabled_games, hidden_hint
    )
}
