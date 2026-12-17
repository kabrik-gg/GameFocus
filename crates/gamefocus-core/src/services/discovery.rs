use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, WAIT_OBJECT_0};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_NOTIFY,
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::models::{AppRule, GameEntry, GameSource};
use crate::native::win32::{
    fixed_drive_letters, reg_enum_subkeys, reg_notify_change_key_value, reg_read_string,
    to_wide_null, ScopedHandle, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
};
use crate::services::protected::ProtectedProcesses;
use crate::services::rules::RulesEngine;

#[derive(Debug, Default, Clone, Copy)]
pub struct GameDiscoveryService;

impl GameDiscoveryService {
    pub fn discover_games(
        &self,
        disabled_ids: Option<&HashSet<String>>,
        enabled_ids: Option<&HashSet<String>>,
    ) -> Vec<GameEntry> {
        self.discover_games_with_options(disabled_ids, enabled_ids, true)
    }

    pub fn discover_games_with_options(
        &self,
        disabled_ids: Option<&HashSet<String>>,
        enabled_ids: Option<&HashSet<String>>,
        include_game_bar: bool,
    ) -> Vec<GameEntry> {
        let mut games: HashMap<String, GameEntry> = HashMap::new();

        for entry in Self::discover_steam_games(disabled_ids, enabled_ids) {
            games.entry(entry.id.to_lowercase()).or_insert(entry);
        }
        for entry in Self::discover_epic_games(disabled_ids) {
            games.entry(entry.id.to_lowercase()).or_insert(entry);
        }
        for entry in Self::discover_gog_games(disabled_ids) {
            games.entry(entry.id.to_lowercase()).or_insert(entry);
        }
        for entry in Self::discover_ubisoft_games(disabled_ids) {
            games.entry(entry.id.to_lowercase()).or_insert(entry);
        }
        for entry in Self::discover_riot_games(disabled_ids) {
            games.entry(entry.id.to_lowercase()).or_insert(entry);
        }
        for entry in Self::discover_uninstall_publisher_games(disabled_ids) {
            games.entry(entry.id.to_lowercase()).or_insert(entry);
        }
        for entry in Self::discover_xbox_games(disabled_ids) {
            games.entry(entry.id.to_lowercase()).or_insert(entry);
        }

        if include_game_bar {
            let existing: Vec<GameEntry> = games.values().cloned().collect();
            for entry in Self::discover_game_bar_games(disabled_ids, &existing) {
                games.entry(entry.id.to_lowercase()).or_insert(entry);
            }
        }

        let mut list: Vec<GameEntry> = games.into_values().collect();
        list.sort_by_key(|a| a.name.to_lowercase());
        list
    }

