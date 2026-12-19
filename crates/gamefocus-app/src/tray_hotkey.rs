use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use gamefocus_core::models::MonitorSnapshot;
use gamefocus_core::native::win32::to_wide_null;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, DIB_RGB_COLORS, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, HBITMAP,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_NONE, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    SetMenuDefaultItem, TrackPopupMenu, TranslateMessage, HICON, HMENU, ICONINFO, MF_CHECKED,
    MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_APP, WM_COMMAND, WM_DESTROY, WM_ENDSESSION, WM_HOTKEY,
    WM_LBUTTONDBLCLK, WM_NULL, WM_QUERYENDSESSION, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

use crate::hotkeys::try_parse_hotkey;

const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_EXEC_CMD: u32 = WM_APP + 2;
const WM_POWERBROADCAST: u32 = 0x0218;
const PBT_APMSUSPEND: WPARAM = 0x0004;
const PBT_APMRESUMESUSPEND: WPARAM = 0x0007;
const PBT_APMRESUMEAUTOMATIC: WPARAM = 0x0012;
const HOTKEY_ID: i32 = 0x4746;

const CMD_OPEN: usize = 1001;
const CMD_FORCE_MODE: usize = 1002;
const CMD_TEMP_PAUSE: usize = 1003;
const CMD_PAUSE: usize = 1004;
const CMD_EXIT: usize = 1005;
const CMD_WHITELIST_BASE: usize = 2000;

#[derive(Debug, Clone)]
pub enum TrayEvent {
    OpenWindow,
    ToggleForceMode,
    ToggleTemporaryPause,
    TogglePause,
    WhitelistProcess(String),
    HotkeyPressed,
    ExitRequested,
    SystemEnding,
    SystemSuspending,
    SystemResumed,
}

#[derive(Clone, Default)]
struct TraySnapshotState {
    is_forced: bool,
    is_monitoring_enabled: bool,
    is_game_mode_active: bool,
    temp_pause_remaining: Option<i32>,
    active_game_name: Option<String>,
    total_throttled_count: usize,
    throttled_items: Vec<(String, f64)>, // (process_name, working_set_mb)
}

enum WorkerCommand {
    UpdateSnapshot(TraySnapshotState),
    ShowNotification(String, String),
    UpdateHotkey {
        enabled: bool,
        preset: String,
        reply: SyncSender<bool>,
    },
    Shutdown(Option<SyncSender<()>>),
}

struct WindowUserData {
    cmd_rx: Receiver<WorkerCommand>,
    event_tx: Sender<TrayEvent>,
    on_system_ending: Arc<dyn Fn() + Send + Sync>,
    on_system_suspending: Arc<dyn Fn() + Send + Sync>,
    shutdown_reply: Option<SyncSender<()>>,
    state: TraySnapshotState,
    nid_added: bool,
    icon_idle: HICON,
    icon_active: HICON,
    icon_paused: HICON,
    hotkey_registered: bool,
    menu_whitelist_names: Vec<String>,
}

unsafe impl Send for WindowUserData {}

pub struct TrayHotkeyManager {
    hwnd_raw: usize,
    cmd_tx: Sender<WorkerCommand>,
    worker: Option<JoinHandle<()>>,
}

impl TrayHotkeyManager {
    pub fn start(
        event_tx: Sender<TrayEvent>,
        on_system_ending: Arc<dyn Fn() + Send + Sync>,
        on_system_suspending: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
        let (hwnd_tx, hwnd_rx) = mpsc::sync_channel::<usize>(1);

        let worker = thread::spawn(move || {
            run_win32_tray_loop(
                cmd_rx,
                event_tx,
                on_system_ending,
                on_system_suspending,
                hwnd_tx,
            );
        });

        let hwnd_raw = hwnd_rx.recv().unwrap_or(0);
        Self {
            hwnd_raw,
            cmd_tx,
            worker: Some(worker),
        }
    }

