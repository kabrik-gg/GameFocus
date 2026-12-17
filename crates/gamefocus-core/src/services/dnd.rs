use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;

use crate::native::win32::{reg_read_dword, reg_write_dword};

const PUSH_NOTIFICATIONS_KEY_PATH: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\PushNotifications";
const TOAST_ENABLED_VALUE_NAME: &str = "ToastEnabled";

#[derive(Debug, Default, Clone, Copy)]
pub struct DoNotDisturbService;

impl DoNotDisturbService {
    pub fn enable_do_not_disturb(&self) -> Option<u32> {
        let original = reg_read_dword(
            HKEY_CURRENT_USER,
            PUSH_NOTIFICATIONS_KEY_PATH,
            TOAST_ENABLED_VALUE_NAME,
        )
        .unwrap_or(1);

        if reg_write_dword(
            HKEY_CURRENT_USER,
            PUSH_NOTIFICATIONS_KEY_PATH,
            TOAST_ENABLED_VALUE_NAME,
            0,
        ) {
            Some(original)
        } else {
            None
        }
    }

    pub fn restore(&self, original_value: Option<u32>) -> bool {
        original_value.is_none_or(|value| {
            reg_write_dword(
                HKEY_CURRENT_USER,
                PUSH_NOTIFICATIONS_KEY_PATH,
                TOAST_ENABLED_VALUE_NAME,
                value,
            )
        })
    }
}
