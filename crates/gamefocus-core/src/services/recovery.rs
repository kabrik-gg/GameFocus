use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::models::AppConfig;
use crate::native::win32::{atomic_write_file, ProcessPowerThrottlingState};
use crate::services::config::default_app_data_dir;
use crate::services::defender::DefenderControlService;
use crate::services::dnd::DoNotDisturbService;
use crate::services::network_qos::NetworkQoSService;
use crate::services::power_plan::PowerPlanService;
use crate::services::process_controller::{ProcessController, RestoreProcessRequest};
use crate::services::torrent::{TorrentControlService, TorrentRecoverySnapshot};
use crate::services::wallpaper_display::{WallpaperDisplayService, WallpaperPauseState};
use crate::services::windows_services::WindowsServicesControlService;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "PascalCase", default)]
pub struct ModifiedProcessRecoveryRecord {
    pub pid: u32,
    pub process_name: String,
    pub start_time_utc: Option<DateTime<Utc>>,
    pub original_priority_class: u32,
    pub original_power_throttling: Option<ProcessPowerThrottlingState>,
    pub original_io_priority: Option<i32>,
    pub original_memory_priority: Option<u32>,
    pub original_affinity_mask: Option<u64>,
    pub cpu_sets_modified: bool,
    pub original_cpu_set_ids: Vec<u32>,
    pub was_suspended: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "PascalCase", default)]
pub struct ActiveRecoveryState {
    pub original_power_plan_guid: Option<String>,
    pub original_toast_enabled: Option<u32>,
    pub stopped_services: Vec<String>,
    pub defender_scan_disabled: bool,
    pub network_qos_applied: bool,
    pub paused_wallpaper_engine_exe: Option<String>,
    pub paused_lively_exe: Option<String>,
    pub original_display_hz: Option<u32>,
    pub secondary_monitors_disabled: bool,
    pub original_display_topology: Option<u32>,
    pub torrent_recovery: Option<TorrentRecoverySnapshot>,
    pub processes: Vec<ModifiedProcessRecoveryRecord>,
}

impl ActiveRecoveryState {
    pub fn has_pending(&self) -> bool {
        self.original_power_plan_guid.is_some()
            || self.original_toast_enabled.is_some()
            || !self.stopped_services.is_empty()
            || self.defender_scan_disabled
            || self.network_qos_applied
            || self.paused_wallpaper_engine_exe.is_some()
            || self.paused_lively_exe.is_some()
            || self.original_display_hz.is_some()
            || self.secondary_monitors_disabled
            || self.torrent_recovery.is_some()
            || !self.processes.is_empty()
    }
}

impl ModifiedProcessRecoveryRecord {
    /// Returns true once all changes are restored or the original process is gone.
    pub fn try_restore(&mut self, controller: &dyn ProcessController) -> bool {
        let request = RestoreProcessRequest {
            pid: self.pid,
            expected_start_time_utc: self.start_time_utc,
            original_priority_class: self.original_priority_class,
            original_power_throttling: self.original_power_throttling,
            original_io_priority: self.original_io_priority,
            original_memory_priority: self.original_memory_priority,
            restore_cpu_sets: self.cpu_sets_modified,
            original_cpu_set_ids: self.original_cpu_set_ids.clone(),
            was_suspended: self.was_suspended,
        };
        let Some(remaining) = controller.restore_process_remaining(&request) else {
            return true;
        };
        self.original_priority_class = remaining.original_priority_class;
        self.original_power_throttling = remaining.original_power_throttling;
        self.original_io_priority = remaining.original_io_priority;
        self.original_memory_priority = remaining.original_memory_priority;
        self.cpu_sets_modified = remaining.restore_cpu_sets;
        self.original_cpu_set_ids = remaining.original_cpu_set_ids;
        self.was_suspended = remaining.was_suspended;
        false
    }
}

#[derive(Debug, Default)]
enum WrittenRecoveryState {
    #[default]
    Unknown,
    Missing,
    Saved(Box<ActiveRecoveryState>),
}

#[derive(Debug, Clone)]
pub struct RecoveryStateService {
    pub state_file_path: PathBuf,
    written: Arc<Mutex<WrittenRecoveryState>>,
}

impl RecoveryStateService {
    pub fn new(config_directory: Option<PathBuf>) -> Self {
        let dir = config_directory.unwrap_or_else(default_app_data_dir);
        Self {
            state_file_path: dir.join("active_state.json"),
            written: Arc::default(),
        }
    }

    pub fn load_state(&self) -> Result<Option<ActiveRecoveryState>, String> {
        match fs::read(&self.state_file_path) {
            Ok(raw) => serde_json::from_slice(&raw).map(Some).map_err(|err| err.to_string()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.to_string()),
        }
    }

