use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use windows_sys::core::{GUID, PCSTR, PCWSTR, s};
use windows_sys::Win32::Foundation::{FILETIME, WIN32_ERROR};
use windows_sys::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, ENABLE_TRACE_PARAMETERS, ENABLE_TRACE_PARAMETERS_VERSION_2,
    EVENT_CONTROL_CODE_DISABLE_PROVIDER, EVENT_CONTROL_CODE_ENABLE_PROVIDER,
    EVENT_FILTER_DESCRIPTOR, EVENT_FILTER_EVENT_ID, EVENT_FILTER_TYPE_EVENT_ID,
    EVENT_FILTER_TYPE_PID, EVENT_RECORD, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW,
    EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE, PROCESSTRACE_HANDLE,
    PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME, WNODE_FLAG_TRACED_GUID,
};
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
use windows_sys::Win32::System::Performance::QueryPerformanceFrequency;

const SESSION_NAME: &str = "GameFocus_LiveETW";
const KERNEL_NETWORK_GUID: GUID = GUID::from_u128(0x7dd42a49_5329_4832_8dfd_43d979153a88);
const DXGI_PROVIDER_GUID: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);
const D3D9_PROVIDER_GUID: GUID = GUID::from_u128(0x783aca0a_790e_4d7f_8451_aa850511c6b9);

const INVALID_TRACE_HANDLE: u64 = u64::MAX;
const ERROR_ALREADY_EXISTS: u32 = 183;
const ERROR_WMI_INSTANCE_NOT_FOUND: u32 = 4201;
const DXGI_PRESENT_IDS: [u16; 2] = [42, 55];
const D3D9_PRESENT_IDS: [u16; 1] = [1];
const MAX_NET_EVENT_BYTES: u64 = 64 * 1024 * 1024;
const LIVE_FRAME_WINDOW: usize = 240;
const HISTOGRAM_BUCKETS: usize = 501;

#[derive(Debug, Clone, Default)]
pub struct EtwTickDelta {
    pub network_bytes_by_pid: HashMap<u32, u64>,
    pub live_fps: Option<f64>,
    pub live_one_percent_low_fps: Option<f64>,
    pub session_avg_fps: Option<f64>,
    pub session_one_percent_low_fps: Option<f64>,
    pub stutter_spikes_ms: Vec<f64>,
    pub session_stutter_count: u32,
}

#[derive(Debug, Clone)]
pub struct StutterSuspectInput {
    pub pid: u32,
    pub process_name: String,
    pub cpu_percent: f64,
    pub disk_mb_per_sec: f64,
    pub page_faults_per_sec: f64,
    pub network_kbps: f64,
}

#[derive(Debug, Clone)]
pub struct StutterSuspectMatch {
    pub pid: u32,
    pub process_name: String,
    pub score: f64,
    pub dominant_cause: String,
    pub cpu_percent: f64,
    pub disk_mb_per_sec: f64,
    pub page_faults_per_sec: f64,
    pub network_kbps: f64,
}

pub trait EtwTelemetryBackend: Send + Sync {
    fn start(&self, game_pids: &[u32], track_network: bool, track_frames: bool) -> bool;
    fn update_game_pids(&self, game_pids: &[u32]);
    fn drain_delta(&self) -> EtwTickDelta;
    fn stop(&self);
    fn is_active(&self) -> bool;
}

/// Extracts `(pid, byte_count)` from `Microsoft-Windows-Kernel-Network` TCP/UDP events.
pub fn parse_kernel_network_event(
    event_id: u16,
    header_pid: u32,
    user_data: &[u8],
) -> Option<(u32, u64)> {
    let supported = matches!(event_id, 10 | 11 | 17 | 18 | 26 | 27 | 33 | 34);
    if !supported || user_data.len() < 8 {
        return None;
    }

    let raw_pid = u32::from_le_bytes(user_data[0..4].try_into().ok()?);
    let pid = if raw_pid == 0 || raw_pid == u32::MAX {
        header_pid
    } else {
        raw_pid
    };
    if pid == 0 {
        return None;
    }

    let size = u32::from_le_bytes(user_data[4..8].try_into().ok()?) as u64;
    if size == 0 || size > MAX_NET_EVENT_BYTES {
        return None;
    }

    Some((pid, size))
}

