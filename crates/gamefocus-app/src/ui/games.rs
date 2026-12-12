use egui::{Align, ComboBox, Direction, Layout, RichText, Ui};
use egui_extras::{Column, TableBuilder};
use gamefocus_core::models::{GameEntry, GameProfileMode};

use crate::theme::AppPalette;
use crate::ui::app::GameFocusApp;
use crate::ui::{
    card_frame, primary_button, profile_label, secondary_button, small_action_button,
    source_label, styled_text_edit, ProcessPickerTarget,
};

pub fn render_games(app: &mut GameFocusApp, ui: &mut Ui, palette: &AppPalette) {
    // 1. Top Search & Action Card
    card_frame(palette, 14.0, 12.0).show(ui, |ui| {
        ui.horizontal(|ui| {
            let btn_area_w = 365.0;
            let search_w = (ui.available_width() - btn_area_w - 12.0).max(160.0);
            ui.add_sized(
                [search_w, 28.0],
                styled_text_edit(&mut app.game_search_text, "Поиск по названию игры или .exe..."),
            );

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(secondary_button(palette, "+ Из запущенных")).clicked() {
                    app.open_process_picker(ProcessPickerTarget::ManualGame);
                }
                if ui.add(primary_button(palette, "+ Добавить .exe")).clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Исполняемые файлы", &["exe"])
                        .set_title("Выберите .exe файл игры")
                        .pick_file()
                    {
                        app.add_manual_game_from_path(&path.to_string_lossy());
                    }
                }
                if ui.add(secondary_button(palette, "Найти игры")).clicked() {
                    app.rescan_games();
                }
            });
        });
    });

    ui.add_space(12.0);

    // 2. Games Table Card
    card_frame(palette, 14.0, 14.0).show(ui, |ui| {
        ui.set_min_height((ui.available_height() - 4.0).max(220.0));

        let query = app.game_search_text.trim().to_lowercase();
        let mut combined: Vec<GameEntry> = app
            .config
            .manual_games
            .iter()
            .chain(app.discovered_games.iter())
            .filter(|g| {
                query.is_empty()
                    || g.name.to_lowercase().contains(&query)
                    || g.executable_names
                        .iter()
                        .any(|e| e.to_lowercase().contains(&query))
            })
            .cloned()
            .collect();

        combined.sort_by(|a, b| {
            b.is_enabled
                .cmp(&a.is_enabled)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        let has_manual = !app.config.manual_games.is_empty();

        let mut toggled_enable: Option<(String, bool, bool)> = None; // (id, is_manual, new_val)
        let mut changed_profile: Option<(String, GameProfileMode)> = None;
        let mut toggled_gpu: Option<(String, bool)> = None; // (exe_path, new_val)
        let mut remove_manual_id: Option<String> = None;

        let mut builder = TableBuilder::new(ui)
            .id_salt("games_grid")
            .striped(true)
            .resizable(false)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(48.0).clip(true))
            .column(Column::initial(175.0).at_least(120.0).clip(true))
            .column(Column::exact(76.0).clip(true))
            .column(Column::exact(138.0).clip(true))
            .column(Column::exact(48.0).clip(true))
            .column(Column::remainder().at_least(120.0).clip(true));

        if has_manual {
            builder = builder.column(Column::exact(80.0).clip(true));
        }

        builder
            .header(28.0, |mut header| {
                header.col(|ui| {
                    ui.with_layout(Layout::centered_and_justified(Direction::LeftToRight), |ui| {
                        ui.label(
                            RichText::new("Отсл.")
                                .strong()
                                .size(12.5)
                                .color(palette.text_secondary),
                        );
                    });
                });
                header.col(|ui| {
                    ui.label(
                        RichText::new("Игра")
                            .strong()
                            .size(12.5)
                            .color(palette.text_secondary),
                    );
                });
                header.col(|ui| {
                    ui.label(
                        RichText::new("Источник")
                            .strong()
                            .size(12.5)
                            .color(palette.text_secondary),
                    );
                });
                header.col(|ui| {
                    ui.label(
                        RichText::new("Профиль")
                            .strong()
                            .size(12.5)
                            .color(palette.text_secondary),
                    );
                });
                header.col(|ui| {
                    ui.with_layout(Layout::centered_and_justified(Direction::LeftToRight), |ui| {
                        ui.label(
                            RichText::new("dGPU")
                                .strong()
                                .size(12.5)
                                .color(palette.text_secondary),
                        );
                    });
                });
                header.col(|ui| {
                    ui.label(
                        RichText::new("Путь / процессы")
                            .strong()
                            .size(12.5)
                            .color(palette.text_secondary),
                    );
                });
                if has_manual {
                    header.col(|_ui| {});
                }
            })
            .body(|mut body| {
                for game in &combined {
                    let mut enabled = game.is_enabled;
                    let mut profile = app
                        .config
                        .game_profiles
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(&game.id))
                        .map(|(_, &v)| v)
                        .unwrap_or(GameProfileMode::Default);

                    let can_gpu = game
                        .executable_path
                        .as_deref()
                        .is_some_and(|p| !p.trim().is_empty());
                    let mut high_gpu = can_gpu
                        && app
                            .gpu_preference_service
                            .is_high_performance_enabled(game.executable_path.as_deref());

                    let path_summary = game
                        .install_directory
                        .clone()
                        .or_else(|| game.executable_path.clone())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| {
                            game.executable_names
                                .iter()
                                .map(|e| format!("{}.exe", e))
                                .collect::<Vec<_>>()
                                .join(", ")
                        });

                    body.row(34.0, |mut row| {
                        row.col(|ui| {
                            ui.with_layout(
                                Layout::centered_and_justified(Direction::LeftToRight),
                                |ui| {
                                    if ui.checkbox(&mut enabled, "").changed() {
                                        toggled_enable =
                                            Some((game.id.clone(), game.is_manual, enabled));
                                    }
                                },
                            );
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(&game.name).truncate());
                        });
                        row.col(|ui| {
                            ui.label(source_label(game.source));
                        });
                        row.col(|ui| {
                            let prev = profile;
                            ComboBox::from_id_salt(("game_prof", &game.id))
                                .width(128.0)
                                .selected_text(profile_label(profile))
                                .show_ui(ui, |ui| {
                                    for opt in [
                                        GameProfileMode::Default,
                                        GameProfileMode::Competitive,
                                        GameProfileMode::Relaxed,
                                    ] {
                                        ui.selectable_value(&mut profile, opt, profile_label(opt));
                                    }
                                });
                            if profile != prev {
                                changed_profile = Some((game.id.clone(), profile));
                            }
                        });
                        row.col(|ui| {
                            ui.with_layout(
                                Layout::centered_and_justified(Direction::LeftToRight),
                                |ui| {
                                    ui.add_enabled_ui(can_gpu, |ui| {
                                        if ui
                                            .checkbox(&mut high_gpu, "")
                                            .on_hover_text(
                                                "Назначить видеокарту высокой производительности в Windows",
                                            )
                                            .changed()
                                        {
                                            if let Some(ref exe) = game.executable_path {
                                                toggled_gpu = Some((exe.clone(), high_gpu));
                                            }
                                        }
                                    });
                                },
                            );
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(path_summary).truncate());
                        });
                        if has_manual {
                            row.col(|ui| {
                                if game.is_manual
                                    && ui.add(small_action_button(palette, "Удалить")).clicked()
                                {
                                    remove_manual_id = Some(game.id.clone());
                                }
                            });
                        }
                    });
                }
            });

        if let Some((id, is_manual, enabled)) = toggled_enable {
            app.set_game_enabled(&id, is_manual, enabled);
        }
        if let Some((id, prof)) = changed_profile {
            app.set_game_profile(&id, prof);
        }
        if let Some((exe, enabled)) = toggled_gpu {
            app.gpu_preference_service
                .set_high_performance(Some(&exe), enabled);
        }
        if let Some(id) = remove_manual_id {
            app.remove_manual_game(&id);
        }
    });
}
