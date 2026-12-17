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
        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                return names.to_vec();
            }
            let _scm_guard = ScHandleGuard(scm);
            names.iter().filter(|name| !Self::restore_service(scm, name)).cloned().collect()
        }
    }

    unsafe fn restore_service(scm: SC_HANDLE, name: &str) -> bool {
        let name_w = to_wide_null(name);
        let svc = OpenServiceW(scm, name_w.as_ptr(), SERVICE_QUERY_STATUS | SERVICE_START);
        if svc.is_null() {
            return false;
        }
        let _guard = ScHandleGuard(svc);
        let mut status: SERVICE_STATUS = std::mem::zeroed();
        let mut requested = false;
        for attempt in 0..=34 {
            if QueryServiceStatus(svc, &mut status) == 0 {
                return false;
            }
            match status.dwCurrentState {
                SERVICE_RUNNING => return true,
                SERVICE_STOPPED if !requested => {
                    requested = true;
                    if StartServiceW(svc, 0, std::ptr::null()) == 0 {
                        return false;
                    }
                }
                SERVICE_START_PENDING | SERVICE_STOP_PENDING => {}
                _ => return false,
            }
            if attempt < 34 {
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
        }
        false
    }
}