    pub fn update_snapshot(&self, snapshot: &MonitorSnapshot) {
        if self.hwnd_raw == 0 {
            return;
        }
        let state = TraySnapshotState {
            is_forced: snapshot.is_forced_game_mode,
            is_monitoring_enabled: snapshot.is_monitoring_enabled,
            is_game_mode_active: snapshot.is_game_mode_active,
            temp_pause_remaining: snapshot.temporary_pause_remaining_seconds,
            active_game_name: snapshot.active_games.first().map(|g| g.name.clone()),
            total_throttled_count: snapshot.throttled_processes.len(),
            throttled_items: snapshot
                .throttled_processes
                .iter()
                .take(15)
                .map(|p| (p.process_name.clone(), p.working_set_mb))
                .collect(),
        };
        let _ = self.cmd_tx.send(WorkerCommand::UpdateSnapshot(state));
        unsafe {
            let _ = PostMessageW(self.hwnd_raw as HWND, WM_EXEC_CMD, 0, 0);
        }
    }

    pub fn show_notification(&self, title: &str, message: &str) {
        if self.hwnd_raw == 0 || message.trim().is_empty() {
            return;
        }
        let _ = self.cmd_tx.send(WorkerCommand::ShowNotification(
            title.to_string(),
            message.to_string(),
        ));
        unsafe {
            let _ = PostMessageW(self.hwnd_raw as HWND, WM_EXEC_CMD, 0, 0);
        }
    }

    pub fn update_hotkey(&self, enabled: bool, preset: &str) -> bool {
        if self.hwnd_raw == 0 {
            return !enabled;
        }
        let (tx, rx) = mpsc::sync_channel::<bool>(1);
        let _ = self.cmd_tx.send(WorkerCommand::UpdateHotkey {
            enabled,
            preset: preset.to_string(),
            reply: tx,
        });
        unsafe {
            let _ = PostMessageW(self.hwnd_raw as HWND, WM_EXEC_CMD, 0, 0);
        }
        rx.recv_timeout(std::time::Duration::from_millis(1000))
            .unwrap_or(false)
    }

    pub fn shutdown_now(&self) {
        if self.hwnd_raw != 0 {
            let (tx, rx) = mpsc::sync_channel::<()>(1);
            let _ = self.cmd_tx.send(WorkerCommand::Shutdown(Some(tx)));
            unsafe {
                let _ = PostMessageW(self.hwnd_raw as HWND, WM_EXEC_CMD, 0, 0);
            }
            let _ = rx.recv_timeout(std::time::Duration::from_millis(600));
        }
    }
}

