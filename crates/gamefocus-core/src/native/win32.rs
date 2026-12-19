use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_SUCCESS, FALSE, FILETIME, HANDLE, HMODULE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LoadLibraryExW,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
};

pub const LOAD_LIBRARY_SEARCH_APPLICATION_DIR: u32 = 0x0000_0200;
pub const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

pub const PROCESS_TERMINATE: u32 = 0x0001;
pub const PROCESS_SET_QUOTA: u32 = 0x0100;
pub const PROCESS_SET_INFORMATION: u32 = 0x0200;
pub const PROCESS_SUSPEND_RESUME: u32 = 0x0800;
pub const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
pub const PROCESS_SET_LIMITED_INFORMATION: u32 = 0x2000;

pub const RELATION_CACHE: i32 = 2;

pub const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
pub const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
pub const NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020;
pub const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;
pub const HIGH_PRIORITY_CLASS: u32 = 0x0000_0080;
pub const REALTIME_PRIORITY_CLASS: u32 = 0x0000_0100;

pub const PROCESS_POWER_THROTTLING_CLASS: i32 = 4;
pub const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
pub const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;

pub const PROCESS_IO_PRIORITY: i32 = 33;
pub const IO_PRIORITY_VERY_LOW: i32 = 0;
pub const IO_PRIORITY_LOW: i32 = 1;
pub const IO_PRIORITY_NORMAL: i32 = 2;

pub const PROCESS_MEMORY_PRIORITY_CLASS: i32 = 0;
pub const MEMORY_PRIORITY_VERY_LOW: u32 = 1;
pub const MEMORY_PRIORITY_LOW: u32 = 2;
pub const MEMORY_PRIORITY_MEDIUM: u32 = 3;
pub const MEMORY_PRIORITY_BELOW_NORMAL: u32 = 4;
pub const MEMORY_PRIORITY_NORMAL: u32 = 5;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryPriorityInformation {
    pub memory_priority: u32,
}

pub const SYSTEM_MEMORY_LIST_INFORMATION: i32 = 80;
pub const MEMORY_PURGE_STANDBY_LIST: i32 = 4;
pub const MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST: i32 = 5;
pub const SYSTEM_COMBINE_PHYSICAL_MEMORY_INFORMATION: i32 = 130;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryCombineInformationEx {
    pub handle: HANDLE,
    pub pages_combined: usize,
    pub flags: u32,
}

pub const MONITOR_DEFAULTTONEAREST: u32 = 0x0000_0002;

pub const QUNS_RUNNING_D3D_FULL_SCREEN: i32 = 3;

pub const REG_NOTIFY_CHANGE_NAME: u32 = 0x0000_0001;
pub const REG_NOTIFY_CHANGE_LAST_SET: u32 = 0x0000_0004;

pub const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
pub const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
pub const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProcessPowerThrottlingState {
    pub version: u32,
    pub control_mask: u32,
    pub state_mask: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GuidRaw {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl GuidRaw {
    pub fn parse(s: &str) -> Option<Self> {
        let cleaned = s.trim().trim_start_matches('{').trim_end_matches('}');
        let parts: Vec<&str> = cleaned.split('-').collect();
        if parts.len() != 5 {
            return None;
        }
        let d1 = u32::from_str_radix(parts[0], 16).ok()?;
        let d2 = u16::from_str_radix(parts[1], 16).ok()?;
        let d3 = u16::from_str_radix(parts[2], 16).ok()?;
        if parts[3].len() != 4 || parts[4].len() != 12 {
            return None;
        }
        let mut d4 = [0u8; 8];
        d4[0] = u8::from_str_radix(&parts[3][0..2], 16).ok()?;
        d4[1] = u8::from_str_radix(&parts[3][2..4], 16).ok()?;
        for i in 0..6 {
            d4[2 + i] = u8::from_str_radix(&parts[4][i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Self {
            data1: d1,
            data2: d2,
            data3: d3,
            data4: d4,
        })
    }

    pub fn format_hyphenated(&self) -> String {
        format!(
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            self.data1,
            self.data2,
            self.data3,
            self.data4[0],
            self.data4[1],
            self.data4[2],
            self.data4[3],
            self.data4[4],
            self.data4[5],
            self.data4[6],
            self.data4[7],
        )
    }
}

pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide_slice(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

pub fn filetime_to_utc(ft: FILETIME) -> Option<DateTime<Utc>> {
    let ticks = ((ft.dwHighDateTime as i64) << 32) | (ft.dwLowDateTime as i64);
    if ticks <= 0 {
        return None;
    }
    // Windows FILETIME epoch is 1601-01-01; UNIX epoch is 1970-01-01 (11644473600 seconds apart).
    const WINDOWS_TO_UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
    let unix_ticks = ticks - WINDOWS_TO_UNIX_EPOCH_TICKS;
    let secs = unix_ticks.div_euclid(10_000_000);
    let nanos = (unix_ticks.rem_euclid(10_000_000) * 100) as u32;
    Utc.timestamp_opt(secs, nanos).single()
}

pub fn filetime_to_ms(ft: FILETIME) -> f64 {
    let ticks = ((ft.dwHighDateTime as i64) << 32) | (ft.dwLowDateTime as i64);
    if ticks > 0 {
        (ticks as f64) / 10_000.0
    } else {
        0.0
    }
}

pub fn format_priority_name(priority_class: u32) -> String {
    match priority_class {
        IDLE_PRIORITY_CLASS => "Низкий (Idle)".to_string(),
        BELOW_NORMAL_PRIORITY_CLASS => "Ниже обычного".to_string(),
        NORMAL_PRIORITY_CLASS => "Обычный".to_string(),
        ABOVE_NORMAL_PRIORITY_CLASS => "Выше обычного".to_string(),
        HIGH_PRIORITY_CLASS => "Высокий".to_string(),
        REALTIME_PRIORITY_CLASS => "Реального времени".to_string(),
        other => format!("0x{:X}", other),
    }
}

// Dynamic API tables so GNU MinGW never hits missing import-lib symbols.

struct NtdllApi {
    nt_suspend_process: Option<unsafe extern "system" fn(HANDLE) -> i32>,
    nt_resume_process: Option<unsafe extern "system" fn(HANDLE) -> i32>,
    nt_query_information_process:
        Option<unsafe extern "system" fn(HANDLE, i32, *mut c_void, u32, *mut u32) -> i32>,
    nt_set_information_process:
        Option<unsafe extern "system" fn(HANDLE, i32, *const c_void, u32) -> i32>,
    nt_query_timer_resolution:
        Option<unsafe extern "system" fn(*mut u32, *mut u32, *mut u32) -> i32>,
    nt_set_timer_resolution:
        Option<unsafe extern "system" fn(u32, u8, *mut u32) -> i32>,
    nt_set_system_information:
        Option<unsafe extern "system" fn(i32, *const c_void, u32) -> i32>,
}

fn ntdll() -> &'static NtdllApi {
    static API: OnceLock<NtdllApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let name = to_wide_null("ntdll.dll");
        let hmod = GetModuleHandleW(name.as_ptr());
        NtdllApi {
            nt_suspend_process: load_proc(hmod, b"NtSuspendProcess\0"),
            nt_resume_process: load_proc(hmod, b"NtResumeProcess\0"),
            nt_query_information_process: load_proc(hmod, b"NtQueryInformationProcess\0"),
            nt_set_information_process: load_proc(hmod, b"NtSetInformationProcess\0"),
            nt_query_timer_resolution: load_proc(hmod, b"NtQueryTimerResolution\0"),
            nt_set_timer_resolution: load_proc(hmod, b"NtSetTimerResolution\0"),
            nt_set_system_information: load_proc(hmod, b"NtSetSystemInformation\0"),
        }
    })
}

struct KernelExtraApi {
    get_process_information:
        Option<unsafe extern "system" fn(HANDLE, i32, *mut c_void, u32) -> i32>,
    set_process_information:
        Option<unsafe extern "system" fn(HANDLE, i32, *const c_void, u32) -> i32>,
    get_system_cpu_set_information:
        Option<unsafe extern "system" fn(*mut c_void, u32, *mut u32, HANDLE, u32) -> i32>,
    get_logical_processor_information_ex:
        Option<unsafe extern "system" fn(i32, *mut c_void, *mut u32) -> i32>,
    get_process_default_cpu_sets:
        Option<unsafe extern "system" fn(HANDLE, *mut u32, u32, *mut u32) -> i32>,
    set_process_default_cpu_sets:
        Option<unsafe extern "system" fn(HANDLE, *const u32, u32) -> i32>,
    process_id_to_session_id: Option<unsafe extern "system" fn(u32, *mut u32) -> i32>,
}

fn kernel_extra() -> &'static KernelExtraApi {
    static API: OnceLock<KernelExtraApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let name = to_wide_null("kernel32.dll");
        let hmod = GetModuleHandleW(name.as_ptr());
        KernelExtraApi {
            get_process_information: load_proc(hmod, b"GetProcessInformation\0"),
            set_process_information: load_proc(hmod, b"SetProcessInformation\0"),
            get_system_cpu_set_information: load_proc(hmod, b"GetSystemCpuSetInformation\0"),
            get_logical_processor_information_ex: load_proc(
                hmod,
                b"GetLogicalProcessorInformationEx\0",
            ),
            get_process_default_cpu_sets: load_proc(hmod, b"GetProcessDefaultCpuSets\0"),
            set_process_default_cpu_sets: load_proc(hmod, b"SetProcessDefaultCpuSets\0"),
            process_id_to_session_id: load_proc(hmod, b"ProcessIdToSessionId\0"),
        }
    })
}

