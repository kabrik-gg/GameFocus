use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::models::{
    AppConfig, AppRule, GameProfileMode, GameProfileOverride, ProfilesBundle, ThrottleAction,
};
use crate::native::win32::{atomic_write_file, dpapi_protect_string, dpapi_unprotect_string};

#[derive(Debug, Clone)]
pub struct ConfigService {
    pub config_directory: PathBuf,
    pub config_file_path: PathBuf,
    sync: Arc<Mutex<()>>,
}

const MAX_IMPORT_JSON_BYTES: u64 = 2 * 1024 * 1024;

fn read_bounded_json_file(file_path: &Path) -> Result<String, String> {
    let meta = fs::metadata(file_path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_IMPORT_JSON_BYTES {
        return Err("Файл слишком большой (максимум 2 МБ).".to_string());
    }
    fs::read_to_string(file_path).map_err(|e| e.to_string())
}

impl ConfigService {
    pub fn new(config_directory: Option<PathBuf>) -> Self {
        let dir = config_directory.unwrap_or_else(default_app_data_dir);
        let file = dir.join("config.json");
        Self {
            config_directory: dir,
            config_file_path: file,
            sync: Arc::new(Mutex::new(())),
        }
    }

    pub fn load(&self) -> AppConfig {
        self.load_with_protection(dpapi_protect_string)
    }

    fn load_with_protection(
        &self,
        protect: impl FnOnce(&str) -> Option<String>,
    ) -> AppConfig {
        let _guard = self.sync.lock().unwrap_or_else(|e| e.into_inner());
        let json = match fs::read_to_string(&self.config_file_path) {
            Ok(json) => json,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let default = AppConfig::create_default();
                let _ = self.write_protected(&default, protect);
                return default;
            }
            Err(_) => return AppConfig::create_default(),
        };

        let Ok(mut loaded) = serde_json::from_str::<AppConfig>(&json) else {
            return AppConfig::create_default();
        };
        if loaded.torrent_password.starts_with("dpapi:") {
            loaded.torrent_password = dpapi_unprotect_string(&loaded.torrent_password).unwrap_or_default();
        } else if !loaded.torrent_password.is_empty() {
            // Patch only the legacy password so settings from newer versions survive migration.
            if let Some(encrypted) = protect(&loaded.torrent_password) {
                if let Ok(serde_json::Value::Object(mut fields)) = serde_json::from_str(&json) {
                    fields.insert("TorrentPassword".into(), serde_json::Value::String(encrypted));
                    if let Ok(protected) = serde_json::to_string_pretty(&fields) {
                        let _ = atomic_write_file(&self.config_file_path, protected.as_bytes());
                    }
                }
            }
        }
        Self::normalize(&mut loaded);
        loaded
    }

    pub fn save(&self, config: &AppConfig) -> Result<(), String> {
        self.save_with_protection(config, dpapi_protect_string)
    }

    fn save_with_protection(
        &self,
        config: &AppConfig,
        protect: impl FnOnce(&str) -> Option<String>,
    ) -> Result<(), String> {
        let _guard = self.sync.lock().unwrap_or_else(|e| e.into_inner());
        self.write_protected(config, protect)
    }

    fn write_protected(
        &self,
        config: &AppConfig,
        protect: impl FnOnce(&str) -> Option<String>,
    ) -> Result<(), String> {
        let mut normalized = config.clone();
        Self::normalize(&mut normalized);
        if !normalized.torrent_password.is_empty() {
            normalized.torrent_password = protect(&normalized.torrent_password)
                .ok_or_else(|| "Windows DPAPI не смогла зашифровать пароль торрент-клиента. Настройки не сохранены.".to_string())?;
        }
        let json = serde_json::to_string_pretty(&normalized).map_err(|e| e.to_string())?;
        atomic_write_file(&self.config_file_path, json.as_bytes())
    }

    pub fn export_to(&self, file_path: &Path, config: &AppConfig) -> Result<(), String> {
        let config = Self::portable_config(config);
        let json = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
        atomic_write_file(file_path, json.as_bytes())
    }

    pub fn import_from(&self, file_path: &Path) -> Result<AppConfig, String> {
        let loaded = Self::read_import(file_path)?;
        self.save(&loaded)?;
        Ok(loaded)
    }

    pub fn read_import(file_path: &Path) -> Result<AppConfig, String> {
        let json = read_bounded_json_file(file_path)?;
        let val: serde_json::Value = serde_json::from_str(&json)
            .map_err(|_| "Файл конфигурации пуст или повреждён.".to_string())?;
        let Some(obj) = val.as_object() else {
            return Err("Файл не является конфигурацией GameFocus.".to_string());
        };
        let has_known_key = [
            "DefaultAction",
            "MonitoringEnabled",
            "Rules",
            "PollIntervalMs",
            "ManualGames",
        ]
        .iter()
        .any(|k| obj.contains_key(*k));
        if !has_known_key {
            return Err("Файл не является конфигурацией GameFocus.".to_string());
        }
        let mut loaded: AppConfig = serde_json::from_value(val)
            .map_err(|_| "Файл конфигурации пуст или повреждён.".to_string())?;
        if loaded.torrent_password.starts_with("dpapi:") {
            loaded.torrent_password = dpapi_unprotect_string(&loaded.torrent_password).unwrap_or_default();
        }
        Self::normalize(&mut loaded);
        Ok(loaded)
    }

    pub fn export_profiles_to(&self, file_path: &Path, config: &AppConfig) -> Result<(), String> {
        let normalized = Self::portable_config(config);
        let bundle = ProfilesBundle {
            format_version: 1,
            rules: normalized.rules,
            game_profiles: normalized.game_profiles,
            game_profile_overrides: normalized.game_profile_overrides,
            per_game_rules: normalized.per_game_rules,
        };
        let json = serde_json::to_string_pretty(&bundle).map_err(|e| e.to_string())?;
        atomic_write_file(file_path, json.as_bytes())
    }

    fn portable_config(config: &AppConfig) -> AppConfig {
        let mut portable = config.clone();
        Self::normalize(&mut portable);
        portable.torrent_control_enabled = false;
        portable.torrent_web_ui_url = AppConfig::default().torrent_web_ui_url;
        portable.torrent_username.clear();
        portable.torrent_password.clear();

        // Game Bar uses absolute executable paths in its game IDs and profile keys.
        let portable_id = |id: &str| !id.contains(['/', '\\']);
        portable.manual_games.retain(|game| portable_id(&game.id));
        for game in &mut portable.manual_games {
            game.executable_names = game.executable_names.iter()
                .map(|name| AppRule::normalize_process_name(Some(name)))
                .filter(|name| !name.is_empty())
                .collect();
            if game.executable_names.is_empty() {
                let name = AppRule::normalize_process_name(game.executable_path.as_deref());
                if !name.is_empty() {
                    game.executable_names.push(name);
                }
            }
            game.install_directory = None;
            game.executable_path = None;
        }

        portable.enabled_discovered_game_ids.retain(|id| portable_id(id));
        portable.disabled_discovered_game_ids.retain(|id| portable_id(id));
        portable.game_profiles.retain(|id, _| portable_id(id));
        portable.game_profile_overrides.retain(|id, _| portable_id(id));
        portable.per_game_rules.retain(|id, _| portable_id(id));
        portable
    }

    pub fn import_profiles_from(
        &self,
        file_path: &Path,
        current: &AppConfig,
    ) -> Result<AppConfig, String> {
        let loaded = Self::read_profiles_import(file_path, current)?;
        self.save(&loaded)?;
        Ok(loaded)
    }

    pub fn read_profiles_import(file_path: &Path, current: &AppConfig) -> Result<AppConfig, String> {
        let json = read_bounded_json_file(file_path)?;
        let val: serde_json::Value = serde_json::from_str(&json)
            .map_err(|_| "Файл профилей пуст или имеет неверный формат.".to_string())?;
        let Some(obj) = val.as_object() else {
            return Err("Файл не является экспортом профилей GameFocus.".to_string());
        };
        if let Some(ver) = obj.get("FormatVersion") {
            if ver.as_u64() != Some(1) {
                return Err("Неподдерживаемая версия файла профилей.".to_string());
            }
        }
        let has_profile_key = [
            "FormatVersion",
            "Rules",
            "GameProfiles",
            "GameProfileOverrides",
            "PerGameRules",
        ]
        .iter()
        .any(|k| obj.contains_key(*k));
        if !has_profile_key {
            return Err("Файл не является экспортом профилей GameFocus.".to_string());
        }
        let bundle: ProfilesBundle = serde_json::from_value(val)
            .map_err(|_| "Файл профилей пуст или имеет неверный формат.".to_string())?;
        let mut updated = current.clone();
        updated.rules = bundle.rules;
        updated.game_profiles = bundle.game_profiles;
        updated.game_profile_overrides = bundle.game_profile_overrides;
        updated.per_game_rules = bundle.per_game_rules;
        Self::normalize(&mut updated);
        Ok(updated)
    }

    pub fn apply_patch(
        current: &AppConfig,
        patch: serde_json::Map<String, serde_json::Value>,
    ) -> Result<AppConfig, String> {
        let mut fields = serde_json::to_value(current).map_err(|e| e.to_string())?;
        for (name, value) in patch {
            let field = fields.get_mut(&name)
                .ok_or_else(|| format!("Неизвестный параметр конфигурации {name}"))?;
            *field = value;
        }
        serde_json::from_value(fields).map_err(|e| e.to_string())
    }

    pub fn normalize(config: &mut AppConfig) {
        config.poll_interval_ms = config.poll_interval_ms.clamp(500, 30000);
        config.restore_delay_seconds = config.restore_delay_seconds.clamp(0, 120);
        config.smart_trim_memory_threshold_percent =
            config.smart_trim_memory_threshold_percent.clamp(0, 98);
        config.pro_balance_cpu_threshold_percent =
            config.pro_balance_cpu_threshold_percent.clamp(5, 80);
        config.pro_balance_trigger_seconds = config.pro_balance_trigger_seconds.clamp(1, 30);
        config.standby_purge_threshold_mb = config.standby_purge_threshold_mb.clamp(256, 32768);
        config.network_throttle_limit_kbps = config.network_throttle_limit_kbps.clamp(64, 100000);
        config.ping_spike_threshold_kbps = config.ping_spike_threshold_kbps.clamp(128, 51200);
        config.ping_spike_trigger_seconds = config.ping_spike_trigger_seconds.clamp(1, 15);
        config.stutter_blame_auto_threshold = config.stutter_blame_auto_threshold.clamp(2, 10);
        config.vram_freeze_threshold_mb = config.vram_freeze_threshold_mb.clamp(50, 4096);
        if config.stutter_blame_auto_action == ThrottleAction::Ignore {
            config.stutter_blame_auto_action = ThrottleAction::Idle;
        }
        if config.battery_default_action == ThrottleAction::Suspend {
            config.battery_default_action = ThrottleAction::EcoQoSOnly;
        }

        if config.global_hotkey_preset.trim().is_empty() {
            config.global_hotkey_preset = "Ctrl+Alt+G".to_string();
        }
        if config.torrent_client_type.trim().is_empty() {
            config.torrent_client_type = "qBittorrent".to_string();
        }
        if config.torrent_web_ui_url.trim().is_empty() {
            config.torrent_web_ui_url = "http://127.0.0.1:8080".to_string();
        }
        if config.torrent_action_mode.trim().is_empty() {
            config.torrent_action_mode = "AltSpeed".to_string();
        }

        config.rules = dedupe_rules(&config.rules);

        let mut norm_per_game: HashMap<String, Vec<AppRule>> = HashMap::new();
        for (k, v) in &config.per_game_rules {
            let trimmed_key = k.trim();
            if trimmed_key.is_empty() {
                continue;
            }
            let deduped = dedupe_rules(v);
            if !deduped.is_empty() {
                norm_per_game.insert(trimmed_key.to_string(), deduped);
            }
        }
        config.per_game_rules = norm_per_game;

        // Deduplicate case-insensitive string sets gently while preserving IDs.
        config.enabled_discovered_game_ids = dedupe_ci_set(&config.enabled_discovered_game_ids);
        let enabled_ci: HashSet<String> = config
            .enabled_discovered_game_ids
            .iter()
            .map(|s| s.to_lowercase())
            .collect();
        config.disabled_discovered_game_ids = dedupe_ci_set(&config.disabled_discovered_game_ids)
            .into_iter()
            .filter(|id| !enabled_ci.contains(&id.to_lowercase()))
            .collect();
        config.dismissed_suggested_games = config
            .dismissed_suggested_games
            .iter()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        let mut clean_profiles: HashMap<String, GameProfileMode> = HashMap::new();
        for (k, v) in &config.game_profiles {
            let trimmed = k.trim();
            if !trimmed.is_empty() && *v != GameProfileMode::Default {
                clean_profiles.insert(trimmed.to_string(), *v);
            }
        }

        let mut clean_overrides: HashMap<String, GameProfileOverride> = HashMap::new();
        for (k, ov) in &config.game_profile_overrides {
            let trimmed = k.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut normalized_ov = ov.clone();
            normalized_ov.power_plan_guid = normalized_ov
                .power_plan_guid
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            normalized_ov.network_throttle_limit_kbps = normalized_ov
                .network_throttle_limit_kbps
                .map(|v| v.clamp(64, 100000));
            if normalized_ov.is_empty() {
                continue;
            }
            if normalized_ov.mode == GameProfileMode::Default {
                clean_profiles.remove(trimmed);
            } else {
                clean_profiles.insert(trimmed.to_string(), normalized_ov.mode);
            }
            clean_overrides.insert(trimmed.to_string(), normalized_ov);
        }

        config.game_profiles = clean_profiles;
        config.game_profile_overrides = clean_overrides;
    }
}