#[derive(Debug)]
pub struct FrameTimeAnalyzer {
    qpc_freq: f64,
    last_present_qpc_by_stream: HashMap<(u32, u16, u64), i64>,
    last_dxgi42_qpc_by_swapchain: HashMap<(u32, u64), i64>,
    last_any_present_qpc: Option<i64>,
    ema_ms: Option<f64>,
    recent_frames_ms: VecDeque<f64>,
    session_histogram: [u64; HISTOGRAM_BUCKETS],
    session_total_frames: u64,
    session_total_ms: f64,
    last_stutter_qpc: Option<i64>,
    pending_stutter_spikes_ms: Vec<f64>,
    session_stutter_count: u32,
}

impl FrameTimeAnalyzer {
    pub fn new(qpc_freq: f64) -> Self {
        Self {
            qpc_freq: qpc_freq.max(1.0),
            last_present_qpc_by_stream: HashMap::new(),
            last_dxgi42_qpc_by_swapchain: HashMap::new(),
            last_any_present_qpc: None,
            ema_ms: None,
            recent_frames_ms: VecDeque::with_capacity(LIVE_FRAME_WINDOW),
            session_histogram: [0; HISTOGRAM_BUCKETS],
            session_total_frames: 0,
            session_total_ms: 0.0,
            last_stutter_qpc: None,
            pending_stutter_spikes_ms: Vec::new(),
            session_stutter_count: 0,
        }
    }

    pub fn record_present_qpc(&mut self, pid: u32, qpc: i64) {
        self.record_present_qpc_for_stream(pid, 42, 0, qpc);
    }

    pub fn record_present_qpc_for_stream(
        &mut self,
        pid: u32,
        event_id: u16,
        swapchain_ptr: u64,
        qpc: i64,
    ) {
        if event_id == 42 {
            self.last_dxgi42_qpc_by_swapchain
                .insert((pid, swapchain_ptr), qpc);
        } else if event_id == 55 {
            if let Some(&last_42) = self.last_dxgi42_qpc_by_swapchain.get(&(pid, swapchain_ptr)) {
                if qpc >= last_42 && ((qpc - last_42) as f64) / self.qpc_freq < 2.0 {
                    return;
                }
            }
        }
        self.last_any_present_qpc = Some(qpc);

        let key = (pid, event_id, swapchain_ptr);
        let Some(prev) = self.last_present_qpc_by_stream.insert(key, qpc) else {
            return;
        };
        if qpc <= prev {
            return;
        }

        let dt_ms = ((qpc - prev) as f64) * 1000.0 / self.qpc_freq;
        if !(0.5..=2000.0).contains(&dt_ms) {
            return;
        }

        if let Some(ema) = self.ema_ms {
            let threshold_ms = (ema * 2.5).max(45.0);
            if dt_ms >= 45.0 && dt_ms >= threshold_ms {
                let debounced = self
                    .last_stutter_qpc
                    .map(|last| ((qpc - last) as f64) / self.qpc_freq < 2.0)
                    .unwrap_or(false);
                if !debounced {
                    self.last_stutter_qpc = Some(qpc);
                    self.pending_stutter_spikes_ms.push((dt_ms * 10.0).round() / 10.0);
                    self.session_stutter_count = self.session_stutter_count.saturating_add(1);
                }
            }
        }

        let next_ema = match self.ema_ms {
            Some(prev_ema) => prev_ema * 0.95 + dt_ms * 0.05,
            None => dt_ms,
        };
        self.ema_ms = Some(next_ema);

        if self.recent_frames_ms.len() >= LIVE_FRAME_WINDOW {
            self.recent_frames_ms.pop_front();
        }
        self.recent_frames_ms.push_back(dt_ms);

        let bucket = (dt_ms.round() as usize).min(HISTOGRAM_BUCKETS - 1);
        self.session_histogram[bucket] = self.session_histogram[bucket].saturating_add(1);
        self.session_total_frames = self.session_total_frames.saturating_add(1);
        self.session_total_ms += dt_ms;
    }

