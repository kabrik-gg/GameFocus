use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::models::AppRule;
use crate::native::win32::winhttp_get_https;
use crate::services::config::default_app_data_dir;
use crate::services::protected::ProtectedProcesses;
use crate::services::rules::RulesEngine;

pub const DISCORD_DETECTABLE_HOST: &str = "discord.com";
pub const DISCORD_DETECTABLE_PATH: &str = "/api/v10/applications/detectable";
pub const DISCORD_CACHE_FILENAME: &str = "discord_games_cache.json";
pub const DISCORD_STALE_AFTER_DAYS: i64 = 7;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct DiscordGamesCacheFile {
    pub updated_at_utc: Option<DateTime<Utc>>,
    pub entries: Vec<DiscordCachedGame>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct DiscordCachedGame {
    pub id: String,
    pub name: String,
    pub win_exes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DiscordDatabaseStats {
    pub game_count: usize,
    pub exe_index_count: usize,
    pub updated_at_utc: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordMatchedGame {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
struct DiscordExeRule {
    app_id: String,
    game_name: String,
    path_suffix: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DiscordGameDatabase {
    updated_at_utc: Option<DateTime<Utc>>,
    game_count: usize,
    exe_index_count: usize,
    by_exe_name: HashMap<String, Vec<DiscordExeRule>>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawDiscordApp {
    id: String,
    name: String,
    executables: Option<Vec<RawDiscordExecutable>>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawDiscordExecutable {
    os: Option<String>,
    name: Option<String>,
    is_launcher: Option<bool>,
}

impl DiscordGameDatabase {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_cache(cache: DiscordGamesCacheFile) -> Self {
        let mut by_exe_name: HashMap<String, Vec<DiscordExeRule>> = HashMap::new();
        let mut exe_index_count = 0usize;
        let game_count = cache.entries.len();

        for entry in cache.entries {
            if entry.id.trim().is_empty() || entry.name.trim().is_empty() {
                continue;
            }
            for raw_exe in entry.win_exes {
                let norm_entry = raw_exe.replace('\\', "/").trim_matches('/').to_lowercase();
                if norm_entry.is_empty() {
                    continue;
                }
                let stem = AppRule::normalize_process_name(Some(&norm_entry));
                if stem.is_empty() {
                    continue;
                }
                let path_suffix = if norm_entry.contains('/') {
                    Some(norm_entry)
                } else {
                    None
                };
                exe_index_count += 1;
                by_exe_name.entry(stem).or_default().push(DiscordExeRule {
                    app_id: entry.id.clone(),
                    game_name: entry.name.clone(),
                    path_suffix,
                });
            }
        }

        // Prioritize rules with explicit subpath suffixes over bare exe names.
        for rules in by_exe_name.values_mut() {
            rules.sort_by(|a, b| {
                b.path_suffix
                    .is_some()
                    .cmp(&a.path_suffix.is_some())
                    .then_with(|| {
                        let al = a.path_suffix.as_deref().map_or(0, str::len);
                        let bl = b.path_suffix.as_deref().map_or(0, str::len);
                        bl.cmp(&al)
                    })
            });
        }

        Self {
            updated_at_utc: cache.updated_at_utc,
            game_count,
            exe_index_count,
            by_exe_name,
        }
    }

    pub fn game_count(&self) -> usize {
        self.game_count
    }

    pub fn updated_at_utc(&self) -> Option<DateTime<Utc>> {
        self.updated_at_utc
    }

    pub fn stats(&self) -> DiscordDatabaseStats {
        DiscordDatabaseStats {
            game_count: self.game_count,
            exe_index_count: self.exe_index_count,
            updated_at_utc: self.updated_at_utc,
        }
    }

    pub fn match_process(
        &self,
        process_name: &str,
        executable_path: Option<&str>,
    ) -> Option<DiscordMatchedGame> {
        let norm_name = AppRule::normalize_process_name(Some(process_name));
        if norm_name.is_empty() {
            return None;
        }

        if let Some(p_exe) = executable_path.filter(|s| !s.trim().is_empty()) {
            if let Ok(win_dir) = std::env::var("SystemRoot") {
                if !win_dir.trim().is_empty()
                    && RulesEngine::is_path_inside_directory(p_exe, &win_dir)
                {
                    return None;
                }
            }
        }

        let rules = self.by_exe_name.get(&norm_name)?;

        if let Some(p_exe) = executable_path.filter(|s| !s.trim().is_empty()) {
            let norm_full = p_exe.replace('\\', "/").trim().to_lowercase();
            for rule in rules {
                if let Some(ref suffix) = rule.path_suffix {
                    let needle = format!("/{}", suffix);
                    if norm_full.ends_with(&needle) || norm_full == *suffix {
                        return Some(DiscordMatchedGame {
                            id: rule.app_id.clone(),
                            name: rule.game_name.clone(),
                        });
                    }
                }
            }
        }

        for rule in rules {
            if rule.path_suffix.is_none() {
                return Some(DiscordMatchedGame {
                    id: rule.app_id.clone(),
                    name: rule.game_name.clone(),
                });
            }
        }

        None
    }
}

pub fn parse_raw_discord_json(json_bytes: &[u8]) -> Result<DiscordGamesCacheFile, String> {
    let raw_apps: Vec<RawDiscordApp> = serde_json::from_slice(json_bytes)
        .map_err(|e| format!("Ошибка разбора JSON Discord: {}", e))?;

    let mut entries = Vec::with_capacity(raw_apps.len());
    for app in raw_apps {
        let id = app.id.trim().to_string();
        let name = app.name.trim().to_string();
        if id.is_empty() || name.is_empty() {
            continue;
        }

        let Some(executables) = app.executables else {
            continue;
        };

        let mut win_exes = Vec::new();
        let mut seen = HashSet::new();

        for exe in executables {
            if exe.is_launcher == Some(true) {
                continue;
            }
            let Some(os) = exe.os.as_deref() else {
                continue;
            };
            if !os.eq_ignore_ascii_case("win32") {
                continue;
            }
            let Some(raw_name) = exe.name.as_deref() else {
                continue;
            };
            let norm_entry = raw_name
                .replace('\\', "/")
                .trim()
                .trim_start_matches('/')
                .to_lowercase();
            if norm_entry.is_empty() {
                continue;
            }

            let stem = AppRule::normalize_process_name(Some(&norm_entry));
            if stem.is_empty() {
                continue;
            }

            if !norm_entry.contains('/') {
                if ProtectedProcesses::is_hard_protected(&stem)
                    || ProtectedProcesses::is_utility_executable(&stem)
                    || !RulesEngine::is_eligible_fullscreen_game_candidate(
                        Some(&stem),
                        Some(r"C:\Games\dummy.exe"),
                    )
                    || is_discord_non_game_bare_exe(&stem)
                {
                    continue;
                }
            }

            if seen.insert(norm_entry.clone()) {
                win_exes.push(norm_entry);
            }
        }

        if !win_exes.is_empty() {
            entries.push(DiscordCachedGame { id, name, win_exes });
        }
    }

    Ok(DiscordGamesCacheFile {
        updated_at_utc: Some(Utc::now()),
        entries,
    })
}

fn is_discord_non_game_bare_exe(stem: &str) -> bool {
    matches!(
        stem,
        "java"
            | "javaw"
            | "python"
            | "pythonw"
            | "node"
            | "electron"
            | "cmd"
            | "powershell"
            | "pwsh"
            | "spotify"
            | "wallpaper32"
            | "wallpaper64"
            | "losslessscaling"
            | "soundpad"
            | "blender"
            | "aseprite"
            | "photoshop"
            | "premiere"
            | "afterfx"
            | "ableton"
            | "fl64"
            | "obs64"
            | "obs32"
            | "streamlabs"
            | "code"
            | "devenv"
            | "idea64"
            | "rider64"
            | "clion64"
            | "pycharm64"
            | "webstorm64"
            | "unity"
            | "unrealeditor"
            | "godot"
            | "virtualbox"
            | "vmware"
            | "steam"
            | "epicgameslauncher"
            | "riotclientservices"
            | "discord"
            | "discordptb"
            | "discordcanary"
    )
}

#[derive(Debug, Clone)]
pub struct DiscordGamesService {
    pub cache_file_path: PathBuf,
}

impl DiscordGamesService {
    pub fn new(cache_directory: Option<PathBuf>) -> Self {
        let dir = cache_directory.unwrap_or_else(default_app_data_dir);
        Self {
            cache_file_path: dir.join(DISCORD_CACHE_FILENAME),
        }
    }

    pub fn cache_directory(&self) -> Option<&Path> {
        self.cache_file_path.parent()
    }

    pub fn load_cached(&self) -> DiscordGameDatabase {
        if !self.cache_file_path.exists() {
            return DiscordGameDatabase::empty();
        }
        let Ok(json) = fs::read(&self.cache_file_path) else {
            return DiscordGameDatabase::empty();
        };
        let Ok(cache) = serde_json::from_slice::<DiscordGamesCacheFile>(&json) else {
            return DiscordGameDatabase::empty();
        };
        DiscordGameDatabase::from_cache(cache)
    }

    pub fn save_cache(&self, cache: &DiscordGamesCacheFile) -> Result<(), String> {
        if let Some(dir) = self.cache_directory() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let temp = self.cache_file_path.with_extension("json.tmp");
        let bytes = serde_json::to_vec(cache).map_err(|e| e.to_string())?;
        fs::write(&temp, bytes).map_err(|e| e.to_string())?;
        if self.cache_file_path.exists() {
            let _ = fs::remove_file(&self.cache_file_path);
        }
        fs::rename(&temp, &self.cache_file_path).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn is_cache_stale(&self, db: &DiscordGameDatabase) -> bool {
        if db.game_count() == 0 {
            return true;
        }
        let Some(updated) = db.updated_at_utc() else {
            return true;
        };
        Utc::now() - updated >= Duration::days(DISCORD_STALE_AFTER_DAYS)
    }

    pub fn refresh_from_network(&self) -> Result<DiscordGameDatabase, String> {
        let bytes = winhttp_get_https(
            DISCORD_DETECTABLE_HOST,
            DISCORD_DETECTABLE_PATH,
            "GameFocus/1.0",
            20_000,
            32 * 1024 * 1024,
        )?;
        let cache = parse_raw_discord_json(&bytes)?;
        self.save_cache(&cache)?;
        Ok(DiscordGameDatabase::from_cache(cache))
    }
}
