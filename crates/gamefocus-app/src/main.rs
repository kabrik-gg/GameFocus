#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod hotkeys;
mod icon_loader;
mod single_instance;
mod theme;
mod tray_hotkey;
mod ui;

use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use gamefocus_core::models::{AppRule, ThrottleAction};

use gamefocus_core::services::config::ConfigService;
use gamefocus_core::services::cpu_topology::CpuTopologyService;
use gamefocus_core::services::defender::DefenderControlService;
use gamefocus_core::services::discord_games::DiscordGamesService;
use gamefocus_core::services::discovery::{GameBarRegistryWatcher, GameDiscoveryService};
use gamefocus_core::services::dnd::DoNotDisturbService;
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
use gamefocus_core::services::windows_services::WindowsServicesControlService;

use crate::icon_loader::load_window_icon;
use crate::single_instance::SingleInstanceGuard;
use crate::tray_hotkey::{TrayEvent, TrayHotkeyManager};
use crate::ui::app::{
    post_close_main_window_win32, restore_main_window_win32, AppServicesInit, GameFocusApp,
    UiBackgroundMsg, ALLOW_CLOSE_EXIT,
};

fn main() -> eframe::Result<()> {
    if std::env::args()
        .skip(1)
        .any(|a| a.eq_ignore_ascii_case("--exit"))
    {
        let _ = SingleInstanceGuard::signal_exit_existing();
        return Ok(());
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
        return Ok(());
    }

    let mut single_instance = match SingleInstanceGuard::acquire_or_signal_existing() {
        Some(guard) => guard,
        None => return Ok(()),
    };

    let config_service = ConfigService::new(None);
    let config = config_service.load();
    let startup_service = StartupService;
    let startup_synced =
        startup_service.ensure_synced(config.start_with_windows, config.start_minimized_to_tray);
    let discovery_service = GameDiscoveryService;
    let discovered_games = discovery_service.discover_games_with_options(
        Some(&config.disabled_discovered_game_ids),
        Some(&config.enabled_discovered_game_ids),
        config.discover_game_bar_games,
    );

    let discord_games_service =
        DiscordGamesService::new(Some(config_service.config_directory.clone()));
    let initial_discord_db = Arc::new(discord_games_service.load_cached());
    let initial_discord_db_stats = initial_discord_db.stats();
    let discord_db_needs_auto_refresh = config.use_discord_game_database
        && discord_games_service.is_cache_stale(&initial_discord_db);

    let process_controller: Arc<dyn ProcessController> = Arc::new(Win32ProcessController::new());
    let power_plan_service = PowerPlanService;
    let power_plan_options = power_plan_service.get_available_plans();
    let dnd_service = DoNotDisturbService;
    let recovery_state_service =
        RecoveryStateService::new(Some(config_service.config_directory.clone()));
    let cpu_topology = CpuTopologyService.detect();
    let session_stats_service =
        SessionStatsService::new(Some(config_service.config_directory.clone()));
    let gpu_preference_service = GpuPreferenceService::default();
    let timer_resolution_service = TimerResolutionService::default();
    let power_status_service = PowerStatusService;
    let torrent_control_service = TorrentControlService::default();
    let windows_services_control = WindowsServicesControlService;
    let defender_control = DefenderControlService;
    let standby_memory_service = StandbyMemoryService;
    let mut network_qos_service = NetworkQoSService::default();

    let recovered_count = recovery_state_service.recover_from_crash(
        process_controller.as_ref(),
        Some(&power_plan_service),
        Some(&dnd_service),
        Some(&windows_services_control),
        Some(&defender_control),
        Some(&mut network_qos_service),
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
            session_stats_service: Some(SessionStatsService::new(Some(
                config_service.config_directory.clone(),
            ))),
            gpu_preference_service: Some(GpuPreferenceService::default()),
            timer_resolution_service: Some(timer_resolution_service),
            power_status_service: Some(power_status_service),
            torrent_control_service: Some(torrent_control_service),
            windows_services_control: Some(windows_services_control),
            defender_control: Some(defender_control),
            standby_memory_service: Some(standby_memory_service),
            network_qos_service: Some(network_qos_service),
            discord_database: Some(Arc::clone(&initial_discord_db)),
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

    let (ui_tx, ui_rx) = mpsc::channel::<UiBackgroundMsg>();

    let repaint_holder: Arc<std::sync::Mutex<Option<egui::Context>>> =
        Arc::new(std::sync::Mutex::new(None));
    let request_repaint: Arc<dyn Fn() + Send + Sync> = {
        let holder = Arc::clone(&repaint_holder);
        Arc::new(move || {
            if let Ok(g) = holder.lock() {
                if let Some(ref ctx) = *g {
                    ctx.request_repaint();
                }
            }
        })
    };

    let (raw_tray_tx, raw_tray_rx) = mpsc::channel::<TrayEvent>();
    let exit_tray_tx = raw_tray_tx.clone();
    let tray = Arc::new(TrayHotkeyManager::start(
        raw_tray_tx,
        Arc::clone(&request_repaint),
    ));

    // Handle tray menu clicks & global hotkey directly in background thread so they work even while hidden in tray
    let dispatch_monitor = Arc::clone(&monitor);
    let dispatch_config = config_service.clone();
    let dispatch_tray = Arc::clone(&tray);
    let dispatch_ui_tx = ui_tx.clone();
    let dispatch_repaint = Arc::clone(&request_repaint);
    std::thread::spawn(move || {
        while let Ok(ev) = raw_tray_rx.recv() {
            match ev {
                TrayEvent::OpenWindow => {
                    restore_main_window_win32();
                    let _ = dispatch_ui_tx.send(UiBackgroundMsg::ShowMainWindow);
                    dispatch_repaint();
                }
                TrayEvent::ToggleForceMode | TrayEvent::HotkeyPressed => {
                    let new_val = !dispatch_monitor.is_force_game_mode();
                    dispatch_monitor.set_force_game_mode(new_val);
                    if new_val {
                        let mut cfg = dispatch_config.load();
                        if !cfg.monitoring_enabled {
                            cfg.monitoring_enabled = true;
                            let _ = dispatch_config.save(&cfg);
                            dispatch_monitor.update_config(cfg.clone());
                            let _ = dispatch_ui_tx.send(UiBackgroundMsg::ConfigSyncedFromTray(cfg));
                        }
                    }
                    dispatch_monitor.trigger_immediate_tick_async();
                    dispatch_repaint();
                }
                TrayEvent::ToggleTemporaryPause => {
                    if dispatch_monitor.is_temporarily_paused() {
                        dispatch_monitor.cancel_temporary_pause();
                    } else {
                        dispatch_monitor.pause_temporarily(300);
                    }
                    dispatch_monitor.trigger_immediate_tick_async();
                    dispatch_repaint();
                }
                TrayEvent::TogglePause => {
                    let new_enabled = !dispatch_monitor.is_monitoring_enabled();
                    let mut cfg = dispatch_config.load();
                    cfg.monitoring_enabled = new_enabled;
                    let _ = dispatch_config.save(&cfg);
                    dispatch_monitor.set_monitoring_enabled(new_enabled);
                    dispatch_monitor.trigger_immediate_tick_async();
                    let _ = dispatch_ui_tx.send(UiBackgroundMsg::ConfigSyncedFromTray(cfg));
                    dispatch_repaint();
                }
                TrayEvent::WhitelistProcess(name) => {
                    let norm = AppRule::normalize_process_name(Some(&name));
                    if !norm.is_empty() {
                        let mut cfg = dispatch_config.load();
                        if let Some(existing) = cfg
                            .rules
                            .iter_mut()
                            .find(|r| AppRule::normalize_process_name(Some(&r.process_name)) == norm)
                        {
                            existing.action = ThrottleAction::Ignore;
                        } else {
                            cfg.rules.push(AppRule::new(
                                &norm,
                                ThrottleAction::Ignore,
                                "Добавлено из трея",
                            ));
                        }
                        let _ = dispatch_config.save(&cfg);
                        dispatch_monitor.update_config(cfg.clone());
                        dispatch_monitor
                            .log_external_message(&format!("{}.exe добавлен в белый список", norm));
                        dispatch_monitor.trigger_immediate_tick_async();
                        let _ = dispatch_ui_tx.send(UiBackgroundMsg::ConfigSyncedFromTray(cfg));
                        dispatch_repaint();
                    }
                }
                TrayEvent::ExitRequested | TrayEvent::SystemEnding => {
                    ALLOW_CLOSE_EXIT.store(true, std::sync::atomic::Ordering::SeqCst);
                    dispatch_monitor.stop();
                    dispatch_monitor.restore_all();
                    dispatch_tray.shutdown_now();
                    post_close_main_window_win32();
                    let _ = dispatch_ui_tx.send(UiBackgroundMsg::ForceCloseWindow);
                    dispatch_repaint();
                    std::thread::sleep(Duration::from_millis(350));
                    std::process::exit(0);
                }
            }
        }
    });

    single_instance.start_listeners(
        {
            let ui_tx = ui_tx.clone();
            let req = Arc::clone(&request_repaint);
            move || {
                restore_main_window_win32();
                let _ = ui_tx.send(UiBackgroundMsg::ShowMainWindow);
                req();
            }
        },
        move || {
            let _ = exit_tray_tx.send(TrayEvent::ExitRequested);
        },
    );

    let initial_hotkey_ok =
        tray.update_hotkey(config.global_hotkey_enabled, &config.global_hotkey_preset);

    let tray_for_notif = Arc::clone(&tray);
    let tray_for_snap = Arc::clone(&tray);
    let ui_tx_snap = ui_tx.clone();
    let ui_tx_sess = ui_tx.clone();
    let repaint_snap = Arc::clone(&request_repaint);
    let repaint_sess = Arc::clone(&request_repaint);

    monitor.set_callbacks(MonitorCallbacks {
        on_snapshot: Some(Box::new(move |snap| {
            tray_for_snap.update_snapshot(&snap);
            let _ = ui_tx_snap.send(UiBackgroundMsg::Snapshot(snap));
            repaint_snap();
        })),
        on_notification: Some(Box::new(move |title, message| {
            tray_for_notif.show_notification(&title, &message);
        })),
        on_session_completed: Some(Box::new(move || {
            let _ = ui_tx_sess.send(UiBackgroundMsg::SessionCompleted);
            repaint_sess();
        })),
    });

    monitor.start();

    let game_bar_watcher = {
        let ui_tx = ui_tx.clone();
        let req = Arc::clone(&request_repaint);
        GameBarRegistryWatcher::start(move || {
            let _ = ui_tx.send(UiBackgroundMsg::GameBarRegistryChanged);
            req();
        })
    };

    let start_minimized = std::env::args()
        .skip(1)
        .any(|a| a.eq_ignore_ascii_case("--minimized"))
        && config.start_minimized_to_tray;

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("GameFocus")
        .with_inner_size([1080.0, 720.0])
        .with_min_inner_size([920.0, 600.0])
        .with_visible(!start_minimized);

    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };

    let init = AppServicesInit {
        config_service,
        startup_service,
        discovery_service,
        monitor,
        process_controller,
        cpu_topology,
        session_stats_service,
        gpu_preference_service,
        standby_memory_service,
        power_plan_options,
        initial_config: config,
        initial_discovered_games: discovered_games,
        initial_hotkey_ok,
        tray,
        ui_tx,
        ui_rx,
        single_instance: Some(single_instance),
        discord_games_service,
        initial_discord_db_stats,
        discord_db_needs_auto_refresh,
        request_repaint: Arc::clone(&request_repaint),
        game_bar_watcher: Some(game_bar_watcher),
    };

    eframe::run_native(
        "GameFocus",
        options,
        Box::new(move |cc| {
            if let Ok(mut g) = repaint_holder.lock() {
                *g = Some(cc.egui_ctx.clone());
            }
            Ok(Box::new(GameFocusApp::new(cc, init)))
        }),
    )
}
