use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use crate::models::{AppConfig, AppRule, GameProfileMode, ThrottleAction};
use crate::services::process_controller::RunningProcessSnapshot;
use crate::services::protected::ProtectedProcesses;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulePresetKind {
    CloudDrives,
    LauncherWebHelpers,
    WallpapersAndRgb,
    BrowsersAndIde,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedThrottleDecision {
    pub action: ThrottleAction,
    pub reason_tag: String,
}

pub struct RulesEngine;

#[derive(Debug, Default)]
pub struct WorkFreezeGroups {
    pub eligible_processes: HashMap<u32, String>,
    pub visible_windows: HashMap<u32, String>,
}

impl RulesEngine {
    pub fn protected_audio_comm_apps() -> &'static HashSet<&'static str> {
        static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
        SET.get_or_init(|| {
            [
                "discord",
                "discordptb",
                "discordcanary",
                "dorion",
                "vesktop",
                "teamspeak",
                "ts3client_win64",
                "ts5client",
                "mumble",
                "spotify",
                "yandexmusic",
                "musicbee",
                "foobar2000",
                "aimp",
                "voicemeeter",
                "voicemeeterpro",
                "voicemeeter8",
                "obs64",
                "obs32",
                "streamlabs obs",
                "nvidia broadcast",
                "rtxvoice",
                "telegram",
            ]
            .into_iter()
            .collect()
        })
    }

    pub fn work_freeze_processes() -> &'static HashSet<&'static str> {
        static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
        SET.get_or_init(|| {
            [
                // Браузеры
                "chrome",
                "msedge",
                "firefox",
                "opera",
                "opera_gx",
                "brave",
                "vivaldi",
                "yandex",
                "browser",
                "waterfox",
                "zen",
                "arc",
                "thorium",
                "floorp",
                // IDE и редакторы
                "code",
                "cursor",
                "windsurf",
                "antigravity",
                "idea64",
                "pycharm64",
                "clion64",
                "rustrover64",
                "webstorm64",
                "rider64",
                "goland64",
                "phpstorm64",
                "datagrip64",
                "studio64",
                "devenv",
                "sublime_text",
                "zed",
                // Тяжёлые рабочие / Electron-приложения
                "obsidian",
                "notion",
                "slack",
                "teams",
                "ms-teams",
                "figma",
                "postman",
                "insomnia",
                "docker desktop",
                "githubdesktop",
                "fork",
                "sourcetree",
                "clickup",
                "linear",
            ]
            .into_iter()
            .collect()
        })
    }

    pub fn background_updaters() -> &'static HashSet<&'static str> {
        static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
        SET.get_or_init(|| {
            [
                "googleupdate",
                "googleupdater",
                "edgeupdate",
                "microsoftedgeupdate",
                "braveupdate",
                "opera_autoupdate",
                "vivaldi_update_notifier",
                "software_reporter_tool",
                "officeclicktorun",
                "onedriveupdater",
                "onedrivestandaloneupdater",
                "dropboxupdate",
                "googledrivefs",
                "adobearmservice",
                "adobeupdateservice",
                "adobedesktopservice",
                "ccxprocess",
                "armsvc",
                "lghub_updater",
                "maintenanceservice",
                "eabackgroundservice",
                "eaupdater",
                "epicgameslauncherupdater",
                "jetbrains-toolbox",
            ]
            .into_iter()
            .collect()
        })
    }

    pub fn tree_excluded_child_processes() -> &'static HashSet<&'static str> {
        static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
        SET.get_or_init(|| {
            [
                "explorer",
                "svchost",
                "services",
                "wininit",
                "winlogon",
                "csrss",
                "smss",
                "lsass",
                "system",
                "dwm",
                "sihost",
                "runtimebroker",
                "conhost",
                "cmd",
                "powershell",
                "pwsh",
                "windowsterminal",
                "wt",
                "gamefocus",
            ]
            .into_iter()
            .collect()
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_work_freeze_tree_groups(
        processes: &[RunningProcessSnapshot],
        active_game_pids: &HashSet<u32>,
        active_game_dirs: &[String],
        current_pid: u32,
        config: &AppConfig,
        game_specific_rules: Option<&[AppRule]>,
        active_audio_names: &HashSet<String>,
    ) -> WorkFreezeGroups {
        let by_pid: HashMap<u32, &RunningProcessSnapshot> =
            processes.iter().map(|p| (p.pid, p)).collect();
        let excluded_children = Self::tree_excluded_child_processes();
        let work_roots = Self::work_freeze_processes();
        let audio_comm = Self::protected_audio_comm_apps();

        let is_explicitly_whitelisted = |norm: &str| -> bool {
            if let Some(rules) = game_specific_rules {
                for r in rules {
                    if AppRule::normalize_process_name(Some(&r.process_name)) == norm {
                        return r.action == ThrottleAction::Ignore;
                    }
                }
            }
            for r in &config.rules {
                if AppRule::normalize_process_name(Some(&r.process_name)) == norm {
                    return r.action == ThrottleAction::Ignore;
                }
            }
            false
        };

        let is_eligible_node = |p: &RunningProcessSnapshot| -> Option<String> {
            if p.pid <= 4 || p.pid == current_pid || p.session_id == 0 {
                return None;
            }
            if active_game_pids.contains(&p.pid) {
                return None;
            }
            if ProtectedProcesses::is_hard_protected(&p.process_name) {
                return None;
            }
            if let Some(exe_path) = p.executable_path.as_deref() {
                if !exe_path.trim().is_empty()
                    && !active_game_dirs.is_empty()
                    && active_game_dirs
                        .iter()
                        .any(|dir| Self::is_path_inside_directory(exe_path, dir))
                {
                    return None;
                }
            }
            let norm = AppRule::normalize_process_name(Some(&p.process_name));
            if norm.is_empty()
                || excluded_children.contains(norm.as_str())
                || audio_comm.contains(norm.as_str())
            {
                return None;
            }
            if config.skip_audio_playing_processes
                && (p.is_playing_audio || active_audio_names.contains(&norm))
            {
                return None;
            }
            if is_explicitly_whitelisted(&norm) {
                return None;
            }
            Some(norm)
        };

        let mut valid_root_pids: HashMap<u32, String> = HashMap::new();
        for p in processes {
            if let Some(norm) = is_eligible_node(p) {
                if work_roots.contains(norm.as_str()) {
                    valid_root_pids.insert(p.pid, norm);
                }
            }
        }

        let mut groups = WorkFreezeGroups::default();
        for p in processes {
            let eligible = is_eligible_node(p).is_some();
            let window_owner = config.unthrottle_foreground_app
                && p.has_visible_window
                && p.session_id != 0
                && p.pid != current_pid
                && !active_game_pids.contains(&p.pid);
            if !eligible && !window_owner {
                continue;
            }
            let mut matched_root: Option<String> = None;
            let mut cursor_pid = p.pid;
            let mut ancestor_is_game = false;
            for _ in 0..8 {
                if active_game_pids.contains(&cursor_pid) {
                    ancestor_is_game = true;
                    break;
                }
                if let Some(root_name) = valid_root_pids.get(&cursor_pid) {
                    matched_root = Some(root_name.clone());
                }
                let Some(cur) = by_pid.get(&cursor_pid) else {
                    break;
                };
                let ppid = cur.parent_pid;
                if ppid <= 4 || ppid == cursor_pid {
                    break;
                }
                if let Some(parent_snap) = by_pid.get(&ppid) {
                    if let (Some(p_start), Some(c_start)) =
                        (parent_snap.start_time_utc, cur.start_time_utc)
                    {
                        if p_start > c_start {
                            break;
                        }
                    }
                    let p_norm = AppRule::normalize_process_name(Some(&parent_snap.process_name));
                    if excluded_children.contains(p_norm.as_str()) {
                        break;
                    }
                } else {
                    break;
                }
                cursor_pid = ppid;
            }
            if !ancestor_is_game {
                if let Some(root_name) = matched_root {
                    if window_owner {
                        groups.visible_windows.insert(p.pid, root_name.clone());
                    }
                    if eligible {
                        groups.eligible_processes.insert(p.pid, root_name);
                    }
                }
            }
        }

        groups
    }

    pub fn common_browsers() -> &'static HashSet<&'static str> {
        static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
        SET.get_or_init(|| {
            [
                "chrome",
                "msedge",
                "firefox",
                "opera",
                "opera_gx",
                "brave",
                "vivaldi",
                "yandex",
                "browser",
                "waterfox",
                "zen",
                "arc",
                "thorium",
                "floorp",
            ]
            .into_iter()
            .collect()
        })
    }

    pub fn non_game_fullscreen_processes() -> &'static HashSet<&'static str> {
        static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
        SET.get_or_init(|| {
            [
                "vlc",
                "mpc-hc",
                "mpc-hc64",
                "mpc-be64",
                "potplayermini64",
                "potplayermini",
                "mpv",
                "kodi",
                "plex",
                "obs64",
                "obs32",
                "mstsc",
                "anydesk",
                "teamviewer",
                "parsec",
                "moonlight",
                "devenv",
                "code",
                "rider64",
                "idea64",
                "photos",
                "video.ui",
                "wmplayer",
                "microsoft.media.player",
                "powerpnt",
                "soffice",
                "simpress",
                "acrobat",
                "acrord32",
                "msrdc",
                "rustdesk",
                "zoom",
                "ms-teams",
                "teams",
            ]
            .into_iter()
            .collect()
        })
    }

    pub fn resolve_action(
        proc_snap: &RunningProcessSnapshot,
        config: &AppConfig,
        active_game_pids: &HashSet<u32>,
        active_game_dirs: &[String],
        current_pid: u32,
        active_profile: GameProfileMode,
        game_specific_rules: Option<&[AppRule]>,
    ) -> ThrottleAction {
        Self::resolve_action_with_default(
            proc_snap,
            config,
            active_game_pids,
            active_game_dirs,
            current_pid,
            active_profile,
            game_specific_rules,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn resolve_action_with_default(
        proc_snap: &RunningProcessSnapshot,
        config: &AppConfig,
        active_game_pids: &HashSet<u32>,
        active_game_dirs: &[String],
        current_pid: u32,
        active_profile: GameProfileMode,
        game_specific_rules: Option<&[AppRule]>,
        override_default_action: Option<ThrottleAction>,
    ) -> ThrottleAction {
        let empty_set = HashSet::new();
        Self::resolve_decision(
            proc_snap,
            config,
            active_game_pids,
            active_game_dirs,
            current_pid,
            active_profile,
            game_specific_rules,
            override_default_action,
            &empty_set,
            false,
            false,
            &empty_set,
        )
        .action
    }

    #[allow(clippy::too_many_arguments)]
    pub fn resolve_decision(
        proc_snap: &RunningProcessSnapshot,
        config: &AppConfig,
        active_game_pids: &HashSet<u32>,
        active_game_dirs: &[String],
        current_pid: u32,
        active_profile: GameProfileMode,
        game_specific_rules: Option<&[AppRule]>,
        override_default_action: Option<ThrottleAction>,
        active_audio_names: &HashSet<String>,
        work_to_game_freeze: bool,
        pause_background_updaters: bool,
        recently_unfrozen_names: &HashSet<String>,
    ) -> ResolvedThrottleDecision {
        let ignore = || ResolvedThrottleDecision {
            action: ThrottleAction::Ignore,
            reason_tag: String::new(),
        };

        if proc_snap.pid <= 4 || proc_snap.pid == current_pid {
            return ignore();
        }

        if active_game_pids.contains(&proc_snap.pid) {
            return ignore();
        }

        if ProtectedProcesses::is_hard_protected(&proc_snap.process_name) {
            return ignore();
        }

        if let Some(exe_path) = proc_snap.executable_path.as_deref() {
            if !exe_path.trim().is_empty() && !active_game_dirs.is_empty() {
                for dir in active_game_dirs {
                    if Self::is_path_inside_directory(exe_path, dir) {
                        return ignore();
                    }
                }
            }
        }

        let normalized_name = AppRule::normalize_process_name(Some(&proc_snap.process_name));
        if proc_snap.session_id == 0
            && (!config.throttle_session0_background_in_game
                || !ProtectedProcesses::is_safe_throttleable_session0(&normalized_name))
        {
            return ignore();
        }

        let mut matched_rule: Option<&AppRule> = None;

        if let Some(game_rules) = game_specific_rules {
            for rule in game_rules {
                if AppRule::normalize_process_name(Some(&rule.process_name)) == normalized_name {
                    matched_rule = Some(rule);
                    break;
                }
            }
        }

        if matched_rule.is_none() {
            for rule in &config.rules {
                if AppRule::normalize_process_name(Some(&rule.process_name)) == normalized_name {
                    matched_rule = Some(rule);
                    break;
                }
            }
        }

        let clamp_session0 = |action: ThrottleAction| {
            if proc_snap.session_id == 0 && action == ThrottleAction::Suspend {
                ThrottleAction::Idle
            } else {
                action
            }
        };

        let is_audio_protected = config.skip_audio_playing_processes
            && (proc_snap.is_playing_audio || active_audio_names.contains(&normalized_name));

        if is_audio_protected
            && (matched_rule.is_none()
                || matched_rule.is_some_and(|r| r.action == ThrottleAction::Ignore))
        {
            return ignore();
        }

        if let Some(rule) = matched_rule {
            let act = clamp_session0(rule.action);
            let tag = if proc_snap.session_id == 0 {
                "Session 0".to_string()
            } else if act == ThrottleAction::Suspend {
                "Заморожен".to_string()
            } else {
                String::new()
            };
            return ResolvedThrottleDecision {
                action: act,
                reason_tag: tag,
            };
        }

        if pause_background_updaters
            && Self::background_updaters().contains(normalized_name.as_str())
        {
            let act = clamp_session0(ThrottleAction::Suspend);
            let tag = if proc_snap.session_id == 0 {
                "Session 0".to_string()
            } else {
                "Апдейтер".to_string()
            };
            return ResolvedThrottleDecision {
                action: act,
                reason_tag: tag,
            };
        }

        if work_to_game_freeze
            && proc_snap.session_id != 0
            && Self::work_freeze_processes().contains(normalized_name.as_str())
            && !Self::protected_audio_comm_apps().contains(normalized_name.as_str())
            && !recently_unfrozen_names.contains(&normalized_name)
        {
            return ResolvedThrottleDecision {
                action: ThrottleAction::Suspend,
                reason_tag: "Work Freeze".to_string(),
            };
        }

        if let Some(explicit_default) = override_default_action {
            let act = clamp_session0(explicit_default);
            let tag = if proc_snap.session_id == 0 {
                "Session 0".to_string()
            } else if act == ThrottleAction::Suspend {
                "Заморожен".to_string()
            } else {
                String::new()
            };
            return ResolvedThrottleDecision {
                action: act,
                reason_tag: tag,
            };
        }

        let default_act = if active_profile == GameProfileMode::Relaxed {
            if Self::common_browsers().contains(normalized_name.as_str()) {
                return ignore();
            }
            if config.default_action == ThrottleAction::Ignore {
                ThrottleAction::Ignore
            } else {
                ThrottleAction::EcoQoSOnly
            }
        } else if active_profile == GameProfileMode::Competitive {
            let competitive_action = match config.default_action {
                ThrottleAction::BelowNormal | ThrottleAction::EcoQoSOnly => ThrottleAction::Idle,
                other => other,
            };
            clamp_session0(competitive_action)
        } else {
            clamp_session0(config.default_action)
        };

        let tag = if proc_snap.session_id == 0 {
            "Session 0".to_string()
        } else if default_act == ThrottleAction::Suspend {
            "Заморожен".to_string()
        } else {
            String::new()
        };
        ResolvedThrottleDecision {
            action: default_act,
            reason_tag: tag,
        }
    }

    pub fn is_eligible_fullscreen_game_candidate(
        process_name: Option<&str>,
        executable_path: Option<&str>,
    ) -> bool {
        let Some(p_name) = process_name.filter(|s| !s.trim().is_empty()) else {
            return false;
        };
        let Some(exe_path) = executable_path.filter(|s| !s.trim().is_empty()) else {
            return false;
        };

        let norm = AppRule::normalize_process_name(Some(p_name));
        if norm.is_empty()
            || ProtectedProcesses::is_hard_protected(&norm)
            || ProtectedProcesses::is_utility_executable(&norm)
            || Self::common_browsers().contains(norm.as_str())
            || Self::non_game_fullscreen_processes().contains(norm.as_str())
        {
            return false;
        }

        if let Ok(win_dir) = std::env::var("SystemRoot") {
            if !win_dir.trim().is_empty() && Self::is_path_inside_directory(exe_path, &win_dir) {
                return false;
            }
        }

        true
    }

    fn normalize_windows_path_for_prefix(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut s = trimmed.replace('/', "\\");
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            s = format!(r"\\{rest}");
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            s = rest.to_string();
        }
        let mut prefix: Option<String> = None;
        let mut parts: Vec<String> = Vec::new();
        for comp in std::path::Path::new(&s).components() {
            match comp {
                std::path::Component::Prefix(p) => {
                    prefix = Some(p.as_os_str().to_string_lossy().to_lowercase());
                }
                std::path::Component::RootDir => {}
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    parts.pop();
                }
                std::path::Component::Normal(seg) => {
                    parts.push(seg.to_string_lossy().to_lowercase());
                }
            }
        }
        let mut out = String::new();
        if let Some(p) = prefix {
            out.push_str(&p);
            out.push('\\');
        } else if s.starts_with('\\') {
            out.push('\\');
        }
        out.push_str(&parts.join("\\"));
        let normalized = out.trim_end_matches('\\').to_string();
        (!normalized.is_empty()).then_some(normalized)
    }

    pub fn is_path_inside_directory(file_path: &str, directory_path: &str) -> bool {
        let (Some(file_norm), Some(dir_norm)) = (
            Self::normalize_windows_path_for_prefix(file_path),
            Self::normalize_windows_path_for_prefix(directory_path),
        ) else {
            return false;
        };
        let prefix = format!("{dir_norm}\\");
        file_norm.starts_with(&prefix)
    }

    pub fn preset_rules(kind: RulePresetKind) -> Vec<AppRule> {
        let (names, note): (&[&str], &str) = match kind {
            RulePresetKind::CloudDrives => (
                &[
                    "onedrive",
                    "yandexdisk2",
                    "yandexdisk3",
                    "googledrivefs",
                    "dropbox",
                    "megasync",
                ],
                "Пресет: облачные диски",
            ),
            RulePresetKind::LauncherWebHelpers => (
                &[
                    "steamwebhelper",
                    "epicwebhelper",
                    "battle.net",
                    "eadesktop",
                    "eabackgroundservice",
                    "ubisoftconnect",
                    "upc",
                ],
                "Пресет: лаунчеры",
            ),
            RulePresetKind::WallpapersAndRgb => (
                &[
                    "wallpaper32",
                    "wallpaper64",
                    "icue",
                    "lghub",
                    "lghub_agent",
                    "razerappengine",
                    "razercentralservice",
                    "armourycrate.usersessionhelper",
                ],
                "Пресет: обои и RGB",
            ),
            RulePresetKind::BrowsersAndIde => (
                &[
                    "chrome",
                    "msedge",
                    "firefox",
                    "opera",
                    "opera_gx",
                    "brave",
                    "vivaldi",
                    "yandex",
                    "code",
                    "cursor",
                    "antigravity",
                    "idea64",
                    "pycharm64",
                    "clion64",
                    "rustrover64",
                    "webstorm64",
                    "rider64",
                    "devenv",
                    "obsidian",
                    "notion",
                ],
                "Пресет: браузеры и IDE",
            ),
        };

        names
            .iter()
            .map(|&name| AppRule::new(name, ThrottleAction::Idle, note))
            .collect()
    }
}
