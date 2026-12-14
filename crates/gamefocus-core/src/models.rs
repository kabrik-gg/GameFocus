use std::collections::{HashMap, HashSet};
use std::path::Path;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ThrottleAction {
    #[default]
    Ignore,
    EcoQoSOnly,
    BelowNormal,
    Idle,
    Suspend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum GameProfileMode {
    #[default]
    Default,
    Competitive,
    Relaxed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct GameProfileOverride {
    pub mode: GameProfileMode,
    pub default_action: Option<ThrottleAction>,
    pub isolate_background_cpu_sets: Option<bool>,
    pub boost_game_priority: Option<bool>,
    pub switch_power_plan: Option<bool>,
    pub power_plan_guid: Option<String>,
    pub high_timer_resolution: Option<bool>,
    pub smart_trim_enabled: Option<bool>,
    pub lower_background_io_priority: Option<bool>,
    pub lower_background_memory_priority: Option<bool>,
    pub prioritize_game_network_dscp: Option<bool>,
    pub throttle_background_network: Option<bool>,
    pub network_throttle_limit_kbps: Option<i32>,
    pub enable_do_not_disturb: Option<bool>,
    pub pause_windows_update: Option<bool>,
    pub pause_windows_search: Option<bool>,
    pub work_to_game_freeze: Option<bool>,
    pub pause_background_updaters: Option<bool>,
    pub ping_spike_guard: Option<bool>,
    pub stutter_blame: Option<bool>,
    pub pause_live_wallpapers: Option<bool>,
    pub stutter_blame_auto_throttle: Option<bool>,
    pub freeze_high_vram_background: Option<bool>,
}

impl GameProfileOverride {
    pub fn has_custom_settings(&self) -> bool {
        self.default_action.is_some()
            || self.isolate_background_cpu_sets.is_some()
            || self.boost_game_priority.is_some()
            || self.switch_power_plan.is_some()
            || self
                .power_plan_guid
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self.high_timer_resolution.is_some()
            || self.smart_trim_enabled.is_some()
            || self.lower_background_io_priority.is_some()
            || self.lower_background_memory_priority.is_some()
            || self.prioritize_game_network_dscp.is_some()
            || self.throttle_background_network.is_some()
            || self.network_throttle_limit_kbps.is_some()
            || self.enable_do_not_disturb.is_some()
            || self.pause_windows_update.is_some()
            || self.pause_windows_search.is_some()
            || self.work_to_game_freeze.is_some()
            || self.pause_background_updaters.is_some()
            || self.ping_spike_guard.is_some()
            || self.stutter_blame.is_some()
            || self.pause_live_wallpapers.is_some()
            || self.stutter_blame_auto_throttle.is_some()
            || self.freeze_high_vram_background.is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.mode == GameProfileMode::Default && !self.has_custom_settings()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ThemePreference {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum GameSource {
    Steam,
    Epic,
    GOG,
    Riot,
    Ubisoft,
    BattleNet,
    EaApp,
    Xbox,
    GameBar,
    DiscordDb,
    Direct3D,
    #[default]
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppRule {
    pub process_name: String,
    pub action: ThrottleAction,
    pub note: String,
}

impl Default for AppRule {
    fn default() -> Self {
        Self {
            process_name: String::new(),
            action: ThrottleAction::Ignore,
            note: String::new(),
        }
    }
}

impl AppRule {
    pub fn new(process_name: &str, action: ThrottleAction, note: &str) -> Self {
        Self {
            process_name: process_name.to_string(),
            action,
            note: note.to_string(),
        }
    }

    pub fn normalize_process_name(name: Option<&str>) -> String {
        let Some(raw) = name else {
            return String::new();
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let file_name = trimmed
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(trimmed);
        let without_exe = if file_name.len() >= 4
            && file_name.as_bytes()[file_name.len() - 4..].eq_ignore_ascii_case(b".exe")
        {
            &file_name[..file_name.len() - 4]
        } else {
            file_name
        };
        without_exe.trim().to_lowercase()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct GameEntry {
    pub id: String,
    pub name: String,
    pub source: GameSource,
    pub install_directory: Option<String>,
    pub executable_names: Vec<String>,
    pub executable_path: Option<String>,
    pub is_manual: bool,
    pub is_enabled: bool,
}

impl Default for GameEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            source: GameSource::Manual,
            install_directory: None,
            executable_names: Vec::new(),
            executable_path: None,
            is_manual: false,
            is_enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct BackgroundOffenderRecord {
    pub process_name: String,
    pub peak_cpu_percent: f64,
    pub peak_ram_mb: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct StutterCulpritSummary {
    pub process_name: String,
    pub stutter_count: u32,
    pub dominant_cause: String,
    pub peak_score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct GameSessionRecord {
    pub id: String,
    pub game_id: String,
    pub game_name: String,
    pub started_at_utc: DateTime<Utc>,
    pub ended_at_utc: DateTime<Utc>,
    pub duration_seconds: i32,
    pub peak_throttled_count: i32,
    pub total_trimmed_mb: f64,
    pub avg_background_cpu_percent: f64,
    pub standby_purge_count: i32,
    pub top_background_offenders: Vec<BackgroundOffenderRecord>,
    pub baseline_background_cpu_percent: Option<f64>,
    pub cpu_saved_percent: Option<f64>,
    pub baseline_available_ram_mb: Option<f64>,
    pub avg_fps: Option<f64>,
    pub one_percent_low_fps: Option<f64>,
    pub stutter_count: u32,
    pub ping_spike_interventions: u32,
    pub top_stutter_culprits: Vec<StutterCulpritSummary>,
}

impl Default for GameSessionRecord {
    fn default() -> Self {
        Self {
            id: generate_hex_id(),
            game_id: String::new(),
            game_name: String::new(),
            started_at_utc: Utc::now(),
            ended_at_utc: Utc::now(),
            duration_seconds: 0,
            peak_throttled_count: 0,
            total_trimmed_mb: 0.0,
            avg_background_cpu_percent: 0.0,
            standby_purge_count: 0,
            top_background_offenders: Vec::new(),
            baseline_background_cpu_percent: None,
            cpu_saved_percent: None,
            baseline_available_ram_mb: None,
            avg_fps: None,
            one_percent_low_fps: None,
            stutter_count: 0,
            ping_spike_interventions: 0,
            top_stutter_culprits: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppConfig {
    pub monitoring_enabled: bool,
    pub default_action: ThrottleAction,
    pub poll_interval_ms: i32,
    pub restore_delay_seconds: i32,
    pub start_with_windows: bool,
    pub start_minimized_to_tray: bool,
    pub minimize_to_tray_on_close: bool,
    pub minimize_to_tray_on_minimize: bool,
    pub auto_unload_ui_in_game: bool,
    pub low_ram_webview_mode: bool,
    pub unthrottle_foreground_app: bool,
    pub theme_preference: ThemePreference,

    pub lower_background_io_priority: bool,
    pub lower_background_memory_priority: bool,
    pub restrict_background_cpu_affinity: bool,
    pub pin_game_to_performance_cores: bool,
    pub custom_game_affinity_mask: String,
    pub boost_active_game_priority: bool,
    pub switch_power_plan_in_game: bool,
    pub game_power_plan_guid: Option<String>,
    pub smart_trim_enabled: bool,
    pub smart_trim_memory_threshold_percent: i32,
    pub smart_trim_on_game_start: bool,
    pub work_to_game_freeze_enabled: bool,
    pub pause_background_updaters_in_game: bool,
    pub skip_audio_playing_processes: bool,
    pub require_visible_game_window: bool,
    pub suggest_fullscreen_games: bool,
    pub discover_game_bar_games: bool,
    pub use_discord_game_database: bool,
    pub auto_activate_on_d3d_fullscreen: bool,
    pub prefer_high_perf_gpu_for_games: bool,
    pub high_timer_resolution_in_game: bool,
    pub use_relaxed_profile_on_battery: bool,
    pub battery_auto_switch_power_plan: bool,
    pub battery_power_plan_guid: Option<String>,
    pub battery_disable_high_timer: bool,
    pub battery_default_action: ThrottleAction,
    pub pause_live_wallpapers_in_game: bool,
    pub maximize_display_refresh_rate_in_game: bool,
    pub disable_secondary_monitors_in_game: bool,
    pub freeze_high_vram_background_in_game: bool,
    pub vram_freeze_threshold_mb: u32,

    pub pro_balance_enabled: bool,
    pub pro_balance_cpu_threshold_percent: i32,
    pub pro_balance_trigger_seconds: i32,
    pub global_hotkey_enabled: bool,
    pub global_hotkey_preset: String,
    pub show_notifications: bool,
    pub show_hud_toast: bool,
    pub enable_do_not_disturb_in_game: bool,

    pub torrent_control_enabled: bool,
    pub torrent_client_type: String,
    pub torrent_web_ui_url: String,
    pub torrent_username: String,
    pub torrent_password: String,
    pub torrent_action_mode: String,

    pub pause_windows_update_in_game: bool,
    pub pause_windows_search_in_game: bool,
    pub defer_defender_scan_in_game: bool,
    pub throttle_session0_background_in_game: bool,
    pub purge_standby_memory_enabled: bool,
    pub standby_purge_threshold_mb: i32,
    pub throttle_background_network_in_game: bool,
    pub network_throttle_limit_kbps: i32,
    pub prioritize_game_network_dscp: bool,
    pub ping_spike_guard_enabled: bool,
    pub ping_spike_threshold_kbps: u32,
    pub ping_spike_trigger_seconds: u32,
    pub stutter_blame_enabled: bool,
    pub stutter_blame_auto_throttle: bool,
    pub stutter_blame_auto_threshold: u32,
    pub stutter_blame_auto_action: ThrottleAction,

    pub rules: Vec<AppRule>,
    pub manual_games: Vec<GameEntry>,
    pub disabled_discovered_game_ids: HashSet<String>,
    pub enabled_discovered_game_ids: HashSet<String>,
    pub dismissed_suggested_games: HashSet<String>,
    pub game_profiles: HashMap<String, GameProfileMode>,
    pub game_profile_overrides: HashMap<String, GameProfileOverride>,
    pub per_game_rules: HashMap<String, Vec<AppRule>>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            monitoring_enabled: true,
            default_action: ThrottleAction::BelowNormal,
            poll_interval_ms: 2000,
            restore_delay_seconds: 5,
            start_with_windows: false,
            start_minimized_to_tray: true,
            minimize_to_tray_on_close: true,
            minimize_to_tray_on_minimize: true,
            auto_unload_ui_in_game: true,
            low_ram_webview_mode: true,
            unthrottle_foreground_app: true,
            theme_preference: ThemePreference::System,
            lower_background_io_priority: true,
            lower_background_memory_priority: true,
            restrict_background_cpu_affinity: false,
            pin_game_to_performance_cores: false,
            custom_game_affinity_mask: String::new(),
            boost_active_game_priority: true,
            switch_power_plan_in_game: false,
            game_power_plan_guid: Some("8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c".to_string()),
            smart_trim_enabled: true,
            smart_trim_memory_threshold_percent: 60,
            smart_trim_on_game_start: true,
            work_to_game_freeze_enabled: false,
            pause_background_updaters_in_game: true,
            skip_audio_playing_processes: true,
            require_visible_game_window: true,
            suggest_fullscreen_games: true,
            discover_game_bar_games: true,
            use_discord_game_database: true,
            auto_activate_on_d3d_fullscreen: true,
            prefer_high_perf_gpu_for_games: false,
            high_timer_resolution_in_game: true,
            use_relaxed_profile_on_battery: true,
            battery_auto_switch_power_plan: false,
            battery_power_plan_guid: Some("381b4222-f694-41f0-9685-ff5bb260df2e".to_string()),
            battery_disable_high_timer: true,
            battery_default_action: ThrottleAction::EcoQoSOnly,
            pause_live_wallpapers_in_game: true,
            maximize_display_refresh_rate_in_game: false,
            disable_secondary_monitors_in_game: false,
            freeze_high_vram_background_in_game: false,
            vram_freeze_threshold_mb: 150,
            pro_balance_enabled: true,
            pro_balance_cpu_threshold_percent: 15,
            pro_balance_trigger_seconds: 3,
            global_hotkey_enabled: true,
            global_hotkey_preset: "Ctrl+Alt+G".to_string(),
            show_notifications: true,
            show_hud_toast: true,
            enable_do_not_disturb_in_game: false,
            torrent_control_enabled: false,
            torrent_client_type: "qBittorrent".to_string(),
            torrent_web_ui_url: "http://127.0.0.1:8080".to_string(),
            torrent_username: String::new(),
            torrent_password: String::new(),
            torrent_action_mode: "AltSpeed".to_string(),
            pause_windows_update_in_game: false,
            pause_windows_search_in_game: false,
            defer_defender_scan_in_game: false,
            throttle_session0_background_in_game: true,
            purge_standby_memory_enabled: false,
            standby_purge_threshold_mb: 2048,
            throttle_background_network_in_game: false,
            network_throttle_limit_kbps: 512,
            prioritize_game_network_dscp: false,
            ping_spike_guard_enabled: true,
            ping_spike_threshold_kbps: 1024,
            ping_spike_trigger_seconds: 3,
            stutter_blame_enabled: true,
            stutter_blame_auto_throttle: true,
            stutter_blame_auto_threshold: 2,
            stutter_blame_auto_action: ThrottleAction::Idle,
            rules: Vec::new(),
            manual_games: Vec::new(),
            disabled_discovered_game_ids: HashSet::new(),
            enabled_discovered_game_ids: HashSet::new(),
            dismissed_suggested_games: HashSet::new(),
            game_profiles: HashMap::new(),
            game_profile_overrides: HashMap::new(),
            per_game_rules: HashMap::new(),
        }
    }
}

impl AppConfig {
    pub fn create_default() -> Self {
        Self {
            rules: vec![
                AppRule::new("discord", ThrottleAction::Ignore, "Голосовой чат"),
                AppRule::new("discordptb", ThrottleAction::Ignore, "Голосовой чат"),
                AppRule::new("discordcanary", ThrottleAction::Ignore, "Голосовой чат"),
                AppRule::new("dorion", ThrottleAction::Ignore, "Клиент Discord"),
                AppRule::new("vesktop", ThrottleAction::Ignore, "Клиент Discord"),
                AppRule::new("teamspeak", ThrottleAction::Ignore, "Голосовой чат"),
                AppRule::new("ts3client_win64", ThrottleAction::Ignore, "Голосовой чат"),
                AppRule::new("ts5client", ThrottleAction::Ignore, "Голосовой чат"),
                AppRule::new("mumble", ThrottleAction::Ignore, "Голосовой чат"),
                AppRule::new("telegram", ThrottleAction::Ignore, "Мессенджер"),
                AppRule::new("spotify", ThrottleAction::Ignore, "Музыка"),
                AppRule::new("yandexmusic", ThrottleAction::Ignore, "Музыка"),
                AppRule::new("musicbee", ThrottleAction::Ignore, "Музыка"),
                AppRule::new("foobar2000", ThrottleAction::Ignore, "Музыка"),
                AppRule::new("aimp", ThrottleAction::Ignore, "Музыка"),
                AppRule::new("voicemeeter", ThrottleAction::Ignore, "Аудиомикшер"),
                AppRule::new("voicemeeterpro", ThrottleAction::Ignore, "Аудиомикшер"),
                AppRule::new("voicemeeter8", ThrottleAction::Ignore, "Аудиомикшер"),
                AppRule::new("obs64", ThrottleAction::Ignore, "Запись / стрим"),
                AppRule::new("obs32", ThrottleAction::Ignore, "Запись / стрим"),
                AppRule::new("streamlabs obs", ThrottleAction::Ignore, "Запись / стрим"),
                AppRule::new("steam", ThrottleAction::Ignore, "Лаунчер игр"),
                AppRule::new("epicgameslauncher", ThrottleAction::Ignore, "Лаунчер игр"),
                AppRule::new("riotclientservices", ThrottleAction::Ignore, "Лаунчер игр"),
                AppRule::new("galaxyclient", ThrottleAction::Ignore, "Лаунчер игр"),
                AppRule::new("battle.net", ThrottleAction::Ignore, "Лаунчер игр"),
                AppRule::new("eadesktop", ThrottleAction::Ignore, "Лаунчер игр"),
                AppRule::new("upc", ThrottleAction::Ignore, "Лаунчер игр"),
                AppRule::new("lghub_agent", ThrottleAction::Ignore, "Периферия Logitech"),
                AppRule::new("steelseriesgg", ThrottleAction::Ignore, "Периферия SteelSeries"),
                AppRule::new("icue", ThrottleAction::Ignore, "Периферия Corsair"),
                AppRule::new("rzsynapse", ThrottleAction::Ignore, "Периферия Razer"),
            ],
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveGameInfo {
    pub game_id: String,
    pub name: String,
    pub source: GameSource,
    pub pid: u32,
    pub process_name: String,
    pub executable_path: Option<String>,
    pub has_visible_window: bool,
    pub working_set_mb: f64,
    pub profile: GameProfileMode,
}

#[derive(Debug, Clone, Serialize)]
pub struct SuggestedGameInfo {
    pub pid: u32,
    pub process_name: String,
    pub executable_path: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ThrottledProcessInfo {
    pub pid: u32,
    pub process_name: String,
    pub executable_path: Option<String>,
    pub original_priority_class: u32,
    pub applied_priority_class: u32,
    pub applied_action: ThrottleAction,
    pub eco_qos_enabled: bool,
    pub is_suspended: bool,
    pub io_priority_lowered: bool,
    pub memory_priority_lowered: bool,
    pub cpu_sets_restricted: bool,
    pub is_pro_balance: bool,
    pub reason_tag: String,
    pub cpu_percent: f64,
    pub working_set_mb: f64,
    pub vram_mb: f64,
    pub gpu_percent: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackgroundProcessInfo {
    pub pid: u32,
    pub process_name: String,
    pub cpu_percent: f64,
    pub working_set_mb: f64,
    pub vram_mb: f64,
    pub gpu_percent: f64,
    pub status_text: String,
    pub is_throttled: bool,
    pub is_whitelisted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActivityLogEntry {
    pub timestamp: DateTime<chrono::Local>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct StutterBlameEvent {
    pub timestamp: DateTime<chrono::Local>,
    pub frame_time_ms: f64,
    pub culprit_process: String,
    pub culprit_pid: u32,
    pub dominant_cause: String,
    pub cpu_percent: f64,
    pub disk_mb_per_sec: f64,
    pub page_faults_per_sec: f64,
    pub network_kbps: f64,
    pub score: f64,
    pub auto_escalated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct ProfilesBundle {
    pub format_version: u32,
    pub rules: Vec<AppRule>,
    pub game_profiles: HashMap<String, GameProfileMode>,
    pub game_profile_overrides: HashMap<String, GameProfileOverride>,
    pub per_game_rules: HashMap<String, Vec<AppRule>>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MonitorSnapshot {
    pub is_game_mode_active: bool,
    pub is_forced_game_mode: bool,
    pub is_monitoring_enabled: bool,
    pub restore_countdown_seconds: Option<i32>,
    pub temporary_pause_remaining_seconds: Option<i32>,
    pub system_memory_load_percent: i32,
    pub available_physical_memory_mb: u64,
    pub active_profile: GameProfileMode,
    pub active_profile_has_overrides: bool,
    pub is_cpu_sets_active: bool,
    pub frozen_work_apps_count: usize,
    pub paused_updaters_count: usize,
    pub audio_protected_count: usize,
    pub boosted_games_count: usize,
    pub is_power_plan_switched: bool,
    pub is_do_not_disturb_active: bool,
    pub is_on_battery: bool,
    pub battery_percent: Option<u8>,
    pub has_battery: bool,
    pub is_high_timer_active: bool,
    pub is_windows_update_paused: bool,
    pub is_defender_deferred: bool,
    pub is_network_throttled: bool,
    pub is_game_dscp_active: bool,
    pub is_torrent_controlled: bool,
    pub is_etw_active: bool,
    pub is_wallpaper_paused: bool,
    pub is_display_managed: bool,
    pub stutter_guard_active_count: usize,
    pub gpu_vram_frozen_count: usize,
    pub live_fps: Option<f64>,
    pub live_one_percent_low_fps: Option<f64>,
    pub stutter_count: u32,
    pub ping_guard_active_count: usize,
    pub suggested_game: Option<SuggestedGameInfo>,
    pub active_games: Vec<ActiveGameInfo>,
    pub hidden_game_processes: Vec<ActiveGameInfo>,
    pub throttled_processes: Vec<ThrottledProcessInfo>,
    pub background_processes: Vec<BackgroundProcessInfo>,
    pub recent_stutters: Vec<StutterBlameEvent>,
    pub recent_logs: Vec<ActivityLogEntry>,
}

pub fn generate_hex_id() -> String {
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64;
    let pid = std::process::id() as u64;
    format!("{:016x}{:08x}", nanos, pid)
}

pub fn file_stem_or_name(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(path)
        .to_string()
}
