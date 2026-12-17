use crate::native::win32::{nt_query_timer_resolution, nt_set_timer_resolution};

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