struct PowrprofApi {
    power_get_active_scheme: Option<unsafe extern "system" fn(*mut c_void, *mut *mut GuidRaw) -> u32>,
    power_set_active_scheme: Option<unsafe extern "system" fn(*mut c_void, *const GuidRaw) -> u32>,
    power_enumerate: Option<
        unsafe extern "system" fn(
            *mut c_void,
            *const GuidRaw,
            *const GuidRaw,
            u32,
            u32,
            *mut u8,
            *mut u32,
        ) -> u32,
    >,
    power_read_friendly_name: Option<
        unsafe extern "system" fn(
            *mut c_void,
            *const GuidRaw,
            *const GuidRaw,
            *const GuidRaw,
            *mut u8,
            *mut u32,
        ) -> u32,
    >,
    power_read_ac_value_index: Option<
        unsafe extern "system" fn(
            *mut c_void,
            *const GuidRaw,
            *const GuidRaw,
            *const GuidRaw,
            *mut u32,
        ) -> u32,
    >,
    power_write_ac_value_index: Option<
        unsafe extern "system" fn(
            *mut c_void,
            *const GuidRaw,
            *const GuidRaw,
            *const GuidRaw,
            u32,
        ) -> u32,
    >,
}

/// Loads a Windows system DLL strictly from System32 to prevent DLL search-order hijacking.
/// Cached for the lifetime of the process so repeated calls never leak module refcounts.
pub unsafe fn load_system_dll(name: &str) -> HMODULE {
    use std::collections::HashMap;
    use std::sync::Mutex;

    static CACHE: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = name.to_ascii_lowercase();
    if let Ok(guard) = cache.lock() {
        if let Some(&cached) = guard.get(&key) {
            return cached as HMODULE;
        }
    }
    let wide = to_wide_null(name);
    let hmod = LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
    if !hmod.is_null() {
        if let Ok(mut guard) = cache.lock() {
            guard.insert(key, hmod as usize);
        }
    }
    hmod
}

/// Checks `DWMWA_CLOAKED` (e.g. windows hidden on another virtual desktop or suspended UWP apps).
pub unsafe fn is_window_cloaked(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    const DWMWA_CLOAKED: u32 = 14;
    type DwmGetWindowAttributeFn =
        unsafe extern "system" fn(windows_sys::Win32::Foundation::HWND, u32, *mut c_void, u32) -> i32;
    static API: OnceLock<Option<DwmGetWindowAttributeFn>> = OnceLock::new();
    let Some(f) = *API.get_or_init(|| {
        let dwmapi = load_system_dll("dwmapi.dll");
        load_proc(dwmapi, b"DwmGetWindowAttribute\0")
    }) else {
        return false;
    };
    let mut cloaked: u32 = 0;
    let hr = f(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut c_void,
        std::mem::size_of::<u32>() as u32,
    );
    hr == 0 && cloaked != 0
}

/// Resolves the real owning PID for UWP `ApplicationFrameWindow` hosts by inspecting child windows.
pub unsafe fn resolve_real_window_pid(hwnd: windows_sys::Win32::Foundation::HWND) -> u32 {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    if hwnd.is_null() {
        return 0;
    }
    let mut host_pid = 0u32;
    let _ = GetWindowThreadProcessId(hwnd, &mut host_pid);
    if host_pid <= 4 {
        return host_pid;
    }

    type GetClassNameWFn = unsafe extern "system" fn(HWND, *mut u16, i32) -> i32;
    type EnumChildWindowsFn =
        unsafe extern "system" fn(HWND, Option<unsafe extern "system" fn(HWND, LPARAM) -> BOOL>, LPARAM) -> BOOL;
    struct User32WindowApi {
        get_class_name_w: Option<GetClassNameWFn>,
        enum_child_windows: Option<EnumChildWindowsFn>,
    }
    static API: OnceLock<User32WindowApi> = OnceLock::new();
    let api = API.get_or_init(|| {
        let user32 = load_system_dll("user32.dll");
        User32WindowApi {
            get_class_name_w: load_proc(user32, b"GetClassNameW\0"),
            enum_child_windows: load_proc(user32, b"EnumChildWindows\0"),
        }
    });
    let (Some(get_class_name), Some(enum_children)) =
        (api.get_class_name_w, api.enum_child_windows)
    else {
        return host_pid;
    };

    let mut class_buf = [0u16; 64];
    let len = get_class_name(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32);
    if len <= 0 {
        return host_pid;
    }
    let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
    if !class_name.eq_ignore_ascii_case("ApplicationFrameWindow") {
        return host_pid;
    }

    struct SearchCtx {
        host_pid: u32,
        found_pid: u32,
    }
    unsafe extern "system" fn child_cb(child: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam as *mut SearchCtx);
        let mut child_pid = 0u32;
        let _ = GetWindowThreadProcessId(child, &mut child_pid);
        if child_pid > 4 && child_pid != ctx.host_pid {
            ctx.found_pid = child_pid;
            return 0;
        }
        1
    }

    let mut ctx = SearchCtx {
        host_pid,
        found_pid: host_pid,
    };
    let _ = enum_children(hwnd, Some(child_cb), &mut ctx as *mut SearchCtx as LPARAM);
    ctx.found_pid
}

/// Non-blocking broadcast notifying Windows Shell about policy/notification registry updates.
pub fn notify_policy_setting_change() {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
    const HWND_BROADCAST: HWND = 0xFFFFusize as HWND;
    const WM_SETTINGCHANGE: u32 = 0x001A;
    type SendNotifyMessageWFn = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> i32;
    static API: OnceLock<Option<SendNotifyMessageWFn>> = OnceLock::new();
    let Some(send_notify) = *API.get_or_init(|| unsafe {
        let user32 = load_system_dll("user32.dll");
        load_proc(user32, b"SendNotifyMessageW\0")
    }) else {
        return;
    };
    let param = to_wide_null("Policy");
    unsafe {
        let _ = send_notify(HWND_BROADCAST, WM_SETTINGCHANGE, 0, param.as_ptr() as LPARAM);
    }
}

/// Restricts default DLL search directories to the application directory and System32.
pub fn harden_process_dll_search_order() {
    unsafe {
        let k32_name = to_wide_null("kernel32.dll");
        let hmod = GetModuleHandleW(k32_name.as_ptr());
        if let Some(set_dirs) =
            load_proc::<unsafe extern "system" fn(u32) -> i32>(hmod, b"SetDefaultDllDirectories\0")
        {
            let _ = set_dirs(LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
        }
    }
}

/// Returns an absolute path inside `%SystemRoot%\System32`.
pub fn system32_executable(rel_path: &str) -> String {
    let sys_root = std::env::var("SystemRoot")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| r"C:\Windows".to_string());
    PathBuf::from(sys_root)
        .join("System32")
        .join(rel_path)
        .to_string_lossy()
        .into_owned()
}

fn powrprof() -> &'static PowrprofApi {
    static API: OnceLock<PowrprofApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let hmod = load_system_dll("powrprof.dll");
        PowrprofApi {
            power_get_active_scheme: load_proc(hmod, b"PowerGetActiveScheme\0"),
            power_set_active_scheme: load_proc(hmod, b"PowerSetActiveScheme\0"),
            power_enumerate: load_proc(hmod, b"PowerEnumerate\0"),
            power_read_friendly_name: load_proc(hmod, b"PowerReadFriendlyName\0"),
            power_read_ac_value_index: load_proc(hmod, b"PowerReadACValueIndex\0"),
            power_write_ac_value_index: load_proc(hmod, b"PowerWriteACValueIndex\0"),
        }
    })
}

struct Shell32ExtraApi {
    sh_query_user_notification_state: Option<unsafe extern "system" fn(*mut i32) -> i32>,
}

