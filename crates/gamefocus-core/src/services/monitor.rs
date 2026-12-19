use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use chrono::{DateTime, Local, Utc};

use crate::models::{
    ActiveGameInfo, ActivityLogEntry, AppConfig, AppRule, BackgroundOffenderRecord,
    BackgroundProcessInfo, GameEntry, GameProfileMode, GameProfileOverride, GameSessionRecord,
    GameSource, MonitorSnapshot, StutterBlameEvent, StutterCulpritSummary, SuggestedGameInfo,
    ThrottleAction, ThrottledProcessInfo,
};
use crate::native::win32::ProcessPowerThrottlingState;
use crate::services::cpu_topology::CpuTopologyInfo;
use crate::services::defender::DefenderControlService;
use crate::services::discord_games::DiscordGameDatabase;
use crate::services::dnd::DoNotDisturbService;
use crate::services::etw_telemetry::{
    rank_stutter_suspect, EtwTelemetryBackend, StutterSuspectInput,
};
use crate::services::gpu_monitor::{GpuMonitorService, ProcessGpuUsage};
use crate::services::gpu_preference::GpuPreferenceService;
use crate::services::network_qos::NetworkQoSService;
use crate::services::power_plan::PowerPlanService;
use crate::services::power_status::{PowerStatusInfo, PowerStatusService};
use crate::services::process_controller::{
    ProcessController, RunningProcessSnapshot, ThrottleOptions,
};
use crate::services::protected::ProtectedProcesses;
use crate::services::recovery::{
    ActiveRecoveryState, ModifiedProcessRecoveryRecord, RecoveryStateService,
};
use crate::services::rules::RulesEngine;
use crate::services::session_stats::SessionStatsService;
use crate::services::standby_memory::StandbyMemoryService;
use crate::services::timer_resolution::TimerResolutionService;
use crate::services::torrent::TorrentControlService;
use crate::services::wallpaper_display::{
    DisplayApplyResult, WallpaperDisplayService, WallpaperPauseState,
};
use crate::services::windows_services::WindowsServicesControlService;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveGameSettings {
    pub profile_mode: GameProfileMode,
    pub has_custom_override: bool,
    pub override_default_action: Option<ThrottleAction>,
    pub isolate_background_cpu_sets: bool,
    pub boost_game_priority: bool,
    pub switch_power_plan: bool,
    pub power_plan_guid: Option<String>,
    pub high_timer_resolution: bool,
    pub smart_trim_enabled: bool,
    pub lower_background_io_priority: bool,
    pub lower_background_memory_priority: bool,
    pub prioritize_game_network_dscp: bool,
    pub throttle_background_network: bool,
    pub network_throttle_limit_kbps: i32,
    pub enable_do_not_disturb: bool,
    pub pause_windows_update: bool,
    pub pause_windows_search: bool,
    pub work_to_game_freeze: bool,
    pub pause_background_updaters: bool,
    pub ping_spike_guard_enabled: bool,
    pub stutter_blame_enabled: bool,
    pub pause_live_wallpapers: bool,
    pub stutter_blame_auto_throttle: bool,
    pub freeze_high_vram_background: bool,
}

#[derive(Debug, Default)]
struct FrozenFastIndex {
    suspended: HashMap<u32, (String, DateTime<Utc>)>,
    window_groups: HashMap<u32, (String, DateTime<Utc>)>,
    pids_by_name: HashMap<String, HashSet<u32>>,
    fast_resumed_pids: HashSet<u32>,
    alt_tab_unfrozen_until_by_name: HashMap<String, DateTime<Utc>>,
}

impl FrozenFastIndex {
    fn insert_suspended(&mut self, process: &RunningProcessSnapshot, process_name: &str) {
        let Some(start_time) = process.start_time_utc else {
            return;
        };
        let pid = process.pid;
        let norm = AppRule::normalize_process_name(Some(process_name));
        if norm.is_empty() {
            return;
        }
        self.fast_resumed_pids.remove(&pid);
        self.remove_pid(pid);
        self.suspended.insert(pid, (norm.clone(), start_time));
        self.pids_by_name.entry(norm).or_default().insert(pid);
    }

    fn remove_pid(&mut self, pid: u32) {
        if let Some((name, _)) = self.suspended.remove(&pid) {
            if let Some(set) = self.pids_by_name.get_mut(&name) {
                set.remove(&pid);
                if set.is_empty() {
                    self.pids_by_name.remove(&name);
                }
            }
        }
    }

    fn clear_all(&mut self) {
        self.suspended.clear();
        self.window_groups.clear();
        self.pids_by_name.clear();
        self.fast_resumed_pids.clear();
        self.alt_tab_unfrozen_until_by_name.clear();
    }

    fn keep_group_awake(&mut self, group: &str, now: DateTime<Utc>) {
        let until = now + chrono::Duration::seconds(10);
        self.alt_tab_unfrozen_until_by_name.entry(group.to_owned())
            .and_modify(|previous| *previous = (*previous).max(until))
            .or_insert(until);
    }

    fn recently_unfrozen_names(&mut self, now: DateTime<Utc>) -> HashSet<String> {
        self.alt_tab_unfrozen_until_by_name
            .retain(|_, until| *until > now);
        self.alt_tab_unfrozen_until_by_name.keys().cloned().collect()
    }
}

