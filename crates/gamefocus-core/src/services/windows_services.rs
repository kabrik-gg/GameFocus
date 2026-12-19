use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
    StartServiceW, SC_HANDLE, SC_MANAGER_CONNECT, SERVICE_CONTROL_STOP, SERVICE_QUERY_STATUS,
    SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STOP, SERVICE_STOPPED,
    SERVICE_STOP_PENDING,
};

use crate::native::win32::to_wide_null;
use crate::services::startup::StartupService;

const UPDATE_SERVICE_NAMES: &[&str] = &["wuauserv", "DoSvc", "BITS"];

struct ScHandleGuard(SC_HANDLE);
impl Drop for ScHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsServicesControlService;

impl WindowsServicesControlService {
    pub fn pause_update_services(&self) -> Vec<String> {
        self.pause_services_by_names(UPDATE_SERVICE_NAMES)
    }

    pub fn pause_search_indexer(&self) -> Vec<String> {
        self.pause_services_by_names(&["WSearch"])
    }

    pub fn pause_services_by_names(&self, service_names: &[&str]) -> Vec<String> {
        if !StartupService::is_current_process_elevated() {
            return Vec::new();
        }

        let mut stopped = Vec::new();
        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                return stopped;
            }
            let _scm_guard = ScHandleGuard(scm);

            for &name in service_names {
                let name_w = to_wide_null(name);
                let svc = OpenServiceW(scm, name_w.as_ptr(), SERVICE_QUERY_STATUS | SERVICE_STOP);
                if svc.is_null() {
                    continue;
                }
                let _svc_guard = ScHandleGuard(svc);

                let mut status: SERVICE_STATUS = std::mem::zeroed();
                if QueryServiceStatus(svc, &mut status) != 0
                    && status.dwCurrentState == SERVICE_RUNNING
                {
                    let mut stop_status: SERVICE_STATUS = std::mem::zeroed();
                    if ControlService(svc, SERVICE_CONTROL_STOP, &mut stop_status) != 0 {
                        stopped.push(name.to_string());
                    }
                }
            }
        }

        stopped
    }

    /// Returns only the services whose start has not been confirmed.
    pub fn restore_services(&self, names: &[String]) -> Vec<String> {
        if names.is_empty() || !StartupService::is_current_process_elevated() {
            return names.to_vec();
        }
        const ERROR_SERVICE_ALREADY_RUNNING: u32 = 1056;
        const ERROR_SERVICE_DISABLED: u32 = 1058;
        const ERROR_SERVICE_DOES_NOT_EXIST: u32 = 1060;
        const ERROR_SERVICE_MARKED_FOR_DELETE: u32 = 1072;

        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                return names.to_vec();
            }
            let _scm_guard = ScHandleGuard(scm);

            let mut pending: Vec<(String, ScHandleGuard, bool)> = Vec::new();
            let mut failed: Vec<String> = Vec::new();

            for name in names {
                let name_w = to_wide_null(name);
                let svc = OpenServiceW(scm, name_w.as_ptr(), SERVICE_QUERY_STATUS | SERVICE_START);
                if svc.is_null() {
                    let err = windows_sys::Win32::Foundation::GetLastError();
                    if matches!(err, ERROR_SERVICE_DOES_NOT_EXIST | ERROR_SERVICE_MARKED_FOR_DELETE)
                    {
                        continue;
                    }
                    failed.push(name.clone());
                    continue;
                }
                let guard = ScHandleGuard(svc);
                let mut status: SERVICE_STATUS = std::mem::zeroed();
                if QueryServiceStatus(guard.0, &mut status) == 0 {
                    failed.push(name.clone());
                    continue;
                }
                match status.dwCurrentState {
                    SERVICE_RUNNING => continue,
                    SERVICE_STOPPED => {
                        if StartServiceW(guard.0, 0, std::ptr::null()) == 0 {
                            let err = windows_sys::Win32::Foundation::GetLastError();
                            if matches!(
                                err,
                                ERROR_SERVICE_ALREADY_RUNNING
                                    | ERROR_SERVICE_DISABLED
                                    | ERROR_SERVICE_DOES_NOT_EXIST
                                    | ERROR_SERVICE_MARKED_FOR_DELETE
                            ) {
                                continue;
                            }
                            failed.push(name.clone());
                            continue;
                        }
                        pending.push((name.clone(), guard, true));
                    }
                    SERVICE_START_PENDING | SERVICE_STOP_PENDING => {
                        pending.push((name.clone(), guard, false));
                    }
                    _ => failed.push(name.clone()),
                }
            }

            // Poll all pending services together (~2.4s max instead of 20.4s sequential wait).
            for attempt in 0..=16 {
                if pending.is_empty() {
                    break;
                }
                let mut still_pending = Vec::new();
                for (name, guard, start_requested) in pending {
                    let mut status: SERVICE_STATUS = std::mem::zeroed();
                    if QueryServiceStatus(guard.0, &mut status) == 0 {
                        failed.push(name);
                        continue;
                    }
                    match status.dwCurrentState {
                        SERVICE_RUNNING => {}
                        SERVICE_STOPPED if start_requested && attempt >= 4 => {
                            // Trigger-start services (e.g. wuauserv/BITS/DoSvc) may exit cleanly after running.
                        }
                        SERVICE_STOPPED if !start_requested => {
                            if StartServiceW(guard.0, 0, std::ptr::null()) == 0 {
                                let err = windows_sys::Win32::Foundation::GetLastError();
                                if !matches!(
                                    err,
                                    ERROR_SERVICE_ALREADY_RUNNING
                                        | ERROR_SERVICE_DISABLED
                                        | ERROR_SERVICE_DOES_NOT_EXIST
                                        | ERROR_SERVICE_MARKED_FOR_DELETE
                                ) {
                                    failed.push(name);
                                }
                            } else {
                                still_pending.push((name, guard, true));
                            }
                        }
                        SERVICE_STOPPED | SERVICE_START_PENDING | SERVICE_STOP_PENDING => {
                            still_pending.push((name, guard, start_requested));
                        }
                        _ => failed.push(name),
                    }
                }
                pending = still_pending;
                if !pending.is_empty() && attempt < 16 {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
            }

            for (name, _, _) in pending {
                failed.push(name);
            }
            failed
        }
    }
}
