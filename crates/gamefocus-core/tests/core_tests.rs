use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use chrono::{DateTime, Utc};
use gamefocus_core::models::{
    ActiveGameInfo, AppConfig, AppRule, GameEntry, GameProfileMode, GameProfileOverride,
    GameSource, ThrottleAction,
};
use gamefocus_core::native::audio::{get_active_audio_process_ids, get_active_audio_sessions};
use gamefocus_core::native::win32::{
    get_memory_priority, get_process_default_cpu_sets, reg_delete_value,
    ProcessPowerThrottlingState, ScopedHandle, BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS,
    NORMAL_PRIORITY_CLASS, PROCESS_QUERY_LIMITED_INFORMATION,
};
use gamefocus_core::services::config::ConfigService;
use gamefocus_core::services::cpu_topology::{
    classify_topology, parse_l3_cache_domains, parse_system_cpu_set_information, CpuTopologyInfo,
    CpuTopologyKind, CpuTopologyService,
};
use gamefocus_core::services::diagnostics::SystemDiagnosticsService;
use gamefocus_core::services::discord_games::{
    parse_raw_discord_json, DiscordGameDatabase, DiscordGamesService,
};
use gamefocus_core::services::discovery::GameDiscoveryService;
use gamefocus_core::services::etw_telemetry::{
    parse_kernel_network_event, rank_stutter_suspect, EtwTelemetryBackend, EtwTickDelta,
    FrameTimeAnalyzer, StutterSuspectInput,
};
use gamefocus_core::services::foreground_hook::ForegroundHookService;
use gamefocus_core::services::gpu_monitor::parse_pdh_pid;
use gamefocus_core::services::gpu_preference::GpuPreferenceService;
use gamefocus_core::services::monitor::{GameMonitorService, MonitorDependencies};
use gamefocus_core::services::network_qos::NetworkQoSService;
use gamefocus_core::services::power_plan::PowerPlanService;
use gamefocus_core::services::power_status::PowerStatusService;
use gamefocus_core::services::process_controller::{
    BoostApplyResult, ForegroundWindowInfo, ProcessController, RestoreProcessRequest,
    RunningProcessSnapshot, ThrottleApplyResult, ThrottleOptions, Win32ProcessController,
};
use gamefocus_core::services::protected::ProtectedProcesses;
use gamefocus_core::services::recovery::{
    ActiveRecoveryState, ModifiedProcessRecoveryRecord, RecoveryStateService,
};
use gamefocus_core::services::rules::{RulePresetKind, RulesEngine};
use gamefocus_core::services::session_stats::SessionStatsService;
use gamefocus_core::services::startup::StartupService;
use gamefocus_core::services::timer_resolution::TimerResolutionService;
use gamefocus_core::services::torrent::TorrentControlService;
use gamefocus_core::services::updater::{compare_semver, parse_github_release_json};
use gamefocus_core::services::wallpaper_display::{
    find_wallpaper_cli_targets, select_max_refresh_rate, DisplayModeCandidate,
};
use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;
use windows_sys::Win32::System::Threading::OpenProcess;

struct MockProcessController {
    processes: Mutex<Vec<RunningProcessSnapshot>>,
    throttled: Mutex<HashMap<u32, ThrottleAction>>,
    throttled_cpu_sets: Mutex<HashMap<u32, Option<Vec<u32>>>>,
    suspended: Mutex<HashSet<u32>>,
    fast_resumed: Mutex<Vec<u32>>,
    boosted: Mutex<HashSet<u32>>,
    trimmed: Mutex<HashSet<u32>>,
    restored: Mutex<Vec<u32>>,
    restored_power_throttling: Mutex<Vec<ProcessPowerThrottlingState>>,
    mem_load: Mutex<i32>,
    fg_window: Mutex<Option<ForegroundWindowInfo>>,
    fg_pid: Mutex<Option<u32>>,
    fail_resume: Mutex<HashSet<u32>>,
    fail_restore: Mutex<HashSet<u32>>,
}

impl MockProcessController {
    fn new() -> Self {
        Self {
            processes: Mutex::new(Vec::new()),
            throttled: Mutex::new(HashMap::new()),
            throttled_cpu_sets: Mutex::new(HashMap::new()),
            suspended: Mutex::new(HashSet::new()),
            fast_resumed: Mutex::new(Vec::new()),
            boosted: Mutex::new(HashSet::new()),
            trimmed: Mutex::new(HashSet::new()),
            restored: Mutex::new(Vec::new()),
            restored_power_throttling: Mutex::new(Vec::new()),
            mem_load: Mutex::new(50),
            fg_window: Mutex::new(None),
            fg_pid: Mutex::new(None),
            fail_resume: Mutex::new(HashSet::new()),
            fail_restore: Mutex::new(HashSet::new()),
        }
    }
}

impl ProcessController for MockProcessController {
    fn current_process_id(&self) -> u32 {
        99999
    }
    fn current_session_id(&self) -> u32 {
        1
    }
    fn get_session_processes(&self) -> Vec<RunningProcessSnapshot> {
        self.processes.lock().unwrap().clone()
    }
    fn get_foreground_process_id(&self) -> Option<u32> {
        *self.fg_pid.lock().unwrap()
    }
    fn get_foreground_window_info(&self) -> Option<ForegroundWindowInfo> {
        self.fg_window.lock().unwrap().clone()
    }
    fn get_system_memory_load_percent(&self) -> i32 {
        *self.mem_load.lock().unwrap()
    }
    fn get_available_physical_memory_mb(&self) -> u64 {
        4096
    }
    fn get_active_audio_process_ids(&self) -> HashSet<u32> {
        HashSet::new()
    }
    fn apply_throttle(
        &self,
        pid: u32,
        options: &ThrottleOptions,
        _known_original_priority: Option<u32>,
        _known_original_throttling: Option<ProcessPowerThrottlingState>,
        _known_original_io_priority: Option<i32>,
        _was_suspended: bool,
    ) -> ThrottleApplyResult {
        self.throttled.lock().unwrap().insert(pid, options.action);
        self.throttled_cpu_sets.lock().unwrap().insert(
            pid,
            if options.action == ThrottleAction::Suspend {
                None
            } else {
                options.restrict_cpu_set_ids.clone()
            },
        );
        if options.action == ThrottleAction::Suspend {
            self.suspended.lock().unwrap().insert(pid);
        } else {
            self.suspended.lock().unwrap().remove(&pid);
        }
        ThrottleApplyResult {
            success: true,
            original_priority_class: NORMAL_PRIORITY_CLASS,
            applied_priority_class: match options.action {
                ThrottleAction::Idle => IDLE_PRIORITY_CLASS,
                ThrottleAction::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
                _ => NORMAL_PRIORITY_CLASS,
            },
            original_memory_priority: Some(5),
            original_cpu_set_ids: Some(Vec::new()),
            eco_qos_enabled: options.action != ThrottleAction::Suspend,
            io_priority_lowered: options.lower_io_priority && options.action != ThrottleAction::Suspend,
            memory_priority_lowered: options.lower_memory_priority,
            cpu_sets_restricted: options.restrict_cpu_set_ids.as_ref().is_some_and(|v| !v.is_empty())
                && options.action != ThrottleAction::Suspend,
            is_suspended: options.action == ThrottleAction::Suspend,
            ..Default::default()
        }
    }
    fn apply_game_boost(
        &self,
        pid: u32,
        expected_start_time_utc: Option<DateTime<Utc>>,
        boost_priority: bool,
    ) -> BoostApplyResult {
        if !boost_priority {
            return BoostApplyResult::default();
        }
        if let Some(expected) = expected_start_time_utc {
            if self.query_process_start_time(pid) != Some(expected) {
                return BoostApplyResult::default();
            }
        }
        self.boosted.lock().unwrap().insert(pid);
        BoostApplyResult {
            success: true,
            original_priority_class: NORMAL_PRIORITY_CLASS,
            original_power_throttling: None,
        }
    }
    fn trim_working_set(&self, pid: u32, expected_start_time_utc: Option<DateTime<Utc>>) -> f64 {
        if let Some(expected) = expected_start_time_utc {
            if self.query_process_start_time(pid) != Some(expected) {
                return 0.0;
            }
        }
        self.trimmed.lock().unwrap().insert(pid);
        12.5
    }
    fn resume_process_fast(&self, pid: u32, start_time_utc: chrono::DateTime<Utc>) -> bool {
        if self.query_process_start_time(pid) != Some(start_time_utc)
            || self.fail_resume.lock().unwrap().contains(&pid)
        {
            return false;
        }
        self.suspended.lock().unwrap().remove(&pid);
        self.fast_resumed.lock().unwrap().push(pid);
        true
    }
    fn query_process_start_time(&self, pid: u32) -> Option<chrono::DateTime<Utc>> {
        self.processes.lock().unwrap().iter().find(|p| p.pid == pid)?.start_time_utc
    }
    fn query_process_name_by_pid(&self, pid: u32) -> Option<String> {
        self.processes
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.pid == pid)
            .map(|p| p.process_name.clone())
    }
    fn kill_process(&self, _pid: u32, _expected_start_time_utc: Option<DateTime<Utc>>) -> bool {
        true
    }
    fn restore_process(&self, request: &RestoreProcessRequest) -> bool {
        if self.fail_restore.lock().unwrap().contains(&request.pid) {
            return false;
        }
        self.restored.lock().unwrap().push(request.pid);
        if let Some(original) = request.original_power_throttling {
            self.restored_power_throttling.lock().unwrap().push(original);
        }
        self.throttled.lock().unwrap().remove(&request.pid);
        self.throttled_cpu_sets.lock().unwrap().remove(&request.pid);
        self.suspended.lock().unwrap().remove(&request.pid);
        self.boosted.lock().unwrap().remove(&request.pid);
        true
    }
}

fn temp_test_dir(tag: &str) -> std::path::PathBuf {
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("GameFocusRsTest_{}_{}", tag, nanos));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn test_parse_steam_library_folders_vdf() {
    let sample = r#"
"libraryfolders"
{
    "0" { "path" "C:\\Program Files (x86)\\Steam" }
    "1" { "path" "D:\\Games\\SteamLibrary" }
}
"#;
    let libs = GameDiscoveryService::parse_steam_library_folders_vdf(sample);
    assert_eq!(libs.len(), 2);
    assert!(libs[0].contains(r"C:\Program Files (x86)\Steam"));
    assert!(libs[1].contains(r"D:\Games\SteamLibrary"));
}

#[test]
fn test_parse_steam_app_manifest_acf() {
    let acf = r#"
"AppState"
{
    "appid" "730"
    "name" "Counter-Strike 2"
    "installdir" "Counter-Strike Global Offensive"
}
"#;
    let parsed = GameDiscoveryService::parse_steam_app_manifest_acf(acf, r"D:\SteamLibrary");
    let (id, name, dir) = parsed.expect("should parse ACF");
    assert_eq!(id, "730");
    assert_eq!(name, "Counter-Strike 2");
    assert!(dir.ends_with(r"steamapps\common\Counter-Strike Global Offensive"));
}

#[test]
fn test_parse_epic_manifest_json() {
    let valid = r#"{
        "AppName": "Fortnite",
        "DisplayName": "Fortnite",
        "InstallLocation": "C:/Program Files/Epic Games/Fortnite",
        "LaunchExecutable": "FortniteClient-Win64-Shipping.exe",
        "bIsIncompleteInstall": false
    }"#;
    let incomplete = r#"{
        "AppName": "Other",
        "DisplayName": "Other",
        "InstallLocation": "C:/Games/Other",
        "bIsIncompleteInstall": true
    }"#;

    let entry = GameDiscoveryService::parse_epic_manifest_json(valid).expect("valid epic item");
    assert_eq!(entry.id, "epic:Fortnite");
    assert!(entry
        .executable_names
        .iter()
        .any(|e| e == "fortniteclient-win64-shipping"));
    assert!(GameDiscoveryService::parse_epic_manifest_json(incomplete).is_none());
}

#[test]
fn test_rules_engine_protection_audio_per_game_profiles() {
    let mut cfg = AppConfig::create_default();
    cfg.default_action = ThrottleAction::BelowNormal;

    let game_dir = r"D:\Games\MyGame";
    let active_pids: HashSet<u32> = [100].into_iter().collect();
    let active_dirs = vec![game_dir.to_string()];

    let helper_in_game_dir = RunningProcessSnapshot {
        pid: 201,
        process_name: "cef_helper".into(),
        executable_path: Some(r"D:\Games\MyGame\bin\cef_helper.exe".into()),
        session_id: 1,
        start_time_utc: None,
        cpu_total_time_ms: 0.0,
        working_set_mb: 50.0,
        has_visible_window: false,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: false,
    };
    assert_eq!(
        RulesEngine::resolve_action(
            &helper_in_game_dir,
            &cfg,
            &active_pids,
            &active_dirs,
            99999,
            GameProfileMode::Default,
            None,
        ),
        ThrottleAction::Ignore
    );

    let spotify_audio = RunningProcessSnapshot {
        pid: 202,
        process_name: "yandexmusic".into(),
        executable_path: None,
        session_id: 1,
        start_time_utc: None,
        cpu_total_time_ms: 0.0,
        working_set_mb: 100.0,
        has_visible_window: false,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: true,
    };
    assert_eq!(
        RulesEngine::resolve_action(
            &spotify_audio,
            &cfg,
            &active_pids,
            &active_dirs,
            99999,
            GameProfileMode::Default,
            None,
        ),
        ThrottleAction::Ignore
    );

    let chrome = RunningProcessSnapshot {
        pid: 203,
        process_name: "chrome".into(),
        executable_path: None,
        session_id: 1,
        start_time_utc: None,
        cpu_total_time_ms: 0.0,
        working_set_mb: 300.0,
        has_visible_window: true,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: false,
    };
    assert_eq!(
        RulesEngine::resolve_action(
            &chrome,
            &cfg,
            &active_pids,
            &active_dirs,
            99999,
            GameProfileMode::Competitive,
            None,
        ),
        ThrottleAction::Idle
    );
    assert_eq!(
        RulesEngine::resolve_action(
            &chrome,
            &cfg,
            &active_pids,
            &active_dirs,
            99999,
            GameProfileMode::Relaxed,
            None,
        ),
        ThrottleAction::Ignore
    );

    let per_game = vec![AppRule::new("chrome", ThrottleAction::Suspend, "Per-game")];
    assert_eq!(
        RulesEngine::resolve_action(
            &chrome,
            &cfg,
            &active_pids,
            &active_dirs,
            99999,
            GameProfileMode::Default,
            Some(&per_game),
        ),
        ThrottleAction::Suspend
    );
}

