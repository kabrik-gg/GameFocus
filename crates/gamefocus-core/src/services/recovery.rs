use std::fs;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ACCESS_DENIED};
use windows_sys::Win32::System::Threading::OpenProcess;

use crate::models::AppConfig;
use crate::native::win32::{atomic_write_file, ScopedHandle, PROCESS_QUERY_LIMITED_INFORMATION};
use crate::services::config::default_app_data_dir;
use crate::services::defender::DefenderControlService;
use crate::services::dnd::DoNotDisturbService;
use crate::services::network_qos::NetworkQoSService;
use crate::services::power_plan::PowerPlanService;
use crate::services::process_controller::{ProcessController, RestoreProcessRequest};
use crate::services::startup::StartupService;
use crate::services::torrent::{TorrentControlService, TorrentRecoverySnapshot};
use crate::services::wallpaper_display::{WallpaperDisplayService, WallpaperPauseState};
use crate::services::windows_services::WindowsServicesControlService;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct ModifiedProcessRecoveryRecord {
    pub pid: u32,
    pub process_name: String,
    pub start_time_utc: Option<DateTime<Utc>>,
    pub original_priority_class: u32,
    pub original_io_priority: Option<i32>,
    pub original_memory_priority: Option<u32>,
    pub original_affinity_mask: Option<u64>,
    pub cpu_sets_modified: bool,
    pub original_cpu_set_ids: Vec<u32>,
    pub was_suspended: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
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
    pub torrent_recovery: Option<TorrentRecoverySnapshot>,
    pub processes: Vec<ModifiedProcessRecoveryRecord>,
}

fn is_pid_potentially_alive(pid: u32) -> bool {
    if pid <= 4 {
        return false;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if !h.is_null() {
            let _guard = ScopedHandle(h);
            return true;
        }
        GetLastError() == ERROR_ACCESS_DENIED
    }
}

#[derive(Debug, Clone)]
pub struct RecoveryStateService {
    pub state_file_path: PathBuf,
}

impl RecoveryStateService {
    pub fn new(config_directory: Option<PathBuf>) -> Self {
        let dir = config_directory.unwrap_or_else(default_app_data_dir);
        Self {
            state_file_path: dir.join("active_state.json"),
        }
    }

    pub fn save_state(&self, state: &ActiveRecoveryState) {
        if let Ok(json) = serde_json::to_string_pretty(state) {
            let _ = atomic_write_file(&self.state_file_path, json.as_bytes());
        }
    }

    pub fn clear_state(&self) {
        if self.state_file_path.exists() {
            let _ = fs::remove_file(&self.state_file_path);
        }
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
        if !self.state_file_path.exists() {
            return 0;
        }

        let is_elevated = StartupService::is_current_process_elevated();
        let mut recovered = 0usize;
        let mut remaining = ActiveRecoveryState::default();
        let mut has_remaining = false;

        if let Ok(json) = fs::read_to_string(&self.state_file_path) {
            if let Ok(state) = serde_json::from_str::<ActiveRecoveryState>(&json) {
                for proc_rec in state.processes {
                    let req = RestoreProcessRequest {
                        pid: proc_rec.pid,
                        expected_start_time_utc: proc_rec.start_time_utc,
                        original_priority_class: proc_rec.original_priority_class,
                        original_power_throttling: None,
                        original_io_priority: proc_rec.original_io_priority,
                        original_memory_priority: proc_rec.original_memory_priority,
                        restore_cpu_sets: proc_rec.cpu_sets_modified,
                        original_cpu_set_ids: proc_rec.original_cpu_set_ids.clone(),
                        was_suspended: proc_rec.was_suspended,
                    };
                    if process_controller.restore_process(&req) {
                        recovered += 1;
                    } else if !is_elevated && is_pid_potentially_alive(proc_rec.pid) {
                        remaining.processes.push(proc_rec);
                        has_remaining = true;
                    }
                }

                if let (Some(pps), Some(guid)) =
                    (power_plan_service, state.original_power_plan_guid.as_deref())
                {
                    if !guid.trim().is_empty() {
                        pps.set_active_plan(guid);
                    }
                }

                if let (Some(dnd), Some(toast)) = (dnd_service, state.original_toast_enabled) {
                    dnd.restore(Some(toast));
                }

                if !state.stopped_services.is_empty() {
                    if is_elevated {
                        if let Some(sc) = services_control {
                            sc.restore_services(&state.stopped_services);
                        }
                    } else {
                        remaining.stopped_services = state.stopped_services;
                        has_remaining = true;
                    }
                }

                if state.defender_scan_disabled {
                    if is_elevated {
                        if let Some(dc) = defender_control {
                            dc.restore_scheduled_scan(true);
                        }
                    } else {
                        remaining.defender_scan_disabled = true;
                        has_remaining = true;
                    }
                }

                if state.network_qos_applied {
                    if is_elevated {
                        if let Some(nq) = network_qos {
                            nq.clear_policies();
                        }
                    } else {
                        remaining.network_qos_applied = true;
                        has_remaining = true;
                    }
                }

                if let Some(wd) = wallpaper_display {
                    let wp = WallpaperPauseState {
                        wallpaper_engine_exe: state.paused_wallpaper_engine_exe,
                        lively_exe: state.paused_lively_exe,
                    };
                    if wp.is_active() {
                        wd.resume_live_wallpapers(&wp);
                    }
                    if state.original_display_hz.is_some() || state.secondary_monitors_disabled {
                        wd.restore_display_settings(
                            state.original_display_hz,
                            state.secondary_monitors_disabled,
                        );
                    }
                }

                if let (Some((tc, cfg)), Some(tr)) = (torrent_control, state.torrent_recovery) {
                    tc.restore_from_snapshot(&tr, cfg);
                }
            }
        }

        if has_remaining {
            self.save_state(&remaining);
        } else {
            self.clear_state();
        }
        recovered
    }
}
