use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::thread;

use chrono::{DateTime, Local};
use egui::{
    Align, Button, Color32, Context, Frame, Layout, Margin, RichText, Rounding, Stroke, Ui,
    ViewportCommand,
};
use egui_extras::{Column, TableBuilder};
use gamefocus_core::models::{
    AppConfig, AppRule, BackgroundProcessInfo, GameEntry, GameProfileMode, GameSessionRecord,
    GameSource, MonitorSnapshot, ThrottleAction,
};
use gamefocus_core::native::win32::to_wide_null;
use gamefocus_core::services::config::ConfigService;
use gamefocus_core::services::cpu_topology::CpuTopologyInfo;
use gamefocus_core::services::discord_games::{
    DiscordDatabaseStats, DiscordGameDatabase, DiscordGamesService,
};
use gamefocus_core::services::discovery::{GameBarRegistryWatcher, GameDiscoveryService};
use gamefocus_core::services::gpu_preference::GpuPreferenceService;
use gamefocus_core::services::monitor::GameMonitorService;
use gamefocus_core::services::power_plan::PowerPlanInfo;
use gamefocus_core::services::process_controller::{ProcessController, RunningProcessSnapshot};
use gamefocus_core::services::rules::{RulePresetKind, RulesEngine};
use gamefocus_core::services::session_stats::SessionStatsService;
use gamefocus_core::services::standby_memory::StandbyMemoryService;
use gamefocus_core::services::startup::StartupService;
use gamefocus_core::services::torrent::TorrentControlService;
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GetWindowTextW, PostMessageW, SetForegroundWindow, ShowWindow, SW_HIDE,
    SW_RESTORE, SW_SHOW, WM_CLOSE,
};

use crate::hotkeys::{format_hotkey, is_standalone_allowed_key};
use crate::single_instance::SingleInstanceGuard;
use crate::theme::{apply_dwm_dark_titlebar, install_windows_cyrillic_fonts, AppPalette};
use crate::tray_hotkey::TrayHotkeyManager;
use crate::ui::dashboard::{render_dashboard, status_badge_and_color};
use crate::ui::games::render_games;
use crate::ui::rules::render_rules;
use crate::ui::settings::render_settings;
use crate::ui::stats::render_stats;
use crate::ui::{
    paint_dot, primary_button, secondary_button, small_action_button, styled_text_edit,
    DashboardSortMode, DashboardTableMode, NavTab, ProcessPickerTarget, RuleFilterMode,
};

pub const GLOBAL_SCOPE_ID: &str = "__GLOBAL__";

pub static MAIN_WINDOW_HWND: AtomicUsize = AtomicUsize::new(0);
pub static ALLOW_CLOSE_EXIT: AtomicBool = AtomicBool::new(false);

pub enum UiBackgroundMsg {
    Snapshot(MonitorSnapshot),
    SessionCompleted,
    TorrentTestResult(String),
    DiscordDbUpdated {
        result: Result<DiscordDatabaseStats, String>,
        db: Option<Arc<DiscordGameDatabase>>,
        log_errors: bool,
    },
    GameBarRegistryChanged,
    ConfigSyncedFromTray(AppConfig),
    ShowMainWindow,
    ForceCloseWindow,
}

pub fn detect_main_hwnd_for_current_thread() -> usize {
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let mut buf = [0u16; 128];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len > 0 {
            let title = String::from_utf16_lossy(&buf[..len as usize]);
            if title == "GameFocus" {
                *(lparam as *mut usize) = hwnd as usize;
                return 0;
            }
        }
        1
    }

    let mut found = 0usize;
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(cb), &mut found as *mut usize as LPARAM);
    }
    if found != 0 {
        MAIN_WINDOW_HWND.store(found, Ordering::SeqCst);
    }
    found
}

