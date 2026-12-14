use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
    StartServiceW, SC_HANDLE, SC_MANAGER_CONNECT, SERVICE_CONTROL_STOP, SERVICE_QUERY_STATUS,
    SERVICE_RUNNING, SERVICE_START, SERVICE_STATUS, SERVICE_STOP, SERVICE_STOPPED,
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

    pub fn restore_services(&self, names: &[String]) {
        if names.is_empty() || !StartupService::is_current_process_elevated() {
            return;
        }

        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                return;
            }
            let _scm_guard = ScHandleGuard(scm);

            for name in names {
                let name_w = to_wide_null(name);
                let svc = OpenServiceW(scm, name_w.as_ptr(), SERVICE_QUERY_STATUS | SERVICE_START);
                if svc.is_null() {
                    continue;
                }
                let _svc_guard = ScHandleGuard(svc);

                let mut status: SERVICE_STATUS = std::mem::zeroed();
                if QueryServiceStatus(svc, &mut status) != 0 {
                    let mut attempts = 0u32;
                    while status.dwCurrentState == SERVICE_STOP_PENDING && attempts < 34 {
                        std::thread::sleep(std::time::Duration::from_millis(150));
                        attempts += 1;
                        if QueryServiceStatus(svc, &mut status) == 0 {
                            break;
                        }
                    }
                    if status.dwCurrentState == SERVICE_STOPPED {
                        let _ = StartServiceW(svc, 0, std::ptr::null());
                    }
                }
            }
        }
    }
}