#[test]
fn test_monitor_lifecycle_boost_suspend_trim_probalance_pause_battery_suggestion_stats() {
    let dir = temp_test_dir("Monitor");
    let mock = Arc::new(MockProcessController::new());
    let clock = Arc::new(Mutex::new(Utc::now()));
    let clock_fn = {
        let c = Arc::clone(&clock);
        Arc::new(move || *c.lock().unwrap())
    };

    let mut cfg = AppConfig::create_default();
    cfg.restore_delay_seconds = 5;
    cfg.smart_trim_enabled = true;
    cfg.smart_trim_memory_threshold_percent = 80;
    cfg.pro_balance_enabled = true;
    cfg.pro_balance_cpu_threshold_percent = 15;
    cfg.pro_balance_trigger_seconds = 3;
    cfg.rules
        .push(AppRule::new("heavy_bg", ThrottleAction::Suspend, "Freeze"));

    let game = GameEntry {
        id: "manual:testgame".into(),
        name: "Test Game".into(),
        source: GameSource::Manual,
        executable_names: vec!["testgame".into()],
        is_manual: true,
        is_enabled: true,
        ..Default::default()
    };

    let stats_svc = SessionStatsService::new(Some(dir.clone()));
    let svc = GameMonitorService::new(
        mock.clone(),
        cfg,
        vec![game],
        Some(clock_fn),
        MonitorDependencies {
            recovery_state_service: Some(RecoveryStateService::new(Some(dir.clone()))),
            session_stats_service: Some(stats_svc),
            ..Default::default()
        },
    );

    // 1. Game + background running, high RAM -> boost + suspend + SmartTrim
    *mock.mem_load.lock().unwrap() = 85;
    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 500,
            process_name: "testgame".into(),
            executable_path: Some(r"D:\Games\testgame.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 100.0,
            working_set_mb: 1200.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 501,
            process_name: "heavy_bg".into(),
            executable_path: Some(r"C:\Apps\heavy_bg.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 50.0,
            working_set_mb: 500.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 502,
            process_name: "notepad".into(),
            executable_path: Some(r"C:\Windows\System32\notepad.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 10.0,
            working_set_mb: 30.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
    ];

    let snap1 = svc.run_single_tick();
    assert!(snap1.is_game_mode_active);
    assert!(mock.boosted.lock().unwrap().contains(&500));
    assert!(mock.suspended.lock().unwrap().contains(&501));
    assert!(mock.trimmed.lock().unwrap().contains(&502));

    // Advance clock 10s so session duration >= 1s when finalized
    *clock.lock().unwrap() += chrono::Duration::seconds(10);

    // 2. Temporary pause -> restores processes
    svc.pause_temporarily(300);
    let snap2 = svc.run_single_tick();
    assert!(!snap2.is_game_mode_active);
    assert!(snap2.temporary_pause_remaining_seconds.is_some());
    assert!(mock.throttled.lock().unwrap().is_empty());

    svc.cancel_temporary_pause();

    // 3. ProBalance when no game running & CPU >= 15% for >= 3s
    *mock.mem_load.lock().unwrap() = 40;
    *mock.processes.lock().unwrap() = vec![RunningProcessSnapshot {
        pid: 600,
        process_name: "compiler".into(),
        executable_path: Some(r"C:\Tools\compiler.exe".into()),
        session_id: 1,
        start_time_utc: None,
        cpu_total_time_ms: 0.0,
        working_set_mb: 200.0,
        has_visible_window: false,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: false,
    }];
    let _ = svc.run_single_tick(); // baseline CPU sample

    // Advance 2s with huge CPU usage (>50% across logical cores)
    let cores = CpuTopologyService.detect().logical_processor_count.max(1) as f64;
    *clock.lock().unwrap() += chrono::Duration::seconds(2);
    mock.processes.lock().unwrap()[0].cpu_total_time_ms = 2000.0 * cores * 0.6;
    let _ = svc.run_single_tick(); // triggers high-cpu start timestamp

    *clock.lock().unwrap() += chrono::Duration::seconds(4);
    mock.processes.lock().unwrap()[0].cpu_total_time_ms += 4000.0 * cores * 0.6;
    let snap_pb = svc.run_single_tick();
    assert_eq!(
        mock.throttled.lock().unwrap().get(&600),
        Some(&ThrottleAction::BelowNormal)
    );
    assert_eq!(snap_pb.throttled_processes.len(), 1);

    // 4. Fullscreen game suggestion after 5s
    *mock.fg_window.lock().unwrap() = Some(ForegroundWindowInfo {
        pid: 700,
        is_fullscreen: true,
        is_d3d_fullscreen: false,
        process_name: "unknown_indie".into(),
        executable_path: Some(r"D:\Indie\unknown_indie.exe".into()),
    });
    let s_none = svc.run_single_tick();
    assert!(s_none.suggested_game.is_none());

    *clock.lock().unwrap() += chrono::Duration::seconds(6);
    let s_some = svc.run_single_tick();
    assert!(s_some.suggested_game.is_some());

    // 5. Session stats written
    let stats_check = SessionStatsService::new(Some(dir.clone()));
    assert!(!stats_check.load_all().is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_config_export_import_round_trip() {
    let dir = temp_test_dir("Config");
    let svc = ConfigService::new(Some(dir.clone()));
    let mut cfg = AppConfig::create_default();
    cfg.poll_interval_ms = 1000;
    cfg.global_hotkey_preset = "Ctrl+Alt+F9".into();

    let export_path = dir.join("exported.json");
    svc.export_to(&export_path, &cfg).unwrap();
    let imported = svc.import_from(&export_path).unwrap();
    assert_eq!(imported.poll_interval_ms, 1000);
    assert_eq!(imported.global_hotkey_preset, "Ctrl+Alt+F9");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_gpu_preference_temp_registry_key() {
    let subkey = r"SOFTWARE\GameFocus_Test_GpuPrefs";
    let gpu = GpuPreferenceService::new(Some(subkey.into()));
    let fake_exe = r"C:\Games\Test\Game.exe";

    use gamefocus_core::native::win32::{reg_read_string, reg_write_string};

    assert!(reg_write_string(HKEY_CURRENT_USER, subkey, fake_exe, "AutoHDR=1;GpuPreference=1;X=abc;"));
    assert!(!gpu.prefer_high_performance_if_unset(fake_exe));
    assert!(!gpu.is_high_performance_enabled(Some(fake_exe)));
    assert!(gpu.set_high_performance(Some(fake_exe), false));
    assert_eq!(reg_read_string(HKEY_CURRENT_USER, subkey, fake_exe).as_deref(), Some("AutoHDR=1;GpuPreference=1;X=abc;"));

    assert!(gpu.set_high_performance(Some(fake_exe), true));
    assert!(gpu.is_high_performance_enabled(Some(fake_exe)));
    assert_eq!(reg_read_string(HKEY_CURRENT_USER, subkey, fake_exe).as_deref(), Some("AutoHDR=1;X=abc;GpuPreference=2;"));
    assert!(gpu.set_high_performance(Some(fake_exe), false));
    assert!(!gpu.is_high_performance_enabled(Some(fake_exe)));
    assert_eq!(reg_read_string(HKEY_CURRENT_USER, subkey, fake_exe).as_deref(), Some("AutoHDR=1;X=abc;"));
    assert!(gpu.prefer_high_performance_if_unset(fake_exe));
    let _ = reg_delete_value(HKEY_CURRENT_USER, subkey, fake_exe);
}

#[test]
fn test_torrent_control_mock_servers() {
    fn read_http_request(s: &mut std::net::TcpStream) -> String {
        let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let mut raw = Vec::with_capacity(2048);
        let mut buf = [0u8; 1024];
        let mut header_end: Option<usize> = None;
        let mut content_len: usize = 0;

        loop {
            match s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let end = pos + 4;
                            header_end = Some(end);
                            let headers = String::from_utf8_lossy(&raw[..pos]);
                            for line in headers.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse::<usize>().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if raw.len() >= end + content_len {
                            break;
                        }
                    }
                }
            }
        }
        String::from_utf8_lossy(&raw).into_owned()
    }

    // Minimal HTTP mock server for qBittorrent & Transmission
    let qbit_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let qbit_port = qbit_listener.local_addr().unwrap().port();
    let qbit_toggled = Arc::new(Mutex::new(false));
    let qbit_toggled_srv = Arc::clone(&qbit_toggled);

    thread::spawn(move || {
        for stream in qbit_listener.incoming().take(5) {
            let Ok(mut s) = stream else { break };
            let req = read_http_request(&mut s);
            let (code, body) = if req.contains("/api/v2/app/version") {
                ("200 OK", "v4.6.5")
            } else if req.contains("/api/v2/transfer/speedLimitsMode") {
                if *qbit_toggled_srv.lock().unwrap() {
                    ("200 OK", "1")
                } else {
                    ("200 OK", "0")
                }
            } else if req.contains("/api/v2/transfer/toggleSpeedLimitsMode") {
                let mut g = qbit_toggled_srv.lock().unwrap();
                *g = !*g;
                ("200 OK", "")
            } else {
                ("200 OK", "Ok.")
            };
            let resp = format!(
                "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                code,
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = s.flush();
            let _ = s.shutdown(std::net::Shutdown::Write);
        }
    });

    let mut tc = TorrentControlService::default();
    let mut cfg = AppConfig::create_default();
    cfg.torrent_control_enabled = true;
    cfg.torrent_client_type = "qBittorrent".into();
    cfg.torrent_web_ui_url = format!("http://127.0.0.1:{}", qbit_port);

    let (ok, msg) = tc.test_connection(&cfg);
    assert!(ok, "{}", msg);
    assert!(tc.engage(&cfg));
    assert!(*qbit_toggled.lock().unwrap());
    tc.restore(&cfg);
    assert!(!*qbit_toggled.lock().unwrap());

    // Transmission 409 + retry
    let tr_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let tr_port = tr_listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        for (index, stream) in tr_listener.incoming().take(5).enumerate() {
            let Ok(mut s) = stream else { break };
            let request = read_http_request(&mut s);
            if index >= 3 {
                assert!(request.contains("torrent-start"));
            }
            if index == 0 {
                let resp = "HTTP/1.1 409 Conflict\r\nX-Transmission-Session-Id: sess123\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = s.write_all(resp.as_bytes());
            } else {
                let body = match index {
                    1 => r#"{"result":"success","arguments":{"alt-speed-enabled":false}}"#,
                    4 => r#"{"result":"success"}"#,
                    _ => r#"{"result":"access denied"}"#,
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
            }
            let _ = s.flush();
            let _ = s.shutdown(std::net::Shutdown::Write);
        }
    });

    cfg.torrent_client_type = "Transmission".into();
    cfg.torrent_web_ui_url = format!("http://127.0.0.1:{}", tr_port);
    let (ok2, msg2) = tc.test_connection(&cfg);
    assert!(ok2, "{}", msg2);
    assert!(!tc.test_connection(&cfg).0);
    let pending = gamefocus_core::services::torrent::TorrentRecoverySnapshot {
        client_type: "Transmission".into(),
        web_ui_url: cfg.torrent_web_ui_url.clone(),
        transmission_paused_ids: vec![7],
        ..Default::default()
    };
    tc.restore_from_snapshot(&pending, &cfg);
    assert_eq!(tc.recovery_snapshot().unwrap().transmission_paused_ids, vec![7]);
    tc.restore(&cfg);
    assert!(tc.recovery_snapshot().is_none());
    server.join().unwrap();
}

#[test]
fn test_recovery_state_service() {
    let dir = temp_test_dir("Recovery");
    let rec = RecoveryStateService::new(Some(dir.clone()));
    let original_eco_qos = ProcessPowerThrottlingState { version: 1, control_mask: 1, state_mask: 1 };
    rec.save_state(&ActiveRecoveryState {
        secondary_monitors_disabled: true,
        original_display_topology: Some(2),
        processes: vec![ModifiedProcessRecoveryRecord {
            pid: 4242,
            process_name: "demo".into(),
            was_suspended: true,
            original_power_throttling: Some(original_eco_qos),
            original_priority_class: NORMAL_PRIORITY_CLASS,
            ..Default::default()
        }],
        ..Default::default()
    }).unwrap();
    assert!(rec.state_file_path.exists());

    let loaded = rec.load_state().unwrap().unwrap();
    assert_eq!(loaded.original_display_topology, Some(2));
    assert_eq!(loaded.processes[0].original_power_throttling.unwrap().state_mask, 1);

    let mock = MockProcessController::new();
    let recovered = rec.recover_from_crash(&mock, None, None, None, None, None);
    assert_eq!(recovered, 1);
    let remaining = rec.load_state().unwrap().unwrap();
    assert!(remaining.processes.is_empty());
    assert_eq!(remaining.original_display_topology, Some(2));
    assert_eq!(mock.restored_power_throttling.lock().unwrap()[0].state_mask, 1);

    fs::write(&rec.state_file_path, r#"{"Processes":[{"Pid":4242}],"SecondaryMonitorsDisabled":true}"#).unwrap();
    let legacy = rec.load_state().unwrap().unwrap();
    assert!(legacy.original_display_topology.is_none());
    assert!(legacy.processes[0].original_power_throttling.is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_recovery_journal_skips_unchanged_writes_and_retries_failed_writes() {
    let dir = temp_test_dir("recovery_write_retry");
    let recovery = RecoveryStateService::new(Some(dir.clone()));
    let record = |pid| ModifiedProcessRecoveryRecord {
        pid,
        was_suspended: true,
        ..Default::default()
    };
    let mut state = ActiveRecoveryState {
        processes: vec![record(42), record(43)],
        ..Default::default()
    };
    fs::create_dir_all(&recovery.state_file_path).unwrap();
    assert!(recovery.save_state(&state).is_err());
    fs::remove_dir(&recovery.state_file_path).unwrap();
    recovery.save_state(&state).unwrap();
    assert_eq!(recovery.load_state().unwrap(), Some(state.clone()));

    let file = std::fs::OpenOptions::new().write(true)
        .open(&recovery.state_file_path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000)).unwrap();
    let original_time = file.metadata().unwrap().modified().unwrap();
    drop(file);
    state.processes.reverse();
    recovery.clone().save_state(&state).unwrap();
    assert_eq!(fs::metadata(&recovery.state_file_path).unwrap().modified().unwrap(), original_time);

    state.processes[0].was_suspended = false;
    recovery.save_state(&state).unwrap();
    assert_ne!(fs::metadata(&recovery.state_file_path).unwrap().modified().unwrap(), original_time);
    assert!(!recovery.load_state().unwrap().unwrap().processes[1].was_suspended);
    recovery.clear_state().unwrap();
    recovery.clear_state().unwrap();
    assert!(!recovery.state_file_path.exists());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn test_live_win32_process_controller_throttle_boost_trim_restore() {
    let mut child = Command::new("cmd.exe")
        .args(["/c", "ping", "-n", "10", "127.0.0.1", ">nul"])
        .spawn()
        .expect("spawn child");
    thread::sleep(Duration::from_millis(250));
    let pid = child.id();

    let ctrl = Win32ProcessController::new();
    let procs = ctrl.get_session_processes();
    assert!(!procs.is_empty());

    let topo = CpuTopologyService.detect();
    let cpu_sets_to_apply = if !topo.background_cpu_set_ids.is_empty() {
        Some(topo.background_cpu_set_ids.clone())
    } else {
        None
    };

    let res = ctrl.apply_throttle(
        pid,
        &ThrottleOptions {
            expected_start_time_utc: None,
            action: ThrottleAction::BelowNormal,
            lower_io_priority: true,
            lower_memory_priority: true,
            restrict_cpu_set_ids: cpu_sets_to_apply.clone(),
            known_original_memory_priority: None,
            known_original_cpu_set_ids: None,
        },
        None,
        None,
        None,
        false,
    );
    assert!(res.success);
    assert!(res.memory_priority_lowered);
    assert!(res.original_memory_priority.is_some());
    if let Some(ref applied_ids) = cpu_sets_to_apply {
        assert!(res.cpu_sets_restricted);
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            assert!(!h.is_null());
            let _guard = ScopedHandle(h);
            assert_eq!(get_process_default_cpu_sets(h), Some(applied_ids.clone()));
        }
    }

    let boost = ctrl.apply_game_boost(pid, None, true);
    assert!(boost.success);

    let _trimmed = ctrl.trim_working_set(pid, None);

    let restored = ctrl.restore_process(&RestoreProcessRequest {
        pid,
        expected_start_time_utc: None,
        original_priority_class: res.original_priority_class,
        original_power_throttling: res.original_power_throttling,
        original_io_priority: res.original_io_priority,
        original_memory_priority: res.original_memory_priority,
        restore_cpu_sets: res.cpu_sets_restricted,
        original_cpu_set_ids: res.original_cpu_set_ids.unwrap_or_default(),
        was_suspended: false,
    });
    assert!(restored);

    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        assert!(!h.is_null());
        let _guard = ScopedHandle(h);
        assert_eq!(get_memory_priority(h), res.original_memory_priority);
        if res.cpu_sets_restricted {
            assert_eq!(get_process_default_cpu_sets(h), Some(Vec::new()));
        }
    }

    let started = ctrl.query_process_start_time(pid).expect("process creation time");
    let wrong_start = started - chrono::Duration::seconds(1);
    let freeze = ctrl.apply_throttle(
        pid,
        &ThrottleOptions {
            expected_start_time_utc: None,
            action: ThrottleAction::Suspend,
            lower_io_priority: false,
            lower_memory_priority: false,
            restrict_cpu_set_ids: None,
            known_original_memory_priority: None,
            known_original_cpu_set_ids: None,
        },
        None,
        None,
        None,
        false,
    );
    let mismatched_resume = ctrl.resume_process_fast(pid, wrong_start);
    let matching_resume = ctrl.resume_process_fast(pid, started);

    let _ = child.kill();
    let _ = child.wait();
    assert!(freeze.is_suspended);
    assert!(!mismatched_resume);
    assert!(matching_resume);
}

#[test]
fn test_live_system_services_smoke() {
    let mut tr = TimerResolutionService::default();
    assert!(tr.enable_high_resolution());
    assert!(tr.is_active());
    tr.restore();
    assert!(!tr.is_active());

    let _on_battery = PowerStatusService.is_on_battery();
    let _audio = get_active_audio_process_ids();
    let audio_snap = get_active_audio_sessions();
    assert!(audio_snap.all_pids().len() >= audio_snap.render_pids.len());
    let fg_hook = ForegroundHookService::start(|_| {});
    drop(fg_hook);
    let plans = PowerPlanService.get_available_plans();
    assert!(!plans.is_empty());
    let topo = CpuTopologyService.detect();
    assert!(topo.logical_processor_count >= 1);
    assert!(!topo.topology_summary.is_empty());
}

#[test]
fn test_riot_launcher_filter_and_live_discovery() {
    assert!(GameDiscoveryService::is_riot_launcher_entry(
        "Riot Game Riot_Client.live",
        "Riot Client",
        r"C:\Riot Games\Riot Client"
    ));
    assert!(!GameDiscoveryService::is_riot_launcher_entry(
        "Riot Game valorant.live",
        "VALORANT",
        r"C:\Riot Games\VALORANT\live"
    ));

    let _discovered = GameDiscoveryService.discover_games(None, None);
}

#[test]
fn test_parse_game_bar_entry_filters_and_names() {
    let ride = GameDiscoveryService::parse_game_bar_entry(
        r"C:\Users\Test\Desktop\Ride\Binaries\Win64\Ride-Win64-Shipping.exe",
    )
    .expect("should parse UE shipping binary");
    assert_eq!(ride.source, GameSource::GameBar);
    assert_eq!(ride.name, "Ride");
    assert!(ride.executable_names.is_empty());
    assert!(ride.install_directory.is_none());
    assert_eq!(
        ride.executable_path.as_deref(),
        Some(r"C:\Users\Test\Desktop\Ride\Binaries\Win64\Ride-Win64-Shipping.exe")
    );

    let mc = GameDiscoveryService::parse_game_bar_entry(
        r"E:\PrismLauncher\java\21\bin\java.exe",
    )
    .expect("should parse java runtime under launcher");
    assert!(mc.name.contains("PrismLauncher"), "got {}", mc.name);
    assert!(mc.executable_names.is_empty());

    assert!(GameDiscoveryService::parse_game_bar_entry(
        r"C:\Windows\System32\notepad.exe"
    )
    .is_none());
    assert!(GameDiscoveryService::parse_game_bar_entry(
        r"C:\Program Files\Google\Chrome\Application\chrome.exe"
    )
    .is_none());
}

#[test]
fn test_discord_database_parse_cache_and_match() {
    let sample = br#"[
        {
            "id": "356875221078245376",
            "name": "Overwatch",
            "executables": [
                { "os": "win32", "name": "overwatch.exe", "is_launcher": false },
                { "os": "win32", "name": "Battle.net.exe", "is_launcher": true }
            ]
        },
        {
            "id": "356875762940379136",
            "name": "World of Warcraft",
            "executables": [
                { "os": "win32", "name": "_retail_/wow-64.exe", "is_launcher": false },
                { "os": "darwin", "name": "_retail_/World of Warcraft.app", "is_launcher": false }
            ]
        },
        {
            "id": "999999999999999999",
            "name": "Spotify",
            "executables": [
                { "os": "win32", "name": "spotify.exe", "is_launcher": false }
            ]
        }
    ]"#;

    let cache = parse_raw_discord_json(sample).expect("parse sample json");
    let dir = temp_test_dir("DiscordDb");
    let svc = DiscordGamesService::new(Some(dir.clone()));
    svc.save_cache(&cache).expect("save cache");
    let db = svc.load_cached();
    assert!(!svc.is_cache_stale(&db));
    assert_eq!(db.game_count(), 2);

    let ow = db
        .match_process("overwatch", Some(r"C:\Games\Overwatch\overwatch.exe"))
        .expect("should match overwatch");
    assert_eq!(ow.name, "Overwatch");

    let wow = db
        .match_process("wow-64", Some(r"D:\WoW\_retail_\Wow-64.exe"))
        .expect("should match retail wow path");
    assert_eq!(wow.name, "World of Warcraft");
    assert!(db
        .match_process("wow-64", Some(r"D:\Other\Wow-64.exe"))
        .is_none());
    assert!(db
        .match_process("Battle.net", Some(r"C:\Program Files\Battle.net\Battle.net.exe"))
        .is_none());
    assert!(db
        .match_process("spotify", Some(r"C:\Users\Test\AppData\Roaming\Spotify\Spotify.exe"))
        .is_none());
    assert!(db
        .match_process("overwatch", Some(r"C:\Windows\System32\overwatch.exe"))
        .is_none());

    // Verify GameMonitorService activates via Discord DB and respects config flags
    let mock = Arc::new(MockProcessController::new());
    let mut cfg = AppConfig::create_default();
    cfg.use_discord_game_database = true;

    let db_arc = Arc::new(db);
    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg.clone(),
        Vec::new(),
        None,
        MonitorDependencies {
            discord_database: Some(Arc::clone(&db_arc)),
            ..Default::default()
        },
    );
    *mock.processes.lock().unwrap() = vec![RunningProcessSnapshot {
        pid: 750,
        process_name: "overwatch".into(),
        executable_path: Some(r"C:\Games\Overwatch\overwatch.exe".into()),
        session_id: 1,
        start_time_utc: None,
        cpu_total_time_ms: 10.0,
        working_set_mb: 1500.0,
        has_visible_window: true,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: true,
    }];
    let snap_on = monitor.run_single_tick();
    assert!(snap_on.is_game_mode_active);
    assert_eq!(snap_on.active_games.len(), 1);
    assert_eq!(snap_on.active_games[0].source, GameSource::DiscordDb);

    let mut cfg_off = cfg.clone();
    cfg_off.use_discord_game_database = false;
    cfg_off.restore_delay_seconds = 0;
    monitor.update_config(cfg_off);
    let snap_off = monitor.run_single_tick();
    assert!(!snap_off.is_game_mode_active);

    let mut cfg_disabled_id = cfg;
    cfg_disabled_id
        .disabled_discovered_game_ids
        .insert("discord:356875221078245376".into());
    cfg_disabled_id.restore_delay_seconds = 0;
    monitor.update_config(cfg_disabled_id);
    let snap_dis = monitor.run_single_tick();
    assert!(!snap_dis.is_game_mode_active);

    let _ = fs::remove_dir_all(&dir);
    let _ = DiscordGameDatabase::empty();
}

#[test]
fn test_d3d_fullscreen_auto_activation() {
    let mock = Arc::new(MockProcessController::new());
    let mut cfg = AppConfig::create_default();
    cfg.auto_activate_on_d3d_fullscreen = true;
    cfg.restore_delay_seconds = 0;

    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg.clone(),
        Vec::new(),
        None,
        MonitorDependencies::default(),
    );

    *mock.processes.lock().unwrap() = vec![RunningProcessSnapshot {
        pid: 800,
        process_name: "indie3d".into(),
        executable_path: Some(r"D:\Games\indie3d.exe".into()),
        session_id: 1,
        start_time_utc: None,
        cpu_total_time_ms: 20.0,
        working_set_mb: 900.0,
        has_visible_window: true,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: true,
    }];
    *mock.fg_window.lock().unwrap() = Some(ForegroundWindowInfo {
        pid: 800,
        is_fullscreen: true,
        is_d3d_fullscreen: true,
        process_name: "indie3d".into(),
        executable_path: Some(r"D:\Games\indie3d.exe".into()),
    });

    let snap = monitor.run_single_tick();
    assert!(snap.is_game_mode_active);
    assert_eq!(snap.active_games.len(), 1);
    assert_eq!(snap.active_games[0].source, GameSource::Direct3D);
    assert_eq!(snap.active_games[0].game_id, "d3d:indie3d");

    // Disabled config flag should not activate
    let mut cfg_off = cfg.clone();
    cfg_off.auto_activate_on_d3d_fullscreen = false;
    monitor.update_config(cfg_off);
    let snap_off = monitor.run_single_tick();
    assert!(!snap_off.is_game_mode_active);

    // Non-game fullscreen app (chrome) should not activate even when enabled
    monitor.update_config(cfg);
    *mock.fg_window.lock().unwrap() = Some(ForegroundWindowInfo {
        pid: 801,
        is_fullscreen: true,
        is_d3d_fullscreen: true,
        process_name: "chrome".into(),
        executable_path: Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".into()),
    });
    let snap_chrome = monitor.run_single_tick();
    assert!(!snap_chrome.is_game_mode_active);
}

fn make_cpu_set_buffer(entries: &[(u32, u16, u8, u8, u8)]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(entries.len() * 32);
    for &(id, group, lp_idx, llc_idx, eff) in entries {
        let mut rec = [0u8; 32];
        rec[0..4].copy_from_slice(&32u32.to_le_bytes());
        rec[4..8].copy_from_slice(&0i32.to_le_bytes()); // CpuSetInformation = 0
        rec[8..12].copy_from_slice(&id.to_le_bytes());
        rec[12..14].copy_from_slice(&group.to_le_bytes());
        rec[14] = lp_idx;
        rec[16] = llc_idx;
        rec[18] = eff;
        buf.extend_from_slice(&rec);
    }
    buf
}

fn make_l3_cache_buffer(domains: &[(u32, u16, u64)]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(domains.len() * 56);
    for &(cache_size_bytes, group, mask) in domains {
        let mut rec = [0u8; 56];
        rec[0..4].copy_from_slice(&2i32.to_le_bytes()); // RelationCache = 2
        rec[4..8].copy_from_slice(&56u32.to_le_bytes());
        rec[8] = 3; // L3 cache level
        rec[12..16].copy_from_slice(&cache_size_bytes.to_le_bytes());
        rec[38..40].copy_from_slice(&1u16.to_le_bytes()); // GroupCount = 1
        rec[40..48].copy_from_slice(&mask.to_le_bytes());
        rec[48..50].copy_from_slice(&group.to_le_bytes());
        buf.extend_from_slice(&rec);
    }
    buf
}

#[test]
fn test_cpu_topology_amd_vcache_ccd_and_intel_hybrid() {
    // 1. AMD 7950X3D-style asymmetric dual-CCD: CCD0 = 96 MB L3 (threads 0..15), CCD1 = 32 MB L3 (threads 16..31)
    let mut amd_sets_raw = Vec::new();
    for i in 0..32u8 {
        amd_sets_raw.push((0x100 + i as u32, 0u16, i, if i < 16 { 0 } else { 1 }, 0u8));
    }
    let amd_sets = parse_system_cpu_set_information(&make_cpu_set_buffer(&amd_sets_raw));
    let l3_buf = make_l3_cache_buffer(&[
        (96 * 1024 * 1024, 0, 0x0000_FFFF),
        (32 * 1024 * 1024, 0, 0xFFFF_0000),
    ]);
    let l3_domains = parse_l3_cache_domains(&l3_buf);
    let amd_topo = classify_topology(32, &amd_sets, &l3_domains);
    assert_eq!(amd_topo.kind, CpuTopologyKind::AmdVcacheCcd);
    assert!(amd_topo.is_vcache_ccd);
    assert!(!amd_topo.is_hybrid);
    assert_eq!(amd_topo.background_cpu_set_ids.len(), 16);
    assert_eq!(amd_topo.game_cpu_set_ids.len(), 16);
    assert!(amd_topo.background_cpu_set_ids.iter().all(|&id| id >= 0x110));
    assert!(amd_topo.game_cpu_set_ids.iter().all(|&id| id < 0x110));

    // 2. Intel Hybrid: P-cores (eff=1, threads 0..7), E-cores (eff=0, threads 8..15)
    let mut intel_sets_raw = Vec::new();
    for i in 0..16u8 {
        intel_sets_raw.push((0x200 + i as u32, 0u16, i, 0, if i < 8 { 1 } else { 0 }));
    }
    let intel_sets = parse_system_cpu_set_information(&make_cpu_set_buffer(&intel_sets_raw));
    let sym_l3 = parse_l3_cache_domains(&make_l3_cache_buffer(&[(24 * 1024 * 1024, 0, 0xFFFF)]));
    let intel_topo = classify_topology(16, &intel_sets, &sym_l3);
    assert_eq!(intel_topo.kind, CpuTopologyKind::IntelHybrid);
    assert!(intel_topo.is_hybrid);
    assert!(!intel_topo.is_vcache_ccd);
    assert_eq!(
        intel_topo.background_cpu_set_ids,
        (8..16).map(|i| 0x200 + i).collect::<Vec<u32>>()
    );

    // 3. Standard symmetric CPU fallback
    let sym_sets_raw: Vec<_> = (0..8u8).map(|i| (0x300 + i as u32, 0u16, i, 0, 0)).collect();
    let sym_sets = parse_system_cpu_set_information(&make_cpu_set_buffer(&sym_sets_raw));
    let sym_topo = classify_topology(8, &sym_sets, &sym_l3);
    assert_eq!(sym_topo.kind, CpuTopologyKind::Standard);
    assert_eq!(sym_topo.background_cpu_set_ids, vec![0x304, 0x305, 0x306, 0x307]);
}

