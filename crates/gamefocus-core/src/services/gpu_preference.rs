use std::path::PathBuf;

use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;

use crate::native::win32::{reg_delete_value, reg_read_string, reg_write_string};

const DEFAULT_GPU_REG_PATH: &str = r"SOFTWARE\Microsoft\DirectX\UserGpuPreferences";

#[derive(Debug, Clone)]
pub struct GpuPreferenceService {
    registry_key_path: String,
}

impl Default for GpuPreferenceService {
    fn default() -> Self {
        Self::new(None)
    }
}

impl GpuPreferenceService {
    pub fn new(registry_key_path: Option<String>) -> Self {
        Self {
            registry_key_path: registry_key_path
                .unwrap_or_else(|| DEFAULT_GPU_REG_PATH.to_string()),
        }
    }

    pub fn is_high_performance_enabled(&self, executable_path: Option<&str>) -> bool {
        let Some(full_path) = normalize_full_path(executable_path) else {
            return false;
        };
        let Some(val) = reg_read_string(HKEY_CURRENT_USER, &self.registry_key_path, &full_path)
        else {
            return false;
        };
        val.to_lowercase().contains("gpupreference=2")
    }

    pub fn set_high_performance(&self, executable_path: Option<&str>, enabled: bool) -> bool {
        let Some(full_path) = normalize_full_path(executable_path) else {
            return false;
        };
        if enabled {
            reg_write_string(
                HKEY_CURRENT_USER,
                &self.registry_key_path,
                &full_path,
                "GpuPreference=2;",
            )
        } else {
            reg_delete_value(HKEY_CURRENT_USER, &self.registry_key_path, &full_path)
        }
    }
}

fn normalize_full_path(path: Option<&str>) -> Option<String> {
    let raw = path?.trim();
    if raw.is_empty() {
        return None;
    }
    let abs = if PathBuf::from(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        std::env::current_dir().ok()?.join(raw)
    };
    Some(abs.to_string_lossy().replace('/', "\\"))
}
