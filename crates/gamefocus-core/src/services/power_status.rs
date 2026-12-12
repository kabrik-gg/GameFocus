use serde::Serialize;
use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PowerStatusInfo {
    pub is_on_battery: bool,
    pub battery_percent: Option<u8>,
    pub has_battery: bool,
    pub is_battery_saver: bool,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PowerStatusService;

impl PowerStatusService {
    pub fn get_power_status(&self) -> PowerStatusInfo {
        unsafe {
            let mut status: SYSTEM_POWER_STATUS = std::mem::zeroed();
            if GetSystemPowerStatus(&mut status) != 0 {
                let has_battery = status.BatteryFlag != 128 && status.BatteryFlag != 255;
                let battery_percent = if has_battery && status.BatteryLifePercent <= 100 {
                    Some(status.BatteryLifePercent)
                } else {
                    None
                };
                let is_on_battery = status.ACLineStatus == 0 && status.BatteryFlag != 128;
                let is_battery_saver = (status.SystemStatusFlag & 1) != 0;
                return PowerStatusInfo {
                    is_on_battery,
                    battery_percent,
                    has_battery,
                    is_battery_saver,
                };
            }
        }
        PowerStatusInfo::default()
    }

    pub fn is_on_battery(&self) -> bool {
        self.get_power_status().is_on_battery
    }
}
