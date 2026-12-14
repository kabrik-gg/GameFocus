use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use gamefocus_core::native::win32::has_other_running_process_named;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcessId, OpenEventW, ReleaseMutex, SetEvent,
    WaitForMultipleObjects, INFINITE,
};

const MUTEX_NAME: &str = "Local\\GameFocus_SingleInstance_Mutex";
const SHOW_EVENT_NAME: &str = "Local\\GameFocus_ShowWindow_Event";
const EXIT_EVENT_NAME: &str = "Local\\GameFocus_Exit_Event";
const EVENT_MODIFY_STATE: u32 = 0x0002;

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct SingleInstanceGuard {
    mutex_handle: HANDLE,
    show_event: HANDLE,
    exit_event: HANDLE,
    stop_event: HANDLE,
    stop_flag: Arc<AtomicBool>,
    listener_thread: Option<JoinHandle<()>>,
}

unsafe impl Send for SingleInstanceGuard {}
unsafe impl Sync for SingleInstanceGuard {}

impl SingleInstanceGuard {
    pub fn signal_exit_existing() -> bool {
        unsafe {
            let exit_w = to_wide_null(EXIT_EVENT_NAME);
            let ev = OpenEventW(EVENT_MODIFY_STATE, 0, exit_w.as_ptr());
            if ev.is_null() {
                return false;
            }
            let ok = SetEvent(ev) != 0;
            let _ = CloseHandle(ev);
            ok
        }
    }

    pub fn acquire_or_signal_existing() -> Option<Self> {
        unsafe {
            let mutex_w = to_wide_null(MUTEX_NAME);
            let mut mutex = CreateMutexW(std::ptr::null(), 1, mutex_w.as_ptr());
            if mutex.is_null() {
                return None;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(mutex);
                if has_other_running_process_named("GameFocus.exe", GetCurrentProcessId()) {
                    let ev_w = to_wide_null(SHOW_EVENT_NAME);
                    let ev = CreateEventW(std::ptr::null(), 0, 0, ev_w.as_ptr());
                    if !ev.is_null() {
                        let _ = SetEvent(ev);
                        let _ = CloseHandle(ev);
                    }
                    return None;
                }
                mutex = std::ptr::null_mut();
            }

            let show_w = to_wide_null(SHOW_EVENT_NAME);
            let show_event = CreateEventW(std::ptr::null(), 0, 0, show_w.as_ptr());
            let exit_w = to_wide_null(EXIT_EVENT_NAME);
            let exit_event = CreateEventW(std::ptr::null(), 0, 0, exit_w.as_ptr());
            let stop_event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());

            Some(Self {
                mutex_handle: mutex,
                show_event,
                exit_event,
                stop_event,
                stop_flag: Arc::new(AtomicBool::new(false)),
                listener_thread: None,
            })
        }
    }

    pub fn start_listeners<FShow, FExit>(&mut self, on_show: FShow, on_exit: FExit)
    where
        FShow: Fn() + Send + 'static,
        FExit: Fn() + Send + 'static,
    {
        if self.show_event.is_null()
            || self.exit_event.is_null()
            || self.stop_event.is_null()
            || self.listener_thread.is_some()
        {
            return;
        }
        let show_raw = self.show_event as usize;
        let exit_raw = self.exit_event as usize;
        let stop_raw = self.stop_event as usize;
        let stop_flag = Arc::clone(&self.stop_flag);

        let handle = thread::spawn(move || {
            let handles = [show_raw as HANDLE, exit_raw as HANDLE, stop_raw as HANDLE];
            while !stop_flag.load(Ordering::SeqCst) {
                let wait = unsafe { WaitForMultipleObjects(3, handles.as_ptr(), 0, INFINITE) };
                if wait == WAIT_OBJECT_0 {
                    on_show();
                } else if wait == WAIT_OBJECT_0 + 1 {
                    on_exit();
                    break;
                } else {
                    break;
                }
            }
        });
        self.listener_thread = Some(handle);
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        unsafe {
            if !self.stop_event.is_null() {
                let _ = SetEvent(self.stop_event);
            }
        }
        if let Some(h) = self.listener_thread.take() {
            let _ = h.join();
        }
        unsafe {
            if !self.stop_event.is_null() {
                let _ = CloseHandle(self.stop_event);
            }
            if !self.exit_event.is_null() {
                let _ = CloseHandle(self.exit_event);
            }
            if !self.show_event.is_null() {
                let _ = CloseHandle(self.show_event);
            }
            if !self.mutex_handle.is_null() {
                let _ = ReleaseMutex(self.mutex_handle);
                let _ = CloseHandle(self.mutex_handle);
            }
        }
    }
}