#[test]
fn test_background_cpu_sets_applied_and_game_and_anticheats_untouched() {
    let mock = Arc::new(MockProcessController::new());
    let mut cfg = AppConfig::create_default();
    cfg.restrict_background_cpu_affinity = true;
    cfg.boost_active_game_priority = true;
    cfg.restore_delay_seconds = 0;

    let game = GameEntry {
        id: "manual:valorant".into(),
        name: "VALORANT".into(),
        source: GameSource::Manual,
        executable_names: vec!["valorant".into()],
        is_manual: true,
        is_enabled: true,
        ..Default::default()
    };

    let bg_ids = vec![0x110, 0x111, 0x112, 0x113];
    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg,
        vec![game],
        None,
        MonitorDependencies {
            cpu_topology: CpuTopologyInfo {
                logical_processor_count: 16,
                kind: CpuTopologyKind::AmdVcacheCcd,
                is_hybrid: false,
                is_vcache_ccd: true,
                background_cpu_set_ids: bg_ids.clone(),
                game_cpu_set_ids: vec![0x100, 0x101, 0x102, 0x103],
                background_affinity_mask: 0xFF00,
                game_affinity_mask: 0x00FF,
                topology_summary: "AMD 3D V-Cache CCD".into(),
            },
            ..Default::default()
        },
    );

    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 910,
            process_name: "valorant".into(),
            executable_path: Some(r"C:\Riot Games\VALORANT\valorant.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 2500.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 911,
            process_name: "chrome".into(),
            executable_path: Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 600.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 912,
            process_name: "vgc".into(),
            executable_path: Some(r"C:\Program Files\Riot Vanguard\vgc.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 40.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 913,
            process_name: "vgk".into(),
            executable_path: Some(r"C:\Program Files\Riot Vanguard\vgk.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 20.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 914,
            process_name: "easyanticheat".into(),
            executable_path: Some(r"C:\Program Files (x86)\EasyAntiCheat\EasyAntiCheat.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 35.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 915,
            process_name: "beservice".into(),
            executable_path: Some(r"C:\Program Files (x86)\Common Files\BattlEye\BEService.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 30.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 916,
            process_name: "faceitclient".into(),
            executable_path: Some(r"C:\Program Files\FACEIT AC\faceitclient.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 45.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
    ];

    let snap = monitor.run_single_tick();
    assert!(snap.is_game_mode_active);
    assert!(snap.is_cpu_sets_active);
    assert!(mock.boosted.lock().unwrap().contains(&910));

    let cpu_sets_map = mock.throttled_cpu_sets.lock().unwrap();
    assert_eq!(cpu_sets_map.get(&911), Some(&Some(bg_ids)));
    // Game and anti-cheats must never be throttled or receive CPU set restrictions
    for untouched_pid in [910u32, 912, 913, 914, 915, 916] {
        assert!(!cpu_sets_map.contains_key(&untouched_pid));
        assert!(!mock.throttled.lock().unwrap().contains_key(&untouched_pid));
    }
    assert_eq!(snap.throttled_processes.len(), 1);
    assert!(snap.throttled_processes[0].cpu_sets_restricted);
}

#[test]
fn test_rule_presets_and_session_exemption() {
    let cloud = RulesEngine::preset_rules(RulePresetKind::CloudDrives);
    assert!(cloud.iter().any(|r| r.process_name == "onedrive" && r.action == ThrottleAction::Idle));
    let launchers = RulesEngine::preset_rules(RulePresetKind::LauncherWebHelpers);
    assert!(launchers.iter().any(|r| r.process_name == "steamwebhelper"));
    let rgb = RulesEngine::preset_rules(RulePresetKind::WallpapersAndRgb);
    assert!(rgb.iter().any(|r| r.process_name == "wallpaper64"));

    let mock = Arc::new(MockProcessController::new());
    let mut cfg = AppConfig::create_default();
    cfg.restore_delay_seconds = 0;

    let game = GameEntry {
        id: "manual:g".into(),
        name: "G".into(),
        source: GameSource::Manual,
        executable_names: vec!["g".into()],
        is_manual: true,
        is_enabled: true,
        ..Default::default()
    };

    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg,
        vec![game],
        None,
        MonitorDependencies::default(),
    );

    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 1000,
            process_name: "g".into(),
            executable_path: Some(r"D:\Games\g.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 700.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 1001,
            process_name: "bgworker".into(),
            executable_path: Some(r"C:\Tools\bgworker.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 250.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
    ];

    let s1 = monitor.run_single_tick();
    assert_eq!(s1.throttled_processes.len(), 1);

    // Session exemption unthrottles pid 1001 without adding permanent rule
    monitor.exempt_pid_for_session(1001);
    let s2 = monitor.run_single_tick();
    assert!(s2.throttled_processes.is_empty());

    // After leaving game mode and entering again, exemption resets
    mock.processes.lock().unwrap().retain(|p| p.pid != 1000);
    let _ = monitor.run_single_tick();
    mock.processes.lock().unwrap().push(RunningProcessSnapshot {
        pid: 1000,
        process_name: "g".into(),
        executable_path: Some(r"D:\Games\g.exe".into()),
        session_id: 1,
        start_time_utc: None,
        cpu_total_time_ms: 0.0,
        working_set_mb: 700.0,
        has_visible_window: true,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: true,
    });
    let s3 = monitor.run_single_tick();
    assert_eq!(s3.throttled_processes.len(), 1);
}

#[test]
fn test_session_offenders_recorded_in_stats() {
    let dir = temp_test_dir("Offenders");
    let mock = Arc::new(MockProcessController::new());
    let clock = Arc::new(Mutex::new(Utc::now()));
    let clock_fn = {
        let c = Arc::clone(&clock);
        Arc::new(move || *c.lock().unwrap())
    };

    let mut cfg = AppConfig::create_default();
    cfg.restore_delay_seconds = 0;

    let game = GameEntry {
        id: "manual:offg".into(),
        name: "Offender Game".into(),
        source: GameSource::Manual,
        executable_names: vec!["offg".into()],
        is_manual: true,
        is_enabled: true,
        ..Default::default()
    };

    let stats_svc = SessionStatsService::new(Some(dir.clone()));
    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg,
        vec![game],
        Some(clock_fn),
        MonitorDependencies {
            session_stats_service: Some(stats_svc),
            ..Default::default()
        },
    );

    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 1100,
            process_name: "offg".into(),
            executable_path: Some(r"D:\Games\offg.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 1000.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 1101,
            process_name: "heavyhelper".into(),
            executable_path: Some(r"C:\Apps\heavyhelper.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 450.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
    ];
    let _ = monitor.run_single_tick();

    let cores = CpuTopologyService.detect().logical_processor_count.max(1) as f64;
    *clock.lock().unwrap() += chrono::Duration::seconds(3);
    mock.processes.lock().unwrap()[1].cpu_total_time_ms = 3000.0 * cores * 0.25;
    let _ = monitor.run_single_tick();

    // End game session
    mock.processes.lock().unwrap().retain(|p| p.pid != 1100);
    let _ = monitor.run_single_tick();

    let loaded = SessionStatsService::new(Some(dir.clone())).load_all();
    assert_eq!(loaded.len(), 1);
    assert!(!loaded[0].top_background_offenders.is_empty());
    assert_eq!(loaded[0].top_background_offenders[0].process_name, "heavyhelper");
    assert!(loaded[0].top_background_offenders[0].peak_cpu_percent >= 20.0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_new_launcher_parsers_battlenet_ea_xbox() {
    let bnet = GameDiscoveryService::parse_battlenet_uninstall_entry(
        "Overwatch",
        "Overwatch",
        "Blizzard Entertainment",
        r"D:\Games\Overwatch",
        r"C:\Program Files (x86)\Battle.net\Battle.net.exe",
    )
    .expect("should parse Battle.net game");
    assert_eq!(bnet.source, GameSource::BattleNet);
    assert_eq!(bnet.id, "battlenet:Overwatch");
    assert!(GameDiscoveryService::parse_battlenet_uninstall_entry(
        "Battle.net",
        "Battle.net",
        "Blizzard Entertainment",
        r"C:\Program Files (x86)\Battle.net",
        "",
    )
    .is_none());

    let ea = GameDiscoveryService::parse_ea_uninstall_entry(
        "Apex Legends",
        "Apex Legends",
        "Electronic Arts",
        r"D:\EA Games\Apex",
    )
    .expect("should parse EA game");
    assert_eq!(ea.source, GameSource::EaApp);
    assert!(GameDiscoveryService::parse_ea_uninstall_entry(
        "EA app",
        "EA app",
        "Electronic Arts",
        r"C:\Program Files\Electronic Arts\EA Desktop",
    )
    .is_none());

    let xml = r#"
    <Game configVersion="0">
      <ExecutableList>
        <Executable Name="HaloInfinite.exe" Id="Game" />
        <Executable Name="CrashReporter.exe" Id="Helper" />
      </ExecutableList>
      <ShellVisuals DefaultDisplayName="Halo Infinite" />
    </Game>
    "#;
    let xbox = GameDiscoveryService::parse_xbox_game_config_xml(
        xml,
        r"C:\XboxGames\Halo Infinite\Content",
        "Halo Infinite",
    )
    .expect("should parse Xbox MicrosoftGame.config");
    assert_eq!(xbox.source, GameSource::Xbox);
    assert_eq!(xbox.name, "Halo Infinite");
    assert_eq!(xbox.executable_names, vec!["haloinfinite".to_string()]);
}

#[test]
fn test_network_qos_policy_state_helpers() {
    let targets = NetworkQoSService::normalize_exe_targets(
        &[
            "chrome".into(),
            "Chrome.exe".into(),
            " ".into(),
            "discord.exe".into(),
        ],
        8,
    );
    assert_eq!(targets, vec!["chrome.exe".to_string(), "discord.exe".to_string()]);
    let qos = NetworkQoSService::default();
    assert!(!qos.has_active_policies());
    assert!(!qos.has_active_game_dscp());
}

#[test]
fn test_session_event_allows_signal_and_rejects_reuse() {
    use gamefocus_core::native::win32::{create_user_session_event, random_hex_128, to_wide_null};
    use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenEventW, SetEvent, WaitForSingleObject};

    let name = format!(r"Local\GameFocusTest_{}", random_hex_128());
    let event = create_user_session_event(&name).expect("create named event with explicit ACL");
    assert!(create_user_session_event(&name).is_none());
    assert_eq!(unsafe { WaitForSingleObject(event.0, 0) }, WAIT_TIMEOUT);

    let wide_name = to_wide_null(&name);
    let installer_handle = ScopedHandle(unsafe { OpenEventW(2, 0, wide_name.as_ptr()) });
    assert!(installer_handle.is_valid());
    assert_ne!(unsafe { SetEvent(installer_handle.0) }, 0);
    assert_eq!(unsafe { WaitForSingleObject(event.0, 1000) }, WAIT_OBJECT_0);
    assert!(create_user_session_event("Global\\GameFocusTest").is_none());
}

#[test]
fn test_startup_task_xml_escapes_cyrillic_and_settings() {
    let xml_min = StartupService::build_task_xml(
        r"C:\Users\Пользователь\AppData\Local\Programs\GameFocus & Co\GameFocus.exe",
        true,
    );
    assert!(xml_min.contains("encoding=\"UTF-16\""));
    assert!(xml_min.contains("<LogonTrigger>"));
    assert!(xml_min.contains("<RunLevel>HighestAvailable</RunLevel>"));
    assert!(xml_min.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
    assert!(xml_min.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"));
    assert!(xml_min.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
    assert!(xml_min.contains("GameFocus &amp; Co\\GameFocus.exe"));
    assert!(xml_min.contains("<Arguments>--minimized</Arguments>"));
    assert!(xml_min.contains("<WorkingDirectory>C:\\Users\\Пользователь\\AppData\\Local\\Programs\\GameFocus &amp; Co</WorkingDirectory>"));

    let xml_normal = StartupService::build_task_xml(
        r"C:\Users\Пользователь\AppData\Local\Programs\GameFocus\GameFocus.exe",
        false,
    );
    assert!(!xml_normal.contains("--minimized"));
    assert!(!xml_normal.contains("<Arguments>"));
}

#[test]
fn test_force_mode_overrides_paused_monitoring() {
    let mock = Arc::new(MockProcessController::new());
    let mut cfg = AppConfig::create_default();
    cfg.monitoring_enabled = false;
    cfg.restore_delay_seconds = 0;

    *mock.processes.lock().unwrap() = vec![RunningProcessSnapshot {
        pid: 1201,
        process_name: "bg_worker".into(),
        executable_path: Some(r"C:\Apps\bg_worker.exe".into()),
        session_id: 1,
        start_time_utc: None,
        cpu_total_time_ms: 0.0,
        working_set_mb: 200.0,
        has_visible_window: false,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: false,
    }];

    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg,
        Vec::new(),
        None,
        MonitorDependencies::default(),
    );

    let paused_snap = monitor.run_single_tick();
    assert!(!paused_snap.is_monitoring_enabled);
    assert!(!paused_snap.is_game_mode_active);

    monitor.set_force_game_mode(true);
    let active_snap = monitor.run_single_tick();
    assert!(active_snap.is_monitoring_enabled);
    assert!(active_snap.is_forced_game_mode);
    assert!(active_snap.is_game_mode_active);
    assert_eq!(active_snap.throttled_processes.len(), 1);
}

#[test]
fn test_session0_safe_throttling_and_no_suspend() {
    assert!(ProtectedProcesses::is_safe_throttleable_session0("Everything.exe"));
    assert!(ProtectedProcesses::is_safe_throttleable_session0("OfficeClickToRun"));
    assert!(ProtectedProcesses::is_safe_throttleable_session0("ArmouryCrate.Service.exe"));
    assert!(ProtectedProcesses::is_safe_throttleable_session0("SearchProtocolHost"));

    assert!(!ProtectedProcesses::is_safe_throttleable_session0("AsusFanControlService"));
    assert!(!ProtectedProcesses::is_safe_throttleable_session0("steamservice"));
    assert!(!ProtectedProcesses::is_safe_throttleable_session0("csrss"));
    assert!(!ProtectedProcesses::is_safe_throttleable_session0("lsass"));
    assert!(!ProtectedProcesses::is_safe_throttleable_session0("audiodg"));
    assert!(!ProtectedProcesses::is_safe_throttleable_session0("MsMpEng"));
    assert!(!ProtectedProcesses::is_safe_throttleable_session0("SearchIndexer"));

    let ide_preset = RulesEngine::preset_rules(RulePresetKind::BrowsersAndIde);
    let ide_names: HashSet<String> = ide_preset.into_iter().map(|r| r.process_name).collect();
    assert!(ide_names.contains("chrome"));
    assert!(ide_names.contains("firefox"));
    assert!(ide_names.contains("code"));
    assert!(ide_names.contains("cursor"));
    assert!(ide_names.contains("antigravity"));

    let mut cfg = AppConfig::create_default();
    cfg.throttle_session0_background_in_game = true;
    cfg.restore_delay_seconds = 0;
    cfg.rules.push(AppRule::new(
        "everything",
        ThrottleAction::Suspend,
        "test no-suspend clamp",
    ));

    let everything_snap = RunningProcessSnapshot {
        pid: 4100,
        process_name: "everything".into(),
        executable_path: Some(r"C:\Program Files\Everything\Everything.exe".into()),
        session_id: 0,
        start_time_utc: None,
        cpu_total_time_ms: 0.0,
        working_set_mb: 120.0,
        has_visible_window: false,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: false,
    };
    let fan_snap = RunningProcessSnapshot {
        pid: 4101,
        process_name: "asusfancontrolservice".into(),
        executable_path: Some(r"C:\Program Files (x86)\ASUS\AsusFanControlService\AsusFanControlService.exe".into()),
        session_id: 0,
        start_time_utc: None,
        cpu_total_time_ms: 0.0,
        working_set_mb: 24.0,
        has_visible_window: false,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: false,
    };
    let game_snap = RunningProcessSnapshot {
        pid: 4200,
        process_name: "factorio".into(),
        executable_path: Some(r"D:\Games\Factorio\bin\x64\factorio.exe".into()),
        session_id: 1,
        start_time_utc: None,
        cpu_total_time_ms: 0.0,
        working_set_mb: 2048.0,
        has_visible_window: true,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: true,
    };

    let empty_pids = HashSet::new();
    let empty_dirs = Vec::new();
    assert_eq!(
        RulesEngine::resolve_action(
            &everything_snap,
            &cfg,
            &empty_pids,
            &empty_dirs,
            9999,
            GameProfileMode::Default,
            None,
        ),
        ThrottleAction::Idle
    );
    assert_eq!(
        RulesEngine::resolve_action(
            &fan_snap,
            &cfg,
            &empty_pids,
            &empty_dirs,
            9999,
            GameProfileMode::Default,
            None,
        ),
        ThrottleAction::Ignore
    );

    let mock = Arc::new(MockProcessController::new());
    *mock.processes.lock().unwrap() = vec![everything_snap.clone(), fan_snap, game_snap];

    let game = GameEntry {
        id: "manual:factorio".into(),
        name: "Factorio".into(),
        source: GameSource::Manual,
        executable_names: vec!["factorio".into()],
        executable_path: Some(r"D:\Games\Factorio\bin\x64\factorio.exe".into()),
        is_manual: true,
        is_enabled: true,
        ..Default::default()
    };

    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg.clone(),
        vec![game],
        None,
        MonitorDependencies::default(),
    );

    let snap = monitor.run_single_tick();
    assert!(snap.is_game_mode_active);
    assert_eq!(snap.throttled_processes.len(), 1);
    let throttled = &snap.throttled_processes[0];
    assert_eq!(throttled.pid, 4100);
    assert!(!throttled.is_suspended);
    assert_eq!(throttled.reason_tag, "Session 0");

    let mut disabled_cfg = cfg;
    disabled_cfg.throttle_session0_background_in_game = false;
    monitor.update_config(disabled_cfg);
    let after_disable = monitor.run_single_tick();
    assert!(after_disable.is_game_mode_active);
    assert!(after_disable.throttled_processes.is_empty());
}

#[test]
fn test_smart_trim_on_game_start_suspended_and_memory_priority() {
    let mut cfg = AppConfig::create_default();
    cfg.smart_trim_enabled = true;
    cfg.smart_trim_on_game_start = true;
    cfg.smart_trim_memory_threshold_percent = 85;
    cfg.lower_background_memory_priority = true;
    cfg.restore_delay_seconds = 0;
    cfg.rules
        .push(AppRule::new("frozen_bg", ThrottleAction::Suspend, "Freeze"));

    let mut cfg_zero = cfg.clone();
    cfg_zero.smart_trim_memory_threshold_percent = 0;
    ConfigService::normalize(&mut cfg_zero);
    assert_eq!(cfg_zero.smart_trim_memory_threshold_percent, 0);

    let mut cfg_fifty = cfg.clone();
    cfg_fifty.smart_trim_memory_threshold_percent = 50;
    ConfigService::normalize(&mut cfg_fifty);
    assert_eq!(cfg_fifty.smart_trim_memory_threshold_percent, 50);

    let mock = Arc::new(MockProcessController::new());
    *mock.mem_load.lock().unwrap() = 45;
    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 5100,
            process_name: "factorio".into(),
            executable_path: Some(r"D:\Games\Factorio\bin\x64\factorio.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 2048.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 5101,
            process_name: "frozen_bg".into(),
            executable_path: Some(r"C:\Apps\frozen_bg.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 450.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 5102,
            process_name: "idle_bg".into(),
            executable_path: Some(r"C:\Apps\idle_bg.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 320.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
    ];

    let game = GameEntry {
        id: "manual:factorio".into(),
        name: "Factorio".into(),
        source: GameSource::Manual,
        executable_names: vec!["factorio".into()],
        executable_path: Some(r"D:\Games\Factorio\bin\x64\factorio.exe".into()),
        is_manual: true,
        is_enabled: true,
        ..Default::default()
    };

    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg.clone(),
        vec![game],
        None,
        MonitorDependencies::default(),
    );

    let snap = monitor.run_single_tick();
    assert!(snap.is_game_mode_active);
    assert_eq!(snap.throttled_processes.len(), 2);
    {
        let trimmed = mock.trimmed.lock().unwrap();
        assert!(trimmed.contains(&5101));
        assert!(trimmed.contains(&5102));
    }
    assert!(snap
        .throttled_processes
        .iter()
        .all(|p| p.memory_priority_lowered));

    let mut relaxed_cfg = cfg;
    relaxed_cfg
        .game_profiles
        .insert("manual:factorio".to_string(), GameProfileMode::Relaxed);
    monitor.update_config(relaxed_cfg);
    let relaxed_snap = monitor.run_single_tick();
    assert!(relaxed_snap.is_game_mode_active);
    assert!(relaxed_snap
        .throttled_processes
        .iter()
        .all(|p| !p.memory_priority_lowered));
}

#[test]
fn test_per_game_profile_overrides_resolution_and_roundtrip() {
    let dir = temp_test_dir("ProfileOverrides");
    let cfg_svc = ConfigService::new(Some(dir.clone()));

    let mut cfg = AppConfig::create_default();
    cfg.restrict_background_cpu_affinity = false;
    cfg.high_timer_resolution_in_game = false;
    cfg.prioritize_game_network_dscp = false;
    cfg.throttle_background_network_in_game = false;
    cfg.smart_trim_enabled = true;
    cfg.restore_delay_seconds = 0;

    cfg.game_profile_overrides.insert(
        "steam:730".to_string(),
        GameProfileOverride {
            mode: GameProfileMode::Competitive,
            default_action: Some(ThrottleAction::Idle),
            isolate_background_cpu_sets: Some(true),
            boost_game_priority: Some(true),
            switch_power_plan: Some(true),
            power_plan_guid: Some("8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c".to_string()),
            high_timer_resolution: Some(true),
            smart_trim_enabled: Some(false),
            lower_background_io_priority: Some(true),
            lower_background_memory_priority: Some(true),
            prioritize_game_network_dscp: Some(true),
            throttle_background_network: Some(true),
            network_throttle_limit_kbps: Some(256),
            enable_do_not_disturb: Some(true),
            pause_windows_update: Some(true),
            pause_windows_search: Some(true),
            ..Default::default()
        },
    );

    cfg_svc.save(&cfg).unwrap();
    let loaded = cfg_svc.load();
    assert_eq!(
        loaded.game_profiles.get("steam:730"),
        Some(&GameProfileMode::Competitive)
    );
    let ov = loaded.game_profile_overrides.get("steam:730").unwrap();
    assert_eq!(ov.default_action, Some(ThrottleAction::Idle));
    assert_eq!(ov.network_throttle_limit_kbps, Some(256));

    let active_games = vec![ActiveGameInfo {
        game_id: "steam:730".into(),
        name: "CS2".into(),
        source: GameSource::Steam,
        pid: 3001,
        process_name: "cs2".into(),
        executable_path: Some(r"D:\Steam\cs2.exe".into()),
        has_visible_window: true,
        working_set_mb: 3000.0,
        profile: GameProfileMode::Competitive,
    }];

    let eff = GameMonitorService::resolve_effective_settings(&active_games, false, &loaded);
    assert_eq!(eff.profile_mode, GameProfileMode::Competitive);
    assert!(eff.has_custom_override);
    assert_eq!(eff.override_default_action, Some(ThrottleAction::Idle));
    assert!(eff.isolate_background_cpu_sets);
    assert!(eff.high_timer_resolution);
    assert!(!eff.smart_trim_enabled);
    assert!(eff.prioritize_game_network_dscp);
    assert!(eff.throttle_background_network);
    assert_eq!(eff.network_throttle_limit_kbps, 256);

    // Verify monitor applies per-game overrides and reacts to mid-session override updates
    let mock = Arc::new(MockProcessController::new());
    let bg_ids = vec![0x11, 0x12];
    let game = GameEntry {
        id: "steam:730".into(),
        name: "CS2".into(),
        source: GameSource::Steam,
        executable_names: vec!["cs2".into()],
        is_enabled: true,
        ..Default::default()
    };

    let monitor = GameMonitorService::new(
        mock.clone(),
        loaded.clone(),
        vec![game],
        None,
        MonitorDependencies {
            cpu_topology: CpuTopologyInfo {
                logical_processor_count: 8,
                kind: CpuTopologyKind::Standard,
                background_cpu_set_ids: bg_ids.clone(),
                ..Default::default()
            },
            ..Default::default()
        },
    );

    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 3001,
            process_name: "cs2".into(),
            executable_path: Some(r"D:\Steam\cs2.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 3000.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 3002,
            process_name: "bgapp".into(),
            executable_path: Some(r"C:\Tools\bgapp.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 250.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
    ];

    let snap1 = monitor.run_single_tick();
    assert!(snap1.active_profile_has_overrides);
    assert!(snap1.is_cpu_sets_active);
    assert_eq!(
        mock.throttled.lock().unwrap().get(&3002),
        Some(&ThrottleAction::Idle)
    );
    assert_eq!(
        mock.throttled_cpu_sets.lock().unwrap().get(&3002),
        Some(&Some(bg_ids))
    );
    assert!(mock.trimmed.lock().unwrap().is_empty());

    // Mid-session change: disable CPU Sets & switch default action to BelowNormal
    let mut updated = loaded;
    updated.game_profile_overrides.insert(
        "steam:730".to_string(),
        GameProfileOverride {
            mode: GameProfileMode::Default,
            default_action: Some(ThrottleAction::BelowNormal),
            isolate_background_cpu_sets: Some(false),
            ..Default::default()
        },
    );
    monitor.update_config(updated);
    let snap2 = monitor.run_single_tick();
    assert!(!snap2.is_cpu_sets_active);
    assert_eq!(
        mock.throttled.lock().unwrap().get(&3002),
        Some(&ThrottleAction::BelowNormal)
    );
    assert_eq!(
        mock.throttled_cpu_sets.lock().unwrap().get(&3002),
        Some(&None)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_smart_trim_does_not_double_count_repeated_trims_per_pid() {
    let dir = temp_test_dir("SmartTrimDedup");
    let mock = Arc::new(MockProcessController::new());
    let clock = Arc::new(Mutex::new(Utc::now()));
    let clock_fn = {
        let c = Arc::clone(&clock);
        Arc::new(move || *c.lock().unwrap())
    };

    let mut cfg = AppConfig::create_default();
    cfg.restore_delay_seconds = 0;
    cfg.smart_trim_enabled = true;
    cfg.smart_trim_on_game_start = true;
    cfg.smart_trim_memory_threshold_percent = 80;

    let game = GameEntry {
        id: "manual:trimgame".into(),
        name: "Trim Game".into(),
        source: GameSource::Manual,
        executable_names: vec!["trimgame".into()],
        is_manual: true,
        is_enabled: true,
        ..Default::default()
    };

    let stats_svc = SessionStatsService::new(Some(dir.clone()));
    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg,
        vec![game],
        Some(clock_fn),
        MonitorDependencies {
            session_stats_service: Some(stats_svc),
            ..Default::default()
        },
    );

    *mock.mem_load.lock().unwrap() = 85;
    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 6100,
            process_name: "trimgame".into(),
            executable_path: Some(r"D:\Games\trimgame.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 1500.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 6101,
            process_name: "leakybg".into(),
            executable_path: Some(r"C:\Apps\leakybg.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 300.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
    ];

    // Initial trim
    let _ = monitor.run_single_tick();
    assert!(mock.trimmed.lock().unwrap().contains(&6101));

    // At +60s, periodic trim should NOT fire (300s cooldown)
    mock.trimmed.lock().unwrap().clear();
    *clock.lock().unwrap() += chrono::Duration::seconds(60);
    let _ = monitor.run_single_tick();
    assert!(mock.trimmed.lock().unwrap().is_empty());

    // At +310s total, periodic trim fires again for pid 6101
    *clock.lock().unwrap() += chrono::Duration::seconds(250);
    let _ = monitor.run_single_tick();
    assert!(mock.trimmed.lock().unwrap().contains(&6101));

    // End session and verify pid 6101 was only counted once at its peak (12.5 MB, not 25.0 MB)
    mock.processes.lock().unwrap().retain(|p| p.pid != 6100);
    let _ = monitor.run_single_tick();

    let loaded = SessionStatsService::new(Some(dir.clone())).load_all();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].total_trimmed_mb, 12.5);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_wasapi_audio_group_protection_and_comm_apps() {
    let mock = Arc::new(MockProcessController::new());
    let mut cfg = AppConfig::create_default();
    cfg.restore_delay_seconds = 0;
    cfg.skip_audio_playing_processes = true;
    cfg.work_to_game_freeze_enabled = true;
    cfg.smart_trim_enabled = true;
    cfg.smart_trim_on_game_start = false;
    cfg.smart_trim_memory_threshold_percent = 95;

    let game = GameEntry {
        id: "manual:audiogame".into(),
        name: "Audio Game".into(),
        source: GameSource::Manual,
        executable_names: vec!["audiogame".into()],
        is_manual: true,
        is_enabled: true,
        ..Default::default()
    };

    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg,
        vec![game],
        None,
        MonitorDependencies::default(),
    );

    // Chrome has two processes: audio utility (is_playing_audio=true) and tab renderer (false).
    // Discord and OBS are silent right now, yet protected from Work-to-Game Freeze.
    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 7000,
            process_name: "audiogame".into(),
            executable_path: Some(r"D:\Games\audiogame.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 1200.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 7001,
            process_name: "chrome".into(),
            executable_path: Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 90.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 7002,
            process_name: "chrome".into(),
            executable_path: Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 520.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 7003,
            process_name: "discord".into(),
            executable_path: Some(r"C:\Apps\Discord\Discord.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 350.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 7004,
            process_name: "obs64".into(),
            executable_path: Some(r"C:\Program Files\obs-studio\bin\64bit\obs64.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 400.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
    ];

    let snap1 = monitor.run_single_tick();
    assert!(snap1.is_game_mode_active);
    assert_eq!(snap1.audio_protected_count, 2);
    assert_eq!(snap1.frozen_work_apps_count, 0);
    assert!(!mock.suspended.lock().unwrap().contains(&7001));
    assert!(!mock.suspended.lock().unwrap().contains(&7002));
    assert!(!mock.suspended.lock().unwrap().contains(&7003));
    assert!(!mock.suspended.lock().unwrap().contains(&7004));

    // After audio stops, freeze and trim the windowless Chrome process. Keep its window responsive.
    mock.processes.lock().unwrap()[1].is_playing_audio = false;
    let snap2 = monitor.run_single_tick();
    assert_eq!(snap2.frozen_work_apps_count, 1);
    assert!(mock.suspended.lock().unwrap().contains(&7001));
    assert!(!mock.suspended.lock().unwrap().contains(&7002));
    assert!(mock.trimmed.lock().unwrap().contains(&7001));
    assert!(!mock.throttled.lock().unwrap().contains_key(&7003));
    assert!(!mock.throttled.lock().unwrap().contains_key(&7004));
}

#[test]
fn test_work_to_game_freeze_instant_alt_tab_unfreeze_and_updater_pause() {
    let mock = Arc::new(MockProcessController::new());
    let clock = Arc::new(Mutex::new(Utc::now()));
    let clock_fn = {
        let c = Arc::clone(&clock);
        Arc::new(move || *c.lock().unwrap())
    };

    let mut cfg = AppConfig::create_default();
    cfg.restore_delay_seconds = 0;
    cfg.work_to_game_freeze_enabled = true;
    cfg.pause_background_updaters_in_game = true;
    cfg.throttle_session0_background_in_game = true;
    cfg.smart_trim_enabled = true;
    cfg.smart_trim_on_game_start = false;
    cfg.smart_trim_memory_threshold_percent = 95;

    let game = GameEntry {
        id: "manual:wtggame".into(),
        name: "WTG Game".into(),
        source: GameSource::Manual,
        executable_names: vec!["wtggame".into()],
        is_manual: true,
        is_enabled: true,
        ..Default::default()
    };

    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg,
        vec![game],
        Some(clock_fn),
        MonitorDependencies::default(),
    );

    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 8000,
            process_name: "wtggame".into(),
            executable_path: Some(r"D:\Games\wtggame.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 2000.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 8001,
            process_name: "code".into(),
            executable_path: Some(r"C:\Users\Test\AppData\Local\Programs\Microsoft VS Code\Code.exe".into()),
            session_id: 1,
            start_time_utc: Some(Utc::now()),
            cpu_total_time_ms: 0.0,
            working_set_mb: 400.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 8002,
            process_name: "code".into(),
            executable_path: Some(r"C:\Users\Test\AppData\Local\Programs\Microsoft VS Code\Code.exe".into()),
            session_id: 1,
            start_time_utc: Some(Utc::now()),
            cpu_total_time_ms: 0.0,
            working_set_mb: 650.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 8003,
            process_name: "googleupdate".into(),
            executable_path: Some(r"C:\Program Files (x86)\Google\Update\GoogleUpdate.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 45.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 8004,
            process_name: "officeclicktorun".into(),
            executable_path: Some(r"C:\Program Files\Common Files\Microsoft Shared\ClickToRun\OfficeClickToRun.exe".into()),
            session_id: 0,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 80.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
    ];

    let snap1 = monitor.run_single_tick();
    assert!(snap1.is_game_mode_active);
    assert_eq!(snap1.frozen_work_apps_count, 1);
    assert_eq!(snap1.paused_updaters_count, 1);
    assert!(!mock.suspended.lock().unwrap().contains(&8001));
    assert!(mock.suspended.lock().unwrap().contains(&8002));
    assert!(mock.suspended.lock().unwrap().contains(&8003));
    // Session 0 updater must be clamped to Idle (never suspended!)
    assert!(!mock.suspended.lock().unwrap().contains(&8004));
    assert_eq!(
        mock.throttled.lock().unwrap().get(&8004),
        Some(&ThrottleAction::Idle)
    );

    // Instant Alt+Tab into VS Code main window (pid 8001) BEFORE next monitor tick:
    let resumed = monitor.handle_foreground_change(8001);
    assert_eq!(resumed, 1);
    assert!(!mock.suspended.lock().unwrap().contains(&8001));
    assert!(!mock.suspended.lock().unwrap().contains(&8002));
    {
        let fast = mock.fast_resumed.lock().unwrap();
        assert!(!fast.contains(&8001));
        assert!(fast.contains(&8002));
    }

    // Even if user Alt+Tabs back into the game immediately (at +2s < 10s cooldown),
    // VS Code stays unfrozen during the 10s Alt+Tab grace cooldown.
    *clock.lock().unwrap() += chrono::Duration::seconds(2);
    let snap2 = monitor.run_single_tick();
    assert_eq!(snap2.frozen_work_apps_count, 0);
    assert!(!mock.suspended.lock().unwrap().contains(&8001));
    assert!(!mock.suspended.lock().unwrap().contains(&8002));
    assert!(mock.suspended.lock().unwrap().contains(&8003));

    // After 10s cooldown expires (+12s), VS Code is frozen again while user stays in-game.
    *clock.lock().unwrap() += chrono::Duration::seconds(12);
    let snap3 = monitor.run_single_tick();
    assert_eq!(snap3.frozen_work_apps_count, 1);
    assert!(!mock.suspended.lock().unwrap().contains(&8001));
    assert!(mock.suspended.lock().unwrap().contains(&8002));
}

#[derive(Default)]
struct MockEtwState {
    active: bool,
    start_calls: u32,
    stop_calls: u32,
    tracked_game_pids: Vec<u32>,
    next_delta: EtwTickDelta,
}

struct MockEtwTelemetryBackend {
    state: Arc<Mutex<MockEtwState>>,
}

impl EtwTelemetryBackend for MockEtwTelemetryBackend {
    fn start(&self, game_pids: &[u32], _track_network: bool, _track_frames: bool) -> bool {
        let mut st = self.state.lock().unwrap();
        st.active = true;
        st.start_calls += 1;
        st.tracked_game_pids = game_pids.to_vec();
        true
    }

    fn update_game_pids(&self, game_pids: &[u32]) {
        self.state.lock().unwrap().tracked_game_pids = game_pids.to_vec();
    }

    fn drain_delta(&self) -> EtwTickDelta {
        let mut st = self.state.lock().unwrap();
        std::mem::take(&mut st.next_delta)
    }

    fn stop(&self) {
        let mut st = self.state.lock().unwrap();
        st.active = false;
        st.stop_calls += 1;
    }

    fn is_active(&self) -> bool {
        self.state.lock().unwrap().active
    }
}

#[test]
fn test_etw_kernel_network_parser_and_frame_time_analyzer() {
    let mut payload = [0u8; 8];
    payload[0..4].copy_from_slice(&4321u32.to_le_bytes());
    payload[4..8].copy_from_slice(&65536u32.to_le_bytes());
    assert_eq!(parse_kernel_network_event(11, 999, &payload), Some((4321, 65536)));

    // Header PID fallback when payload PID is 0 / u32::MAX
    payload[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(parse_kernel_network_event(26, 777, &payload), Some((777, 65536)));

    // Invalid event ID / zero or oversized size -> None
    assert_eq!(parse_kernel_network_event(99, 777, &payload), None);
    payload[4..8].copy_from_slice(&0u32.to_le_bytes());
    assert_eq!(parse_kernel_network_event(10, 777, &payload), None);
    payload[4..8].copy_from_slice(&(128u32 * 1024 * 1024).to_le_bytes());
    assert_eq!(parse_kernel_network_event(10, 777, &payload), None);

    // FrameTimeAnalyzer: 10 MHz QPC (1 ms = 10_000 ticks)
    let mut analyzer = FrameTimeAnalyzer::new(10_000_000.0);
    let mut qpc = 1_000_000i64;
    let frame_step = 83_333i64; // ~8.333 ms (~120 FPS)
    analyzer.record_present_qpc(100, qpc);
    for _ in 0..60 {
        qpc += frame_step;
        analyzer.record_present_qpc(100, qpc);
    }

    // 85 ms stutter spike -> triggers 1 stutter
    qpc += 850_000;
    analyzer.record_present_qpc(100, qpc);
    assert_eq!(analyzer.take_stutter_spikes().len(), 1);

    // Immediate second spike within 2s -> debounced
    qpc += 900_000;
    analyzer.record_present_qpc(100, qpc);
    assert_eq!(analyzer.take_stutter_spikes().len(), 0);
    assert_eq!(analyzer.session_stutter_count(), 1);

    let (live_fps, live_1pct) = analyzer.live_metrics();
    assert!(live_fps.is_some());
    assert!(live_1pct.is_some());
    let (sess_fps, sess_1pct) = analyzer.session_metrics();
    assert!(sess_fps.is_some());
    assert!(sess_1pct.is_some());

    // Suspect ranker picks disk-thrashing / CPU culprit with dominant cause
    let suspect = rank_stutter_suspect(&[
        StutterSuspectInput {
            pid: 10,
            process_name: "idle_app".into(),
            cpu_percent: 0.5,
            disk_mb_per_sec: 0.2,
            page_faults_per_sec: 20.0,
            network_kbps: 10.0,
        },
        StutterSuspectInput {
            pid: 20,
            process_name: "searchindexer".into(),
            cpu_percent: 3.0,
            disk_mb_per_sec: 12.0,
            page_faults_per_sec: 400.0,
            network_kbps: 0.0,
        },
    ])
    .expect("expected stutter culprit");
    assert_eq!(suspect.process_name, "searchindexer");
    assert_eq!(suspect.dominant_cause, "Диск I/O");
}

#[test]
fn test_live_ping_spike_guard_and_stutter_blame_and_before_after_telemetry() {
    let mock = Arc::new(MockProcessController::new());
    *mock.mem_load.lock().unwrap() = 50;

    let etw_state = Arc::new(Mutex::new(MockEtwState::default()));
    let etw_backend = Box::new(MockEtwTelemetryBackend {
        state: Arc::clone(&etw_state),
    });

    let start = Utc::now();
    let clock = Arc::new(Mutex::new(start));
    let clock_fn = {
        let c = Arc::clone(&clock);
        Arc::new(move || *c.lock().unwrap())
    };

    let tmp_dir = std::env::temp_dir().join(format!(
        "gf_stage3_test_{}",
        start.timestamp_nanos_opt().unwrap_or(0)
    ));
    let _ = fs::create_dir_all(&tmp_dir);
    let stats_service = SessionStatsService::new(Some(tmp_dir.clone()));

    let mut cfg = AppConfig::create_default();
    cfg.monitoring_enabled = true;
    cfg.restore_delay_seconds = 0;
    cfg.default_action = ThrottleAction::BelowNormal;
    cfg.ping_spike_guard_enabled = true;
    cfg.ping_spike_threshold_kbps = 1024;
    cfg.ping_spike_trigger_seconds = 3;
    cfg.stutter_blame_enabled = true;
    cfg.smart_trim_enabled = false;

    let games = vec![GameEntry {
        id: "steam:stage3game".into(),
        name: "Stage 3 Game".into(),
        source: GameSource::Steam,
        install_directory: Some(r"D:\Games\Stage3".into()),
        executable_names: vec!["stage3game".into()],
        executable_path: Some(r"D:\Games\Stage3\stage3game.exe".into()),
        is_manual: false,
        is_enabled: true,
    }];

    let monitor = GameMonitorService::new(
        Arc::clone(&mock) as Arc<dyn ProcessController>,
        cfg,
        games,
        Some(clock_fn),
        MonitorDependencies {
            session_stats_service: Some(stats_service),
            etw_telemetry: Some(etw_backend),
            ..Default::default()
        },
    );

    // 1. Pre-game idle ticks (CPU 40% baseline -> ~10s elapsed between ticks)
    *mock.processes.lock().unwrap() = vec![RunningProcessSnapshot {
        pid: 3001,
        process_name: "chrome".into(),
        executable_path: None,
        session_id: 1,
        start_time_utc: None,
        cpu_total_time_ms: 0.0,
        working_set_mb: 350.0,
        has_visible_window: false,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: false,
    }];
    let idle1 = monitor.run_single_tick();
    assert!(!idle1.is_etw_active);
    assert_eq!(etw_state.lock().unwrap().start_calls, 0);

    *clock.lock().unwrap() += chrono::Duration::seconds(2);
    *mock.processes.lock().unwrap() = vec![RunningProcessSnapshot {
        pid: 3001,
        process_name: "chrome".into(),
        executable_path: None,
        session_id: 1,
        start_time_utc: None,
        cpu_total_time_ms: 800.0, // 40% of 2s
        working_set_mb: 350.0,
        has_visible_window: false,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: false,
    }];
    let idle2 = monitor.run_single_tick();
    assert!(!idle2.is_game_mode_active);
    assert!(!idle2.is_etw_active);

    // 2. Enter Game Mode: game starts + ETW activates
    *clock.lock().unwrap() += chrono::Duration::seconds(2);
    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 9001,
            process_name: "stage3game".into(),
            executable_path: Some(r"D:\Games\Stage3\stage3game.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 500.0,
            working_set_mb: 2048.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 3001,
            process_name: "chrome".into(),
            executable_path: None,
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 900.0, // drops to ~5% background CPU
            working_set_mb: 350.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 3002,
            process_name: "steamwebhelper".into(),
            executable_path: None,
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 0.0,
            working_set_mb: 250.0,
            has_visible_window: false,
            disk_io_bytes: 100 * 1024 * 1024,
            parent_pid: 0,
            page_fault_count: 1000,
            is_playing_audio: false,
        },
    ];

    // Simulate ETW tick with heavy network spike on chrome (pid 3001): 4 MB over 2s = 2048 KB/s
    etw_state.lock().unwrap().next_delta = EtwTickDelta {
        network_bytes_by_pid: [(3001, 4 * 1024 * 1024)].into_iter().collect(),
        live_fps: Some(118.5),
        live_one_percent_low_fps: Some(84.0),
        session_avg_fps: Some(118.5),
        session_one_percent_low_fps: Some(84.0),
        stutter_spikes_ms: Vec::new(),
        session_stutter_count: 0,
    };

    let s1 = monitor.run_single_tick();
    assert!(s1.is_game_mode_active);
    assert!(s1.is_etw_active);
    assert_eq!(etw_state.lock().unwrap().start_calls, 1);
    assert_eq!(s1.ping_guard_active_count, 0); // not yet 3s sustained

    // +4s sustained > 1024 KB/s + DXGI stutter spike + disk I/O burst on steamwebhelper (3002)
    *clock.lock().unwrap() += chrono::Duration::seconds(4);
    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 9001,
            process_name: "stage3game".into(),
            executable_path: Some(r"D:\Games\Stage3\stage3game.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 2500.0,
            working_set_mb: 2048.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 3001,
            process_name: "chrome".into(),
            executable_path: None,
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 1000.0, // ~2.5%
            working_set_mb: 350.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 3002,
            process_name: "steamwebhelper".into(),
            executable_path: None,
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 120.0, // ~3%
            working_set_mb: 250.0,
            has_visible_window: false,
            disk_io_bytes: 160 * 1024 * 1024, // +60 MB over 4s = 15 MB/s
            parent_pid: 0,
            page_fault_count: 5000,
            is_playing_audio: false,
        },
    ];
    etw_state.lock().unwrap().next_delta = EtwTickDelta {
        network_bytes_by_pid: [(3001, 8 * 1024 * 1024)].into_iter().collect(), // 2048 KB/s
        live_fps: Some(116.0),
        live_one_percent_low_fps: Some(72.0),
        session_avg_fps: Some(117.2),
        session_one_percent_low_fps: Some(76.5),
        stutter_spikes_ms: vec![78.4],
        session_stutter_count: 1,
    };

    let s2 = monitor.run_single_tick();
    assert_eq!(s2.ping_guard_active_count, 1);
    assert_eq!(
        mock.throttled.lock().unwrap().get(&3001),
        Some(&ThrottleAction::Idle)
    );
    let chrome_info = s2
        .throttled_processes
        .iter()
        .find(|p| p.pid == 3001)
        .expect("chrome throttled");
    assert_eq!(chrome_info.reason_tag, "Ping Guard");

    assert_eq!(s2.stutter_count, 1);
    assert_eq!(s2.recent_stutters.len(), 1);
    assert_eq!(s2.recent_stutters[0].culprit_process, "steamwebhelper");
    assert_eq!(s2.recent_stutters[0].dominant_cause, "Диск I/O");

    // 3. Game closes -> ETW stops and Before/After session record is saved
    *clock.lock().unwrap() += chrono::Duration::seconds(2);
    *mock.processes.lock().unwrap() = vec![RunningProcessSnapshot {
        pid: 3001,
        process_name: "chrome".into(),
        executable_path: None,
        session_id: 1,
        start_time_utc: None,
        cpu_total_time_ms: 1050.0,
        working_set_mb: 350.0,
        has_visible_window: false,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: false,
    }];
    let s3 = monitor.run_single_tick();
    assert!(!s3.is_game_mode_active);
    assert!(!s3.is_etw_active);
    assert_eq!(etw_state.lock().unwrap().stop_calls, 1);

    let saved = SessionStatsService::new(Some(tmp_dir.clone())).load_all();
    assert_eq!(saved.len(), 1);
    let rec = &saved[0];
    assert!(rec.baseline_background_cpu_percent.is_some());
    assert!(rec.cpu_saved_percent.is_some());
    assert_eq!(rec.avg_fps, Some(117.2));
    assert_eq!(rec.one_percent_low_fps, Some(76.5));
    assert_eq!(rec.stutter_count, 1);
    assert_eq!(rec.ping_spike_interventions, 1);
    assert_eq!(rec.top_stutter_culprits.len(), 1);
    assert_eq!(rec.top_stutter_culprits[0].process_name, "steamwebhelper");

    let _ = fs::remove_dir_all(&tmp_dir);
}

#[test]
fn test_work_to_game_freeze_process_tree_and_instant_alt_tab_unfreeze() {
    let mock = Arc::new(MockProcessController::new());
    let start = Utc::now();
    let clock = Arc::new(Mutex::new(start));
    let clock_fn = {
        let c = Arc::clone(&clock);
        Arc::new(move || *c.lock().unwrap())
    };

    let mut cfg = AppConfig::create_default();
    cfg.monitoring_enabled = true;
    cfg.restore_delay_seconds = 0;
    cfg.work_to_game_freeze_enabled = true;
    cfg.unthrottle_foreground_app = true;
    cfg.pause_background_updaters_in_game = false;
    cfg.smart_trim_enabled = true;
    cfg.smart_trim_on_game_start = false;
    cfg.default_action = ThrottleAction::BelowNormal;

    // Verify new WebView2 / RAM-saving config defaults
    assert!(cfg.minimize_to_tray_on_minimize);
    assert!(cfg.auto_unload_ui_in_game);
    assert!(cfg.low_ram_webview_mode);

    cfg.rules.push(AppRule::new("secondary_ui", ThrottleAction::Ignore, ""));

    let games = vec![GameEntry {
        id: "steam:treegame".into(),
        name: "Tree Game".into(),
        source: GameSource::Steam,
        install_directory: Some(r"D:\Games\TreeGame".into()),
        executable_names: vec!["treegame".into()],
        executable_path: Some(r"D:\Games\TreeGame\treegame.exe".into()),
        is_manual: false,
        is_enabled: true,
    }];

    let monitor = GameMonitorService::new(
        Arc::clone(&mock) as Arc<dyn ProcessController>,
        cfg,
        games,
        Some(clock_fn),
        MonitorDependencies::default(),
    );

    // Process tree:
    //   code.exe (9101) -> language_server.exe (9102) -> node.exe (9103)
    //   excluded child: powershell.exe (9104) under code.exe (must NOT freeze)
    //   audio child: helper_audio.exe (9105) playing WASAPI sound (must NOT freeze)
    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 9000,
            parent_pid: 0,
            process_name: "treegame".into(),
            executable_path: Some(r"D:\Games\TreeGame\treegame.exe".into()),
            session_id: 1,
            start_time_utc: Some(start),
            cpu_total_time_ms: 0.0,
            working_set_mb: 1500.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 9101,
            parent_pid: 0,
            process_name: "code".into(),
            executable_path: Some(r"C:\Users\Test\AppData\Local\Programs\Microsoft VS Code\Code.exe".into()),
            session_id: 1,
            start_time_utc: Some(start),
            cpu_total_time_ms: 0.0,
            working_set_mb: 420.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 9102,
            parent_pid: 9101,
            process_name: "language_server".into(),
            executable_path: None,
            session_id: 1,
            start_time_utc: Some(start),
            cpu_total_time_ms: 0.0,
            working_set_mb: 310.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 9103,
            parent_pid: 9102,
            process_name: "node".into(),
            executable_path: None,
            session_id: 1,
            start_time_utc: Some(start),
            cpu_total_time_ms: 0.0,
            working_set_mb: 180.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 9106,
            parent_pid: 9101,
            process_name: "secondary_ui".into(),
            session_id: 1,
            start_time_utc: Some(start),
            has_visible_window: true,
            ..Default::default()
        },
        RunningProcessSnapshot {
            pid: 9104,
            parent_pid: 9101,
            process_name: "powershell".into(),
            executable_path: None,
            session_id: 1,
            start_time_utc: Some(start),
            cpu_total_time_ms: 0.0,
            working_set_mb: 70.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 9105,
            parent_pid: 9101,
            process_name: "helper_audio".into(),
            executable_path: None,
            session_id: 1,
            start_time_utc: Some(start),
            cpu_total_time_ms: 0.0,
            working_set_mb: 40.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
    ];

    let snap1 = monitor.run_single_tick();
    assert!(snap1.is_game_mode_active);
    assert_eq!(snap1.frozen_work_apps_count, 2);
    assert_eq!(
        mock.throttled.lock().unwrap().get(&9101),
        Some(&ThrottleAction::Idle)
    );
    assert!(!mock.suspended.lock().unwrap().contains(&9101));
    assert!(mock.suspended.lock().unwrap().contains(&9102));
    assert!(mock.suspended.lock().unwrap().contains(&9103));
    assert!(!mock.suspended.lock().unwrap().contains(&9104));
    assert!(!mock.suspended.lock().unwrap().contains(&9105));
    // Child processes frozen by tree also got trimmed once
    assert!(mock.trimmed.lock().unwrap().contains(&9102));
    assert!(mock.trimmed.lock().unwrap().contains(&9103));

    // The window owner stays responsive so Windows can focus it and wake both helpers.
    let resumed = monitor.handle_foreground_change(9106);
    assert_eq!(resumed, 2);
    assert!(!mock.suspended.lock().unwrap().contains(&9101));
    assert!(!mock.suspended.lock().unwrap().contains(&9102));
    assert!(!mock.suspended.lock().unwrap().contains(&9103));

    // Within 10s cooldown (+3s): tree stays unfrozen
    *clock.lock().unwrap() += chrono::Duration::seconds(3);
    let snap2 = monitor.run_single_tick();
    assert_eq!(snap2.frozen_work_apps_count, 0);
    assert!(!mock.suspended.lock().unwrap().contains(&9102));
    assert!(!mock.suspended.lock().unwrap().contains(&9103));

    // A poll keeps the group awake even after the hook cooldown expired.
    *mock.fg_pid.lock().unwrap() = Some(9106);
    *clock.lock().unwrap() += chrono::Duration::seconds(12);
    assert_eq!(monitor.run_single_tick().frozen_work_apps_count, 0);
    *mock.fg_pid.lock().unwrap() = Some(9000);

    // After the cooldown only the windowless helpers are suspended again.
    *clock.lock().unwrap() += chrono::Duration::seconds(12);
    let snap3 = monitor.run_single_tick();
    assert_eq!(snap3.frozen_work_apps_count, 2);
    assert!(!mock.suspended.lock().unwrap().contains(&9101));
    assert!(mock.suspended.lock().unwrap().contains(&9102));
    assert!(mock.suspended.lock().unwrap().contains(&9103));

    // The hook can race with PID reuse in a helper before the next poll.
    mock.processes.lock().unwrap().iter_mut().find(|p| p.pid == 9103).unwrap()
        .start_time_utc = Some(start + chrono::Duration::seconds(1));
    assert_eq!(monitor.handle_foreground_change(9106), 1);
    assert_eq!(mock.fast_resumed.lock().unwrap().iter().filter(|&&pid| pid == 9103).count(), 1);
}

#[test]
fn test_wallpaper_cli_target_detection_and_refresh_rate_selection() {
    let running = vec![
        RunningProcessSnapshot {
            pid: 101,
            process_name: "wallpaper64".into(),
            executable_path: Some(r"D:\Steam\wallpaper_engine\wallpaper64.exe".into()),
            ..Default::default()
        },
        RunningProcessSnapshot {
            pid: 102,
            process_name: "lively".into(),
            executable_path: Some(r"C:\Apps\Lively\Lively.exe".into()),
            ..Default::default()
        },
    ];
    let targets = find_wallpaper_cli_targets(&running);
    assert_eq!(
        targets.wallpaper_engine_exe.as_deref(),
        Some(r"D:\Steam\wallpaper_engine\wallpaper64.exe")
    );
    assert!(targets
        .lively_exe
        .as_deref()
        .is_some_and(|p| p.ends_with("Lively.exe") || p.ends_with("Livelycu.exe")));

    let current = DisplayModeCandidate {
        width: 1920,
        height: 1080,
        bits_per_pel: 32,
        frequency_hz: 60,
    };
    let modes = vec![
        DisplayModeCandidate {
            width: 1920,
            height: 1080,
            bits_per_pel: 32,
            frequency_hz: 144,
        },
        DisplayModeCandidate {
            width: 1920,
            height: 1080,
            bits_per_pel: 32,
            frequency_hz: 240,
        },
        DisplayModeCandidate {
            width: 2560,
            height: 1440,
            bits_per_pel: 32,
            frequency_hz: 360,
        },
    ];
    assert_eq!(select_max_refresh_rate(current, &modes), Some(240));
    assert_eq!(
        select_max_refresh_rate(
            DisplayModeCandidate {
                frequency_hz: 240,
                ..current
            },
            &modes
        ),
        None
    );
}

#[test]
fn test_profiles_bundle_export_import_preserves_personal_settings() {
    let dir = std::env::temp_dir().join(format!("gf_prof_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let svc = ConfigService::new(Some(dir.clone()));

    let mut source_cfg = AppConfig::create_default();
    source_cfg.rules.push(AppRule::new("myproc", ThrottleAction::Idle, "Rule note"));
    source_cfg
        .game_profiles
        .insert("steam:730".into(), GameProfileMode::Competitive);
    source_cfg.torrent_username = "secret_user".into();

    let bundle_path = dir.join("profiles.json");
    svc.export_profiles_to(&bundle_path, &source_cfg).unwrap();

    let mut local_cfg = AppConfig::create_default();
    local_cfg.torrent_username = "keep_my_local_login".into();
    local_cfg.show_hud_toast = false;

    let imported = svc.import_profiles_from(&bundle_path, &local_cfg).unwrap();
    assert_eq!(imported.torrent_username, "keep_my_local_login");
    assert!(!imported.show_hud_toast);
    assert_eq!(
        imported.game_profiles.get("steam:730").copied(),
        Some(GameProfileMode::Competitive)
    );
    assert!(imported.rules.iter().any(|r| r.process_name == "myproc"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_updater_semver_and_github_release_parsing() {
    assert_eq!(
        compare_semver("1.0.5", "v1.1.0"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_semver("1.1.0", "v1.1.0"),
        std::cmp::Ordering::Equal
    );
    assert_eq!(
        compare_semver("1.2.0", "v1.1.9"),
        std::cmp::Ordering::Greater
    );

    let json = br#"{
        "tag_name": "v1.2.0",
        "name": "GameFocus v1.2.0",
        "published_at": "2026-12-12T20:00:00Z",
        "html_url": "https://github.com/kabrik-gg/GameFocus/releases/tag/v1.2.0",
        "assets": [
            {
                "name": "GameFocus_Setup_1.2.0.exe",
                "browser_download_url": "https://github.com/kabrik-gg/GameFocus/releases/download/v1.2.0/GameFocus_Setup_1.2.0.exe"
            }
        ]
    }"#;
    let parsed = parse_github_release_json(json, "1.0.0").unwrap();
    assert!(parsed.update_available);
    assert_eq!(parsed.latest_version, "v1.2.0");
    assert!(parsed.installer_url.is_some());
}

#[test]
fn test_battery_profile_disables_high_timer_and_switches_power_plan() {
    let mut cfg = AppConfig::create_default();
    cfg.high_timer_resolution_in_game = true;
    cfg.switch_power_plan_in_game = true;
    cfg.game_power_plan_guid = Some("8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c".into());
    cfg.use_relaxed_profile_on_battery = true;
    cfg.battery_disable_high_timer = true;
    cfg.battery_auto_switch_power_plan = true;
    cfg.battery_power_plan_guid = Some("381b4222-f694-41f0-9685-ff5bb260df2e".into());
    cfg.battery_default_action = ThrottleAction::EcoQoSOnly;

    let ac = GameMonitorService::resolve_effective_settings(&[], false, &cfg);
    assert!(ac.high_timer_resolution);
    assert_eq!(
        ac.power_plan_guid.as_deref(),
        Some("8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c")
    );
    assert_eq!(ac.override_default_action, None);

    let bat = GameMonitorService::resolve_effective_settings(&[], true, &cfg);
    assert_eq!(bat.profile_mode, GameProfileMode::Relaxed);
    assert!(!bat.high_timer_resolution);
    assert!(bat.switch_power_plan);
    assert_eq!(
        bat.power_plan_guid.as_deref(),
        Some("381b4222-f694-41f0-9685-ff5bb260df2e")
    );
    assert_eq!(bat.override_default_action, Some(ThrottleAction::EcoQoSOnly));
}

#[test]
fn test_stutter_blame_auto_escalates_repeat_offender() {
    let mock = Arc::new(MockProcessController::new());
    let etw_state = Arc::new(Mutex::new(MockEtwState::default()));
    let now = chrono::Utc::now();
    let clock = Arc::new(Mutex::new(now));
    let clock_clone = Arc::clone(&clock);
    let clock_fn: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> =
        Arc::new(move || *clock_clone.lock().unwrap());

    let mut cfg = AppConfig::create_default();
    cfg.default_action = ThrottleAction::BelowNormal;
    cfg.stutter_blame_enabled = true;
    cfg.stutter_blame_auto_throttle = true;
    cfg.stutter_blame_auto_threshold = 2;
    cfg.stutter_blame_auto_action = ThrottleAction::Idle;

    let games = vec![GameEntry {
        id: "manual:stuttergame".into(),
        name: "StutterGame".into(),
        source: GameSource::Manual,
        install_directory: Some(r"D:\Games\StutterGame".into()),
        executable_names: vec!["stuttergame".into()],
        executable_path: Some(r"D:\Games\StutterGame\stuttergame.exe".into()),
        is_manual: true,
        is_enabled: true,
    }];

    let deps = MonitorDependencies {
        etw_telemetry: Some(Box::new(MockEtwTelemetryBackend {
            state: Arc::clone(&etw_state),
        })),
        ..Default::default()
    };

    let monitor = GameMonitorService::new(
        Arc::clone(&mock) as Arc<dyn ProcessController>,
        cfg,
        games,
        Some(clock_fn),
        deps,
    );

    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 5100,
            process_name: "stuttergame".into(),
            executable_path: Some(r"D:\Games\StutterGame\stuttergame.exe".into()),
            session_id: 1,
            has_visible_window: true,
            ..Default::default()
        },
        RunningProcessSnapshot {
            pid: 5200,
            process_name: "heavy_bg".into(),
            session_id: 1,
            cpu_total_time_ms: 100.0,
            disk_io_bytes: 1_000_000,
            page_fault_count: 100,
            ..Default::default()
        },
    ];

    // Tick 1: enters game mode, heavy_bg throttled with BelowNormal
    let s1 = monitor.run_single_tick();
    assert!(s1.is_game_mode_active);
    assert_eq!(
        mock.throttled.lock().unwrap().get(&5200).copied(),
        Some(ThrottleAction::BelowNormal)
    );

    // Tick 2 (+2s): spike #1 caused by heavy_bg disk I/O -> below threshold 2, stays BelowNormal
    *clock.lock().unwrap() += chrono::Duration::seconds(2);
    if let Some(p) = mock.processes.lock().unwrap().iter_mut().find(|p| p.pid == 5200) {
        p.cpu_total_time_ms = 2500.0;
        p.disk_io_bytes = 95_000_000;
        p.page_fault_count = 6000;
    }
    etw_state.lock().unwrap().next_delta = EtwTickDelta {
        stutter_spikes_ms: vec![78.0],
        ..Default::default()
    };
    let s2 = monitor.run_single_tick();
    assert_eq!(s2.stutter_guard_active_count, 0);

    // Tick 3 (+4s): spike #2 caused by heavy_bg -> threshold reached, auto-escalates to Idle!
    *clock.lock().unwrap() += chrono::Duration::seconds(2);
    if let Some(p) = mock.processes.lock().unwrap().iter_mut().find(|p| p.pid == 5200) {
        p.cpu_total_time_ms = 5500.0;
        p.disk_io_bytes = 210_000_000;
        p.page_fault_count = 14000;
    }
    etw_state.lock().unwrap().next_delta = EtwTickDelta {
        stutter_spikes_ms: vec![92.0],
        ..Default::default()
    };
    let s3 = monitor.run_single_tick();
    assert_eq!(s3.stutter_guard_active_count, 1);
    assert_eq!(
        mock.throttled.lock().unwrap().get(&5200).copied(),
        Some(ThrottleAction::Idle)
    );
    assert!(s3.recent_stutters.first().is_some_and(|e| e.auto_escalated));
}

#[test]
fn test_pdh_pid_parser_and_gpu_monitor_safety() {
    assert_eq!(
        parse_pdh_pid("pid_18132_luid_0x00000000_0x0000e7a9_phys_0_eng_0_engtype_3d"),
        Some(18132)
    );
    assert_eq!(
        parse_pdh_pid("PID_404_luid_0x00000000_phys_0"),
        Some(404)
    );
    assert_eq!(parse_pdh_pid("invalid_instance"), None);

    let mut gpu = gamefocus_core::services::gpu_monitor::GpuMonitorService::new();
    let _map = gpu.sample();
}

#[test]
fn test_system_diagnostics_returns_core_checks() {
    let pps = PowerPlanService;
    let items = SystemDiagnosticsService.run_all(&pps);
    assert!(items.len() >= 7);
    assert!(items.iter().any(|i| i.id == "game_mode"));
    assert!(items.iter().any(|i| i.id == "hags"));
    assert!(items.iter().any(|i| i.id == "timer_resolution"));
    assert!(items.iter().any(|i| i.id == "usb_pcie_pm"));
}

#[test]
fn test_system_diagnostics_actions_and_unknown_action_safety() {
    let pps = PowerPlanService;
    let items_enabled = SystemDiagnosticsService.run_all_with_timer_flag(&pps, true);
    let items_disabled = SystemDiagnosticsService.run_all_with_timer_flag(&pps, false);

    for id in [
        "game_mode",
        "hags",
        "vbs_hvci",
        "mpo",
        "game_dvr",
        "power_plan",
        "timer_resolution",
    ] {
        let item = items_enabled.iter().find(|i| i.id == id).unwrap();
        assert!(!item.actions.is_empty(), "expected action button for {}", id);
    }

    let t_on = items_enabled
        .iter()
        .find(|i| i.id == "timer_resolution")
        .unwrap();
    let t_off = items_disabled
        .iter()
        .find(|i| i.id == "timer_resolution")
        .unwrap();
    assert!(!t_on.actions[0].enable);
    assert!(t_off.actions[0].enable);

    let usb_item = items_enabled.iter().find(|i| i.id == "usb_pcie_pm").unwrap();
    assert!(usb_item
        .actions
        .iter()
        .any(|a| a.action_id == "usb_suspend" || a.action_id == "pcie_aspm")
        || usb_item.current_value == "Не определено");

    let bad = SystemDiagnosticsService.apply_action("unknown_id", false, &pps);
    assert!(!bad.ok);
}

#[test]
fn test_torrent_control_utorrent_mock_server() {
    use gamefocus_core::services::torrent::{normalize_utorrent_base, parse_utorrent_token};

    assert_eq!(
        normalize_utorrent_base("http://127.0.0.1:8080/gui/"),
        "http://127.0.0.1:8080"
    );
    assert_eq!(
        parse_utorrent_token("<html><body><div id='token' style='display:none;'>TOK123</div></body></html>")
            .as_deref(),
        Some("TOK123")
    );

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let dl_rate = Arc::new(Mutex::new(0i64));
    let paused = Arc::new(Mutex::new(false));
    let dl_srv = Arc::clone(&dl_rate);
    let paused_srv = Arc::clone(&paused);

    thread::spawn(move || {
        for stream in listener.incoming().take(12) {
            let Ok(mut s) = stream else { break };
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let first_line = req.lines().next().unwrap_or("");

            let (extra_hdr, body) = if first_line.contains("/gui/token.html") {
                (
                    "Set-Cookie: GUID=abc123; path=/\r\n",
                    "<html><div id='token'>TOK99</div></html>".to_string(),
                )
            } else if first_line.contains("action=getsettings") {
                let cur = *dl_srv.lock().unwrap();
                (
                    "",
                    format!(
                        r#"{{"build":46096,"settings":[["max_dl_rate",0,"{}"],["max_ul_rate",0,"0"]]}}"#,
                        cur
                    ),
                )
            } else if first_line.contains("action=setsetting") {
                if let Some(after) = first_line.split("s=max_dl_rate&v=").nth(1) {
                    if let Some(val_str) = after.split('&').next() {
                        if let Ok(v) = val_str.parse::<i64>() {
                            *dl_srv.lock().unwrap() = v;
                        }
                    }
                }
                ("", r#"{"build":46096}"#.to_string())
            } else if first_line.contains("list=1") {
                ("", r#"{"torrents":[["HASH1",137,"Sample"]]}"#.to_string())
            } else if first_line.contains("action=pause&hash=HASH1") {
                *paused_srv.lock().unwrap() = true;
                ("", r#"{"build":46096}"#.to_string())
            } else if first_line.contains("action=unpause&hash=HASH1") {
                *paused_srv.lock().unwrap() = false;
                ("", r#"{"build":46096}"#.to_string())
            } else {
                ("", "{}".to_string())
            };

            let resp = format!(
                "HTTP/1.1 200 OK\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                extra_hdr,
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = s.flush();
            let _ = s.shutdown(std::net::Shutdown::Write);
        }
    });

    let mut tc = TorrentControlService::default();
    let mut cfg = AppConfig::create_default();
    cfg.torrent_control_enabled = true;
    cfg.torrent_client_type = "uTorrent".into();
    cfg.torrent_web_ui_url = format!("http://127.0.0.1:{}/gui", port);
    cfg.torrent_username = "admin".into();
    cfg.network_throttle_limit_kbps = 256;

    let (ok, msg) = tc.test_connection(&cfg);
    assert!(ok, "{}", msg);
    assert!(msg.contains("46096"));

    // AltSpeed mode
    cfg.torrent_action_mode = "AltSpeed".into();
    assert!(tc.engage(&cfg));
    assert_eq!(*dl_rate.lock().unwrap(), 256);
    tc.restore(&cfg);
    assert_eq!(*dl_rate.lock().unwrap(), 0);

    // PauseAll mode
    cfg.torrent_action_mode = "PauseAll".into();
    assert!(tc.engage(&cfg));
    assert!(*paused.lock().unwrap());
    tc.restore(&cfg);
    assert!(!*paused.lock().unwrap());
}

#[test]
fn test_utf8_cyrillic_process_name_and_qos_targets_no_panic() {
    assert_eq!(AppRule::normalize_process_name(Some("игра1.exe")), "игра1");
    assert_eq!(AppRule::normalize_process_name(Some("игра1")), "игра1");
    assert_eq!(AppRule::normalize_process_name(Some("я.exe")), "я");
    assert_eq!(AppRule::normalize_process_name(Some("тест")), "тест");
    assert_eq!(AppRule::normalize_process_name(Some("файл")), "файл");
    assert_eq!(AppRule::normalize_process_name(Some("🚀.exe")), "🚀");
    assert_eq!(
        AppRule::normalize_process_name(Some(r"C:\Games\Тест\игра1.EXE")),
        "игра1"
    );

    let targets = NetworkQoSService::normalize_exe_targets(
        &[
            "игра1".into(),
            "игра1.exe".into(),
            "тест".into(),
            "bad';Calc.exe".into(),
            "evil\n.exe".into(),
            "sub/dir.exe".into(),
            "good-app.exe".into(),
        ],
        15,
    );
    assert_eq!(
        targets,
        vec![
            "игра1.exe".to_string(),
            "тест.exe".to_string(),
            "bad';Calc.exe".to_string(),
            "good-app.exe".to_string(),
        ]
    );

    use gamefocus_core::services::network_qos::policy_name_for_exe;
    let p1 = policy_name_for_exe("GameFocus_Bg_", "игра1.exe");
    let p2 = policy_name_for_exe("GameFocus_Bg_", "игра2.exe");
    let p3 = policy_name_for_exe("GameFocus_Bg_", "my-app.exe");
    let p4 = policy_name_for_exe("GameFocus_Bg_", "myapp.exe");
    assert_ne!(p1, p2);
    assert_ne!(p3, p4);
}

#[test]
fn test_vram_freeze_stays_suspended_without_oscillation() {
    use gamefocus_core::services::gpu_monitor::ProcessGpuUsage;

    let mock = Arc::new(MockProcessController::new());
    {
        let mut procs = mock.processes.lock().unwrap();
        procs.push(RunningProcessSnapshot {
            pid: 100,
            process_name: "game".into(),
            executable_path: Some(r"C:\Games\Test\game.exe".into()),
            session_id: 1,
            has_visible_window: true,
            ..Default::default()
        });
        procs.push(RunningProcessSnapshot {
            pid: 201,
            process_name: "heavyvram".into(),
            executable_path: Some(r"C:\Apps\heavyvram.exe".into()),
            session_id: 1,
            start_time_utc: Some(Utc::now()),
            has_visible_window: false,
            ..Default::default()
        });
        procs.push(RunningProcessSnapshot {
            pid: 202,
            process_name: "gpurenderer".into(),
            executable_path: Some(r"C:\Apps\gpurenderer.exe".into()),
            session_id: 1,
            has_visible_window: false,
            ..Default::default()
        });
    }

    let mut cfg = AppConfig::create_default();
    cfg.freeze_high_vram_background_in_game = true;
    cfg.vram_freeze_threshold_mb = 150;
    cfg.manual_games.push(GameEntry {
        id: "manual:vram".into(),
        name: "Test Game".into(),
        source: GameSource::Manual,
        install_directory: Some(r"C:\Games\Test".into()),
        executable_names: vec!["game".into()],
        executable_path: Some(r"C:\Games\Test\game.exe".into()),
        is_manual: true,
        is_enabled: true,
    });

    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg,
        Vec::new(),
        None,
        MonitorDependencies::default(),
    );

    let mut gpu_map = HashMap::new();
    gpu_map.insert(
        201,
        ProcessGpuUsage {
            vram_mb: 220.0,
            gpu_percent: 1.0,
        },
    );
    gpu_map.insert(
        202,
        ProcessGpuUsage {
            vram_mb: 60.0,
            gpu_percent: 12.0,
        },
    );
    monitor.inject_gpu_usage_for_test(gpu_map);

    // Tick 1: both freeze
    let snap1 = monitor.run_single_tick();
    assert!(snap1.is_game_mode_active);
    assert!(mock.suspended.lock().unwrap().contains(&201));
    assert!(mock.suspended.lock().unwrap().contains(&202));
    assert!(mock.restored.lock().unwrap().is_empty());

    // Simulate gpu_percent dropping to 0.0 once suspended
    let mut gpu_map_after = HashMap::new();
    gpu_map_after.insert(
        201,
        ProcessGpuUsage {
            vram_mb: 220.0,
            gpu_percent: 0.0,
        },
    );
    gpu_map_after.insert(
        202,
        ProcessGpuUsage {
            vram_mb: 60.0,
            gpu_percent: 0.0,
        },
    );
    monitor.inject_gpu_usage_for_test(gpu_map_after);

    // Tick 2 & Tick 3: both must remain suspended with zero unfreeze/re-freeze oscillation
    let snap2 = monitor.run_single_tick();
    let snap3 = monitor.run_single_tick();
    assert_eq!(snap2.gpu_vram_frozen_count, 2);
    assert_eq!(snap3.gpu_vram_frozen_count, 2);
    assert!(mock.suspended.lock().unwrap().contains(&201));
    assert!(mock.suspended.lock().unwrap().contains(&202));
    assert!(mock.restored.lock().unwrap().is_empty());

    // Alt+Tab unfreezes
    let resumed = monitor.handle_foreground_change(201);
    assert_eq!(resumed, 1);
    assert!(mock.fast_resumed.lock().unwrap().contains(&201));
}

#[test]
fn test_console_output_decoder_utf16_and_oem_and_defender_xml() {
    use gamefocus_core::native::win32::decode_console_output;
    use gamefocus_core::services::defender::is_task_xml_enabled;

    let xml_str = r#"<?xml version="1.0" encoding="UTF-16"?><Task><Command>C:\Тест\GameFocus.exe</Command></Task>"#;
    let mut utf16_bom = vec![0xFFu8, 0xFEu8];
    for u in xml_str.encode_utf16() {
        utf16_bom.extend_from_slice(&u.to_le_bytes());
    }
    let decoded_utf16 = decode_console_output(&utf16_bom);
    assert!(decoded_utf16.contains(r"C:\Тест\GameFocus.exe"));

    assert_eq!(decode_console_output("Привет".as_bytes()), "Привет");

    let enabled_xml = r#"<Task><Triggers><TimeTrigger><Enabled>true</Enabled></TimeTrigger></Triggers><Settings><Enabled>true</Enabled></Settings></Task>"#;
    let implicit_enabled_xml = r#"<Task><Settings><Hidden>false</Hidden></Settings></Task>"#;
    let disabled_xml = r#"<Task><Triggers><TimeTrigger><Enabled>true</Enabled></TimeTrigger></Triggers><Settings><Enabled>false</Enabled></Settings></Task>"#;
    assert!(is_task_xml_enabled(enabled_xml));
    assert!(is_task_xml_enabled(implicit_enabled_xml));
    assert!(!is_task_xml_enabled(disabled_xml));
    assert!(!is_task_xml_enabled("<Task></Task>"));
}

#[test]
fn test_wallpaper_cli_validation_rejects_ui32_and_untrusted_paths() {
    use gamefocus_core::services::wallpaper_display::{
        is_allowed_wallpaper_exe_path, validate_wallpaper_cli_exe, WallpaperAppKind,
    };

    let running_ui32_only = vec![RunningProcessSnapshot {
        pid: 300,
        process_name: "ui32".into(),
        executable_path: Some(r"C:\NonExistentDir\bin\ui32.exe".into()),
        ..Default::default()
    }];
    let targets = find_wallpaper_cli_targets(&running_ui32_only);
    assert!(targets.wallpaper_engine_exe.is_none());

    assert!(is_allowed_wallpaper_exe_path(
        r"D:\Steam\wallpaper_engine\wallpaper64.exe",
        WallpaperAppKind::WallpaperEngine
    ));
    assert!(!is_allowed_wallpaper_exe_path(
        r"C:\Windows\System32\cmd.exe",
        WallpaperAppKind::WallpaperEngine
    ));
    assert!(!is_allowed_wallpaper_exe_path(
        r"\\evil-server\share\wallpaper64.exe",
        WallpaperAppKind::WallpaperEngine
    ));
    assert!(!is_allowed_wallpaper_exe_path(
        r"D:\Steam\..\wallpaper64.exe",
        WallpaperAppKind::WallpaperEngine
    ));
    assert!(validate_wallpaper_cli_exe(
        r"C:\Windows\System32\cmd.exe",
        WallpaperAppKind::Lively
    )
    .is_none());
}

#[test]
fn test_run_hidden_command_large_stdout_no_deadlock() {
    use gamefocus_core::native::win32::{run_hidden_command, system32_executable};
    let ps = system32_executable(r"WindowsPowerShell\v1.0\powershell.exe");
    let (ok, out) = run_hidden_command(
        &ps,
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Write-Output ('A' * 20000)",
        ],
        5000,
    );
    assert!(ok);
    assert!(out.trim().len() >= 20000);
}

#[test]
fn test_config_dpapi_password_and_export_redaction() {
    let dir = temp_test_dir("dpapi_cfg");
    let svc = ConfigService::new(Some(dir.clone()));

    let local_id = r"gamebar:C:\Users\TestUser\Games\Game.exe";
    let mut cfg = AppConfig {
        torrent_web_ui_url: "https://games.example/api?key=SYNTHETIC_QUERY_MARKER".into(),
        torrent_username: "SyntheticTestUser".into(),
        torrent_password: "super_secret_password".into(),
        torrent_control_enabled: true,
        manual_games: vec![GameEntry {
            id: "manual:sample".into(),
            name: "Sample Game".into(),
            executable_path: Some(r"C:\Users\TestUser\Games\Game.exe".into()),
            install_directory: Some(r"C:\Users\TestUser\Games".into()),
            is_manual: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    cfg.enabled_discovered_game_ids.insert(local_id.into());
    cfg.game_profiles.insert(local_id.into(), GameProfileMode::Competitive);
    cfg.game_profile_overrides.insert(local_id.into(), GameProfileOverride {
        mode: GameProfileMode::Competitive,
        boost_game_priority: Some(true),
        ..Default::default()
    });
    cfg.per_game_rules.insert(local_id.into(), vec![AppRule::new("sample", ThrottleAction::Idle, "")]);
    cfg.game_profiles.insert("manual:sample".into(), GameProfileMode::Relaxed);
    svc.save(&cfg).expect("save should succeed");

    let raw_json = fs::read_to_string(dir.join("config.json")).unwrap();
    assert!(!raw_json.contains("super_secret_password"));
    assert!(raw_json.contains("dpapi:"));

    let loaded = svc.load();
    assert_eq!(loaded.torrent_password, "super_secret_password");

    let export_path = dir.join("exported.json");
    svc.export_to(&export_path, &loaded).expect("export should succeed");
    let exported_json = fs::read_to_string(&export_path).unwrap();
    assert!(!exported_json.contains("super_secret_password"));
    assert!(!exported_json.contains("dpapi:"));
    assert!(!exported_json.contains("SyntheticTestUser"));
    assert!(!exported_json.contains("SYNTHETIC_QUERY_MARKER"));
    assert!(!exported_json.contains("TestUser"));
    assert!(!exported_json.contains("gamebar:"));
    let exported: AppConfig = serde_json::from_str(&exported_json).unwrap();
    assert_eq!(exported.torrent_web_ui_url, AppConfig::default().torrent_web_ui_url);
    assert!(!exported.torrent_control_enabled);
    assert_eq!(exported.manual_games[0].executable_names, ["game"]);
    assert!(exported.manual_games[0].executable_path.is_none());
    assert_eq!(exported.game_profiles.len(), 1);
    assert!(exported.game_profile_overrides.is_empty());
    assert!(exported.per_game_rules.is_empty());
    assert!(exported.enabled_discovered_game_ids.is_empty());
    assert_eq!(svc.load().torrent_web_ui_url, cfg.torrent_web_ui_url);

    let profiles_path = dir.join("profiles.json");
    svc.export_profiles_to(&profiles_path, &loaded).unwrap();
    let profiles = ConfigService::read_profiles_import(&profiles_path, &AppConfig::default()).unwrap();
    assert_eq!(profiles.game_profiles.len(), 1);
    assert!(profiles.game_profiles.contains_key("manual:sample"));
    assert!(profiles.per_game_rules.is_empty());
    assert!(profiles.game_profile_overrides.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_discord_subpath_non_game_filter_and_disabled_game_no_fallback() {
    let raw = br#"[
        {"id":"1","name":"Wallpaper Engine","executables":[{"os":"win32","name":"wallpaper_engine/wallpaper64.exe"}]},
        {"id":"2","name":"Generic Java","executables":[{"os":"win32","name":"java.exe"}]},
        {"id":"3","name":"Block Game","executables":[{"os":"win32","name":"blockgame/java.exe"}]},
        {"id":"4","name":"Cool Game","executables":[{"os":"win32","name":"coolgame/game.exe"}]}
    ]"#;
    let parsed = parse_raw_discord_json(raw).expect("parse should succeed");
    let db = DiscordGameDatabase::from_cache(parsed);
    assert!(db.match_process("wallpaper64", Some(r"C:\Apps\wallpaper_engine\wallpaper64.exe")).is_none());
    assert!(db.match_process("java", None).is_none());
    assert!(db.match_process("java", Some(r"C:\Games\blockgame\java.exe")).is_some());
    assert!(db.match_process("game", Some(r"C:\Games\coolgame\game.exe")).is_some());

    // Disabled user game must NOT fall back to Discord DB or auto_activate_on_d3d_fullscreen.
    let mock = Arc::new(MockProcessController::new());
    let cfg = AppConfig {
        use_discord_game_database: true,
        auto_activate_on_d3d_fullscreen: true,
        require_visible_game_window: false,
        ..Default::default()
    };
    let disabled_game = GameEntry {
        id: "cool-disabled".into(),
        name: "Cool Game".into(),
        executable_names: vec!["game".into()],
        executable_path: Some(r"C:\Games\coolgame\game.exe".into()),
        install_directory: Some(r"C:\Games\coolgame".into()),
        source: GameSource::Manual,
        is_enabled: false,
        ..Default::default()
    };
    *mock.processes.lock().unwrap() = vec![RunningProcessSnapshot {
        pid: 4100,
        process_name: "game".into(),
        executable_path: Some(r"C:\Games\coolgame\game.exe".into()),
        session_id: 1,
        start_time_utc: Some(Utc::now()),
        cpu_total_time_ms: 100.0,
        working_set_mb: 1200.0,
        has_visible_window: true,
        disk_io_bytes: 0,
        parent_pid: 0,
        page_fault_count: 0,
        is_playing_audio: true,
    }];
    *mock.fg_pid.lock().unwrap() = Some(4100);
    *mock.fg_window.lock().unwrap() = Some(ForegroundWindowInfo {
        pid: 4100,
        is_fullscreen: true,
        is_d3d_fullscreen: true,
        process_name: "game".into(),
        executable_path: Some(r"C:\Games\coolgame\game.exe".into()),
    });

    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg,
        vec![disabled_game],
        None,
        MonitorDependencies {
            discord_database: Some(Arc::new(db)),
            ..Default::default()
        },
    );
    let snap = monitor.run_single_tick();
    assert!(!snap.is_game_mode_active);
    assert!(snap.active_games.is_empty());
}

#[test]
fn test_extract_xml_attr_values_unicode_no_panic_and_unescape() {
    use gamefocus_core::services::discovery::{extract_xml_attr_values, unescape_xml_entities};

    let xml = r#"<Package><Applications><Application Id="App" Executable="İTest&amp;Game.exe" /></Applications></Package>"#;
    let vals = extract_xml_attr_values(xml, "Application", "Executable");
    assert_eq!(vals, vec![r#"İTest&Game.exe"#]);
    assert_eq!(unescape_xml_entities("A&amp;B&lt;C&gt;&quot;&apos;"), "A&B<C>\"'");
}

#[test]
fn test_pid_reuse_and_probalance_hidden_game_boost_preserved() {
    let mock = Arc::new(MockProcessController::new());
    let now = Arc::new(Mutex::new(Utc::now()));
    let clock_ref = now.clone();
    let clock_fn: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> =
        Arc::new(move || *clock_ref.lock().unwrap());

    let cfg = AppConfig {
        restore_delay_seconds: 0,
        pro_balance_enabled: true,
        pro_balance_cpu_threshold_percent: 20,
        pro_balance_trigger_seconds: 1,
        require_visible_game_window: true,
        ..Default::default()
    };

    let hidden_game = GameEntry {
        id: "hidden-game".into(),
        name: "Hidden Game".into(),
        executable_names: vec!["hgame".into()],
        executable_path: Some(r"D:\Games\hgame.exe".into()),
        install_directory: Some(r"D:\Games".into()),
        source: GameSource::Manual,
        is_enabled: true,
        ..Default::default()
    };

    let t0 = *now.lock().unwrap();
    // 1. Game visible -> enters game mode and throttles pid 5100 (start_time = t0).
    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 5000,
            process_name: "hgame".into(),
            executable_path: Some(r"D:\Games\hgame.exe".into()),
            session_id: 1,
            start_time_utc: Some(t0),
            cpu_total_time_ms: 100.0,
            working_set_mb: 1000.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 5100,
            process_name: "worker".into(),
            executable_path: Some(r"C:\Apps\worker.exe".into()),
            session_id: 1,
            start_time_utc: Some(t0),
            cpu_total_time_ms: 50.0,
            working_set_mb: 200.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
    ];

    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg,
        vec![hidden_game],
        Some(clock_fn),
        MonitorDependencies::default(),
    );

    let snap1 = monitor.run_single_tick();
    assert!(snap1.is_game_mode_active);
    assert!(mock.throttled.lock().unwrap().contains_key(&5100));

    // 2. PID 5100 reused by a different process with new start_time_utc -> must NOT restore old handle.
    *now.lock().unwrap() += chrono::Duration::seconds(2);
    let t1 = *now.lock().unwrap();
    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 5000,
            process_name: "hgame".into(),
            executable_path: Some(r"D:\Games\hgame.exe".into()),
            session_id: 1,
            start_time_utc: Some(t0),
            cpu_total_time_ms: 5000.0,
            working_set_mb: 1000.0,
            has_visible_window: false, // hidden game!
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
        RunningProcessSnapshot {
            pid: 5100,
            process_name: "new_owner".into(),
            executable_path: Some(r"C:\Apps\new_owner.exe".into()),
            session_id: 1,
            start_time_utc: Some(t1),
            cpu_total_time_ms: 900.0,
            working_set_mb: 200.0,
            has_visible_window: false,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
    ];
    let snap2 = monitor.run_single_tick();
    assert!(!snap2.is_game_mode_active);
    assert!(!mock.restored.lock().unwrap().contains(&5100));

    // 3. Keep game hidden with high CPU delta so ProBalance would fire if hidden games were not excluded.
    *now.lock().unwrap() += chrono::Duration::seconds(2);
    mock.processes.lock().unwrap()[0].cpu_total_time_ms = 10000.0;
    let _ = monitor.run_single_tick();
    assert!(!mock.throttled.lock().unwrap().contains_key(&5000));
}

#[test]
fn test_stutter_guard_never_suspends_session0_and_protects_game_dir() {
    let mock = Arc::new(MockProcessController::new());
    let etw_state = Arc::new(Mutex::new(MockEtwState {
        active: false,
        start_calls: 0,
        stop_calls: 0,
        tracked_game_pids: Vec::new(),
        next_delta: EtwTickDelta::default(),
    }));
    let etw = Box::new(MockEtwTelemetryBackend {
        state: etw_state.clone(),
    });
    let now = Arc::new(Mutex::new(Utc::now()));
    let clock_ref = now.clone();
    let clock_fn: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> =
        Arc::new(move || *clock_ref.lock().unwrap());

    let cfg = AppConfig {
        default_action: ThrottleAction::Ignore,
        stutter_blame_enabled: true,
        stutter_blame_auto_throttle: true,
        stutter_blame_auto_threshold: 2,
        stutter_blame_auto_action: ThrottleAction::Suspend,
        throttle_session0_background_in_game: true,
        ..Default::default()
    };

    let game = GameEntry {
        id: "sg-game".into(),
        name: "SG Game".into(),
        executable_names: vec!["sggame".into()],
        executable_path: Some(r"D:\Games\SG\sggame.exe".into()),
        install_directory: Some(r"D:\Games\SG".into()),
        source: GameSource::Manual,
        is_enabled: true,
        ..Default::default()
    };

    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 6000,
            process_name: "sggame".into(),
            executable_path: Some(r"D:\Games\SG\sggame.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 100.0,
            working_set_mb: 1500.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        // Session 0 culprit -> must be clamped from Suspend to Idle.
        RunningProcessSnapshot {
            pid: 6001,
            process_name: "bg_service".into(),
            executable_path: Some(r"C:\Apps\bg_service.exe".into()),
            session_id: 0,
            start_time_utc: None,
            cpu_total_time_ms: 100.0,
            working_set_mb: 300.0,
            has_visible_window: false,
            disk_io_bytes: 10_000_000,
            parent_pid: 0,
            page_fault_count: 5000,
            is_playing_audio: false,
        },
        // Helper inside game install_directory -> must NOT be throttled by Stutter Guard.
        RunningProcessSnapshot {
            pid: 6002,
            process_name: "anticheat_helper".into(),
            executable_path: Some(r"D:\Games\SG\anticheat_helper.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 100.0,
            working_set_mb: 100.0,
            has_visible_window: false,
            disk_io_bytes: 10_000_000,
            parent_pid: 0,
            page_fault_count: 5000,
            is_playing_audio: false,
        },
    ];

    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg,
        vec![game],
        Some(clock_fn),
        MonitorDependencies {
            etw_telemetry: Some(etw),
            ..Default::default()
        },
    );

    // Baseline tick 1
    let _ = monitor.run_single_tick();

    // Two stutter ticks so hit_count >= 2 triggers Stutter Guard auto-escalation.
    for step in 1..=2 {
        *now.lock().unwrap() += chrono::Duration::seconds(2);
        {
            let mut procs = mock.processes.lock().unwrap();
            procs[1].cpu_total_time_ms = 100.0 + (step as f64) * 800.0;
            procs[1].disk_io_bytes = 10_000_000 + step * 40_000_000;
            procs[1].page_fault_count = 5000 + (step as u32) * 15_000;
            procs[2].cpu_total_time_ms = 100.0 + (step as f64) * 800.0;
            procs[2].disk_io_bytes = 10_000_000 + step * 40_000_000;
            procs[2].page_fault_count = 5000 + (step as u32) * 15_000;
        }
        etw_state.lock().unwrap().next_delta = EtwTickDelta {
            stutter_spikes_ms: vec![75.0],
            ..Default::default()
        };
        let _ = monitor.run_single_tick();
    }

    assert_eq!(
        mock.throttled.lock().unwrap().get(&6001),
        Some(&ThrottleAction::Idle)
    );
    assert!(!mock.suspended.lock().unwrap().contains(&6001));
    assert!(!mock.throttled.lock().unwrap().contains_key(&6002));
}

#[test]
fn test_foreground_change_respects_unthrottle_flag_and_failed_resume() {
    let mock = Arc::new(MockProcessController::new());
    let mut cfg = AppConfig {
        unthrottle_foreground_app: false,
        work_to_game_freeze_enabled: true,
        ..Default::default()
    };

    let game = GameEntry {
        id: "fg-game".into(),
        name: "FG Game".into(),
        executable_names: vec!["fggame".into()],
        executable_path: Some(r"D:\Games\fggame.exe".into()),
        install_directory: Some(r"D:\Games".into()),
        source: GameSource::Manual,
        is_enabled: true,
        ..Default::default()
    };

    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 7000,
            process_name: "fggame".into(),
            executable_path: Some(r"D:\Games\fggame.exe".into()),
            session_id: 1,
            start_time_utc: None,
            cpu_total_time_ms: 100.0,
            working_set_mb: 1200.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: true,
        },
        RunningProcessSnapshot {
            pid: 7001,
            process_name: "code".into(),
            executable_path: Some(r"C:\Apps\Code.exe".into()),
            session_id: 1,
            start_time_utc: Some(Utc::now()),
            cpu_total_time_ms: 50.0,
            working_set_mb: 400.0,
            has_visible_window: true,
            disk_io_bytes: 0,
            parent_pid: 0,
            page_fault_count: 0,
            is_playing_audio: false,
        },
    ];
    *mock.fg_pid.lock().unwrap() = Some(7000);

    let monitor = GameMonitorService::new(
        mock.clone(),
        cfg.clone(),
        vec![game],
        None,
        MonitorDependencies::default(),
    );
    let _ = monitor.run_single_tick();
    assert!(mock.suspended.lock().unwrap().contains(&7001));

    // When unthrottle_foreground_app = false, Alt-Tab to 7001 must NOT resume it.
    monitor.handle_foreground_change(7001);
    assert!(mock.fast_resumed.lock().unwrap().is_empty());
    assert!(mock.suspended.lock().unwrap().contains(&7001));

    // Enable unthrottle_foreground_app, but simulate resume_process_fast failing once.
    cfg.unthrottle_foreground_app = true;
    monitor.update_config(cfg);
    mock.fail_resume.lock().unwrap().insert(7001);
    monitor.handle_foreground_change(7001);
    assert!(mock.suspended.lock().unwrap().contains(&7001));

    // Now allow resume to succeed -> 7001 is resumed and removed from suspended set.
    mock.fail_resume.lock().unwrap().remove(&7001);
    monitor.handle_foreground_change(7001);
    assert!(!mock.suspended.lock().unwrap().contains(&7001));
    assert_eq!(mock.fast_resumed.lock().unwrap().as_slice(), &[7001]);
}

#[test]
fn test_updater_safe_release_url_and_semver_prerelease() {
    use gamefocus_core::services::updater::{compare_semver, is_safe_release_url};
    use std::cmp::Ordering;

    assert!(is_safe_release_url(
        "https://github.com/kabrik-gg/GameFocus/releases/tag/v1.0.1"
    ));
    assert!(!is_safe_release_url(
        "https://github.com/kabrik-gg/GameFocus/releases/../issues"
    ));
    assert!(!is_safe_release_url(
        "https://github.com/kabrik-gg/GameFocus/releases/latest with space"
    ));
    assert!(!is_safe_release_url(
        "https://github.com/kabrik-gg/GameFocus/blob/main/README.md"
    ));
    assert!(!is_safe_release_url(
        "https://evil.example/kabrik-gg/GameFocus/releases/v1.0.1"
    ));

    assert_eq!(compare_semver("1.0.0-beta.1", "1.0.0"), Ordering::Less);
    assert_eq!(
        compare_semver("1.0.0-alpha.2", "1.0.0-beta.1"),
        Ordering::Less
    );
    assert_eq!(compare_semver("1.0.0", "1.0.0-rc.1"), Ordering::Greater);
    assert_eq!(compare_semver("v1.0.0+build1", "1.0.0"), Ordering::Equal);
}

#[test]
fn test_config_import_rejects_empty_and_unrelated_json_and_disjoint_sets() {
    let dir = temp_test_dir("cfg_import_guard");
    let svc = ConfigService::new(Some(dir.clone()));
    let cur = AppConfig::create_default();

    let empty_cfg = dir.join("empty.json");
    fs::write(&empty_cfg, "{}").unwrap();
    assert!(svc.import_from(&empty_cfg).is_err());

    let recovery_json = dir.join("recovery.json");
    fs::write(&recovery_json, r#"{"ModifiedProcesses":[]}"#).unwrap();
    assert!(svc.import_from(&recovery_json).is_err());

    assert!(svc.import_profiles_from(&empty_cfg, &cur).is_err());
    let wrong_ver = dir.join("wrong_prof.json");
    fs::write(&wrong_ver, r#"{"FormatVersion":2,"Rules":[]}"#).unwrap();
    assert!(svc.import_profiles_from(&wrong_ver, &cur).is_err());

    let mut cfg = AppConfig {
        ..Default::default()
    };
    cfg.enabled_discovered_game_ids.insert("Steam:123".into());
    cfg.disabled_discovered_game_ids.insert("steam:123".into());
    cfg.disabled_discovered_game_ids.insert("steam:999".into());
    ConfigService::normalize(&mut cfg);
    assert!(cfg.enabled_discovered_game_ids.contains("Steam:123"));
    assert!(!cfg.disabled_discovered_game_ids.contains("steam:123"));
    assert!(cfg.disabled_discovered_game_ids.contains("steam:999"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_utorrent_batch_hashes_and_missing_rates_no_wipe() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let pause_requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let pause_requests_srv = Arc::clone(&pause_requests);

    thread::spawn(move || {
        // Expect: token.html + list=1 + 2 pause chunks (30 hashes -> 25 + 5) + token.html + getsettings (missing rates)
        for stream in listener.incoming().take(10) {
            let Ok(mut s) = stream else { break };
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let first_line = req.lines().next().unwrap_or("");
            let body = if first_line.contains("/gui/token.html") {
                "<html><div id='token'>TOK123</div></html>".to_string()
            } else if first_line.contains("list=1") {
                let mut rows = Vec::new();
                for i in 0..30 {
                    rows.push(format!(r#"["HASH{:02}",1,"Torrent {}"]"#, i, i));
                }
                format!(r#"{{"torrents":[{}]}}"#, rows.join(","))
            } else if first_line.contains("action=pause") {
                pause_requests_srv.lock().unwrap().push(first_line.to_string());
                r#"{"build":46090}"#.to_string()
            } else if first_line.contains("action=getsettings") {
                r#"{"settings":[["other_key",0,123]]}"#.to_string()
            } else {
                r#"{"build":46090}"#.to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = s.flush();
        }
    });

    let mut tc = gamefocus_core::services::torrent::TorrentControlService::default();
    let mut cfg = AppConfig {
        torrent_control_enabled: true,
        torrent_client_type: "uTorrent".into(),
        torrent_web_ui_url: format!("http://127.0.0.1:{}", port),
        torrent_action_mode: "PauseAll".into(),
        ..Default::default()
    };

    assert!(tc.engage(&cfg));
    let batches = pause_requests.lock().unwrap().clone();
    assert_eq!(batches.len(), 2);

    // Missing max_dl_rate / max_ul_rate in getsettings must NOT fall back to (0, 0)
    let mut tc2 = gamefocus_core::services::torrent::TorrentControlService::default();
    cfg.torrent_action_mode = "AltSpeed".into();
    assert!(!tc2.engage(&cfg));
    assert!(!tc2.is_controlled());
}

#[test]
fn test_grace_period_preserves_per_game_rules_and_probalance_whitelist_restore() {
    let mock = Arc::new(MockProcessController::new());
    let now = Arc::new(Mutex::new(Utc::now()));
    let clock_ref = Arc::clone(&now);
    let clock_fn: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> =
        Arc::new(move || *clock_ref.lock().unwrap());

    let mut per_game_rules = HashMap::new();
    per_game_rules.insert(
        "grace-game".to_string(),
        vec![AppRule::new("kept_app", ThrottleAction::Ignore, "Per-game whitelist")],
    );

    let cfg = AppConfig {
        default_action: ThrottleAction::BelowNormal,
        restore_delay_seconds: 5,
        pro_balance_enabled: true,
        pro_balance_cpu_threshold_percent: 20,
        pro_balance_trigger_seconds: 1,
        per_game_rules,
        ..Default::default()
    };

    let game = GameEntry {
        id: "grace-game".into(),
        name: "Grace Game".into(),
        executable_names: vec!["gracegame".into()],
        executable_path: Some(r"D:\Games\gracegame.exe".into()),
        install_directory: Some(r"D:\Games".into()),
        source: GameSource::Manual,
        is_enabled: true,
        ..Default::default()
    };

    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 9100,
            process_name: "gracegame".into(),
            executable_path: Some(r"D:\Games\gracegame.exe".into()),
            session_id: 1,
            has_visible_window: true,
            ..Default::default()
        },
        RunningProcessSnapshot {
            pid: 9101,
            process_name: "kept_app".into(),
            executable_path: Some(r"C:\Apps\kept_app.exe".into()),
            session_id: 1,
            ..Default::default()
        },
        RunningProcessSnapshot {
            pid: 9102,
            process_name: "bg_worker".into(),
            executable_path: Some(r"C:\Apps\bg_worker.exe".into()),
            session_id: 1,
            cpu_total_time_ms: 100.0,
            ..Default::default()
        },
    ];

    let monitor = GameMonitorService::new(
        Arc::clone(&mock) as Arc<dyn ProcessController>,
        cfg.clone(),
        vec![game],
        Some(clock_fn),
        MonitorDependencies::default(),
    );

    let s1 = monitor.run_single_tick();
    assert!(s1.is_game_mode_active);
    assert!(!mock.throttled.lock().unwrap().contains_key(&9101));
    assert!(mock.throttled.lock().unwrap().contains_key(&9102));

    // Close game -> enters 5s grace period; kept_app must STILL be protected by per-game rule!
    mock.processes.lock().unwrap().retain(|p| p.pid != 9100);
    *now.lock().unwrap() += chrono::Duration::seconds(1);
    let s2 = monitor.run_single_tick();
    assert!(s2.restore_countdown_seconds.is_some());
    assert!(!mock.throttled.lock().unwrap().contains_key(&9101));
    assert!(mock.throttled.lock().unwrap().contains_key(&9102));

    // Expire grace period -> exits game mode cleanly.
    *now.lock().unwrap() += chrono::Duration::seconds(6);
    let s3 = monitor.run_single_tick();
    assert!(!s3.is_game_mode_active);

    // Outside game mode: ProBalance throttles bg_worker (9102) on high CPU, then restores when whitelisted.
    *now.lock().unwrap() += chrono::Duration::seconds(2);
    mock.processes.lock().unwrap()[1].cpu_total_time_ms = 5000.0;
    let _ = monitor.run_single_tick();
    *now.lock().unwrap() += chrono::Duration::seconds(2);
    mock.processes.lock().unwrap()[1].cpu_total_time_ms = 10000.0;
    let _ = monitor.run_single_tick();
    assert!(mock.throttled.lock().unwrap().contains_key(&9102));

    let mut cfg_wl = cfg;
    cfg_wl
        .rules
        .push(AppRule::new("bg_worker", ThrottleAction::Ignore, "Whitelist"));
    monitor.update_config(cfg_wl);
    let _ = monitor.run_single_tick();
    assert!(!mock.throttled.lock().unwrap().contains_key(&9102));
}

#[test]
fn test_work_freeze_respects_explicit_non_ignore_rule_and_path_slashes() {
    assert!(RulesEngine::is_path_inside_directory(
        r"D:\Games\Cool/bin\helper.exe",
        "D:/Games/Cool/"
    ));

    let mock = Arc::new(MockProcessController::new());
    let cfg = AppConfig {
        default_action: ThrottleAction::Ignore,
        work_to_game_freeze_enabled: true,
        rules: vec![AppRule::new("code", ThrottleAction::BelowNormal, "Keep IDE alive")],
        ..Default::default()
    };
    let game = GameEntry {
        id: "wf-rule-game".into(),
        name: "WF Rule Game".into(),
        executable_names: vec!["wfrgame".into()],
        executable_path: Some(r"D:\Games\wfrgame.exe".into()),
        install_directory: Some(r"D:\Games".into()),
        source: GameSource::Manual,
        is_enabled: true,
        ..Default::default()
    };
    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot {
            pid: 9200,
            process_name: "wfrgame".into(),
            executable_path: Some(r"D:\Games\wfrgame.exe".into()),
            session_id: 1,
            has_visible_window: true,
            ..Default::default()
        },
        RunningProcessSnapshot {
            pid: 9201,
            process_name: "code".into(),
            executable_path: Some(r"C:\Apps\Code.exe".into()),
            session_id: 1,
            has_visible_window: true,
            ..Default::default()
        },
    ];
    *mock.fg_pid.lock().unwrap() = Some(9200);

    let monitor = GameMonitorService::new(
        Arc::clone(&mock) as Arc<dyn ProcessController>,
        cfg,
        vec![game],
        None,
        MonitorDependencies::default(),
    );
    let _ = monitor.run_single_tick();
    assert_eq!(
        mock.throttled.lock().unwrap().get(&9201).copied(),
        Some(ThrottleAction::BelowNormal)
    );
    assert!(!mock.suspended.lock().unwrap().contains(&9201));
}

#[test]
fn test_hotkey_parser_variants() {
    use gamefocus_core::services::hotkeys::try_parse_hotkey;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_SHIFT, VK_F9, VK_G, VK_OEM_PLUS,
    };

    assert_eq!(
        try_parse_hotkey("Ctrl+Alt+G"),
        Some((MOD_CONTROL | MOD_ALT, VK_G as u32))
    );
    assert_eq!(
        try_parse_hotkey("Ctrl+Alt++"),
        Some((MOD_CONTROL | MOD_ALT, VK_OEM_PLUS as u32))
    );
    assert_eq!(
        try_parse_hotkey("Ctrl+Shift+Equal"),
        Some((MOD_CONTROL | MOD_SHIFT, VK_OEM_PLUS as u32))
    );
    assert_eq!(try_parse_hotkey("F9"), Some((0, VK_F9 as u32)));
    assert_eq!(try_parse_hotkey("Unknown+G"), None);
    assert_eq!(try_parse_hotkey(""), None);
}

#[test]
fn test_failed_recovery_is_retained_and_retried_by_monitor() {
    let dir = temp_test_dir("RecoveryRetry");
    let recovery = RecoveryStateService::new(Some(dir.clone()));
    let mock = Arc::new(MockProcessController::new());
    let controller: Arc<dyn ProcessController> = mock.clone();
    let now = Arc::new(Mutex::new(Utc::now()));
    let clock = {
        let now = Arc::clone(&now);
        Arc::new(move || *now.lock().unwrap())
    };
    let pid = 9750;
    mock.fail_restore.lock().unwrap().insert(pid);
    recovery.save_state(&ActiveRecoveryState {
        processes: vec![ModifiedProcessRecoveryRecord {
            pid,
            process_name: "background".into(),
            was_suspended: true,
            original_priority_class: NORMAL_PRIORITY_CLASS,
            ..Default::default()
        }],
        original_power_plan_guid: Some("example".into()),
        ..Default::default()
    }).unwrap();
    assert_eq!(
        recovery.recover_from_crash(controller.as_ref(), None, None, None, None, None),
        0
    );
    let pending = recovery.load_state().unwrap().unwrap();
    assert!(pending.processes[0].was_suspended);
    assert_eq!(pending.original_power_plan_guid.as_deref(), Some("example"));

    let monitor = GameMonitorService::new(
        controller,
        AppConfig { monitoring_enabled: false, ..AppConfig::default() },
        Vec::new(),
        Some(clock),
        MonitorDependencies { recovery_state_service: Some(recovery.clone()), ..Default::default() },
    );
    monitor.run_single_tick();
    assert!(recovery.load_state().unwrap().unwrap().processes[0].was_suspended);
    mock.fail_restore.lock().unwrap().remove(&pid);
    *now.lock().unwrap() += chrono::Duration::seconds(6);
    monitor.run_single_tick();
    let pending = recovery.load_state().unwrap().unwrap();
    assert!(pending.processes.is_empty());
    assert_eq!(pending.original_power_plan_guid.as_deref(), Some("example"));
    assert_eq!(*mock.restored.lock().unwrap(), vec![pid]);
}

#[test]
fn test_game_exit_keeps_failed_process_restore_in_journal() {
    let dir = temp_test_dir("ExitRecovery");
    let recovery = RecoveryStateService::new(Some(dir));
    let mock = Arc::new(MockProcessController::new());
    let game = GameEntry {
        id: "steam:exit-test".into(),
        name: "Exit test".into(),
        source: GameSource::Steam,
        executable_names: vec!["exittest".into()],
        is_enabled: true,
        ..Default::default()
    };
    let cfg = AppConfig {
        restore_delay_seconds: 0,
        monitoring_enabled: true,
        boost_active_game_priority: false,
        pro_balance_enabled: false,
        rules: vec![AppRule {
            process_name: "testworker".into(),
            action: ThrottleAction::Suspend,
            ..AppRule::default()
        }],
        ..AppConfig::default()
    };
    let monitor = GameMonitorService::new(
        mock.clone(), cfg, vec![game], None,
        MonitorDependencies { recovery_state_service: Some(recovery.clone()), ..Default::default() },
    );
    let game_pid = 9760;
    let worker_pid = 9761;
    *mock.processes.lock().unwrap() = vec![
        RunningProcessSnapshot { pid: game_pid, session_id: 1, process_name: "exittest".into(), has_visible_window: true, ..Default::default() },
        RunningProcessSnapshot { pid: worker_pid, session_id: 1, process_name: "testworker".into(), ..Default::default() },
    ];
    assert!(monitor.run_single_tick().is_game_mode_active);
    assert!(mock.suspended.lock().unwrap().contains(&worker_pid));
    mock.fail_restore.lock().unwrap().insert(worker_pid);
    mock.processes.lock().unwrap().retain(|process| process.pid != game_pid);
    assert!(!monitor.run_single_tick().is_game_mode_active);
    let pending = recovery.load_state().unwrap().unwrap();
    assert!(pending.processes.iter().any(|process| process.pid == worker_pid && process.was_suspended));
    mock.fail_restore.lock().unwrap().remove(&worker_pid);
    monitor.restore_all();
    assert!(!mock.suspended.lock().unwrap().contains(&worker_pid));
    assert!(recovery.load_state().unwrap().is_none());
}

#[test]
fn test_discovered_game_toggles_apply_without_rescan() {
    let mock = Arc::new(MockProcessController::new());
    let mut cfg = AppConfig {
        monitoring_enabled: true, restore_delay_seconds: 0, ..AppConfig::default()
    };
    let game = GameEntry {
        id: "steam:toggle-test".into(), name: "Toggle test".into(), source: GameSource::Steam,
        executable_names: vec!["toggletest".into()], is_enabled: true, ..Default::default()
    };
    *mock.processes.lock().unwrap() = vec![RunningProcessSnapshot {
        pid: 9770, session_id: 1, process_name: "toggletest".into(),
        has_visible_window: true, ..Default::default()
    }];
    let monitor = GameMonitorService::new(
        mock, cfg.clone(), vec![game.clone()], None, MonitorDependencies::default(),
    );
    assert!(monitor.run_single_tick().is_game_mode_active);
    cfg.disabled_discovered_game_ids.insert(game.id.clone());
    monitor.update_config(cfg.clone());
    assert!(!monitor.run_single_tick().is_game_mode_active);
    cfg.disabled_discovered_game_ids.clear();
    monitor.update_config(cfg.clone());
    assert!(monitor.run_single_tick().is_game_mode_active);
    monitor.update_discovered_games(vec![GameEntry { is_enabled: false, ..game.clone() }]);
    assert!(!monitor.run_single_tick().is_game_mode_active);
    cfg.enabled_discovered_game_ids.insert(game.id);
    monitor.update_config(cfg);
    assert!(monitor.run_single_tick().is_game_mode_active);
}

#[test]
fn test_utorrent_partial_pause_and_failed_resume_keep_confirmed_batch() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut pause_batches = 0;
        let mut restore_batches = 0;
        for stream in listener.incoming().take(8) {
            let mut socket = stream.unwrap();
            use std::io::BufRead;
            let mut reader = std::io::BufReader::new(&mut socket);
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut header = String::new();
            loop {
                header.clear();
                if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                    break;
                }
            }
            let (status, body) = if request_line.contains("token.html") {
                (200, "<div id='token'>TOKEN</div>".into())
            } else if request_line.contains("list=1") {
                let rows = (0..30).map(|id| format!(r#"["HASH{id:02}",1]"#))
                    .collect::<Vec<_>>().join(",");
                (200, format!(r#"{{"torrents":[{rows}]}}"#))
            } else if request_line.contains("action=pause") {
                pause_batches += 1;
                (if pause_batches == 1 { 200 } else { 503 }, "{}".into())
            } else {
                assert!(request_line.contains("action=unpause"));
                assert_eq!(request_line.matches("hash=").count(), 25);
                restore_batches += 1;
                (if restore_batches == 1 { 503 } else { 200 }, "{}".into())
            };
            write!(socket, "HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let config = AppConfig {
        torrent_control_enabled: true,
        torrent_web_ui_url: address,
        torrent_client_type: "uTorrent".into(),
        torrent_action_mode: "PauseAll".into(),
        ..AppConfig::default()
    };
    let mut service = TorrentControlService::default();
    assert!(service.engage(&config));
    let snapshot = service.recovery_snapshot().unwrap();
    assert_eq!(snapshot.paused_hashes.len(), 25);
    let mut restarted = TorrentControlService::default();
    restarted.restore_from_snapshot(&snapshot, &config);
    assert_eq!(restarted.recovery_snapshot().unwrap().paused_hashes, snapshot.paused_hashes);
    assert!(restarted.restore(&config));
    assert!(restarted.recovery_snapshot().is_none());
    server.join().unwrap();
}

#[test]
fn test_wave1_pid_identity_and_suspend_minimal_state() {
    let mut child = Command::new("cmd")
        .args(["/C", "ping -n 30 127.0.0.1 >nul"])
        .spawn()
        .expect("spawn helper process");
    let pid = child.id();
    let ctrl = Win32ProcessController::new();
    let started = ctrl.query_process_start_time(pid).expect("process start time");
    let wrong_start = started - chrono::Duration::seconds(5);

    // Mismatched start time must reject throttle, boost, trim and kill.
    let denied_throttle = ctrl.apply_throttle(
        pid,
        &ThrottleOptions {
            expected_start_time_utc: Some(wrong_start),
            action: ThrottleAction::Idle,
            ..ThrottleOptions::default()
        },
        None,
        None,
        None,
        false,
    );
    assert!(!denied_throttle.success);
    assert!(!ctrl.apply_game_boost(pid, Some(wrong_start), true).success);
    assert_eq!(ctrl.trim_working_set(pid, Some(wrong_start)), 0.0);
    assert!(!ctrl.kill_process(pid, Some(wrong_start)));

    // apply_suspend must not record an unmodified priority class.
    let freeze = ctrl.apply_throttle(
        pid,
        &ThrottleOptions {
            expected_start_time_utc: Some(started),
            action: ThrottleAction::Suspend,
            ..ThrottleOptions::default()
        },
        None,
        None,
        None,
        false,
    );
    assert!(freeze.success);
    assert!(freeze.is_suspended);
    assert_eq!(freeze.original_priority_class, 0);
    assert!(ctrl.resume_process_fast(pid, started));

    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn test_wave1_anticheat_and_game_child_work_freeze_protection() {
    for name in [
        "randgrid.exe",
        "ricochet.exe",
        "gamemon64.des",
        "npggnt.exe",
        "beclient_x64.exe",
        "start_protected_game.exe",
        "sguard64.exe",
    ] {
        assert!(
            ProtectedProcesses::is_hard_protected(name),
            "expected {name} to be hard-protected"
        );
    }

    let now = Utc::now();
    let processes = vec![
        RunningProcessSnapshot {
            pid: 100,
            parent_pid: 1,
            process_name: "code.exe".into(),
            session_id: 1,
            start_time_utc: Some(now - chrono::Duration::seconds(60)),
            ..Default::default()
        },
        RunningProcessSnapshot {
            pid: 200,
            parent_pid: 100,
            process_name: "mygame.exe".into(),
            executable_path: Some(r"C:\Games\MyGame\mygame.exe".into()),
            session_id: 1,
            start_time_utc: Some(now - chrono::Duration::seconds(30)),
            ..Default::default()
        },
        RunningProcessSnapshot {
            pid: 300,
            parent_pid: 200,
            process_name: "gamehelper.exe".into(),
            executable_path: Some(r"C:\Temp\gamehelper.exe".into()),
            session_id: 1,
            start_time_utc: Some(now - chrono::Duration::seconds(20)),
            ..Default::default()
        },
    ];
    let game_pids: HashSet<u32> = [200].into_iter().collect();
    let groups = RulesEngine::compute_work_freeze_tree_groups(
        &processes,
        &game_pids,
        &[],
        99999,
        &AppConfig::default(),
        None,
        &HashSet::new(),
    );
    assert!(!groups.eligible_processes.contains_key(&200));
    assert!(!groups.eligible_processes.contains_key(&300));
}

#[test]
fn test_wave1_frametime_caps_pause_and_dedupes_dxgi_55() {
    let mut analyzer = FrameTimeAnalyzer::new(10_000_000.0);
    let mut qpc = 1_000_000i64;
    let step = 100_000i64; // 10 ms (100 FPS)
    for _ in 0..30 {
        analyzer.record_present_qpc_for_stream(42, 42, 0xABCD, qpc);
        // DXGI event 55 for the same swapchain shortly after 42 must be deduplicated.
        analyzer.record_present_qpc_for_stream(42, 55, 0xABCD, qpc + 10_000);
        qpc += step;
    }
    let (live_fps, _) = analyzer.live_metrics();
    let fps = live_fps.expect("expected live fps");
    assert!((90.0..=110.0).contains(&fps), "unexpected fps={fps}");

    // 5s Alt+Tab / loading pause must not trigger a false stutter spike.
    qpc += 50_000_000;
    analyzer.record_present_qpc_for_stream(42, 42, 0xABCD, qpc);
    assert!(analyzer.take_stutter_spikes().is_empty());
    assert_eq!(analyzer.session_stutter_count(), 0);
}

#[test]
fn test_wave1_transmission_uses_hash_string_and_backoff() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut saw_hash_stop = false;
        let mut saw_hash_start = false;
        for stream in listener.incoming().take(3) {
            let mut socket = stream.unwrap();
            let mut buf = [0u8; 4096];
            let mut raw = Vec::new();
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = socket.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if header_end.is_none() {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&raw[..pos]);
                        for line in headers.lines() {
                            if let Some(val) = line
                                .to_ascii_lowercase()
                                .strip_prefix("content-length:")
                            {
                                content_len = val.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if raw.len() >= end + content_len {
                        break;
                    }
                }
            }
            let req = String::from_utf8_lossy(&raw);
            let body = if req.contains("torrent-get") {
                r#"{"result":"success","arguments":{"torrents":[{"id":1,"hashString":"ABC123HASH","status":6}]}}"#
            } else if req.contains("torrent-stop") {
                assert!(req.contains("ABC123HASH"));
                saw_hash_stop = true;
                r#"{"result":"success","arguments":{}}"#
            } else if req.contains("torrent-start") {
                assert!(req.contains("ABC123HASH"));
                saw_hash_start = true;
                r#"{"result":"success","arguments":{}}"#
            } else {
                r#"{"result":"success","arguments":{}}"#
            };
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        assert!(saw_hash_stop);
        assert!(saw_hash_start);
    });

    let config = AppConfig {
        torrent_control_enabled: true,
        torrent_web_ui_url: address,
        torrent_client_type: "Transmission".into(),
        torrent_action_mode: "PauseAll".into(),
        ..AppConfig::default()
    };
    let mut service = TorrentControlService::default();
    assert!(service.engage(&config));
    let snap = service.recovery_snapshot().unwrap();
    assert_eq!(snap.transmission_paused_hashes, vec!["ABC123HASH".to_string()]);
    assert!(snap.transmission_paused_ids.is_empty());
    assert!(service.restore(&config));
    server.join().unwrap();

    // Closed port engages backoff so the next immediate engage skips the socket quickly.
    let dead_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_url = format!("http://{}", dead_listener.local_addr().unwrap());
    drop(dead_listener);
    let dead_cfg = AppConfig {
        torrent_control_enabled: true,
        torrent_web_ui_url: dead_url,
        torrent_client_type: "Transmission".into(),
        torrent_action_mode: "AltSpeed".into(),
        ..AppConfig::default()
    };
    assert!(!service.engage(&dead_cfg));
    let start = std::time::Instant::now();
    assert!(!service.engage(&dead_cfg));
    assert!(start.elapsed() < Duration::from_millis(100));
}

#[test]
fn test_wave1_system_suspend_and_resume_shifts_deadlines() {
    let clock = Arc::new(Mutex::new(Utc::now()));
    let clock_fn = {
        let clock = Arc::clone(&clock);
        Arc::new(move || *clock.lock().unwrap())
    };
    let mock = Arc::new(MockProcessController::new());
    let cfg = AppConfig {
        monitoring_enabled: true,
        ..AppConfig::default()
    };
    let monitor = GameMonitorService::new(
        mock,
        cfg,
        Vec::new(),
        Some(clock_fn),
        MonitorDependencies::default(),
    );
    monitor.pause_temporarily(60);
    monitor.handle_system_suspend();
    *clock.lock().unwrap() += chrono::Duration::seconds(120);
    monitor.handle_system_resume();
    let snap = monitor.run_single_tick();
    let rem = snap
        .temporary_pause_remaining_seconds
        .expect("pause should still be active after sleep");
    assert!((55..=60).contains(&rem), "unexpected rem={rem}");
}

#[test]
fn test_wave2a_path_normalization_and_fullscreen_exclusions() {
    assert!(RulesEngine::is_path_inside_directory(
        r"\\?\C:\Games\MyGame\bin\game.exe",
        r"C:\Games\MyGame"
    ));
    assert!(!RulesEngine::is_path_inside_directory(
        r"C:\Games\MyGame\..\Other\app.exe",
        r"C:\Games\MyGame"
    ));
    assert!(!RulesEngine::is_path_inside_directory(
        r"C:\Games\MyGame2\app.exe",
        r"C:\Games\MyGame"
    ));

    for exe in ["powerpnt.exe", "msrdc.exe", "zoom.exe", "arc.exe", "thorium.exe", "floorp.exe"] {
        assert!(
            !RulesEngine::is_eligible_fullscreen_game_candidate(Some(exe), Some(r"C:\Apps\dummy.exe")),
            "expected {exe} to be excluded from auto-suggestion"
        );
    }
}

#[test]
fn test_wave2a_intel_core_ultra_and_battery_balanced_fallback() {
    use gamefocus_core::services::cpu_topology::CpuSetEntry;
    let cpu_sets = vec![
        CpuSetEntry { id: 1, group: 0, logical_processor_index: 0, last_level_cache_index: 0, efficiency_class: 2 },
        CpuSetEntry { id: 2, group: 0, logical_processor_index: 1, last_level_cache_index: 0, efficiency_class: 2 },
        CpuSetEntry { id: 3, group: 0, logical_processor_index: 2, last_level_cache_index: 0, efficiency_class: 1 },
        CpuSetEntry { id: 4, group: 0, logical_processor_index: 3, last_level_cache_index: 0, efficiency_class: 0 },
    ];
    let topo = classify_topology(4, &cpu_sets, &[]);
    assert_eq!(topo.kind, CpuTopologyKind::IntelHybrid);
    assert_eq!(topo.game_cpu_set_ids, vec![1, 2]);
    assert_eq!(topo.background_cpu_set_ids, vec![3, 4]);

    let cfg = AppConfig {
        battery_auto_switch_power_plan: true,
        battery_power_plan_guid: None,
        game_power_plan_guid: Some("8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c".into()),
        ..AppConfig::default()
    };
    let eff = GameMonitorService::resolve_effective_settings(&[], true, &cfg);
    assert_eq!(
        eff.power_plan_guid.as_deref(),
        Some("381b4222-f694-41f0-9685-ff5bb260df2e")
    );
}

#[test]
fn test_wave2a_corrupt_sessions_json_recovers_with_backup() {
    let dir = std::env::temp_dir().join(format!(
        "gamefocus_corrupt_sessions_{}_{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let _ = fs::create_dir_all(&dir);
    let svc = SessionStatsService::new(Some(dir.clone()));
    fs::write(&svc.sessions_file_path, "{ not valid json").unwrap();

    svc.record_session(gamefocus_core::models::GameSessionRecord {
        game_id: "steam:1".into(),
        game_name: "TestGame".into(),
        started_at_utc: Utc::now(),
        duration_seconds: 120,
        ..Default::default()
    });

    assert!(svc.sessions_file_path.with_extension("json.corrupt").exists());
    let loaded = svc.load_all();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].game_name, "TestGame");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_wave2a_direct_game_switch_splits_sessions() {
    let dir = std::env::temp_dir().join(format!(
        "gamefocus_game_switch_{}_{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let _ = fs::create_dir_all(&dir);
    let stats = SessionStatsService::new(Some(dir.clone()));
    let clock = Arc::new(Mutex::new(Utc::now()));
    let clock_fn = {
        let clock = Arc::clone(&clock);
        Arc::new(move || *clock.lock().unwrap())
    };
    let mock = Arc::new(MockProcessController::new());
    let game_a = GameEntry {
        id: "steam:10".into(),
        name: "Alpha".into(),
        executable_names: vec!["alpha.exe".into()],
        executable_path: Some(r"C:\Games\Alpha\alpha.exe".into()),
        is_enabled: true,
        source: GameSource::Steam,
        ..Default::default()
    };
    let game_b = GameEntry {
        id: "steam:20".into(),
        name: "Beta".into(),
        executable_names: vec!["beta.exe".into()],
        executable_path: Some(r"C:\Games\Beta\beta.exe".into()),
        is_enabled: true,
        source: GameSource::Steam,
        ..Default::default()
    };
    let monitor = GameMonitorService::new(
        Arc::clone(&mock) as Arc<dyn ProcessController>,
        AppConfig {
            monitoring_enabled: true,
            restore_delay_seconds: 0,
            ..AppConfig::default()
        },
        vec![game_a, game_b],
        Some(clock_fn),
        MonitorDependencies {
            session_stats_service: Some(stats.clone()),
            ..Default::default()
        },
    );

    *mock.processes.lock().unwrap() = vec![RunningProcessSnapshot {
        pid: 1001,
        process_name: "alpha".into(),
        executable_path: Some(r"C:\Games\Alpha\alpha.exe".into()),
        session_id: 1,
        has_visible_window: true,
        start_time_utc: Some(*clock.lock().unwrap()),
        ..Default::default()
    }];
    let _ = monitor.run_single_tick();

    *clock.lock().unwrap() += chrono::Duration::seconds(30);
    *mock.processes.lock().unwrap() = vec![RunningProcessSnapshot {
        pid: 2002,
        process_name: "beta".into(),
        executable_path: Some(r"C:\Games\Beta\beta.exe".into()),
        session_id: 1,
        has_visible_window: true,
        start_time_utc: Some(*clock.lock().unwrap()),
        ..Default::default()
    }];
    let _ = monitor.run_single_tick();

    *clock.lock().unwrap() += chrono::Duration::seconds(30);
    mock.processes.lock().unwrap().clear();
    let _ = monitor.run_single_tick();

    let sessions = stats.load_all();
    assert_eq!(sessions.len(), 2);
    assert!(sessions.iter().any(|s| s.game_name == "Alpha"));
    assert!(sessions.iter().any(|s| s.game_name == "Beta"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_wave2b_import_rejects_oversized_files() {
    let dir = std::env::temp_dir().join(format!(
        "gamefocus_oversized_import_{}_{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("big.json");
    let data = vec![b' '; 2 * 1024 * 1024 + 16];
    fs::write(&path, data).unwrap();

    let cfg_err = ConfigService::read_import(&path).unwrap_err();
    assert!(cfg_err.contains("2 МБ"), "unexpected err: {cfg_err}");
    let prof_err = ConfigService::read_profiles_import(&path, &AppConfig::default()).unwrap_err();
    assert!(prof_err.contains("2 МБ"), "unexpected err: {prof_err}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_wave3_release_url_blocks_encoded_traversal_and_torrent_hydrate() {
    use gamefocus_core::services::updater::is_safe_release_url;
    assert!(!is_safe_release_url(
        "https://github.com/kabrik-gg/GameFocus/releases/tag/%2e%2e/secret"
    ));
    assert!(!is_safe_release_url(
        "https://github.com/kabrik-gg/GameFocus/releases/download/v1.1.6%2fbad"
    ));
    assert!(!is_safe_release_url(
        "https://github.com/kabrik-gg/GameFocus/releases/download/v1.1.6%5cbad"
    ));
    assert!(is_safe_release_url(
        "https://github.com/kabrik-gg/GameFocus/releases/tag/v1.1.6"
    ));

    let snap = gamefocus_core::services::torrent::TorrentRecoverySnapshot {
        client_type: "Transmission".into(),
        web_ui_url: "http://127.0.0.1:9091".into(),
        transmission_paused_hashes: vec!["HASH1".into()],
        ..Default::default()
    };
    let mut svc = TorrentControlService::default();
    svc.hydrate_pending_recovery(&snap);
    assert!(svc.is_controlled());
    let roundtrip = svc.recovery_snapshot().unwrap();
    assert_eq!(roundtrip.transmission_paused_hashes, vec!["HASH1".to_string()]);
}
