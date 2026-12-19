use std::collections::HashSet;

use chrono::{DateTime, Utc};
use serde::Serialize;
use windows_sys::Win32::Foundation::{GetLastError, BOOL, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, HWND, LPARAM, RECT, STILL_ACTIVE};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, GetPriorityClass, GetProcessIoCounters,
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, SetPriorityClass, TerminateProcess,
    IO_COUNTERS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowRect, IsWindowVisible,
};

use crate::models::{AppRule, ThrottleAction};
use crate::native::audio::get_active_audio_process_ids;
use crate::services::protected::ProtectedProcesses;
use crate::native::win32::{
    filetime_to_ms, filetime_to_utc, from_wide_slice, get_memory_priority,
    get_power_throttling_state, get_process_default_cpu_sets, is_window_cloaked,
    nt_query_io_priority, nt_resume_process, nt_set_io_priority, nt_suspend_process,
    process_id_to_session_id, resolve_real_window_pid, set_memory_priority,
    set_power_throttling_state, set_process_default_cpu_sets,
    ProcessPowerThrottlingState, ScopedHandle, ABOVE_NORMAL_PRIORITY_CLASS,
    BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, IO_PRIORITY_VERY_LOW,
    MEMORY_PRIORITY_VERY_LOW, MONITOR_DEFAULTTONEAREST, NORMAL_PRIORITY_CLASS,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, PROCESS_SET_LIMITED_INFORMATION,
    PROCESS_SET_QUOTA, PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE,
};

#[derive(Debug, Clone, Default, Serialize)]
pub struct RunningProcessSnapshot {
    pub pid: u32,
    pub parent_pid: u32,
    pub process_name: String,
    pub executable_path: Option<String>,
    pub session_id: u32,
    pub start_time_utc: Option<DateTime<Utc>>,
    pub cpu_total_time_ms: f64,
    pub working_set_mb: f64,
    pub disk_io_bytes: u64,
    pub page_fault_count: u32,
    pub has_visible_window: bool,
    pub is_playing_audio: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ThrottleOptions {
    pub expected_start_time_utc: Option<DateTime<Utc>>,
    pub action: ThrottleAction,
    pub lower_io_priority: bool,
    pub lower_memory_priority: bool,
    pub restrict_cpu_set_ids: Option<Vec<u32>>,
    pub known_original_memory_priority: Option<u32>,
    pub known_original_cpu_set_ids: Option<Vec<u32>>,
}

#[derive(Debug, Clone, Default)]
pub struct ThrottleApplyResult {
    pub success: bool,
    pub original_priority_class: u32,
    pub applied_priority_class: u32,
    pub original_power_throttling: Option<ProcessPowerThrottlingState>,
    pub original_io_priority: Option<i32>,
    pub original_memory_priority: Option<u32>,
    pub original_cpu_set_ids: Option<Vec<u32>>,
    pub eco_qos_enabled: bool,
    pub io_priority_lowered: bool,
    pub memory_priority_lowered: bool,
    pub cpu_sets_restricted: bool,
    pub is_suspended: bool,
}

#[derive(Debug, Clone, Default)]
pub struct BoostApplyResult {
    pub success: bool,
    pub original_priority_class: u32,
    pub original_power_throttling: Option<ProcessPowerThrottlingState>,
}

#[derive(Debug, Clone, Default)]
pub struct RestoreProcessRequest {
    pub pid: u32,
    pub expected_start_time_utc: Option<DateTime<Utc>>,
    pub original_priority_class: u32,
    pub original_power_throttling: Option<ProcessPowerThrottlingState>,
    pub original_io_priority: Option<i32>,
    pub original_memory_priority: Option<u32>,
    pub restore_cpu_sets: bool,
    pub original_cpu_set_ids: Vec<u32>,
    pub was_suspended: bool,
}

#[derive(Debug, Clone)]
pub struct ForegroundWindowInfo {
    pub pid: u32,
    pub is_fullscreen: bool,
    pub is_d3d_fullscreen: bool,
    pub process_name: String,
    pub executable_path: Option<String>,
}

pub trait ProcessController: Send + Sync {
    fn current_process_id(&self) -> u32;
    fn current_session_id(&self) -> u32;
    fn get_session_processes(&self) -> Vec<RunningProcessSnapshot>;
    fn get_foreground_process_id(&self) -> Option<u32>;
    fn get_foreground_window_info(&self) -> Option<ForegroundWindowInfo>;
    fn get_system_memory_load_percent(&self) -> i32;
    fn get_available_physical_memory_mb(&self) -> u64;
    fn get_active_audio_process_ids(&self) -> HashSet<u32>;

