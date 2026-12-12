use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

#[derive(Debug, Default, Clone, Copy)]
pub struct PowerStatusService;

impl PowerStatusService {
    pub fn is_on_battery(&self) -> bool {
        unsafe {
            let mut status: SYSTEM_POWER_STATUS = std::mem::zeroed();
            if GetSystemPowerStatus(&mut status) != 0 {
                return status.ACLineStatus == 0 && status.BatteryFlag != 128;
            }
        }
        false
    }
}