fn shell32_extra() -> &'static Shell32ExtraApi {
    static API: OnceLock<Shell32ExtraApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let hmod = load_system_dll("shell32.dll");
        Shell32ExtraApi {
            sh_query_user_notification_state: load_proc(hmod, b"SHQueryUserNotificationState\0"),
        }
    })
}

type Hinternet = *mut c_void;

struct WinHttpApi {
    open: Option<unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> Hinternet>,
    set_timeouts: Option<unsafe extern "system" fn(Hinternet, i32, i32, i32, i32) -> i32>,
    connect: Option<unsafe extern "system" fn(Hinternet, *const u16, u16, u32) -> Hinternet>,
    open_request: Option<
        unsafe extern "system" fn(
            Hinternet,
            *const u16,
            *const u16,
            *const u16,
            *const u16,
            *const *const u16,
            u32,
        ) -> Hinternet,
    >,
    send_request: Option<
        unsafe extern "system" fn(Hinternet, *const u16, u32, *const c_void, u32, u32, usize) -> i32,
    >,
    receive_response: Option<unsafe extern "system" fn(Hinternet, *mut c_void) -> i32>,
    query_headers:
        Option<unsafe extern "system" fn(Hinternet, u32, *const u16, *mut c_void, *mut u32, *mut u32) -> i32>,
    query_data_available: Option<unsafe extern "system" fn(Hinternet, *mut u32) -> i32>,
    read_data: Option<unsafe extern "system" fn(Hinternet, *mut c_void, u32, *mut u32) -> i32>,
    close_handle: Option<unsafe extern "system" fn(Hinternet) -> i32>,
}

fn winhttp() -> &'static WinHttpApi {
    static API: OnceLock<WinHttpApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let hmod = load_system_dll("winhttp.dll");
        WinHttpApi {
            open: load_proc(hmod, b"WinHttpOpen\0"),
            set_timeouts: load_proc(hmod, b"WinHttpSetTimeouts\0"),
            connect: load_proc(hmod, b"WinHttpConnect\0"),
            open_request: load_proc(hmod, b"WinHttpOpenRequest\0"),
            send_request: load_proc(hmod, b"WinHttpSendRequest\0"),
            receive_response: load_proc(hmod, b"WinHttpReceiveResponse\0"),
            query_headers: load_proc(hmod, b"WinHttpQueryHeaders\0"),
            query_data_available: load_proc(hmod, b"WinHttpQueryDataAvailable\0"),
            read_data: load_proc(hmod, b"WinHttpReadData\0"),
            close_handle: load_proc(hmod, b"WinHttpCloseHandle\0"),
        }
    })
}

struct AdvapiExtraApi {
    reg_notify_change_key_value:
        Option<unsafe extern "system" fn(HKEY, i32, u32, HANDLE, i32) -> u32>,
}

fn advapi_extra() -> &'static AdvapiExtraApi {
    static API: OnceLock<AdvapiExtraApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let hmod = load_system_dll("advapi32.dll");
        AdvapiExtraApi {
            reg_notify_change_key_value: load_proc(hmod, b"RegNotifyChangeKeyValue\0"),
        }
    })
}

struct User32ExtraApi {
    set_win_event_hook:
        Option<unsafe extern "system" fn(u32, u32, HMODULE, usize, u32, u32, u32) -> HANDLE>,
    unhook_win_event: Option<unsafe extern "system" fn(HANDLE) -> i32>,
    set_display_config: Option<
        unsafe extern "system" fn(u32, *const c_void, u32, *const c_void, u32) -> i32,
    >,
    get_display_config_buffer_sizes:
        Option<unsafe extern "system" fn(u32, *mut u32, *mut u32) -> i32>,
    query_display_config: Option<
        unsafe extern "system" fn(
            u32,
            *mut u32,
            *mut c_void,
            *mut u32,
            *mut c_void,
            *mut u32,
        ) -> i32,
    >,
}

fn user32_extra() -> &'static User32ExtraApi {
    static API: OnceLock<User32ExtraApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let hmod = load_system_dll("user32.dll");
        User32ExtraApi {
            set_win_event_hook: load_proc(hmod, b"SetWinEventHook\0"),
            unhook_win_event: load_proc(hmod, b"UnhookWinEvent\0"),
            set_display_config: load_proc(hmod, b"SetDisplayConfig\0"),
            get_display_config_buffer_sizes: load_proc(hmod, b"GetDisplayConfigBufferSizes\0"),
            query_display_config: load_proc(hmod, b"QueryDisplayConfig\0"),
        }
    })
}