    #[allow(clippy::too_many_arguments)]
    fn apply_throttle(
        &self,
        pid: u32,
        options: &ThrottleOptions,
        known_original_priority: Option<u32>,
        known_original_throttling: Option<ProcessPowerThrottlingState>,
        known_original_io_priority: Option<i32>,
        was_suspended: bool,
    ) -> ThrottleApplyResult;

    fn apply_game_boost(
        &self,
        pid: u32,
        expected_start_time_utc: Option<DateTime<Utc>>,
        boost_priority: bool,
    ) -> BoostApplyResult;
    fn trim_working_set(&self, pid: u32, expected_start_time_utc: Option<DateTime<Utc>>) -> f64;
    fn resume_process_fast(&self, pid: u32, start_time_utc: DateTime<Utc>) -> bool;
    fn query_process_name_by_pid(&self, pid: u32) -> Option<String>;
    fn query_process_start_time(&self, pid: u32) -> Option<DateTime<Utc>>;
    fn kill_process(&self, pid: u32, expected_start_time_utc: Option<DateTime<Utc>>) -> bool;
    fn restore_process(&self, request: &RestoreProcessRequest) -> bool;

    /// Returns only operations still required after this attempt.
    fn restore_process_remaining(&self, request: &RestoreProcessRequest) -> Option<RestoreProcessRequest> {
        (!self.restore_process(request)).then(|| request.clone())
    }
}

pub struct Win32ProcessController {
    current_pid: u32,
    current_session_id: u32,
}

impl Default for Win32ProcessController {
    fn default() -> Self {
        Self::new()
    }
}

impl Win32ProcessController {
    pub fn trim_current_process_working_set() -> f64 {
        unsafe {
            let handle = GetCurrentProcess();
            let before_mb = Self::query_memory_stats(handle).0;
            if K32EmptyWorkingSet(handle) == 0 {
                return 0.0;
            }
            let after_mb = Self::query_memory_stats(handle).0;
            let freed = before_mb - after_mb;
            if freed > 0.0 {
                (freed * 10.0).round() / 10.0
            } else {
                0.0
            }
        }
    }

    pub fn new() -> Self {
        let current_pid = unsafe { GetCurrentProcessId() };
        let current_session_id = process_id_to_session_id(current_pid).unwrap_or(0);
        Self {
            current_pid,
            current_session_id,
        }
    }

    fn query_executable_path(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<String> {
        unsafe {
            let mut buf = [0u16; 1024];
            let mut size = buf.len() as u32;
            if QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) != 0 && size > 0 {
                return Some(String::from_utf16_lossy(&buf[..size as usize]));
            }
        }
        None
    }

    fn query_memory_stats(handle: windows_sys::Win32::Foundation::HANDLE) -> (f64, u32) {
        unsafe {
            let mut pmc: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if K32GetProcessMemoryInfo(handle, &mut pmc, pmc.cb) != 0 {
                let ws_mb = ((pmc.WorkingSetSize as f64) / (1024.0 * 1024.0) * 10.0).round() / 10.0;
                return (ws_mb, pmc.PageFaultCount);
            }
        }
        (0.0, 0)
    }

    fn query_disk_io_bytes(handle: windows_sys::Win32::Foundation::HANDLE) -> u64 {
        unsafe {
            let mut io: IO_COUNTERS = std::mem::zeroed();
            if GetProcessIoCounters(handle, &mut io) != 0 {
                return io.ReadTransferCount.saturating_add(io.WriteTransferCount);
            }
        }
        0
    }

    fn get_visible_window_pids() -> HashSet<u32> {
        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            if IsWindowVisible(hwnd) != 0 && !is_window_cloaked(hwnd) {
                let pid = resolve_real_window_pid(hwnd);
                if pid > 4 {
                    let set = &mut *(lparam as *mut HashSet<u32>);
                    set.insert(pid);
                }
            }
            1
        }

