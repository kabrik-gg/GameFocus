use chrono::{Duration as ChronoDuration, Local};
use egui::{Align, Layout, Rect, RichText, Rounding, Sense, Ui};
use egui_extras::{Column, TableBuilder};
use gamefocus_core::models::ThrottleAction;

use crate::theme::AppPalette;
use crate::ui::app::GameFocusApp;
use crate::ui::{card_frame, draw_kpi_card, format_duration, small_action_button};

pub fn render_stats(app: &mut GameFocusApp, ui: &mut Ui, palette: &AppPalette) {
    let sessions = &app.cached_sessions;
    let total_sessions = sessions.len();
    let total_secs: i32 = sessions.iter().map(|s| s.duration_seconds).sum();
    let total_trimmed: f64 = sessions.iter().map(|s| s.total_trimmed_mb).sum::<f64>().round();
    let avg_cpu: f64 = if sessions.is_empty() {
        0.0
    } else {
        let sum: f64 = sessions.iter().map(|s| s.avg_background_cpu_percent).sum();
        ((sum / sessions.len() as f64) * 10.0).round() / 10.0
    };

    // 1. KPI Strip
    let avail_w = ui.available_width();
    let card_w = ((avail_w - 30.0) / 4.0).floor().max(110.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        draw_kpi_card(
            ui,
            palette,
            "Игровых сессий",
            &total_sessions.to_string(),
            card_w,
        );
        draw_kpi_card(
            ui,
            palette,
            "Время в играх",
            &format_duration(total_secs),
            card_w,
        );
        draw_kpi_card(
            ui,
            palette,
            "Освобождено SmartTrim",
            &format!("{:.0} МБ", total_trimmed),
            card_w,
        );
        draw_kpi_card(
            ui,
            palette,
            "Средний фон CPU",
            &format!("{:.1}%", avg_cpu),
            card_w,
        );
    });

    ui.add_space(12.0);

    // 2. 7-Day Activity Bar Chart
    card_frame(palette, 14.0, 12.0).show(ui, |ui| {
        ui.set_min_height(150.0);
        ui.label(
            RichText::new("Активность за последние 7 дней")
                .size(14.5)
                .strong()
                .color(palette.text_strong),
        );
        ui.add_space(8.0);

        let today = Local::now().date_naive();
        let mut daily_minutes = Vec::with_capacity(7);
        for offset in (0..=6).rev() {
            let day = today - ChronoDuration::days(offset);
            let mins: f64 = sessions
                .iter()
                .filter(|s| s.started_at_utc.with_timezone(&Local).date_naive() == day)
                .map(|s| (s.duration_seconds as f64) / 60.0)
                .sum();
            daily_minutes.push((day, mins));
        }
        let max_mins = daily_minutes
            .iter()
            .map(|(_, m)| *m)
            .fold(1.0f64, f64::max);

        let chart_w = ui.available_width();
        let col_w = (chart_w / 7.0).max(50.0);
        let max_bar_h = 84.0f32;

        ui.horizontal(|ui| {
            for (day, mins) in &daily_minutes {
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(col_w - 6.0, 122.0), Sense::hover());
                let ratio = (mins / max_mins) as f32;
                let bar_h = if *mins > 0.0 {
                    (ratio * max_bar_h).clamp(8.0, max_bar_h)
                } else {
                    4.0
                };
                let bar_w = 28.0f32;
                let cx = rect.center().x;
                let bar_bottom = rect.bottom() - 20.0;
                let bar_rect = Rect::from_min_max(
                    egui::pos2(cx - bar_w * 0.5, bar_bottom - bar_h),
                    egui::pos2(cx + bar_w * 0.5, bar_bottom),
                );
                ui.painter().rect_filled(
                    bar_rect,
                    Rounding {
                        nw: 4.0,
                        ne: 4.0,
                        sw: 0.0,
                        se: 0.0,
                    },
                    palette.accent,
                );

                let mins_lbl = if *mins >= 1.0 {
                    format!("{} м", mins.round() as i32)
                } else {
                    String::new()
                };
                if !mins_lbl.is_empty() {
                    ui.painter().text(
                        egui::pos2(cx, bar_rect.top() - 4.0),
                        egui::Align2::CENTER_BOTTOM,
                        mins_lbl,
                        egui::FontId::proportional(11.0),
                        palette.text_secondary,
                    );
                }

                ui.painter().text(
                    egui::pos2(cx, rect.bottom() - 2.0),
                    egui::Align2::CENTER_BOTTOM,
                    day.format("%d.%m").to_string(),
                    egui::FontId::proportional(11.5),
                    palette.text_secondary,
                );

                resp.on_hover_text(format!("{}: {} мин", day.format("%d.%m"), mins.round() as i32));
            }
        });
    });

    ui.add_space(12.0);

    // 3. Top Background Offenders Card ("Кто мешал в игре")
    let selected_session = app
        .selected_stats_session_id
        .as_deref()
        .and_then(|id| sessions.iter().find(|s| s.id == id))
        .or_else(|| {
            sessions
                .iter()
                .find(|s| !s.top_background_offenders.is_empty())
        })
        .or_else(|| sessions.first())
        .cloned();

    let mut quick_rule: Option<(String, ThrottleAction)> = None;
    card_frame(palette, 14.0, 12.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Кто мешал в игре")
                    .size(14.5)
                    .strong()
                    .color(palette.text_strong),
            );
            if let Some(ref sel) = selected_session {
                let local_dt = sel.started_at_utc.with_timezone(&Local);
                ui.label(
                    RichText::new(format!(
                        "{} ({})",
                        sel.game_name,
                        local_dt.format("%d.%m %H:%M")
                    ))
                    .size(12.5)
                    .color(palette.text_secondary),
                );
            }
        });
        ui.add_space(6.0);

        match selected_session {
            Some(ref sel) if !sel.top_background_offenders.is_empty() => {
                for off in &sel.top_background_offenders {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{}.exe", off.process_name))
                                .strong()
                                .color(palette.text_primary),
                        );
                        ui.label(
                            RichText::new(format!(
                                "пик CPU: {:.1}% · RAM: {:.0} МБ",
                                off.peak_cpu_percent, off.peak_ram_mb
                            ))
                            .size(12.5)
                            .color(palette.text_secondary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(small_action_button(palette, "+ Suspend"))
                                .clicked()
                            {
                                quick_rule =
                                    Some((off.process_name.clone(), ThrottleAction::Suspend));
                            }
                            if ui.add(small_action_button(palette, "+ Idle")).clicked() {
                                quick_rule =
                                    Some((off.process_name.clone(), ThrottleAction::Idle));
                            }
                        });
                    });
                }
            }
            _ => {
                ui.label(
                    RichText::new("После завершения игровой сессии здесь появятся топ-3 ресурсоёмких фоновых процесса.")
                        .size(12.5)
                        .color(palette.text_secondary),
                );
            }
        }
    });

    if let Some((proc_name, action)) = quick_rule {
        app.add_global_rule_quick(&proc_name, action, "Из статистики нагрузки");
    }

    ui.add_space(12.0);

    // 4. Session History Table Card
    card_frame(palette, 14.0, 14.0).show(ui, |ui| {
        ui.set_min_height((ui.available_height() - 4.0).max(160.0));

        ui.horizontal(|ui| {
            ui.label(
                RichText::new("История сессий")
                    .size(14.5)
                    .strong()
                    .color(palette.text_strong),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(small_action_button(palette, "Очистить историю"))
                    .clicked()
                {
                    app.clear_statistics();
                }
            });
        });

        ui.add_space(8.0);

        let selected_id = app.selected_stats_session_id.clone();
        let mut new_selected_id: Option<String> = None;
        let rows: Vec<_> = app.cached_sessions.iter().take(100).cloned().collect();
        TableBuilder::new(ui)
            .id_salt("stats_sessions_grid")
            .striped(true)
            .resizable(false)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(106.0).clip(true))
            .column(Column::remainder().at_least(120.0).clip(true))
            .column(Column::exact(96.0).clip(true))
            .column(Column::exact(90.0).clip(true))
            .column(Column::exact(88.0).clip(true))
            .column(Column::exact(76.0).clip(true))
            .column(Column::exact(74.0).clip(true))
            .header(28.0, |mut header| {
                header.col(|ui| {
                    ui.label(RichText::new("Начало").strong().size(12.5).color(palette.text_secondary));
                });
                header.col(|ui| {
                    ui.label(RichText::new("Игра").strong().size(12.5).color(palette.text_secondary));
                });
                header.col(|ui| {
                    ui.label(RichText::new("Длительность").strong().size(12.5).color(palette.text_secondary));
                });
                header.col(|ui| {
                    ui.label(RichText::new("Пик огранич.").strong().size(12.5).color(palette.text_secondary));
                });
                header.col(|ui| {
                    ui.label(RichText::new("SmartTrim").strong().size(12.5).color(palette.text_secondary));
                });
                header.col(|ui| {
                    ui.label(RichText::new("Фон CPU").strong().size(12.5).color(palette.text_secondary));
                });
                header.col(|ui| {
                    ui.label(RichText::new("Нагрузка").strong().size(12.5).color(palette.text_secondary));
                });
            })
            .body(|mut body| {
                for s in &rows {
                    let local_dt = s.started_at_utc.with_timezone(&Local);
                    let is_selected = selected_id.as_deref() == Some(&s.id);
                    body.row(30.0, |mut row| {
                        row.col(|ui| {
                            ui.label(local_dt.format("%d.%m %H:%M").to_string());
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(&s.game_name).truncate());
                        });
                        row.col(|ui| {
                            ui.label(format_duration(s.duration_seconds));
                        });
                        row.col(|ui| {
                            ui.label(s.peak_throttled_count.to_string());
                        });
                        row.col(|ui| {
                            ui.label(format!("{:.1} МБ", s.total_trimmed_mb));
                        });
                        row.col(|ui| {
                            ui.label(format!("{:.1}%", s.avg_background_cpu_percent));
                        });
                        row.col(|ui| {
                            let btn_lbl = if is_selected { "Открыто" } else { "Топ-3" };
                            if ui.add(small_action_button(palette, btn_lbl)).clicked() {
                                new_selected_id = Some(s.id.clone());
                            }
                        });
                    });
                }
            });

        if let Some(id) = new_selected_id {
            app.selected_stats_session_id = Some(id);
        }
    });
}
