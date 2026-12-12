use egui::{ComboBox, RichText, ScrollArea, Ui};
use gamefocus_core::models::ThemePreference;
use gamefocus_core::services::cpu_topology::parse_affinity_mask;

use crate::theme::AppPalette;
use crate::ui::app::GameFocusApp;
use crate::ui::{
    card_frame, secondary_button, small_action_button, styled_text_edit, theme_label,
};

pub fn render_settings(app: &mut GameFocusApp, ui: &mut Ui, palette: &AppPalette) {
    ScrollArea::vertical()
        .id_salt("settings_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Card 1: Behavior & Theme
            card_frame(palette, 16.0, 14.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Поведение и внешний вид")
                        .size(15.0)
                        .strong()
                        .color(palette.text_strong),
                );
                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    ui.label("Тема оформления:");
                    ui.add_space(20.0);
                    let prev_theme = app.config.theme_preference;
                    ComboBox::from_id_salt("theme_pref_combo")
                        .width(190.0)
                        .selected_text(theme_label(app.config.theme_preference))
                        .show_ui(ui, |ui| {
                            for opt in [
                                ThemePreference::System,
                                ThemePreference::Dark,
                                ThemePreference::Light,
                            ] {
                                ui.selectable_value(
                                    &mut app.config.theme_preference,
                                    opt,
                                    theme_label(opt),
                                );
                            }
                        });
                    if app.config.theme_preference != prev_theme {
                        app.on_theme_changed(ui.ctx());
                    }
                });
                ui.add_space(6.0);

                if ui
                    .checkbox(
                        &mut app.config.start_with_windows,
                        "Запускать вместе с Windows (с правами администратора)",
                    )
                    .changed()
                {
                    let enabled = app.config.start_with_windows;
                    let min_tray = app.config.start_minimized_to_tray;
                    let ok = app.startup_service.set_enabled(enabled, min_tray);
                    app.startup_status_hint = if !ok && enabled {
                        "Не удалось создать задачу автозапуска (нужны права администратора)"
                            .to_string()
                    } else {
                        String::new()
                    };
                    app.save_and_apply_config(false);
                }

                if ui
                    .checkbox(
                        &mut app.config.start_minimized_to_tray,
                        "Запускать свёрнутым в системный трей",
                    )
                    .changed()
                {
                    if app.config.start_with_windows {
                        let min_tray = app.config.start_minimized_to_tray;
                        let ok = app.startup_service.set_enabled(true, min_tray);
                        app.startup_status_hint = if !ok {
                            "Не удалось обновить задачу автозапуска (нужны права администратора)"
                                .to_string()
                        } else {
                            String::new()
                        };
                    }
                    app.save_and_apply_config(false);
                }

                if !app.startup_status_hint.is_empty() {
                    ui.label(
                        RichText::new(&app.startup_status_hint)
                            .size(12.0)
                            .color(palette.status_warning),
                    );
                }

                if ui
                    .checkbox(
                        &mut app.config.minimize_to_tray_on_close,
                        "Сворачивать в трей при закрытии окна",
                    )
                    .changed()
                {
                    app.save_and_apply_config(false);
                }

                if ui
                    .checkbox(
                        &mut app.config.unthrottle_foreground_app,
                        "Снимать ограничение с активного окна при Alt-Tab",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                if ui
                    .checkbox(
                        &mut app.config.skip_audio_playing_processes,
                        "Не ограничивать процессы, которые воспроизводят звук",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                if ui
                    .checkbox(
                        &mut app.config.require_visible_game_window,
                        "Требовать видимое окно у игры (защита от зависших процессов)",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                if ui
                    .checkbox(
                        &mut app.config.suggest_fullscreen_games,
                        "Предлагать добавлять неизвестные полноэкранные игры",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                if ui
                    .checkbox(
                        &mut app.config.discover_game_bar_games,
                        "Находить игры из Windows / Xbox Game Bar (GameConfigStore)",
                    )
                    .changed()
                {
                    app.save_and_apply_config(false);
                    app.rescan_games();
                }

                if ui
                    .checkbox(
                        &mut app.config.auto_activate_on_d3d_fullscreen,
                        "Автоматически включать игровой режим при полноэкранном Direct3D",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut app.config.use_discord_game_database,
                            "Распознавать игры по локальной базе Discord",
                        )
                        .changed()
                    {
                        app.save_and_apply_config(true);
                        if app.config.use_discord_game_database
                            && app.discord_db_status == "База Discord ещё не загружена"
                        {
                            app.refresh_discord_db_async(true);
                        }
                    }
                    if ui
                        .add_enabled(
                            !app.discord_db_updating,
                            small_action_button(palette, "Обновить базу"),
                        )
                        .clicked()
                    {
                        app.refresh_discord_db_async(true);
                    }
                });
                ui.label(
                    RichText::new(&app.discord_db_status)
                        .size(12.0)
                        .color(palette.text_secondary),
                );
                ui.add_space(4.0);

                if ui
                    .checkbox(
                        &mut app.config.show_notifications,
                        "Показывать уведомления о смене игрового режима",
                    )
                    .changed()
                {
                    app.save_and_apply_config(false);
                }

                if ui
                    .checkbox(
                        &mut app.config.enable_do_not_disturb_in_game,
                        "Включать режим «Не беспокоить» для уведомлений Windows во время игры",
                    )
                    .changed()
                {
                    app.save_and_apply_config(false);
                }
            });

            ui.add_space(12.0);

            // Card 2: Gaming Performance & Admin Optimizations
            card_frame(palette, 16.0, 14.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Производительность в играх")
                        .size(15.0)
                        .strong()
                        .color(palette.text_strong),
                );
                ui.add_space(10.0);

                if ui
                    .checkbox(
                        &mut app.config.boost_active_game_priority,
                        "Повышать приоритет самой игры (Выше обычного + HighQoS)",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                if ui
                    .checkbox(
                        &mut app.config.high_timer_resolution_in_game,
                        "Включать высокое разрешение системного таймера (0,5 мс)",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                if ui
                    .checkbox(
                        &mut app.config.prefer_high_perf_gpu_for_games,
                        "Автоматически назначать играм высокопроизводительный GPU (dGPU)",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                if ui
                    .checkbox(
                        &mut app.config.use_relaxed_profile_on_battery,
                        "Использовать мягкий профиль при работе ноутбука от батареи",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                if ui
                    .checkbox(
                        &mut app.config.lower_background_io_priority,
                        "Снижать дисковый приоритет (I/O) фоновых процессов до Very Low",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut app.config.restrict_background_cpu_affinity,
                            "Ограничивать фоновые процессы по ядрам CPU",
                        )
                        .changed()
                    {
                        app.save_and_apply_config(true);
                    }
                    ui.label(
                        RichText::new(format!("({})", app.cpu_topology.topology_summary))
                            .color(palette.text_secondary),
                    );
                });

                if ui
                    .checkbox(
                        &mut app.config.pin_game_to_performance_cores,
                        "Привязывать игру к P-ядрам CPU (гибридные процессоры)",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                ui.horizontal(|ui| {
                    ui.label("Своя маска ядер для игры (напр. 0-7):");
                    if ui
                        .add_sized(
                            [155.0, 28.0],
                            styled_text_edit(
                                &mut app.config.custom_game_affinity_mask,
                                "авто / 0-7 / 0xFF",
                            ),
                        )
                        .changed()
                    {
                        app.save_and_apply_config(true);
                    }
                    if !app.config.custom_game_affinity_mask.trim().is_empty() {
                        match parse_affinity_mask(
                            &app.config.custom_game_affinity_mask,
                            app.cpu_topology.logical_processor_count,
                        ) {
                            Some(m) => {
                                ui.label(
                                    RichText::new(format!("маска: 0x{:X}", m))
                                        .size(12.0)
                                        .color(palette.text_secondary),
                                );
                            }
                            None => {
                                ui.label(
                                    RichText::new("некорректный формат")
                                        .size(12.0)
                                        .color(palette.status_warning),
                                );
                            }
                        }
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut app.config.switch_power_plan_in_game,
                            "Переключать схему питания во время игры:",
                        )
                        .changed()
                    {
                        app.save_and_apply_config(true);
                    }

                    let current_guid = app
                        .config
                        .game_power_plan_guid
                        .clone()
                        .unwrap_or_default();
                    let plan_label = app
                        .power_plan_options
                        .iter()
                        .find(|p| p.guid_string.eq_ignore_ascii_case(&current_guid))
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| current_guid.clone());

                    let mut selected = current_guid.clone();
                    ComboBox::from_id_salt("power_plan_combo")
                        .width(250.0)
                        .selected_text(plan_label)
                        .show_ui(ui, |ui| {
                            for p in &app.power_plan_options {
                                ui.selectable_value(
                                    &mut selected,
                                    p.guid_string.clone(),
                                    &p.name,
                                );
                            }
                        });
                    if selected != current_guid {
                        app.config.game_power_plan_guid = Some(selected);
                        app.save_and_apply_config(true);
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut app.config.smart_trim_enabled,
                            "Умная очистка RAM (SmartTrim) при загрузке памяти от (%):",
                        )
                        .changed()
                    {
                        app.save_and_apply_config(true);
                    }
                    let prev = app.config.smart_trim_memory_threshold_percent;
                    let trim_label = |v: i32| {
                        if v <= 0 {
                            "Всегда".to_string()
                        } else {
                            format!("{}%", v)
                        }
                    };
                    ComboBox::from_id_salt("smart_trim_pct_combo")
                        .width(105.0)
                        .selected_text(trim_label(prev))
                        .show_ui(ui, |ui| {
                            for v in [0, 40, 50, 60, 70, 75, 80, 85, 90] {
                                ui.selectable_value(
                                    &mut app.config.smart_trim_memory_threshold_percent,
                                    v,
                                    trim_label(v),
                                );
                            }
                        });
                    if app.config.smart_trim_memory_threshold_percent != prev {
                        app.save_and_apply_config(true);
                    }
                });

                if ui
                    .checkbox(
                        &mut app.config.smart_trim_on_game_start,
                        "Очищать RAM (SmartTrim) сразу при входе в игровой режим (включая замороженные)",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                if ui
                    .checkbox(
                        &mut app.config.lower_background_memory_priority,
                        "Снижать приоритет памяти фоновых процессов (Memory Priority: Very Low)",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut app.config.purge_standby_memory_enabled,
                            "Очищать Standby-память при свободном ОЗУ менее (МБ):",
                        )
                        .changed()
                    {
                        app.save_and_apply_config(true);
                    }
                    let prev = app.config.standby_purge_threshold_mb;
                    ComboBox::from_id_salt("standby_mb_combo")
                        .width(95.0)
                        .selected_text(prev.to_string())
                        .show_ui(ui, |ui| {
                            for v in [1024, 1536, 2048, 3072, 4096] {
                                ui.selectable_value(
                                    &mut app.config.standby_purge_threshold_mb,
                                    v,
                                    v.to_string(),
                                );
                            }
                        });
                    if app.config.standby_purge_threshold_mb != prev {
                        app.save_and_apply_config(true);
                    }
                    if ui
                        .add(small_action_button(palette, "Очистить сейчас"))
                        .clicked()
                    {
                        app.purge_standby_now();
                    }
                    if !app.standby_manual_result.is_empty() {
                        ui.label(
                            RichText::new(&app.standby_manual_result)
                                .color(palette.text_secondary),
                        );
                    }
                });

                ui.add_space(4.0);
                if ui
                    .checkbox(
                        &mut app.config.pause_windows_update_in_game,
                        "Приостанавливать Windows Update и Delivery Optimization на время игры",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                if ui
                    .checkbox(
                        &mut app.config.pause_windows_search_in_game,
                        "Приостанавливать индексацию Windows Search (WSearch) на время игры",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                if ui
                    .checkbox(
                        &mut app.config.defer_defender_scan_in_game,
                        "Откладывать плановую проверку Защитника Windows на время игры",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                if ui
                    .checkbox(
                        &mut app.config.throttle_session0_background_in_game,
                        "Ограничивать безопасные фоновые службы (Session 0: индексаторы, обновляторы, RGB)",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut app.config.throttle_background_network_in_game,
                            "Ограничивать скорость сети фоновым приложениям (QoS, КБ/с):",
                        )
                        .changed()
                    {
                        app.save_and_apply_config(true);
                    }
                    let prev = app.config.network_throttle_limit_kbps;
                    ComboBox::from_id_salt("net_qos_combo")
                        .width(105.0)
                        .selected_text(prev.to_string())
                        .show_ui(ui, |ui| {
                            for v in [128, 256, 512, 1024, 2048, 5120] {
                                ui.selectable_value(
                                    &mut app.config.network_throttle_limit_kbps,
                                    v,
                                    v.to_string(),
                                );
                            }
                        });
                    if app.config.network_throttle_limit_kbps != prev {
                        app.save_and_apply_config(true);
                    }
                });

                if ui
                    .checkbox(
                        &mut app.config.prioritize_game_network_dscp,
                        "Выдавать высокий сетевой приоритет (DSCP 46) самой игре",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }
            });

            ui.add_space(12.0);

            // Card 3: Torrent Client
            card_frame(palette, 16.0, 14.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Интеграция с торрент-клиентом")
                        .size(15.0)
                        .strong()
                        .color(palette.text_strong),
                );
                ui.add_space(10.0);

                if ui
                    .checkbox(
                        &mut app.config.torrent_control_enabled,
                        "Ограничивать или ставить торренты на паузу во время игры",
                    )
                    .changed()
                {
                    app.save_and_apply_config(false);
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Клиент:");
                    let prev_c = app.config.torrent_client_type.clone();
                    let c_lbl = if app.config.torrent_client_type == "Transmission" {
                        "Transmission (RPC)"
                    } else {
                        "qBittorrent (Web API)"
                    };
                    ComboBox::from_id_salt("torrent_client_combo")
                        .width(195.0)
                        .selected_text(c_lbl)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut app.config.torrent_client_type,
                                "qBittorrent".to_string(),
                                "qBittorrent (Web API)",
                            );
                            ui.selectable_value(
                                &mut app.config.torrent_client_type,
                                "Transmission".to_string(),
                                "Transmission (RPC)",
                            );
                        });
                    if app.config.torrent_client_type != prev_c {
                        app.save_and_apply_config(false);
                    }

                    ui.add_space(12.0);
                    ui.label("Действие:");
                    let prev_a = app.config.torrent_action_mode.clone();
                    let a_lbl = if app.config.torrent_action_mode == "PauseAll" {
                        "Поставить активные на паузу"
                    } else {
                        "Альтернативный лимит скорости"
                    };
                    ComboBox::from_id_salt("torrent_action_combo")
                        .width(230.0)
                        .selected_text(a_lbl)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut app.config.torrent_action_mode,
                                "AltSpeed".to_string(),
                                "Альтернативный лимит скорости",
                            );
                            ui.selectable_value(
                                &mut app.config.torrent_action_mode,
                                "PauseAll".to_string(),
                                "Поставить активные на паузу",
                            );
                        });
                    if app.config.torrent_action_mode != prev_a {
                        app.save_and_apply_config(false);
                    }
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let rem = (ui.available_width() - 165.0).max(220.0);
                    let u_w = (rem * 0.44).floor().max(110.0);
                    let l_w = (rem * 0.26).floor().max(75.0);
                    let p_w = (rem - u_w - l_w).floor().max(75.0);

                    if ui
                        .add_sized(
                            [u_w, 28.0],
                            styled_text_edit(
                                &mut app.config.torrent_web_ui_url,
                                "URL (http://127.0.0.1:8080)",
                            ),
                        )
                        .changed()
                    {
                        app.save_and_apply_config(false);
                    }
                    if ui
                        .add_sized(
                            [l_w, 28.0],
                            styled_text_edit(&mut app.config.torrent_username, "Логин"),
                        )
                        .changed()
                    {
                        app.save_and_apply_config(false);
                    }
                    if ui
                        .add_sized(
                            [p_w, 28.0],
                            styled_text_edit(&mut app.config.torrent_password, "Пароль")
                                .password(true),
                        )
                        .changed()
                    {
                        app.save_and_apply_config(false);
                    }
                    if ui.add(secondary_button(palette, "Проверить связь")).clicked() {
                        app.test_torrent_connection_async();
                    }
                });

                if !app.torrent_test_result.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&app.torrent_test_result)
                            .size(12.0)
                            .color(palette.text_secondary),
                    );
                }
            });

            ui.add_space(12.0);

            // Card 4: ProBalance
            card_frame(palette, 16.0, 14.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("ProBalance (вне игр)")
                        .size(15.0)
                        .strong()
                        .color(palette.text_strong),
                );
                ui.add_space(10.0);

                if ui
                    .checkbox(
                        &mut app.config.pro_balance_enabled,
                        "Временно снижать приоритет фоновых задач при высокой нагрузке на CPU",
                    )
                    .changed()
                {
                    app.save_and_apply_config(true);
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Порог нагрузки CPU (%):");
                    let prev_pct = app.config.pro_balance_cpu_threshold_percent;
                    ComboBox::from_id_salt("pb_pct_combo")
                        .width(90.0)
                        .selected_text(prev_pct.to_string())
                        .show_ui(ui, |ui| {
                            for v in [10, 15, 20, 30] {
                                ui.selectable_value(
                                    &mut app.config.pro_balance_cpu_threshold_percent,
                                    v,
                                    v.to_string(),
                                );
                            }
                        });
                    if app.config.pro_balance_cpu_threshold_percent != prev_pct {
                        app.save_and_apply_config(true);
                    }

                    ui.add_space(16.0);
                    ui.label("Длительность (сек):");
                    let prev_sec = app.config.pro_balance_trigger_seconds;
                    ComboBox::from_id_salt("pb_sec_combo")
                        .width(90.0)
                        .selected_text(prev_sec.to_string())
                        .show_ui(ui, |ui| {
                            for v in [2, 3, 5, 10] {
                                ui.selectable_value(
                                    &mut app.config.pro_balance_trigger_seconds,
                                    v,
                                    v.to_string(),
                                );
                            }
                        });
                    if app.config.pro_balance_trigger_seconds != prev_sec {
                        app.save_and_apply_config(true);
                    }
                });
            });

            ui.add_space(12.0);

            // Card 5: Timers & Global Hotkey (Press-to-Bind)
            card_frame(palette, 16.0, 14.0).show(ui, |ui| {
                ui.set_width(ui.available_width());

                ui.horizontal(|ui| {
                    ui.label("Интервал проверки процессов (сек):");
                    let cur_sec = (app.config.poll_interval_ms / 1000).max(1);
                    let mut sel_sec = cur_sec;
                    ComboBox::from_id_salt("poll_sec_combo")
                        .width(140.0)
                        .selected_text(sel_sec.to_string())
                        .show_ui(ui, |ui| {
                            for v in [1, 2, 3, 5, 10] {
                                ui.selectable_value(&mut sel_sec, v, v.to_string());
                            }
                        });
                    if sel_sec != cur_sec {
                        app.config.poll_interval_ms = sel_sec * 1000;
                        app.save_and_apply_config(true);
                    }
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Задержка восстановления после игры (сек):");
                    let prev_delay = app.config.restore_delay_seconds;
                    ComboBox::from_id_salt("restore_delay_combo")
                        .width(140.0)
                        .selected_text(prev_delay.to_string())
                        .show_ui(ui, |ui| {
                            for v in [0, 3, 5, 10, 15, 30] {
                                ui.selectable_value(
                                    &mut app.config.restore_delay_seconds,
                                    v,
                                    v.to_string(),
                                );
                            }
                        });
                    if app.config.restore_delay_seconds != prev_delay {
                        app.save_and_apply_config(true);
                    }
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut app.config.global_hotkey_enabled,
                            "Глобальная горячая клавиша (ручной режим):",
                        )
                        .changed()
                    {
                        app.apply_hotkey_registration();
                        app.save_and_apply_config(false);
                    }

                    let btn_label = if app.is_recording_hotkey {
                        app.hotkey_recording_preview
                            .clone()
                            .unwrap_or_else(|| "Нажмите клавиши...".to_string())
                    } else {
                        app.config.global_hotkey_preset.clone()
                    };

                    if ui
                        .add(
                            secondary_button(palette, &btn_label)
                                .min_size(egui::vec2(150.0, 28.0)),
                        )
                        .clicked()
                    {
                        app.toggle_hotkey_recording();
                    }

                    if ui.add(small_action_button(palette, "Сброс")).clicked() {
                        app.reset_hotkey_default();
                    }
                });

                ui.add_space(4.0);
                ui.label(
                    RichText::new(&app.hotkey_status_hint)
                        .size(12.0)
                        .color(palette.text_secondary),
                );
            });

            ui.add_space(12.0);

            // Card 6: Config Actions
            card_frame(palette, 16.0, 14.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add(secondary_button(palette, "Экспорт настроек..."))
                        .clicked()
                    {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("JSON конфигурация", &["json"])
                            .set_file_name("gamefocus-config.json")
                            .save_file()
                        {
                            if let Err(e) = app.config_service.export_to(&path, &app.config) {
                                app.monitor.log_external_message(&format!("Ошибка экспорта: {}", e));
                            } else {
                                app.monitor.log_external_message("Настройки экспортированы");
                            }
                        }
                    }

                    if ui
                        .add(secondary_button(palette, "Импорт настроек..."))
                        .clicked()
                    {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("JSON конфигурация", &["json"])
                            .pick_file()
                        {
                            app.import_config_from(&path, ui.ctx());
                        }
                    }

                    if ui
                        .add(secondary_button(palette, "Открыть папку конфига"))
                        .clicked()
                    {
                        let _ = std::process::Command::new("explorer.exe")
                            .arg(&app.config_service.config_directory)
                            .spawn();
                    }

                    if ui
                        .add(secondary_button(palette, "Сбросить настройки по умолчанию"))
                        .clicked()
                    {
                        app.reset_defaults(ui.ctx());
                    }
                });
            });
        });
}
