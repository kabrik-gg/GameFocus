use egui::{Align, ComboBox, Layout, RichText, Ui};
use egui_extras::{Column, TableBuilder};
use gamefocus_core::models::{AppRule, ThrottleAction};
use gamefocus_core::services::rules::RulePresetKind;

use crate::theme::AppPalette;
use crate::ui::app::{GameFocusApp, GLOBAL_SCOPE_ID};
use crate::ui::{
    card_frame, default_action_label, filter_chip, primary_button, rule_action_label,
    secondary_button, small_action_button, styled_text_edit, ProcessPickerTarget, RuleFilterMode,
};

pub fn render_rules(app: &mut GameFocusApp, ui: &mut Ui, palette: &AppPalette) {
    // 1. Scope & Default Action + Filter Chips Card
    card_frame(palette, 14.0, 12.0).show(ui, |ui| {
        let mut scopes: Vec<(String, String)> = vec![(
            GLOBAL_SCOPE_ID.to_string(),
            "Все игры (общие правила)".to_string(),
        )];
        let mut game_list: Vec<(String, String)> = app
            .config
            .manual_games
            .iter()
            .chain(app.discovered_games.iter())
            .map(|g| (g.id.clone(), g.name.clone()))
            .collect();
        game_list.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
        scopes.extend(game_list);

        if !scopes.iter().any(|(id, _)| id == &app.selected_rule_scope_id) {
            app.selected_rule_scope_id = GLOBAL_SCOPE_ID.to_string();
        }
        let current_scope_label = scopes
            .iter()
            .find(|(id, _)| id == &app.selected_rule_scope_id)
            .map(|(_, l)| l.clone())
            .unwrap_or_else(|| "Все игры (общие правила)".to_string());

        ui.horizontal(|ui| {
            ui.label("Область правил:");
            ComboBox::from_id_salt("rules_scope_combo")
                .width(265.0)
                .selected_text(current_scope_label)
                .show_ui(ui, |ui| {
                    for (id, label) in &scopes {
                        ui.selectable_value(&mut app.selected_rule_scope_id, id.clone(), label);
                    }
                });
        });

        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.label("Для прочих приложений:");
            let prev_default = app.config.default_action;
            ComboBox::from_id_salt("default_action_combo")
                .width(250.0)
                .selected_text(default_action_label(app.config.default_action))
                .show_ui(ui, |ui| {
                    for opt in [
                        ThrottleAction::BelowNormal,
                        ThrottleAction::Idle,
                        ThrottleAction::EcoQoSOnly,
                        ThrottleAction::Ignore,
                    ] {
                        ui.selectable_value(
                            &mut app.config.default_action,
                            opt,
                            default_action_label(opt),
                        );
                    }
                });
            if app.config.default_action != prev_default {
                app.save_and_apply_config(true);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if filter_chip(
                    ui,
                    palette,
                    app.rule_filter_mode == RuleFilterMode::Custom,
                    "Особые",
                ) {
                    app.rule_filter_mode = RuleFilterMode::Custom;
                }
                if filter_chip(
                    ui,
                    palette,
                    app.rule_filter_mode == RuleFilterMode::Whitelist,
                    "Белый список",
                ) {
                    app.rule_filter_mode = RuleFilterMode::Whitelist;
                }
                if filter_chip(
                    ui,
                    palette,
                    app.rule_filter_mode == RuleFilterMode::All,
                    "Все",
                ) {
                    app.rule_filter_mode = RuleFilterMode::All;
                }
            });
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Быстрые пресеты:")
                    .size(12.5)
                    .color(palette.text_secondary),
            );
            if ui
                .add(small_action_button(palette, "+ Облачные диски"))
                .clicked()
            {
                app.apply_rule_preset(RulePresetKind::CloudDrives);
            }
            if ui.add(small_action_button(palette, "+ Лаунчеры")).clicked() {
                app.apply_rule_preset(RulePresetKind::LauncherWebHelpers);
            }
            if ui
                .add(small_action_button(palette, "+ Обои и RGB"))
                .clicked()
            {
                app.apply_rule_preset(RulePresetKind::WallpapersAndRgb);
            }
            if ui
                .add(small_action_button(palette, "+ Браузеры и IDE"))
                .clicked()
            {
                app.apply_rule_preset(RulePresetKind::BrowsersAndIde);
            }
        });
    });

    ui.add_space(10.0);

    // 2. Add Rule Card
    card_frame(palette, 14.0, 12.0).show(ui, |ui| {
        ui.horizontal(|ui| {
            let fixed_w = 88.0 + 210.0 + 96.0 + 40.0;
            let rem = (ui.available_width() - fixed_w).max(180.0);
            let proc_w = (rem * 0.56).floor().max(100.0);
            let note_w = (rem - proc_w).floor().max(70.0);

            ui.add_sized(
                [proc_w, 28.0],
                styled_text_edit(&mut app.new_rule_process_name, "Процесс (chrome)"),
            );
            if ui.add(secondary_button(palette, "Выбрать...")).clicked() {
                app.open_process_picker(ProcessPickerTarget::RuleProcess);
            }
            ComboBox::from_id_salt("new_rule_action_combo")
                .width(205.0)
                .selected_text(rule_action_label(app.new_rule_action))
                .show_ui(ui, |ui| {
                    for opt in [
                        ThrottleAction::Ignore,
                        ThrottleAction::EcoQoSOnly,
                        ThrottleAction::BelowNormal,
                        ThrottleAction::Idle,
                        ThrottleAction::Suspend,
                    ] {
                        ui.selectable_value(&mut app.new_rule_action, opt, rule_action_label(opt));
                    }
                });
            ui.add_sized(
                [note_w, 28.0],
                styled_text_edit(&mut app.new_rule_note, "Заметка"),
            );
            if ui.add(primary_button(palette, "+ Правило")).clicked() {
                app.add_or_update_rule_from_inputs();
            }
        });
    });

    ui.add_space(10.0);

    // 3. Search & Rules Table Card
    let footer_h = 24.0;
    let card_h = (ui.available_height() - footer_h - 10.0).max(180.0);

    card_frame(palette, 14.0, 14.0).show(ui, |ui| {
        ui.set_min_height(card_h - 28.0);
        ui.set_max_height(card_h - 28.0);

        ui.add_sized(
            [ui.available_width(), 28.0],
            styled_text_edit(&mut app.rule_search_text, "Поиск по правилам..."),
        );
        ui.add_space(8.0);

        let query = app.rule_search_text.trim().to_lowercase();
        let mut filtered: Vec<AppRule> = app
            .active_scope_rules_cloned()
            .into_iter()
            .filter(|r| match app.rule_filter_mode {
                RuleFilterMode::All => true,
                RuleFilterMode::Whitelist => r.action == ThrottleAction::Ignore,
                RuleFilterMode::Custom => r.action != ThrottleAction::Ignore,
            })
            .filter(|r| {
                query.is_empty()
                    || r.process_name.to_lowercase().contains(&query)
                    || r.note.to_lowercase().contains(&query)
            })
            .collect();
        filtered.sort_by(|a, b| a.process_name.to_lowercase().cmp(&b.process_name.to_lowercase()));

        let mut changed_action: Option<(String, ThrottleAction)> = None;
        let mut delete_name: Option<String> = None;

        TableBuilder::new(ui)
            .id_salt("rules_grid")
            .striped(true)
            .resizable(false)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(155.0).clip(true))
            .column(Column::exact(224.0).clip(true))
            .column(Column::remainder().at_least(100.0).clip(true))
            .column(Column::exact(82.0).clip(true))
            .header(28.0, |mut header| {
                header.col(|ui| {
                    ui.label(
                        RichText::new("Процесс")
                            .strong()
                            .size(12.5)
                            .color(palette.text_secondary),
                    );
                });
                header.col(|ui| {
                    ui.label(
                        RichText::new("Режим")
                            .strong()
                            .size(12.5)
                            .color(palette.text_secondary),
                    );
                });
                header.col(|ui| {
                    ui.label(
                        RichText::new("Заметка")
                            .strong()
                            .size(12.5)
                            .color(palette.text_secondary),
                    );
                });
                header.col(|_ui| {});
            })
            .body(|mut body| {
                for rule in &filtered {
                    let mut act = rule.action;
                    body.row(34.0, |mut row| {
                        row.col(|ui| {
                            ui.add(egui::Label::new(&rule.process_name).truncate());
                        });
                        row.col(|ui| {
                            let prev = act;
                            ComboBox::from_id_salt((
                                "rule_act",
                                &app.selected_rule_scope_id,
                                &rule.process_name,
                            ))
                            .width(214.0)
                            .selected_text(rule_action_label(act))
                            .show_ui(ui, |ui| {
                                for opt in [
                                    ThrottleAction::Ignore,
                                    ThrottleAction::EcoQoSOnly,
                                    ThrottleAction::BelowNormal,
                                    ThrottleAction::Idle,
                                    ThrottleAction::Suspend,
                                ] {
                                    ui.selectable_value(&mut act, opt, rule_action_label(opt));
                                }
                            });
                            if act != prev {
                                changed_action = Some((rule.process_name.clone(), act));
                            }
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(&rule.note).truncate());
                        });
                        row.col(|ui| {
                            if ui.add(small_action_button(palette, "Удалить")).clicked() {
                                delete_name = Some(rule.process_name.clone());
                            }
                        });
                    });
                }
            });

        if let Some((proc_name, action)) = changed_action {
            app.update_rule_action_in_scope(&proc_name, action);
        }
        if let Some(proc_name) = delete_name {
            app.remove_rule_in_scope(&proc_name);
        }
    });

    ui.add_space(6.0);
    ui.label(
        RichText::new("Правила выбранной игры перекрывают общие. Системные процессы Windows, античиты и сама игра защищены всегда.")
            .size(12.5)
            .color(palette.text_secondary),
    );
}