    pub fn parse_steam_library_folders_vdf(content: &str) -> Vec<String> {
        let mut results = Vec::new();
        let mut seen = HashSet::new();

        for (key, val) in parse_vdf_key_values(content) {
            if !key.eq_ignore_ascii_case("path") {
                continue;
            }
            let raw_path = val.replace(r"\\", r"\").trim().to_string();
            if !raw_path.is_empty() && seen.insert(raw_path.to_lowercase()) {
                results.push(raw_path);
            }
        }

        results
    }

    pub fn parse_steam_app_manifest_acf(
        content: &str,
        library_path: &str,
    ) -> Option<(String, String, String)> {
        let mut app_id: Option<String> = None;
        let mut name: Option<String> = None;
        let mut install_dir: Option<String> = None;

        for (key, val) in parse_vdf_key_values(content) {
            let cleaned = val.replace(r"\\", r"\").trim().to_string();
            if key.eq_ignore_ascii_case("appid") {
                app_id = Some(cleaned);
            } else if key.eq_ignore_ascii_case("name") {
                name = Some(cleaned);
            } else if key.eq_ignore_ascii_case("installdir") {
                install_dir = Some(cleaned);
            }
        }

        let app_id = app_id.filter(|s| !s.trim().is_empty())?;
        let name = name.filter(|s| !s.trim().is_empty())?;
        let install_dir = install_dir.filter(|s| !s.trim().is_empty())?;

        let full_dir = Path::new(library_path)
            .join("steamapps")
            .join("common")
            .join(install_dir);

        Some((app_id, name, full_dir.to_string_lossy().into_owned()))
    }

    pub fn parse_epic_manifest_json(json: &str) -> Option<GameEntry> {
        let root: serde_json::Value = serde_json::from_str(json).ok()?;
        if root
            .get("bIsIncompleteInstall")
            .and_then(|v| v.as_bool())
            == Some(true)
        {
            return None;
        }

        let display_name = root.get("DisplayName")?.as_str()?.trim();
        let install_location = root.get("InstallLocation")?.as_str()?.trim();
        if display_name.is_empty() || install_location.is_empty() {
            return None;
        }

        let launch_exe = root.get("LaunchExecutable").and_then(|v| v.as_str());
        let app_name = root.get("AppName").and_then(|v| v.as_str());

        let mut exe_names = Vec::new();
        let mut full_exe_path = None;
        if let Some(le) = launch_exe.filter(|s| !s.trim().is_empty()) {
            let norm = AppRule::normalize_process_name(Some(le));
            if !norm.is_empty() && !ProtectedProcesses::is_utility_executable(&norm) {
                exe_names.push(norm);
            }
            full_exe_path = Some(
                Path::new(install_location)
                    .join(le.replace('/', "\\"))
                    .to_string_lossy()
                    .into_owned(),
            );
        }

        let key = app_name.filter(|s| !s.trim().is_empty()).unwrap_or(display_name);
        Some(GameEntry {
            id: format!("epic:{}", key),
            name: display_name.to_string(),
            source: GameSource::Epic,
            install_directory: Some(Self::normalize_dir(install_location)),
            executable_names: exe_names,
            executable_path: full_exe_path,
            is_manual: false,
            is_enabled: true,
        })
    }

    pub fn is_riot_launcher_entry(
        subkey_name: &str,
        display_name: &str,
        install_location: &str,
    ) -> bool {
        let lower_disp = display_name.to_lowercase();
        let lower_key = subkey_name.to_lowercase();
        if lower_disp.contains("riot client") || lower_key.contains("riot_client") {
            return true;
        }
        if !install_location.trim().is_empty() {
            let norm = Self::normalize_dir(install_location).to_lowercase();
            if norm.ends_with(r"\riot client") || norm.ends_with("/riot client") {
                return true;
            }
        }
        false
    }

    fn discover_steam_games(
        disabled_ids: Option<&HashSet<String>>,
        enabled_ids: Option<&HashSet<String>>,
    ) -> Vec<GameEntry> {
        let steam_root = reg_read_string(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath")
            .or_else(|| {
                reg_read_string(
                    HKEY_LOCAL_MACHINE,
                    r"SOFTWARE\WOW6432Node\Valve\Steam",
                    "InstallPath",
                )
            })
            .or_else(|| reg_read_string(HKEY_LOCAL_MACHINE, r"SOFTWARE\Valve\Steam", "InstallPath"));

        let Some(steam_root) = steam_root.filter(|s| !s.trim().is_empty()) else {
            return Vec::new();
        };

        let steam_root = steam_root.replace('/', "\\");
        let mut seen_libs = HashSet::new();
        let mut library_roots = Vec::new();

        if Path::new(&steam_root).is_dir() && seen_libs.insert(steam_root.to_lowercase()) {
            library_roots.push(steam_root.clone());
        }

        let vdf_path = Path::new(&steam_root)
            .join("steamapps")
            .join("libraryfolders.vdf");
        if let Ok(vdf_content) = fs::read_to_string(vdf_path) {
            for lib in Self::parse_steam_library_folders_vdf(&vdf_content) {
                if Path::new(&lib).is_dir() && seen_libs.insert(lib.to_lowercase()) {
                    library_roots.push(lib);
                }
            }
        }

        let mut entries = Vec::new();
        for lib in library_roots {
            let steamapps = Path::new(&lib).join("steamapps");
            let Ok(read_dir) = fs::read_dir(&steamapps) else {
                continue;
            };
            for dir_entry in read_dir.flatten() {
                let path = dir_entry.path();
                let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !fname.starts_with("appmanifest_") || !fname.ends_with(".acf") {
                    continue;
                }
                let Ok(content) = fs::read_to_string(&path) else {
                    continue;
                };
                let Some((app_id, name, install_dir)) =
                    Self::parse_steam_app_manifest_acf(&content, &lib)
                else {
                    continue;
                };
                if !Path::new(&install_dir).is_dir() {
                    continue;
                }
                let id = format!("steam:{}", app_id);
                let default_disabled =
                    ProtectedProcesses::is_default_disabled_steam_app(&app_id, &name);
                let is_enabled = if set_contains_ci(disabled_ids, &id) {
                    false
                } else if set_contains_ci(enabled_ids, &id) {
                    true
                } else {
                    !default_disabled
                };
                let norm_dir = Self::normalize_dir(&install_dir);
                let exes = Self::scan_executables(&norm_dir, 3);
                entries.push(GameEntry {
                    id,
                    name,
                    source: GameSource::Steam,
                    install_directory: Some(norm_dir),
                    executable_names: exes,
                    executable_path: None,
                    is_manual: false,
                    is_enabled,
                });
            }
        }

        entries
    }

    fn discover_epic_games(disabled_ids: Option<&HashSet<String>>) -> Vec<GameEntry> {
        let program_data = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        let manifests_dir = program_data
            .join("Epic")
            .join("EpicGamesLauncher")
            .join("Data")
            .join("Manifests");
        let Ok(read_dir) = fs::read_dir(&manifests_dir) else {
            return Vec::new();
        };

        let mut entries = Vec::new();
        for dir_entry in read_dir.flatten() {
            let path = dir_entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("item") {
                continue;
            }
            let Ok(json) = fs::read_to_string(&path) else {
                continue;
            };
            let Some(mut entry) = Self::parse_epic_manifest_json(&json) else {
                continue;
            };
            let Some(ref dir) = entry.install_directory else {
                continue;
            };
            if !Path::new(dir).is_dir() {
                continue;
            }
            if entry.executable_names.is_empty() {
                entry.executable_names = Self::scan_executables(dir, 3);
            }
            if set_contains_ci(disabled_ids, &entry.id) {
                entry.is_enabled = false;
            }
            entries.push(entry);
        }

        entries
    }

    fn discover_gog_games(disabled_ids: Option<&HashSet<String>>) -> Vec<GameEntry> {
        let base_key = r"SOFTWARE\WOW6432Node\GOG.com\Games";
        let mut entries = Vec::new();
        for sub in reg_enum_subkeys(HKEY_LOCAL_MACHINE, base_key) {
            let game_key = format!(r"{}\{}", base_key, sub);
            let Some(name) = reg_read_string(HKEY_LOCAL_MACHINE, &game_key, "gameName") else {
                continue;
            };
            let Some(path) = reg_read_string(HKEY_LOCAL_MACHINE, &game_key, "path") else {
                continue;
            };
            if name.trim().is_empty() || path.trim().is_empty() || !Path::new(&path).is_dir() {
                continue;
            }
            let exe = reg_read_string(HKEY_LOCAL_MACHINE, &game_key, "exe");
            let id = format!("gog:{}", sub);
            let norm_dir = Self::normalize_dir(&path);
            let mut exe_names = Vec::new();
            let exe_norm = AppRule::normalize_process_name(exe.as_deref());
            if !exe_norm.is_empty() && !ProtectedProcesses::is_utility_executable(&exe_norm) {
                exe_names.push(exe_norm);
            } else {
                exe_names = Self::scan_executables(&norm_dir, 2);
            }

            entries.push(GameEntry {
                id: id.clone(),
                name: name.trim().to_string(),
                source: GameSource::GOG,
                install_directory: Some(norm_dir),
                executable_names: exe_names,
                executable_path: exe,
                is_manual: false,
                is_enabled: !set_contains_ci(disabled_ids, &id),
            });
        }
        entries
    }

    fn discover_ubisoft_games(disabled_ids: Option<&HashSet<String>>) -> Vec<GameEntry> {
        let base_key = r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs";
        let mut entries = Vec::new();
        for sub in reg_enum_subkeys(HKEY_LOCAL_MACHINE, base_key) {
            let game_key = format!(r"{}\{}", base_key, sub);
            let Some(install_dir) = reg_read_string(HKEY_LOCAL_MACHINE, &game_key, "InstallDir")
            else {
                continue;
            };
            if install_dir.trim().is_empty() || !Path::new(&install_dir).is_dir() {
                continue;
            }
            let norm_dir = Self::normalize_dir(&install_dir);
            let Some(dir_name) = Path::new(&norm_dir)
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let id = format!("ubisoft:{}", sub);
            entries.push(GameEntry {
                id: id.clone(),
                name: dir_name.to_string(),
                source: GameSource::Ubisoft,
                install_directory: Some(norm_dir.clone()),
                executable_names: Self::scan_executables(&norm_dir, 2),
                executable_path: None,
                is_manual: false,
                is_enabled: !set_contains_ci(disabled_ids, &id),
            });
        }
        entries
    }

    fn discover_riot_games(disabled_ids: Option<&HashSet<String>>) -> Vec<GameEntry> {
        let base_key = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
        let mut entries = Vec::new();
        for sub in reg_enum_subkeys(HKEY_CURRENT_USER, base_key) {
            if !sub.to_lowercase().starts_with("riot game ") {
                continue;
            }
            let app_key = format!(r"{}\{}", base_key, sub);
            let Some(display_name) =
                reg_read_string(HKEY_CURRENT_USER, &app_key, "DisplayName")
            else {
                continue;
            };
            let Some(install_loc) =
                reg_read_string(HKEY_CURRENT_USER, &app_key, "InstallLocation")
            else {
                continue;
            };
            if display_name.trim().is_empty()
                || install_loc.trim().is_empty()
                || !Path::new(&install_loc).is_dir()
            {
                continue;
            }
            if Self::is_riot_launcher_entry(&sub, &display_name, &install_loc) {
                continue;
            }
            let id = format!("riot:{}", sub);
            let norm_dir = Self::normalize_dir(&install_loc);
            entries.push(GameEntry {
                id: id.clone(),
                name: display_name.trim().to_string(),
                source: GameSource::Riot,
                install_directory: Some(norm_dir.clone()),
                executable_names: Self::scan_executables(&norm_dir, 3),
                executable_path: None,
                is_manual: false,
                is_enabled: !set_contains_ci(disabled_ids, &id),
            });
        }
        entries
    }

    pub fn parse_battlenet_uninstall_entry(
        subkey: &str,
        display_name: &str,
        publisher: &str,
        install_location: &str,
        uninstall_string: &str,
    ) -> Option<GameEntry> {
        let name = display_name.trim();
        let dir = install_location.trim();
        if name.is_empty() || dir.is_empty() {
            return None;
        }
        let pub_lower = publisher.to_lowercase();
        let uninst_lower = uninstall_string.to_lowercase();
        if !pub_lower.contains("blizzard") && !uninst_lower.contains("battle.net") {
            return None;
        }
        let name_lower = name.to_lowercase();
        let key_lower = subkey.trim().to_lowercase();
        if name_lower == "battle.net"
            || key_lower == "battle.net"
            || name_lower.contains("battle.net desktop")
        {
            return None;
        }
        let norm_dir = Self::normalize_dir(dir);
        if norm_dir.is_empty() {
            return None;
        }
        Some(GameEntry {
            id: format!("battlenet:{}", subkey.trim()),
            name: name.to_string(),
            source: GameSource::BattleNet,
            install_directory: Some(norm_dir),
            executable_names: Vec::new(),
            executable_path: None,
            is_manual: false,
            is_enabled: true,
        })
    }

    pub fn parse_ea_uninstall_entry(
        subkey: &str,
        display_name: &str,
        publisher: &str,
        install_location: &str,
    ) -> Option<GameEntry> {
        let name = display_name.trim();
        let dir = install_location.trim();
        if name.is_empty() || dir.is_empty() {
            return None;
        }
        let pub_lower = publisher.to_lowercase();
        let norm_dir = Self::normalize_dir(dir);
        let dir_lower = norm_dir.to_lowercase();
        if !pub_lower.contains("electronic arts") && !dir_lower.contains(r"\ea games\") {
            return None;
        }
        let name_lower = name.to_lowercase();
        if matches!(name_lower.as_str(), "ea app" | "origin" | "ea desktop") {
            return None;
        }
        if norm_dir.is_empty() {
            return None;
        }
        Some(GameEntry {
            id: format!("ea:{}", subkey.trim()),
            name: name.to_string(),
            source: GameSource::EaApp,
            install_directory: Some(norm_dir),
            executable_names: Vec::new(),
            executable_path: None,
            is_manual: false,
            is_enabled: true,
        })
    }

    pub fn parse_xbox_game_config_xml(
        xml: &str,
        game_dir: &str,
        folder_name: &str,
    ) -> Option<GameEntry> {
        let norm_dir = Self::normalize_dir(game_dir);
        let clean_folder = folder_name.trim();
        if norm_dir.is_empty() || clean_folder.is_empty() {
            return None;
        }

        let display_name = extract_xml_attr_values(xml, "ShellVisuals", "DefaultDisplayName")
            .into_iter()
            .find(|s| !s.trim().is_empty())
            .unwrap_or_else(|| clean_folder.to_string());

        let mut exe_names = Vec::new();
        let mut seen = HashSet::new();
        let mut first_full_exe = None;

        for raw_exe in extract_xml_attr_values(xml, "Executable", "Name") {
            let norm = AppRule::normalize_process_name(Some(&raw_exe));
            if norm.is_empty() || ProtectedProcesses::is_utility_executable(&norm) {
                continue;
            }
            if first_full_exe.is_none() {
                first_full_exe = Some(
                    Path::new(&norm_dir)
                        .join(raw_exe.replace('/', "\\").trim())
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            if seen.insert(norm.clone()) {
                exe_names.push(norm);
            }
        }

        Some(GameEntry {
            id: format!("xbox:{}", clean_folder.to_lowercase()),
            name: display_name.trim().to_string(),
            source: GameSource::Xbox,
            install_directory: Some(norm_dir),
            executable_names: exe_names,
            executable_path: first_full_exe,
            is_manual: false,
            is_enabled: true,
        })
    }

    fn discover_uninstall_publisher_games(disabled_ids: Option<&HashSet<String>>) -> Vec<GameEntry> {
        let hives = [
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_CURRENT_USER,
                r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
        ];

        let mut entries = Vec::new();
        let mut seen_ids = HashSet::new();

        for (root, base_key) in hives {
            for sub in reg_enum_subkeys(root, base_key) {
                let app_key = format!(r"{}\{}", base_key, sub);
                let display_name =
                    reg_read_string(root, &app_key, "DisplayName").unwrap_or_default();
                let install_loc =
                    reg_read_string(root, &app_key, "InstallLocation").unwrap_or_default();
                if display_name.trim().is_empty() || install_loc.trim().is_empty() {
                    continue;
                }
                let publisher = reg_read_string(root, &app_key, "Publisher").unwrap_or_default();
                let uninstall =
                    reg_read_string(root, &app_key, "UninstallString").unwrap_or_default();

                let parsed = Self::parse_battlenet_uninstall_entry(
                    &sub,
                    &display_name,
                    &publisher,
                    &install_loc,
                    &uninstall,
                )
                .or_else(|| {
                    Self::parse_ea_uninstall_entry(&sub, &display_name, &publisher, &install_loc)
                });

                let Some(mut entry) = parsed else {
                    continue;
                };

                let Some(ref dir) = entry.install_directory else {
                    continue;
                };
                if !Path::new(dir).is_dir() || !seen_ids.insert(entry.id.to_lowercase()) {
                    continue;
                }

                entry.executable_names = Self::scan_executables(dir, 3);
                entry.is_enabled = !set_contains_ci(disabled_ids, &entry.id);
                entries.push(entry);
            }
        }

        entries
    }

    fn discover_xbox_games(disabled_ids: Option<&HashSet<String>>) -> Vec<GameEntry> {
        let mut entries = Vec::new();
        for drive in fixed_drive_letters() {
            let root = PathBuf::from(format!(r"{}:\XboxGames", drive));
            if !root.is_dir() {
                continue;
            }
            let Ok(read_dir) = fs::read_dir(&root) else {
                continue;
            };
            for dir_entry in read_dir.flatten() {
                let game_root = dir_entry.path();
                if !game_root.is_dir() {
                    continue;
                }
                let Some(folder_name) = game_root.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let content_dir = game_root.join("Content");
                let (scan_dir, config_path) = if content_dir.join("MicrosoftGame.config").is_file() {
                    (content_dir.clone(), content_dir.join("MicrosoftGame.config"))
                } else if game_root.join("MicrosoftGame.config").is_file() {
                    (game_root.clone(), game_root.join("MicrosoftGame.config"))
                } else {
                    continue;
                };

                let Ok(xml) = fs::read_to_string(&config_path) else {
                    continue;
                };
                let scan_dir_str = scan_dir.to_string_lossy().into_owned();
                let Some(mut entry) =
                    Self::parse_xbox_game_config_xml(&xml, &scan_dir_str, folder_name)
                else {
                    continue;
                };
                if entry.executable_names.is_empty() {
                    entry.executable_names = Self::scan_executables(&scan_dir_str, 2);
                }
                entry.is_enabled = !set_contains_ci(disabled_ids, &entry.id);
                entries.push(entry);
            }
        }
        entries
    }

    pub fn parse_game_bar_entry(matched_exe_path: &str) -> Option<GameEntry> {
        let clean_path = matched_exe_path.replace('/', "\\").trim().to_string();
        if clean_path.is_empty() {
            return None;
        }
        let exe_norm = AppRule::normalize_process_name(Some(&clean_path));
        if exe_norm.is_empty()
            || !RulesEngine::is_eligible_fullscreen_game_candidate(
                Some(&exe_norm),
                Some(&clean_path),
            )
        {
            return None;
        }

        let path_obj = Path::new(&clean_path);
        let raw_stem = path_obj
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&exe_norm)
            .trim();

        let cleaned_stem = strip_shipping_suffix(raw_stem);
        let is_generic_runtime = matches!(
            exe_norm.as_str(),
            "java" | "javaw" | "python" | "pythonw" | "dotnet" | "node" | "electron"
        );

        let display_name = if is_generic_runtime {
            derive_runtime_parent_label(path_obj)
                .map(|folder| format!("{} ({})", folder, exe_norm))
                .unwrap_or_else(|| cleaned_stem.to_string())
        } else {
            cleaned_stem.to_string()
        };

        if display_name.trim().is_empty() {
            return None;
        }

        Some(GameEntry {
            id: format!("gamebar:{}", clean_path.to_lowercase()),
            name: display_name,
            source: GameSource::GameBar,
            install_directory: None,
            executable_names: Vec::new(),
            executable_path: Some(clean_path),
            is_manual: false,
            is_enabled: true,
        })
    }

    fn discover_game_bar_games(
        disabled_ids: Option<&HashSet<String>>,
        existing: &[GameEntry],
    ) -> Vec<GameEntry> {
        let base_key = r"System\GameConfigStore\Children";
        let mut entries = Vec::new();
        let mut seen_paths = HashSet::new();

        for sub in reg_enum_subkeys(HKEY_CURRENT_USER, base_key) {
            let subkey = format!(r"{}\{}", base_key, sub);
            let Some(raw_path) = reg_read_string(HKEY_CURRENT_USER, &subkey, "MatchedExeFullPath")
            else {
                continue;
            };
            let clean_path = raw_path.replace('/', "\\").trim().to_string();
            if clean_path.is_empty() || !Path::new(&clean_path).is_file() {
                continue;
            }
            if !seen_paths.insert(clean_path.to_lowercase()) {
                continue;
            }

            let already_covered = existing.iter().any(|g| {
                let exe_match = g
                    .executable_path
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(&clean_path));
                let dir_match = g
                    .install_directory
                    .as_deref()
                    .is_some_and(|dir| RulesEngine::is_path_inside_directory(&clean_path, dir));
                exe_match || dir_match
            });
            if already_covered {
                continue;
            }

            let Some(mut entry) = Self::parse_game_bar_entry(&clean_path) else {
                continue;
            };
            entry.is_enabled = !set_contains_ci(disabled_ids, &entry.id);
            entries.push(entry);
        }

        entries
    }

    pub fn scan_executables(root_dir: &str, max_depth: usize) -> Vec<String> {
        let mut results = HashSet::new();
        scan_recursive(Path::new(root_dir), 0, max_depth, &mut results);
        results.into_iter().collect()
    }

    pub fn normalize_dir(path: &str) -> String {
        let replaced = path.replace('/', "\\");
        replaced.trim_end_matches('\\').to_string()
    }
}

pub fn default_discovered_game_enabled(game: &GameEntry) -> bool {
    if game.is_manual {
        return game.is_enabled;
    }
    game.id.strip_prefix("steam:").is_none_or(|app_id| {
        !ProtectedProcesses::is_default_disabled_steam_app(app_id, &game.name)
    })
}

pub fn discovered_game_enabled(config: &crate::models::AppConfig, game: &GameEntry) -> bool {
    if game.is_manual {
        return game.is_enabled;
    }
    if set_contains_ci(Some(&config.disabled_discovered_game_ids), &game.id) {
        false
    } else {
        game.is_enabled || set_contains_ci(Some(&config.enabled_discovered_game_ids), &game.id)
    }
}

fn set_contains_ci(set: Option<&HashSet<String>>, value: &str) -> bool {
    let Some(s) = set else {
        return false;
    };
    let lower = value.to_lowercase();
    s.iter().any(|item| item.to_lowercase() == lower)
}

fn strip_shipping_suffix(stem: &str) -> &str {
    let lower = stem.to_lowercase();
    for suffix in ["-win64-shipping", "-win32-shipping"] {
        if lower.ends_with(suffix) && stem.len() > suffix.len() {
            return stem[..stem.len() - suffix.len()].trim_end_matches(['-', '_', ' ']);
        }
    }
    stem
}

fn derive_runtime_parent_label(exe_path: &Path) -> Option<String> {
    let mut cur = exe_path.parent();
    while let Some(dir) = cur {
        if let Some(name) = dir.file_name().and_then(|s| s.to_str()) {
            let lower = name.trim().to_lowercase();
            let skip = lower.is_empty()
                || matches!(
                    lower.as_str(),
                    "bin" | "jre" | "jdk" | "java" | "x64" | "x86" | "win64" | "win32" | "release" | "debug"
                )
                || lower.starts_with("runtime")
                || lower.starts_with("version")
                || lower.starts_with("java-")
                || lower.starts_with("jre-")
                || lower.starts_with("jdk-")
                || lower.chars().next().is_some_and(|c| c.is_ascii_digit());
            if !skip {
                return Some(name.trim().to_string());
            }
        }
        cur = dir.parent();
    }
    None
}

fn scan_recursive(dir: &Path, depth: usize, max_depth: usize, results: &mut HashSet<String>) {
    if depth > max_depth || results.len() >= 16 {
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_file() {
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                if ext.eq_ignore_ascii_case("exe") {
                    if let Some(fname) = path.file_name().and_then(|f| f.to_str()) {
                        let norm = AppRule::normalize_process_name(Some(fname));
                        if !norm.is_empty() && !ProtectedProcesses::is_utility_executable(&norm) {
                            results.insert(norm);
                            if results.len() >= 16 {
                                return;
                            }
                        }
                    }
                }
            }
        } else if depth < max_depth && path.is_dir() {
            if let Some(folder) = path.file_name().and_then(|f| f.to_str()) {
                let fl = folder.to_lowercase();
                if fl.starts_with("_commonredist")
                    || fl == "directx"
                    || fl == "redist"
                    || fl == "easyanticheat"
                    || fl == "battleye"
                {
                    continue;
                }
                subdirs.push(path);
            }
        }
    }
    for sub in subdirs {
        scan_recursive(&sub, depth + 1, max_depth, results);
        if results.len() >= 16 {
            break;
        }
    }
}

fn parse_vdf_key_values(content: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let chars: Vec<char> = content.chars().collect();
    let mut i = 0usize;

    let read_quoted = |idx: &mut usize| -> Option<String> {
        while *idx < chars.len() && chars[*idx].is_whitespace() {
            *idx += 1;
        }
        if *idx >= chars.len() || chars[*idx] != '"' {
            return None;
        }
        *idx += 1;
        let mut s = String::new();
        while *idx < chars.len() {
            let c = chars[*idx];
            if c == '\\' && *idx + 1 < chars.len() {
                s.push(c);
                s.push(chars[*idx + 1]);
                *idx += 2;
                continue;
            }
            if c == '"' {
                *idx += 1;
                return Some(s);
            }
            s.push(c);
            *idx += 1;
        }
        None
    };

    while i < chars.len() {
        if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if chars[i] == '"' {
            if let Some(key) = read_quoted(&mut i) {
                let mut j = i;
                loop {
                    while j < chars.len() && chars[j].is_whitespace() {
                        j += 1;
                    }
                    if j + 1 < chars.len() && chars[j] == '/' && chars[j + 1] == '/' {
                        while j < chars.len() && chars[j] != '\n' {
                            j += 1;
                        }
                        continue;
                    }
                    break;
                }
                if j < chars.len() && chars[j] == '"' {
                    i = j;
                    if let Some(val) = read_quoted(&mut i) {
                        pairs.push((key, val));
                    }
                    continue;
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }

    pairs
}

pub fn unescape_xml_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

pub fn extract_xml_attr_values(xml: &str, tag_name: &str, attr_name: &str) -> Vec<String> {
    let mut results = Vec::new();
    let lower = xml.to_ascii_lowercase();
    let tag_needle = format!("<{}", tag_name.to_ascii_lowercase());
    let attr_needle = format!("{}=", attr_name.to_ascii_lowercase());
    let mut pos = 0usize;

    while let Some(rel_start) = lower[pos..].find(&tag_needle) {
        let tag_start = pos + rel_start;
        let after_tag = tag_start + tag_needle.len();
        if let Some(next_ch) = lower[after_tag..].chars().next() {
            if !next_ch.is_whitespace() && next_ch != '>' && next_ch != '/' {
                pos = after_tag;
                continue;
            }
        }
        let Some(rel_end) = lower[after_tag..].find('>') else {
            break;
        };
        let tag_end = after_tag + rel_end;
        let raw_slice = &xml[tag_start..=tag_end];
        let lower_slice = &lower[tag_start..=tag_end];

        let mut attr_pos = 0usize;
        while let Some(rel_attr) = lower_slice[attr_pos..].find(&attr_needle) {
            let abs_attr = attr_pos + rel_attr;
            let boundary_ok = abs_attr == 0
                || lower_slice[..abs_attr]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_whitespace());
            let val_start = abs_attr + attr_needle.len();
            if boundary_ok && val_start < raw_slice.len() {
                let quote = raw_slice.as_bytes()[val_start] as char;
                if quote == '"' || quote == '\'' {
                    if let Some(rel_close) = raw_slice[val_start + 1..].find(quote) {
                        let val = raw_slice[val_start + 1..val_start + 1 + rel_close].trim();
                        if !val.is_empty() {
                            results.push(unescape_xml_entities(val));
                        }
                        attr_pos = val_start + 1 + rel_close + 1;
                        continue;
                    }
                }
            }
            attr_pos = val_start;
        }

        pos = tag_end + 1;
    }

    results
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

pub struct GameBarRegistryWatcher {
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl GameBarRegistryWatcher {
    pub fn start<F>(on_change: F) -> Self
    where
        F: Fn() + Send + 'static,
    {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop_flag);

        let worker = thread::spawn(move || unsafe {
            let sub_w = to_wide_null(r"System\GameConfigStore\Children");
            let mut hkey: HKEY = std::ptr::null_mut();
            if RegOpenKeyExW(HKEY_CURRENT_USER, sub_w.as_ptr(), 0, KEY_NOTIFY, &mut hkey)
                != ERROR_SUCCESS
            {
                return;
            }
            let _key_guard = RegKeyGuard(hkey);

            let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            if event.is_null() {
                return;
            }
            let _event_guard = ScopedHandle(event);

            if reg_notify_change_key_value(
                hkey,
                true,
                REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
                event,
                true,
            ) != ERROR_SUCCESS
            {
                return;
            }

            while !stop_worker.load(Ordering::SeqCst) {
                let wait_res = WaitForSingleObject(event, 500);
                if stop_worker.load(Ordering::SeqCst) {
                    break;
                }
                if wait_res == WAIT_OBJECT_0 {
                    // Debounce burst of registry writes before rescanning.
                    for _ in 0..6 {
                        if stop_worker.load(Ordering::SeqCst) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(200));
                    }
                    if reg_notify_change_key_value(
                        hkey,
                        true,
                        REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
                        event,
                        true,
                    ) != ERROR_SUCCESS
                    {
                        break;
                    }
                    on_change();
                }
            }
        });

        Self {
            stop_flag,
            worker: Some(worker),
        }
    }
}

impl Drop for GameBarRegistryWatcher {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