impl Drop for TrayHotkeyManager {
    fn drop(&mut self) {
        if self.hwnd_raw != 0 {
            let _ = self.cmd_tx.send(WorkerCommand::Shutdown(None));
            unsafe {
                let _ = PostMessageW(self.hwnd_raw as HWND, WM_EXEC_CMD, 0, 0);
            }
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

static WINDOW_STATE: Mutex<Option<Box<WindowUserData>>> = Mutex::new(None);
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

fn run_win32_tray_loop(
    cmd_rx: Receiver<WorkerCommand>,
    event_tx: Sender<TrayEvent>,
    on_system_ending: Arc<dyn Fn() + Send + Sync>,
    on_system_suspending: Arc<dyn Fn() + Send + Sync>,
    hwnd_tx: SyncSender<usize>,
) {
    unsafe {
        let tc_w = to_wide_null("TaskbarCreated");
        TASKBAR_CREATED_MSG.store(RegisterWindowMessageW(tc_w.as_ptr()), Ordering::Relaxed);

        let hinstance = GetModuleHandleW(std::ptr::null());
        let class_name = to_wide_null("GameFocusTrayMessageWindow");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name.as_ptr(),
            ..std::mem::zeroed()
        };
        let _ = RegisterClassW(&wc);

        let icon_idle = create_state_icon(79, 140, 255);
        let icon_active = create_state_icon(34, 197, 94);
        let icon_paused = create_state_icon(120, 130, 150);

        {
            let mut guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(Box::new(WindowUserData {
                cmd_rx,
                event_tx,
                on_system_ending,
                on_system_suspending,
                shutdown_reply: None,
                state: TraySnapshotState {
                    is_monitoring_enabled: true,
                    ..Default::default()
                },
                nid_added: false,
                icon_idle,
                icon_active,
                icon_paused,
                hotkey_registered: false,
                menu_whitelist_names: Vec::new(),
            }));
        }

        let title = to_wide_null("GameFocus Tray");
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );

        if !hwnd.is_null() {
            add_or_update_tray_icon(hwnd, false);
        }

        let _ = hwnd_tx.send(hwnd as usize);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        cleanup_tray_resources(hwnd);
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let tc_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
    if tc_msg != 0 && msg == tc_msg {
        {
            let mut guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut data) = *guard {
                data.nid_added = false;
            }
        }
        add_or_update_tray_icon(hwnd, false);
        return 0;
    }

    match msg {
        WM_EXEC_CMD => {
            process_pending_commands(hwnd);
            0
        }
        WM_HOTKEY => {
            if wparam == HOTKEY_ID as WPARAM {
                emit_event(TrayEvent::HotkeyPressed);
            }
            0
        }
        WM_TRAY_CALLBACK => {
            let sub = (lparam & 0xFFFF) as u32;
            if sub == WM_LBUTTONDBLCLK {
                emit_event(TrayEvent::OpenWindow);
            } else if sub == WM_RBUTTONUP {
                show_context_menu(hwnd);
            }
            0
        }
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            match id {
                CMD_OPEN => emit_event(TrayEvent::OpenWindow),
                CMD_FORCE_MODE => emit_event(TrayEvent::ToggleForceMode),
                CMD_TEMP_PAUSE => emit_event(TrayEvent::ToggleTemporaryPause),
                CMD_PAUSE => emit_event(TrayEvent::TogglePause),
                CMD_EXIT => emit_event(TrayEvent::ExitRequested),
                n if (CMD_WHITELIST_BASE..CMD_WHITELIST_BASE + 32).contains(&n) => {
                    let idx = n - CMD_WHITELIST_BASE;
                    let proc_opt = {
                        let guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
                        guard
                            .as_ref()
                            .and_then(|d| d.menu_whitelist_names.get(idx).cloned())
                    };
                    if let Some(name) = proc_opt {
                        emit_event(TrayEvent::WhitelistProcess(name));
                    }
                }
                _ => {}
            }
            0
        }
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wparam != 0 {
                run_system_ending_sync();
                emit_event(TrayEvent::SystemEnding);
            }
            0
        }
        WM_POWERBROADCAST => {
            if wparam == PBT_APMSUSPEND {
                run_system_suspending_sync();
                emit_event(TrayEvent::SystemSuspending);
                1
            } else if wparam == PBT_APMRESUMEAUTOMATIC || wparam == PBT_APMRESUMESUSPEND {
                emit_event(TrayEvent::SystemResumed);
                1
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run_system_ending_sync() {
    let cb = {
        let guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|d| Arc::clone(&d.on_system_ending))
    };
    if let Some(f) = cb {
        f();
    }
}

fn run_system_suspending_sync() {
    let cb = {
        let guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|d| Arc::clone(&d.on_system_suspending))
    };
    if let Some(f) = cb {
        f();
    }
}

fn emit_event(ev: TrayEvent) {
    let tx_opt = {
        let guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|d| d.event_tx.clone())
    };
    if let Some(tx) = tx_opt {
        let _ = tx.send(ev);
    }
}