pub unsafe fn query_current_display_topology() -> Option<u32> {
    const QDC_DATABASE_CURRENT: u32 = 0x0000_0004;
    const PATH_INFO_BYTES: usize = 72;
    const MODE_INFO_BYTES: usize = 64;
    let api = user32_extra();
    let get_sizes = api.get_display_config_buffer_sizes?;
    let query = api.query_display_config?;

    let mut num_paths = 0u32;
    let mut num_modes = 0u32;
    if get_sizes(QDC_DATABASE_CURRENT, &mut num_paths, &mut num_modes) != 0 {
        return None;
    }
    let mut path_buf = vec![0u64; (num_paths as usize * PATH_INFO_BYTES).div_ceil(8).max(1)];
    let mut mode_buf = vec![0u64; (num_modes as usize * MODE_INFO_BYTES).div_ceil(8).max(1)];
    let mut topology_id = 0u32;
    let status = query(
        QDC_DATABASE_CURRENT,
        &mut num_paths,
        path_buf.as_mut_ptr() as *mut c_void,
        &mut num_modes,
        mode_buf.as_mut_ptr() as *mut c_void,
        &mut topology_id,
    );
    if status == 0 {
        Some(topology_id)
    } else {
        None
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigLuid {
    low_part: u32,
    high_part: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigRational {
    numerator: u32,
    denominator: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigPathSourceInfo {
    adapter_id: DisplayConfigLuid,
    id: u32,
    mode_info_idx: u32,
    status_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigPathTargetInfo {
    adapter_id: DisplayConfigLuid,
    id: u32,
    mode_info_idx: u32,
    output_technology: u32,
    rotation: u32,
    scaling: u32,
    refresh_rate: DisplayConfigRational,
    scan_line_ordering: u32,
    target_available: i32,
    status_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigPathInfo {
    source_info: DisplayConfigPathSourceInfo,
    target_info: DisplayConfigPathTargetInfo,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigModeInfo {
    info_type: u32,
    id: u32,
    adapter_id: DisplayConfigLuid,
    payload: [u8; 48],
}

/// Returns `Some(true)` if the primary active monitor (position 0,0) uses an internal
/// panel technology (LVDS/eDP/internal), `Some(false)` for external monitors, or `None`
/// when topology cannot be queried reliably.
pub unsafe fn query_primary_display_is_internal() -> Option<bool> {
    const QDC_ONLY_ACTIVE_PATHS: u32 = 0x0000_0002;
    const DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE: u32 = 1;
    const DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS: u32 = 6;
    const DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED: u32 = 11;
    const DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED: u32 = 13;
    const DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL: u32 = 0x8000_0000;

    debug_assert_eq!(std::mem::size_of::<DisplayConfigPathInfo>(), 72);
    debug_assert_eq!(std::mem::size_of::<DisplayConfigModeInfo>(), 64);

    let api = user32_extra();
    let get_sizes = api.get_display_config_buffer_sizes?;
    let query = api.query_display_config?;

    let mut num_paths = 0u32;
    let mut num_modes = 0u32;
    if get_sizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes) != 0 || num_paths == 0 {
        return None;
    }

    let mut paths: Vec<DisplayConfigPathInfo> = vec![std::mem::zeroed(); num_paths as usize];
    let mut modes: Vec<DisplayConfigModeInfo> =
        vec![std::mem::zeroed(); (num_modes as usize).max(1)];
    let status = query(
        QDC_ONLY_ACTIVE_PATHS,
        &mut num_paths,
        paths.as_mut_ptr() as *mut c_void,
        &mut num_modes,
        modes.as_mut_ptr() as *mut c_void,
        std::ptr::null_mut(),
    );
    if status != 0 {
        return None;
    }

    paths.truncate(num_paths as usize);
    modes.truncate(num_modes as usize);

    for path in &paths {
        let src_idx = path.source_info.mode_info_idx as usize;
        if let Some(mode) = modes.get(src_idx) {
            if mode.info_type == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                // DISPLAYCONFIG_SOURCE_MODE.position sits at payload offset 12 (x) and 16 (y).
                let pos_x = i32::from_le_bytes([
                    mode.payload[12],
                    mode.payload[13],
                    mode.payload[14],
                    mode.payload[15],
                ]);
                let pos_y = i32::from_le_bytes([
                    mode.payload[16],
                    mode.payload[17],
                    mode.payload[18],
                    mode.payload[19],
                ]);
                if pos_x == 0 && pos_y == 0 {
                    let tech = path.target_info.output_technology;
                    let is_internal = (tech & DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL) != 0
                        || matches!(
                            tech,
                            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
                                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
                        );
                    return Some(is_internal);
                }
            }
        }
    }
    None
}

/// Counts unique display targets currently reported as physically available.
pub unsafe fn count_available_display_targets() -> Option<usize> {
    const QDC_ALL_PATHS: u32 = 0x0000_0001;
    let api = user32_extra();
    let get_sizes = api.get_display_config_buffer_sizes?;
    let query = api.query_display_config?;

    let mut num_paths = 0u32;
    let mut num_modes = 0u32;
    if get_sizes(QDC_ALL_PATHS, &mut num_paths, &mut num_modes) != 0 || num_paths == 0 {
        return None;
    }

    let mut paths: Vec<DisplayConfigPathInfo> = vec![std::mem::zeroed(); num_paths as usize];
    let mut modes: Vec<DisplayConfigModeInfo> =
        vec![std::mem::zeroed(); (num_modes as usize).max(1)];
    let status = query(
        QDC_ALL_PATHS,
        &mut num_paths,
        paths.as_mut_ptr() as *mut c_void,
        &mut num_modes,
        modes.as_mut_ptr() as *mut c_void,
        std::ptr::null_mut(),
    );
    if status != 0 {
        return None;
    }

    paths.truncate(num_paths as usize);
    let mut targets = std::collections::HashSet::new();
    for path in &paths {
        if path.target_info.target_available != 0 {
            targets.insert((
                path.target_info.adapter_id.low_part,
                path.target_info.adapter_id.high_part,
                path.target_info.id,
            ));
        }
    }
    Some(targets.len())
}

pub unsafe fn set_display_config(
    num_path_array_elements: u32,
    path_array: *const c_void,
    num_mode_info_array_elements: u32,
    mode_info_array: *const c_void,
    flags: u32,
) -> Option<i32> {
    let f = user32_extra().set_display_config?;
    Some(f(
        num_path_array_elements,
        path_array,
        num_mode_info_array_elements,
        mode_info_array,
        flags,
    ))
}

pub unsafe fn set_win_event_hook(
    event_min: u32,
    event_max: u32,
    hmod_win_event_proc: HMODULE,
    pfn_win_event_proc: usize,
    id_process: u32,
    id_thread: u32,
    dw_flags: u32,
) -> HANDLE {
    let Some(f) = user32_extra().set_win_event_hook else {
        return std::ptr::null_mut();
    };
    f(
        event_min,
        event_max,
        hmod_win_event_proc,
        pfn_win_event_proc,
        id_process,
        id_thread,
        dw_flags,
    )
}

pub unsafe fn unhook_win_event(hook: HANDLE) -> bool {
    if hook.is_null() {
        return true;
    }
    let Some(f) = user32_extra().unhook_win_event else {
        return false;
    };
    f(hook) != 0
}

pub(crate) unsafe fn load_proc<T: Copy>(hmod: HMODULE, name: &[u8]) -> Option<T> {
    if hmod.is_null() {
        return None;
    }
    let addr = GetProcAddress(hmod, name.as_ptr());
    addr.map(|f| std::mem::transmute_copy(&f))
}

pub unsafe fn nt_suspend_process(handle: HANDLE) -> i32 {
    ntdll()
        .nt_suspend_process
        .map(|f| f(handle))
        .unwrap_or(-1)
}

pub unsafe fn nt_resume_process(handle: HANDLE) -> i32 {
    ntdll()
        .nt_resume_process
        .map(|f| f(handle))
        .unwrap_or(-1)
}

pub unsafe fn nt_query_io_priority(handle: HANDLE) -> Option<i32> {
    let f = ntdll().nt_query_information_process?;
    let mut val: i32 = 0;
    let mut ret_len: u32 = 0;
    let status = f(
        handle,
        PROCESS_IO_PRIORITY,
        &mut val as *mut i32 as *mut c_void,
        std::mem::size_of::<i32>() as u32,
        &mut ret_len,
    );
    if status == 0 {
        Some(val)
    } else {
        None
    }
}

pub unsafe fn nt_set_io_priority(handle: HANDLE, io_priority: i32) -> bool {
    let Some(f) = ntdll().nt_set_information_process else {
        return false;
    };
    f(
        handle,
        PROCESS_IO_PRIORITY,
        &io_priority as *const i32 as *const c_void,
        std::mem::size_of::<i32>() as u32,
    ) == 0
}

pub unsafe fn nt_query_timer_resolution() -> Option<(u32, u32, u32)> {
    let f = ntdll().nt_query_timer_resolution?;
    let (mut min, mut max, mut cur) = (0u32, 0u32, 0u32);
    if f(&mut min, &mut max, &mut cur) == 0 {
        Some((min, max, cur))
    } else {
        None
    }
}

pub unsafe fn nt_set_timer_resolution(desired: u32, set: bool) -> Option<u32> {
    let f = ntdll().nt_set_timer_resolution?;
    let mut cur: u32 = 0;
    if f(desired, if set { 1 } else { 0 }, &mut cur) == 0 {
        Some(cur)
    } else {
        None
    }
}

pub unsafe fn nt_purge_standby_list() -> bool {
    let Some(f) = ntdll().nt_set_system_information else {
        return false;
    };
    let cmd = MEMORY_PURGE_STANDBY_LIST;
    f(
        SYSTEM_MEMORY_LIST_INFORMATION,
        &cmd as *const i32 as *const c_void,
        std::mem::size_of::<i32>() as u32,
    ) == 0
}

pub unsafe fn nt_purge_low_priority_standby_list() -> bool {
    let Some(f) = ntdll().nt_set_system_information else {
        return false;
    };
    let cmd = MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST;
    f(
        SYSTEM_MEMORY_LIST_INFORMATION,
        &cmd as *const i32 as *const c_void,
        std::mem::size_of::<i32>() as u32,
    ) == 0
}

pub unsafe fn nt_combine_physical_memory() -> Option<usize> {
    let f = ntdll().nt_set_system_information?;
    let mut info = MemoryCombineInformationEx::default();
    let status = f(
        SYSTEM_COMBINE_PHYSICAL_MEMORY_INFORMATION,
        &mut info as *mut MemoryCombineInformationEx as *const c_void,
        std::mem::size_of::<MemoryCombineInformationEx>() as u32,
    );
    if status == 0 {
        Some(info.pages_combined)
    } else {
        None
    }
}

pub unsafe fn get_power_throttling_state(handle: HANDLE) -> Option<ProcessPowerThrottlingState> {
    let f = kernel_extra().get_process_information?;
    let mut state = ProcessPowerThrottlingState::default();
    let ok = f(
        handle,
        PROCESS_POWER_THROTTLING_CLASS,
        &mut state as *mut ProcessPowerThrottlingState as *mut c_void,
        std::mem::size_of::<ProcessPowerThrottlingState>() as u32,
    );
    if ok != 0 {
        Some(state)
    } else {
        None
    }
}

pub unsafe fn set_power_throttling_state(
    handle: HANDLE,
    state: &ProcessPowerThrottlingState,
) -> bool {
    let Some(f) = kernel_extra().set_process_information else {
        return false;
    };
    f(
        handle,
        PROCESS_POWER_THROTTLING_CLASS,
        state as *const ProcessPowerThrottlingState as *const c_void,
        std::mem::size_of::<ProcessPowerThrottlingState>() as u32,
    ) != 0
}

pub unsafe fn get_memory_priority(handle: HANDLE) -> Option<u32> {
    let f = kernel_extra().get_process_information?;
    let mut info = MemoryPriorityInformation::default();
    let ok = f(
        handle,
        PROCESS_MEMORY_PRIORITY_CLASS,
        &mut info as *mut MemoryPriorityInformation as *mut c_void,
        std::mem::size_of::<MemoryPriorityInformation>() as u32,
    );
    if ok != 0 {
        Some(info.memory_priority)
    } else {
        None
    }
}

pub unsafe fn set_memory_priority(handle: HANDLE, memory_priority: u32) -> bool {
    let Some(f) = kernel_extra().set_process_information else {
        return false;
    };
    let info = MemoryPriorityInformation { memory_priority };
    f(
        handle,
        PROCESS_MEMORY_PRIORITY_CLASS,
        &info as *const MemoryPriorityInformation as *const c_void,
        std::mem::size_of::<MemoryPriorityInformation>() as u32,
    ) != 0
}

pub unsafe fn get_system_cpu_set_information_raw(
    buffer: *mut c_void,
    len: u32,
    returned: *mut u32,
) -> bool {
    let Some(f) = kernel_extra().get_system_cpu_set_information else {
        return false;
    };
    f(buffer, len, returned, std::ptr::null_mut(), 0) != 0
}

pub unsafe fn get_logical_processor_information_ex_raw(
    relationship: i32,
    buffer: *mut c_void,
    len: *mut u32,
) -> bool {
    let Some(f) = kernel_extra().get_logical_processor_information_ex else {
        return false;
    };
    f(relationship, buffer, len) != 0
}

pub unsafe fn get_process_default_cpu_sets(handle: HANDLE) -> Option<Vec<u32>> {
    let f = kernel_extra().get_process_default_cpu_sets?;
    let mut required: u32 = 0;
    let first_ok = f(handle, std::ptr::null_mut(), 0, &mut required) != 0;
    if first_ok && required == 0 {
        return Some(Vec::new());
    }
    if required == 0 {
        return None;
    }
    let mut buf = vec![0u32; required as usize];
    let mut actual: u32 = 0;
    if f(handle, buf.as_mut_ptr(), required, &mut actual) != 0 {
        buf.truncate(actual as usize);
        Some(buf)
    } else {
        None
    }
}

pub unsafe fn set_process_default_cpu_sets(handle: HANDLE, cpu_set_ids: &[u32]) -> bool {
    let Some(f) = kernel_extra().set_process_default_cpu_sets else {
        return false;
    };
    if cpu_set_ids.is_empty() {
        f(handle, std::ptr::null(), 0) != 0
    } else {
        f(handle, cpu_set_ids.as_ptr(), cpu_set_ids.len() as u32) != 0
    }
}

pub fn process_id_to_session_id(pid: u32) -> Option<u32> {
    unsafe {
        let f = kernel_extra().process_id_to_session_id?;
        let mut session_id = 0u32;
        if f(pid, &mut session_id) != 0 {
            Some(session_id)
        } else {
            None
        }
    }
}

pub unsafe fn power_get_active_scheme() -> Option<GuidRaw> {
    let f = powrprof().power_get_active_scheme?;
    let mut p_guid: *mut GuidRaw = std::ptr::null_mut();
    if f(std::ptr::null_mut(), &mut p_guid) == 0 && !p_guid.is_null() {
        let guid = *p_guid;
        windows_sys::Win32::Foundation::LocalFree(p_guid as _);
        Some(guid)
    } else {
        None
    }
}

pub unsafe fn power_set_active_scheme(guid: &GuidRaw) -> bool {
    let Some(f) = powrprof().power_set_active_scheme else {
        return false;
    };
    f(std::ptr::null_mut(), guid) == 0
}

pub unsafe fn power_enumerate_scheme(index: u32) -> Option<GuidRaw> {
    let f = powrprof().power_enumerate?;
    let mut guid = GuidRaw::default();
    let mut size = std::mem::size_of::<GuidRaw>() as u32;
    let status = f(
        std::ptr::null_mut(),
        std::ptr::null(),
        std::ptr::null(),
        16, // ACCESS_SCHEME
        index,
        &mut guid as *mut GuidRaw as *mut u8,
        &mut size,
    );
    if status == 0 {
        Some(guid)
    } else {
        None
    }
}

#[allow(clippy::chunks_exact_to_as_chunks)]
pub unsafe fn power_read_friendly_name(guid: &GuidRaw) -> Option<String> {
    let f = powrprof().power_read_friendly_name?;
    let mut size: u32 = 0;
    f(
        std::ptr::null_mut(),
        guid,
        std::ptr::null(),
        std::ptr::null(),
        std::ptr::null_mut(),
        &mut size,
    );
    if size < 2 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    if f(
        std::ptr::null_mut(),
        guid,
        std::ptr::null(),
        std::ptr::null(),
        buf.as_mut_ptr(),
        &mut size,
    ) == 0
    {
        let u16s: Vec<u16> = buf[..size as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let s = from_wide_slice(&u16s);
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    } else {
        None
    }
}

pub unsafe fn power_read_ac_value_index(
    scheme: &GuidRaw,
    subgroup: &GuidRaw,
    setting: &GuidRaw,
) -> Option<u32> {
    let f = powrprof().power_read_ac_value_index?;
    let mut val: u32 = 0;
    let status = f(std::ptr::null_mut(), scheme, subgroup, setting, &mut val);
    if status == 0 {
        Some(val)
    } else {
        None
    }
}

pub unsafe fn power_write_ac_value_index(
    scheme: &GuidRaw,
    subgroup: &GuidRaw,
    setting: &GuidRaw,
    value: u32,
) -> bool {
    let Some(f) = powrprof().power_write_ac_value_index else {
        return false;
    };
    f(std::ptr::null_mut(), scheme, subgroup, setting, value) == 0
}

// Registry helpers
#[allow(clippy::not_unsafe_ptr_arg_deref, clippy::chunks_exact_to_as_chunks)]
pub fn reg_read_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hkey) != ERROR_SUCCESS {
            return None;
        }
        let val_w = to_wide_null(value_name);
        let mut typ: u32 = 0;
        let mut size: u32 = 0;
        let status = RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            std::ptr::null_mut(),
            &mut typ,
            std::ptr::null_mut(),
            &mut size,
        );
        if status != ERROR_SUCCESS || size == 0 || (typ != REG_SZ && typ != 2 /* REG_EXPAND_SZ */) {
            RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u8; size as usize + 2];
        let status2 = RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            std::ptr::null_mut(),
            &mut typ,
            buf.as_mut_ptr(),
            &mut size,
        );
        RegCloseKey(hkey);
        if status2 != ERROR_SUCCESS {
            return None;
        }
        let u16s: Vec<u16> = buf[..size as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Some(from_wide_slice(&u16s))
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn reg_read_dword(root: HKEY, subkey: &str, value_name: &str) -> Option<u32> {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hkey) != ERROR_SUCCESS {
            return None;
        }
        let val_w = to_wide_null(value_name);
        let mut typ: u32 = 0;
        let mut data: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let status = RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            std::ptr::null_mut(),
            &mut typ,
            &mut data as *mut u32 as *mut u8,
            &mut size,
        );
        RegCloseKey(hkey);
        if status == ERROR_SUCCESS && typ == REG_DWORD {
            Some(data)
        } else {
            None
        }
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn reg_write_string(root: HKEY, subkey: &str, value_name: &str, value: &str) -> bool {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegCreateKeyExW(
            root,
            sub_w.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let val_w = to_wide_null(value_name);
        let data_w = to_wide_null(value);
        let bytes = std::slice::from_raw_parts(data_w.as_ptr() as *const u8, data_w.len() * 2);
        let status = RegSetValueExW(
            hkey,
            val_w.as_ptr(),
            0,
            REG_SZ,
            bytes.as_ptr(),
            bytes.len() as u32,
        );
        RegCloseKey(hkey);
        status == ERROR_SUCCESS
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn reg_write_dword(root: HKEY, subkey: &str, value_name: &str, value: u32) -> bool {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegCreateKeyExW(
            root,
            sub_w.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let val_w = to_wide_null(value_name);
        let status = RegSetValueExW(
            hkey,
            val_w.as_ptr(),
            0,
            REG_DWORD,
            &value as *const u32 as *const u8,
            std::mem::size_of::<u32>() as u32,
        );
        RegCloseKey(hkey);
        status == ERROR_SUCCESS
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn reg_delete_value(root: HKEY, subkey: &str, value_name: &str) -> bool {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_WRITE, &mut hkey) != ERROR_SUCCESS {
            return true;
        }
        let val_w = to_wide_null(value_name);
        let status = RegDeleteValueW(hkey, val_w.as_ptr());
        RegCloseKey(hkey);
        status == ERROR_SUCCESS || status == 2 /* ERROR_FILE_NOT_FOUND */
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn reg_enum_subkeys(root: HKEY, subkey: &str) -> Vec<String> {
    unsafe {
        let sub_w = to_wide_null(subkey);
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hkey) != ERROR_SUCCESS {
            return Vec::new();
        }
        let mut names = Vec::new();
        let mut index = 0u32;
        let mut name_buf = [0u16; 512];
        loop {
            let mut len = name_buf.len() as u32;
            let status = RegEnumKeyExW(
                hkey,
                index,
                name_buf.as_mut_ptr(),
                &mut len,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if status != ERROR_SUCCESS {
                break;
            }
            names.push(String::from_utf16_lossy(&name_buf[..len as usize]));
            index += 1;
        }
        RegCloseKey(hkey);
        names
    }
}

pub unsafe fn reg_notify_change_key_value(
    hkey: HKEY,
    watch_subtree: bool,
    filter: u32,
    event: HANDLE,
    asynchronous: bool,
) -> u32 {
    let Some(f) = advapi_extra().reg_notify_change_key_value else {
        return 127; // ERROR_PROC_NOT_FOUND
    };
    f(
        hkey,
        bool_to_win32(watch_subtree),
        filter,
        event,
        bool_to_win32(asynchronous),
    )
}

pub fn run_hidden_command(program: &str, args: &[&str], timeout_ms: u64) -> (bool, String) {
    run_hidden_command_with_env(program, args, &[], timeout_ms)
}

fn read_pipe_bounded<R: std::io::Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        const MAX_CAPTURE_BYTES: usize = 4 * 1024 * 1024;
        let Some(mut reader) = pipe else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out.len() < MAX_CAPTURE_BYTES {
                        let take = n.min(MAX_CAPTURE_BYTES - out.len());
                        out.extend_from_slice(&buf[..take]);
                    }
                }
            }
        }
        out
    })
}

pub fn run_hidden_command_with_env(
    program: &str,
    args: &[&str],
    env_vars: &[(&str, &str)],
    timeout_ms: u64,
) -> (bool, String) {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for &(k, v) in env_vars {
        cmd.env(k, v);
    }

    let Ok(mut child) = cmd.spawn() else {
        return (false, String::new());
    };

    // Drain stdout and stderr concurrently so >4 KB output never deadlocks on pipe buffers.
    let stdout_thread = read_pipe_bounded(child.stdout.take());
    let stderr_thread = read_pipe_bounded(child.stderr.take());

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut success = false;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                success = status.success();
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                timed_out = true;
                break;
            }
        }
    }

    if timed_out {
        // Avoid hanging forever if a grandchild inherited the stdout/stderr pipes.
        return (false, String::new());
    }
    let out = stdout_thread.join().unwrap_or_default();
    let _ = stderr_thread.join();
    (success, decode_console_output(&out))
}