    pub fn expire_stale_live_window(&mut self, now_qpc: i64) {
        if let Some(last) = self.last_any_present_qpc {
            if now_qpc > last && ((now_qpc - last) as f64) / self.qpc_freq > 2.5 {
                self.recent_frames_ms.clear();
            }
        }
    }

    pub fn live_metrics(&self) -> (Option<f64>, Option<f64>) {
        if self.recent_frames_ms.len() < 10 {
            return (None, None);
        }
        let sum: f64 = self.recent_frames_ms.iter().sum();
        let avg_ms = sum / (self.recent_frames_ms.len() as f64);
        let fps = if avg_ms > 0.0 {
            Some(((1000.0 / avg_ms) * 10.0).round() / 10.0)
        } else {
            None
        };

        let mut sorted: Vec<f64> = self.recent_frames_ms.iter().copied().collect();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let idx = ((sorted.len() as f64) * 0.99).floor() as usize;
        let p99_ms = sorted[idx.min(sorted.len() - 1)];
        let one_pct = if p99_ms > 0.0 {
            Some(((1000.0 / p99_ms) * 10.0).round() / 10.0)
        } else {
            None
        };
        (fps, one_pct)
    }

    pub fn session_metrics(&self) -> (Option<f64>, Option<f64>) {
        if self.session_total_frames < 10 || self.session_total_ms <= 0.0 {
            return (None, None);
        }
        let avg_ms = self.session_total_ms / (self.session_total_frames as f64);
        let avg_fps = ((1000.0 / avg_ms) * 10.0).round() / 10.0;

        let target_rank = ((self.session_total_frames as f64) * 0.99).ceil() as u64;
        let mut cumulative = 0u64;
        let mut p99_bucket = 1usize;
        for (bucket, count) in self.session_histogram.iter().enumerate() {
            cumulative = cumulative.saturating_add(*count);
            if cumulative >= target_rank {
                p99_bucket = bucket.max(1);
                break;
            }
        }
        let one_pct = ((1000.0 / (p99_bucket as f64)) * 10.0).round() / 10.0;
        (Some(avg_fps), Some(one_pct))
    }

    pub fn take_stutter_spikes(&mut self) -> Vec<f64> {
        std::mem::take(&mut self.pending_stutter_spikes_ms)
    }

    pub fn session_stutter_count(&self) -> u32 {
        self.session_stutter_count
    }
}

/// Scores background process candidates at the moment of a frame stutter and picks the main suspect.
pub fn rank_stutter_suspect(candidates: &[StutterSuspectInput]) -> Option<StutterSuspectMatch> {
    let mut best: Option<StutterSuspectMatch> = None;

    for c in candidates {
        let cpu_term = c.cpu_percent.max(0.0) * 3.0;
        let disk_term = c.disk_mb_per_sec.max(0.0) * 4.0;
        let fault_term = (c.page_faults_per_sec.max(0.0) / 500.0) * 5.0;
        let net_term = (c.network_kbps.max(0.0) / 256.0) * 3.0;
        let total = cpu_term + disk_term + fault_term + net_term;
        if total < 8.0 {
            continue;
        }

        let terms = [
            ("CPU", cpu_term),
            ("Диск I/O", disk_term),
            ("Page Faults", fault_term),
            ("Сеть", net_term),
        ];
        let dominant = terms
            .iter()
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(label, _)| (*label).to_string())
            .unwrap_or_else(|| "CPU".to_string());

        let replace = best
            .as_ref()
            .map(|current| total > current.score)
            .unwrap_or(true);
        if replace {
            best = Some(StutterSuspectMatch {
                pid: c.pid,
                process_name: c.process_name.clone(),
                score: (total * 10.0).round() / 10.0,
                dominant_cause: dominant,
                cpu_percent: (c.cpu_percent * 10.0).round() / 10.0,
                disk_mb_per_sec: (c.disk_mb_per_sec * 10.0).round() / 10.0,
                page_faults_per_sec: c.page_faults_per_sec.round(),
                network_kbps: c.network_kbps.round(),
            });
        }
    }

    best
}