        let mut pids = HashSet::new();
        unsafe {
            let _ = EnumWindows(Some(enum_cb), &mut pids as *mut HashSet<u32> as LPARAM);
        }
        pids
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_suspend(
        pid: u32,
        expected_start_time_utc: Option<DateTime<Utc>>,
        known_original_priority: Option<u32>,
        known_original_throttling: Option<ProcessPowerThrottlingState>,
        known_original_io_priority: Option<i32>,
        known_original_memory_priority: Option<u32>,
        known_original_cpu_set_ids: Option<Vec<u32>>,
        lower_memory_priority: bool,
        already_suspended: bool,
    ) -> ThrottleApplyResult {
        unsafe {
            let mut handle = OpenProcess(
                PROCESS_SUSPEND_RESUME
                    | PROCESS_SET_INFORMATION
                    | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            );
            if handle.is_null() {
                handle = OpenProcess(
                    PROCESS_SUSPEND_RESUME | PROCESS_QUERY_LIMITED_INFORMATION,
                    0,
                    pid,
                );
            }
            if handle.is_null() {
                return ThrottleApplyResult::default();
            }
            let _guard = ScopedHandle(handle);

            if !matches_expected_start_time(handle, expected_start_time_utc) {
                return ThrottleApplyResult::default();
            }

            let mut applied_priority = GetPriorityClass(handle);
            if applied_priority == 0 {
                applied_priority = known_original_priority.unwrap_or(NORMAL_PRIORITY_CLASS);
            }

            if !already_suspended && nt_suspend_process(handle) != 0 {
                return ThrottleApplyResult::default();
            }

            let (memory_priority_lowered, out_original_memory_priority) = if lower_memory_priority {
                let orig_mem =
                    known_original_memory_priority.or_else(|| get_memory_priority(handle));
                if orig_mem.is_some() && set_memory_priority(handle, MEMORY_PRIORITY_VERY_LOW) {
                    (true, orig_mem)
                } else {
                    (false, known_original_memory_priority)
                }
            } else if let Some(original) = known_original_memory_priority {
                if set_memory_priority(handle, original) {
                    (false, None)
                } else {
                    (false, Some(original))
                }
            } else {
                (false, None)
            };

            ThrottleApplyResult {
                success: true,
                original_priority_class: known_original_priority.unwrap_or(0),
                applied_priority_class: applied_priority,
                original_power_throttling: known_original_throttling,
                original_io_priority: known_original_io_priority,
                original_memory_priority: out_original_memory_priority,
                original_cpu_set_ids: known_original_cpu_set_ids,
                eco_qos_enabled: false,
                io_priority_lowered: false,
                memory_priority_lowered,
                cpu_sets_restricted: false,
                is_suspended: true,
            }
        }
    }
}

unsafe fn process_start_time(handle: HANDLE) -> Option<DateTime<Utc>> {
    let (mut creation, mut exit, mut kernel, mut user): (FILETIME, FILETIME, FILETIME, FILETIME) =
        unsafe { std::mem::zeroed() };
    if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return None;
    }
    filetime_to_utc(creation)
}

unsafe fn matches_expected_start_time(handle: HANDLE, expected: Option<DateTime<Utc>>) -> bool {
    match expected {
        None => true,
        Some(exp) => process_start_time(handle) == Some(exp),
    }
}

impl ProcessController for Win32ProcessController {
    fn current_process_id(&self) -> u32 {
        self.current_pid
    }

    fn current_session_id(&self) -> u32 {
        self.current_session_id
    }

    fn get_session_processes(&self) -> Vec<RunningProcessSnapshot> {
        let visible_pids = Self::get_visible_window_pids();
        let audio_pids = self.get_active_audio_process_ids();
        let mut results = Vec::new();

        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
                return results;
            }
            let _snap_guard = ScopedHandle(snap);

            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

            if Process32FirstW(snap, &mut entry) == 0 {
                return results;
            }