    pub fn save_state(&self, state: &ActiveRecoveryState) -> Result<(), String> {
        let mut state = state.clone();
        state.processes.sort_by_key(|record| (record.pid, record.start_time_utc));
        let mut written = self.written.lock().unwrap_or_else(|error| error.into_inner());
        if matches!(&*written, WrittenRecoveryState::Saved(previous) if **previous == state)
            && self.state_file_path.is_file()
        {
            return Ok(());
        }
        let json = serde_json::to_vec_pretty(&state).map_err(|error| error.to_string())?;
        atomic_write_file(&self.state_file_path, &json)?;
        *written = WrittenRecoveryState::Saved(Box::new(state));
        Ok(())
    }

    pub fn clear_state(&self) -> Result<(), String> {
        let mut written = self.written.lock().unwrap_or_else(|error| error.into_inner());
        if matches!(*written, WrittenRecoveryState::Missing) {
            return Ok(());
        }
        match fs::remove_file(&self.state_file_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        *written = WrittenRecoveryState::Missing;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn recover_from_crash(
        &self,
        process_controller: &dyn ProcessController,
        power_plan_service: Option<&PowerPlanService>,
        dnd_service: Option<&DoNotDisturbService>,
        services_control: Option<&WindowsServicesControlService>,
        defender_control: Option<&DefenderControlService>,
        network_qos: Option<&mut NetworkQoSService>,
    ) -> usize {
        self.recover_from_crash_with_display(
            process_controller,
            power_plan_service,
            dnd_service,
            services_control,
            defender_control,
            network_qos,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn recover_from_crash_with_display(
        &self,
        process_controller: &dyn ProcessController,
        power_plan_service: Option<&PowerPlanService>,
        dnd_service: Option<&DoNotDisturbService>,
        services_control: Option<&WindowsServicesControlService>,
        defender_control: Option<&DefenderControlService>,
        network_qos: Option<&mut NetworkQoSService>,
        wallpaper_display: Option<&WallpaperDisplayService>,
    ) -> usize {
        self.recover_from_crash_full(
            process_controller,
            power_plan_service,
            dnd_service,
            services_control,
            defender_control,
            network_qos,
            wallpaper_display,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn recover_from_crash_full(
        &self,
        process_controller: &dyn ProcessController,
        power_plan_service: Option<&PowerPlanService>,
        dnd_service: Option<&DoNotDisturbService>,
        services_control: Option<&WindowsServicesControlService>,
        defender_control: Option<&DefenderControlService>,
        network_qos: Option<&mut NetworkQoSService>,
        wallpaper_display: Option<&WallpaperDisplayService>,
        torrent_control: Option<(&mut TorrentControlService, &AppConfig)>,
    ) -> usize {
        let Ok(Some(mut state)) = self.load_state() else {
            return 0;
        };
        let process_count = state.processes.len();
        state.processes.retain_mut(|record| !record.try_restore(process_controller));
        let recovered = process_count - state.processes.len();

        if let Some(guid) = state.original_power_plan_guid.as_deref() {
            if power_plan_service.is_some_and(|service| service.set_active_plan(guid)) {
                state.original_power_plan_guid = None;
            }
        }
        if state.original_toast_enabled.is_some()
            && dnd_service.is_some_and(|service| service.restore(state.original_toast_enabled))
        {
            state.original_toast_enabled = None;
        }
        if let Some(service) = services_control {
            state.stopped_services = service.restore_services(&state.stopped_services);
        }
        if state.defender_scan_disabled
            && defender_control.is_some_and(|service| service.restore_scheduled_scan(true))
        {
            state.defender_scan_disabled = false;
        }
        if state.network_qos_applied && network_qos.is_some_and(NetworkQoSService::clear_policies) {
            state.network_qos_applied = false;
        }
        if let Some(service) = wallpaper_display {
            let paused = WallpaperPauseState {
                wallpaper_engine_exe: state.paused_wallpaper_engine_exe.take(),
                lively_exe: state.paused_lively_exe.take(),
            };
            let remaining = service.resume_live_wallpapers(&paused);
            state.paused_wallpaper_engine_exe = remaining.wallpaper_engine_exe;
            state.paused_lively_exe = remaining.lively_exe;
            if service.restore_display_settings_with_topology(
                state.original_display_hz,
                state.secondary_monitors_disabled,
                state.original_display_topology,
            ) {
                state.original_display_hz = None;
                state.secondary_monitors_disabled = false;
                state.original_display_topology = None;
            }
        }

        if let (Some((service, config)), Some(snapshot)) = (torrent_control, state.torrent_recovery.as_ref()) {
            service.restore_from_snapshot(snapshot, config);
            state.torrent_recovery = service.recovery_snapshot();
        }

        if state.has_pending() {
            let _ = self.save_state(&state);
        } else {
            let _ = self.clear_state();
        }
        recovered
    }
}