struct EtwApi {
    start_trace_w: unsafe extern "system" fn(
        *mut CONTROLTRACE_HANDLE,
        PCWSTR,
        *mut EVENT_TRACE_PROPERTIES,
    ) -> WIN32_ERROR,
    control_trace_w: unsafe extern "system" fn(
        CONTROLTRACE_HANDLE,
        PCWSTR,
        *mut EVENT_TRACE_PROPERTIES,
        u32,
    ) -> WIN32_ERROR,
    enable_trace_ex2: unsafe extern "system" fn(
        CONTROLTRACE_HANDLE,
        *const GUID,
        u32,
        u8,
        u64,
        u64,
        u32,
        *const ENABLE_TRACE_PARAMETERS,
    ) -> WIN32_ERROR,
    open_trace_w: unsafe extern "system" fn(*mut EVENT_TRACE_LOGFILEW) -> PROCESSTRACE_HANDLE,
    process_trace: unsafe extern "system" fn(
        *const PROCESSTRACE_HANDLE,
        u32,
        *const FILETIME,
        *const FILETIME,
    ) -> WIN32_ERROR,
    close_trace: unsafe extern "system" fn(PROCESSTRACE_HANDLE) -> WIN32_ERROR,
}

unsafe fn load_proc<T>(module: windows_sys::Win32::Foundation::HMODULE, name: PCSTR) -> Option<T> {
    let proc_ptr = GetProcAddress(module, name)?;
    Some(std::mem::transmute_copy(&proc_ptr))
}

fn etw_api() -> Option<&'static EtwApi> {
    static API: OnceLock<Option<EtwApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let advapi = crate::native::win32::load_system_dll("advapi32.dll");
        if advapi.is_null() {
            return None;
        }
        Some(EtwApi {
            start_trace_w: load_proc(advapi, s!("StartTraceW"))?,
            control_trace_w: load_proc(advapi, s!("ControlTraceW"))?,
            enable_trace_ex2: load_proc(advapi, s!("EnableTraceEx2"))?,
            open_trace_w: load_proc(advapi, s!("OpenTraceW"))?,
            process_trace: load_proc(advapi, s!("ProcessTrace"))?,
            close_trace: load_proc(advapi, s!("CloseTrace"))?,
        })
    })
    .as_ref()
}

struct EtwSharedState {
    track_network: AtomicBool,
    track_frames: AtomicBool,
    game_pids: Mutex<HashSet<u32>>,
    network_bytes_by_pid: Mutex<HashMap<u32, u64>>,
    frame_analyzer: Mutex<FrameTimeAnalyzer>,
}

impl EtwSharedState {
    fn new(qpc_freq: f64, game_pids: &[u32], track_network: bool, track_frames: bool) -> Self {
        Self {
            track_network: AtomicBool::new(track_network),
            track_frames: AtomicBool::new(track_frames),
            game_pids: Mutex::new(game_pids.iter().copied().collect()),
            network_bytes_by_pid: Mutex::new(HashMap::new()),
            frame_analyzer: Mutex::new(FrameTimeAnalyzer::new(qpc_freq)),
        }
    }
}