            loop {
                let pid = entry.th32ProcessID;
                if pid > 4 {
                    if let Some(session_id) = process_id_to_session_id(pid) {
                        let raw_name = from_wide_slice(&entry.szExeFile);
                        let norm = AppRule::normalize_process_name(Some(&raw_name));
                        let include = if norm.is_empty() {
                            false
                        } else if session_id == self.current_session_id {
                            true
                        } else if session_id == 0 {
                            ProtectedProcesses::is_safe_throttleable_session0(&norm)
                        } else {
                            false
                        };

                        if include {
                            let mut exe_path = None;
                            let mut start_time_utc = None;
                            let mut cpu_total_ms = 0.0;
                            let mut working_set_mb = 0.0;
                            let mut page_fault_count = 0u32;
                            let mut disk_io_bytes = 0u64;

                            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                            if !h.is_null() {
                                let _h_guard = ScopedHandle(h);
                                exe_path = Self::query_executable_path(h);
                                let (ws_mb, faults) = Self::query_memory_stats(h);
                                working_set_mb = ws_mb;
                                page_fault_count = faults;
                                disk_io_bytes = Self::query_disk_io_bytes(h);
                                let mut creation: FILETIME = std::mem::zeroed();
                                let mut exit: FILETIME = std::mem::zeroed();
                                let mut kernel: FILETIME = std::mem::zeroed();
                                let mut user: FILETIME = std::mem::zeroed();
                                if GetProcessTimes(
                                    h,
                                    &mut creation,
                                    &mut exit,
                                    &mut kernel,
                                    &mut user,
                                ) != 0
                                {
                                    start_time_utc = filetime_to_utc(creation);
                                    cpu_total_ms = filetime_to_ms(kernel) + filetime_to_ms(user);
                                }
                            }

                            results.push(RunningProcessSnapshot {
                                pid,
                                parent_pid: entry.th32ParentProcessID,
                                process_name: norm,
                                executable_path: exe_path,
                                session_id,
                                start_time_utc,
                                cpu_total_time_ms: cpu_total_ms,
                                working_set_mb,
                                disk_io_bytes,
                                page_fault_count,
                                has_visible_window: visible_pids.contains(&pid),
                                is_playing_audio: audio_pids.contains(&pid),
                            });
                        }
                    }
                }

                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }

