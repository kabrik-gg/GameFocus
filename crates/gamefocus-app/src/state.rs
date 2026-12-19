use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gamefocus_core::models::{
    AppConfig, GameEntry, GameSessionRecord, MonitorSnapshot,
};
use gamefocus_core::services::config::ConfigService;
use gamefocus_core::services::cpu_topology::CpuTopologyInfo;
use gamefocus_core::services::discord_games::{DiscordDatabaseStats, DiscordGamesService};
use gamefocus_core::services::discovery::{GameBarRegistryWatcher, GameDiscoveryService};
use gamefocus_core::services::foreground_hook::ForegroundHookService;
use gamefocus_core::services::gpu_preference::GpuPreferenceService;
use gamefocus_core::services::monitor::GameMonitorService;
use gamefocus_core::services::power_plan::PowerPlanInfo;
use gamefocus_core::services::power_status::PowerStatusService;
use gamefocus_core::services::process_controller::{ProcessController, Win32ProcessController};
use gamefocus_core::services::session_stats::SessionStatsService;
use gamefocus_core::services::standby_memory::StandbyMemoryService;
use gamefocus_core::services::startup::StartupService;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::hud_toast::HudToastService;
use crate::single_instance::SingleInstanceGuard;
use crate::theme::resolve_theme_mode;
use crate::tray_hotkey::{TrayEvent, TrayHotkeyManager};

pub static ALLOW_CLOSE_EXIT: AtomicBool = AtomicBool::new(false);
pub const TORRENT_PASSWORD_PLACEHOLDER: &str = "__GF_SAVED_SECRET__";

pub fn redact_config_for_ui(cfg: &AppConfig) -> AppConfig {
    let mut out = cfg.clone();
    if !out.torrent_password.is_empty() {
        out.torrent_password = TORRENT_PASSWORD_PLACEHOLDER.to_string();
    }
    out
}

const LOW_RAM_WEBVIEW_ARGS: &str = "--disable-gpu --renderer-process-limit=1 --disable-background-networking --disable-component-update --disable-extensions --disable-sync --disable-gpu-shader-disk-cache --js-flags=--max-old-space-size=64";

pub struct MutableAppState {
    pub config: AppConfig,
    pub config_revision: u64,
    pub discovered_games: Vec<GameEntry>,
    pub latest_snapshot: MonitorSnapshot,
    pub cached_sessions: Vec<GameSessionRecord>,
    pub discord_stats: DiscordDatabaseStats,
    pub hotkey_ok: bool,
    pub startup_synced: bool,
    pub unfocused_in_game_since: Option<Instant>,
}

pub struct AppState {
    pub inner: Mutex<MutableAppState>,
    pub config_transaction: Mutex<()>,
    pub config_service: ConfigService,
    pub startup_service: StartupService,
    pub discovery_service: GameDiscoveryService,
    pub monitor: Arc<GameMonitorService>,
    pub process_controller: Arc<dyn ProcessController>,
    pub cpu_topology: CpuTopologyInfo,
    pub session_stats_service: SessionStatsService,
    pub gpu_preference_service: GpuPreferenceService,
    pub standby_memory_service: StandbyMemoryService,
    pub power_plan_options: Vec<PowerPlanInfo>,
    pub discord_games_service: DiscordGamesService,
    pub tray: Arc<TrayHotkeyManager>,
    pub tray_tx: Sender<TrayEvent>,
    pub hud_toast: Arc<HudToastService>,
    pub is_elevated: bool,
    pub _single_instance: Mutex<Option<SingleInstanceGuard>>,
    pub _game_bar_watcher: Mutex<Option<GameBarRegistryWatcher>>,
    pub _foreground_hook: Mutex<Option<ForegroundHookService>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BootstrapPayload {
    pub config: AppConfig,
    pub config_revision: u64,
    pub snapshot: MonitorSnapshot,
    pub discovered_games: Vec<GameEntry>,
    pub gpu_preferences: HashMap<String, bool>,
    pub sessions: Vec<GameSessionRecord>,
    pub power_plans: Vec<PowerPlanInfo>,
    pub cpu_topology: CpuTopologyInfo,
    pub discord_stats: DiscordDatabaseStats,
    pub resolved_theme: String,
    pub app_version: String,
    pub is_elevated: bool,
    pub has_battery: bool,
    pub hotkey_ok: bool,
    pub startup_synced: bool,
    pub config_dir: String,
}

impl AppState {
    pub fn current_config(&self) -> AppConfig {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).config.clone()
    }

    pub fn compute_gpu_preferences(
        &self,
        config: &AppConfig,
        discovered: &[GameEntry],
    ) -> HashMap<String, bool> {
        let mut map = HashMap::new();
        for g in config.manual_games.iter().chain(discovered.iter()) {
            if let Some(path) = g.executable_path.as_deref() {
                let trimmed = path.trim();
                if !trimmed.is_empty() && !map.contains_key(trimmed) {
                    map.insert(
                        trimmed.to_string(),
                        self.gpu_preference_service
                            .is_high_performance_enabled(Some(trimmed)),
                    );
                }
            }
        }
        map
    }