struct ActiveSession {
    session_handle: CONTROLTRACE_HANDLE,
    trace_handle: PROCESSTRACE_HANDLE,
    track_frames: bool,
    last_filtered_pids: Vec<u32>,
    shared: Arc<EtwSharedState>,
    consumer_thread: Option<JoinHandle<()>>,
}

pub struct Win32EtwTelemetryBackend {
    active: Mutex<Option<ActiveSession>>,
}

impl Default for Win32EtwTelemetryBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Win32EtwTelemetryBackend {
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
        }
    }
}

impl Drop for Win32EtwTelemetryBackend {
    fn drop(&mut self) {
        self.stop();
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn alloc_properties_buffer(session_wide: &[u16]) -> Vec<u64> {
    let props_size = size_of::<EVENT_TRACE_PROPERTIES>();
    let name_bytes = std::mem::size_of_val(session_wide);
    let total_size = props_size + name_bytes;
    let mut buf = vec![0u64; total_size.div_ceil(size_of::<u64>())];
    unsafe {
        let base_ptr = buf.as_mut_ptr() as *mut u8;
        let props = &mut *(base_ptr as *mut EVENT_TRACE_PROPERTIES);
        props.Wnode.BufferSize = total_size as u32;
        props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        props.Wnode.ClientContext = 1; // QPC timestamps
        props.BufferSize = 64;
        props.MinimumBuffers = 4;
        props.MaximumBuffers = 16;
        props.FlushTimer = 1;
        props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        props.LoggerNameOffset = props_size as u32;

        let dst = base_ptr.add(props_size) as *mut u16;
        std::ptr::copy_nonoverlapping(session_wide.as_ptr(), dst, session_wide.len());
    }
    buf
}

fn query_qpc_frequency() -> f64 {
    let mut freq = 0i64;
    unsafe {
        if QueryPerformanceFrequency(&mut freq) != 0 && freq > 0 {
            return freq as f64;
        }
    }
    10_000_000.0
}

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

fn enable_filtered_frame_provider(
    api: &EtwApi,
    session_handle: CONTROLTRACE_HANDLE,
    provider_guid: &GUID,
    event_ids: &[u16],
    game_pids: &[u32],
) -> bool {
    let extra_ids = event_ids.len().saturating_sub(1);
    let filter_bytes_len = size_of::<EVENT_FILTER_EVENT_ID>() + extra_ids * size_of::<u16>();
    let mut filter_buf = vec![0u64; filter_bytes_len.div_ceil(size_of::<u64>())];
    unsafe {
        let eid = &mut *(filter_buf.as_mut_ptr() as *mut EVENT_FILTER_EVENT_ID);
        eid.FilterIn = 1;
        eid.Reserved = 0;
        eid.Count = event_ids.len() as u16;
        let events_ptr = eid.Events.as_mut_ptr();
        for (i, id) in event_ids.iter().enumerate() {
            *events_ptr.add(i) = *id;
        }
    }

    let mut descriptors = vec![EVENT_FILTER_DESCRIPTOR {
        Ptr: filter_buf.as_ptr() as u64,
        Size: filter_bytes_len as u32,
        Type: EVENT_FILTER_TYPE_EVENT_ID,
    }];

    let pids_clamped: Vec<u32> = game_pids.iter().copied().take(8).collect();
    if !pids_clamped.is_empty() {
        descriptors.push(EVENT_FILTER_DESCRIPTOR {
            Ptr: pids_clamped.as_ptr() as u64,
            Size: (pids_clamped.len() * size_of::<u32>()) as u32,
            Type: EVENT_FILTER_TYPE_PID,
        });
    }

    let params = ENABLE_TRACE_PARAMETERS {
        Version: ENABLE_TRACE_PARAMETERS_VERSION_2,
        EnableProperty: 0,
        ControlFlags: 0,
        SourceId: GUID {
            data1: 0,
            data2: 0,
            data3: 0,
            data4: [0; 8],
        },
        EnableFilterDesc: descriptors.as_mut_ptr(),
        FilterDescCount: descriptors.len() as u32,
    };

    unsafe {
        (api.enable_trace_ex2)(
            session_handle,
            provider_guid,
            EVENT_CONTROL_CODE_ENABLE_PROVIDER,
            4,
            u64::MAX,
            0,
            0,
            &params,
        ) == 0
    }
}

unsafe extern "system" fn etw_event_record_callback(record: *mut EVENT_RECORD) {
    if record.is_null() {
        return;
    }
    let rec = &*record;
    if rec.UserContext.is_null() {
        return;
    }
    let shared = &*(rec.UserContext as *const EtwSharedState);
    let provider = &rec.EventHeader.ProviderId;
    let event_id = rec.EventHeader.EventDescriptor.Id;
    let header_pid = rec.EventHeader.ProcessId;

    if guid_eq(provider, &KERNEL_NETWORK_GUID) {
        if !shared.track_network.load(Ordering::Relaxed) {
            return;
        }
        let user_data = if !rec.UserData.is_null() && rec.UserDataLength > 0 {
            std::slice::from_raw_parts(rec.UserData as *const u8, rec.UserDataLength as usize)
        } else {
            &[]
        };
        if let Some((pid, bytes)) = parse_kernel_network_event(event_id, header_pid, user_data) {
            if let Ok(mut map) = shared.network_bytes_by_pid.lock() {
                let entry = map.entry(pid).or_insert(0);
                *entry = entry.saturating_add(bytes);
            }
        }
        return;
    }

    if !shared.track_frames.load(Ordering::Relaxed) || header_pid == 0 {
        return;
    }

    let is_dxgi = guid_eq(provider, &DXGI_PROVIDER_GUID) && matches!(event_id, 42 | 55);
    let is_present = is_dxgi || (guid_eq(provider, &D3D9_PROVIDER_GUID) && event_id == 1);
    if !is_present {
        return;
    }

    let tracked = shared
        .game_pids
        .lock()
        .map(|pids| pids.contains(&header_pid))
        .unwrap_or(false);
    if !tracked {
        return;
    }

    let swapchain_ptr = if is_dxgi && !rec.UserData.is_null() && rec.UserDataLength >= 8 {
        let bytes = std::slice::from_raw_parts(rec.UserData as *const u8, 8);
        u64::from_le_bytes(bytes.try_into().unwrap_or([0; 8]))
    } else {
        0
    };

    if let Ok(mut analyzer) = shared.frame_analyzer.lock() {
        analyzer.record_present_qpc_for_stream(
            header_pid,
            event_id,
            swapchain_ptr,
            rec.EventHeader.TimeStamp,
        );
    }
}

impl EtwTelemetryBackend for Win32EtwTelemetryBackend {
    fn start(&self, game_pids: &[u32], track_network: bool, track_frames: bool) -> bool {
        if !track_network && !track_frames {
            return false;
        }
        let Some(api) = etw_api() else {
            return false;
        };

        self.stop();

        let session_wide = to_wide_null(SESSION_NAME);
        let mut stop_buf = alloc_properties_buffer(&session_wide);
        unsafe {
            let err = (api.control_trace_w)(
                CONTROLTRACE_HANDLE { Value: 0 },
                session_wide.as_ptr(),
                stop_buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
                EVENT_TRACE_CONTROL_STOP,
            );
            let _ = err == 0 || err == ERROR_WMI_INSTANCE_NOT_FOUND;
        }

        let mut start_buf = alloc_properties_buffer(&session_wide);
        let mut session_handle = CONTROLTRACE_HANDLE { Value: 0 };
        let start_status = unsafe {
            (api.start_trace_w)(
                &mut session_handle,
                session_wide.as_ptr(),
                start_buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
            )
        };
        if start_status == ERROR_ALREADY_EXISTS {
            let mut retry_stop = alloc_properties_buffer(&session_wide);
            unsafe {
                let _ = (api.control_trace_w)(
                    CONTROLTRACE_HANDLE { Value: 0 },
                    session_wide.as_ptr(),
                    retry_stop.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
            let mut retry_start = alloc_properties_buffer(&session_wide);
            let retry_status = unsafe {
                (api.start_trace_w)(
                    &mut session_handle,
                    session_wide.as_ptr(),
                    retry_start.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
                )
            };
            if retry_status != 0 {
                return false;
            }
        } else if start_status != 0 {
            return false;
        }

        let mut any_provider_enabled = false;
        if track_network {
            const KERNEL_NETWORK_KEYWORDS_IPV4_IPV6: u64 = 0x10 | 0x20;
            let err = unsafe {
                (api.enable_trace_ex2)(
                    session_handle,
                    &KERNEL_NETWORK_GUID,
                    EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                    4,
                    KERNEL_NETWORK_KEYWORDS_IPV4_IPV6,
                    0,
                    0,
                    std::ptr::null(),
                )
            };
            if err == 0 {
                any_provider_enabled = true;
            }
        }

        if track_frames {
            let dxgi_ok = enable_filtered_frame_provider(
                api,
                session_handle,
                &DXGI_PROVIDER_GUID,
                &DXGI_PRESENT_IDS,
                game_pids,
            );
            let d3d9_ok = enable_filtered_frame_provider(
                api,
                session_handle,
                &D3D9_PROVIDER_GUID,
                &D3D9_PRESENT_IDS,
                game_pids,
            );
            any_provider_enabled |= dxgi_ok || d3d9_ok;
        }

        if !any_provider_enabled {
            let mut cleanup_buf = alloc_properties_buffer(&session_wide);
            unsafe {
                let _ = (api.control_trace_w)(
                    session_handle,
                    std::ptr::null(),
                    cleanup_buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
            return false;
        }

        let shared = Arc::new(EtwSharedState::new(
            query_qpc_frequency(),
            game_pids,
            track_network,
            track_frames,
        ));
        let shared_ptr = Arc::as_ptr(&shared) as *mut c_void;

        let mut logger_name = session_wide.clone();
        let mut logfile: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
        logfile.LoggerName = logger_name.as_mut_ptr();
        logfile.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        logfile.Anonymous2.EventRecordCallback = Some(etw_event_record_callback);
        logfile.Context = shared_ptr;

        let trace_handle = unsafe { (api.open_trace_w)(&mut logfile) };
        if trace_handle.Value == INVALID_TRACE_HANDLE {
            let mut cleanup_buf = alloc_properties_buffer(&session_wide);
            unsafe {
                let _ = (api.control_trace_w)(
                    session_handle,
                    std::ptr::null(),
                    cleanup_buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
            return false;
        }

        let thread_shared = Arc::clone(&shared);
        let thread_handle_val = trace_handle;
        let consumer_thread = thread::Builder::new()
            .name("gamefocus-etw".into())
            .spawn(move || {
                let _keep_alive = thread_shared;
                let handles = [thread_handle_val];
                unsafe {
                    let _ = (api.process_trace)(
                        handles.as_ptr(),
                        1,
                        std::ptr::null(),
                        std::ptr::null(),
                    );
                }
            })
            .ok();

        if consumer_thread.is_none() {
            unsafe {
                let _ = (api.close_trace)(trace_handle);
            }
            let mut cleanup_buf = alloc_properties_buffer(&session_wide);
            unsafe {
                let _ = (api.control_trace_w)(
                    session_handle,
                    std::ptr::null(),
                    cleanup_buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
            return false;
        }

        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(ActiveSession {
            session_handle,
            trace_handle,
            track_frames,
            last_filtered_pids: game_pids.to_vec(),
            shared,
            consumer_thread,
        });
        true
    }

    fn update_game_pids(&self, game_pids: &[u32]) {
        let Ok(mut guard) = self.active.lock() else {
            return;
        };
        let Some(session) = guard.as_mut() else {
            return;
        };

        if let Ok(mut pids) = session.shared.game_pids.lock() {
            pids.clear();
            pids.extend(game_pids.iter().copied());
        }

        if session.track_frames && session.last_filtered_pids != game_pids {
            if let Some(api) = etw_api() {
                enable_filtered_frame_provider(
                    api,
                    session.session_handle,
                    &DXGI_PROVIDER_GUID,
                    &DXGI_PRESENT_IDS,
                    game_pids,
                );
                enable_filtered_frame_provider(
                    api,
                    session.session_handle,
                    &D3D9_PROVIDER_GUID,
                    &D3D9_PRESENT_IDS,
                    game_pids,
                );
            }
            session.last_filtered_pids = game_pids.to_vec();
        }
    }

    fn drain_delta(&self) -> EtwTickDelta {
        let Ok(guard) = self.active.lock() else {
            return EtwTickDelta::default();
        };
        let Some(session) = guard.as_ref() else {
            return EtwTickDelta::default();
        };

        let network_bytes_by_pid = session
            .shared
            .network_bytes_by_pid
            .lock()
            .map(|mut map| std::mem::take(&mut *map))
            .unwrap_or_default();

        let (
            live_fps,
            live_one_percent_low_fps,
            session_avg_fps,
            session_one_percent_low_fps,
            stutter_spikes_ms,
            session_stutter_count,
        ) = session
            .shared
            .frame_analyzer
            .lock()
            .map(|mut analyzer| {
                let mut now_qpc = 0i64;
                if unsafe {
                    windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut now_qpc)
                } != 0
                {
                    analyzer.expire_stale_live_window(now_qpc);
                }
                let (live_fps, live_1pct) = analyzer.live_metrics();
                let (sess_fps, sess_1pct) = analyzer.session_metrics();
                let spikes = analyzer.take_stutter_spikes();
                let count = analyzer.session_stutter_count();
                (live_fps, live_1pct, sess_fps, sess_1pct, spikes, count)
            })
            .unwrap_or_default();

        EtwTickDelta {
            network_bytes_by_pid,
            live_fps,
            live_one_percent_low_fps,
            session_avg_fps,
            session_one_percent_low_fps,
            stutter_spikes_ms,
            session_stutter_count,
        }
    }

    fn stop(&self) {
        let session = {
            let Ok(mut guard) = self.active.lock() else {
                return;
            };
            guard.take()
        };

        let Some(mut session) = session else {
            return;
        };

        if let Some(api) = etw_api() {
            let session_wide = to_wide_null(SESSION_NAME);
            let mut props_buf = alloc_properties_buffer(&session_wide);
            unsafe {
                let _ = (api.enable_trace_ex2)(
                    session.session_handle,
                    &KERNEL_NETWORK_GUID,
                    EVENT_CONTROL_CODE_DISABLE_PROVIDER,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null(),
                );
                let _ = (api.enable_trace_ex2)(
                    session.session_handle,
                    &DXGI_PROVIDER_GUID,
                    EVENT_CONTROL_CODE_DISABLE_PROVIDER,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null(),
                );
                let _ = (api.enable_trace_ex2)(
                    session.session_handle,
                    &D3D9_PROVIDER_GUID,
                    EVENT_CONTROL_CODE_DISABLE_PROVIDER,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null(),
                );
                let _ = (api.control_trace_w)(
                    session.session_handle,
                    session_wide.as_ptr(),
                    props_buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
                    EVENT_TRACE_CONTROL_STOP,
                );
                if session.trace_handle.Value != INVALID_TRACE_HANDLE {
                    let _ = (api.close_trace)(session.trace_handle);
                }
            }
        }

        if let Some(handle) = session.consumer_thread.take() {
            let _ = handle.join();
        }
    }

    fn is_active(&self) -> bool {
        self.active
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false)
    }
}