unsafe fn process_pending_commands(hwnd: HWND) {
    let cmds: Vec<WorkerCommand> = {
        let guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref data) = *guard else {
            return;
        };
        let mut list = Vec::new();
        while let Ok(c) = data.cmd_rx.try_recv() {
            list.push(c);
        }
        list
    };

    for cmd in cmds {
        match cmd {
            WorkerCommand::UpdateSnapshot(state) => {
                {
                    let mut guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(ref mut data) = *guard {
                        data.state = state;
                    }
                }
                add_or_update_tray_icon(hwnd, true);
            }
            WorkerCommand::ShowNotification(title, message) => {
                show_balloon(hwnd, &title, &message);
            }
            WorkerCommand::UpdateHotkey {
                enabled,
                preset,
                reply,
            } => {
                let mut guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
                let ok = if let Some(ref mut data) = *guard {
                    if data.hotkey_registered {
                        let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
                        data.hotkey_registered = false;
                    }
                    if !enabled {
                        true
                    } else if let Some((mods, vk)) = try_parse_hotkey(&preset) {
                        let reg_ok = RegisterHotKey(hwnd, HOTKEY_ID, mods | MOD_NOREPEAT, vk) != 0;
                        data.hotkey_registered = reg_ok;
                        reg_ok
                    } else {
                        false
                    }
                } else {
                    false
                };
                let _ = reply.send(ok);
            }
            WorkerCommand::Shutdown(reply) => {
                if let Some(tx) = reply {
                    let mut guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(ref mut data) = *guard {
                        data.shutdown_reply = Some(tx);
                    }
                }
                let _ = DestroyWindow(hwnd);
                return;
            }
        }
    }
}

unsafe fn add_or_update_tray_icon(hwnd: HWND, is_update_check: bool) {
    let (icon, tip, use_modify) = {
        let guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref data) = *guard else {
            return;
        };

        let (icon, tip) =
            if !data.state.is_monitoring_enabled || data.state.temp_pause_remaining.is_some() {
                let text = if data.state.temp_pause_remaining.is_some() {
                    "GameFocus — временная пауза".to_string()
                } else {
                    "GameFocus — мониторинг на паузе".to_string()
                };
                (data.icon_paused, text)
            } else if data.state.is_game_mode_active {
                let game = data
                    .state
                    .active_game_name
                    .as_deref()
                    .unwrap_or("Ручной режим");
                (
                    data.icon_active,
                    format!(
                        "GameFocus: {} (ограничено: {})",
                        game, data.state.total_throttled_count
                    ),
                )
            } else {
                (data.icon_idle, "GameFocus — ожидание игры".to_string())
            };
        (icon, tip, data.nid_added && is_update_check)
    };

    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY_CALLBACK;
    nid.hIcon = icon;
    write_wide_fixed(&mut nid.szTip, &tip);

    if use_modify {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    } else if Shell_NotifyIconW(NIM_ADD, &nid) != 0 {
        let mut guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut data) = *guard {
            data.nid_added = true;
        }
    }
}

unsafe fn show_balloon(hwnd: HWND, title: &str, message: &str) {
    let nid_added = {
        let guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().is_some_and(|d| d.nid_added)
    };
    if !nid_added {
        return;
    }

    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_NONE;
    write_wide_fixed(&mut nid.szInfoTitle, title);
    write_wide_fixed(&mut nid.szInfo, message);
    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
}

unsafe fn show_context_menu(hwnd: HWND) {
    let state = {
        let mut guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref mut data) = *guard else {
            return;
        };
        data.menu_whitelist_names = data
            .state
            .throttled_items
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        data.state.clone()
    };

    let menu: HMENU = CreatePopupMenu();
    if menu.is_null() {
        return;
    }

    let open_w = to_wide_null("Открыть GameFocus");
    let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, open_w.as_ptr());
    let _ = SetMenuDefaultItem(menu, CMD_OPEN as u32, 0);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());

    let force_w = to_wide_null("Принудительный игровой режим");
    let _ = AppendMenuW(
        menu,
        MF_STRING | if state.is_forced { MF_CHECKED } else { MF_UNCHECKED },
        CMD_FORCE_MODE,
        force_w.as_ptr(),
    );

    let (temp_label, temp_checked) = if let Some(rem) = state.temp_pause_remaining {
        let mins = rem / 60;
        let secs = rem % 60;
        (format!("Возобновить сейчас (пауза {}:{:02})", mins, secs), true)
    } else {
        ("Снять ограничения на 5 минут".to_string(), false)
    };
    let temp_w = to_wide_null(&temp_label);
    let _ = AppendMenuW(
        menu,
        MF_STRING | if temp_checked { MF_CHECKED } else { MF_UNCHECKED },
        CMD_TEMP_PAUSE,
        temp_w.as_ptr(),
    );

    let pause_w = to_wide_null("Пауза мониторинга");
    let _ = AppendMenuW(
        menu,
        MF_STRING
            | if !state.is_monitoring_enabled {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            },
        CMD_PAUSE,
        pause_w.as_ptr(),
    );

    let count = state.total_throttled_count;
    let throttled_title = to_wide_null(&format!("Ограниченные сейчас ({})", count));
    if count == 0 {
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, throttled_title.as_ptr());
    } else {
        let submenu = CreatePopupMenu();
        for (idx, (proc_name, mb)) in state.throttled_items.iter().enumerate() {
            let label = to_wide_null(&format!("{}.exe ({:.1} МБ) — в белый список", proc_name, mb));
            let _ = AppendMenuW(submenu, MF_STRING, CMD_WHITELIST_BASE + idx, label.as_ptr());
        }
        let _ = AppendMenuW(
            menu,
            MF_POPUP,
            submenu as usize,
            throttled_title.as_ptr(),
        );
    }

    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
    let exit_w = to_wide_null("Выход (восстановить процессы)");
    let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, exit_w.as_ptr());

    let mut pt = POINT { x: 0, y: 0 };
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        0,
        hwnd,
        std::ptr::null(),
    );
    let _ = PostMessageW(hwnd, WM_NULL, 0, 0);
    let _ = DestroyMenu(menu);
}

