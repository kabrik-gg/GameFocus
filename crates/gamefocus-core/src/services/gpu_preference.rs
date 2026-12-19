use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;

use crate::native::win32::{reg_delete_value, reg_read_string, reg_write_string};

const DEFAULT_GPU_REG_PATH: &str = r"SOFTWARE\Microsoft\DirectX\UserGpuPreferences";

#[derive(Debug, Clone)]
pub struct GpuPreferenceService {
    registry_key_path: String,
    update_lock: Arc<Mutex<()>>,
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
            update_lock: Arc::new(Mutex::new(())),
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
        val.split(';').find_map(gpu_preference_field) == Some("2")
    }

    pub fn set_high_performance(&self, executable_path: Option<&str>, enabled: bool) -> bool {
        self.update_preference(executable_path, enabled, false)
    }

    /// Apply a persistent Windows default only when the executable has no GPU preference.
    pub fn prefer_high_performance_if_unset(&self, executable_path: &str) -> bool {
        self.update_preference(Some(executable_path), true, true)
    }

    fn update_preference(&self, executable_path: Option<&str>, enabled: bool, only_if_unset: bool) -> bool {
        let Some(full_path) = normalize_full_path(executable_path) else {
            return false;
        };
        let _guard = self.update_lock.lock().unwrap_or_else(|e| e.into_inner());
        let current = reg_read_string(HKEY_CURRENT_USER, &self.registry_key_path, &full_path)
            .unwrap_or_default();
        let pref_count = current
            .split(';')
            .filter(|field| gpu_preference_field(field).is_some())
            .count();
        let existing = current.split(';').find_map(gpu_preference_field);
        if only_if_unset && existing.is_some() {
            return false;
        }
        if (enabled && existing == Some("2") && pref_count == 1)
            || (!enabled && existing != Some("2") && pref_count <= 1)
        {
            return true;
        }

        let mut fields: Vec<_> = current.split(';')
            .filter(|field| !field.trim().is_empty() && gpu_preference_field(field).is_none())
            .collect();
        if enabled {
            fields.push("GpuPreference=2");
        }
        if fields.is_empty() {
            reg_delete_value(HKEY_CURRENT_USER, &self.registry_key_path, &full_path)
        } else {
            let updated = fields.join(";") + ";";
            reg_write_string(HKEY_CURRENT_USER, &self.registry_key_path, &full_path, &updated)
        }
    }
}

fn gpu_preference_field(field: &str) -> Option<&str> {
    let (key, value) = field.split_once('=')?;
    key.trim().eq_ignore_ascii_case("GpuPreference").then_some(value.trim())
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
