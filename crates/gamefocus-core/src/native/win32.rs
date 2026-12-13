use std::ffi::c_void;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, FALSE, FILETIME, HANDLE, HMODULE,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
};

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
    let ticks = ((ft.dwHighDateTime as i64) << 32) | (ft.dwLowDateTime as u32 as i64);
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
    let ticks = ((ft.dwHighDateTime as i64) << 32) | (ft.dwLowDateTime as u32 as i64);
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

fn powrprof() -> &'static PowrprofApi {
    static API: OnceLock<PowrprofApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let name = to_wide_null("powrprof.dll");
        let hmod = LoadLibraryW(name.as_ptr());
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
        let name = to_wide_null("shell32.dll");
        let hmod = LoadLibraryW(name.as_ptr());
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
        let name = to_wide_null("winhttp.dll");
        let hmod = LoadLibraryW(name.as_ptr());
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
        let name = to_wide_null("advapi32.dll");
        let hmod = LoadLibraryW(name.as_ptr());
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
}

fn user32_extra() -> &'static User32ExtraApi {
    static API: OnceLock<User32ExtraApi> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let name = to_wide_null("user32.dll");
        let hmod = LoadLibraryW(name.as_ptr());
        User32ExtraApi {
            set_win_event_hook: load_proc(hmod, b"SetWinEventHook\0"),
            unhook_win_event: load_proc(hmod, b"UnhookWinEvent\0"),
            set_display_config: load_proc(hmod, b"SetDisplayConfig\0"),
        }
    })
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

unsafe fn load_proc<T: Copy>(hmod: HMODULE, name: &[u8]) -> Option<T> {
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
    use std::os::windows::process::CommandExt;
    let Ok(mut child) = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return (false, String::new());
    };

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = Vec::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = std::io::Read::read_to_end(&mut stdout, &mut out);
                }
                let text = decode_console_output(&out);
                return (status.success(), text);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return (false, String::new());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return (false, String::new()),
        }
    }
}

fn decode_console_output(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    String::from_utf8_lossy(bytes).into_owned()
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
        !self.0.is_null()
    }
}

impl Drop for ScopedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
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