fn dedupe_ci_set(input: &HashSet<String>) -> HashSet<String> {
    let mut seen = HashSet::new();
    let mut out = HashSet::new();
    for item in input {
        let lower = item.trim().to_lowercase();
        if !lower.is_empty() && seen.insert(lower) {
            out.insert(item.trim().to_string());
        }
    }
    out
}

fn dedupe_rules(rules: &[AppRule]) -> Vec<AppRule> {
    let mut deduped = Vec::new();
    let mut seen = HashSet::new();
    for r in rules {
        let norm = AppRule::normalize_process_name(Some(&r.process_name));
        if norm.is_empty() || !seen.insert(norm.clone()) {
            continue;
        }
        deduped.push(AppRule {
            process_name: norm,
            action: r.action,
            note: r.note.trim().to_string(),
        });
    }
    deduped
}

pub fn default_app_data_dir() -> PathBuf {
    let appdata = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    appdata.join("GameFocus")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_patch_preserves_unrelated_changes() {
        let mut current = AppConfig::create_default();
        current.monitoring_enabled = false;
        current.torrent_password = "existing".to_string();
        let patch = serde_json::json!({ "PollIntervalMs": 1900 });
        let result = ConfigService::apply_patch(&current, patch.as_object().unwrap().clone()).unwrap();
        assert_eq!(result.poll_interval_ms, 1900);
        assert!(!result.monitoring_enabled);
        assert_eq!(result.torrent_password, "existing");
    }

    #[test]
    fn legacy_password_is_migrated_without_dropping_unknown_fields() {
        let dir = std::env::temp_dir().join(format!("gamefocus-legacy-dpapi-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let service = ConfigService::new(Some(dir.clone()));
        let legacy = serde_json::json!({
            "TorrentPassword": "EXAMPLE_LEGACY_PASSWORD",
            "PollIntervalMs": 1900,
            "FutureOption": { "Enabled": true },
        });
        let initial = serde_json::to_vec(&legacy).unwrap();
        fs::write(&service.config_file_path, &initial).unwrap();

        let read = service.load_with_protection(|_| None);
        assert_eq!(read.torrent_password, "EXAMPLE_LEGACY_PASSWORD");
        assert_eq!(fs::read(&service.config_file_path).unwrap(), initial);

        let read = service.load();
        assert_eq!(read.torrent_password, "EXAMPLE_LEGACY_PASSWORD");
        assert_eq!(read.poll_interval_ms, 1900);
        let migrated: serde_json::Value = serde_json::from_slice(
            &fs::read(&service.config_file_path).unwrap(),
        ).unwrap();
        assert!(migrated["TorrentPassword"].as_str().unwrap().starts_with("dpapi:"));
        assert_eq!(migrated["FutureOption"], legacy["FutureOption"]);
        assert_eq!(service.load().torrent_password, "EXAMPLE_LEGACY_PASSWORD");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_dpapi_encryption_keeps_previous_config() {
        let dir = std::env::temp_dir().join(format!("gamefocus-dpapi-{}", std::process::id()));
        let service = ConfigService::new(Some(dir.clone()));
        let mut config = AppConfig::create_default();
        config.torrent_password = "previous".to_string();
        service.save(&config).unwrap();
        let original_file = fs::read(&service.config_file_path).unwrap();

        // Even a plaintext password that resembles the on-disk format goes through DPAPI.
        config.torrent_password = "dpapi:new".to_string();
        let result = service.save_with_protection(&config, |_| None);
        assert!(result.unwrap_err().contains("DPAPI"));
        assert_eq!(fs::read(&service.config_file_path).unwrap(), original_file);
        assert_eq!(service.load().torrent_password, "previous");
        let _ = fs::remove_dir_all(dir);
    }
}