#[allow(clippy::chunks_exact_to_as_chunks, clippy::manual_is_multiple_of)]
pub fn decode_console_output(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if bytes.len() >= 4 && bytes.len() % 2 == 0 && bytes[1] == 0 && bytes[3] == 0 {
        let u16s: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    let utf8_slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(s) = std::str::from_utf8(utf8_slice) {
        return s.to_string();
    }
    if let Some(oem_str) = decode_oem_codepage(bytes) {
        return oem_str;
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn decode_oem_codepage(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    unsafe {
        let k32 = to_wide_null("kernel32.dll");
        let hmod = GetModuleHandleW(k32.as_ptr());
        let get_oem_cp: unsafe extern "system" fn() -> u32 = load_proc(hmod, b"GetOEMCP\0")?;
        let mb_to_wc: unsafe extern "system" fn(u32, u32, *const u8, i32, *mut u16, i32) -> i32 =
            load_proc(hmod, b"MultiByteToWideChar\0")?;
        let cp = get_oem_cp();
        let src_len = i32::try_from(bytes.len()).ok()?;
        let needed = mb_to_wc(cp, 0, bytes.as_ptr(), src_len, std::ptr::null_mut(), 0);
        if needed <= 0 {
            return None;
        }
        let mut wide = vec![0u16; needed as usize];
        let written = mb_to_wc(cp, 0, bytes.as_ptr(), src_len, wide.as_mut_ptr(), needed);
        if written <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&wide[..written as usize]))
    }
}

pub fn query_user_notification_state() -> Option<i32> {
    unsafe {
        let f = shell32_extra().sh_query_user_notification_state?;
        let mut state: i32 = 0;
        if f(&mut state) == 0 {
            Some(state)
        } else {
            None
        }
    }
}

pub fn is_d3d_fullscreen_active() -> bool {
    query_user_notification_state() == Some(QUNS_RUNNING_D3D_FULL_SCREEN)
}

struct WinHttpHandle(Hinternet);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            if let Some(close_fn) = winhttp().close_handle {
                unsafe {
                    let _ = close_fn(self.0);
                }
            }
        }
    }
}

