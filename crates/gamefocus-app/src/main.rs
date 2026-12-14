#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod hotkeys;
mod hud_toast;
mod single_instance;
mod state;
mod theme;
mod tray_hotkey;

use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use gamefocus_core::models::{AppRule, ThrottleAction};
use gamefocus_core::services::config::ConfigService;
use gamefocus_core::services::cpu_topology::CpuTopologyService;
use gamefocus_core::services::defender::DefenderControlService;
use gamefocus_core::services::discord_games::DiscordGamesService;
use gamefocus_core::services::discovery::{GameBarRegistryWatcher, GameDiscoveryService};
use gamefocus_core::services::dnd::DoNotDisturbService;
use gamefocus_core::services::etw_telemetry::Win32EtwTelemetryBackend;
use gamefocus_core::services::foreground_hook::ForegroundHookService;
use gamefocus_core::services::gpu_monitor::GpuMonitorService;
use gamefocus_core::services::gpu_preference::GpuPreferenceService;
use gamefocus_core::services::monitor::{
    GameMonitorService, MonitorCallbacks, MonitorDependencies,
};
use gamefocus_core::services::network_qos::NetworkQoSService;
use gamefocus_core::services::power_plan::PowerPlanService;
use gamefocus_core::services::power_status::PowerStatusService;
use gamefocus_core::services::process_controller::{ProcessController, Win32ProcessController};
use gamefocus_core::services::recovery::RecoveryStateService;
use gamefocus_core::services::session_stats::SessionStatsService;
use gamefocus_core::services::standby_memory::StandbyMemoryService;
use gamefocus_core::services::startup::StartupService;
use gamefocus_core::services::timer_resolution::TimerResolutionService;
use gamefocus_core::services::torrent::TorrentControlService;
use gamefocus_core::services::wallpaper_display::WallpaperDisplayService;
use gamefocus_core::services::windows_services::WindowsServicesControlService;
use tauri::Manager;

use crate::commands::GamesSyncPayload;
use crate::hud_toast::HudToastService;
use crate::single_instance::SingleInstanceGuard;
use crate::state::{
    emit_if_window_open, open_or_focus_main_window, redact_config_for_ui,
    shutdown_application_cleanly, unload_main_window_to_tray, AppState, MutableAppState,
    ALLOW_CLOSE_EXIT,
};
use crate::tray_hotkey::{TrayEvent, TrayHotkeyManager};

