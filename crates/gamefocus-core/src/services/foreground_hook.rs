use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, GetWindowThreadProcessId, PeekMessageW, PostThreadMessageW,
    TranslateMessage, MSG, PM_NOREMOVE, WM_QUIT,
};

use crate::native::win32::{
    set_win_event_hook, unhook_win_event, EVENT_SYSTEM_FOREGROUND, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS,
};

type ForegroundCallback = Arc<dyn Fn(u32) + Send + Sync>;

fn callback_slot() -> &'static Mutex<Option<ForegroundCallback>> {
    static SLOT: OnceLock<Mutex<Option<ForegroundCallback>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

unsafe extern "system" fn win_event_proc(
    _h_win_event_hook: windows_sys::Win32::Foundation::HANDLE,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    if event != EVENT_SYSTEM_FOREGROUND || hwnd.is_null() {
        return;
    }
    let mut pid = 0u32;
    let _ = GetWindowThreadProcessId(hwnd, &mut pid);
    if pid <= 4 {
        return;
    }
    let cb_opt = callback_slot().lock().ok().and_then(|g| g.clone());
    if let Some(cb) = cb_opt {
        cb(pid);
    }
}

pub struct ForegroundHookService {
    thread_id: Arc<Mutex<Option<u32>>>,
    handle: Option<JoinHandle<()>>,
}

impl ForegroundHookService {
    pub fn start<F>(on_foreground_pid: F) -> Self
    where
        F: Fn(u32) + Send + Sync + 'static,
    {
        if let Ok(mut guard) = callback_slot().lock() {
            *guard = Some(Arc::new(on_foreground_pid));
        }

        let thread_id = Arc::new(Mutex::new(None));
        let tid_ref = Arc::clone(&thread_id);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();

        let handle = thread::spawn(move || unsafe {
            let tid = GetCurrentThreadId();
            if let Ok(mut guard) = tid_ref.lock() {
                *guard = Some(tid);
            }

            let mut init_msg: MSG = std::mem::zeroed();
            let _ = PeekMessageW(&mut init_msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);

            let hook = set_win_event_hook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                std::ptr::null_mut(),
                win_event_proc as *const () as usize,
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            let _ = ready_tx.send(());

            if !hook.is_null() {
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                }
                let _ = unhook_win_event(hook);
            }
        });

        let _ = ready_rx.recv();

        Self {
            thread_id,
            handle: Some(handle),
        }
    }
}

impl Drop for ForegroundHookService {
    fn drop(&mut self) {
        if let Ok(mut guard) = callback_slot().lock() {
            *guard = None;
        }
        if let Ok(guard) = self.thread_id.lock() {
            if let Some(tid) = *guard {
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_QUIT, 0 as WPARAM, 0 as LPARAM);
                }
            }
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
