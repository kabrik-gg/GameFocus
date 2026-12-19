use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use gamefocus_core::native::win32::{
    create_user_session_event, has_other_running_process_named, ScopedHandle,
};
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0,
};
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
    mutex_handle: ScopedHandle,
    show_event: ScopedHandle,
    exit_event: ScopedHandle,
    stop_event: ScopedHandle,
    stop_flag: Arc<AtomicBool>,
    listener_thread: Option<JoinHandle<()>>,
}

unsafe impl Send for SingleInstanceGuard {}
unsafe impl Sync for SingleInstanceGuard {}

impl SingleInstanceGuard {
    pub fn signal_exit_existing() -> bool {
        Self::signal_existing(EXIT_EVENT_NAME)
    }

    fn signal_existing(name: &str) -> bool {
        let name = to_wide_null(name);
        let event = ScopedHandle(unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) });
        event.is_valid() && unsafe { SetEvent(event.0) != 0 }
    }

    pub fn acquire_or_signal_existing() -> Option<Self> {
        let mutex_w = to_wide_null(MUTEX_NAME);
        let mut mutex_handle =
            ScopedHandle(unsafe { CreateMutexW(std::ptr::null(), 1, mutex_w.as_ptr()) });
        let last_err = unsafe { GetLastError() };
        let already_exists = last_err == ERROR_ALREADY_EXISTS;
        if !mutex_handle.is_valid() {
            if last_err == ERROR_ACCESS_DENIED {
                Self::signal_existing(SHOW_EVENT_NAME);
            }
            return None;
        }
        if already_exists {
            if has_other_running_process_named("GameFocus.exe", unsafe { GetCurrentProcessId() }) {
                Self::signal_existing(SHOW_EVENT_NAME);
                return None;
            }
            mutex_handle = ScopedHandle(std::ptr::null_mut());
        }

        let show_event = create_user_session_event(SHOW_EVENT_NAME)?;
        let exit_event = create_user_session_event(EXIT_EVENT_NAME)?;
        let stop_event =
            ScopedHandle(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) });
        if !stop_event.is_valid() {
            return None;
        }

        Some(Self {
            mutex_handle,
            show_event,
            exit_event,
            stop_event,
            stop_flag: Arc::new(AtomicBool::new(false)),
            listener_thread: None,
        })
    }

    pub fn start_listeners<FShow, FExit>(&mut self, on_show: FShow, on_exit: FExit)
    where
        FShow: Fn() + Send + 'static,
        FExit: Fn() + Send + 'static,
    {
        if self.listener_thread.is_some() {
            return;
        }
        let show_raw = self.show_event.0 as usize;
        let exit_raw = self.exit_event.0 as usize;
        let stop_raw = self.stop_event.0 as usize;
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

    /// Stops listener threads while keeping the single-instance mutex held until process exit.
    pub fn stop_listeners(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        unsafe {
            let _ = SetEvent(self.stop_event.0);
        }
        if let Some(h) = self.listener_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.stop_listeners();
        if self.mutex_handle.is_valid() {
            unsafe {
                let _ = ReleaseMutex(self.mutex_handle.0);
            }
        }
    }
}