fn main() {
    gamefocus_core::native::win32::harden_process_dll_search_order();

    if std::env::args()
        .skip(1)
        .any(|a| a.eq_ignore_ascii_case("--exit"))
    {
        let _ = SingleInstanceGuard::signal_exit_existing();
        return;
    }

    if std::env::args()
        .skip(1)
        .any(|a| a.eq_ignore_ascii_case("--enable-autostart"))
    {
        let config_service = ConfigService::new(None);
        let mut config = config_service.load();
        config.start_with_windows = true;
        let _ = config_service.save(&config);
        let _ = StartupService.set_enabled(true, config.start_minimized_to_tray);
        return;
    }

    let mut single_instance = match SingleInstanceGuard::acquire_or_signal_existing() {
        Some(guard) => guard,
        None => return,
    };

    let config_service = ConfigService::new(None);
    let config = config_service.load();
    let startup_service = StartupService;
    let startup_synced =
        startup_service.ensure_synced(config.start_with_windows, config.start_minimized_to_tray);

    let discovery_service = GameDiscoveryService;
    let mut discovered_games = discovery_service.discover_games_with_options(
        Some(&config.disabled_discovered_game_ids),
        Some(&config.enabled_discovered_game_ids),
        config.discover_game_bar_games,
    );
    AppState::sync_discovered_game_flags(&config, &mut discovered_games);

    let discord_games_service =
        DiscordGamesService::new(Some(config_service.config_directory.clone()));
    let initial_discord_db = Arc::new(discord_games_service.load_cached());
    let initial_discord_db_stats = initial_discord_db.stats();

    let process_controller: Arc<dyn ProcessController> = Arc::new(Win32ProcessController::new());
    let power_plan_service = PowerPlanService;
    let power_plan_options = power_plan_service.get_available_plans();
    let dnd_service = DoNotDisturbService;
    let recovery_state_service =
        RecoveryStateService::new(Some(config_service.config_directory.clone()));
    let cpu_topology = CpuTopologyService.detect();
    let session_stats_service =
        SessionStatsService::new(Some(config_service.config_directory.clone()));
    let cached_sessions = session_stats_service.load_all();
    let gpu_preference_service = GpuPreferenceService::default();
    let timer_resolution_service = TimerResolutionService::default();
    let power_status_service = PowerStatusService;
    let mut torrent_control_service = TorrentControlService::default();
    let windows_services_control = WindowsServicesControlService;
    let defender_control = DefenderControlService;
    let standby_memory_service = StandbyMemoryService;
    let wallpaper_display_service = WallpaperDisplayService;
    let gpu_monitor_service = GpuMonitorService::new();
    let mut network_qos_service = NetworkQoSService::default();

    let recovered_count = recovery_state_service.recover_from_crash_full(
        process_controller.as_ref(),
        Some(&power_plan_service),
        Some(&dnd_service),
        Some(&windows_services_control),
        Some(&defender_control),
        Some(&mut network_qos_service),
        Some(&wallpaper_display_service),
        Some((&mut torrent_control_service, &config)),
    );

    let monitor = GameMonitorService::new(
        Arc::clone(&process_controller),
        config.clone(),
        discovered_games.clone(),
        None,
        MonitorDependencies {
            power_plan_service: Some(power_plan_service),
            dnd_service: Some(dnd_service),
            recovery_state_service: Some(recovery_state_service),
            cpu_topology: cpu_topology.clone(),
            session_stats_service: Some(session_stats_service.clone()),
            gpu_preference_service: Some(GpuPreferenceService::default()),
            timer_resolution_service: Some(timer_resolution_service),
            power_status_service: Some(power_status_service),
            torrent_control_service: Some(torrent_control_service),
            windows_services_control: Some(windows_services_control),
            defender_control: Some(defender_control),
            standby_memory_service: Some(standby_memory_service),
            network_qos_service: Some(network_qos_service),
            etw_telemetry: Some(Box::new(Win32EtwTelemetryBackend::new())),
            discord_database: Some(Arc::clone(&initial_discord_db)),
            wallpaper_display_service: Some(wallpaper_display_service),
            gpu_monitor_service: Some(gpu_monitor_service),
        },
    );

    if recovered_count > 0 {
        monitor.log_external_message(&format!(
            "Восстановлено после аварийного завершения: {} проц.",
            recovered_count
        ));
    }

    if config.start_with_windows {
        if startup_synced {
            monitor.log_external_message("Задача автозапуска Windows проверена");
        } else {
            monitor.log_external_message(
                "Автозапуск: нужны права администратора для задачи Планировщика",
            );
        }
    }

    let (raw_tray_tx, raw_tray_rx) = mpsc::channel::<TrayEvent>();
    let exit_tray_tx = raw_tray_tx.clone();
    let monitor_for_end = Arc::clone(&monitor);
    let tray = Arc::new(TrayHotkeyManager::start(
        raw_tray_tx.clone(),
        Arc::new(move || {
            monitor_for_end.stop();
            monitor_for_end.restore_all();
        }),
    ));
    let hud_toast = Arc::new(HudToastService::start());

    let initial_hotkey_ok =
        tray.update_hotkey(config.global_hotkey_enabled, &config.global_hotkey_preset);

    single_instance.start_listeners(
        {
            let tx = raw_tray_tx.clone();
            move || {
                let _ = tx.send(TrayEvent::OpenWindow);
            }
        },
        move || {
            let _ = exit_tray_tx.send(TrayEvent::ExitRequested);
        },
    );

    let start_minimized = std::env::args()
        .skip(1)
        .any(|a| a.eq_ignore_ascii_case("--minimized"))
        && config.start_minimized_to_tray;

    let is_elevated = StartupService::is_current_process_elevated();

    let app_state = AppState {
        inner: Mutex::new(MutableAppState {
            config: config.clone(),
            discovered_games,
            latest_snapshot: Default::default(),
            cached_sessions,
            discord_stats: initial_discord_db_stats,
            hotkey_ok: initial_hotkey_ok,
            startup_synced,
            unfocused_in_game_since: None,
        }),
        config_service,
        startup_service,
        discovery_service,
        monitor: Arc::clone(&monitor),
        process_controller,
        cpu_topology,
        session_stats_service,
        gpu_preference_service,
        standby_memory_service,
        power_plan_options,
        discord_games_service,
        tray: Arc::clone(&tray),
        tray_tx: raw_tray_tx,
        hud_toast: Arc::clone(&hud_toast),
        is_elevated,
        _single_instance: Mutex::new(Some(single_instance)),
        _game_bar_watcher: Mutex::new(None),
        _foreground_hook: Mutex::new(None),
    };

    let app = tauri::Builder::default()
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            commands::get_bootstrap_state,
            commands::get_monitor_snapshot,
            commands::update_config,
            commands::toggle_force_mode,
            commands::toggle_temporary_pause,
            commands::toggle_monitoring,
            commands::accept_suggested_game,
            commands::dismiss_suggested_game,
            commands::whitelist_process,
            commands::exempt_process_for_session,
            commands::rescan_games,
            commands::pick_manual_game_exe,
            commands::add_manual_game_path,
            commands::set_game_enabled,
            commands::set_game_profile,
            commands::set_game_profile_override,
            commands::set_game_gpu_preference,
            commands::remove_manual_game,
            commands::apply_rule_preset,
            commands::add_or_update_rule,
            commands::remove_rule,
            commands::get_running_processes,
            commands::clear_statistics,
            commands::purge_standby_now,
            commands::test_torrent_connection,
            commands::refresh_discord_db,
            commands::validate_hotkey,
            commands::export_config_dialog,
            commands::import_config_dialog,
            commands::export_profiles_dialog,
            commands::import_profiles_dialog,
            commands::check_for_updates,
            commands::open_release_url,
            commands::test_hud_toast,
            commands::run_system_diagnostics,
            commands::apply_diagnostic_action,
            commands::add_rules_batch,
            commands::reset_defaults,
            commands::open_config_folder,
            commands::request_window_close,
            commands::request_window_minimize,
            commands::request_app_exit,
        ])
        .setup(move |app| {
            let handle = app.handle().clone();

            // 1. Tray / hotkey background event dispatcher
            let h_tray = handle.clone();
            std::thread::spawn(move || {
                while let Ok(ev) = raw_tray_rx.recv() {
                    let state = h_tray.state::<AppState>();
                    match ev {
                        TrayEvent::OpenWindow => {
                            open_or_focus_main_window(&h_tray);
                        }
                        TrayEvent::ToggleForceMode | TrayEvent::HotkeyPressed => {
                            let new_val = !state.monitor.is_force_game_mode();
                            state.monitor.set_force_game_mode(new_val);
                            if new_val {
                                let mut cfg = state
                                    .inner
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .config
                                    .clone();
                                if !cfg.monitoring_enabled {
                                    cfg.monitoring_enabled = true;
                                    let _ = state.config_service.save(&cfg);
                                    state.inner.lock().unwrap_or_else(|e| e.into_inner()).config =
                                        cfg.clone();
                                    state.monitor.update_config(cfg.clone());
                                    emit_if_window_open(
                                        &h_tray,
                                        "config-updated",
                                        &redact_config_for_ui(&cfg),
                                    );
                                }
                            }
                            state.monitor.trigger_immediate_tick_async();
                        }
                        TrayEvent::ToggleTemporaryPause => {
                            if state.monitor.is_temporarily_paused() {
                                state.monitor.cancel_temporary_pause();
                            } else {
                                state.monitor.pause_temporarily(300);
                            }
                            state.monitor.trigger_immediate_tick_async();
                        }
                        TrayEvent::TogglePause => {
                            let new_enabled = !state.monitor.is_monitoring_enabled();
                            let mut cfg = state
                                .inner
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .config
                                .clone();
                            cfg.monitoring_enabled = new_enabled;
                            let _ = state.config_service.save(&cfg);
                            state.inner.lock().unwrap_or_else(|e| e.into_inner()).config =
                                cfg.clone();
                            state.monitor.set_monitoring_enabled(new_enabled);
                            state.monitor.trigger_immediate_tick_async();
                            emit_if_window_open(
                                &h_tray,
                                "config-updated",
                                &redact_config_for_ui(&cfg),
                            );
                        }
                        TrayEvent::WhitelistProcess(name) => {
                            let norm = AppRule::normalize_process_name(Some(&name));
                            if !norm.is_empty() {
                                let mut cfg = state
                                    .inner
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .config
                                    .clone();
                                if let Some(existing) = cfg.rules.iter_mut().find(|r| {
                                    AppRule::normalize_process_name(Some(&r.process_name)) == norm
                                }) {
                                    existing.action = ThrottleAction::Ignore;
                                } else {
                                    cfg.rules.push(AppRule::new(
                                        &norm,
                                        ThrottleAction::Ignore,
                                        "Добавлено из трея",
                                    ));
                                }
                                let _ = state.config_service.save(&cfg);
                                state.inner.lock().unwrap_or_else(|e| e.into_inner()).config =
                                    cfg.clone();
                                state.monitor.update_config(cfg.clone());
                                state.monitor.log_external_message(&format!(
                                    "{}.exe добавлен в белый список",
                                    norm
                                ));
                                state.monitor.trigger_immediate_tick_async();
                                emit_if_window_open(
                                    &h_tray,
                                    "config-updated",
                                    &redact_config_for_ui(&cfg),
                                );
                            }
                        }
                        TrayEvent::ExitRequested | TrayEvent::SystemEnding => {
                            shutdown_application_cleanly(&h_tray);
                            break;
                        }
                    }
                }
            });

            // 2. Wire GameMonitorService callbacks -> tray + open WebView events
            let h_snap = handle.clone();
            let h_sess = handle.clone();
            let tray_for_snap = Arc::clone(&tray);
            let tray_for_notif = Arc::clone(&tray);
            let hud_for_toast = Arc::clone(&hud_toast);
            monitor.set_callbacks(MonitorCallbacks {
                on_snapshot: Some(Box::new(move |snap| {
                    tray_for_snap.update_snapshot(&snap);
                    let mut should_auto_unload = false;
                    {
                        let st = h_snap.state::<AppState>();
                        let (auto_unload_enabled, minimize_to_tray) = {
                            let mut inner = st.inner.lock().unwrap_or_else(|e| e.into_inner());
                            inner.latest_snapshot = snap.clone();
                            (
                                inner.config.auto_unload_ui_in_game,
                                inner.config.minimize_to_tray_on_close,
                            )
                        };
                        if snap.is_game_mode_active && auto_unload_enabled && minimize_to_tray {
                            if let Some(win) = h_snap.get_webview_window("main") {
                                let is_focused = win.is_focused().unwrap_or(false);
                                let is_minimized = win.is_minimized().unwrap_or(false);
                                if !is_focused || is_minimized {
                                    let mut inner = st.inner.lock().unwrap_or_else(|e| e.into_inner());
                                    let since = inner
                                        .unfocused_in_game_since
                                        .get_or_insert_with(std::time::Instant::now);
                                    if since.elapsed() >= std::time::Duration::from_secs(20) {
                                        inner.unfocused_in_game_since = None;
                                        should_auto_unload = true;
                                    }
                                } else {
                                    st.inner
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .unfocused_in_game_since = None;
                                }
                            } else {
                                st.inner
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .unfocused_in_game_since = None;
                            }
                        } else {
                            st.inner
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .unfocused_in_game_since = None;
                        }
                    }
                    if should_auto_unload {
                        let st = h_snap.state::<AppState>();
                        st.monitor.log_external_message(
                            "Окно WebView2 выгружено в трей для экономии ОЗУ во время игры",
                        );
                        unload_main_window_to_tray(&h_snap);
                    } else {
                        emit_if_window_open(&h_snap, "monitor-snapshot", &snap);
                    }
                })),
                on_notification: Some(Box::new(move |title, message| {
                    tray_for_notif.show_notification(&title, &message);
                })),
                on_hud_toast: Some(Box::new(move |title, subtitle, active_accent| {
                    hud_for_toast.show(&title, &subtitle, active_accent);
                })),
                on_session_completed: Some(Box::new(move || {
                    let st = h_sess.state::<AppState>();
                    let sessions = st.session_stats_service.load_all();
                    st.inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .cached_sessions = sessions.clone();
                    emit_if_window_open(&h_sess, "sessions-updated", &sessions);
                })),
            });

            monitor.start();

            let monitor_for_fg = Arc::clone(&monitor);
            let fg_hook = ForegroundHookService::start(move |fg_pid| {
                let _ = monitor_for_fg.handle_foreground_change(fg_pid);
            });
            *handle
                .state::<AppState>()
                ._foreground_hook
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(fg_hook);

            // 3. GameBar registry watcher -> refresh discovered games
            let h_gb = handle.clone();
            let watcher = GameBarRegistryWatcher::start(move || {
                let st = h_gb.state::<AppState>();
                let cfg = st
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .config
                    .clone();
                if !cfg.discover_game_bar_games {
                    return;
                }
                let mut list = st.discovery_service.discover_games_with_options(
                    Some(&cfg.disabled_discovered_game_ids),
                    Some(&cfg.enabled_discovered_game_ids),
                    cfg.discover_game_bar_games,
                );
                AppState::sync_discovered_game_flags(&cfg, &mut list);
                st.inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .discovered_games = list.clone();
                st.monitor.update_discovered_games(list.clone());
                st.monitor.trigger_immediate_tick_async();
                let gpu_preferences = st.compute_gpu_preferences(&cfg, &list);
                emit_if_window_open(
                    &h_gb,
                    "games-updated",
                    GamesSyncPayload {
                        config: redact_config_for_ui(&cfg),
                        discovered_games: list,
                        gpu_preferences,
                    },
                );
            });
            *handle
                .state::<AppState>()
                ._game_bar_watcher
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(watcher);

            if !start_minimized {
                open_or_focus_main_window(&handle);
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building GameFocus Tauri application");

    app.run(|_app_handle, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            if !ALLOW_CLOSE_EXIT.load(std::sync::atomic::Ordering::SeqCst) {
                api.prevent_exit();
            }
        }
    });
}