unsafe fn cleanup_tray_resources(hwnd: HWND) {
    let reply = {
        let mut guard = WINDOW_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let taken = guard.take();
        drop(guard);
        let mut reply = None;
        if let Some(data) = taken {
            reply = data.shutdown_reply;
            if data.hotkey_registered && !hwnd.is_null() {
                let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
            }
            if data.nid_added && !hwnd.is_null() {
                let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = 1;
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            if !data.icon_idle.is_null() {
                let _ = DestroyIcon(data.icon_idle);
            }
            if !data.icon_active.is_null() {
                let _ = DestroyIcon(data.icon_active);
            }
            if !data.icon_paused.is_null() {
                let _ = DestroyIcon(data.icon_paused);
            }
        }
        reply
    };
    if let Some(tx) = reply {
        let _ = tx.send(());
    }
}

unsafe fn create_state_icon(r: u8, g: u8, b: u8) -> HICON {
    let size = 32i32;
    let mut bmi: BITMAPINFO = std::mem::zeroed();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = size;
    bmi.bmiHeader.biHeight = -size; // top-down
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;

    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    let hbm_color: HBITMAP = CreateDIBSection(
        std::ptr::null_mut(),
        &bmi,
        DIB_RGB_COLORS,
        &mut bits_ptr,
        std::ptr::null_mut(),
        0,
    );
    if hbm_color.is_null() || bits_ptr.is_null() {
        return std::ptr::null_mut();
    }

    let pixels = std::slice::from_raw_parts_mut(bits_ptr as *mut u32, (size * size) as usize);
    let center = 15.5f32;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let px = if dist <= 5.8 {
                // Inner accent dot
                ((0xFFu32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
            } else if (11.2..=13.8).contains(&dist) {
                // Outer accent ring
                ((0xFFu32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
            } else if dist < 11.2 {
                // Dark background circle
                0xFF_14_18_22u32
            } else {
                0x00_00_00_00u32
            };
            pixels[(y * size + x) as usize] = px;
        }
    }

    let mask_bytes = vec![0u8; (size * size / 8) as usize];
    let hbm_mask = CreateBitmap(size, size, 1, 1, mask_bytes.as_ptr() as *const c_void);

    let ii = ICONINFO {
        fIcon: 1,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };
    let hicon = CreateIconIndirect(&ii);
    if !hbm_mask.is_null() {
        let _ = DeleteObject(hbm_mask);
    }
    let _ = DeleteObject(hbm_color);
    hicon
}

fn write_wide_fixed(dst: &mut [u16], text: &str) {
    dst.fill(0);
    let max_chars = dst.len().saturating_sub(1);
    for (i, ch) in text.encode_utf16().take(max_chars).enumerate() {
        dst[i] = ch;
    }
}