const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
const INTERNET_DEFAULT_HTTPS_PORT: u16 = 443;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

pub fn winhttp_get_https(
    host: &str,
    path: &str,
    user_agent: &str,
    timeout_ms: i32,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let api = winhttp();
    let open_fn = api.open.ok_or("WinHttpOpen недоступен")?;
    let set_timeouts_fn = api.set_timeouts.ok_or("WinHttpSetTimeouts недоступен")?;
    let connect_fn = api.connect.ok_or("WinHttpConnect недоступен")?;
    let open_req_fn = api.open_request.ok_or("WinHttpOpenRequest недоступен")?;
    let send_req_fn = api.send_request.ok_or("WinHttpSendRequest недоступен")?;
    let recv_resp_fn = api
        .receive_response
        .ok_or("WinHttpReceiveResponse недоступен")?;
    let query_headers_fn = api.query_headers.ok_or("WinHttpQueryHeaders недоступен")?;
    let query_avail_fn = api
        .query_data_available
        .ok_or("WinHttpQueryDataAvailable недоступен")?;
    let read_data_fn = api.read_data.ok_or("WinHttpReadData недоступен")?;

    let ua_w = to_wide_null(user_agent);
    let host_w = to_wide_null(host);
    let verb_w = to_wide_null("GET");
    let path_w = to_wide_null(path);

    unsafe {
        let mut h_session = open_fn(
            ua_w.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        );
        if h_session.is_null() {
            h_session = open_fn(
                ua_w.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            );
        }
        if h_session.is_null() {
            return Err("Не удалось открыть WinHTTP-сессию".to_string());
        }
        let _session_guard = WinHttpHandle(h_session);

        let _ = set_timeouts_fn(h_session, timeout_ms, timeout_ms, timeout_ms, timeout_ms);

        let h_connect = connect_fn(h_session, host_w.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0);
        if h_connect.is_null() {
            return Err(format!("Не удалось подключиться к {}", host));
        }
        let _connect_guard = WinHttpHandle(h_connect);

        let h_request = open_req_fn(
            h_connect,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if h_request.is_null() {
            return Err("Не удалось создать HTTPS-запрос".to_string());
        }
        let _req_guard = WinHttpHandle(h_request);

        if send_req_fn(h_request, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0) == 0 {
            return Err("Ошибка отправки HTTPS-запроса".to_string());
        }
        if recv_resp_fn(h_request, std::ptr::null_mut()) == 0 {
            return Err("Не получен ответ сервера".to_string());
        }

        let mut status_code: u32 = 0;
        let mut status_size: u32 = std::mem::size_of::<u32>() as u32;
        if query_headers_fn(
            h_request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            &mut status_code as *mut u32 as *mut c_void,
            &mut status_size,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err("Не удалось прочитать HTTP-статус".to_string());
        }
        if status_code != 200 {
            return Err(format!("Сервер вернул HTTP {}", status_code));
        }

        let mut body: Vec<u8> = Vec::new();
        loop {
            let mut avail: u32 = 0;
            if query_avail_fn(h_request, &mut avail) == 0 {
                return Err("Ошибка чтения размера ответа".to_string());
            }
            if avail == 0 {
                break;
            }
            if body.len().saturating_add(avail as usize) > max_bytes {
                return Err("Ответ сервера превышает допустимый размер".to_string());
            }
            let chunk_len = (avail as usize).min(262_144);
            let old_len = body.len();
            body.resize(old_len + chunk_len, 0);
            let mut read_bytes: u32 = 0;
            if read_data_fn(
                h_request,
                body[old_len..].as_mut_ptr() as *mut c_void,
                chunk_len as u32,
                &mut read_bytes,
            ) == 0
            {
                return Err("Ошибка чтения данных ответа".to_string());
            }
            body.truncate(old_len + read_bytes as usize);
            if read_bytes == 0 {
                break;
            }
        }

        Ok(body)
    }
}

pub struct ScopedHandle(pub HANDLE);

impl ScopedHandle {
    pub fn is_valid(&self) -> bool {
        !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE
    }
}

impl Drop for ScopedHandle {
    fn drop(&mut self) {
        if self.is_valid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub fn bool_to_win32(b: bool) -> i32 {
    if b {
        1
    } else {
        FALSE
    }
}

pub fn random_hex_128() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let mut bytes = [0u8; 16];
    let ok = unsafe {
        let bcrypt = load_system_dll("bcrypt.dll");
        if let Some(gen_random) = load_proc::<
            unsafe extern "system" fn(*mut c_void, *mut u8, u32, u32) -> i32,
        >(bcrypt, b"BCryptGenRandom\0")
        {
            const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
            gen_random(
                std::ptr::null_mut(),
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            ) == 0
        } else {
            false
        }
    };
    if !ok {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id() as u64;
        bytes[..8].copy_from_slice(&(nanos ^ (pid << 32)).to_le_bytes());
        bytes[8..].copy_from_slice(&(seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)).to_le_bytes());
    }
    let mut hex = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    hex
}

fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            out.push(ch);
            backslashes = 0;
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

pub fn build_windows_cmdline(exe: &Path, args: &[&str]) -> String {
    let mut parts = Vec::with_capacity(1 + args.len());
    parts.push(quote_windows_arg(&exe.to_string_lossy()));
    for &a in args {
        parts.push(quote_windows_arg(a));
    }
    parts.join(" ")
}

/// Creates a fresh, session-local event for the current user, elevated installers and SYSTEM.
pub fn create_user_session_event(name: &str) -> Option<ScopedHandle> {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows_sys::Win32::System::Threading::CreateEventExW;

    if !name.starts_with(r"Local\") {
        return None;
    }
    const WAIT_AND_SIGNAL: u32 = 0x00100002; // SYNCHRONIZE | EVENT_MODIFY_STATE
    let sid = current_user_sid_string()?;
    // The Medium label also allows the same user's unelevated launcher to signal an elevated copy.
    let rights = format!("0x{WAIT_AND_SIGNAL:08x}");
    let sddl = to_wide_null(&format!(
        "D:P(A;;{rights};;;{sid})(A;;{rights};;;BA)(A;;{rights};;;SY)S:(ML;;NW;;;ME)"
    ));
    let mut descriptor = std::ptr::null_mut();
    let descriptor_valid = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(), 1, &mut descriptor, std::ptr::null_mut(),
        ) != 0
    };
    if !descriptor_valid {
        return None;
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let name = to_wide_null(name);
    let handle = unsafe {
        SetLastError(0);
        let handle = ScopedHandle(CreateEventExW(&attributes, name.as_ptr(), 0, WAIT_AND_SIGNAL));
        let already_exists = GetLastError() == ERROR_ALREADY_EXISTS;
        LocalFree(descriptor);
        if already_exists || !handle.is_valid() {
            return None;
        }
        handle
    };
    Some(handle)
}