pub fn restore_main_window_win32() {
    let hwnd_val = MAIN_WINDOW_HWND.load(Ordering::SeqCst);
    if hwnd_val != 0 {
        unsafe {
            let hwnd = hwnd_val as HWND;
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

pub fn post_close_main_window_win32() {
    let hwnd_val = MAIN_WINDOW_HWND.load(Ordering::SeqCst);
    if hwnd_val != 0 {
        unsafe {
            let _ = PostMessageW(hwnd_val as HWND, WM_CLOSE, 0, 0);
        }
    }
}

pub struct AppServicesInit {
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
    pub initial_config: AppConfig,
    pub initial_discovered_games: Vec<GameEntry>,
    pub initial_hotkey_ok: bool,
    pub tray: Arc<TrayHotkeyManager>,
    pub ui_tx: Sender<UiBackgroundMsg>,
    pub ui_rx: Receiver<UiBackgroundMsg>,
    pub single_instance: Option<SingleInstanceGuard>,
    pub discord_games_service: DiscordGamesService,
    pub initial_discord_db_stats: DiscordDatabaseStats,
    pub discord_db_needs_auto_refresh: bool,
    pub request_repaint: Arc<dyn Fn() + Send + Sync>,
    pub game_bar_watcher: Option<GameBarRegistryWatcher>,
}

pub struct GameFocusApp {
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

    pub config: AppConfig,
    pub discovered_games: Vec<GameEntry>,
    pub snapshot: MonitorSnapshot,
    pub cached_sessions: Vec<GameSessionRecord>,

    pub active_tab: NavTab,
    pub dashboard_table_mode: DashboardTableMode,
    pub dashboard_sort_mode: DashboardSortMode,
    pub game_search_text: String,
    pub log_search_text: String,
    pub selected_stats_session_id: Option<String>,
    pub rule_search_text: String,
    pub rule_filter_mode: RuleFilterMode,
    pub selected_rule_scope_id: String,
    pub new_rule_process_name: String,
    pub new_rule_action: ThrottleAction,
    pub new_rule_note: String,

    pub torrent_test_result: String,
    pub standby_manual_result: String,
    pub discord_games_service: DiscordGamesService,
    pub discord_db_status: String,
    pub discord_db_updating: bool,
    pub startup_status_hint: String,
    pub hotkey_status_hint: String,
    pub is_recording_hotkey: bool,
    pub hotkey_recording_preview: Option<String>,

    pub is_elevated: bool,
    pub palette: AppPalette,

    pub picker_open: bool,
    pub picker_target: ProcessPickerTarget,
    pub picker_search: String,
    pub picker_processes: Vec<RunningProcessSnapshot>,
    pub picker_selected_pid: Option<u32>,

    pub pending_kill_game: Option<(u32, String)>,

    tray: Arc<TrayHotkeyManager>,
    ui_tx: Sender<UiBackgroundMsg>,
    ui_rx: Receiver<UiBackgroundMsg>,
    request_repaint: Arc<dyn Fn() + Send + Sync>,
    _single_instance: Option<SingleInstanceGuard>,
    _game_bar_watcher: Option<GameBarRegistryWatcher>,
    cleaned_up: bool,
}

impl GameFocusApp {
    pub fn new(cc: &eframe::CreationContext<'_>, init: AppServicesInit) -> Self {
        install_windows_cyrillic_fonts(&cc.egui_ctx);
        let palette = AppPalette::resolve(init.initial_config.theme_preference);
        palette.apply_to_egui(&cc.egui_ctx);

        let hwnd = detect_main_hwnd_for_current_thread();
        if hwnd != 0 {
            apply_dwm_dark_titlebar(hwnd as HWND, palette.is_dark);
        }

        let sessions = init.session_stats_service.load_all();
        let hint = if !init.initial_config.global_hotkey_enabled {
            "Горячая клавиша выключена".to_string()
        } else if init.initial_hotkey_ok {
            "Нажмите на кнопку и задайте любую комбинацию (Esc — отмена)".to_string()
        } else {
            "Эта комбинация занята другой программой — выберите другую.".to_string()
        };

        let auto_refresh_discord = init.discord_db_needs_auto_refresh;
        let initial_discord_status = Self::format_discord_db_status(&init.initial_discord_db_stats);

        let mut app = Self {
            config_service: init.config_service,
            startup_service: init.startup_service,
            discovery_service: init.discovery_service,
            monitor: init.monitor,
            process_controller: init.process_controller,
            cpu_topology: init.cpu_topology,
            session_stats_service: init.session_stats_service,
            gpu_preference_service: init.gpu_preference_service,
            standby_memory_service: init.standby_memory_service,
            power_plan_options: init.power_plan_options,
            config: init.initial_config,
            discovered_games: init.initial_discovered_games,
            snapshot: MonitorSnapshot {
                is_monitoring_enabled: true,
                ..Default::default()
            },
            cached_sessions: sessions,
            active_tab: NavTab::Dashboard,
            dashboard_table_mode: DashboardTableMode::Throttled,
            dashboard_sort_mode: DashboardSortMode::Default,
            game_search_text: String::new(),
            log_search_text: String::new(),
            selected_stats_session_id: None,
            rule_search_text: String::new(),
            rule_filter_mode: RuleFilterMode::All,
            selected_rule_scope_id: GLOBAL_SCOPE_ID.to_string(),
            new_rule_process_name: String::new(),
            new_rule_action: ThrottleAction::Ignore,
            new_rule_note: String::new(),
            torrent_test_result: String::new(),
            standby_manual_result: String::new(),
            discord_games_service: init.discord_games_service,
            discord_db_status: initial_discord_status,
            discord_db_updating: false,
            startup_status_hint: String::new(),
            hotkey_status_hint: hint,
            is_recording_hotkey: false,
            hotkey_recording_preview: None,
            is_elevated: StartupService::is_current_process_elevated(),
            palette,
            picker_open: false,
            picker_target: ProcessPickerTarget::ManualGame,
            picker_search: String::new(),
            picker_processes: Vec::new(),
            picker_selected_pid: None,
            pending_kill_game: None,
            tray: init.tray,
            ui_tx: init.ui_tx,
            ui_rx: init.ui_rx,
            request_repaint: init.request_repaint,
            _single_instance: init.single_instance,
            _game_bar_watcher: init.game_bar_watcher,
            cleaned_up: false,
        };

        // Sync initial discovered enablement
        app.sync_discovered_game_flags();
        if auto_refresh_discord {
            app.refresh_discord_db_async(false);
        }
        app
    }

    fn format_discord_db_status(stats: &DiscordDatabaseStats) -> String {
        if stats.game_count == 0 {
            return "База Discord ещё не загружена".to_string();
        }
        let date_str = stats
            .updated_at_utc
            .map(|dt| {
                let local_dt: DateTime<Local> = DateTime::from(dt);
                format!(" (обновлено {})", local_dt.format("%d.%m.%Y"))
            })
            .unwrap_or_default();
        format!("База Discord: {} игр{}", stats.game_count, date_str)
    }

    pub fn refresh_discord_db_async(&mut self, log_errors: bool) {
        if self.discord_db_updating {
            return;
        }
        self.discord_db_updating = true;
        self.discord_db_status = "Обновление базы Discord...".to_string();
        let svc = self.discord_games_service.clone();
        let tx = self.ui_tx.clone();
        let repaint = Arc::clone(&self.request_repaint);
        thread::spawn(move || {
            let msg = match svc.refresh_from_network() {
                Ok(db) => {
                    let stats = db.stats();
                    UiBackgroundMsg::DiscordDbUpdated {
                        result: Ok(stats),
                        db: Some(Arc::new(db)),
                        log_errors,
                    }
                }
                Err(e) => UiBackgroundMsg::DiscordDbUpdated {
                    result: Err(e),
                    db: None,
                    log_errors,
                },
            };
            let _ = tx.send(msg);
            repaint();
        });
    }

    fn sync_discovered_game_flags(&mut self) {
        let disabled: HashSet<String> = self
            .config
            .disabled_discovered_game_ids
            .iter()
            .map(|s| s.to_lowercase())
            .collect();
        let enabled: HashSet<String> = self
            .config
            .enabled_discovered_game_ids
            .iter()
            .map(|s| s.to_lowercase())
            .collect();
        for g in &mut self.discovered_games {
            let id_l = g.id.to_lowercase();
            if disabled.contains(&id_l) {
                g.is_enabled = false;
            } else if enabled.contains(&id_l) {
                g.is_enabled = true;
            }
        }
    }

    pub fn enabled_games_count(&self) -> usize {
        self.discovered_games
            .iter()
            .chain(self.config.manual_games.iter())
            .filter(|g| g.is_enabled)
            .count()
    }

    pub fn save_and_apply_config(&self, re_evaluate: bool) {
        let _ = self.config_service.save(&self.config);
        self.monitor.update_config(self.config.clone());
        if re_evaluate {
            self.monitor.trigger_immediate_tick_async();
        }
    }

    pub fn on_theme_changed(&mut self, ctx: &Context) {
        self.palette = AppPalette::resolve(self.config.theme_preference);
        self.palette.apply_to_egui(ctx);
        let hwnd = MAIN_WINDOW_HWND.load(Ordering::SeqCst);
        if hwnd != 0 {
            apply_dwm_dark_titlebar(hwnd as HWND, self.palette.is_dark);
        }
        self.save_and_apply_config(false);
    }

    pub fn toggle_force_mode(&mut self) {
        let new_val = !self.monitor.is_force_game_mode();
        self.monitor.set_force_game_mode(new_val);
        if new_val && !self.config.monitoring_enabled {
            self.config.monitoring_enabled = true;
            let _ = self.config_service.save(&self.config);
            self.monitor.update_config(self.config.clone());
        }
        self.monitor.trigger_immediate_tick_async();
    }

    pub fn toggle_temporary_pause(&mut self) {
        if self.monitor.is_temporarily_paused() {
            self.monitor.cancel_temporary_pause();
        } else {
            self.monitor.pause_temporarily(300);
        }
        self.monitor.trigger_immediate_tick_async();
    }

    pub fn toggle_monitoring(&mut self) {
        self.config.monitoring_enabled = !self.config.monitoring_enabled;
        self.monitor
            .set_monitoring_enabled(self.config.monitoring_enabled);
        self.save_and_apply_config(true);
    }

    pub fn accept_suggested_game(&mut self) {
        let Some(sug) = self.snapshot.suggested_game.clone() else {
            return;
        };
        if !sug.executable_path.trim().is_empty() {
            self.add_manual_game_from_path(&sug.executable_path);
        }
    }

    pub fn dismiss_suggested_game(&mut self) {
        let Some(sug) = self.snapshot.suggested_game.clone() else {
            return;
        };
        let norm = AppRule::normalize_process_name(Some(&sug.process_name));
        if !norm.is_empty() {
            self.config.dismissed_suggested_games.insert(norm);
            self.save_and_apply_config(true);
        }
    }

    pub fn cycle_ram_sort(&mut self) {
        self.dashboard_sort_mode = match self.dashboard_sort_mode {
            DashboardSortMode::RamDesc => DashboardSortMode::RamAsc,
            DashboardSortMode::RamAsc => DashboardSortMode::Default,
            _ => DashboardSortMode::RamDesc,
        };
    }

    pub fn toggle_column_sort(&mut self, member: &str) {
        self.dashboard_sort_mode = match member {
            "WorkingSetMb" => {
                if self.dashboard_sort_mode == DashboardSortMode::RamDesc {
                    DashboardSortMode::RamAsc
                } else {
                    DashboardSortMode::RamDesc
                }
            }
            "CpuPercent" => {
                if self.dashboard_sort_mode == DashboardSortMode::CpuDesc {
                    DashboardSortMode::CpuAsc
                } else {
                    DashboardSortMode::CpuDesc
                }
            }
            "ProcessName" => {
                if self.dashboard_sort_mode == DashboardSortMode::NameAsc {
                    DashboardSortMode::NameDesc
                } else {
                    DashboardSortMode::NameAsc
                }
            }
            "Pid" => {
                if self.dashboard_sort_mode == DashboardSortMode::PidAsc {
                    DashboardSortMode::PidDesc
                } else {
                    DashboardSortMode::PidAsc
                }
            }
            _ => DashboardSortMode::Default,
        };
    }

    pub fn whitelist_process_by_name(&mut self, process_name: &str) {
        let norm = AppRule::normalize_process_name(Some(process_name));
        if norm.is_empty() {
            return;
        }
        if let Some(existing) = self
            .config
            .rules
            .iter_mut()
            .find(|r| AppRule::normalize_process_name(Some(&r.process_name)) == norm)
        {
            existing.action = ThrottleAction::Ignore;
        } else {
            self.config
                .rules
                .push(AppRule::new(&norm, ThrottleAction::Ignore, "Добавлено вручную"));
        }
        self.monitor
            .log_external_message(&format!("{}.exe добавлен в белый список", norm));
        self.save_and_apply_config(true);
    }

    pub fn exempt_process_for_session(&mut self, pid: u32) {
        self.monitor.exempt_pid_for_session(pid);
        self.monitor.trigger_immediate_tick_async();
    }

    pub fn apply_rule_preset(&mut self, kind: RulePresetKind) {
        let preset = RulesEngine::preset_rules(kind);
        let list = self.get_or_create_active_rule_list_mut();
        let mut added = 0usize;
        for rule in preset {
            let norm = AppRule::normalize_process_name(Some(&rule.process_name));
            if norm.is_empty() {
                continue;
            }
            let exists = list
                .iter()
                .any(|r| AppRule::normalize_process_name(Some(&r.process_name)) == norm);
            if !exists {
                list.push(rule);
                added += 1;
            }
        }
        if added > 0 {
            self.monitor
                .log_external_message(&format!("Добавлены правила из пресета: {}", added));
            self.save_and_apply_config(true);
        } else {
            self.monitor
                .log_external_message("Все процессы из выбранного пресета уже есть в правилах");
        }
    }

    pub fn add_global_rule_quick(&mut self, process_name: &str, action: ThrottleAction, note: &str) {
        let norm = AppRule::normalize_process_name(Some(process_name));
        if norm.is_empty() {
            return;
        }
        if let Some(existing) = self
            .config
            .rules
            .iter_mut()
            .find(|r| AppRule::normalize_process_name(Some(&r.process_name)) == norm)
        {
            existing.action = action;
            if existing.note.trim().is_empty() {
                existing.note = note.to_string();
            }
        } else {
            self.config.rules.push(AppRule::new(&norm, action, note));
        }
        self.monitor
            .log_external_message(&format!("Добавлено правило для {}.exe", norm));
        self.save_and_apply_config(true);
    }

    pub fn toggle_whitelist_for_background(&mut self, bg: &BackgroundProcessInfo) {
        let norm = AppRule::normalize_process_name(Some(&bg.process_name));
        if norm.is_empty() {
            return;
        }
        if bg.is_whitelisted {
            self.config
                .rules
                .retain(|r| AppRule::normalize_process_name(Some(&r.process_name)) != norm);
            self.monitor
                .log_external_message(&format!("{}.exe убран из белого списка", norm));
            self.save_and_apply_config(true);
        } else {
            self.whitelist_process_by_name(&norm);
        }
    }

    pub fn rescan_games(&mut self) {
        let disabled: HashSet<String> = self
            .config
            .disabled_discovered_game_ids
            .iter()
            .cloned()
            .collect();
        let enabled: HashSet<String> = self
            .config
            .enabled_discovered_game_ids
            .iter()
            .cloned()
            .collect();
        self.discovered_games = self
            .discovery_service
            .discover_games_with_options(
                Some(&disabled),
                Some(&enabled),
                self.config.discover_game_bar_games,
            );
        self.monitor
            .update_discovered_games(self.discovered_games.clone());
        self.monitor
            .log_external_message(&format!("Найдено игр: {}", self.discovered_games.len()));
        self.monitor.trigger_immediate_tick_async();
    }

    pub fn add_manual_game_from_path(&mut self, exe_path: &str) {
        if exe_path.trim().is_empty() {
            return;
        }
        let norm = AppRule::normalize_process_name(Some(exe_path));
        if norm.is_empty() {
            return;
        }
        let dir = Path::new(exe_path)
            .parent()
            .map(|p| p.to_string_lossy().into_owned());
        let name = Path::new(exe_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&norm)
            .to_string();
        let id = format!("manual:{}", exe_path.to_lowercase());

        if let Some(existing) = self
            .config
            .manual_games
            .iter_mut()
            .find(|g| g.id.eq_ignore_ascii_case(&id))
        {
            existing.is_enabled = true;
        } else {
            self.config.manual_games.push(GameEntry {
                id,
                name: name.clone(),
                source: GameSource::Manual,
                install_directory: dir,
                executable_names: vec![norm],
                executable_path: Some(exe_path.to_string()),
                is_manual: true,
                is_enabled: true,
            });
        }
        self.monitor
            .log_external_message(&format!("Добавлена игра: {}", name));
        self.save_and_apply_config(true);
    }

    pub fn set_game_enabled(&mut self, id: &str, is_manual: bool, enabled: bool) {
        if is_manual {
            if let Some(g) = self
                .config
                .manual_games
                .iter_mut()
                .find(|g| g.id.eq_ignore_ascii_case(id))
            {
                g.is_enabled = enabled;
            }
        } else {
            for g in &mut self.discovered_games {
                if g.id.eq_ignore_ascii_case(id) {
                    g.is_enabled = enabled;
                }
            }
            self.config
                .disabled_discovered_game_ids
                .retain(|x| !x.eq_ignore_ascii_case(id));
            self.config
                .enabled_discovered_game_ids
                .retain(|x| !x.eq_ignore_ascii_case(id));
            if enabled {
                self.config.enabled_discovered_game_ids.insert(id.to_string());
            } else {
                self.config.disabled_discovered_game_ids.insert(id.to_string());
            }
            self.monitor
                .update_discovered_games(self.discovered_games.clone());
        }
        self.save_and_apply_config(true);
    }

    pub fn set_game_profile(&mut self, id: &str, profile: GameProfileMode) {
        self.config
            .game_profiles
            .retain(|k, _| !k.eq_ignore_ascii_case(id));
        if profile != GameProfileMode::Default {
            self.config.game_profiles.insert(id.to_string(), profile);
        }
        self.save_and_apply_config(true);
    }

    pub fn remove_manual_game(&mut self, id: &str) {
        self.config
            .manual_games
            .retain(|g| !g.id.eq_ignore_ascii_case(id));
        self.config
            .game_profiles
            .retain(|k, _| !k.eq_ignore_ascii_case(id));
        self.config
            .per_game_rules
            .retain(|k, _| !k.eq_ignore_ascii_case(id));
        self.save_and_apply_config(true);
    }

    pub fn active_scope_rules_cloned(&self) -> Vec<AppRule> {
        if self.selected_rule_scope_id == GLOBAL_SCOPE_ID {
            return self.config.rules.clone();
        }
        self.config
            .per_game_rules
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&self.selected_rule_scope_id))
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }

    pub fn add_or_update_rule_from_inputs(&mut self) {
        let norm = AppRule::normalize_process_name(Some(&self.new_rule_process_name));
        if norm.is_empty() {
            return;
        }
        let note = self.new_rule_note.trim().to_string();
        let action = self.new_rule_action;

        let list = self.get_or_create_active_rule_list_mut();
        if let Some(existing) = list
            .iter_mut()
            .find(|r| AppRule::normalize_process_name(Some(&r.process_name)) == norm)
        {
            existing.action = action;
            if !note.is_empty() {
                existing.note = note;
            }
        } else {
            list.push(AppRule::new(&norm, action, &note));
        }
        self.new_rule_process_name.clear();
        self.new_rule_note.clear();
        self.save_and_apply_config(true);
    }

    pub fn update_rule_action_in_scope(&mut self, process_name: &str, action: ThrottleAction) {
        let norm = AppRule::normalize_process_name(Some(process_name));
        let list = self.get_or_create_active_rule_list_mut();
        if let Some(r) = list
            .iter_mut()
            .find(|r| AppRule::normalize_process_name(Some(&r.process_name)) == norm)
        {
            r.action = action;
        }
        self.save_and_apply_config(true);
    }

    pub fn remove_rule_in_scope(&mut self, process_name: &str) {
        let norm = AppRule::normalize_process_name(Some(process_name));
        if self.selected_rule_scope_id == GLOBAL_SCOPE_ID {
            self.config
                .rules
                .retain(|r| AppRule::normalize_process_name(Some(&r.process_name)) != norm);
        } else if let Some(key) = self
            .config
            .per_game_rules
            .keys()
            .find(|k| k.eq_ignore_ascii_case(&self.selected_rule_scope_id))
            .cloned()
        {
            if let Some(list) = self.config.per_game_rules.get_mut(&key) {
                list.retain(|r| AppRule::normalize_process_name(Some(&r.process_name)) != norm);
                if list.is_empty() {
                    self.config.per_game_rules.remove(&key);
                }
            }
        }
        self.save_and_apply_config(true);
    }

    fn get_or_create_active_rule_list_mut(&mut self) -> &mut Vec<AppRule> {
        if self.selected_rule_scope_id == GLOBAL_SCOPE_ID {
            return &mut self.config.rules;
        }
        let existing_key = self
            .config
            .per_game_rules
            .keys()
            .find(|k| k.eq_ignore_ascii_case(&self.selected_rule_scope_id))
            .cloned()
            .unwrap_or_else(|| self.selected_rule_scope_id.clone());
        self.config.per_game_rules.entry(existing_key).or_default()
    }

    pub fn clear_statistics(&mut self) {
        self.session_stats_service.clear_all();
        self.cached_sessions.clear();
    }

    pub fn purge_standby_now(&mut self) {
        if !self.is_elevated {
            self.standby_manual_result = "Нужны права администратора".to_string();
            return;
        }
        let before = self.process_controller.get_available_physical_memory_mb();
        let ok = self.standby_memory_service.purge_standby_list();
        let after = self.process_controller.get_available_physical_memory_mb();
        self.standby_manual_result = if ok {
            let delta = after.saturating_sub(before);
            format!("Очищено (+{} МБ свободно)", delta)
        } else {
            "Не удалось очистить Standby RAM".to_string()
        };
    }

    pub fn test_torrent_connection_async(&mut self) {
        self.torrent_test_result = "Проверка подключения...".to_string();
        let cfg = self.config.clone();
        let tx = self.ui_tx.clone();
        thread::spawn(move || {
            let mut tc = TorrentControlService::default();
            let (_, msg) = tc.test_connection(&cfg);
            let _ = tx.send(UiBackgroundMsg::TorrentTestResult(msg));
        });
    }

    pub fn toggle_hotkey_recording(&mut self) {
        if self.is_recording_hotkey {
            self.cancel_hotkey_recording();
        } else {
            self.is_recording_hotkey = true;
            self.hotkey_recording_preview = Some("Нажмите клавиши...".to_string());
            let _ = self.tray.update_hotkey(false, &self.config.global_hotkey_preset);
            self.hotkey_status_hint =
                "Нажмите нужную комбинацию клавиш (Esc — отмена)".to_string();
        }
    }

    pub fn cancel_hotkey_recording(&mut self) {
        if !self.is_recording_hotkey {
            return;
        }
        self.is_recording_hotkey = false;
        self.hotkey_recording_preview = None;
        self.apply_hotkey_registration();
    }

    pub fn reset_hotkey_default(&mut self) {
        self.is_recording_hotkey = false;
        self.hotkey_recording_preview = None;
        self.config.global_hotkey_preset = "Ctrl+Alt+G".to_string();
        self.config.global_hotkey_enabled = true;
        self.apply_hotkey_registration();
        self.save_and_apply_config(false);
    }

    pub fn apply_hotkey_registration(&mut self) {
        if !self.config.global_hotkey_enabled {
            let _ = self.tray.update_hotkey(false, &self.config.global_hotkey_preset);
            self.hotkey_status_hint = "Горячая клавиша выключена".to_string();
            return;
        }
        let ok = self.tray.update_hotkey(true, &self.config.global_hotkey_preset);
        self.hotkey_status_hint = if ok {
            "Нажмите на кнопку и задайте любую комбинацию (Esc — отмена)".to_string()
        } else {
            "Эта комбинация занята другой программой — выберите другую.".to_string()
        };
    }

    fn handle_hotkey_recording_input(&mut self, ctx: &Context) {
        if !self.is_recording_hotkey {
            return;
        }
        ctx.input(|i| {
            let mods = i.modifiers;
            if mods.ctrl || mods.alt || mods.shift {
                let mut parts = Vec::new();
                if mods.ctrl {
                    parts.push("Ctrl");
                }
                if mods.alt {
                    parts.push("Alt");
                }
                if mods.shift {
                    parts.push("Shift");
                }
                self.hotkey_recording_preview = Some(format!("{}+...", parts.join("+")));
            } else {
                self.hotkey_recording_preview = Some("Нажмите клавиши...".to_string());
            }

            for ev in &i.events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = ev
                {
                    if *key == egui::Key::Escape && !modifiers.ctrl && !modifiers.alt && !modifiers.shift {
                        self.cancel_hotkey_recording();
                        return;
                    }
                    let has_mod = modifiers.ctrl || modifiers.alt || modifiers.shift;
                    if !has_mod && !is_standalone_allowed_key(*key) {
                        self.hotkey_status_hint =
                            "Добавьте Ctrl / Alt / Shift или нажмите F1–F12".to_string();
                        return;
                    }

                    let formatted = format_hotkey(*modifiers, *key);
                    self.is_recording_hotkey = false;
                    self.hotkey_recording_preview = None;
                    self.config.global_hotkey_preset = formatted;
                    self.config.global_hotkey_enabled = true;
                    self.apply_hotkey_registration();
                    self.save_and_apply_config(false);
                    return;
                }
            }
        });
    }

    pub fn import_config_from(&mut self, path: &Path, ctx: &Context) {
        match self.config_service.import_from(path) {
            Ok(loaded) => {
                self.config = loaded;
                self.sync_discovered_game_flags();
                self.palette = AppPalette::resolve(self.config.theme_preference);
                self.palette.apply_to_egui(ctx);
                let hwnd = MAIN_WINDOW_HWND.load(Ordering::SeqCst);
                if hwnd != 0 {
                    apply_dwm_dark_titlebar(hwnd as HWND, self.palette.is_dark);
                }
                self.apply_hotkey_registration();
                self.monitor
                    .update_discovered_games(self.discovered_games.clone());
                self.monitor.update_config(self.config.clone());
                self.monitor
                    .log_external_message("Настройки импортированы из файла");
                self.monitor.trigger_immediate_tick_async();
            }
            Err(e) => {
                self.monitor
                    .log_external_message(&format!("Ошибка импорта: {}", e));
            }
        }
    }

    pub fn reset_defaults(&mut self, ctx: &Context) {
        self.config = AppConfig::create_default();
        self.sync_discovered_game_flags();
        self.palette = AppPalette::resolve(self.config.theme_preference);
        self.palette.apply_to_egui(ctx);
        let hwnd = MAIN_WINDOW_HWND.load(Ordering::SeqCst);
        if hwnd != 0 {
            apply_dwm_dark_titlebar(hwnd as HWND, self.palette.is_dark);
        }
        self.apply_hotkey_registration();
        self.monitor
            .update_discovered_games(self.discovered_games.clone());
        self.save_and_apply_config(true);
        self.monitor
            .log_external_message("Настройки сброшены по умолчанию");
    }

    pub fn open_process_picker(&mut self, target: ProcessPickerTarget) {
        self.picker_target = target;
        self.picker_search.clear();
        self.picker_selected_pid = None;
        let current_pid = self.process_controller.current_process_id();
        let all = self.process_controller.get_session_processes();
        let mut by_name: HashMap<String, RunningProcessSnapshot> = HashMap::new();
        for p in all {
            if p.pid == current_pid
                || (target == ProcessPickerTarget::ManualGame && p.session_id == 0)
            {
                continue;
            }
            let key = p.process_name.to_lowercase();
            match by_name.get(&key) {
                Some(prev) if prev.working_set_mb >= p.working_set_mb => {}
                _ => {
                    by_name.insert(key, p);
                }
            }
        }
        let mut list: Vec<RunningProcessSnapshot> = by_name.into_values().collect();
        list.sort_by(|a, b| {
            b.working_set_mb
                .partial_cmp(&a.working_set_mb)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        self.picker_processes = list;
        self.picker_open = true;
    }

    fn process_background_events(&mut self, ctx: &Context) {
        while let Ok(msg) = self.ui_rx.try_recv() {
            match msg {
                UiBackgroundMsg::Snapshot(snap) => {
                    self.tray.update_snapshot(&snap);
                    self.snapshot = snap;
                }
                UiBackgroundMsg::SessionCompleted => {
                    self.cached_sessions = self.session_stats_service.load_all();
                }
                UiBackgroundMsg::TorrentTestResult(txt) => {
                    self.torrent_test_result = txt;
                }
                UiBackgroundMsg::DiscordDbUpdated {
                    result,
                    db,
                    log_errors,
                } => {
                    self.discord_db_updating = false;
                    match (result, db) {
                        (Ok(stats), Some(database)) => {
                            self.monitor.update_discord_database(database);
                            self.monitor.trigger_immediate_tick_async();
                            self.discord_db_status = Self::format_discord_db_status(&stats);
                            self.monitor.log_external_message(&format!(
                                "База игр Discord обновлена: {} игр",
                                stats.game_count
                            ));
                        }
                        (Err(e), _) => {
                            self.discord_db_status = format!("Ошибка обновления Discord: {}", e);
                            if log_errors {
                                self.monitor
                                    .log_external_message(&self.discord_db_status);
                            }
                        }
                        (Ok(stats), None) => {
                            self.discord_db_status = Self::format_discord_db_status(&stats);
                        }
                    }
                }
                UiBackgroundMsg::GameBarRegistryChanged => {
                    if self.config.discover_game_bar_games {
                        let old_ids: HashSet<String> = self
                            .discovered_games
                            .iter()
                            .map(|g| g.id.to_lowercase())
                            .collect();
                        let updated = self.discovery_service.discover_games_with_options(
                            Some(&self.config.disabled_discovered_game_ids),
                            Some(&self.config.enabled_discovered_game_ids),
                            true,
                        );
                        let new_ids: HashSet<String> =
                            updated.iter().map(|g| g.id.to_lowercase()).collect();
                        if new_ids != old_ids {
                            self.discovered_games = updated;
                            self.monitor
                                .update_discovered_games(self.discovered_games.clone());
                            self.monitor.log_external_message(&format!(
                                "Автопоиск Game Bar: найдено игр: {}",
                                self.discovered_games.len()
                            ));
                            self.monitor.trigger_immediate_tick_async();
                        }
                    }
                }
                UiBackgroundMsg::ConfigSyncedFromTray(cfg) => {
                    self.config = cfg;
                }
                UiBackgroundMsg::ShowMainWindow => {
                    restore_main_window_win32();
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                UiBackgroundMsg::ForceCloseWindow => {
                    self.cleanup_before_exit();
                    ALLOW_CLOSE_EXIT.store(true, Ordering::SeqCst);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
    }

    fn cleanup_before_exit(&mut self) {
        if self.cleaned_up {
            return;
        }
        self.cleaned_up = true;
        self._game_bar_watcher.take();
        self.monitor.stop();
        self.monitor.restore_all();
    }

    fn render_sidebar(&mut self, ui: &mut Ui) {
        let palette = self.palette.clone();
        Frame::none()
            .fill(palette.bg_sidebar)
            .stroke(Stroke::new(1.0_f32, palette.border_subtle))
            .inner_margin(Margin::symmetric(14.0, 18.0))
            .show(ui, |ui| {
                ui.set_min_width(182.0);
                ui.set_max_width(182.0);
                ui.set_min_height(ui.available_height());

                ui.label(
                    RichText::new("GameFocus")
                        .size(20.0)
                        .strong()
                        .color(palette.text_strong),
                );
                ui.label(
                    RichText::new("Контроль фона в играх")
                        .size(12.0)
                        .color(palette.text_secondary),
                );
                ui.add_space(20.0);

                for (tab, label) in [
                    (NavTab::Dashboard, "Обзор"),
                    (NavTab::Games, "Игры"),
                    (NavTab::Rules, "Правила"),
                    (NavTab::Stats, "Статистика"),
                    (NavTab::Settings, "Настройки"),
                ] {
                    let selected = self.active_tab == tab;
                    let fill = if selected {
                        palette.bg_nav_selected
                    } else {
                        Color32::TRANSPARENT
                    };
                    let txt_color = if selected {
                        palette.text_strong
                    } else {
                        palette.text_secondary
                    };
                    let resp = Frame::none()
                        .fill(fill)
                        .rounding(Rounding::same(6.0))
                        .inner_margin(Margin::symmetric(10.0, 8.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                if selected {
                                    let (bar_rect, _) = ui.allocate_exact_size(
                                        egui::vec2(3.0, 16.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().rect_filled(
                                        bar_rect,
                                        Rounding::same(1.5),
                                        palette.accent,
                                    );
                                } else {
                                    ui.add_space(3.0);
                                }
                                ui.add_space(4.0);
                                let lbl = ui.label(
                                    RichText::new(label).size(14.0).color(txt_color),
                                );
                                let _ = lbl;
                            });
                        })
                        .response
                        .interact(egui::Sense::click());
                    if resp.clicked() {
                        self.active_tab = tab;
                        if tab == NavTab::Stats {
                            self.cached_sessions = self.session_stats_service.load_all();
                        }
                    }
                    ui.add_space(2.0);
                }

                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    let (badge_text, badge_color) =
                        status_badge_and_color(&self.snapshot, &palette);
                    Frame::none()
                        .fill(palette.bg_surface_alt)
                        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(10.0, 9.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                paint_dot(ui, 4.5, badge_color);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(badge_text)
                                            .size(12.0)
                                            .strong()
                                            .color(palette.text_primary),
                                    )
                                    .truncate(),
                                );
                            });
                        });
                    ui.add_space(6.0);
                    let admin_text = if self.is_elevated {
                        "Права: Администратор (активны)"
                    } else {
                        "Права: Обычные"
                    };
                    ui.label(
                        RichText::new(admin_text)
                            .size(11.5)
                            .color(palette.text_secondary),
                    );
                });
            });
    }

    fn render_modals(&mut self, ctx: &Context) {
        let palette = self.palette.clone();

        if let Some((pid, game_name)) = self.pending_kill_game.clone() {
            let mut open = true;
            egui::Window::new("GameFocus")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(format!("Завершить процесс {} (PID {})?", game_name, pid));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.add(primary_button(&palette, "Завершить")).clicked() {
                            let _ = self.monitor.kill_game_process(pid);
                            self.monitor.trigger_immediate_tick_async();
                            self.pending_kill_game = None;
                        }
                        if ui.add(secondary_button(&palette, "Отмена")).clicked() {
                            self.pending_kill_game = None;
                        }
                    });
                });
            if !open {
                self.pending_kill_game = None;
            }
        }

        if self.picker_open {
            let mut open = true;
            let mut chosen: Option<RunningProcessSnapshot> = None;
            let mut cancel = false;

            let screen = ctx.screen_rect();
            let modal_w = (screen.width() - 60.0).clamp(520.0, 740.0);
            let modal_h = (screen.height() - 80.0).clamp(360.0, 460.0);

            egui::Window::new("Выбор запущенного процесса")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .constrain(true)
                .fixed_size([modal_w, modal_h])
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.add_sized(
                        [ui.available_width(), 28.0],
                        styled_text_edit(
                            &mut self.picker_search,
                            "Поиск процесса по имени или пути...",
                        ),
                    );
                    ui.add_space(8.0);

                    let q = self.picker_search.trim().to_lowercase();
                    let filtered: Vec<RunningProcessSnapshot> = self
                        .picker_processes
                        .iter()
                        .filter(|p| {
                            q.is_empty()
                                || p.process_name.to_lowercase().contains(&q)
                                || p.executable_path
                                    .as_deref()
                                    .is_some_and(|e| e.to_lowercase().contains(&q))
                        })
                        .cloned()
                        .collect();

                    let table_h = (modal_h - 104.0).max(200.0);
                    ui.allocate_ui(egui::vec2(ui.available_width(), table_h), |ui| {
                        TableBuilder::new(ui)
                            .id_salt("picker_grid")
                            .striped(true)
                            .resizable(false)
                            .cell_layout(Layout::left_to_right(Align::Center))
                            .column(Column::exact(145.0).clip(true))
                            .column(Column::exact(60.0).clip(true))
                            .column(Column::exact(76.0).clip(true))
                            .column(Column::remainder().at_least(140.0).clip(true))
                            .column(Column::exact(82.0).clip(true))
                            .header(26.0, |mut header| {
                                header.col(|ui| {
                                    ui.label("Процесс");
                                });
                                header.col(|ui| {
                                    ui.label("PID");
                                });
                                header.col(|ui| {
                                    ui.label("RAM");
                                });
                                header.col(|ui| {
                                    ui.label("Путь");
                                });
                                header.col(|_ui| {});
                            })
                            .body(|mut body| {
                                for p in &filtered {
                                    body.row(30.0, |mut row| {
                                        row.col(|ui| {
                                            ui.add(
                                                egui::Label::new(format!(
                                                    "{}.exe",
                                                    p.process_name
                                                ))
                                                .truncate(),
                                            );
                                        });
                                        row.col(|ui| {
                                            ui.label(p.pid.to_string());
                                        });
                                        row.col(|ui| {
                                            ui.label(format!("{:.1} МБ", p.working_set_mb));
                                        });
                                        row.col(|ui| {
                                            let path_s =
                                                p.executable_path.as_deref().unwrap_or("");
                                            ui.add(egui::Label::new(path_s).truncate());
                                        });
                                        row.col(|ui| {
                                            if ui
                                                .add(small_action_button(&palette, "Выбрать"))
                                                .clicked()
                                            {
                                                chosen = Some(p.clone());
                                            }
                                        });
                                    });
                                }
                            });
                    });

                    ui.add_space(6.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(secondary_button(&palette, "Отмена")).clicked() {
                            cancel = true;
                        }
                    });
                });

            if !open || cancel {
                self.picker_open = false;
            }
            if let Some(proc_snap) = chosen {
                self.picker_open = false;
                match self.picker_target {
                    ProcessPickerTarget::ManualGame => {
                        if let Some(ref exe) = proc_snap.executable_path {
                            self.add_manual_game_from_path(exe);
                        } else {
                            let id = format!("manual:{}", proc_snap.process_name.to_lowercase());
                            if !self
                                .config
                                .manual_games
                                .iter()
                                .any(|g| g.id.eq_ignore_ascii_case(&id))
                            {
                                self.config.manual_games.push(GameEntry {
                                    id,
                                    name: proc_snap.process_name.clone(),
                                    source: GameSource::Manual,
                                    executable_names: vec![proc_snap.process_name.clone()],
                                    is_manual: true,
                                    is_enabled: true,
                                    ..Default::default()
                                });
                                self.save_and_apply_config(true);
                            }
                        }
                    }
                    ProcessPickerTarget::RuleProcess => {
                        self.new_rule_process_name = proc_snap.process_name;
                    }
                }
            }
        }
    }
}