        results
    }

    fn get_foreground_process_id(&self) -> Option<u32> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() {
                return None;
            }
            let pid = resolve_real_window_pid(hwnd);
            if pid > 0 {
                Some(pid)
            } else {
                None
            }
        }
    }

    fn get_foreground_window_info(&self) -> Option<ForegroundWindowInfo> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() || IsWindowVisible(hwnd) == 0 {
                return None;
            }
            let pid = resolve_real_window_pid(hwnd);
            if pid <= 4 {
                return None;
            }

            let mut is_fullscreen = false;
            let mut rect: RECT = std::mem::zeroed();
            if GetWindowRect(hwnd, &mut rect) != 0 {
                let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                if !hmon.is_null() {
                    let mut mi: MONITORINFO = std::mem::zeroed();
                    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                    if GetMonitorInfoW(hmon, &mut mi) != 0 {
                        let w = rect.right - rect.left;
                        let h = rect.bottom - rect.top;
                        let mon_w = mi.rcMonitor.right - mi.rcMonitor.left;
                        let mon_h = mi.rcMonitor.bottom - mi.rcMonitor.top;
                        is_fullscreen = mon_w > 0
                            && mon_h > 0
                            && w >= mon_w - 4
                            && h >= mon_h - 4
                            && rect.left <= mi.rcMonitor.left + 4
                            && rect.top <= mi.rcMonitor.top + 4;
                    }
                }
            }

            let mut proc_name = String::new();
            let mut exe_path = None;
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if !h.is_null() {
                let _guard = ScopedHandle(h);
                exe_path = Self::query_executable_path(h);
                if let Some(ref p) = exe_path {
                    proc_name = AppRule::normalize_process_name(Some(p));
                }
            }

            let is_d3d_fullscreen = crate::native::win32::is_d3d_fullscreen_active();
            is_fullscreen = is_fullscreen || is_d3d_fullscreen;

            Some(ForegroundWindowInfo {
                pid,
                is_fullscreen,
                is_d3d_fullscreen,
                process_name: proc_name,
                executable_path: exe_path,
            })
        }
    }

    fn get_system_memory_load_percent(&self) -> i32 {
        unsafe {
            let mut mem: MEMORYSTATUSEX = std::mem::zeroed();
            mem.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut mem) != 0 {
                return (mem.dwMemoryLoad as i32).clamp(0, 100);
            }
        }
        0
    }

    fn get_available_physical_memory_mb(&self) -> u64 {
        unsafe {
            let mut mem: MEMORYSTATUSEX = std::mem::zeroed();
            mem.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut mem) != 0 {
                return mem.ullAvailPhys / (1024 * 1024);
            }
        }
        0
    }

    fn get_active_audio_process_ids(&self) -> HashSet<u32> {
        get_active_audio_process_ids()
    }

    fn apply_throttle(
        &self,
        pid: u32,
        options: &ThrottleOptions,
        known_original_priority: Option<u32>,
        known_original_throttling: Option<ProcessPowerThrottlingState>,
        known_original_io_priority: Option<i32>,
        was_suspended: bool,
    ) -> ThrottleApplyResult {
        if options.action == ThrottleAction::Ignore {
            return ThrottleApplyResult::default();
        }
        if options.action == ThrottleAction::Suspend {
            return Self::apply_suspend(
                pid,
                options.expected_start_time_utc,
                known_original_priority,
                known_original_throttling,
                known_original_io_priority,
                options.known_original_memory_priority,
                options.known_original_cpu_set_ids.clone(),
                options.lower_memory_priority,
                was_suspended,
            );
        }

        unsafe {
            let mut access = PROCESS_SET_INFORMATION
                | PROCESS_SET_LIMITED_INFORMATION
                | PROCESS_QUERY_LIMITED_INFORMATION;
            if was_suspended {
                access |= PROCESS_SUSPEND_RESUME;
            }
            let mut handle = OpenProcess(access, 0, pid);
            if handle.is_null() {
                let mut fallback_access =
                    PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION;
                if was_suspended {
                    fallback_access |= PROCESS_SUSPEND_RESUME;
                }
                handle = OpenProcess(fallback_access, 0, pid);
            }
            if handle.is_null() {
                return ThrottleApplyResult::default();
            }
            let _guard = ScopedHandle(handle);

            if !matches_expected_start_time(handle, options.expected_start_time_utc) {
                return ThrottleApplyResult::default();
            }

            let original_priority =
                known_original_priority.unwrap_or_else(|| GetPriorityClass(handle));
            if original_priority == 0 || (was_suspended && nt_resume_process(handle) != 0) {
                return ThrottleApplyResult::default();
            }

            let original_throttling =
                known_original_throttling.or_else(|| get_power_throttling_state(handle));
            let original_io = known_original_io_priority.or_else(|| nt_query_io_priority(handle));
            let original_memory_priority =
                options.known_original_memory_priority.or_else(|| get_memory_priority(handle));
            let original_cpu_set_ids = options
                .known_original_cpu_set_ids
                .clone()
                .or_else(|| get_process_default_cpu_sets(handle));

            let target_priority = match options.action {
                ThrottleAction::Idle => IDLE_PRIORITY_CLASS,
                ThrottleAction::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
                _ => original_priority,
            };

            let (priority_applied, out_original_priority) = match options.action {
                ThrottleAction::Idle | ThrottleAction::BelowNormal => {
                    if SetPriorityClass(handle, target_priority) != 0 {
                        (true, original_priority)
                    } else {
                        (false, known_original_priority.unwrap_or(0))
                    }
                }
                _ => {
                    if let Some(orig) = known_original_priority.filter(|&p| p != 0) {
                        if SetPriorityClass(handle, orig) != 0 {
                            (true, 0)
                        } else {
                            (false, orig)
                        }
                    } else {
                        (true, 0)
                    }
                }
            };

            let eco_state = ProcessPowerThrottlingState {
                version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                state_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            };
            let eco_applied = set_power_throttling_state(handle, &eco_state);
            let out_original_throttling = if eco_applied {
                original_throttling
            } else {
                known_original_throttling
            };

            let (io_lowered, out_original_io) = if options.lower_io_priority {
                if nt_set_io_priority(handle, IO_PRIORITY_VERY_LOW) {
                    (true, original_io)
                } else {
                    (false, known_original_io_priority)
                }
            } else if let Some(orig_io) = known_original_io_priority {
                if nt_set_io_priority(handle, orig_io) {
                    (false, None)
                } else {
                    (false, Some(orig_io))
                }
            } else {
                (false, None)
            };

            let (memory_priority_lowered, out_original_memory_priority) =
                if options.lower_memory_priority {
                    if set_memory_priority(handle, MEMORY_PRIORITY_VERY_LOW) {
                        (true, original_memory_priority)
                    } else {
                        (false, options.known_original_memory_priority)
                    }
                } else if let Some(orig_mem) = options.known_original_memory_priority {
                    if set_memory_priority(handle, orig_mem) {
                        (false, None)
                    } else {
                        (false, Some(orig_mem))
                    }
                } else {
                    (false, None)
                };

            let (cpu_sets_restricted, out_original_cpu_set_ids) =
                if let Some(ref ids) = options.restrict_cpu_set_ids {
                    if !ids.is_empty() && set_process_default_cpu_sets(handle, ids) {
                        (true, original_cpu_set_ids)
                    } else {
                        (false, options.known_original_cpu_set_ids.clone())
                    }
                } else if let Some(ref orig_ids) = options.known_original_cpu_set_ids {
                    if set_process_default_cpu_sets(handle, orig_ids) {
                        (false, None)
                    } else {
                        (false, Some(orig_ids.clone()))
                    }
                } else {
                    (false, None)
                };

            if !was_suspended
                && !priority_applied
                && !eco_applied
                && !io_lowered
                && !memory_priority_lowered
                && !cpu_sets_restricted
            {
                return ThrottleApplyResult::default();
            }

            let mut effective_priority = GetPriorityClass(handle);
            if effective_priority == 0 {
                effective_priority = target_priority;
            }

            ThrottleApplyResult {
                success: true,
                original_priority_class: out_original_priority,
                applied_priority_class: effective_priority,
                original_power_throttling: out_original_throttling,
                original_io_priority: out_original_io,
                original_memory_priority: out_original_memory_priority,
                original_cpu_set_ids: out_original_cpu_set_ids,
                eco_qos_enabled: eco_applied,
                io_priority_lowered: io_lowered,
                memory_priority_lowered,
                cpu_sets_restricted,
                is_suspended: false,
            }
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

        unsafe {
            let handle = OpenProcess(
                PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            );
            if handle.is_null() {
                return BoostApplyResult::default();
            }
            let _guard = ScopedHandle(handle);

            if !matches_expected_start_time(handle, expected_start_time_utc) {
                return BoostApplyResult::default();
            }

            let original_priority = GetPriorityClass(handle);
            if original_priority == 0 {
                return BoostApplyResult::default();
            }

            let original_throttling = get_power_throttling_state(handle);
            let should_raise = matches!(
                original_priority,
                NORMAL_PRIORITY_CLASS | BELOW_NORMAL_PRIORITY_CLASS | IDLE_PRIORITY_CLASS
            );
            let boosted_priority = if should_raise {
                SetPriorityClass(handle, ABOVE_NORMAL_PRIORITY_CLASS) != 0
            } else {
                false
            };

            let high_qos = ProcessPowerThrottlingState {
                version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                state_mask: 0,
            };
            let high_qos_applied = set_power_throttling_state(handle, &high_qos);

            BoostApplyResult {
                success: boosted_priority || high_qos_applied || !should_raise,
                original_priority_class: if boosted_priority {
                    original_priority
                } else {
                    0
                },
                original_power_throttling: if high_qos_applied {
                    original_throttling
                } else {
                    None
                },
            }
        }
    }

    fn trim_working_set(&self, pid: u32, expected_start_time_utc: Option<DateTime<Utc>>) -> f64 {
        unsafe {
            let handle = OpenProcess(
                PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            );
            if handle.is_null() {
                return 0.0;
            }
            let _guard = ScopedHandle(handle);

            if !matches_expected_start_time(handle, expected_start_time_utc) {
                return 0.0;
            }

            let before_mb = Self::query_memory_stats(handle).0;
            if K32EmptyWorkingSet(handle) == 0 {
                return 0.0;
            }
            let after_mb = Self::query_memory_stats(handle).0;
            let freed = before_mb - after_mb;
            if freed > 0.0 {
                (freed * 10.0).round() / 10.0
            } else {
                0.0
            }
        }
    }

    fn resume_process_fast(&self, pid: u32, start_time_utc: DateTime<Utc>) -> bool {
        unsafe {
            let handle = OpenProcess(PROCESS_SUSPEND_RESUME | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let _guard = ScopedHandle(handle);
            process_start_time(handle) == Some(start_time_utc) && nt_resume_process(handle) == 0
        }
    }

    fn query_process_start_time(&self, pid: u32) -> Option<DateTime<Utc>> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let _guard = ScopedHandle(handle);
            process_start_time(handle)
        }
    }

    fn query_process_name_by_pid(&self, pid: u32) -> Option<String> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let _guard = ScopedHandle(handle);
            let path = Self::query_executable_path(handle)?;
            let norm = AppRule::normalize_process_name(Some(&path));
            if norm.is_empty() {
                None
            } else {
                Some(norm)
            }
        }
    }

    fn kill_process(&self, pid: u32, expected_start_time_utc: Option<DateTime<Utc>>) -> bool {
        unsafe {
            let handle = OpenProcess(
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            );
            if handle.is_null() {
                return false;
            }
            let _guard = ScopedHandle(handle);

            if let Some(expected) = expected_start_time_utc {
                let Some(actual) = process_start_time(handle) else {
                    return false;
                };
                if (actual - expected).num_milliseconds().abs() > 2000 {
                    return false;
                }
            }

            TerminateProcess(handle, 1) != 0
        }
    }

    fn restore_process(&self, request: &RestoreProcessRequest) -> bool {
        self.restore_process_remaining(request).is_none()
    }

    fn restore_process_remaining(&self, request: &RestoreProcessRequest) -> Option<RestoreProcessRequest> {
        let mut pending = request.clone();
        unsafe {
            let query_access = PROCESS_QUERY_LIMITED_INFORMATION;
            let resume_access = if request.was_suspended { PROCESS_SUSPEND_RESUME } else { 0 };
            let mut can_resume = request.was_suspended;
            let mut handle = OpenProcess(
                query_access | resume_access | PROCESS_SET_INFORMATION | PROCESS_SET_LIMITED_INFORMATION,
                0,
                request.pid,
            );
            if handle.is_null() {
                handle = OpenProcess(query_access | resume_access | PROCESS_SET_INFORMATION, 0, request.pid);
            }
            let can_set = !handle.is_null();
            if handle.is_null() {
                handle = OpenProcess(query_access | resume_access, 0, request.pid);
            }
            if handle.is_null() && resume_access != 0 {
                can_resume = false;
                handle = OpenProcess(query_access, 0, request.pid);
            }
            if handle.is_null() {
                return (GetLastError() != ERROR_INVALID_PARAMETER).then_some(pending);
            }
            let _guard = ScopedHandle(handle);
            let mut exit_code = 0;
            if GetExitCodeProcess(handle, &mut exit_code) != 0 && exit_code != STILL_ACTIVE as u32 {
                return None;
            }

            if let Some(expected) = request.expected_start_time_utc {
                match process_start_time(handle) {
                    Some(actual) if actual != expected => return None,
                    None => return Some(pending),
                    _ => {}
                }
            }

            if !can_resume && !can_set {
                return Some(pending);
            }

            if can_resume && pending.was_suspended && nt_resume_process(handle) == 0 {
                pending.was_suspended = false;
            }
            if can_set {
                if pending.original_priority_class != 0 && SetPriorityClass(handle, pending.original_priority_class) != 0 {
                    pending.original_priority_class = 0;
                }
                if let Some(mut state) = pending.original_power_throttling {
                    state.version = PROCESS_POWER_THROTTLING_CURRENT_VERSION;
                    if set_power_throttling_state(handle, &state) {
                        pending.original_power_throttling = None;
                    }
                }
                if pending.original_io_priority.is_some_and(|value| nt_set_io_priority(handle, value)) {
                    pending.original_io_priority = None;
                }
                if pending.original_memory_priority.is_some_and(|value| set_memory_priority(handle, value)) {
                    pending.original_memory_priority = None;
                }
                if pending.restore_cpu_sets && set_process_default_cpu_sets(handle, &pending.original_cpu_set_ids) {
                    pending.restore_cpu_sets = false;
                    pending.original_cpu_set_ids.clear();
                }
            }
        }
        (pending.was_suspended
            || pending.original_priority_class != 0
            || pending.original_power_throttling.is_some()
            || pending.original_io_priority.is_some()
            || pending.original_memory_priority.is_some()
            || pending.restore_cpu_sets).then_some(pending)
    }
}
