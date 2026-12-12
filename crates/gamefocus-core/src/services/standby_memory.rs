use windows_sys::Win32::Foundation::{GetLastError, ERROR_SUCCESS, HANDLE, LUID};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::native::win32::{
    nt_combine_physical_memory, nt_purge_low_priority_standby_list, nt_purge_standby_list,
    to_wide_null, ScopedHandle,
};
use crate::services::startup::StartupService;

const SE_PROFILE_SINGLE_PROCESS_NAME: &str = "SeProfileSingleProcessPrivilege";

#[derive(Debug, Default, Clone, Copy)]
pub struct StandbyMemoryService;

impl StandbyMemoryService {
    pub fn purge_standby_list(&self) -> bool {
        if !StartupService::is_current_process_elevated() {
            return false;
        }
        if !Self::enable_privilege(SE_PROFILE_SINGLE_PROCESS_NAME) {
            return false;
        }
        unsafe { nt_purge_standby_list() }
    }

    pub fn purge_low_priority_standby_list(&self) -> bool {
        if !StartupService::is_current_process_elevated() {
            return false;
        }
        if !Self::enable_privilege(SE_PROFILE_SINGLE_PROCESS_NAME) {
            return false;
        }
        unsafe { nt_purge_low_priority_standby_list() }
    }

    pub fn combine_physical_memory(&self) -> Option<usize> {
        if !StartupService::is_current_process_elevated() {
            return None;
        }
        if !Self::enable_privilege(SE_PROFILE_SINGLE_PROCESS_NAME) {
            return None;
        }
        unsafe { nt_combine_physical_memory() }
    }

    fn enable_privilege(name: &str) -> bool {
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut token,
            ) == 0
            {
                return false;
            }
            let _guard = ScopedHandle(token);

            let name_w = to_wide_null(name);
            let mut luid = LUID {
                LowPart: 0,
                HighPart: 0,
            };
            if LookupPrivilegeValueW(std::ptr::null(), name_w.as_ptr(), &mut luid) == 0 {
                return false;
            }

            let tp = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: SE_PRIVILEGE_ENABLED,
                }],
            };
            let ok = AdjustTokenPrivileges(
                token,
                0,
                &tp,
                std::mem::size_of::<TOKEN_PRIVILEGES>() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            ok != 0 && GetLastError() == ERROR_SUCCESS
        }
    }
}
