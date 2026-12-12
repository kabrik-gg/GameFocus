use std::collections::HashSet;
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

pub struct RulesEngine;

impl RulesEngine {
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
        if proc_snap.pid <= 4 || proc_snap.pid == current_pid {
            return ThrottleAction::Ignore;
        }

        if active_game_pids.contains(&proc_snap.pid) {
            return ThrottleAction::Ignore;
        }

        if ProtectedProcesses::is_hard_protected(&proc_snap.process_name) {
            return ThrottleAction::Ignore;
        }

        if let Some(exe_path) = proc_snap.executable_path.as_deref() {
            if !exe_path.trim().is_empty() && !active_game_dirs.is_empty() {
                for dir in active_game_dirs {
                    if Self::is_path_inside_directory(exe_path, dir) {
                        return ThrottleAction::Ignore;
                    }
                }
            }
        }

        let normalized_name = AppRule::normalize_process_name(Some(&proc_snap.process_name));
        if proc_snap.session_id == 0
            && (!config.throttle_session0_background_in_game
                || !ProtectedProcesses::is_safe_throttleable_session0(&normalized_name))
        {
            return ThrottleAction::Ignore;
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

        if config.skip_audio_playing_processes && proc_snap.is_playing_audio {
            if matched_rule.is_none()
                || matched_rule.is_some_and(|r| r.action == ThrottleAction::Ignore)
            {
                return ThrottleAction::Ignore;
            }
        }

        if let Some(rule) = matched_rule {
            return clamp_session0(rule.action);
        }

        if let Some(explicit_default) = override_default_action {
            return clamp_session0(explicit_default);
        }

        if active_profile == GameProfileMode::Relaxed {
            if Self::common_browsers().contains(normalized_name.as_str()) {
                return ThrottleAction::Ignore;
            }
            return if config.default_action == ThrottleAction::Ignore {
                ThrottleAction::Ignore
            } else {
                ThrottleAction::EcoQoSOnly
            };
        }

        if active_profile == GameProfileMode::Competitive {
            let competitive_action = match config.default_action {
                ThrottleAction::BelowNormal | ThrottleAction::EcoQoSOnly => ThrottleAction::Idle,
                other => other,
            };
            return clamp_session0(competitive_action);
        }

        clamp_session0(config.default_action)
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

    pub fn is_path_inside_directory(file_path: &str, directory_path: &str) -> bool {
        if file_path.trim().is_empty() || directory_path.trim().is_empty() {
            return false;
        }
        let dir_norm = directory_path.trim_end_matches(['\\', '/']);
        let prefix = format!("{}\\", dir_norm.to_lowercase());
        let file_lower = file_path.replace('/', "\\").to_lowercase();
        file_lower.starts_with(&prefix)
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