    pub fn sync_discovered_game_flags(config: &AppConfig, discovered: &mut [GameEntry]) {
        use gamefocus_core::services::discovery::{
            default_discovered_game_enabled, discovered_game_enabled,
        };
        for game in discovered {
            game.is_enabled = default_discovered_game_enabled(game);
            game.is_enabled = discovered_game_enabled(config, game);
        }
    }

    pub fn build_bootstrap_payload(&self) -> BootstrapPayload {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let gpu_preferences =
            self.compute_gpu_preferences(&guard.config, &guard.discovered_games);
        let resolved_theme = resolve_theme_mode(guard.config.theme_preference).to_string();
        BootstrapPayload {
            config: redact_config_for_ui(&guard.config),
            config_revision: guard.config_revision,
            snapshot: guard.latest_snapshot.clone(),
            discovered_games: guard.discovered_games.clone(),
            gpu_preferences,
            sessions: guard.cached_sessions.clone(),
            power_plans: self.power_plan_options.clone(),
            cpu_topology: self.cpu_topology.clone(),
            discord_stats: guard.discord_stats.clone(),
            resolved_theme,
            app_version: env!("GAMEFOCUS_APP_VERSION").to_string(),
            is_elevated: self.is_elevated,
            has_battery: PowerStatusService.get_power_status().has_battery,
            hotkey_ok: guard.hotkey_ok,
            startup_synced: guard.startup_synced,
            config_dir: self
                .config_service
                .config_directory
                .to_string_lossy()
                .into_owned(),
        }
    }
}

pub fn emit_if_window_open<S: Serialize + Clone>(app: &AppHandle, event: &str, payload: S) {
    if app.get_webview_window("main").is_some() {
        let _ = app.emit(event, payload);
    }
}

pub fn open_or_focus_main_window(app: &AppHandle) {
    let app_clone = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_clone.get_webview_window("main") {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
            return;
        }

        let low_ram_webview = app_clone
            .state::<AppState>()
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .low_ram_webview_mode;

        let build_with_args = |use_low_ram: bool| {
            let mut b = WebviewWindowBuilder::new(
                &app_clone,
                "main",
                WebviewUrl::App("index.html".into()),
            )
            .title("GameFocus")
            .inner_size(1080.0, 720.0)
            .min_inner_size(920.0, 600.0)
            .decorations(false)
            .resizable(true)
            .center();
            if use_low_ram {
                b = b.additional_browser_args(LOW_RAM_WEBVIEW_ARGS);
            }
            b.build()
        };

        let win_res = match build_with_args(low_ram_webview) {
            Ok(w) => Ok(w),
            Err(_) if low_ram_webview => build_with_args(false),
            Err(e) => Err(e),
        };

        if let Ok(win) = win_res {
            let app_for_ev = app_clone.clone();
            win.on_window_event(move |event| {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    if !ALLOW_CLOSE_EXIT.load(Ordering::SeqCst) {
                        api.prevent_close();
                        close_or_unload_main_window(&app_for_ev);
                    }
                }
            });
            let _ = win.set_focus();
        }
    });
}

pub fn unload_main_window_to_tray(app: &AppHandle) {
    let app_clone = app.clone();
    let _ = app.run_on_main_thread(move || {
        {
            let state = app_clone.state::<AppState>();
            state
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .unfocused_in_game_since = None;
        }
        if let Some(win) = app_clone.get_webview_window("main") {
            let _ = win.destroy();
        }
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            let _ = Win32ProcessController::trim_current_process_working_set();
        });
    });
}

pub fn close_or_unload_main_window(app: &AppHandle) {
    let app_clone = app.clone();
    let _ = app.run_on_main_thread(move || {
        let state = app_clone.state::<AppState>();
        let minimize_to_tray = state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .minimize_to_tray_on_close;
        if minimize_to_tray {
            unload_main_window_to_tray(&app_clone);
        } else {
            let _ = state.tray_tx.send(TrayEvent::ExitRequested);
        }
    });
}

pub fn shutdown_application_cleanly(app: &AppHandle) {
    ALLOW_CLOSE_EXIT.store(true, Ordering::SeqCst);
    let state = app.state::<AppState>();
    state.monitor.stop();
    state.monitor.restore_all();
    state.hud_toast.shutdown_now();
    state.tray.shutdown_now();
    if let Ok(mut guard) = state._single_instance.lock() {
        if let Some(ref mut single) = *guard {
            // Keep the mutex held until the OS tears down the process so Inno Setup waits for WebView2.
            single.stop_listeners();
        }
    }
    if let Ok(mut guard) = state._game_bar_watcher.lock() {
        *guard = None;
    }
    if let Ok(mut guard) = state._foreground_hook.lock() {
        *guard = None;
    }
    let app_for_exit = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_for_exit.get_webview_window("main") {
            let _ = win.destroy();
        }
        app_for_exit.exit(0);
    });
}