#[derive(Debug, Clone)]
struct TrackedThrottleState {
    pid: u32,
    process_name: String,
    executable_path: Option<String>,
    start_time_utc: Option<DateTime<Utc>>,
    original_priority_class: u32,
    original_power_throttling: Option<ProcessPowerThrottlingState>,
    original_io_priority: Option<i32>,
    original_memory_priority: Option<u32>,
    original_cpu_set_ids: Vec<u32>,
    cpu_sets_modified: bool,
    applied_priority_class: u32,
    applied_action: ThrottleAction,
    eco_qos_enabled: bool,
    io_priority_lowered: bool,
    memory_priority_lowered: bool,
    cpu_sets_restricted: bool,
    is_suspended: bool,
    is_pro_balance: bool,
    reason_tag: String,
    cpu_percent: f64,
    working_set_mb: f64,
    last_trim_utc: Option<DateTime<Utc>>,
    low_cpu_since_utc: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
struct BoostedGameState {
    pid: u32,
    start_time_utc: Option<DateTime<Utc>>,
    original_priority_class: u32,
    original_power_throttling: Option<ProcessPowerThrottlingState>,
    applied_priority_boost: bool,
}

#[derive(Debug, Clone)]
struct CpuSample {
    cpu_total_ms: f64,
    timestamp_utc: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct IoSample {
    disk_io_bytes: u64,
    page_fault_count: u32,
    timestamp_utc: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct ActiveSessionAccumulator {
    game_id: String,
    game_name: String,
    started_at_utc: DateTime<Utc>,
    peak_throttled_count: i32,
    trimmed_peak_mb_by_pid: HashMap<u32, f64>,
    cpu_sum: f64,
    cpu_sample_ticks: i32,
    standby_purge_count: i32,
    offenders_by_name: HashMap<String, BackgroundOffenderRecord>,
    baseline_background_cpu_percent: Option<f64>,
    baseline_available_ram_mb: Option<f64>,
    avg_fps: Option<f64>,
    one_percent_low_fps: Option<f64>,
    stutter_count: u32,
    ping_spike_interventions: u32,
    stutter_culprits_by_name: HashMap<String, StutterCulpritSummary>,
}

pub type HudToastCallback = Box<dyn Fn(String, String, bool) + Send + Sync>;

#[derive(Default)]
pub struct MonitorCallbacks {
    pub on_snapshot: Option<Box<dyn Fn(MonitorSnapshot) + Send + Sync>>,
    pub on_notification: Option<Box<dyn Fn(String, String) + Send + Sync>>,
    pub on_hud_toast: Option<HudToastCallback>,
    pub on_session_completed: Option<Box<dyn Fn() + Send + Sync>>,
}

#[derive(Default)]
pub struct MonitorDependencies {
    pub power_plan_service: Option<PowerPlanService>,
    pub dnd_service: Option<DoNotDisturbService>,
    pub recovery_state_service: Option<RecoveryStateService>,
    pub cpu_topology: CpuTopologyInfo,
    pub session_stats_service: Option<SessionStatsService>,
    pub gpu_preference_service: Option<GpuPreferenceService>,
    pub timer_resolution_service: Option<TimerResolutionService>,
    pub power_status_service: Option<PowerStatusService>,
    pub torrent_control_service: Option<TorrentControlService>,
    pub windows_services_control: Option<WindowsServicesControlService>,
    pub defender_control: Option<DefenderControlService>,
    pub standby_memory_service: Option<StandbyMemoryService>,
    pub network_qos_service: Option<NetworkQoSService>,
    pub etw_telemetry: Option<Box<dyn EtwTelemetryBackend>>,
    pub discord_database: Option<Arc<DiscordGameDatabase>>,
    pub wallpaper_display_service: Option<WallpaperDisplayService>,
    pub gpu_monitor_service: Option<GpuMonitorService>,
}

struct SharedState {
    config: AppConfig,
    discovered_games: Vec<GameEntry>,
    discord_database: Arc<DiscordGameDatabase>,
    force_game_mode: bool,
    temporary_pause_until_utc: Option<DateTime<Utc>>,
    known_start_times_by_pid: HashMap<u32, Option<DateTime<Utc>>>,
    logs: Vec<ActivityLogEntry>,
}

enum PendingMonitorEvent {
    Notification(String, String),
    HudToast(String, String, bool),
    SessionCompleted,
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct EngineState {
    throttled_by_pid: HashMap<u32, TrackedThrottleState>,
    boosted_games_by_pid: HashMap<u32, BoostedGameState>,
    session_exempt_pids: HashSet<u32>,
    cpu_samples_by_pid: HashMap<u32, CpuSample>,
    high_cpu_since_utc_by_pid: HashMap<u32, DateTime<Utc>>,
    notified_suggested_names: HashSet<String>,
    was_game_mode_active: bool,
    grace_deadline_utc: Option<DateTime<Utc>>,
    original_power_plan_guid: Option<String>,
    applied_power_plan_guid: Option<String>,
    pending_qos_restore: bool,
    last_restore_retry_utc: Option<DateTime<Utc>>,
    original_toast_enabled: Option<u32>,
    stopped_update_services: Vec<String>,
    defender_disabled_by_us: bool,
    defender_defer_attempted: bool,
    last_standby_purge_utc: Option<DateTime<Utc>>,
    fullscreen_candidate_name: Option<String>,
    fullscreen_candidate_since_utc: Option<DateTime<Utc>>,
    idle_bg_cpu_samples: VecDeque<f64>,
    idle_available_ram_mb: Option<f64>,
    io_samples_by_pid: HashMap<u32, IoSample>,
    last_etw_tick_utc: Option<DateTime<Utc>>,
    high_net_since_by_pid: HashMap<u32, DateTime<Utc>>,
    ping_guard_clamped_pids: HashSet<u32>,
    ping_guard_clamped_exes: HashSet<String>,
    live_fps: Option<f64>,
    live_one_percent_low_fps: Option<f64>,
    live_stutter_count: u32,
    recent_stutters: Vec<StutterBlameEvent>,
    stutter_hits_by_name: HashMap<String, VecDeque<DateTime<Utc>>>,
    stutter_auto_escalated_names: HashSet<String>,
    wallpaper_pause_state: WallpaperPauseState,
    display_apply_result: DisplayApplyResult,
    display_restore_failures: u32,
    system_suspended: bool,
    suspended_at_utc: Option<DateTime<Utc>>,
    last_on_battery: Option<bool>,
    pending_enter_hud_toast: Option<String>,
    last_gpu_usage_by_pid: HashMap<u32, ProcessGpuUsage>,
    gpu_sample_counter: u64,
    active_session: Option<ActiveSessionAccumulator>,
    pending_events: Vec<PendingMonitorEvent>,
    last_active_games: Vec<ActiveGameInfo>,
    etw_started_flags: Option<(bool, bool)>,
    display_probe_key: Option<(bool, bool)>,
    deps: MonitorDependencies,
}

pub struct GameMonitorService {
    process_controller: Arc<dyn ProcessController>,
    utc_now: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    shared: Mutex<SharedState>,
    engine: Mutex<EngineState>,
    frozen_fast_index: Mutex<FrozenFastIndex>,
    pending_process_restores: Mutex<Vec<ModifiedProcessRecoveryRecord>>,
    pending_session_exempt_pids: Mutex<HashSet<u32>>,
    callbacks: Mutex<MonitorCallbacks>,
    stop_flag: AtomicBool,
    unthrottle_foreground_app: AtomicBool,
    wake_signal: (Mutex<bool>, Condvar),
    worker_exited: (Mutex<bool>, Condvar),
    worker_thread: Mutex<Option<JoinHandle<()>>>,
}

impl GameMonitorService {
    pub fn new(
        process_controller: Arc<dyn ProcessController>,
        initial_config: AppConfig,
        discovered_games: Vec<GameEntry>,
        utc_now: Option<Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>>,
        mut deps: MonitorDependencies,
    ) -> Arc<Self> {
        let now_fn: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> =
            utc_now.unwrap_or_else(|| Arc::new(Utc::now));
        let discord_db = deps
            .discord_database
            .take()
            .unwrap_or_else(|| Arc::new(DiscordGameDatabase::empty()));
        let unthrottle_fg = initial_config.unthrottle_foreground_app;
        // The startup recovery passes any unfinished rollback to the monitor.
        let startup_pending = deps.recovery_state_service.as_ref()
            .and_then(|service| service.load_state().ok().flatten())
            .unwrap_or_default();
        if let (Some(snap), Some(ref mut tc)) = (
            startup_pending.torrent_recovery.as_ref(),
            deps.torrent_control_service.as_mut(),
        ) {
            tc.hydrate_pending_recovery(snap);
        }

        Arc::new(Self {
            process_controller,
            utc_now: now_fn,
            shared: Mutex::new(SharedState {
                config: initial_config,
                discovered_games,
                discord_database: discord_db,
                force_game_mode: false,
                temporary_pause_until_utc: None,
                known_start_times_by_pid: HashMap::new(),
                logs: Vec::new(),
            }),
            engine: Mutex::new(EngineState {
                throttled_by_pid: HashMap::new(),
                boosted_games_by_pid: HashMap::new(),
                session_exempt_pids: HashSet::new(),
                cpu_samples_by_pid: HashMap::new(),
                high_cpu_since_utc_by_pid: HashMap::new(),
                notified_suggested_names: HashSet::new(),
                was_game_mode_active: false,
                grace_deadline_utc: None,
                original_power_plan_guid: startup_pending.original_power_plan_guid,
                applied_power_plan_guid: None,
                pending_qos_restore: startup_pending.network_qos_applied,
                last_restore_retry_utc: None,
                original_toast_enabled: startup_pending.original_toast_enabled,
                stopped_update_services: startup_pending.stopped_services,
                defender_disabled_by_us: startup_pending.defender_scan_disabled,
                defender_defer_attempted: false,
                last_standby_purge_utc: None,
                fullscreen_candidate_name: None,
                fullscreen_candidate_since_utc: None,
                idle_bg_cpu_samples: VecDeque::with_capacity(20),
                idle_available_ram_mb: None,
                io_samples_by_pid: HashMap::new(),
                last_etw_tick_utc: None,
                high_net_since_by_pid: HashMap::new(),
                ping_guard_clamped_pids: HashSet::new(),
                ping_guard_clamped_exes: HashSet::new(),
                live_fps: None,
                live_one_percent_low_fps: None,
                live_stutter_count: 0,
                recent_stutters: Vec::new(),
                stutter_hits_by_name: HashMap::new(),
                stutter_auto_escalated_names: HashSet::new(),
                wallpaper_pause_state: WallpaperPauseState {
                    wallpaper_engine_exe: startup_pending.paused_wallpaper_engine_exe,
                    lively_exe: startup_pending.paused_lively_exe,
                },
                display_apply_result: DisplayApplyResult {
                    original_hz: startup_pending.original_display_hz,
                    secondary_disabled: startup_pending.secondary_monitors_disabled,
                    original_topology: startup_pending.original_display_topology,
                    ..DisplayApplyResult::default()
                },
                display_restore_failures: 0,
                system_suspended: false,
                suspended_at_utc: None,
                last_on_battery: None,
                pending_enter_hud_toast: None,
                last_gpu_usage_by_pid: HashMap::new(),
                gpu_sample_counter: 0,
                active_session: None,
                pending_events: Vec::new(),
                last_active_games: Vec::new(),
                etw_started_flags: None,
                display_probe_key: None,
                deps,
            }),
            callbacks: Mutex::new(MonitorCallbacks::default()),
            frozen_fast_index: Mutex::new(FrozenFastIndex::default()),
            pending_process_restores: Mutex::new(startup_pending.processes),
            pending_session_exempt_pids: Mutex::new(HashSet::new()),
            stop_flag: AtomicBool::new(false),
            unthrottle_foreground_app: AtomicBool::new(unthrottle_fg),
            wake_signal: (Mutex::new(false), Condvar::new()),
            worker_exited: (Mutex::new(true), Condvar::new()),
            worker_thread: Mutex::new(None),
        })
    }

    pub fn set_callbacks(&self, callbacks: MonitorCallbacks) {
        let mut guard = lock_unpoisoned(&self.callbacks);
        *guard = callbacks;
    }

    pub fn start(self: &Arc<Self>) {
        let mut guard = lock_unpoisoned(&self.worker_thread);
        if guard.is_some() {
            return;
        }
        self.stop_flag.store(false, Ordering::SeqCst);
        {
            let (lock, _) = &self.worker_exited;
            *lock_unpoisoned(lock) = false;
        }
        let svc = Arc::clone(self);
        let handle = thread::spawn(move || svc.run_loop());
        *guard = Some(handle);
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.notify_wake();
        let handle = lock_unpoisoned(&self.worker_thread).take();
        if let Some(h) = handle {
            let _ = h.join();
        }
    }

    pub fn stop_with_timeout(&self, timeout: Duration) -> bool {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.notify_wake();
        let (lock, cv) = &self.worker_exited;
        let mut exited = lock_unpoisoned(lock);
        if !*exited {
            let (guard, _) = cv
                .wait_timeout(exited, timeout)
                .unwrap_or_else(|e| e.into_inner());
            exited = guard;
        }
        if *exited {
            drop(exited);
            if let Some(h) = lock_unpoisoned(&self.worker_thread).take() {
                let _ = h.join();
            }
            true
        } else {
            false
        }
    }

    /// Bounded shutdown rollback used by `WM_ENDSESSION`.
    /// Never blocks indefinitely on a slow tick (PowerShell/HTTP/SCM).
    pub fn fast_restore_for_shutdown(&self) {
        let deadline = std::time::Instant::now() + Duration::from_millis(800);
        let acquired = loop {
            if let Ok(guard) = self.engine.try_lock() {
                break Some(guard);
            }
            if std::time::Instant::now() >= deadline {
                break None;
            }
            thread::sleep(Duration::from_millis(25));
        };

        if let Some(mut eng) = acquired {
            if let Some(ref etw) = eng.deps.etw_telemetry {
                if etw.is_active() {
                    etw.stop();
                }
            }
            let tracked: Vec<_> = eng.throttled_by_pid.drain().map(|(_, s)| s).collect();
            for state in &tracked {
                self.restore_tracked_process(state);
            }
            self.restore_all_boosted_games(&mut eng);
            if let Some(ref mut timer) = eng.deps.timer_resolution_service {
                let _ = timer.restore();
            }
            if let Some(original) = eng.original_power_plan_guid.as_deref() {
                if eng
                    .deps
                    .power_plan_service
                    .as_ref()
                    .is_some_and(|service| service.set_active_plan(original))
                {
                    eng.original_power_plan_guid = None;
                    eng.applied_power_plan_guid = None;
                }
            }
            if eng.original_toast_enabled.is_some()
                && eng
                    .deps
                    .dnd_service
                    .as_ref()
                    .is_some_and(|service| service.restore(eng.original_toast_enabled))
            {
                eng.original_toast_enabled = None;
            }
            if let Some(service) = &eng.deps.wallpaper_display_service {
                let next_wp = service.resume_live_wallpapers(&eng.wallpaper_pause_state);
                let display = eng.display_apply_result;
                let res = display.is_managed().then(|| {
                    service.restore_display_settings_detailed(
                        display.original_hz,
                        display.secondary_disabled,
                        display.original_topology,
                    )
                });
                eng.wallpaper_pause_state = next_wp;
                if let Some(res) = res {
                    if res.topology_restored {
                        eng.display_apply_result.secondary_disabled = false;
                        eng.display_apply_result.original_topology = None;
                    }
                    if res.hz_restored {
                        eng.display_apply_result.original_hz = None;
                        eng.display_apply_result.applied_hz = None;
                    }
                }
            }
            eng.was_game_mode_active = false;
            self.persist_recovery_state(&eng);
            return;
        }

        // Engine lock is held by a slow external call: at minimum unfreeze suspended PIDs immediately.
        self.emergency_resume_fast_index();
    }

    fn emergency_resume_fast_index(&self) {
        let targets: Vec<(u32, DateTime<Utc>)> = {
            let idx = lock_unpoisoned(&self.frozen_fast_index);
            idx.suspended
                .iter()
                .map(|(&pid, &(_, started))| (pid, started))
                .collect()
        };
        for (pid, started) in targets {
            if self.process_controller.resume_process_fast(pid, started) {
                let mut idx = lock_unpoisoned(&self.frozen_fast_index);
                idx.remove_pid(pid);
                idx.fast_resumed_pids.insert(pid);
            }
        }
    }

    pub fn handle_system_suspend(&self) {
        let now = (self.utc_now)();
        let deadline = std::time::Instant::now() + Duration::from_millis(800);
        let acquired = loop {
            if let Ok(guard) = self.engine.try_lock() {
                break Some(guard);
            }
            if std::time::Instant::now() >= deadline {
                break None;
            }
            thread::sleep(Duration::from_millis(25));
        };

        if let Some(mut eng) = acquired {
            eng.system_suspended = true;
            eng.suspended_at_utc = Some(now);
            if let Some(ref etw) = eng.deps.etw_telemetry {
                if etw.is_active() {
                    etw.stop();
                }
            }
            eng.etw_started_flags = None;
            let tracked: Vec<_> = eng.throttled_by_pid.drain().map(|(_, s)| s).collect();
            for state in &tracked {
                self.restore_tracked_process(state);
            }
            self.restore_all_boosted_games(&mut eng);
            if let Some(ref mut timer) = eng.deps.timer_resolution_service {
                let _ = timer.restore();
            }
            if let Some(original) = eng.original_power_plan_guid.as_deref() {
                if eng
                    .deps
                    .power_plan_service
                    .as_ref()
                    .is_some_and(|service| service.set_active_plan(original))
                {
                    eng.original_power_plan_guid = None;
                    eng.applied_power_plan_guid = None;
                }
            }
            if eng.original_toast_enabled.is_some()
                && eng
                    .deps
                    .dnd_service
                    .as_ref()
                    .is_some_and(|service| service.restore(eng.original_toast_enabled))
            {
                eng.original_toast_enabled = None;
            }
            if let Some(service) = &eng.deps.wallpaper_display_service {
                let next_wp = service.resume_live_wallpapers(&eng.wallpaper_pause_state);
                let display = eng.display_apply_result;
                let res = display.is_managed().then(|| {
                    service.restore_display_settings_detailed(
                        display.original_hz,
                        display.secondary_disabled,
                        display.original_topology,
                    )
                });
                eng.wallpaper_pause_state = next_wp;
                if let Some(res) = res {
                    if res.topology_restored {
                        eng.display_apply_result.secondary_disabled = false;
                        eng.display_apply_result.original_topology = None;
                    }
                    if res.hz_restored {
                        eng.display_apply_result.original_hz = None;
                        eng.display_apply_result.applied_hz = None;
                    }
                }
            }
            eng.was_game_mode_active = false;
            self.persist_recovery_state(&eng);
        } else {
            self.emergency_resume_fast_index();
        }
    }

    pub fn handle_system_resume(&self) {
        let now = (self.utc_now)();
        {
            let mut eng = lock_unpoisoned(&self.engine);
            let sleep_delta = eng
                .suspended_at_utc
                .take()
                .map(|at| now - at)
                .filter(|d| *d > chrono::Duration::zero());
            eng.system_suspended = false;
            if let Some(delta) = sleep_delta {
                if let Some(ref mut grace) = eng.grace_deadline_utc {
                    *grace += delta;
                }
                if let Some(ref mut sess) = eng.active_session {
                    sess.started_at_utc += delta;
                }
                let mut s = lock_unpoisoned(&self.shared);
                if let Some(ref mut until) = s.temporary_pause_until_utc {
                    *until += delta;
                }
            }
            eng.cpu_samples_by_pid.clear();
            eng.io_samples_by_pid.clear();
            eng.last_etw_tick_utc = None;
            eng.high_cpu_since_utc_by_pid.clear();
            eng.high_net_since_by_pid.clear();
        }
        self.notify_wake();
    }

    fn notify_wake(&self) {
        let (lock, cv) = &self.wake_signal;
        let mut ready = lock_unpoisoned(lock);
        *ready = true;
        cv.notify_all();
    }

    fn run_loop(&self) {
        let _ = self.run_single_tick();
        while !self.stop_flag.load(Ordering::SeqCst) {
            let interval_ms = {
                let s = lock_unpoisoned(&self.shared);
                s.config.poll_interval_ms.clamp(500, 30000) as u64
            };

            let (lock, cv) = &self.wake_signal;
            {
                let mut ready = lock_unpoisoned(lock);
                if !*ready {
                    let (guard, _) = cv
                        .wait_timeout(ready, Duration::from_millis(interval_ms))
                        .unwrap_or_else(|e| e.into_inner());
                    ready = guard;
                }
                *ready = false;
            }

            if self.stop_flag.load(Ordering::SeqCst) {
                break;
            }
            let _ = self.run_single_tick();
        }
        let (lock, cv) = &self.worker_exited;
        *lock_unpoisoned(lock) = true;
        cv.notify_all();
    }

    pub fn trigger_immediate_tick_async(self: &Arc<Self>) {
        self.notify_wake();
    }

    /// Fast-path handler invoked from Win32 `EVENT_SYSTEM_FOREGROUND` hook (< 50 ms Alt+Tab unfreeze).
    /// Deliberately avoids acquiring `self.engine` so a heavy monitor tick never blocks foreground resume.
    pub fn handle_foreground_change(&self, fg_pid: u32) -> usize {
        if !self.unthrottle_foreground_app.load(Ordering::Relaxed)
            || fg_pid <= 4
            || fg_pid == self.process_controller.current_process_id()
        {
            return 0;
        }

        let now = (self.utc_now)();
        let (resumed, label) = {
            let mut index = lock_unpoisoned(&self.frozen_fast_index);
            if index.suspended.is_empty() {
                return 0;
            }

            let group = index.window_groups.get(&fg_pid).or_else(|| index.suspended.get(&fg_pid));
            let label = if let Some((name, start_time)) = group {
                if self.process_controller.query_process_start_time(fg_pid) != Some(*start_time) {
                    return 0;
                }
                name.clone()
            } else if let Some(name) = self.process_controller.query_process_name_by_pid(fg_pid) {
                name
            } else {
                return 0;
            };
            index.keep_group_awake(&label, now);
            let pids = index.pids_by_name.get(&label).cloned().unwrap_or_default();
            let mut resumed = 0;
            for pid in pids {
                let (_, start_time) = index.suspended[&pid];
                if self.process_controller.resume_process_fast(pid, start_time) {
                    index.remove_pid(pid);
                    index.fast_resumed_pids.insert(pid);
                    resumed += 1;
                }
            }
            (resumed, label)
        };
        if resumed != 0 {
            self.log_external_message(&format!(
                "Work Freeze: {}.exe разморожен по Alt+Tab ({} проц.)",
                label,
                resumed
            ));
            self.notify_wake();
        }
        resumed
    }

    pub fn update_config(&self, new_config: AppConfig) {
        self.unthrottle_foreground_app
            .store(new_config.unthrottle_foreground_app, Ordering::Relaxed);
        let mut s = lock_unpoisoned(&self.shared);
        Self::apply_monitoring_enabled(&mut s, new_config.monitoring_enabled);
        s.config = new_config;
    }

    pub fn update_discovered_games(&self, discovered_games: Vec<GameEntry>) {
        let mut s = lock_unpoisoned(&self.shared);
        s.discovered_games = discovered_games;
    }

    pub fn update_discord_database(&self, db: Arc<DiscordGameDatabase>) {
        let mut s = lock_unpoisoned(&self.shared);
        s.discord_database = db;
    }

    pub fn exempt_pid_for_session(&self, pid: u32) {
        if let Ok(mut eng) = self.engine.try_lock() {
            eng.session_exempt_pids.insert(pid);
            if let Some(state) = eng.throttled_by_pid.remove(&pid) {
                self.restore_tracked_process(&state);
                self.log_external_message(&format!(
                    "Ограничение снято до конца сессии: {}.exe (PID {})",
                    state.process_name, pid
                ));
            }
            return;
        }
        // Engine is busy with a slow tick (PowerShell/HTTP/SCM): queue exemption and fast-resume immediately.
        lock_unpoisoned(&self.pending_session_exempt_pids).insert(pid);
        let start_opt = {
            let idx = lock_unpoisoned(&self.frozen_fast_index);
            idx.suspended.get(&pid).map(|&(_, started)| started)
        };
        if let Some(started) = start_opt {
            if self.process_controller.resume_process_fast(pid, started) {
                let mut idx = lock_unpoisoned(&self.frozen_fast_index);
                idx.remove_pid(pid);
                idx.fast_resumed_pids.insert(pid);
            }
        }
        self.notify_wake();
    }

    pub fn set_force_game_mode(&self, enabled: bool) {
        let mut s = lock_unpoisoned(&self.shared);
        if s.force_game_mode == enabled {
            return;
        }
        s.force_game_mode = enabled;
        if enabled {
            s.config.monitoring_enabled = true;
            s.temporary_pause_until_utc = None;
        }
        Self::push_log(
            &mut s.logs,
            if enabled {
                "Включён принудительный игровой режим"
            } else {
                "Принудительный игровой режим выключен"
            },
        );
    }

    pub fn is_force_game_mode(&self) -> bool {
        lock_unpoisoned(&self.shared).force_game_mode
    }

    pub fn is_monitoring_enabled(&self) -> bool {
        lock_unpoisoned(&self.shared).config.monitoring_enabled
    }

    pub fn set_monitoring_enabled(&self, enabled: bool) {
        let mut s = lock_unpoisoned(&self.shared);
        Self::apply_monitoring_enabled(&mut s, enabled);
    }

    fn apply_monitoring_enabled(s: &mut SharedState, enabled: bool) {
        if s.config.monitoring_enabled == enabled {
            return;
        }
        s.config.monitoring_enabled = enabled;
        if !enabled {
            s.temporary_pause_until_utc = None;
            s.force_game_mode = false;
        }
        Self::push_log(
            &mut s.logs,
            if enabled {
                "Мониторинг возобновлён"
            } else {
                "Мониторинг поставлен на паузу"
            },
        );
    }

    pub fn pause_temporarily(&self, duration_secs: i64) {
        let mut s = lock_unpoisoned(&self.shared);
        s.temporary_pause_until_utc =
            Some((self.utc_now)() + chrono::Duration::seconds(duration_secs));
        let mins = ((duration_secs as f64) / 60.0).ceil().max(1.0) as i64;
        Self::push_log(&mut s.logs, &format!("Ограничения сняты на {} мин", mins));
    }

    pub fn cancel_temporary_pause(&self) {
        let mut s = lock_unpoisoned(&self.shared);
        if s.temporary_pause_until_utc.is_none() {
            return;
        }
        s.temporary_pause_until_utc = None;
        Self::push_log(&mut s.logs, "Временная пауза ограничений отменена");
    }

    pub fn is_temporarily_paused(&self) -> bool {
        lock_unpoisoned(&self.shared)
            .temporary_pause_until_utc
            .is_some()
    }

    pub fn log_external_message(&self, message: &str) {
        let mut s = lock_unpoisoned(&self.shared);
        Self::push_log(&mut s.logs, message);
    }

    pub fn kill_game_process(&self, pid: u32) -> bool {
        let expected_start = {
            let s = lock_unpoisoned(&self.shared);
            s.known_start_times_by_pid.get(&pid).copied().flatten()
        };
        let killed = self.process_controller.kill_process(pid, expected_start);
        self.log_external_message(&if killed {
            format!("Завершён процесс игры (PID {})", pid)
        } else {
            format!("Не удалось завершить процесс игры (PID {})", pid)
        });
        killed
    }

    pub fn restore_all(&self) {
        let cfg = lock_unpoisoned(&self.shared).config.clone();
        self.retry_process_restores();
        let mut eng = lock_unpoisoned(&self.engine);
        self.restore_all_internal(
            &mut eng,
            Some("Восстановление всех процессов при выходе"),
            false,
            &cfg,
        );
        let events = std::mem::take(&mut eng.pending_events);
        drop(eng);
        self.flush_pending_events(events);
    }

    pub fn inject_gpu_usage_for_test(&self, usage: HashMap<u32, ProcessGpuUsage>) {
        let mut eng = lock_unpoisoned(&self.engine);
        eng.last_gpu_usage_by_pid = usage;
    }

    pub fn run_single_tick(&self) -> MonitorSnapshot {
        let mut eng = lock_unpoisoned(&self.engine);
        let now = (self.utc_now)();
        if eng.system_suspended {
            let (cfg, force_mode, temp_pause_until) = {
                let s = lock_unpoisoned(&self.shared);
                (s.config.clone(), s.force_game_mode, s.temporary_pause_until_utc)
            };
            let temp_pause_remaining = temp_pause_until.map(|until| {
                let rem_ms = (until - now).num_milliseconds();
                ((rem_ms as f64) / 1000.0).ceil().max(1.0) as i32
            });
            let mem_load = self.process_controller.get_system_memory_load_percent();
            let avail_mem_mb = self.process_controller.get_available_physical_memory_mb();
            return self.build_snapshot(
                &eng,
                &cfg,
                force_mode,
                Vec::new(),
                Vec::new(),
                &[],
                &HashMap::new(),
                mem_load,
                avail_mem_mb,
                PowerStatusInfo::default(),
                &Self::resolve_effective_settings(&[], false, &cfg),
                None,
                temp_pause_remaining,
                None,
            );
        }
        let retry_due = eng.last_restore_retry_utc.is_none_or(|last| (now - last).num_seconds() >= 5);
        if retry_due {
            eng.last_restore_retry_utc = Some(now);
            self.retry_process_restores();
        }
        let queued_exempts: Vec<u32> = lock_unpoisoned(&self.pending_session_exempt_pids)
            .drain()
            .collect();
        for pid in queued_exempts {
            eng.session_exempt_pids.insert(pid);
            if let Some(state) = eng.throttled_by_pid.remove(&pid) {
                self.restore_tracked_process(&state);
                self.log_external_message(&format!(
                    "Ограничение снято до конца сессии: {}.exe (PID {})",
                    state.process_name, pid
                ));
            }
        }

        let (config_snapshot, all_games, discord_db, force_mode, temp_pause_until) = {
            let mut s = lock_unpoisoned(&self.shared);
            if let Some(until) = s.temporary_pause_until_utc {
                if now >= until {
                    s.temporary_pause_until_utc = None;
                    Self::push_log(&mut s.logs, "Временная пауза завершена — мониторинг возобновлён");
                }
            }
            let mut combined = s.discovered_games.clone();
            for game in &mut combined {
                game.is_enabled = crate::services::discovery::discovered_game_enabled(&s.config, game);
            }
            combined.extend(s.config.manual_games.clone());
            (
                s.config.clone(),
                combined,
                Arc::clone(&s.discord_database),
                s.force_game_mode,
                s.temporary_pause_until_utc,
            )
        };

        let mem_load = self.process_controller.get_system_memory_load_percent();
        let avail_mem_mb = self.process_controller.get_available_physical_memory_mb();
        let power_status: PowerStatusInfo = eng
            .deps
            .power_status_service
            .as_ref()
            .map(|ps| ps.get_power_status())
            .unwrap_or_default();
        let is_on_battery = power_status.is_on_battery;

        let temp_pause_remaining = temp_pause_until.map(|until| {
            let rem_ms = (until - now).num_milliseconds();
            ((rem_ms as f64) / 1000.0).ceil().max(1.0) as i32
        });

        if !config_snapshot.monitoring_enabled || temp_pause_until.is_some() {
            let needs_restore = !eng.throttled_by_pid.is_empty()
                || !eng.boosted_games_by_pid.is_empty()
                || eng.was_game_mode_active
                || eng.original_power_plan_guid.is_some()
                || eng.original_toast_enabled.is_some()
                || !eng.stopped_update_services.is_empty()
                || eng.defender_disabled_by_us
                || eng.pending_qos_restore
                || eng.wallpaper_pause_state.is_active()
                || eng.display_apply_result.is_managed()
                || eng
                    .deps
                    .timer_resolution_service
                    .as_ref()
                    .is_some_and(|t| t.is_active())
                || eng
                    .deps
                    .network_qos_service
                    .as_ref()
                    .is_some_and(|n| n.has_active_policies())
                || eng
                    .deps
                    .torrent_control_service
                    .as_ref()
                    .is_some_and(|t| t.is_controlled());

            if needs_restore {
                if eng.was_game_mode_active {
                    let msg = if temp_pause_until.is_some() {
                        "Временная пауза — процессы восстановлены"
                    } else {
                        "Мониторинг на паузе — процессы восстановлены"
                    };
                    self.restore_all_internal(&mut eng, Some(msg), false, &config_snapshot);
                } else if retry_due {
                    self.restore_system_settings(&mut eng, &config_snapshot);
                }
            } else if let Some(ref etw) = eng.deps.etw_telemetry {
                if etw.is_active() {
                    etw.stop();
                }
            }

            self.persist_recovery_state(&eng);
            eng.grace_deadline_utc = None;
            eng.was_game_mode_active = false;
            eng.high_cpu_since_utc_by_pid.clear();

            let snap = self.build_snapshot(
                &eng,
                &config_snapshot,
                force_mode,
                Vec::new(),
                Vec::new(),
                &[],
                &HashMap::new(),
                mem_load,
                avail_mem_mb,
                power_status,
                &Self::resolve_effective_settings(&[], is_on_battery, &config_snapshot),
                None,
                temp_pause_remaining,
                None,
            );
            let events = std::mem::take(&mut eng.pending_events);
            drop(eng);
            self.flush_pending_events(events);
            self.emit_snapshot(&snap);
            return snap;
        }

        let running_processes = self.process_controller.get_session_processes();
        let running_by_pid: HashMap<u32, &RunningProcessSnapshot> =
            running_processes.iter().map(|p| (p.pid, p)).collect();
        let cpu_percent_by_pid = self.update_cpu_samples(&mut eng, &running_processes, now);
        let io_rates_by_pid = self.update_io_rates(&mut eng, &running_processes, now);

        eng.gpu_sample_counter = eng.gpu_sample_counter.wrapping_add(1);
        let need_gpu_sample = eng.was_game_mode_active
            || config_snapshot.freeze_high_vram_background_in_game
            || eng.gpu_sample_counter % 2 == 1;
        if need_gpu_sample {
            if let Some(ref mut gms) = eng.deps.gpu_monitor_service {
                let mut sampled = gms.sample();
                sampled.retain(|pid, _| running_by_pid.contains_key(pid));
                eng.last_gpu_usage_by_pid = sampled;
            }
        } else {
            eng.last_gpu_usage_by_pid
                .retain(|pid, _| running_by_pid.contains_key(pid));
        }

        {
            let mut s = lock_unpoisoned(&self.shared);
            s.known_start_times_by_pid.clear();
            for p in &running_processes {
                s.known_start_times_by_pid.insert(p.pid, p.start_time_utc);
            }
        }

        let mut evicted_pids = Vec::new();
        eng.throttled_by_pid.retain(|pid, state| {
            let alive_same = running_by_pid
                .get(pid)
                .is_some_and(|p| p.start_time_utc == state.start_time_utc);
            if !alive_same {
                evicted_pids.push(*pid);
            }
            alive_same
        });
        if !evicted_pids.is_empty() {
            let mut idx = lock_unpoisoned(&self.frozen_fast_index);
            for pid in evicted_pids {
                idx.remove_pid(pid);
            }
        }
        eng.boosted_games_by_pid.retain(|pid, state| {
            running_by_pid
                .get(pid)
                .is_some_and(|p| p.start_time_utc == state.start_time_utc)
        });

        let (mut active_games, hidden_games) =
            Self::detect_games(&running_processes, &all_games, &discord_db, &config_snapshot);

        if active_games.is_empty() && config_snapshot.auto_activate_on_d3d_fullscreen {
            if let Some(fg) = self.process_controller.get_foreground_window_info() {
                if fg.is_d3d_fullscreen
                    && fg.pid != self.process_controller.current_process_id()
                    && RulesEngine::is_eligible_fullscreen_game_candidate(
                        Some(&fg.process_name),
                        fg.executable_path.as_deref(),
                    )
                {
                        let norm = AppRule::normalize_process_name(Some(&fg.process_name));
                        let game_id = format!("d3d:{}", norm);
                        let dismissed = config_snapshot
                            .dismissed_suggested_games
                            .iter()
                            .any(|d| d.eq_ignore_ascii_case(&norm));
                        let disabled_id = config_snapshot
                            .disabled_discovered_game_ids
                            .iter()
                            .any(|d| d.eq_ignore_ascii_case(&game_id));
                        let disabled_known_game = all_games.iter().any(|g| {
                            !g.is_enabled
                                && (g.executable_path.as_deref().is_some_and(|p| {
                                    fg.executable_path
                                        .as_deref()
                                        .is_some_and(|fp| !p.trim().is_empty() && p.eq_ignore_ascii_case(fp))
                                }) || g.executable_names.iter().any(|e| e.eq_ignore_ascii_case(&norm)))
                        });
                        if !norm.is_empty() && !dismissed && !disabled_id && !disabled_known_game {
                            let display_name = fg
                                .executable_path
                                .as_deref()
                                .and_then(|p| Path::new(p).file_stem())
                                .and_then(|s| s.to_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| norm.clone());
                            let working_set_mb = running_by_pid
                                .get(&fg.pid)
                                .map(|p| p.working_set_mb)
                                .unwrap_or(0.0);
                            let profile = Self::lookup_game_profile(&config_snapshot, &game_id);
                            active_games.push(ActiveGameInfo {
                                game_id,
                                name: display_name,
                                source: GameSource::Direct3D,
                                pid: fg.pid,
                                process_name: norm,
                                executable_path: fg.executable_path,
                                has_visible_window: true,
                                working_set_mb,
                                profile,
                            });
                        }
                }
            }
        }

        let any_game_running = !active_games.is_empty() || force_mode;
        if !active_games.is_empty() {
            eng.last_active_games = active_games.clone();
        }
        let mut countdown_seconds: Option<i32> = None;
        let mut should_throttle = false;
        let mut effective_games_owned: Vec<ActiveGameInfo> = active_games.clone();

        if any_game_running {
            eng.grace_deadline_utc = None;
            should_throttle = true;

            if eng.was_game_mode_active
                && eng
                    .last_on_battery
                    .is_some_and(|prev| prev != is_on_battery)
            {
                if is_on_battery {
                    let pct_str = power_status
                        .battery_percent
                        .map(|p| format!(" ({}%)", p))
                        .unwrap_or_default();
                    self.log_external_message(&format!(
                        "Питание от батареи{}: применён экономичный профиль",
                        pct_str
                    ));
                } else {
                    self.log_external_message(
                        "Подключено питание от сети: возвращён игровой профиль",
                    );
                }
            }
            eng.last_on_battery = Some(is_on_battery);
        } else if eng.was_game_mode_active {
            if config_snapshot.restore_delay_seconds <= 0 {
                self.restore_all_internal(
                    &mut eng,
                    Some("Игра закрыта — фон восстановлен"),
                    config_snapshot.show_notifications,
                    &config_snapshot,
                );
            } else {
                let deadline = *eng.grace_deadline_utc.get_or_insert_with(|| {
                    now + chrono::Duration::seconds(config_snapshot.restore_delay_seconds as i64)
                });
                let remaining_secs = (deadline - now).num_milliseconds() as f64 / 1000.0;
                if remaining_secs > 0.0 {
                    should_throttle = true;
                    countdown_seconds = Some(remaining_secs.ceil().max(1.0) as i32);
                    if effective_games_owned.is_empty() && !eng.last_active_games.is_empty() {
                        effective_games_owned = eng.last_active_games.clone();
                    }
                } else {
                    self.restore_all_internal(
                        &mut eng,
                        Some("Игра закрыта — приоритет фоновых процессов восстановлен"),
                        config_snapshot.show_notifications,
                        &config_snapshot,
                    );
                    eng.grace_deadline_utc = None;
                }
            }
        }

        let effective = Self::resolve_effective_settings(
            &effective_games_owned,
            is_on_battery,
            &config_snapshot,
        );

        if should_throttle {
            if !eng.was_game_mode_active {
                self.on_enter_game_mode(
                    &mut eng,
                    &config_snapshot,
                    &effective_games_owned,
                    &effective,
                    now,
                );
                self.persist_recovery_state(&eng);
            } else {
                // Direct game A -> game B transition: finalize previous session and start a new one.
                if !effective_games_owned.is_empty() {
                    if let Some(ref prev_session) = eng.active_session {
                        let same_game = prev_session.game_id == "manual:forced"
                            || effective_games_owned
                                .iter()
                                .any(|cur| cur.game_id.eq_ignore_ascii_case(&prev_session.game_id));
                        if !same_game {
                            self.finalize_active_session(&mut eng);
                            let mut distinct_names = Vec::new();
                            let mut seen = HashSet::new();
                            for g in &effective_games_owned {
                                let name = g.name.trim();
                                if !name.is_empty() && seen.insert(name.to_lowercase()) {
                                    distinct_names.push(name.to_string());
                                }
                            }
                            let game_names = if distinct_names.is_empty() {
                                "Принудительный режим".to_string()
                            } else {
                                distinct_names.join(", ")
                            };
                            let primary_game = effective_games_owned.first();
                            let baseline_cpu = if eng.idle_bg_cpu_samples.is_empty() {
                                None
                            } else {
                                let sum: f64 = eng.idle_bg_cpu_samples.iter().sum();
                                let avg = sum / (eng.idle_bg_cpu_samples.len() as f64);
                                Some((avg * 10.0).round() / 10.0)
                            };
                            eng.active_session = Some(ActiveSessionAccumulator {
                                game_id: primary_game
                                    .map(|g| g.game_id.clone())
                                    .unwrap_or_else(|| "manual:forced".to_string()),
                                game_name: game_names,
                                started_at_utc: now,
                                peak_throttled_count: 0,
                                trimmed_peak_mb_by_pid: HashMap::new(),
                                cpu_sum: 0.0,
                                cpu_sample_ticks: 0,
                                standby_purge_count: 0,
                                offenders_by_name: HashMap::new(),
                                baseline_background_cpu_percent: baseline_cpu,
                                baseline_available_ram_mb: eng.idle_available_ram_mb,
                                avg_fps: None,
                                one_percent_low_fps: None,
                                stutter_count: 0,
                                ping_spike_interventions: 0,
                                stutter_culprits_by_name: HashMap::new(),
                            });
                        }
                    }
                }
                if !effective.stutter_blame_auto_throttle {
                    eng.stutter_auto_escalated_names.clear();
                    eng.stutter_hits_by_name.clear();
                }
                if self.reconcile_dynamic_game_settings(&mut eng, &config_snapshot, &effective) {
                    self.persist_recovery_state(&eng);
                }
            }
            self.reconcile_wallpaper_and_display(
                &mut eng,
                &running_processes,
                &config_snapshot,
                &effective,
            );
        }

        let mut suggested_game: Option<SuggestedGameInfo> = None;
        if should_throttle {
            eng.high_cpu_since_utc_by_pid.clear();
            eng.fullscreen_candidate_name = None;
            eng.fullscreen_candidate_since_utc = None;

            for game in &effective_games_owned {
                if let Some(prev) = eng.throttled_by_pid.remove(&game.pid) {
                    self.restore_tracked_process(&prev);
                }
            }

            self.apply_game_boosts(&mut eng, &effective_games_owned, &running_by_pid, &effective);
            self.apply_game_gpu_preferences(&eng, &effective_games_owned, &config_snapshot);
            self.apply_game_mode_throttling(
                &mut eng,
                &running_processes,
                &cpu_percent_by_pid,
                &effective_games_owned,
                &hidden_games,
                &all_games,
                &config_snapshot,
                &effective,
                mem_load,
                now,
            );
            self.apply_standby_purge_if_needed(&mut eng, &config_snapshot, avail_mem_mb, now);
            self.process_etw_tick(
                &mut eng,
                &running_processes,
                &cpu_percent_by_pid,
                &io_rates_by_pid,
                &effective_games_owned,
                &config_snapshot,
                &effective,
                now,
            );
            self.apply_network_qos_if_needed(&mut eng, &effective_games_owned, &effective);
            self.update_active_session_metrics(
                &mut eng,
                &running_processes,
                &cpu_percent_by_pid,
                &effective_games_owned,
            );

            if let Some(game_names) = eng.pending_enter_hud_toast.take() {
                if config_snapshot.show_hud_toast {
                    let throttled_count = eng.throttled_by_pid.len();
                    let frozen_count = eng
                        .throttled_by_pid
                        .values()
                        .filter(|t| t.is_suspended)
                        .count();
                    let ram_text = if avail_mem_mb >= 1024 {
                        format!("{:.1} ГБ", (avail_mem_mb as f64) / 1024.0)
                    } else {
                        format!("{} МБ", avail_mem_mb)
                    };
                    eng.pending_events.push(PendingMonitorEvent::HudToast(
                        format!("GameFocus · {}", game_names),
                        format!(
                            "Ограничено: {} · Заморожено: {} · Свободно: {} ОЗУ",
                            throttled_count, frozen_count, ram_text
                        ),
                        true,
                    ));
                }
            }
        } else {
            if let Some(ref etw) = eng.deps.etw_telemetry {
                if etw.is_active() {
                    etw.stop();
                }
            }
            eng.ping_guard_clamped_pids.clear();
            eng.ping_guard_clamped_exes.clear();
            eng.high_net_since_by_pid.clear();
            eng.last_etw_tick_utc = None;
            eng.live_fps = None;
            eng.live_one_percent_low_fps = None;
            eng.live_stutter_count = 0;

            if retry_due && !eng.was_game_mode_active {
                self.restore_system_settings(&mut eng, &config_snapshot);
            }
            self.record_idle_baseline(&mut eng, &running_processes, &cpu_percent_by_pid, avail_mem_mb);
            self.restore_all_boosted_games(&mut eng);
            if config_snapshot.pro_balance_enabled {
                self.apply_pro_balance_tick(
                    &mut eng,
                    &running_processes,
                    &running_by_pid,
                    &cpu_percent_by_pid,
                    &hidden_games,
                    &config_snapshot,
                    now,
                );
            } else {
                eng.high_cpu_since_utc_by_pid.clear();
                if !eng.throttled_by_pid.is_empty() {
                    self.restore_all_internal(
                        &mut eng,
                        Some("ProBalance выключен — процессы восстановлены"),
                        false,
                        &config_snapshot,
                    );
                }
            }

            suggested_game = self.detect_suggested_fullscreen_game(
                &mut eng,
                &config_snapshot,
                &all_games,
                now,
            );
        }

        self.persist_recovery_state(&eng);
        eng.was_game_mode_active = should_throttle;

        let snap = self.build_snapshot(
            &eng,
            &config_snapshot,
            force_mode,
            active_games,
            hidden_games,
            &running_processes,
            &cpu_percent_by_pid,
            mem_load,
            avail_mem_mb,
            power_status,
            &effective,
            countdown_seconds,
            None,
            suggested_game,
        );
        let events = std::mem::take(&mut eng.pending_events);
        drop(eng);
        self.emit_snapshot(&snap);
        self.flush_pending_events(events);
        snap
    }

    fn on_enter_game_mode(
        &self,
        eng: &mut EngineState,
        config: &AppConfig,
        active_games: &[ActiveGameInfo],
        effective: &EffectiveGameSettings,
        now: DateTime<Utc>,
    ) {
        let primary_game = active_games.first();
        let mut distinct_names = Vec::new();
        for g in active_games {
            if !distinct_names.contains(&g.name) {
                distinct_names.push(g.name.clone());
            }
        }
        let game_names = if distinct_names.is_empty() {
            "Принудительный режим".to_string()
        } else {
            distinct_names.join(", ")
        };

        self.log_external_message(&format!("Активирован игровой режим: {}", game_names));

        let baseline_cpu = if eng.idle_bg_cpu_samples.is_empty() {
            None
        } else {
            let sum: f64 = eng.idle_bg_cpu_samples.iter().sum();
            let avg = sum / (eng.idle_bg_cpu_samples.len() as f64);
            Some((avg * 10.0).round() / 10.0)
        };

        eng.last_etw_tick_utc = Some(now);
        eng.high_net_since_by_pid.clear();
        eng.ping_guard_clamped_pids.clear();
        eng.ping_guard_clamped_exes.clear();
        eng.live_fps = None;
        eng.live_one_percent_low_fps = None;
        eng.live_stutter_count = 0;
        eng.recent_stutters.clear();
        eng.stutter_hits_by_name.clear();
        eng.stutter_auto_escalated_names.clear();
        eng.pending_enter_hud_toast = Some(game_names.clone());

        if effective.ping_spike_guard_enabled || effective.stutter_blame_enabled {
            let game_pids: Vec<u32> = active_games.iter().map(|g| g.pid).collect();
            if let Some(ref etw) = eng.deps.etw_telemetry {
                if etw.start(
                    &game_pids,
                    effective.ping_spike_guard_enabled,
                    effective.stutter_blame_enabled,
                ) {
                    eng.etw_started_flags = Some((
                        effective.ping_spike_guard_enabled,
                        effective.stutter_blame_enabled,
                    ));
                }
            }
        }

        eng.active_session = Some(ActiveSessionAccumulator {
            game_id: primary_game
                .map(|g| g.game_id.clone())
                .unwrap_or_else(|| "manual:forced".to_string()),
            game_name: game_names.clone(),
            started_at_utc: now,
            peak_throttled_count: 0,
            trimmed_peak_mb_by_pid: HashMap::new(),
            cpu_sum: 0.0,
            cpu_sample_ticks: 0,
            standby_purge_count: 0,
            offenders_by_name: HashMap::new(),
            baseline_background_cpu_percent: baseline_cpu,
            baseline_available_ram_mb: eng.idle_available_ram_mb,
            avg_fps: None,
            one_percent_low_fps: None,
            stutter_count: 0,
            ping_spike_interventions: 0,
            stutter_culprits_by_name: HashMap::new(),
        });

        let _ = self.reconcile_dynamic_game_settings(eng, config, effective);

        if config.purge_standby_memory_enabled || effective.smart_trim_enabled {
            if let Some(ref sms) = eng.deps.standby_memory_service {
                if let Some(pages) = sms.combine_physical_memory() {
                    if pages >= 256 {
                        let mb = (pages as f64) * 4096.0 / (1024.0 * 1024.0);
                        self.log_external_message(&format!(
                            "ОЗУ: объединено {:.1} МБ дублирующихся страниц",
                            mb
                        ));
                    }
                }
            }
        }

        if config.show_notifications {
            eng.pending_events.push(PendingMonitorEvent::Notification(
                "GameFocus: игровой режим".to_string(),
                format!("Активно: {}", game_names),
            ));
        }
    }

    fn reconcile_dynamic_game_settings(
        &self,
        eng: &mut EngineState,
        config: &AppConfig,
        effective: &EffectiveGameSettings,
    ) -> bool {
        let mut recovery_dirty = false;

        if let Some(ref pps) = eng.deps.power_plan_service {
            let target_guid = effective
                .power_plan_guid
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            if effective.switch_power_plan {
                if let Some(guid) = target_guid {
                    let already_applied = eng
                        .applied_power_plan_guid
                        .as_deref()
                        .is_some_and(|g| g.eq_ignore_ascii_case(guid));
                    if !already_applied {
                        let base_plan = eng
                            .original_power_plan_guid
                            .clone()
                            .or_else(|| pps.get_active_plan());
                        if let Some(orig) = base_plan {
                            if orig.eq_ignore_ascii_case(guid) {
                                if eng.original_power_plan_guid.is_some() && pps.set_active_plan(&orig) {
                                    eng.original_power_plan_guid = None;
                                    eng.applied_power_plan_guid = None;
                                    recovery_dirty = true;
                                }
                            } else if pps.set_active_plan(guid) {
                                eng.original_power_plan_guid = Some(orig);
                                eng.applied_power_plan_guid = Some(guid.to_string());
                                recovery_dirty = true;
                                self.log_external_message("Схема питания переключена по профилю игры");
                            }
                        }
                    }
                }
            } else if eng.original_power_plan_guid.as_deref().is_some_and(|orig| pps.set_active_plan(orig)) {
                eng.original_power_plan_guid = None;
                eng.applied_power_plan_guid = None;
                recovery_dirty = true;
                self.log_external_message("Схема питания восстановлена");
            }
        }

        if let Some(ref mut trs) = eng.deps.timer_resolution_service {
            if effective.high_timer_resolution {
                if !trs.is_active() && trs.enable_high_resolution() {
                    self.log_external_message("Таймер системы переведён в режим 0,5 мс");
                }
            } else if trs.is_active() {
                trs.restore();
            }
        }

        if let Some(ref dnd) = eng.deps.dnd_service {
            if effective.enable_do_not_disturb {
                if eng.original_toast_enabled.is_none() {
                    eng.original_toast_enabled = dnd.enable_do_not_disturb();
                    if eng.original_toast_enabled.is_some() {
                        recovery_dirty = true;
                        self.log_external_message("Включён режим «Не беспокоить» для уведомлений");
                    }
                }
            } else if eng.original_toast_enabled.is_some() && dnd.restore(eng.original_toast_enabled) {
                eng.original_toast_enabled = None;
                recovery_dirty = true;
                self.log_external_message("Режим уведомлений восстановлен");
            }
        }

        if let Some(ref wsc) = eng.deps.windows_services_control {
            if effective.pause_windows_update {
                let has_wu = eng
                    .stopped_update_services
                    .iter()
                    .any(|s| !s.eq_ignore_ascii_case("WSearch"));
                if !has_wu {
                    let stopped = wsc.pause_update_services();
                    if !stopped.is_empty() {
                        let joined = stopped.join(", ");
                        for s in stopped {
                            if !eng
                                .stopped_update_services
                                .iter()
                                .any(|x| x.eq_ignore_ascii_case(&s))
                            {
                                eng.stopped_update_services.push(s);
                            }
                        }
                        recovery_dirty = true;
                        self.log_external_message(&format!(
                            "Приостановлены службы обновлений: {}",
                            joined
                        ));
                    }
                }
            } else {
                let wu_services: Vec<String> = eng
                    .stopped_update_services
                    .iter()
                    .filter(|s| !s.eq_ignore_ascii_case("WSearch"))
                    .cloned()
                    .collect();
                if !wu_services.is_empty() {
                    let pending = wsc.restore_services(&wu_services);
                    eng.stopped_update_services.retain(|name| name.eq_ignore_ascii_case("WSearch"));
                    recovery_dirty |= pending.len() < wu_services.len();
                    eng.stopped_update_services.extend(pending);
                }
            }

            if effective.pause_windows_search {
                let has_wsearch = eng
                    .stopped_update_services
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case("WSearch"));
                if !has_wsearch {
                    let stopped = wsc.pause_search_indexer();
                    if !stopped.is_empty() {
                        for s in stopped {
                            if !eng
                                .stopped_update_services
                                .iter()
                                .any(|x| x.eq_ignore_ascii_case(&s))
                            {
                                eng.stopped_update_services.push(s);
                            }
                        }
                        recovery_dirty = true;
                        self.log_external_message("Индексация Windows Search приостановлена");
                    }
                }
            } else {
                let search_services: Vec<String> = eng
                    .stopped_update_services
                    .iter()
                    .filter(|s| s.eq_ignore_ascii_case("WSearch"))
                    .cloned()
                    .collect();
                if !search_services.is_empty() {
                    let pending = wsc.restore_services(&search_services);
                    eng.stopped_update_services.retain(|name| !name.eq_ignore_ascii_case("WSearch"));
                    recovery_dirty |= pending.len() < search_services.len();
                    eng.stopped_update_services.extend(pending);
                }
            }
        }

        if let Some(ref dc) = eng.deps.defender_control {
            if config.defer_defender_scan_in_game {
                if !eng.defender_disabled_by_us && !eng.defender_defer_attempted {
                    eng.defender_defer_attempted = true;
                    if dc.defer_scheduled_scan() {
                        eng.defender_disabled_by_us = true;
                        recovery_dirty = true;
                        self.log_external_message("Плановая проверка Защитника Windows отложена");
                    }
                }
            } else {
                eng.defender_defer_attempted = false;
                if eng.defender_disabled_by_us && dc.restore_scheduled_scan(true) {
                    eng.defender_disabled_by_us = false;
                    recovery_dirty = true;
                    self.log_external_message("Плановая проверка Защитника Windows восстановлена");
                }
            }
        }

        if let Some(ref mut tc) = eng.deps.torrent_control_service {
            if config.torrent_control_enabled {
                if !tc.is_controlled() && tc.engage(config) {
                    recovery_dirty = true;
                    self.log_external_message("Торрент-клиент переведён в игровой режим");
                }
            } else if tc.is_controlled() && tc.restore(config) {
                recovery_dirty = true;
                self.log_external_message("Состояние торрент-клиента восстановлено");
            }
        }

        recovery_dirty
    }

    fn reconcile_wallpaper_and_display(
        &self,
        eng: &mut EngineState,
        running_processes: &[RunningProcessSnapshot],
        config: &AppConfig,
        effective: &EffectiveGameSettings,
    ) {
        let Some(wd) = eng.deps.wallpaper_display_service else {
            return;
        };

        if effective.pause_live_wallpapers {
            if !eng.wallpaper_pause_state.is_active() {
                let paused = wd.pause_live_wallpapers(running_processes);
                if paused.is_active() {
                    eng.wallpaper_pause_state = paused;
                    self.log_external_message("Живые обои поставлены на паузу");
                }
            }
        } else if eng.wallpaper_pause_state.is_active() {
            eng.wallpaper_pause_state = wd.resume_live_wallpapers(&eng.wallpaper_pause_state);
        }

        let want_hz = config.maximize_display_refresh_rate_in_game;
        let want_single = config.disable_secondary_monitors_in_game;
        if want_hz || want_single {
            let need_hz = want_hz && eng.display_apply_result.applied_hz.is_none();
            let need_single = want_single && !eng.display_apply_result.secondary_disabled;
            let probe_key = (want_hz, want_single);
            if (need_hz || need_single) && eng.display_probe_key != Some(probe_key) {
                eng.display_probe_key = Some(probe_key);
                let res = wd.apply_display_settings(need_hz, need_single);
                if let Some(hz) = res.applied_hz {
                    if eng.display_apply_result.original_hz.is_none() {
                        eng.display_apply_result.original_hz = res.original_hz;
                    }
                    eng.display_apply_result.applied_hz = Some(hz);
                    self.log_external_message(&format!(
                        "Частота обновления экрана повышена до {} Гц",
                        hz
                    ));
                }
                if res.secondary_disabled {
                    eng.display_apply_result.secondary_disabled = true;
                    eng.display_apply_result.original_topology = res.original_topology;
                    self.log_external_message("Дополнительные мониторы отключены на время игры");
                }
            }
            if !want_single && eng.display_apply_result.secondary_disabled {
                let res = wd.restore_display_settings_detailed(
                    None,
                    true,
                    eng.display_apply_result.original_topology,
                );
                if res.topology_restored {
                    eng.display_apply_result.secondary_disabled = false;
                    eng.display_apply_result.original_topology = None;
                    eng.display_restore_failures = 0;
                    self.log_external_message("Дополнительные мониторы включены обратно");
                } else {
                    eng.display_restore_failures = eng.display_restore_failures.saturating_add(1);
                    if eng.display_restore_failures >= 3 {
                        eng.display_apply_result.secondary_disabled = false;
                        eng.display_apply_result.original_topology = None;
                        eng.display_restore_failures = 0;
                        self.log_external_message(
                            "Не удалось восстановить дополнительные мониторы (возможно, отключены)",
                        );
                    }
                }
            }
            if !want_hz && eng.display_apply_result.original_hz.is_some() {
                let res = wd.restore_display_settings_detailed(
                    eng.display_apply_result.original_hz,
                    false,
                    None,
                );
                if res.hz_restored {
                    eng.display_apply_result.original_hz = None;
                    eng.display_apply_result.applied_hz = None;
                    self.log_external_message("Исходная частота обновления экрана восстановлена");
                }
            }
        } else {
            eng.display_probe_key = None;
            let previous = eng.display_apply_result;
            if previous.is_managed() {
                let res = wd.restore_display_settings_detailed(
                    previous.original_hz,
                    previous.secondary_disabled,
                    previous.original_topology,
                );
                if res.topology_restored {
                    eng.display_apply_result.secondary_disabled = false;
                    eng.display_apply_result.original_topology = None;
                    eng.display_restore_failures = 0;
                } else if previous.secondary_disabled {
                    eng.display_restore_failures = eng.display_restore_failures.saturating_add(1);
                    if eng.display_restore_failures >= 3 {
                        eng.display_apply_result.secondary_disabled = false;
                        eng.display_apply_result.original_topology = None;
                        eng.display_restore_failures = 0;
                        self.log_external_message(
                            "Не удалось восстановить дополнительные мониторы (возможно, отключены)",
                        );
                    }
                }
                if res.hz_restored {
                    eng.display_apply_result.original_hz = None;
                    eng.display_apply_result.applied_hz = None;
                }
            }
        }
    }

    fn apply_game_boosts(
        &self,
        eng: &mut EngineState,
        active_games: &[ActiveGameInfo],
        running_by_pid: &HashMap<u32, &RunningProcessSnapshot>,
        effective: &EffectiveGameSettings,
    ) {
        let want_priority = effective.boost_game_priority;

        if !want_priority {
            self.restore_all_boosted_games(eng);
            return;
        }

        let active_pids: HashSet<u32> = active_games.iter().map(|g| g.pid).collect();
        let to_restore: Vec<u32> = eng
            .boosted_games_by_pid
            .keys()
            .copied()
            .filter(|pid| !active_pids.contains(pid))
            .collect();
        for pid in to_restore {
            self.restore_single_boosted_game(eng, pid);
        }

        for game in active_games {
            let Some(game_snap) = running_by_pid.get(&game.pid) else {
                // Skip exited game PIDs retained during the grace period.
                continue;
            };
            if self.process_restore_pending(game.pid, game_snap.start_time_utc)
                || ProtectedProcesses::is_hard_protected(&game.process_name)
            {
                continue;
            }
            if let Some(existing) = eng.boosted_games_by_pid.get(&game.pid) {
                if existing.applied_priority_boost == want_priority {
                    continue;
                }
                self.restore_single_boosted_game(eng, game.pid);
            }

            let boost = self.process_controller.apply_game_boost(
                game.pid,
                game_snap.start_time_utc,
                want_priority,
            );
            if !boost.success {
                continue;
            }
            eng.boosted_games_by_pid.insert(
                game.pid,
                BoostedGameState {
                    pid: game.pid,
                    start_time_utc: game_snap.start_time_utc,
                    original_priority_class: boost.original_priority_class,
                    original_power_throttling: boost.original_power_throttling,
                    applied_priority_boost: want_priority,
                },
            );
        }
    }

    fn apply_game_gpu_preferences(
        &self,
        eng: &EngineState,
        active_games: &[ActiveGameInfo],
        config: &AppConfig,
    ) {
        if !config.prefer_high_perf_gpu_for_games {
            return;
        }
        let Some(ref gpu) = eng.deps.gpu_preference_service else {
            return;
        };
        for game in active_games {
            if let Some(exe) = game.executable_path.as_deref().filter(|s| !s.trim().is_empty()) {
                if gpu.prefer_high_performance_if_unset(exe) {
                    self.log_external_message(&format!(
                        "Назначен высокопроизводительный GPU для {}",
                        game.name
                    ));
                }
            }
        }
    }

    fn is_safe_game_directory(dir: &str) -> bool {
        let trimmed = dir.trim().trim_end_matches(['\\', '/']);
        if trimmed.len() <= 3 {
            return false;
        }
        let lower = trimmed.to_lowercase();
        !matches!(
            lower.as_str(),
            "c:\\windows"
                | "c:\\windows\\system32"
                | "c:\\windows\\syswow64"
                | "c:\\program files"
                | "c:\\program files (x86)"
        )
    }

    fn collect_active_game_dirs(
        active_games: &[ActiveGameInfo],
        hidden_games: &[ActiveGameInfo],
        all_games: &[GameEntry],
        running_processes: &[RunningProcessSnapshot],
    ) -> Vec<String> {
        let mut active_game_dirs = Vec::new();
        let mut seen_dirs = HashSet::new();
        let running_by_pid: HashMap<u32, &RunningProcessSnapshot> =
            running_processes.iter().map(|p| (p.pid, p)).collect();

        let mut push_dir = |dir: &str| {
            if Self::is_safe_game_directory(dir) && seen_dirs.insert(dir.to_lowercase()) {
                active_game_dirs.push(dir.to_string());
            }
        };

        for ag in active_games.iter().chain(hidden_games.iter()) {
            if let Some(game) = all_games
                .iter()
                .find(|g| g.id.eq_ignore_ascii_case(&ag.game_id))
            {
                if let Some(ref dir) = game.install_directory {
                    push_dir(dir);
                }
            }
            let exe_opt = ag
                .executable_path
                .as_deref()
                .or_else(|| running_by_pid.get(&ag.pid).and_then(|p| p.executable_path.as_deref()));
            if let Some(exe) = exe_opt {
                if let Some(parent) = Path::new(exe).parent() {
                    let parent_str = parent.to_string_lossy();
                    push_dir(&parent_str);
                }
            }
        }

        active_game_dirs
    }

    fn collect_game_tree_pids(
        running_processes: &[RunningProcessSnapshot],
        seed_game_pids: &HashSet<u32>,
    ) -> HashSet<u32> {
        let by_pid: HashMap<u32, &RunningProcessSnapshot> =
            running_processes.iter().map(|p| (p.pid, p)).collect();
        let mut result = seed_game_pids.clone();
        for p in running_processes {
            if p.pid <= 4 || result.contains(&p.pid) {
                continue;
            }
            let mut cursor_pid = p.pid;
            for _ in 0..8 {
                let Some(cur) = by_pid.get(&cursor_pid) else {
                    break;
                };
                let ppid = cur.parent_pid;
                if ppid <= 4 || ppid == cursor_pid {
                    break;
                }
                if let Some(parent_snap) = by_pid.get(&ppid) {
                    if let (Some(p_start), Some(c_start)) =
                        (parent_snap.start_time_utc, cur.start_time_utc)
                    {
                        if p_start > c_start {
                            break;
                        }
                    }
                    if seed_game_pids.contains(&ppid) {
                        result.insert(p.pid);
                        break;
                    }
                } else {
                    break;
                }
                cursor_pid = ppid;
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_game_mode_throttling(
        &self,
        eng: &mut EngineState,
        running_processes: &[RunningProcessSnapshot],
        cpu_percent_by_pid: &HashMap<u32, f64>,
        active_games: &[ActiveGameInfo],
        hidden_games: &[ActiveGameInfo],
        all_games: &[GameEntry],
        config: &AppConfig,
        effective: &EffectiveGameSettings,
        system_mem_load: i32,
        now: DateTime<Utc>,
    ) {
        let mut seed_game_pids: HashSet<u32> = active_games.iter().map(|g| g.pid).collect();
        for hg in hidden_games {
            seed_game_pids.insert(hg.pid);
        }
        let active_game_pids = Self::collect_game_tree_pids(running_processes, &seed_game_pids);
        let active_game_dirs =
            Self::collect_active_game_dirs(active_games, hidden_games, all_games, running_processes);

        let mut per_game_rules: Vec<AppRule> = Vec::new();
        for ag in active_games {
            for (k, rules) in &config.per_game_rules {
                if k.eq_ignore_ascii_case(&ag.game_id) {
                    per_game_rules.extend(rules.clone());
                }
            }
        }

        let foreground_pid = if config.unthrottle_foreground_app {
            self.process_controller.get_foreground_process_id()
        } else {
            None
        };
        let foreground_name: Option<String> = foreground_pid.and_then(|fg| {
            if active_game_pids.contains(&fg) {
                None
            } else {
                running_processes
                    .iter()
                    .find(|p| p.pid == fg)
                    .map(|p| AppRule::normalize_process_name(Some(&p.process_name)))
                    .filter(|s| !s.is_empty())
            }
        });

        // Collect all normalized process names with at least one active WASAPI audio/capture session,
        // protecting multi-process apps (e.g. Chrome/Edge/Electron tabs & audio utility subprocesses).
        let active_audio_names: HashSet<String> = running_processes
            .iter()
            .filter(|p| p.is_playing_audio)
            .map(|p| AppRule::normalize_process_name(Some(&p.process_name)))
            .filter(|s| !s.is_empty())
            .collect();

        let lower_io = effective.lower_background_io_priority;
        let lower_mem = effective.lower_background_memory_priority;
        let cpu_set_ids = if effective.isolate_background_cpu_sets
            && !eng.deps.cpu_topology.background_cpu_set_ids.is_empty()
        {
            Some(eng.deps.cpu_topology.background_cpu_set_ids.clone())
        } else {
            None
        };

        let should_periodic_trim = effective.smart_trim_enabled
            && system_mem_load >= config.smart_trim_memory_threshold_percent;
        let should_initial_trim = effective.smart_trim_enabled
            && (config.smart_trim_on_game_start
                || system_mem_load >= config.smart_trim_memory_threshold_percent);
        let work_freeze_tree = if effective.work_to_game_freeze {
            RulesEngine::compute_work_freeze_tree_groups(
                running_processes,
                &active_game_pids,
                &active_game_dirs,
                self.process_controller.current_process_id(),
                config,
                Some(&per_game_rules),
                &active_audio_names,
            )
        } else {
            Default::default()
        };

        // Reconcile any PIDs already resumed immediately via the EVENT_SYSTEM_FOREGROUND fast hook,
        // prune dead PIDs from the fast index, and collect recently Alt-Tab-unfrozen app names.
        let alive_pids: HashSet<u32> = running_processes.iter().map(|p| p.pid).collect();
        eng.session_exempt_pids.retain(|pid| alive_pids.contains(pid));

        let (fast_resumed_to_restore, recently_unfrozen_names) = {
            let mut idx = lock_unpoisoned(&self.frozen_fast_index);
            let live_identities: HashMap<_, _> = running_processes
                .iter()
                .map(|p| (p.pid, p.start_time_utc))
                .collect();
            let stale_pids: Vec<_> = idx.suspended.iter()
                .filter(|(pid, (_, start_time))| live_identities.get(pid) != Some(&Some(*start_time)))
                .map(|(&pid, _)| pid)
                .collect();
            for pid in stale_pids {
                idx.remove_pid(pid);
            }
            idx.window_groups = running_processes.iter().filter(|p| p.has_visible_window)
                .filter_map(|p| Some((p.pid, (work_freeze_tree.visible_windows.get(&p.pid)?.clone(), p.start_time_utc?))))
                .collect();
            let foreground_group = foreground_pid.and_then(|pid| {
                work_freeze_tree.visible_windows.get(&pid)
                    .or_else(|| work_freeze_tree.eligible_processes.get(&pid))
            });
            if let Some(fg_name) = foreground_group.or(foreground_name.as_ref()) {
                idx.keep_group_awake(fg_name, now);
            }
            let drained: Vec<u32> = idx.fast_resumed_pids.drain().collect();
            let recent = idx.recently_unfrozen_names(now);
            (drained, recent)
        };

        for pid in fast_resumed_to_restore {
            if let Some(state) = eng.throttled_by_pid.remove(&pid) {
                self.restore_tracked_process_internal(&state, false);
            }
        }

        let mut newly_throttled = 0usize;

        for proc_snap in running_processes {
            if self.process_restore_pending(proc_snap.pid, proc_snap.start_time_utc) {
                continue;
            }
            let cpu_pct = cpu_percent_by_pid.get(&proc_snap.pid).copied().unwrap_or(0.0);

            if eng.session_exempt_pids.contains(&proc_snap.pid) {
                if let Some(ex_state) = eng.throttled_by_pid.remove(&proc_snap.pid) {
                    self.restore_tracked_process(&ex_state);
                }
                continue;
            }

            let is_fg_match = (foreground_pid == Some(proc_snap.pid)
                && !active_game_pids.contains(&proc_snap.pid))
                || (foreground_name
                    .as_deref()
                    .is_some_and(|fg_n| fg_n == proc_snap.process_name)
                    && !active_game_pids.contains(&proc_snap.pid));
            let is_unfrozen_group = work_freeze_tree.eligible_processes.get(&proc_snap.pid)
                .is_some_and(|group| recently_unfrozen_names.contains(group));
            if is_fg_match || is_unfrozen_group {
                if let Some(fg_state) = eng.throttled_by_pid.remove(&proc_snap.pid) {
                    self.restore_tracked_process(&fg_state);
                }
                continue;
            }

            let decision = RulesEngine::resolve_decision(
                proc_snap,
                config,
                &active_game_pids,
                &active_game_dirs,
                self.process_controller.current_process_id(),
                effective.profile_mode,
                Some(&per_game_rules),
                effective.override_default_action,
                &active_audio_names,
                effective.work_to_game_freeze,
                effective.pause_background_updaters,
                &recently_unfrozen_names,
            );
            let mut target_action = decision.action;
            let mut reason_tag = decision.reason_tag.clone();

            if let Some(group_root) = work_freeze_tree.eligible_processes.get(&proc_snap.pid) {
                let has_explicit_rule = per_game_rules
                    .iter()
                    .chain(config.rules.iter())
                    .any(|r| {
                        AppRule::normalize_process_name(Some(&r.process_name))
                            == proc_snap.process_name
                    });
                if !has_explicit_rule && !recently_unfrozen_names.contains(group_root) {
                    target_action = ThrottleAction::Suspend;
                    if reason_tag != "Апдейтер" {
                        reason_tag = "Work Freeze".to_string();
                    }
                }
            }
            let freeze_group_key = work_freeze_tree.eligible_processes
                .get(&proc_snap.pid)
                .map(String::as_str)
                .unwrap_or(&proc_snap.process_name);

            let in_active_game_dir = proc_snap.executable_path.as_deref().is_some_and(|p| {
                !p.trim().is_empty()
                    && active_game_dirs
                        .iter()
                        .any(|dir| RulesEngine::is_path_inside_directory(p, dir))
            });
            let is_hard_protected = active_game_pids.contains(&proc_snap.pid)
                || in_active_game_dir
                || proc_snap.pid == self.process_controller.current_process_id()
                || ProtectedProcesses::is_hard_protected(&proc_snap.process_name)
                || (config.skip_audio_playing_processes
                    && (proc_snap.is_playing_audio
                        || active_audio_names.contains(&proc_snap.process_name)));
            let is_explicit_whitelist = per_game_rules
                .iter()
                .chain(config.rules.iter())
                .any(|r| {
                    r.action == ThrottleAction::Ignore
                        && AppRule::normalize_process_name(Some(&r.process_name))
                            == proc_snap.process_name
                });

            if eng.ping_guard_clamped_pids.contains(&proc_snap.pid) {
                if is_hard_protected || is_explicit_whitelist {
                    eng.ping_guard_clamped_pids.remove(&proc_snap.pid);
                    eng.ping_guard_clamped_exes.remove(&proc_snap.process_name);
                } else if target_action != ThrottleAction::Suspend {
                    target_action = ThrottleAction::Idle;
                    reason_tag = "Ping Guard".to_string();
                }
            }

            if eng
                .stutter_auto_escalated_names
                .contains(&proc_snap.process_name)
                && !is_hard_protected
                && !is_explicit_whitelist
            {
                let stutter_action =
                    if proc_snap.session_id == 0 && config.stutter_blame_auto_action == ThrottleAction::Suspend {
                        ThrottleAction::Idle
                    } else {
                        config.stutter_blame_auto_action
                    };
                if stutter_action != ThrottleAction::Ignore && target_action != ThrottleAction::Suspend
                {
                    target_action = stutter_action;
                    reason_tag = "Stutter Guard".to_string();
                }
            }

            let already_vram_frozen = eng
                .throttled_by_pid
                .get(&proc_snap.pid)
                .is_some_and(|t| t.is_suspended && t.reason_tag == "GPU/VRAM");

            if effective.freeze_high_vram_background
                && proc_snap.session_id != 0
                && !is_hard_protected
                && !is_explicit_whitelist
                && !recently_unfrozen_names.contains(&proc_snap.process_name)
                && target_action != ThrottleAction::Suspend
            {
                if let Some(gpu) = eng.last_gpu_usage_by_pid.get(&proc_snap.pid) {
                    let threshold_mb = config.vram_freeze_threshold_mb.max(50) as f64;
                    if gpu.vram_mb >= threshold_mb
                        || (gpu.vram_mb >= 50.0 && gpu.gpu_percent >= 5.0)
                        || (already_vram_frozen && gpu.vram_mb >= 50.0)
                    {
                        target_action = ThrottleAction::Suspend;
                        reason_tag = "GPU/VRAM".to_string();
                    }
                } else if already_vram_frozen {
                    target_action = ThrottleAction::Suspend;
                    reason_tag = "GPU/VRAM".to_string();
                }
            }

            // Windows must be able to activate the window before the foreground hook can
            // resume its suspended helpers. Keep the window owner responsive.
            if target_action == ThrottleAction::Suspend
                && config.unthrottle_foreground_app
                && proc_snap.has_visible_window
            {
                target_action = ThrottleAction::Idle;
                reason_tag.clear();
            }

            if target_action == ThrottleAction::Ignore {
                if let Some(existing) = eng.throttled_by_pid.remove(&proc_snap.pid) {
                    self.restore_tracked_process(&existing);
                }
                continue;
            }

            let eff_lower_io =
                lower_io || reason_tag == "Ping Guard" || reason_tag == "Stutter Guard";

            if let Some(tracked) = eng.throttled_by_pid.get_mut(&proc_snap.pid) {
                tracked.working_set_mb = proc_snap.working_set_mb;
                tracked.executable_path = proc_snap.executable_path.clone();
                tracked.cpu_percent = cpu_pct;

                let options_changed = tracked.applied_action != target_action
                    || tracked.is_pro_balance
                    || tracked.memory_priority_lowered != lower_mem
                    || tracked.reason_tag != reason_tag
                    || (target_action != ThrottleAction::Suspend
                        && (tracked.io_priority_lowered != eff_lower_io
                            || tracked.cpu_sets_restricted != cpu_set_ids.is_some()));

                if options_changed {
                    let mut idx = lock_unpoisoned(&self.frozen_fast_index);
                    if idx.fast_resumed_pids.contains(&proc_snap.pid) {
                        continue;
                    }
                    let unfrozen_for_alt_tab = target_action == ThrottleAction::Suspend
                        && (recently_unfrozen_names.contains(&proc_snap.process_name)
                            || recently_unfrozen_names.contains(freeze_group_key)
                            || idx
                                .alt_tab_unfrozen_until_by_name
                                .get(freeze_group_key)
                                .is_some_and(|until| now < *until));
                    let apply_action = if unfrozen_for_alt_tab {
                        ThrottleAction::Idle
                    } else {
                        target_action
                    };
                    let known_orig_cpu_sets = if tracked.cpu_sets_modified {
                        Some(tracked.original_cpu_set_ids.clone())
                    } else {
                        None
                    };
                    let reapplied = self.process_controller.apply_throttle(
                        proc_snap.pid,
                        &ThrottleOptions {
                            expected_start_time_utc: proc_snap.start_time_utc,
                            action: apply_action,
                            lower_io_priority: eff_lower_io,
                            lower_memory_priority: lower_mem,
                            restrict_cpu_set_ids: cpu_set_ids.clone(),
                            known_original_memory_priority: tracked.original_memory_priority,
                            known_original_cpu_set_ids: known_orig_cpu_sets,
                        },
                        (tracked.original_priority_class != 0)
                            .then_some(tracked.original_priority_class),
                        tracked.original_power_throttling,
                        tracked.original_io_priority,
                        tracked.is_suspended,
                    );

                    if reapplied.success {
                        tracked.applied_action = apply_action;
                        tracked.applied_priority_class = reapplied.applied_priority_class;
                        tracked.original_priority_class = reapplied.original_priority_class;
                        tracked.original_power_throttling = reapplied.original_power_throttling;
                        tracked.original_io_priority = reapplied.original_io_priority;
                        tracked.original_memory_priority = reapplied.original_memory_priority;
                        if let Some(orig_sets) = reapplied.original_cpu_set_ids {
                            tracked.original_cpu_set_ids = orig_sets;
                            tracked.cpu_sets_modified = reapplied.cpu_sets_restricted
                                || tracked.cpu_sets_modified;
                        } else if !reapplied.cpu_sets_restricted {
                            tracked.original_cpu_set_ids.clear();
                            tracked.cpu_sets_modified = false;
                        }
                        if reapplied.cpu_sets_restricted {
                            tracked.cpu_sets_modified = true;
                        }
                        tracked.eco_qos_enabled = reapplied.eco_qos_enabled;
                        tracked.io_priority_lowered = reapplied.io_priority_lowered;
                        tracked.memory_priority_lowered = reapplied.memory_priority_lowered;
                        tracked.cpu_sets_restricted = reapplied.cpu_sets_restricted;
                        tracked.is_suspended = reapplied.is_suspended;
                        tracked.is_pro_balance = false;
                        tracked.reason_tag = reason_tag.clone();

                        if reapplied.is_suspended {
                            idx.insert_suspended(proc_snap, freeze_group_key);
                        } else {
                            idx.remove_pid(proc_snap.pid);
                        }
                    }
                }

                let force_work_freeze_trim = effective.smart_trim_enabled
                    && tracked.is_suspended
                    && tracked.reason_tag == "Work Freeze"
                    && tracked.last_trim_utc.is_none();

                let should_trim_now = if tracked.is_suspended {
                    (should_initial_trim || force_work_freeze_trim) && tracked.last_trim_utc.is_none()
                } else if tracked.last_trim_utc.is_none() {
                    should_initial_trim
                } else {
                    should_periodic_trim
                        && proc_snap.working_set_mb >= 64.0
                        && tracked
                            .last_trim_utc
                            .is_some_and(|t| (now - t).num_seconds() >= 300)
                };

                if should_trim_now {
                    tracked.last_trim_utc = Some(now);
                    let freed = self
                        .process_controller
                        .trim_working_set(proc_snap.pid, proc_snap.start_time_utc);
                    if freed > 0.0 {
                        if let Some(ref mut sess) = eng.active_session {
                            let entry = sess
                                .trimmed_peak_mb_by_pid
                                .entry(proc_snap.pid)
                                .or_insert(0.0);
                            if freed > *entry {
                                *entry = freed;
                            }
                        }
                    }
                }

                continue;
            }

            let mut suspension_index = (target_action == ThrottleAction::Suspend)
                .then(|| lock_unpoisoned(&self.frozen_fast_index));
            if let Some(idx) = suspension_index.as_ref() {
                let unfrozen_now = idx.fast_resumed_pids.contains(&proc_snap.pid)
                    || idx
                        .alt_tab_unfrozen_until_by_name
                        .get(freeze_group_key)
                        .is_some_and(|until| now < *until);
                if unfrozen_now {
                    continue;
                }
            }

            let applied = self.process_controller.apply_throttle(
                proc_snap.pid,
                &ThrottleOptions {
                    expected_start_time_utc: proc_snap.start_time_utc,
                    action: target_action,
                    lower_io_priority: eff_lower_io,
                    lower_memory_priority: lower_mem,
                    restrict_cpu_set_ids: cpu_set_ids.clone(),
                    known_original_memory_priority: None,
                    known_original_cpu_set_ids: None,
                },
                None,
                None,
                None,
                false,
            );

            if !applied.success {
                continue;
            }

            if let Some(mut idx) = suspension_index.take() {
                if applied.is_suspended {
                    idx.insert_suspended(proc_snap, freeze_group_key);
                }
            }

            let mut state = TrackedThrottleState {
                pid: proc_snap.pid,
                process_name: proc_snap.process_name.clone(),
                executable_path: proc_snap.executable_path.clone(),
                start_time_utc: proc_snap.start_time_utc,
                original_priority_class: applied.original_priority_class,
                original_power_throttling: applied.original_power_throttling,
                original_io_priority: applied.original_io_priority,
                original_memory_priority: applied.original_memory_priority,
                original_cpu_set_ids: applied.original_cpu_set_ids.unwrap_or_default(),
                cpu_sets_modified: applied.cpu_sets_restricted,
                applied_priority_class: applied.applied_priority_class,
                applied_action: target_action,
                eco_qos_enabled: applied.eco_qos_enabled,
                io_priority_lowered: applied.io_priority_lowered,
                memory_priority_lowered: applied.memory_priority_lowered,
                cpu_sets_restricted: applied.cpu_sets_restricted,
                is_suspended: applied.is_suspended,
                is_pro_balance: false,
                reason_tag,
                cpu_percent: cpu_pct,
                working_set_mb: proc_snap.working_set_mb,
                last_trim_utc: None,
                low_cpu_since_utc: None,
            };

            let force_work_freeze_trim = effective.smart_trim_enabled
                && state.is_suspended
                && state.reason_tag == "Work Freeze";
            if should_initial_trim || force_work_freeze_trim {
                state.last_trim_utc = Some(now);
                let freed = self
                    .process_controller
                    .trim_working_set(proc_snap.pid, proc_snap.start_time_utc);
                if freed > 0.0 {
                    if let Some(ref mut sess) = eng.active_session {
                        let entry = sess
                            .trimmed_peak_mb_by_pid
                            .entry(proc_snap.pid)
                            .or_insert(0.0);
                        if freed > *entry {
                            *entry = freed;
                        }
                    }
                }
            }

            eng.throttled_by_pid.insert(proc_snap.pid, state);
            newly_throttled += 1;
        }

        if newly_throttled > 0 {
            self.log_external_message(&format!(
                "Ограничено процессов: +{} (всего в фоне: {})",
                newly_throttled,
                eng.throttled_by_pid.len()
            ));
        }
    }

    fn apply_standby_purge_if_needed(
        &self,
        eng: &mut EngineState,
        config: &AppConfig,
        avail_mem_mb: u64,
        now: DateTime<Utc>,
    ) {
        if !config.purge_standby_memory_enabled || avail_mem_mb == 0 {
            return;
        }
        if avail_mem_mb >= config.standby_purge_threshold_mb.max(0) as u64 {
            return;
        }
        if eng
            .last_standby_purge_utc
            .is_some_and(|t| (now - t).num_seconds() < 120)
        {
            return;
        }
        let Some(ref sms) = eng.deps.standby_memory_service else {
            return;
        };
        eng.last_standby_purge_utc = Some(now);
        let low_ok = sms.purge_low_priority_standby_list();
        let after_low = self.process_controller.get_available_physical_memory_mb();
        let emergency_mb = (config.standby_purge_threshold_mb.max(0) as u64 / 2).max(1024);

        if !low_ok || (after_low > 0 && after_low < emergency_mb) {
            if sms.purge_standby_list() {
                let after_full = self.process_controller.get_available_physical_memory_mb();
                if let Some(ref mut sess) = eng.active_session {
                    sess.standby_purge_count += 1;
                }
                self.log_external_message(&format!(
                    "Standby RAM очищена (полная, доступно {} → {} МБ)",
                    avail_mem_mb, after_full
                ));
            }
        } else {
            if let Some(ref mut sess) = eng.active_session {
                sess.standby_purge_count += 1;
            }
            self.log_external_message(&format!(
                "Low-Priority Standby RAM очищена (доступно {} → {} МБ)",
                avail_mem_mb, after_low
            ));
        }
    }

    fn update_io_rates(
        &self,
        eng: &mut EngineState,
        running_processes: &[RunningProcessSnapshot],
        now: DateTime<Utc>,
    ) -> HashMap<u32, (f64, f64)> {
        let mut rates = HashMap::with_capacity(running_processes.len());
        let alive_pids: HashSet<u32> = running_processes.iter().map(|p| p.pid).collect();
        eng.io_samples_by_pid.retain(|pid, _| alive_pids.contains(pid));

        for p in running_processes {
            if let Some(prev) = eng.io_samples_by_pid.get_mut(&p.pid) {
                let dt_secs = (now - prev.timestamp_utc).num_milliseconds() as f64 / 1000.0;
                if dt_secs >= 0.05 {
                    let delta_bytes = p.disk_io_bytes.saturating_sub(prev.disk_io_bytes);
                    let delta_faults = p.page_fault_count.saturating_sub(prev.page_fault_count);
                    let disk_mb_s = (delta_bytes as f64) / (1024.0 * 1024.0) / dt_secs;
                    let faults_s = (delta_faults as f64) / dt_secs;
                    rates.insert(p.pid, (disk_mb_s, faults_s));
                }
                prev.disk_io_bytes = p.disk_io_bytes;
                prev.page_fault_count = p.page_fault_count;
                prev.timestamp_utc = now;
            } else {
                eng.io_samples_by_pid.insert(
                    p.pid,
                    IoSample {
                        disk_io_bytes: p.disk_io_bytes,
                        page_fault_count: p.page_fault_count,
                        timestamp_utc: now,
                    },
                );
            }
        }
        rates
    }

    fn record_idle_baseline(
        &self,
        eng: &mut EngineState,
        running_processes: &[RunningProcessSnapshot],
        cpu_percent_by_pid: &HashMap<u32, f64>,
        avail_mem_mb: u64,
    ) {
        let current_pid = self.process_controller.current_process_id();
        let bg_cpu: f64 = running_processes
            .iter()
            .filter(|p| {
                p.pid > 4
                    && p.pid != current_pid
                    && !ProtectedProcesses::is_hard_protected(&p.process_name)
            })
            .map(|p| cpu_percent_by_pid.get(&p.pid).copied().unwrap_or(0.0))
            .sum();
        if eng.idle_bg_cpu_samples.len() >= 20 {
            eng.idle_bg_cpu_samples.pop_front();
        }
        eng.idle_bg_cpu_samples.push_back(bg_cpu.clamp(0.0, 100.0));
        eng.idle_available_ram_mb = Some(avail_mem_mb as f64);
    }

    #[allow(clippy::too_many_arguments)]
    fn process_etw_tick(
        &self,
        eng: &mut EngineState,
        running_processes: &[RunningProcessSnapshot],
        cpu_percent_by_pid: &HashMap<u32, f64>,
        io_rates_by_pid: &HashMap<u32, (f64, f64)>,
        active_games: &[ActiveGameInfo],
        config: &AppConfig,
        effective: &EffectiveGameSettings,
        now: DateTime<Utc>,
    ) {
        let want_net = effective.ping_spike_guard_enabled;
        let want_frames = effective.stutter_blame_enabled;
        let game_pids: Vec<u32> = active_games.iter().map(|g| g.pid).collect();

        let delta = match eng.deps.etw_telemetry {
            Some(ref etw) => {
                if !want_net && !want_frames {
                    if etw.is_active() {
                        etw.stop();
                    }
                    eng.etw_started_flags = None;
                    eng.last_etw_tick_utc = Some(now);
                    return;
                }
                if !etw.is_active() || eng.etw_started_flags != Some((want_net, want_frames)) {
                    if !etw.start(&game_pids, want_net, want_frames) {
                        eng.etw_started_flags = None;
                        eng.last_etw_tick_utc = Some(now);
                        return;
                    }
                    eng.etw_started_flags = Some((want_net, want_frames));
                } else {
                    etw.update_game_pids(&game_pids);
                }
                etw.drain_delta()
            }
            None => return,
        };

        let elapsed_secs = eng
            .last_etw_tick_utc
            .map(|prev| ((now - prev).num_milliseconds() as f64 / 1000.0).clamp(0.2, 10.0))
            .unwrap_or(2.0);
        eng.last_etw_tick_utc = Some(now);

        if want_frames {
            eng.live_fps = delta.live_fps;
            eng.live_one_percent_low_fps = delta.live_one_percent_low_fps;
            eng.live_stutter_count = delta.session_stutter_count;
            if let Some(ref mut sess) = eng.active_session {
                if delta.session_avg_fps.is_some() {
                    sess.avg_fps = delta.session_avg_fps;
                }
                if delta.session_one_percent_low_fps.is_some() {
                    sess.one_percent_low_fps = delta.session_one_percent_low_fps;
                }
                sess.stutter_count = delta.session_stutter_count;
            }
        } else {
            eng.live_fps = None;
            eng.live_one_percent_low_fps = None;
        }

        let current_pid = self.process_controller.current_process_id();
        let seed_game_pids: HashSet<u32> = active_games.iter().map(|g| g.pid).collect();
        let active_game_pids = Self::collect_game_tree_pids(running_processes, &seed_game_pids);
        let active_audio_names: HashSet<String> = running_processes
            .iter()
            .filter(|p| p.is_playing_audio)
            .map(|p| AppRule::normalize_process_name(Some(&p.process_name)))
            .filter(|s| !s.is_empty())
            .collect();
        let mut per_game_rules: Vec<AppRule> = Vec::new();
        for ag in active_games {
            for (k, rules) in &config.per_game_rules {
                if k.eq_ignore_ascii_case(&ag.game_id) {
                    per_game_rules.extend(rules.clone());
                }
            }
        }
        let whitelist_set: HashSet<String> = config
            .rules
            .iter()
            .chain(per_game_rules.iter())
            .filter(|r| r.action == ThrottleAction::Ignore)
            .map(|r| AppRule::normalize_process_name(Some(&r.process_name)))
            .filter(|s| !s.is_empty())
            .collect();
        let foreground_pid = if config.unthrottle_foreground_app {
            self.process_controller.get_foreground_process_id()
        } else {
            None
        };
        let foreground_name: Option<String> = foreground_pid.and_then(|fg| {
            if active_game_pids.contains(&fg) {
                None
            } else {
                running_processes
                    .iter()
                    .find(|p| p.pid == fg)
                    .map(|p| AppRule::normalize_process_name(Some(&p.process_name)))
                    .filter(|s| !s.is_empty())
            }
        });
        let recently_unfrozen_names =
            lock_unpoisoned(&self.frozen_fast_index).recently_unfrozen_names(now);

        let active_game_dirs: Vec<String> = active_games
            .iter()
            .filter_map(|ag| {
                ag.executable_path
                    .as_deref()
                    .and_then(|p| Path::new(p).parent())
                    .map(|p| p.to_string_lossy().into_owned())
                    .filter(|s| Self::is_safe_game_directory(s))
            })
            .collect();

        let eligible_procs: Vec<&RunningProcessSnapshot> = running_processes
            .iter()
            .filter(|p| {
                let norm = AppRule::normalize_process_name(Some(&p.process_name));
                let in_game_dir = p.executable_path.as_deref().is_some_and(|exe| {
                    !exe.trim().is_empty()
                        && active_game_dirs
                            .iter()
                            .any(|dir| RulesEngine::is_path_inside_directory(exe, dir))
                });
                p.pid > 4
                    && p.pid != current_pid
                    && !active_game_pids.contains(&p.pid)
                    && !in_game_dir
                    && !ProtectedProcesses::is_hard_protected(&p.process_name)
                    && !eng.session_exempt_pids.contains(&p.pid)
                    && foreground_pid != Some(p.pid)
                    && foreground_name.as_deref() != Some(norm.as_str())
                    && !whitelist_set.contains(&norm)
                    && !(config.skip_audio_playing_processes
                        && (p.is_playing_audio || active_audio_names.contains(&norm)))
            })
            .collect();

        let eligible_pids: HashSet<u32> = eligible_procs.iter().map(|p| p.pid).collect();
        eng.high_net_since_by_pid
            .retain(|pid, _| eligible_pids.contains(pid));
        eng.ping_guard_clamped_pids
            .retain(|pid| eligible_pids.contains(pid));

        let net_kbps_by_pid: HashMap<u32, f64> = delta
            .network_bytes_by_pid
            .iter()
            .map(|(&pid, &bytes)| (pid, (bytes as f64) / 1024.0 / elapsed_secs))
            .collect();

        if want_net {
            let threshold_kbps = config.ping_spike_threshold_kbps as f64;
            let trigger_secs = config.ping_spike_trigger_seconds as i64;
            let cpu_set_ids = if effective.isolate_background_cpu_sets
                && !eng.deps.cpu_topology.background_cpu_set_ids.is_empty()
            {
                Some(eng.deps.cpu_topology.background_cpu_set_ids.clone())
            } else {
                None
            };

            for p in &eligible_procs {
                let net_kbps = net_kbps_by_pid.get(&p.pid).copied().unwrap_or(0.0);
                if net_kbps >= threshold_kbps {
                    let since = *eng.high_net_since_by_pid.entry(p.pid).or_insert(now);
                    if (now - since).num_seconds() >= trigger_secs
                        && !eng.throttled_by_pid.get(&p.pid).is_some_and(|t| t.is_suspended)
                    {
                        let cpu_pct = cpu_percent_by_pid.get(&p.pid).copied().unwrap_or(0.0);
                        let is_new_clamp = !eng.ping_guard_clamped_pids.contains(&p.pid);
                        let mut applied_ok = false;

                        if let Some(tracked) = eng.throttled_by_pid.get_mut(&p.pid) {
                            let need_reapply = tracked.applied_action != ThrottleAction::Idle
                                || tracked.reason_tag != "Ping Guard"
                                || !tracked.io_priority_lowered;
                            if need_reapply {
                                let known_orig_cpu_sets = if tracked.cpu_sets_modified {
                                    Some(tracked.original_cpu_set_ids.clone())
                                } else {
                                    None
                                };
                                let reapplied = self.process_controller.apply_throttle(
                                    p.pid,
                                    &ThrottleOptions {
                                        expected_start_time_utc: p.start_time_utc,
                                        action: ThrottleAction::Idle,
                                        lower_io_priority: true,
                                        lower_memory_priority: effective.lower_background_memory_priority,
                                        restrict_cpu_set_ids: cpu_set_ids.clone(),
                                        known_original_memory_priority: tracked.original_memory_priority,
                                        known_original_cpu_set_ids: known_orig_cpu_sets,
                                    },
                                    (tracked.original_priority_class != 0)
                                        .then_some(tracked.original_priority_class),
                                    tracked.original_power_throttling,
                                    tracked.original_io_priority,
                                    tracked.is_suspended,
                                );
                                if reapplied.success {
                                    applied_ok = true;
                                    tracked.applied_action = ThrottleAction::Idle;
                                    tracked.applied_priority_class = reapplied.applied_priority_class;
                                    if tracked.original_memory_priority.is_none() {
                                        tracked.original_memory_priority =
                                            reapplied.original_memory_priority;
                                    }
                                    if !tracked.cpu_sets_modified {
                                        if let Some(orig_sets) = reapplied.original_cpu_set_ids {
                                            tracked.original_cpu_set_ids = orig_sets;
                                        }
                                    }
                                    tracked.eco_qos_enabled = reapplied.eco_qos_enabled;
                                    tracked.io_priority_lowered = reapplied.io_priority_lowered;
                                    tracked.memory_priority_lowered = reapplied.memory_priority_lowered;
                                    tracked.cpu_sets_restricted = reapplied.cpu_sets_restricted;
                                    if reapplied.cpu_sets_restricted {
                                        tracked.cpu_sets_modified = true;
                                    }
                                    tracked.is_pro_balance = false;
                                    tracked.reason_tag = "Ping Guard".to_string();
                                }
                            } else {
                                applied_ok = true;
                            }
                        } else {
                            let applied = self.process_controller.apply_throttle(
                                p.pid,
                                &ThrottleOptions {
                                    expected_start_time_utc: p.start_time_utc,
                                    action: ThrottleAction::Idle,
                                    lower_io_priority: true,
                                    lower_memory_priority: effective.lower_background_memory_priority,
                                    restrict_cpu_set_ids: cpu_set_ids.clone(),
                                    known_original_memory_priority: None,
                                    known_original_cpu_set_ids: None,
                                },
                                None,
                                None,
                                None,
                                false,
                            );
                            if applied.success {
                                applied_ok = true;
                                eng.throttled_by_pid.insert(
                                    p.pid,
                                    TrackedThrottleState {
                                        pid: p.pid,
                                        process_name: p.process_name.clone(),
                                        executable_path: p.executable_path.clone(),
                                        start_time_utc: p.start_time_utc,
                                        original_priority_class: applied.original_priority_class,
                                        original_power_throttling: applied.original_power_throttling,
                                        original_io_priority: applied.original_io_priority,
                                        original_memory_priority: applied.original_memory_priority,
                                        original_cpu_set_ids: applied
                                            .original_cpu_set_ids
                                            .unwrap_or_default(),
                                        cpu_sets_modified: applied.cpu_sets_restricted,
                                        applied_priority_class: applied.applied_priority_class,
                                        applied_action: ThrottleAction::Idle,
                                        eco_qos_enabled: applied.eco_qos_enabled,
                                        io_priority_lowered: applied.io_priority_lowered,
                                        memory_priority_lowered: applied.memory_priority_lowered,
                                        cpu_sets_restricted: applied.cpu_sets_restricted,
                                        is_suspended: false,
                                        is_pro_balance: false,
                                        reason_tag: "Ping Guard".to_string(),
                                        cpu_percent: cpu_pct,
                                        working_set_mb: p.working_set_mb,
                                        last_trim_utc: None,
                                        low_cpu_since_utc: None,
                                    },
                                );
                            }
                        }

                        if is_new_clamp && applied_ok {
                            eng.ping_guard_clamped_pids.insert(p.pid);
                            let exe_norm = AppRule::normalize_process_name(Some(&p.process_name));
                            if !exe_norm.is_empty() {
                                eng.ping_guard_clamped_exes.insert(exe_norm);
                            }
                            if let Some(ref mut sess) = eng.active_session {
                                sess.ping_spike_interventions =
                                    sess.ping_spike_interventions.saturating_add(1);
                            }
                            self.log_external_message(&format!(
                                "Ping Guard: ограничена фоновая загрузка {} ({:.0} КБ/с)",
                                p.process_name, net_kbps
                            ));
                        }
                    }
                } else if net_kbps < threshold_kbps * 0.5 {
                    eng.high_net_since_by_pid.remove(&p.pid);
                }
            }

            eng.ping_guard_clamped_exes = eligible_procs
                .iter()
                .filter(|p| eng.ping_guard_clamped_pids.contains(&p.pid))
                .map(|p| AppRule::normalize_process_name(Some(&p.process_name)))
                .filter(|s| !s.is_empty())
                .collect();
        } else {
            eng.ping_guard_clamped_pids.clear();
            eng.ping_guard_clamped_exes.clear();
            eng.high_net_since_by_pid.clear();
        }

        if want_frames && !delta.stutter_spikes_ms.is_empty() {
            let suspects: Vec<StutterSuspectInput> = eligible_procs
                .iter()
                .map(|p| {
                    let (disk_mb_s, faults_s) =
                        io_rates_by_pid.get(&p.pid).copied().unwrap_or((0.0, 0.0));
                    StutterSuspectInput {
                        pid: p.pid,
                        process_name: p.process_name.clone(),
                        cpu_percent: cpu_percent_by_pid.get(&p.pid).copied().unwrap_or(0.0),
                        disk_mb_per_sec: disk_mb_s,
                        page_faults_per_sec: faults_s,
                        network_kbps: net_kbps_by_pid.get(&p.pid).copied().unwrap_or(0.0),
                    }
                })
                .collect();

            if let Some(culprit) = rank_stutter_suspect(&suspects) {
                let norm_culprit = AppRule::normalize_process_name(Some(&culprit.process_name));
                let cutoff = now - chrono::Duration::seconds(60);
                let auto_escalated = if !norm_culprit.is_empty() {
                    let hits = eng
                        .stutter_hits_by_name
                        .entry(norm_culprit.clone())
                        .or_default();
                    while hits.front().is_some_and(|t| *t < cutoff) {
                        hits.pop_front();
                    }
                    hits.push_back(now);
                    let hit_count = hits.len();

                    if effective.stutter_blame_auto_throttle
                        && hit_count >= config.stutter_blame_auto_threshold.max(2) as usize
                        && eng.stutter_auto_escalated_names.insert(norm_culprit.clone())
                    {
                        let target_action = if config.stutter_blame_auto_action == ThrottleAction::Ignore {
                            ThrottleAction::Idle
                        } else {
                            config.stutter_blame_auto_action
                        };
                        let cpu_set_ids = if effective.isolate_background_cpu_sets
                            && !eng.deps.cpu_topology.background_cpu_set_ids.is_empty()
                        {
                            Some(eng.deps.cpu_topology.background_cpu_set_ids.clone())
                        } else {
                            None
                        };
                        let matching_pids: Vec<u32> = eligible_procs
                            .iter()
                            .filter(|p| {
                                AppRule::normalize_process_name(Some(&p.process_name)) == norm_culprit
                            })
                            .map(|p| p.pid)
                            .collect();
                        for ep in running_processes
                            .iter()
                            .filter(|p| matching_pids.contains(&p.pid))
                        {
                            let mut ep_action =
                                if ep.session_id == 0 && target_action == ThrottleAction::Suspend {
                                    ThrottleAction::Idle
                                } else {
                                    target_action
                                };
                            if ep_action == ThrottleAction::Suspend
                                && ((config.unthrottle_foreground_app && ep.has_visible_window)
                                    || recently_unfrozen_names.contains(&norm_culprit))
                            {
                                ep_action = ThrottleAction::Idle;
                            }
                            if let Some(tracked) = eng.throttled_by_pid.get_mut(&ep.pid) {
                                let mut idx = lock_unpoisoned(&self.frozen_fast_index);
                                if ep_action == ThrottleAction::Suspend
                                    && idx.fast_resumed_pids.contains(&ep.pid)
                                {
                                    continue;
                                }
                                let known_orig_cpu_sets = if tracked.cpu_sets_modified {
                                    Some(tracked.original_cpu_set_ids.clone())
                                } else {
                                    None
                                };
                                let reapplied = self.process_controller.apply_throttle(
                                    ep.pid,
                                    &ThrottleOptions {
                                        expected_start_time_utc: ep.start_time_utc,
                                        action: ep_action,
                                        lower_io_priority: true,
                                        lower_memory_priority: effective.lower_background_memory_priority,
                                        restrict_cpu_set_ids: cpu_set_ids.clone(),
                                        known_original_memory_priority: tracked.original_memory_priority,
                                        known_original_cpu_set_ids: known_orig_cpu_sets,
                                    },
                                    (tracked.original_priority_class != 0)
                                        .then_some(tracked.original_priority_class),
                                    tracked.original_power_throttling,
                                    tracked.original_io_priority,
                                    tracked.is_suspended,
                                );
                                if reapplied.success {
                                    tracked.applied_action = ep_action;
                                    tracked.applied_priority_class = reapplied.applied_priority_class;
                                    tracked.original_priority_class =
                                        reapplied.original_priority_class;
                                    tracked.original_power_throttling =
                                        reapplied.original_power_throttling;
                                    tracked.original_io_priority = reapplied.original_io_priority;
                                    tracked.original_memory_priority =
                                        reapplied.original_memory_priority;
                                    if let Some(orig_sets) = reapplied.original_cpu_set_ids {
                                        tracked.original_cpu_set_ids = orig_sets;
                                        tracked.cpu_sets_modified = reapplied.cpu_sets_restricted
                                            || tracked.cpu_sets_modified;
                                    } else if !reapplied.cpu_sets_restricted {
                                        tracked.original_cpu_set_ids.clear();
                                        tracked.cpu_sets_modified = false;
                                    }
                                    tracked.eco_qos_enabled = reapplied.eco_qos_enabled;
                                    tracked.io_priority_lowered = reapplied.io_priority_lowered;
                                    tracked.memory_priority_lowered = reapplied.memory_priority_lowered;
                                    tracked.cpu_sets_restricted = reapplied.cpu_sets_restricted;
                                    tracked.is_suspended = reapplied.is_suspended;
                                    if reapplied.cpu_sets_restricted {
                                        tracked.cpu_sets_modified = true;
                                    }
                                    tracked.is_pro_balance = false;
                                    tracked.reason_tag = "Stutter Guard".to_string();
                                    if reapplied.is_suspended {
                                        idx.insert_suspended(ep, &norm_culprit);
                                        drop(idx);
                                        let freed = self
                                            .process_controller
                                            .trim_working_set(ep.pid, ep.start_time_utc);
                                        tracked.last_trim_utc = Some(now);
                                        if freed > 0.05 {
                                            if let Some(ref mut sess) = eng.active_session {
                                                let peak = sess
                                                    .trimmed_peak_mb_by_pid
                                                    .entry(ep.pid)
                                                    .or_insert(0.0);
                                                if freed > *peak {
                                                    *peak = freed;
                                                }
                                            }
                                        }
                                    } else {
                                        idx.remove_pid(ep.pid);
                                    }
                                }
                            } else {
                                let mut idx = lock_unpoisoned(&self.frozen_fast_index);
                                if ep_action == ThrottleAction::Suspend
                                    && idx.fast_resumed_pids.contains(&ep.pid)
                                {
                                    continue;
                                }
                                let applied = self.process_controller.apply_throttle(
                                    ep.pid,
                                    &ThrottleOptions {
                                        expected_start_time_utc: ep.start_time_utc,
                                        action: ep_action,
                                        lower_io_priority: true,
                                        lower_memory_priority: effective.lower_background_memory_priority,
                                        restrict_cpu_set_ids: cpu_set_ids.clone(),
                                        known_original_memory_priority: None,
                                        known_original_cpu_set_ids: None,
                                    },
                                    None,
                                    None,
                                    None,
                                    false,
                                );
                                if applied.success {
                                    let mut trimmed_at = None;
                                    if applied.is_suspended {
                                        idx.insert_suspended(ep, &norm_culprit);
                                        drop(idx);
                                        let freed = self
                                            .process_controller
                                            .trim_working_set(ep.pid, ep.start_time_utc);
                                        trimmed_at = Some(now);
                                        if freed > 0.05 {
                                            if let Some(ref mut sess) = eng.active_session {
                                                let peak = sess
                                                    .trimmed_peak_mb_by_pid
                                                    .entry(ep.pid)
                                                    .or_insert(0.0);
                                                if freed > *peak {
                                                    *peak = freed;
                                                }
                                            }
                                        }
                                    } else {
                                        idx.remove_pid(ep.pid);
                                    }
                                    eng.throttled_by_pid.insert(
                                        ep.pid,
                                        TrackedThrottleState {
                                            pid: ep.pid,
                                            process_name: ep.process_name.clone(),
                                            executable_path: ep.executable_path.clone(),
                                            start_time_utc: ep.start_time_utc,
                                            original_priority_class: applied.original_priority_class,
                                            original_power_throttling: applied.original_power_throttling,
                                            original_io_priority: applied.original_io_priority,
                                            original_memory_priority: applied.original_memory_priority,
                                            original_cpu_set_ids: applied
                                                .original_cpu_set_ids
                                                .unwrap_or_default(),
                                            cpu_sets_modified: applied.cpu_sets_restricted,
                                            applied_priority_class: applied.applied_priority_class,
                                            applied_action: ep_action,
                                            eco_qos_enabled: applied.eco_qos_enabled,
                                            io_priority_lowered: applied.io_priority_lowered,
                                            memory_priority_lowered: applied.memory_priority_lowered,
                                            cpu_sets_restricted: applied.cpu_sets_restricted,
                                            is_suspended: applied.is_suspended,
                                            is_pro_balance: false,
                                            reason_tag: "Stutter Guard".to_string(),
                                            cpu_percent: cpu_percent_by_pid.get(&ep.pid).copied().unwrap_or(0.0),
                                            working_set_mb: ep.working_set_mb,
                                            last_trim_utc: trimmed_at,
                                            low_cpu_since_utc: None,
                                        },
                                    );
                                }
                            }
                        }
                        self.log_external_message(&format!(
                            "Stutter Guard: авто-ограничение {}.exe ({} фризов за 60 с)",
                            norm_culprit, hit_count
                        ));
                    }
                    eng.stutter_auto_escalated_names.contains(&norm_culprit)
                } else {
                    false
                };

                for spike_ms in delta.stutter_spikes_ms {
                    let event = StutterBlameEvent {
                        timestamp: Local::now(),
                        frame_time_ms: spike_ms,
                        culprit_process: culprit.process_name.clone(),
                        culprit_pid: culprit.pid,
                        dominant_cause: culprit.dominant_cause.clone(),
                        cpu_percent: culprit.cpu_percent,
                        disk_mb_per_sec: culprit.disk_mb_per_sec,
                        page_faults_per_sec: culprit.page_faults_per_sec,
                        network_kbps: culprit.network_kbps,
                        score: culprit.score,
                        auto_escalated,
                    };
                    eng.recent_stutters.insert(0, event);
                    if eng.recent_stutters.len() > 20 {
                        eng.recent_stutters.truncate(20);
                    }

                    if let Some(ref mut sess) = eng.active_session {
                        let key = AppRule::normalize_process_name(Some(&culprit.process_name));
                        let summary = sess
                            .stutter_culprits_by_name
                            .entry(key)
                            .or_insert_with(|| StutterCulpritSummary {
                                process_name: culprit.process_name.clone(),
                                stutter_count: 0,
                                dominant_cause: culprit.dominant_cause.clone(),
                                peak_score: 0.0,
                            });
                        summary.stutter_count = summary.stutter_count.saturating_add(1);
                        if culprit.score > summary.peak_score {
                            summary.peak_score = culprit.score;
                            summary.dominant_cause = culprit.dominant_cause.clone();
                        }
                    }

                    self.log_external_message(&format!(
                        "Stutter Blame: фриз {:.0} мс — виновник {} ({})",
                        spike_ms, culprit.process_name, culprit.dominant_cause
                    ));
                }
            }
        }
    }

    fn apply_network_qos_if_needed(
        &self,
        eng: &mut EngineState,
        active_games: &[ActiveGameInfo],
        effective: &EffectiveGameSettings,
    ) {
        let mut targets: Vec<String> = if effective.throttle_background_network {
            eng.throttled_by_pid
                .values()
                .filter(|t| !t.is_suspended && !t.is_pro_balance)
                .map(|t| t.process_name.clone())
                .collect()
        } else {
            Vec::new()
        };
        if effective.ping_spike_guard_enabled {
            for exe in &eng.ping_guard_clamped_exes {
                if !targets.iter().any(|t| t.eq_ignore_ascii_case(exe)) {
                    targets.push(exe.clone());
                }
            }
        }
        let game_exes: Vec<String> = active_games
            .iter()
            .map(|g| g.process_name.clone())
            .collect();

        let Some(ref mut qos) = eng.deps.network_qos_service else {
            return;
        };

        if targets.is_empty() {
            qos.clear_background_policies();
        } else {
            let _ = qos.apply_policies(&targets, effective.network_throttle_limit_kbps);
        }

        if !effective.prioritize_game_network_dscp || game_exes.is_empty() {
            qos.clear_game_dscp_policies();
        } else {
            let _ = qos.apply_game_dscp_policies(&game_exes, 46);
        }
    }

    fn update_active_session_metrics(
        &self,
        eng: &mut EngineState,
        running_processes: &[RunningProcessSnapshot],
        cpu_percent_by_pid: &HashMap<u32, f64>,
        active_games: &[ActiveGameInfo],
    ) {
        let throttled_count = eng.throttled_by_pid.len() as i32;
        let Some(ref mut sess) = eng.active_session else {
            return;
        };
        if throttled_count > sess.peak_throttled_count {
            sess.peak_throttled_count = throttled_count;
        }

        let game_pids: HashSet<u32> = active_games.iter().map(|g| g.pid).collect();
        let current_pid = self.process_controller.current_process_id();
        let bg_cpu: f64 = running_processes
            .iter()
            .filter(|p| {
                p.pid > 4
                    && p.pid != current_pid
                    && !game_pids.contains(&p.pid)
                    && !ProtectedProcesses::is_hard_protected(&p.process_name)
            })
            .map(|p| cpu_percent_by_pid.get(&p.pid).copied().unwrap_or(0.0))
            .sum();

        sess.cpu_sum += bg_cpu.min(100.0);
        sess.cpu_sample_ticks += 1;

        let mut tick_by_name: HashMap<String, (f64, f64)> = HashMap::new();
        for p in running_processes {
            if p.pid <= 4
                || p.pid == current_pid
                || game_pids.contains(&p.pid)
                || ProtectedProcesses::is_hard_protected(&p.process_name)
            {
                continue;
            }
            let norm = AppRule::normalize_process_name(Some(&p.process_name));
            if norm.is_empty() {
                continue;
            }
            let cpu = cpu_percent_by_pid.get(&p.pid).copied().unwrap_or(0.0);
            let entry = tick_by_name.entry(norm).or_insert((0.0, 0.0));
            entry.0 += cpu;
            entry.1 += p.working_set_mb;
        }

        for (name, (tick_cpu, tick_ram)) in tick_by_name {
            let rec = sess
                .offenders_by_name
                .entry(name.clone())
                .or_insert_with(|| BackgroundOffenderRecord {
                    process_name: name,
                    peak_cpu_percent: 0.0,
                    peak_ram_mb: 0.0,
                });
            if tick_cpu > rec.peak_cpu_percent {
                rec.peak_cpu_percent = tick_cpu;
            }
            if tick_ram > rec.peak_ram_mb {
                rec.peak_ram_mb = tick_ram;
            }
        }
    }

    fn detect_suggested_fullscreen_game(
        &self,
        eng: &mut EngineState,
        config: &AppConfig,
        all_games: &[GameEntry],
        now: DateTime<Utc>,
    ) -> Option<SuggestedGameInfo> {
        if !config.suggest_fullscreen_games {
            eng.fullscreen_candidate_name = None;
            eng.fullscreen_candidate_since_utc = None;
            return None;
        }

        let fg = self.process_controller.get_foreground_window_info();
        let Some(fg) = fg.filter(|f| {
            f.is_fullscreen && f.pid != self.process_controller.current_process_id()
        }) else {
            eng.fullscreen_candidate_name = None;
            eng.fullscreen_candidate_since_utc = None;
            return None;
        };

        if !RulesEngine::is_eligible_fullscreen_game_candidate(
            Some(&fg.process_name),
            fg.executable_path.as_deref(),
        ) {
            eng.fullscreen_candidate_name = None;
            eng.fullscreen_candidate_since_utc = None;
            return None;
        }

        let norm = AppRule::normalize_process_name(Some(&fg.process_name));
        if config
            .dismissed_suggested_games
            .iter()
            .any(|d| d.eq_ignore_ascii_case(&norm))
        {
            return None;
        }

        let already_known = all_games.iter().any(|g| {
            let exe_match = g
                .executable_path
                .as_deref()
                .zip(fg.executable_path.as_deref())
                .is_some_and(|(a, b)| !a.trim().is_empty() && a.eq_ignore_ascii_case(b));
            let dir_match = g
                .install_directory
                .as_deref()
                .zip(fg.executable_path.as_deref())
                .is_some_and(|(dir, exe)| RulesEngine::is_path_inside_directory(exe, dir));
            let name_match = g
                .executable_names
                .iter()
                .any(|e| e.eq_ignore_ascii_case(&norm));
            exe_match || dir_match || name_match
        });

        if already_known {
            eng.fullscreen_candidate_name = None;
            eng.fullscreen_candidate_since_utc = None;
            return None;
        }

        if eng
            .fullscreen_candidate_name
            .as_deref()
            .is_none_or(|c| !c.eq_ignore_ascii_case(&norm))
        {
            eng.fullscreen_candidate_name = Some(norm);
            eng.fullscreen_candidate_since_utc = Some(now);
            return None;
        }

        if eng
            .fullscreen_candidate_since_utc
            .is_some_and(|since| (now - since).num_seconds() >= 5)
        {
            let exe_path = fg.executable_path.clone().unwrap_or_default();
            let display_name = Path::new(&exe_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&norm)
                .to_string();

            if eng.notified_suggested_names.insert(norm.clone()) && config.show_notifications {
                eng.pending_events.push(PendingMonitorEvent::Notification(
                    "GameFocus: похоже на игру".to_string(),
                    format!(
                        "Полноэкранное приложение «{}» — откройте окно, чтобы добавить в игры",
                        display_name
                    ),
                ));
            }

            return Some(SuggestedGameInfo {
                pid: fg.pid,
                process_name: norm,
                executable_path: exe_path,
                display_name,
            });
        }

        None
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_pro_balance_tick(
        &self,
        eng: &mut EngineState,
        running_processes: &[RunningProcessSnapshot],
        running_by_pid: &HashMap<u32, &RunningProcessSnapshot>,
        cpu_percent_by_pid: &HashMap<u32, f64>,
        hidden_games: &[ActiveGameInfo],
        config: &AppConfig,
        now: DateTime<Utc>,
    ) {
        let foreground_pid = self.process_controller.get_foreground_process_id();
        let foreground_name: Option<String> = foreground_pid.and_then(|fg| {
            running_processes
                .iter()
                .find(|p| p.pid == fg)
                .map(|p| AppRule::normalize_process_name(Some(&p.process_name)))
                .filter(|s| !s.is_empty())
        });
        let hidden_pids: HashSet<u32> = hidden_games.iter().map(|g| g.pid).collect();
        let hidden_dirs: Vec<String> = hidden_games
            .iter()
            .filter_map(|g| {
                g.executable_path
                    .as_deref()
                    .and_then(|p| Path::new(p).parent())
                    .map(|p| p.to_string_lossy().into_owned())
                    .filter(|s| !s.trim().is_empty())
            })
            .collect();
        let empty_pids = HashSet::new();
        let empty_dirs = Vec::new();
        let current_pid = self.process_controller.current_process_id();
        let active_audio_names: HashSet<String> = running_processes
            .iter()
            .filter(|p| p.is_playing_audio)
            .map(|p| AppRule::normalize_process_name(Some(&p.process_name)))
            .filter(|s| !s.is_empty())
            .collect();

        eng.high_cpu_since_utc_by_pid
            .retain(|pid, _| running_by_pid.contains_key(pid));

        for proc_snap in running_processes {
            if self.process_restore_pending(proc_snap.pid, proc_snap.start_time_utc) {
                continue;
            }
            let cpu_pct = cpu_percent_by_pid.get(&proc_snap.pid).copied().unwrap_or(0.0);
            let in_hidden_game_dir = proc_snap.executable_path.as_deref().is_some_and(|p| {
                !p.trim().is_empty()
                    && hidden_dirs
                        .iter()
                        .any(|dir| RulesEngine::is_path_inside_directory(p, dir))
            });

            if proc_snap.session_id == 0
                || proc_snap.pid == current_pid
                || eng.session_exempt_pids.contains(&proc_snap.pid)
                || hidden_pids.contains(&proc_snap.pid)
                || in_hidden_game_dir
                || foreground_pid == Some(proc_snap.pid)
                || foreground_name.as_deref() == Some(proc_snap.process_name.as_str())
                || ProtectedProcesses::is_hard_protected(&proc_snap.process_name)
                || (config.skip_audio_playing_processes
                    && (proc_snap.is_playing_audio
                        || active_audio_names.contains(&proc_snap.process_name)))
            {
                eng.high_cpu_since_utc_by_pid.remove(&proc_snap.pid);
                if eng
                    .throttled_by_pid
                    .get(&proc_snap.pid)
                    .is_some_and(|t| t.is_pro_balance)
                {
                    if let Some(state) = eng.throttled_by_pid.remove(&proc_snap.pid) {
                        self.restore_tracked_process(&state);
                    }
                }
                continue;
            }

            let rule_action = RulesEngine::resolve_action(
                proc_snap,
                config,
                &empty_pids,
                &empty_dirs,
                current_pid,
                GameProfileMode::Default,
                None,
            );
            let explicitly_whitelisted = rule_action == ThrottleAction::Ignore
                && config.rules.iter().any(|r| {
                    AppRule::normalize_process_name(Some(&r.process_name)) == proc_snap.process_name
                        && r.action == ThrottleAction::Ignore
                });
            if explicitly_whitelisted {
                eng.high_cpu_since_utc_by_pid.remove(&proc_snap.pid);
                if eng
                    .throttled_by_pid
                    .get(&proc_snap.pid)
                    .is_some_and(|t| t.is_pro_balance)
                {
                    if let Some(state) = eng.throttled_by_pid.remove(&proc_snap.pid) {
                        self.restore_tracked_process(&state);
                    }
                }
                continue;
            }

            if let Some(tracked) = eng.throttled_by_pid.get_mut(&proc_snap.pid) {
                if tracked.is_pro_balance {
                    tracked.cpu_percent = cpu_pct;
                    tracked.working_set_mb = proc_snap.working_set_mb;

                    if cpu_pct < (config.pro_balance_cpu_threshold_percent as f64) * 0.5 {
                        let low_since = *tracked.low_cpu_since_utc.get_or_insert(now);
                        if (now - low_since).num_seconds() >= 5 {
                            if let Some(removed) = eng.throttled_by_pid.remove(&proc_snap.pid) {
                                self.restore_tracked_process(&removed);
                                self.log_external_message(&format!(
                                    "ProBalance: {}.exe восстановлен",
                                    proc_snap.process_name
                                ));
                            }
                        }
                    } else {
                        tracked.low_cpu_since_utc = None;
                    }
                    continue;
                }
            }

            if cpu_pct >= config.pro_balance_cpu_threshold_percent as f64 {
                let since = *eng
                    .high_cpu_since_utc_by_pid
                    .entry(proc_snap.pid)
                    .or_insert(now);
                if (now - since).num_seconds() >= config.pro_balance_trigger_seconds as i64 {
                    let applied = self.process_controller.apply_throttle(
                        proc_snap.pid,
                        &ThrottleOptions {
                            expected_start_time_utc: proc_snap.start_time_utc,
                            action: ThrottleAction::BelowNormal,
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
                    if applied.success {
                        eng.throttled_by_pid.insert(
                            proc_snap.pid,
                            TrackedThrottleState {
                                pid: proc_snap.pid,
                                process_name: proc_snap.process_name.clone(),
                                executable_path: proc_snap.executable_path.clone(),
                                start_time_utc: proc_snap.start_time_utc,
                                original_priority_class: applied.original_priority_class,
                                original_power_throttling: applied.original_power_throttling,
                                original_io_priority: applied.original_io_priority,
                                original_memory_priority: applied.original_memory_priority,
                                original_cpu_set_ids: Vec::new(),
                                cpu_sets_modified: false,
                                applied_priority_class: applied.applied_priority_class,
                                applied_action: ThrottleAction::BelowNormal,
                                eco_qos_enabled: applied.eco_qos_enabled,
                                io_priority_lowered: false,
                                memory_priority_lowered: false,
                                cpu_sets_restricted: false,
                                is_suspended: false,
                                is_pro_balance: true,
                                reason_tag: "ProBalance".to_string(),
                                cpu_percent: cpu_pct,
                                working_set_mb: proc_snap.working_set_mb,
                                last_trim_utc: None,
                                low_cpu_since_utc: None,
                            },
                        );
                        eng.high_cpu_since_utc_by_pid.remove(&proc_snap.pid);
                        self.log_external_message(&format!(
                            "ProBalance: {}.exe ({:.1}% CPU) ограничен",
                            proc_snap.process_name, cpu_pct
                        ));
                    }
                }
            } else {
                eng.high_cpu_since_utc_by_pid.remove(&proc_snap.pid);
            }
        }
    }

    fn restore_all_internal(
        &self,
        eng: &mut EngineState,
        reason_log: Option<&str>,
        emit_notification: bool,
        config: &AppConfig,
    ) {
        let was_game_mode = eng.was_game_mode_active;
        eng.defender_defer_attempted = false;
        let mut restored_count = 0usize;
        let drained: Vec<TrackedThrottleState> = eng.throttled_by_pid.drain().map(|(_, v)| v).collect();
        for state in drained {
            if self.restore_tracked_process(&state) {
                restored_count += 1;
            }
        }
        lock_unpoisoned(&self.frozen_fast_index).clear_all();
        eng.session_exempt_pids.clear();

        self.restore_all_boosted_games(eng);

        let settings_restored = self.restore_system_settings(eng, config);
        let complete = settings_restored && lock_unpoisoned(&self.pending_process_restores).is_empty();

        if let Some(ref etw) = eng.deps.etw_telemetry {
            if etw.is_active() {
                let final_delta = etw.drain_delta();
                if let Some(ref mut sess) = eng.active_session {
                    if final_delta.session_avg_fps.is_some() {
                        sess.avg_fps = final_delta.session_avg_fps;
                    }
                    if final_delta.session_one_percent_low_fps.is_some() {
                        sess.one_percent_low_fps = final_delta.session_one_percent_low_fps;
                    }
                    if final_delta.session_stutter_count > sess.stutter_count {
                        sess.stutter_count = final_delta.session_stutter_count;
                    }
                }
                etw.stop();
            }
        }
        eng.etw_started_flags = None;
        eng.last_active_games.clear();

        let total_trimmed_mb: f64 = eng
            .active_session
            .as_ref()
            .map(|s| s.trimmed_peak_mb_by_pid.values().sum())
            .unwrap_or(0.0);

        self.finalize_active_session(eng);

        eng.ping_guard_clamped_pids.clear();
        eng.ping_guard_clamped_exes.clear();
        eng.high_net_since_by_pid.clear();
        eng.last_etw_tick_utc = None;
        eng.live_fps = None;
        eng.live_one_percent_low_fps = None;
        eng.live_stutter_count = 0;
        eng.recent_stutters.clear();
        eng.stutter_hits_by_name.clear();
        eng.stutter_auto_escalated_names.clear();
        eng.pending_enter_hud_toast = None;
        eng.last_on_battery = None;

        self.persist_recovery_state(eng);
        if !complete {
            self.log_external_message("Восстановление не завершено. Оставшиеся операции будут повторены");
        }

        if let Some(reason) = reason_log.filter(|s| !s.trim().is_empty()) {
            if complete && restored_count > 0 {
                self.log_external_message(&format!("{} ({})", reason, restored_count));
            }
        }

        if emit_notification && complete {
            eng.pending_events.push(PendingMonitorEvent::Notification(
                "GameFocus".to_string(),
                "Игровой режим завершён, процессы восстановлены".to_string(),
            ));
        }

        if config.show_hud_toast && reason_log.is_some() && was_game_mode {
            let sub = if total_trimmed_mb >= 1.0 {
                format!(
                    "Восстановлено процессов: {} · SmartTrim: {:.0} МБ",
                    restored_count, total_trimmed_mb
                )
            } else {
                format!("Восстановлено процессов: {}", restored_count)
            };
            eng.pending_events.push(PendingMonitorEvent::HudToast(
                "GameFocus · Игровой режим завершён".to_string(),
                sub,
                false,
            ));
        }
    }

    fn restore_system_settings(&self, eng: &mut EngineState, config: &AppConfig) -> bool {
        let timer_restored = eng.deps.timer_resolution_service.as_mut().is_none_or(|service| service.restore());
        if let Some(original) = eng.original_power_plan_guid.as_deref() {
            if eng.deps.power_plan_service.as_ref().is_some_and(|service| service.set_active_plan(original)) {
                eng.original_power_plan_guid = None;
                eng.applied_power_plan_guid = None;
            }
        }
        if eng.original_toast_enabled.is_some() && eng.deps.dnd_service.as_ref().is_some_and(|service| service.restore(eng.original_toast_enabled)) {
            eng.original_toast_enabled = None;
        }
        if let Some(service) = &eng.deps.windows_services_control {
            eng.stopped_update_services = service.restore_services(&eng.stopped_update_services);
        }
        if eng.defender_disabled_by_us && eng.deps.defender_control.as_ref().is_some_and(|service| service.restore_scheduled_scan(true)) {
            eng.defender_disabled_by_us = false;
        }
        if let Some(service) = &mut eng.deps.network_qos_service {
            if eng.pending_qos_restore || service.has_active_policies() {
                eng.pending_qos_restore = !service.clear_policies();
            }
        }
        if let Some(service) = &mut eng.deps.torrent_control_service {
            if service.is_controlled() {
                service.restore(config);
            }
        }
        if let Some(service) = &eng.deps.wallpaper_display_service {
            eng.wallpaper_pause_state = service.resume_live_wallpapers(&eng.wallpaper_pause_state);
            let display = eng.display_apply_result;
            if display.is_managed() {
                let res = service.restore_display_settings_detailed(
                    display.original_hz,
                    display.secondary_disabled,
                    display.original_topology,
                );
                if res.topology_restored {
                    eng.display_apply_result.secondary_disabled = false;
                    eng.display_apply_result.original_topology = None;
                    eng.display_restore_failures = 0;
                } else if display.secondary_disabled {
                    eng.display_restore_failures = eng.display_restore_failures.saturating_add(1);
                    if eng.display_restore_failures >= 3 {
                        eng.display_apply_result.secondary_disabled = false;
                        eng.display_apply_result.original_topology = None;
                        eng.display_restore_failures = 0;
                        self.log_external_message(
                            "Не удалось восстановить дополнительные мониторы (возможно, отключены)",
                        );
                    }
                }
                if res.hz_restored {
                    eng.display_apply_result.original_hz = None;
                    eng.display_apply_result.applied_hz = None;
                }
            }
        }
        eng.display_probe_key = None;
        timer_restored
            && eng.original_power_plan_guid.is_none()
            && eng.original_toast_enabled.is_none()
            && eng.stopped_update_services.is_empty()
            && !eng.defender_disabled_by_us
            && !eng.pending_qos_restore
            && !eng.wallpaper_pause_state.is_active()
            && !eng.display_apply_result.is_managed()
            && !eng.deps.torrent_control_service.as_ref().is_some_and(|service| service.is_controlled())
    }

    fn finalize_active_session(&self, eng: &mut EngineState) {
        let Some(sess) = eng.active_session.take() else {
            return;
        };
        let Some(ref stats) = eng.deps.session_stats_service else {
            return;
        };

        let ended = (self.utc_now)();
        let duration_secs = ((ended - sess.started_at_utc).num_milliseconds() as f64 / 1000.0)
            .round()
            .max(0.0) as i32;
        if duration_secs < 1 {
            return;
        }

        let avg_cpu = if sess.cpu_sample_ticks > 0 {
            ((sess.cpu_sum / sess.cpu_sample_ticks as f64) * 10.0).round() / 10.0
        } else {
            0.0
        };

        let mut offenders: Vec<BackgroundOffenderRecord> = sess
            .offenders_by_name
            .into_values()
            .filter(|o| o.peak_cpu_percent >= 1.0 || o.peak_ram_mb >= 100.0)
            .map(|mut o| {
                o.peak_cpu_percent = (o.peak_cpu_percent * 10.0).round() / 10.0;
                o.peak_ram_mb = (o.peak_ram_mb * 10.0).round() / 10.0;
                o
            })
            .collect();
        offenders.sort_by(|a, b| {
            let sa = a.peak_cpu_percent * 10.0 + a.peak_ram_mb / 100.0;
            let sb = b.peak_cpu_percent * 10.0 + b.peak_ram_mb / 100.0;
            sb.partial_cmp(&sa)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.process_name.cmp(&b.process_name))
        });
        offenders.truncate(3);

        let total_trimmed_mb: f64 = sess.trimmed_peak_mb_by_pid.values().sum();
        let cpu_saved = sess
            .baseline_background_cpu_percent
            .map(|baseline| (((baseline - avg_cpu).max(0.0)) * 10.0).round() / 10.0);

        let mut top_stutter_culprits: Vec<StutterCulpritSummary> =
            sess.stutter_culprits_by_name.into_values().collect();
        top_stutter_culprits.sort_by(|a, b| {
            b.stutter_count
                .cmp(&a.stutter_count)
                .then_with(|| {
                    b.peak_score
                        .partial_cmp(&a.peak_score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.process_name.cmp(&b.process_name))
        });
        top_stutter_culprits.truncate(5);

        stats.record_session(GameSessionRecord {
            game_id: sess.game_id,
            game_name: sess.game_name,
            started_at_utc: sess.started_at_utc,
            ended_at_utc: ended,
            duration_seconds: duration_secs,
            peak_throttled_count: sess.peak_throttled_count,
            total_trimmed_mb: (total_trimmed_mb * 10.0).round() / 10.0,
            avg_background_cpu_percent: avg_cpu,
            standby_purge_count: sess.standby_purge_count,
            top_background_offenders: offenders,
            baseline_background_cpu_percent: sess.baseline_background_cpu_percent,
            cpu_saved_percent: cpu_saved,
            baseline_available_ram_mb: sess.baseline_available_ram_mb,
            avg_fps: sess.avg_fps,
            one_percent_low_fps: sess.one_percent_low_fps,
            stutter_count: sess.stutter_count,
            ping_spike_interventions: sess.ping_spike_interventions,
            top_stutter_culprits,
            ..Default::default()
        });

        eng.pending_events
            .push(PendingMonitorEvent::SessionCompleted);
    }

    fn restore_tracked_process(&self, state: &TrackedThrottleState) -> bool {
        self.restore_tracked_process_internal(state, state.is_suspended)
    }

    fn restore_tracked_process_internal(
        &self,
        state: &TrackedThrottleState,
        was_suspended: bool,
    ) -> bool {
        let mut index = lock_unpoisoned(&self.frozen_fast_index);
        let already_resumed = index.fast_resumed_pids.remove(&state.pid);
        index.remove_pid(state.pid);
        drop(index);
        self.restore_process_record(ModifiedProcessRecoveryRecord {
            pid: state.pid,
            process_name: state.process_name.clone(),
            start_time_utc: state.start_time_utc,
            original_priority_class: state.original_priority_class,
            original_power_throttling: state.original_power_throttling,
            original_io_priority: state.original_io_priority,
            original_memory_priority: state.original_memory_priority,
            cpu_sets_modified: state.cpu_sets_modified,
            original_cpu_set_ids: state.original_cpu_set_ids.clone(),
            was_suspended: was_suspended && !already_resumed,
            ..Default::default()
        })
    }

    fn restore_process_record(&self, mut record: ModifiedProcessRecoveryRecord) -> bool {
        if record.try_restore(self.process_controller.as_ref()) {
            return true;
        }
        lock_unpoisoned(&self.pending_process_restores).push(record);
        false
    }

    fn retry_process_restores(&self) {
        lock_unpoisoned(&self.pending_process_restores)
            .retain_mut(|record| !record.try_restore(self.process_controller.as_ref()));
    }

    fn process_restore_pending(&self, pid: u32, start_time_utc: Option<DateTime<Utc>>) -> bool {
        lock_unpoisoned(&self.pending_process_restores)
            .iter()
            .any(|record| {
                record.pid == pid
                    && (record.start_time_utc.is_none()
                        || start_time_utc.is_none()
                        || record.start_time_utc == start_time_utc)
            })
    }

    fn restore_all_boosted_games(&self, eng: &mut EngineState) {
        let pids: Vec<u32> = eng.boosted_games_by_pid.keys().copied().collect();
        for pid in pids {
            self.restore_single_boosted_game(eng, pid);
        }
    }

    fn restore_single_boosted_game(&self, eng: &mut EngineState, pid: u32) {
        let Some(state) = eng.boosted_games_by_pid.remove(&pid) else {
            return;
        };
        self.restore_process_record(ModifiedProcessRecoveryRecord {
            pid: state.pid,
            process_name: "game".to_string(),
            start_time_utc: state.start_time_utc,
            original_priority_class: state.original_priority_class,
            original_power_throttling: state.original_power_throttling,
            ..Default::default()
        });
    }

    fn persist_recovery_state(&self, eng: &EngineState) {
        let Some(ref rs) = eng.deps.recovery_state_service else {
            return;
        };
        let has_net_qos = eng
            .deps
            .network_qos_service
            .as_ref()
            .is_some_and(|n| n.has_active_policies());
        let torrent_recovery = eng
            .deps
            .torrent_control_service
            .as_ref()
            .and_then(|tc| tc.recovery_snapshot());

        let mut processes = lock_unpoisoned(&self.pending_process_restores).clone();
        let already_resumed = lock_unpoisoned(&self.frozen_fast_index).fast_resumed_pids.clone();
        for t in eng.throttled_by_pid.values() {
            processes.push(ModifiedProcessRecoveryRecord {
                pid: t.pid,
                process_name: t.process_name.clone(),
                start_time_utc: t.start_time_utc,
                original_priority_class: t.original_priority_class,
                original_power_throttling: t.original_power_throttling,
                original_io_priority: t.original_io_priority,
                original_memory_priority: t.original_memory_priority,
                original_affinity_mask: None,
                cpu_sets_modified: t.cpu_sets_modified,
                original_cpu_set_ids: t.original_cpu_set_ids.clone(),
                was_suspended: t.is_suspended && !already_resumed.contains(&t.pid),
            });
        }
        for b in eng.boosted_games_by_pid.values() {
            processes.push(ModifiedProcessRecoveryRecord {
                pid: b.pid,
                process_name: "game".to_string(),
                start_time_utc: b.start_time_utc,
                original_priority_class: b.original_priority_class,
                original_power_throttling: b.original_power_throttling,
                original_io_priority: None,
                original_memory_priority: None,
                original_affinity_mask: None,
                cpu_sets_modified: false,
                original_cpu_set_ids: Vec::new(),
                was_suspended: false,
            });
        }

        let state = ActiveRecoveryState {
            original_power_plan_guid: eng.original_power_plan_guid.clone(),
            original_toast_enabled: eng.original_toast_enabled,
            stopped_services: eng.stopped_update_services.clone(),
            defender_scan_disabled: eng.defender_disabled_by_us,
            network_qos_applied: has_net_qos || eng.pending_qos_restore,
            paused_wallpaper_engine_exe: eng.wallpaper_pause_state.wallpaper_engine_exe.clone(),
            paused_lively_exe: eng.wallpaper_pause_state.lively_exe.clone(),
            original_display_hz: eng.display_apply_result.original_hz,
            secondary_monitors_disabled: eng.display_apply_result.secondary_disabled,
            original_display_topology: eng.display_apply_result.original_topology,
            torrent_recovery,
            processes,
        };
        if state.has_pending() {
            let _ = rs.save_state(&state);
        } else {
            let _ = rs.clear_state();
        }
    }

    fn update_cpu_samples(
        &self,
        eng: &mut EngineState,
        running_processes: &[RunningProcessSnapshot],
        now: DateTime<Utc>,
    ) -> HashMap<u32, f64> {
        let mut result = HashMap::with_capacity(running_processes.len());
        let cores = eng.deps.cpu_topology.logical_processor_count.max(1) as f64;
        let mut alive = HashSet::with_capacity(running_processes.len());

        for proc_snap in running_processes {
            alive.insert(proc_snap.pid);
            if let Some(prev) = eng.cpu_samples_by_pid.get(&proc_snap.pid) {
                let elapsed_ms = (now - prev.timestamp_utc).num_milliseconds() as f64;
                if elapsed_ms > 50.0 {
                    let delta = (proc_snap.cpu_total_time_ms - prev.cpu_total_ms).max(0.0);
                    let pct = ((delta / (elapsed_ms * cores)) * 100.0).clamp(0.0, 100.0);
                    result.insert(proc_snap.pid, (pct * 10.0).round() / 10.0);
                }
            }
            eng.cpu_samples_by_pid.insert(
                proc_snap.pid,
                CpuSample {
                    cpu_total_ms: proc_snap.cpu_total_time_ms,
                    timestamp_utc: now,
                },
            );
        }

        eng.cpu_samples_by_pid.retain(|pid, _| alive.contains(pid));
        result
    }

    fn detect_games(
        running_processes: &[RunningProcessSnapshot],
        games: &[GameEntry],
        discord_db: &DiscordGameDatabase,
        config: &AppConfig,
    ) -> (Vec<ActiveGameInfo>, Vec<ActiveGameInfo>) {
        let mut active = Vec::new();
        let mut hidden = Vec::new();

        let match_in_slice = |proc_snap: &RunningProcessSnapshot, only_enabled: bool| -> Option<&GameEntry> {
            for game in games.iter().filter(|g| g.is_enabled == only_enabled) {
                if let (Some(g_exe), Some(p_exe)) = (
                    game.executable_path.as_deref(),
                    proc_snap.executable_path.as_deref(),
                ) {
                    if !g_exe.trim().is_empty() && g_exe.eq_ignore_ascii_case(p_exe) {
                        return Some(game);
                    }
                }
                if let (Some(g_dir), Some(p_exe)) = (
                    game.install_directory.as_deref(),
                    proc_snap.executable_path.as_deref(),
                ) {
                    if !g_dir.trim().is_empty()
                        && RulesEngine::is_path_inside_directory(p_exe, g_dir)
                    {
                        return Some(game);
                    }
                }
                if game
                    .executable_names
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(&proc_snap.process_name))
                {
                    return Some(game);
                }
            }
            None
        };

        for proc_snap in running_processes {
            if proc_snap.session_id == 0
                || ProtectedProcesses::is_hard_protected(&proc_snap.process_name)
                || ProtectedProcesses::is_utility_executable(&proc_snap.process_name)
            {
                continue;
            }

            let matched = match_in_slice(proc_snap, true);
            let (game_id, game_name, game_source) = if let Some(matched_game) = matched {
                (
                    matched_game.id.clone(),
                    matched_game.name.clone(),
                    matched_game.source,
                )
            } else if match_in_slice(proc_snap, false).is_some() {
                continue;
            } else if config.use_discord_game_database {
                let Some(dm) = discord_db.match_process(
                    &proc_snap.process_name,
                    proc_snap.executable_path.as_deref(),
                ) else {
                    continue;
                };
                let did = format!("discord:{}", dm.id);
                if config
                    .disabled_discovered_game_ids
                    .iter()
                    .any(|d| d.eq_ignore_ascii_case(&did))
                {
                    continue;
                }
                (did, dm.name, GameSource::DiscordDb)
            } else {
                continue;
            };

            let profile = Self::lookup_game_profile(config, &game_id);

            let info = ActiveGameInfo {
                game_id,
                name: game_name,
                source: game_source,
                pid: proc_snap.pid,
                process_name: proc_snap.process_name.clone(),
                executable_path: proc_snap.executable_path.clone(),
                has_visible_window: proc_snap.has_visible_window,
                working_set_mb: proc_snap.working_set_mb,
                profile,
            };

            if config.require_visible_game_window && !proc_snap.has_visible_window {
                hidden.push(info);
            } else {
                active.push(info);
            }
        }

        (active, hidden)
    }

    fn lookup_game_profile(config: &AppConfig, game_id: &str) -> GameProfileMode {
        if let Some((_, ov)) = config
            .game_profile_overrides
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(game_id))
        {
            return ov.mode;
        }
        config
            .game_profiles
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(game_id))
            .map(|(_, &v)| v)
            .unwrap_or(GameProfileMode::Default)
    }

    fn lookup_game_override<'a>(
        config: &'a AppConfig,
        game_id: &str,
    ) -> Option<&'a GameProfileOverride> {
        config
            .game_profile_overrides
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(game_id))
            .map(|(_, v)| v)
    }

    pub fn resolve_effective_settings(
        active_games: &[ActiveGameInfo],
        is_on_battery: bool,
        config: &AppConfig,
    ) -> EffectiveGameSettings {
        let profile_mode = if is_on_battery && config.use_relaxed_profile_on_battery {
            GameProfileMode::Relaxed
        } else if active_games
            .iter()
            .any(|g| g.profile == GameProfileMode::Competitive)
        {
            GameProfileMode::Competitive
        } else if !active_games.is_empty()
            && active_games
                .iter()
                .all(|g| g.profile == GameProfileMode::Relaxed)
        {
            GameProfileMode::Relaxed
        } else {
            GameProfileMode::Default
        };

        let selected_override: Option<&GameProfileOverride> = active_games
            .iter()
            .filter(|g| g.profile == GameProfileMode::Competitive)
            .find_map(|g| Self::lookup_game_override(config, &g.game_id))
            .or_else(|| {
                active_games
                    .iter()
                    .find_map(|g| Self::lookup_game_override(config, &g.game_id))
            });

        let relaxed = profile_mode == GameProfileMode::Relaxed;
        let ov = selected_override.cloned().unwrap_or_default();
        let has_custom_override = selected_override.is_some_and(GameProfileOverride::has_custom_settings);

        let battery_override_action = if is_on_battery && config.use_relaxed_profile_on_battery {
            Some(config.battery_default_action)
        } else {
            None
        };
        let switch_power_plan = if is_on_battery
            && config.battery_auto_switch_power_plan
            && ov.switch_power_plan.is_none()
        {
            true
        } else {
            ov.switch_power_plan
                .unwrap_or(config.switch_power_plan_in_game && !relaxed)
        };
        let power_plan_guid = if is_on_battery
            && config.battery_auto_switch_power_plan
            && ov.switch_power_plan.is_none()
            && ov
                .power_plan_guid
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
        {
            config
                .battery_power_plan_guid
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| Some("381b4222-f694-41f0-9685-ff5bb260df2e".to_string()))
        } else {
            ov.power_plan_guid
                .filter(|s| !s.trim().is_empty())
                .or_else(|| config.game_power_plan_guid.clone())
        };
        let high_timer_resolution = ov.high_timer_resolution.unwrap_or({
            if is_on_battery && config.battery_disable_high_timer {
                false
            } else {
                config.high_timer_resolution_in_game && !relaxed
            }
        });

        EffectiveGameSettings {
            profile_mode,
            has_custom_override,
            override_default_action: ov.default_action.or(battery_override_action),
            isolate_background_cpu_sets: ov
                .isolate_background_cpu_sets
                .unwrap_or(config.restrict_background_cpu_affinity && !relaxed),
            boost_game_priority: ov
                .boost_game_priority
                .unwrap_or(config.boost_active_game_priority && !relaxed),
            switch_power_plan,
            power_plan_guid,
            high_timer_resolution,
            smart_trim_enabled: ov.smart_trim_enabled.unwrap_or(config.smart_trim_enabled),
            lower_background_io_priority: ov
                .lower_background_io_priority
                .unwrap_or(config.lower_background_io_priority && !relaxed),
            lower_background_memory_priority: ov
                .lower_background_memory_priority
                .unwrap_or(config.lower_background_memory_priority && !relaxed),
            prioritize_game_network_dscp: ov
                .prioritize_game_network_dscp
                .unwrap_or(config.prioritize_game_network_dscp),
            throttle_background_network: ov
                .throttle_background_network
                .unwrap_or(config.throttle_background_network_in_game),
            network_throttle_limit_kbps: ov
                .network_throttle_limit_kbps
                .unwrap_or(config.network_throttle_limit_kbps),
            enable_do_not_disturb: ov
                .enable_do_not_disturb
                .unwrap_or(config.enable_do_not_disturb_in_game),
            pause_windows_update: ov
                .pause_windows_update
                .unwrap_or(config.pause_windows_update_in_game),
            pause_windows_search: ov
                .pause_windows_search
                .unwrap_or(config.pause_windows_search_in_game),
            work_to_game_freeze: ov
                .work_to_game_freeze
                .unwrap_or(config.work_to_game_freeze_enabled && !relaxed),
            pause_background_updaters: ov
                .pause_background_updaters
                .unwrap_or(config.pause_background_updaters_in_game),
            ping_spike_guard_enabled: ov
                .ping_spike_guard
                .unwrap_or(config.ping_spike_guard_enabled && !relaxed),
            stutter_blame_enabled: ov
                .stutter_blame
                .unwrap_or(config.stutter_blame_enabled),
            pause_live_wallpapers: ov
                .pause_live_wallpapers
                .unwrap_or(config.pause_live_wallpapers_in_game),
            stutter_blame_auto_throttle: ov
                .stutter_blame_auto_throttle
                .unwrap_or(config.stutter_blame_auto_throttle),
            freeze_high_vram_background: ov
                .freeze_high_vram_background
                .unwrap_or(config.freeze_high_vram_background_in_game && !relaxed),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_snapshot(
        &self,
        eng: &EngineState,
        config: &AppConfig,
        force_mode: bool,
        active_games: Vec<ActiveGameInfo>,
        hidden_games: Vec<ActiveGameInfo>,
        running_processes: &[RunningProcessSnapshot],
        cpu_percent_by_pid: &HashMap<u32, f64>,
        system_mem_load: i32,
        avail_mem_mb: u64,
        power_status: PowerStatusInfo,
        effective: &EffectiveGameSettings,
        countdown_seconds: Option<i32>,
        temp_pause_remaining: Option<i32>,
        suggested_game: Option<SuggestedGameInfo>,
    ) -> MonitorSnapshot {
        let logs_copy = lock_unpoisoned(&self.shared).logs.clone();

        let mut throttled_list: Vec<ThrottledProcessInfo> = eng
            .throttled_by_pid
            .values()
            .map(|t| {
                let gpu = eng.last_gpu_usage_by_pid.get(&t.pid).copied().unwrap_or_default();
                ThrottledProcessInfo {
                    pid: t.pid,
                    process_name: t.process_name.clone(),
                    executable_path: t.executable_path.clone(),
                    original_priority_class: t.original_priority_class,
                    applied_priority_class: t.applied_priority_class,
                    applied_action: t.applied_action,
                    eco_qos_enabled: t.eco_qos_enabled,
                    is_suspended: t.is_suspended,
                    io_priority_lowered: t.io_priority_lowered,
                    memory_priority_lowered: t.memory_priority_lowered,
                    cpu_sets_restricted: t.cpu_sets_restricted,
                    is_pro_balance: t.is_pro_balance,
                    reason_tag: t.reason_tag.clone(),
                    cpu_percent: t.cpu_percent,
                    working_set_mb: t.working_set_mb,
                    vram_mb: gpu.vram_mb,
                    gpu_percent: gpu.gpu_percent,
                }
            })
            .collect();
        throttled_list.sort_by(|a, b| {
            b.working_set_mb
                .partial_cmp(&a.working_set_mb)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let active_game_pids: HashSet<u32> = active_games.iter().map(|g| g.pid).collect();
        let whitelist_set: HashSet<String> = config
            .rules
            .iter()
            .filter(|r| r.action == ThrottleAction::Ignore)
            .map(|r| AppRule::normalize_process_name(Some(&r.process_name)))
            .collect();
        let current_pid = self.process_controller.current_process_id();

        let active_audio_names: HashSet<String> = running_processes
            .iter()
            .filter(|p| p.is_playing_audio)
            .map(|p| AppRule::normalize_process_name(Some(&p.process_name)))
            .filter(|s| !s.is_empty())
            .collect();

        let mut audio_protected_count = 0usize;
        let mut background_list: Vec<BackgroundProcessInfo> = running_processes
            .iter()
            .filter(|p| {
                p.pid > 4
                    && p.pid != current_pid
                    && !active_game_pids.contains(&p.pid)
                    && !ProtectedProcesses::is_hard_protected(&p.process_name)
            })
            .map(|p| {
                let norm = AppRule::normalize_process_name(Some(&p.process_name));
                let t_opt = eng.throttled_by_pid.get(&p.pid);
                let is_throttled = t_opt.is_some();
                let is_whitelisted = whitelist_set.contains(&norm);
                let has_audio = config.skip_audio_playing_processes
                    && (p.is_playing_audio || active_audio_names.contains(&norm));
                if has_audio && !is_throttled {
                    audio_protected_count += 1;
                }
                let gpu = eng.last_gpu_usage_by_pid.get(&p.pid).copied().unwrap_or_default();
                let status_text = if let Some(t) = t_opt {
                    if t.reason_tag == "Stutter Guard" {
                        "Stutter Guard".to_string()
                    } else if t.reason_tag == "GPU/VRAM" {
                        "GPU/VRAM".to_string()
                    } else if t.reason_tag == "Ping Guard" {
                        "Ping Guard".to_string()
                    } else if t.reason_tag == "Work Freeze" {
                        "Work Freeze".to_string()
                    } else if t.reason_tag == "Апдейтер" {
                        "Апдейтер".to_string()
                    } else if t.is_suspended {
                        "Заморожен".to_string()
                    } else if t.is_pro_balance {
                        "ProBalance".to_string()
                    } else {
                        "Ограничен".to_string()
                    }
                } else if has_audio {
                    "Звук (WASAPI)".to_string()
                } else if is_whitelisted {
                    "Белый список".to_string()
                } else {
                    "Фон".to_string()
                };

                BackgroundProcessInfo {
                    pid: p.pid,
                    process_name: p.process_name.clone(),
                    cpu_percent: cpu_percent_by_pid.get(&p.pid).copied().unwrap_or(0.0),
                    working_set_mb: p.working_set_mb,
                    vram_mb: gpu.vram_mb,
                    gpu_percent: gpu.gpu_percent,
                    status_text,
                    is_throttled,
                    is_whitelisted,
                }
            })
            .collect();

        background_list.sort_by(|a, b| {
            b.is_throttled
                .cmp(&a.is_throttled)
                .then_with(|| {
                    b.cpu_percent
                        .partial_cmp(&a.cpu_percent)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| {
                    b.working_set_mb
                        .partial_cmp(&a.working_set_mb)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        background_list.truncate(200);

        let frozen_work_apps_count = throttled_list
            .iter()
            .filter(|t| t.is_suspended && t.reason_tag == "Work Freeze")
            .count();
        let paused_updaters_count = throttled_list
            .iter()
            .filter(|t| t.reason_tag == "Апдейтер")
            .count();
        let stutter_guard_active_count = throttled_list
            .iter()
            .filter(|t| t.reason_tag == "Stutter Guard")
            .count();
        let gpu_vram_frozen_count = throttled_list
            .iter()
            .filter(|t| t.reason_tag == "GPU/VRAM")
            .count();

        MonitorSnapshot {
            is_game_mode_active: eng.was_game_mode_active,
            is_forced_game_mode: force_mode,
            is_monitoring_enabled: config.monitoring_enabled,
            restore_countdown_seconds: countdown_seconds,
            temporary_pause_remaining_seconds: temp_pause_remaining,
            system_memory_load_percent: system_mem_load,
            available_physical_memory_mb: avail_mem_mb,
            active_profile: effective.profile_mode,
            active_profile_has_overrides: effective.has_custom_override,
            is_cpu_sets_active: eng.was_game_mode_active
                && effective.isolate_background_cpu_sets
                && !eng.deps.cpu_topology.background_cpu_set_ids.is_empty(),
            frozen_work_apps_count,
            paused_updaters_count,
            audio_protected_count,
            boosted_games_count: eng.boosted_games_by_pid.len(),
            is_power_plan_switched: eng.original_power_plan_guid.is_some(),
            is_do_not_disturb_active: eng.original_toast_enabled.is_some(),
            is_on_battery: power_status.is_on_battery,
            battery_percent: power_status.battery_percent,
            has_battery: power_status.has_battery,
            is_high_timer_active: eng
                .deps
                .timer_resolution_service
                .as_ref()
                .is_some_and(|t| t.is_active()),
            is_windows_update_paused: !eng.stopped_update_services.is_empty(),
            is_defender_deferred: eng.defender_disabled_by_us,
            is_network_throttled: eng
                .deps
                .network_qos_service
                .as_ref()
                .is_some_and(|n| n.has_confirmed_background_limit()),
            is_game_dscp_active: eng
                .deps
                .network_qos_service
                .as_ref()
                .is_some_and(|n| n.has_active_game_dscp()),
            is_torrent_controlled: eng
                .deps
                .torrent_control_service
                .as_ref()
                .is_some_and(|t| t.is_controlled()),
            is_etw_active: eng
                .deps
                .etw_telemetry
                .as_ref()
                .is_some_and(|e| e.is_active()),
            is_wallpaper_paused: eng.wallpaper_pause_state.is_active(),
            is_display_managed: eng.display_apply_result.is_managed(),
            stutter_guard_active_count,
            gpu_vram_frozen_count,
            live_fps: eng.live_fps,
            live_one_percent_low_fps: eng.live_one_percent_low_fps,
            stutter_count: eng.live_stutter_count,
            ping_guard_active_count: eng.ping_guard_clamped_pids.len(),
            suggested_game,
            active_games,
            hidden_game_processes: hidden_games,
            throttled_processes: throttled_list,
            background_processes: background_list,
            recent_stutters: eng.recent_stutters.clone(),
            recent_logs: logs_copy,
        }
    }

    fn push_log(logs: &mut Vec<ActivityLogEntry>, message: &str) {
        logs.insert(
            0,
            ActivityLogEntry {
                timestamp: Local::now(),
                message: message.to_string(),
            },
        );
        if logs.len() > 120 {
            logs.truncate(120);
        }
    }

    fn flush_pending_events(&self, events: Vec<PendingMonitorEvent>) {
        for ev in events {
            match ev {
                PendingMonitorEvent::Notification(title, msg) => self.emit_notification(&title, &msg),
                PendingMonitorEvent::HudToast(title, subtitle, active_accent) => {
                    self.emit_hud_toast(&title, &subtitle, active_accent);
                }
                PendingMonitorEvent::SessionCompleted => self.emit_session_completed(),
            }
        }
    }

    fn emit_snapshot(&self, snap: &MonitorSnapshot) {
        if let Ok(cb) = self.callbacks.lock() {
            if let Some(ref f) = cb.on_snapshot {
                f(snap.clone());
            }
        }
    }

    fn emit_notification(&self, title: &str, msg: &str) {
        if let Ok(cb) = self.callbacks.lock() {
            if let Some(ref f) = cb.on_notification {
                f(title.to_string(), msg.to_string());
            }
        }
    }

    fn emit_hud_toast(&self, title: &str, subtitle: &str, active_accent: bool) {
        if let Ok(cb) = self.callbacks.lock() {
            if let Some(ref f) = cb.on_hud_toast {
                f(title.to_string(), subtitle.to_string(), active_accent);
            }
        }
    }

    fn emit_session_completed(&self) {
        if let Ok(cb) = self.callbacks.lock() {
            if let Some(ref f) = cb.on_session_completed {
                f();
            }
        }
    }
}