fn current_user_sid_string() -> Option<String> {
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = ScopedHandle(token);
        let mut bytes = 0;
        GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut bytes);
        if (bytes as usize) < std::mem::size_of::<TOKEN_USER>() {
            return None;
        }
        let mut buffer = vec![0usize; (bytes as usize).div_ceil(std::mem::size_of::<usize>())];
        if GetTokenInformation(token.0, TokenUser, buffer.as_mut_ptr().cast(), bytes, &mut bytes) == 0 {
            return None;
        }
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut sid_text = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid_text) == 0 {
            return None;
        }
        let len = (0..).take_while(|&n| *sid_text.add(n) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(sid_text, len));
        LocalFree(sid_text.cast());
        Some(sid)
    }
}

fn is_current_process_elevated_raw() -> bool {
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let _guard = ScopedHandle(token);
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut TOKEN_ELEVATION as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    lp_reserved: *mut u16,
    lp_desktop: *mut u16,
    lp_title: *mut u16,
    dw_x: u32,
    dw_y: u32,
    dw_x_size: u32,
    dw_y_size: u32,
    dw_x_count_chars: u32,
    dw_y_count_chars: u32,
    dw_fill_attribute: u32,
    dw_flags: u32,
    w_show_window: u16,
    cb_reserved2: u16,
    lp_reserved2: *mut u8,
    h_std_input: HANDLE,
    h_std_output: HANDLE,
    h_std_error: HANDLE,
}

#[repr(C)]
struct ProcessInformation {
    h_process: HANDLE,
    h_thread: HANDLE,
    dw_process_id: u32,
    dw_thread_id: u32,
}

/// Spawns a hidden child process at medium integrity using the shell token when elevated.
/// Never falls back to an elevated spawn if de-elevation fails.
pub fn spawn_unelevated_hidden(exe: &Path, args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Security::{TOKEN_DUPLICATE, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{OpenProcess, OpenProcessToken};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    if !is_current_process_elevated_raw() {
        return Command::new(exe)
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .is_ok();
    }

    unsafe {
        let user32 = load_system_dll("user32.dll");
        let advapi32 = load_system_dll("advapi32.dll");
        let Some(get_shell_window) =
            load_proc::<unsafe extern "system" fn() -> windows_sys::Win32::Foundation::HWND>(
                user32,
                b"GetShellWindow\0",
            )
        else {
            return false;
        };
        let Some(duplicate_token_ex) = load_proc::<
            unsafe extern "system" fn(
                HANDLE,
                u32,
                *const c_void,
                i32,
                i32,
                *mut HANDLE,
            ) -> i32,
        >(advapi32, b"DuplicateTokenEx\0")
        else {
            return false;
        };
        let Some(create_process_with_token_w) = load_proc::<
            unsafe extern "system" fn(
                HANDLE,
                u32,
                *const u16,
                *mut u16,
                u32,
                *const c_void,
                *const u16,
                *const StartupInfoW,
                *mut ProcessInformation,
            ) -> i32,
        >(advapi32, b"CreateProcessWithTokenW\0")
        else {
            return false;
        };

        let shell_hwnd = get_shell_window();
        if shell_hwnd.is_null() {
            return false;
        }
        let mut shell_pid: u32 = 0;
        let _ = GetWindowThreadProcessId(shell_hwnd, &mut shell_pid);
        if shell_pid <= 4 {
            return false;
        }

        const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
        let mut shell_proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, shell_pid);
        if shell_proc.is_null() {
            shell_proc = OpenProcess(PROCESS_QUERY_INFORMATION, 0, shell_pid);
        }
        if shell_proc.is_null() {
            return false;
        }
        let _proc_guard = ScopedHandle(shell_proc);

        let mut shell_token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(shell_proc, TOKEN_DUPLICATE, &mut shell_token) == 0
            || shell_token.is_null()
        {
            return false;
        }
        let _tok_guard = ScopedHandle(shell_token);

        const TOKEN_ASSIGN_PRIMARY: u32 = 0x0001;
        const TOKEN_ADJUST_DEFAULT: u32 = 0x0080;
        const TOKEN_ADJUST_SESSIONID: u32 = 0x0100;
        const SECURITY_IMPERSONATION: i32 = 2;
        const TOKEN_PRIMARY: i32 = 1;
        let desired_access = TOKEN_QUERY
            | TOKEN_DUPLICATE
            | TOKEN_ASSIGN_PRIMARY
            | TOKEN_ADJUST_DEFAULT
            | TOKEN_ADJUST_SESSIONID;

        let mut primary_token: HANDLE = std::ptr::null_mut();
        if duplicate_token_ex(
            shell_token,
            desired_access,
            std::ptr::null(),
            SECURITY_IMPERSONATION,
            TOKEN_PRIMARY,
            &mut primary_token,
        ) == 0
            || primary_token.is_null()
        {
            return false;
        }
        let _prim_guard = ScopedHandle(primary_token);

        let exe_w = to_wide_null(&exe.to_string_lossy());
        let mut cmdline_w = to_wide_null(&build_windows_cmdline(exe, args));
        let workdir_w = exe.parent().map(|p| to_wide_null(&p.to_string_lossy()));
        let si = StartupInfoW {
            cb: std::mem::size_of::<StartupInfoW>() as u32,
            lp_reserved: std::ptr::null_mut(),
            lp_desktop: std::ptr::null_mut(),
            lp_title: std::ptr::null_mut(),
            dw_x: 0,
            dw_y: 0,
            dw_x_size: 0,
            dw_y_size: 0,
            dw_x_count_chars: 0,
            dw_y_count_chars: 0,
            dw_fill_attribute: 0,
            dw_flags: 0,
            w_show_window: 0,
            cb_reserved2: 0,
            lp_reserved2: std::ptr::null_mut(),
            h_std_input: std::ptr::null_mut(),
            h_std_output: std::ptr::null_mut(),
            h_std_error: std::ptr::null_mut(),
        };
        let mut pi = ProcessInformation {
            h_process: std::ptr::null_mut(),
            h_thread: std::ptr::null_mut(),
            dw_process_id: 0,
            dw_thread_id: 0,
        };

        let ok = create_process_with_token_w(
            primary_token,
            0,
            exe_w.as_ptr(),
            cmdline_w.as_mut_ptr(),
            CREATE_NO_WINDOW,
            std::ptr::null(),
            workdir_w
                .as_ref()
                .map_or(std::ptr::null(), |w| w.as_ptr()),
            &si,
            &mut pi,
        );
        if ok != 0 {
            if !pi.h_thread.is_null() {
                let _ = CloseHandle(pi.h_thread);
            }
            if !pi.h_process.is_null() {
                let _ = CloseHandle(pi.h_process);
            }
            true
        } else {
            false
        }
    }
}