impl eframe::App for GameFocusApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        if MAIN_WINDOW_HWND.load(Ordering::SeqCst) == 0 {
            let hwnd = detect_main_hwnd_for_current_thread();
            if hwnd != 0 {
                apply_dwm_dark_titlebar(hwnd as HWND, self.palette.is_dark);
            }
        }

        // Intercept close-to-tray
        if ctx.input(|i| i.viewport().close_requested()) && !ALLOW_CLOSE_EXIT.load(Ordering::SeqCst)
        {
            if self.config.minimize_to_tray_on_close {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                let hwnd = MAIN_WINDOW_HWND.load(Ordering::SeqCst);
                if hwnd != 0 {
                    unsafe {
                        let _ = ShowWindow(hwnd as HWND, SW_HIDE);
                    }
                }
            } else {
                self.cleanup_before_exit();
            }
        }

        self.process_background_events(ctx);
        self.handle_hotkey_recording_input(ctx);

        let palette = self.palette.clone();

        egui::SidePanel::left("sidebar")
            .resizable(false)
            .exact_width(210.0)
            .frame(Frame::none())
            .show(ctx, |ui| {
                self.render_sidebar(ui);
            });

        egui::CentralPanel::default()
            .frame(
                Frame::none()
                    .fill(palette.bg_window)
                    .inner_margin(Margin::symmetric(22.0, 18.0)),
            )
            .show(ctx, |ui| match self.active_tab {
                NavTab::Dashboard => render_dashboard(self, ui, &palette),
                NavTab::Games => render_games(self, ui, &palette),
                NavTab::Rules => render_rules(self, ui, &palette),
                NavTab::Stats => render_stats(self, ui, &palette),
                NavTab::Settings => render_settings(self, ui, &palette),
            });

        self.render_modals(ctx);

        let _ = (GetCurrentProcessId, to_wide_null, Button::new(""));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.cleanup_before_exit();
    }
}

impl Drop for GameFocusApp {
    fn drop(&mut self) {
        self.cleanup_before_exit();
    }
}
