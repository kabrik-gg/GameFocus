use std::collections::HashMap;
use std::ffi::c_void;

use windows_sys::Win32::Foundation::{HANDLE, HMODULE};
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;

use crate::native::win32::{load_system_dll, to_wide_null};

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_FMT_LARGE: u32 = 0x0000_0400;
const PDH_MORE_DATA: i32 = 0x8000_07D2u32 as i32;

#[repr(C)]
#[derive(Clone, Copy)]
union PdhFmtValueUnion {
    long_value: i32,
    double_value: f64,
    large_value: i64,
    ansi_string_value: *mut u8,
    wide_string_value: *mut u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PdhFmtCounterValue {
    c_status: u32,
    value: PdhFmtValueUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PdhFmtCounterValueItemW {
    sz_name: *mut u16,
    fmt_value: PdhFmtCounterValue,
}

type PdhOpenQueryFn = unsafe extern "system" fn(*const u16, usize, *mut HANDLE) -> i32;
type PdhAddCounterFn =
    unsafe extern "system" fn(HANDLE, *const u16, usize, *mut HANDLE) -> i32;
type PdhCollectQueryDataFn = unsafe extern "system" fn(HANDLE) -> i32;
type PdhGetFormattedCounterArrayFn =
    unsafe extern "system" fn(HANDLE, u32, *mut u32, *mut u32, *mut c_void) -> i32;
type PdhCloseQueryFn = unsafe extern "system" fn(HANDLE) -> i32;

struct PdhApi {
    _hmod: HMODULE,
    open_query: Option<PdhOpenQueryFn>,
    add_english_counter: Option<PdhAddCounterFn>,
    collect_query_data: Option<PdhCollectQueryDataFn>,
    get_formatted_counter_array: Option<PdhGetFormattedCounterArrayFn>,
    close_query: Option<PdhCloseQueryFn>,
}

unsafe fn load_proc<T: Copy>(hmod: HMODULE, name: &[u8]) -> Option<T> {
    if hmod.is_null() {
        return None;
    }
    GetProcAddress(hmod, name.as_ptr()).map(|f| std::mem::transmute_copy(&f))
}

fn load_pdh() -> Option<PdhApi> {
    unsafe {
        let hmod = load_system_dll("pdh.dll");
        if hmod.is_null() {
            return None;
        }
        Some(PdhApi {
            _hmod: hmod,
            open_query: load_proc(hmod, b"PdhOpenQueryW\0"),
            add_english_counter: load_proc(hmod, b"PdhAddEnglishCounterW\0"),
            collect_query_data: load_proc(hmod, b"PdhCollectQueryData\0"),
            get_formatted_counter_array: load_proc(hmod, b"PdhGetFormattedCounterArrayW\0"),
            close_query: load_proc(hmod, b"PdhCloseQuery\0"),
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProcessGpuUsage {
    pub vram_mb: f64,
    pub gpu_percent: f64,
}

pub fn parse_pdh_pid(instance_name: &str) -> Option<u32> {
    let lower = instance_name.trim().to_ascii_lowercase();
    let rest = lower.strip_prefix("pid_")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u32>().ok()
}

pub struct GpuMonitorService {
    api: Option<PdhApi>,
    query: HANDLE,
    vram_counter: HANDLE,
    engine_counter: HANDLE,
    primed: bool,
}

unsafe impl Send for GpuMonitorService {}
unsafe impl Sync for GpuMonitorService {}

impl Default for GpuMonitorService {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuMonitorService {
    pub fn new() -> Self {
        let Some(api) = load_pdh() else {
            return Self {
                api: None,
                query: std::ptr::null_mut(),
                vram_counter: std::ptr::null_mut(),
                engine_counter: std::ptr::null_mut(),
                primed: false,
            };
        };

        let mut query: HANDLE = std::ptr::null_mut();
        let mut vram_counter: HANDLE = std::ptr::null_mut();
        let mut engine_counter: HANDLE = std::ptr::null_mut();

        let opened = unsafe {
            if let (Some(open_fn), Some(add_fn), Some(collect_fn)) = (
                api.open_query,
                api.add_english_counter,
                api.collect_query_data,
            ) {
                if open_fn(std::ptr::null(), 0, &mut query) == 0 && !query.is_null() {
                    let vram_path = to_wide_null(r"\GPU Process Memory(*)\Dedicated Usage");
                    let eng_path = to_wide_null(r"\GPU Engine(*)\Utilization Percentage");
                    let _ = add_fn(query, vram_path.as_ptr(), 0, &mut vram_counter);
                    let _ = add_fn(query, eng_path.as_ptr(), 0, &mut engine_counter);
                    let _ = collect_fn(query);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };

        Self {
            api: if opened { Some(api) } else { None },
            query: if opened { query } else { std::ptr::null_mut() },
            vram_counter,
            engine_counter,
            primed: opened,
        }
    }

    pub fn sample(&mut self) -> HashMap<u32, ProcessGpuUsage> {
        let mut out: HashMap<u32, ProcessGpuUsage> = HashMap::new();
        let Some(ref api) = self.api else {
            return out;
        };
        if self.query.is_null() {
            return out;
        }
        let (Some(collect_fn), Some(get_arr_fn)) =
            (api.collect_query_data, api.get_formatted_counter_array)
        else {
            return out;
        };

        unsafe {
            if collect_fn(self.query) != 0 {
                return out;
            }
            if !self.primed {
                self.primed = true;
                return out;
            }

            if !self.vram_counter.is_null() {
                read_counter_array(get_arr_fn, self.vram_counter, PDH_FMT_LARGE, |pid, item| {
                    if item.fmt_value.c_status <= 1 {
                        let bytes = item.fmt_value.value.large_value.max(0) as f64;
                        let mb = bytes / (1024.0 * 1024.0);
                        let entry = out.entry(pid).or_default();
                        entry.vram_mb += mb;
                    }
                });
            }

            if !self.engine_counter.is_null() {
                read_counter_array(
                    get_arr_fn,
                    self.engine_counter,
                    PDH_FMT_DOUBLE,
                    |pid, item| {
                        if item.fmt_value.c_status <= 1 {
                            let pct = item.fmt_value.value.double_value;
                            if pct.is_finite() && pct > 0.0 {
                                let entry = out.entry(pid).or_default();
                                if pct > entry.gpu_percent {
                                    entry.gpu_percent = pct.min(100.0);
                                }
                            }
                        }
                    },
                );
            }
        }

        for v in out.values_mut() {
            v.vram_mb = (v.vram_mb * 10.0).round() / 10.0;
            v.gpu_percent = (v.gpu_percent * 10.0).round() / 10.0;
        }
        out
    }
}

impl Drop for GpuMonitorService {
    fn drop(&mut self) {
        if !self.query.is_null() {
            if let Some(ref api) = self.api {
                if let Some(close_fn) = api.close_query {
                    unsafe {
                        let _ = close_fn(self.query);
                    }
                }
            }
            self.query = std::ptr::null_mut();
        }
    }
}

unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while len < 512 && *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

unsafe fn read_counter_array<F>(
    get_arr_fn: PdhGetFormattedCounterArrayFn,
    counter: HANDLE,
    format: u32,
    mut on_item: F,
) where
    F: FnMut(u32, &PdhFmtCounterValueItemW),
{
    let mut buf_size: u32 = 0;
    let mut item_count: u32 = 0;
    let status = get_arr_fn(
        counter,
        format,
        &mut buf_size,
        &mut item_count,
        std::ptr::null_mut(),
    );
    if status != PDH_MORE_DATA || buf_size == 0 || buf_size > 8 * 1024 * 1024 {
        return;
    }

    let mut aligned_buf: Vec<u64> = Vec::new();
    let mut filled = false;
    for _ in 0..3 {
        if buf_size == 0 || buf_size > 8 * 1024 * 1024 {
            return;
        }
        let words = (buf_size as usize).div_ceil(8);
        aligned_buf.resize(words, 0);
        let status2 = get_arr_fn(
            counter,
            format,
            &mut buf_size,
            &mut item_count,
            aligned_buf.as_mut_ptr() as *mut c_void,
        );
        if status2 == 0 {
            filled = item_count > 0;
            break;
        }
        if status2 != PDH_MORE_DATA {
            return;
        }
    }
    if !filled {
        return;
    }

    let items_ptr = aligned_buf.as_ptr() as *const PdhFmtCounterValueItemW;
    let max_items = (buf_size as usize) / std::mem::size_of::<PdhFmtCounterValueItemW>();
    let count = (item_count as usize).min(max_items);
    let items = std::slice::from_raw_parts(items_ptr, count);
    for item in items {
        let name = wide_ptr_to_string(item.sz_name);
        if let Some(pid) = parse_pdh_pid(&name) {
            on_item(pid, item);
        }
    }
}