pub struct LockedAdminTempFile {
    pub path: PathBuf,
    handle: HANDLE,
}

impl Drop for LockedAdminTempFile {
    fn drop(&mut self) {
        if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
        let _ = fs::remove_file(&self.path);
    }
}

/// Creates a CSPRNG-named temp file with an Administrators+SYSTEM-only DACL (`CREATE_NEW`,
/// `FILE_SHARE_READ`), preventing pre-planted symlinks or mid-flight swaps in `%TEMP%`.
pub fn create_admin_only_temp_file(
    dir: &Path,
    prefix: &str,
    ext: &str,
    data: &[u8],
) -> Option<LockedAdminTempFile> {
    let advapi32 = unsafe { load_system_dll("advapi32.dll") };
    let k32_name = to_wide_null("kernel32.dll");
    let kernel32 = unsafe { GetModuleHandleW(k32_name.as_ptr()) };

    let convert_sddl: unsafe extern "system" fn(*const u16, u32, *mut *mut c_void, *mut u32) -> i32 =
        unsafe { load_proc(advapi32, b"ConvertStringSecurityDescriptorToSecurityDescriptorW\0") }?;
    let create_file_w: unsafe extern "system" fn(
        *const u16,
        u32,
        u32,
        *const SECURITY_ATTRIBUTES,
        u32,
        u32,
        HANDLE,
    ) -> HANDLE = unsafe { load_proc(kernel32, b"CreateFileW\0") }?;
    let write_file: unsafe extern "system" fn(HANDLE, *const u8, u32, *mut u32, *mut c_void) -> i32 =
        unsafe { load_proc(kernel32, b"WriteFile\0") }?;
    let flush_buffers: unsafe extern "system" fn(HANDLE) -> i32 =
        unsafe { load_proc(kernel32, b"FlushFileBuffers\0") }?;

    let sddl_w = to_wide_null("D:P(A;;GA;;;BA)(A;;GA;;;SY)");
    let mut sd: *mut c_void = std::ptr::null_mut();
    unsafe {
        if convert_sddl(sddl_w.as_ptr(), 1, &mut sd, std::ptr::null_mut()) == 0 || sd.is_null() {
            return None;
        }
    }

    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const CREATE_NEW: u32 = 1;
    const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x0000_0100;

    let file_path = dir.join(format!("{}_{}.{}", prefix, random_hex_128(), ext));
    let path_w = to_wide_null(&file_path.to_string_lossy());
    let handle = unsafe {
        let h = create_file_w(
            path_w.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ,
            &sa,
            CREATE_NEW,
            FILE_ATTRIBUTE_TEMPORARY,
            std::ptr::null_mut(),
        );
        LocalFree(sd as _);
        h
    };

    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }

    let locked = LockedAdminTempFile {
        path: file_path,
        handle,
    };

    let mut written_total = 0usize;
    while written_total < data.len() {
        let chunk = &data[written_total..];
        let to_write = chunk.len().min(u32::MAX as usize) as u32;
        let mut written: u32 = 0;
        let ok = unsafe {
            write_file(
                locked.handle,
                chunk.as_ptr(),
                to_write,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || written == 0 {
            drop(locked);
            return None;
        }
        written_total += written as usize;
    }

    unsafe {
        let _ = flush_buffers(locked.handle);
    }
    Some(locked)
}

/// Atomically writes `data` to `dest` via a unique temp file in the same directory and `MoveFileExW`.
pub fn atomic_write_file(dest: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(dir) = dest.parent() {
        if !dir.as_os_str().is_empty() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
    }
    let file_name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let tmp = dest.with_file_name(format!(
        "{}.{}.{}.tmp",
        file_name,
        std::process::id(),
        random_hex_128()
    ));
    if let Err(e) = fs::write(&tmp, data) {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;

    let k32_name = to_wide_null("kernel32.dll");
    let kernel32 = unsafe { GetModuleHandleW(k32_name.as_ptr()) };
    let move_ok = unsafe {
        if let Some(move_file_ex) = load_proc::<
            unsafe extern "system" fn(*const u16, *const u16, u32) -> i32,
        >(kernel32, b"MoveFileExW\0")
        {
            let tmp_w = to_wide_null(&tmp.to_string_lossy());
            let dst_w = to_wide_null(&dest.to_string_lossy());
            move_file_ex(
                tmp_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            ) != 0
        } else {
            false
        }
    };

    if move_ok {
        Ok(())
    } else {
        let _ = fs::remove_file(&tmp);
        Err(format!("Не удалось атомарно заменить файл {}", file_name))
    }
}

#[repr(C)]
struct CryptIntegerBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x0000_0001;

pub fn dpapi_protect_string(plaintext: &str) -> Option<String> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;

    let crypt32 = unsafe { load_system_dll("crypt32.dll") };
    let protect_fn: unsafe extern "system" fn(
        *const CryptIntegerBlob,
        *const u16,
        *const CryptIntegerBlob,
        *mut c_void,
        *const c_void,
        u32,
        *mut CryptIntegerBlob,
    ) -> i32 = unsafe { load_proc(crypt32, b"CryptProtectData\0") }?;

    let mut raw = plaintext.as_bytes().to_vec();
    let in_blob = CryptIntegerBlob {
        cb_data: u32::try_from(raw.len()).ok()?,
        pb_data: raw.as_mut_ptr(),
    };
    let mut out_blob = CryptIntegerBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    let ok = unsafe {
        protect_fn(
            &in_blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pb_data.is_null() {
        return None;
    }
    let protected = unsafe {
        let slice = std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize);
        let b64 = STANDARD.encode(slice);
        LocalFree(out_blob.pb_data as _);
        b64
    };
    Some(format!("dpapi:{}", protected))
}

pub fn dpapi_unprotect_string(stored: &str) -> Option<String> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;

    let encoded = stored.strip_prefix("dpapi:")?;
    let mut cipher = STANDARD.decode(encoded).ok()?;

    let crypt32 = unsafe { load_system_dll("crypt32.dll") };
    let unprotect_fn: unsafe extern "system" fn(
        *const CryptIntegerBlob,
        *mut *mut u16,
        *const CryptIntegerBlob,
        *mut c_void,
        *const c_void,
        u32,
        *mut CryptIntegerBlob,
    ) -> i32 = unsafe { load_proc(crypt32, b"CryptUnprotectData\0") }?;

    let in_blob = CryptIntegerBlob {
        cb_data: u32::try_from(cipher.len()).ok()?,
        pb_data: cipher.as_mut_ptr(),
    };
    let mut out_blob = CryptIntegerBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    let ok = unsafe {
        unprotect_fn(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pb_data.is_null() {
        return None;
    }
    let plain = unsafe {
        let slice = std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize);
        let bytes = slice.to_vec();
        LocalFree(out_blob.pb_data as _);
        bytes
    };
    String::from_utf8(plain).ok()
}

pub fn has_other_running_process_named(exe_name: &str, self_pid: u32) -> bool {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == INVALID_HANDLE_VALUE {
            return false;
        }
        let _guard = ScopedHandle(snap);
        let mut pe: PROCESSENTRY32W = std::mem::zeroed();
        pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut pe) == 0 {
            return false;
        }
        loop {
            if pe.th32ProcessID != self_pid {
                let len = pe
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(pe.szExeFile.len());
                let name = String::from_utf16_lossy(&pe.szExeFile[..len]);
                if name.eq_ignore_ascii_case(exe_name) {
                    return true;
                }
            }
            if Process32NextW(snap, &mut pe) == 0 {
                break;
            }
        }
    }
    false
}

pub fn fixed_drive_letters() -> Vec<char> {
    const DRIVE_FIXED: u32 = 3;
    let kernel32 = unsafe { load_system_dll("kernel32.dll") };
    if kernel32.is_null() {
        return ('C'..='Z').collect();
    }
    let get_logical_drives: Option<unsafe extern "system" fn() -> u32> =
        unsafe { load_proc(kernel32, b"GetLogicalDrives\0") };
    let get_drive_type_w: Option<unsafe extern "system" fn(*const u16) -> u32> =
        unsafe { load_proc(kernel32, b"GetDriveTypeW\0") };
    let (Some(get_drives), Some(get_type)) = (get_logical_drives, get_drive_type_w) else {
        return ('C'..='Z').collect();
    };

    let mask = unsafe { get_drives() };
    let mut out = Vec::new();
    for idx in 2u32..26u32 {
        if (mask & (1u32 << idx)) == 0 {
            continue;
        }
        let letter = (b'A' + idx as u8) as char;
        let root_w = to_wide_null(&format!(r"{}:\", letter));
        if unsafe { get_type(root_w.as_ptr()) } == DRIVE_FIXED {
            out.push(letter);
        }
    }
    out
}
