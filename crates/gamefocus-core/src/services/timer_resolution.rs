use crate::native::win32::{
    nt_query_timer_resolution, nt_set_timer_resolution, set_power_throttling_state,
    ProcessPowerThrottlingState, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION: u32 = 0x0000_0004;

#[derive(Debug, Default)]
pub struct TimerResolutionService {
    applied_resolution: Option<u32>,
}

impl TimerResolutionService {
    pub fn is_active(&self) -> bool {
        self.applied_resolution.is_some()
    }

    pub fn enable_high_resolution(&mut self) -> bool {
        if self.applied_resolution.is_some() {
            return true;
        }

        unsafe {
            // Opt out of Windows 11 22H2+ ignoring timer resolution requests from background apps.
            let opt_out = ProcessPowerThrottlingState {
                version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                control_mask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
                state_mask: 0,
            };
            let _ = set_power_throttling_state(GetCurrentProcess(), &opt_out);

            let Some((_, max_res, _)) = nt_query_timer_resolution() else {
                return false;
            };
            let desired = 5000u32.max(max_res);
            if nt_set_timer_resolution(desired, true).is_some() {
                self.applied_resolution = Some(desired);
                return true;
            }
        }
        false
    }

    pub fn restore(&mut self) -> bool {
        let Some(resolution) = self.applied_resolution else {
            return true;
        };
        if unsafe { nt_set_timer_resolution(resolution, false).is_some() } {
            self.applied_resolution = None;
            true
        } else {
            false
        }
    }

}

impl Drop for TimerResolutionService {
    fn drop(&mut self) {
        self.restore();
    }
}
