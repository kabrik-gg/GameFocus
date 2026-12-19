use std::fs;
use std::path::{Component, Path, PathBuf};

use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplaySettingsW, CDS_FULLSCREEN, CDS_TEST, DEVMODEW,
    DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, ENUM_CURRENT_SETTINGS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS};

use crate::native::win32::{
    count_available_display_targets, query_current_display_topology,
    query_primary_display_is_internal, set_display_config, spawn_unelevated_hidden,
};
use crate::services::process_controller::RunningProcessSnapshot;

const SDC_TOPOLOGY_INTERNAL: u32 = 0x0000_0001;
const SDC_TOPOLOGY_CLONE: u32 = 0x0000_0002;
const SDC_TOPOLOGY_EXTEND: u32 = 0x0000_0004;
const SDC_TOPOLOGY_EXTERNAL: u32 = 0x0000_0008;
const SDC_TOPOLOGY_SUPPLIED: u32 =
    SDC_TOPOLOGY_INTERNAL | SDC_TOPOLOGY_CLONE | SDC_TOPOLOGY_EXTEND | SDC_TOPOLOGY_EXTERNAL;
const SDC_APPLY: u32 = 0x0000_0080;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WallpaperPauseState {
    pub wallpaper_engine_exe: Option<String>,
    pub lively_exe: Option<String>,
}

impl WallpaperPauseState {
    pub fn is_active(&self) -> bool {
        self.wallpaper_engine_exe.is_some() || self.lively_exe.is_some()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DisplayApplyResult {
    pub original_hz: Option<u32>,
    pub applied_hz: Option<u32>,
    pub secondary_disabled: bool,
    pub original_topology: Option<u32>,
}

impl DisplayApplyResult {
    pub fn is_managed(&self) -> bool {
        self.applied_hz.is_some() || self.secondary_disabled
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DisplayRestoreResult {
    pub topology_restored: bool,
    pub hz_restored: bool,
}

impl DisplayRestoreResult {
    pub fn is_complete(&self) -> bool {
        self.topology_restored && self.hz_restored
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayModeCandidate {
    pub width: u32,
    pub height: u32,
    pub bits_per_pel: u32,
    pub frequency_hz: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperAppKind {
    WallpaperEngine,
    Lively,
}

fn is_allowed_wallpaper_filename(file_name: &str, kind: WallpaperAppKind) -> bool {
    let lower = file_name.to_ascii_lowercase();
    match kind {
        WallpaperAppKind::WallpaperEngine => {
            matches!(lower.as_str(), "wallpaper64.exe" | "wallpaper32.exe")
        }
        WallpaperAppKind::Lively => {
            matches!(lower.as_str(), "livelycu.exe" | "lively.exe" | "lively.wpf.exe")
        }
    }
}

pub fn is_allowed_wallpaper_exe_path(raw: &str, kind: WallpaperAppKind) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return false;
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return false;
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    is_allowed_wallpaper_filename(file_name, kind)
}

pub fn validate_wallpaper_cli_exe(raw: &str, kind: WallpaperAppKind) -> Option<PathBuf> {
    if !is_allowed_wallpaper_exe_path(raw, kind) {
        return None;
    }
    let path = Path::new(raw.trim());
    if !path.is_file() {
        return None;
    }
    let canonical = fs::canonicalize(path).ok()?;
    let canon_name = canonical.file_name()?.to_str()?;
    if !is_allowed_wallpaper_filename(canon_name, kind) {
        return None;
    }
    if let Ok(temp_canon) = fs::canonicalize(std::env::temp_dir()) {
        if canonical.starts_with(&temp_canon) {
            return None;
        }
    }
    Some(canonical)
}

pub fn find_wallpaper_cli_targets(running: &[RunningProcessSnapshot]) -> WallpaperPauseState {
    let mut result = WallpaperPauseState::default();

    for p in running {
        let norm = p.process_name.to_lowercase();
        let Some(exe) = p.executable_path.as_deref().filter(|s| !s.trim().is_empty()) else {
            continue;
        };

        if result.wallpaper_engine_exe.is_none()
            && matches!(norm.as_str(), "wallpaper64" | "wallpaper32" | "ui32")
        {
            if norm == "ui32" {
                let path = Path::new(exe);
                if let Some(dir) = path.parent() {
                    let candidates = [
                        dir.join("wallpaper64.exe"),
                        dir.join("wallpaper32.exe"),
                        dir.parent()
                            .map(|up| up.join("wallpaper64.exe"))
                            .unwrap_or_default(),
                        dir.parent()
                            .map(|up| up.join("wallpaper32.exe"))
                            .unwrap_or_default(),
                    ];
                    for cand in candidates {
                        if !cand.as_os_str().is_empty() && cand.is_file() {
                            let s = cand.to_string_lossy().into_owned();
                            if is_allowed_wallpaper_exe_path(&s, WallpaperAppKind::WallpaperEngine) {
                                result.wallpaper_engine_exe = Some(s);
                                break;
                            }
                        }
                    }
                }
            } else if is_allowed_wallpaper_exe_path(exe, WallpaperAppKind::WallpaperEngine) {
                result.wallpaper_engine_exe = Some(exe.to_string());
            }
        }

        if result.lively_exe.is_none() && matches!(norm.as_str(), "lively" | "lively.wpf") {
            let path = Path::new(exe);
            if let Some(dir) = path.parent() {
                let cu = dir.join("Livelycu.exe");
                if cu.is_file() {
                    let s = cu.to_string_lossy().into_owned();
                    if is_allowed_wallpaper_exe_path(&s, WallpaperAppKind::Lively) {
                        result.lively_exe = Some(s);
                    }
                } else if is_allowed_wallpaper_exe_path(exe, WallpaperAppKind::Lively) {
                    result.lively_exe = Some(exe.to_string());
                }
            } else if is_allowed_wallpaper_exe_path(exe, WallpaperAppKind::Lively) {
                result.lively_exe = Some(exe.to_string());
            }
        }
    }

    result
}

pub fn select_max_refresh_rate(
    current: DisplayModeCandidate,
    modes: &[DisplayModeCandidate],
) -> Option<u32> {
    let best = modes
        .iter()
        .filter(|m| {
            m.width == current.width
                && m.height == current.height
                && m.bits_per_pel == current.bits_per_pel
                && m.frequency_hz > current.frequency_hz
        })
        .map(|m| m.frequency_hz)
        .max()?;
    Some(best)
}

fn spawn_wallpaper_cli(raw_exe: &str, kind: WallpaperAppKind, args: &[&str]) -> bool {
    let Some(validated) = validate_wallpaper_cli_exe(raw_exe, kind) else {
        return false;
    };
    spawn_unelevated_hidden(&validated, args)
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WallpaperDisplayService;

impl WallpaperDisplayService {
    pub fn pause_live_wallpapers(&self, running: &[RunningProcessSnapshot]) -> WallpaperPauseState {
        let detected = find_wallpaper_cli_targets(running);
        let mut applied = WallpaperPauseState::default();

        if let Some(ref we) = detected.wallpaper_engine_exe {
            if spawn_wallpaper_cli(we, WallpaperAppKind::WallpaperEngine, &["-control", "pause"]) {
                applied.wallpaper_engine_exe = Some(we.clone());
            }
        }
        if let Some(ref lively) = detected.lively_exe {
            if spawn_wallpaper_cli(lively, WallpaperAppKind::Lively, &["app", "--pause", "true"]) {
                applied.lively_exe = Some(lively.clone());
            }
        }
        applied
    }

    pub fn resume_live_wallpapers(&self, state: &WallpaperPauseState) -> WallpaperPauseState {
        let mut pending = state.clone();
        if pending.wallpaper_engine_exe.as_deref().is_some_and(|exe| {
            !Path::new(exe).exists()
                || spawn_wallpaper_cli(exe, WallpaperAppKind::WallpaperEngine, &["-control", "play"])
        }) {
            pending.wallpaper_engine_exe = None;
        }
        if pending.lively_exe.as_deref().is_some_and(|exe| {
            !Path::new(exe).exists()
                || spawn_wallpaper_cli(exe, WallpaperAppKind::Lively, &["app", "--pause", "false"])
        }) {
            pending.lively_exe = None;
        }
        pending
    }

    pub fn apply_display_settings(
        &self,
        maximize_hz: bool,
        disable_secondary: bool,
    ) -> DisplayApplyResult {
        let mut res = DisplayApplyResult::default();

        if disable_secondary {
            unsafe {
                let monitors = GetSystemMetrics(SM_CMONITORS);
                if monitors > 1 {
                    let target_topology = match query_primary_display_is_internal() {
                        Some(true) => Some(SDC_TOPOLOGY_INTERNAL),
                        Some(false) => Some(SDC_TOPOLOGY_EXTERNAL),
                        None => None,
                    };
                    if let Some(target_topo) = target_topology {
                        let orig_topo = query_current_display_topology();
                        if let Some(0) = set_display_config(
                            0,
                            std::ptr::null(),
                            0,
                            std::ptr::null(),
                            target_topo | SDC_APPLY,
                        ) {
                            res.secondary_disabled = true;
                            res.original_topology = orig_topo;
                        }
                    }
                }
            }
        }

        if maximize_hz {
            unsafe {
                let mut cur_dm: DEVMODEW = std::mem::zeroed();
                cur_dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
                if EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut cur_dm) != 0
                {
                    let cur = DisplayModeCandidate {
                        width: cur_dm.dmPelsWidth,
                        height: cur_dm.dmPelsHeight,
                        bits_per_pel: cur_dm.dmBitsPerPel,
                        frequency_hz: cur_dm.dmDisplayFrequency,
                    };

                    let mut candidates = Vec::new();
                    let mut idx = 0u32;
                    loop {
                        let mut dm: DEVMODEW = std::mem::zeroed();
                        dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
                        if EnumDisplaySettingsW(std::ptr::null(), idx, &mut dm) == 0 {
                            break;
                        }
                        candidates.push(DisplayModeCandidate {
                            width: dm.dmPelsWidth,
                            height: dm.dmPelsHeight,
                            bits_per_pel: dm.dmBitsPerPel,
                            frequency_hz: dm.dmDisplayFrequency,
                        });
                        idx += 1;
                    }

                    if let Some(target_hz) = select_max_refresh_rate(cur, &candidates) {
                        let mut target_dm = cur_dm;
                        target_dm.dmFields = DM_DISPLAYFREQUENCY;
                        target_dm.dmDisplayFrequency = target_hz;

                        let test = ChangeDisplaySettingsExW(
                            std::ptr::null(),
                            &target_dm,
                            std::ptr::null_mut(),
                            CDS_TEST,
                            std::ptr::null(),
                        );
                        if test == DISP_CHANGE_SUCCESSFUL {
                            let apply = ChangeDisplaySettingsExW(
                                std::ptr::null(),
                                &target_dm,
                                std::ptr::null_mut(),
                                CDS_FULLSCREEN,
                                std::ptr::null(),
                            );
                            if apply == DISP_CHANGE_SUCCESSFUL {
                                res.original_hz = Some(cur.frequency_hz);
                                res.applied_hz = Some(target_hz);
                            }
                        }
                    }
                }
            }
        }

        res
    }

    pub fn restore_display_settings(&self, original_hz: Option<u32>, secondary_disabled: bool) -> bool {
        self.restore_display_settings_with_topology(original_hz, secondary_disabled, None)
    }

    pub fn restore_display_settings_with_topology(
        &self,
        original_hz: Option<u32>,
        secondary_disabled: bool,
        original_topology: Option<u32>,
    ) -> bool {
        self.restore_display_settings_detailed(original_hz, secondary_disabled, original_topology)
            .is_complete()
    }

    pub fn restore_display_settings_detailed(
        &self,
        original_hz: Option<u32>,
        secondary_disabled: bool,
        original_topology: Option<u32>,
    ) -> DisplayRestoreResult {
        let mut topology_restored = !secondary_disabled;
        if secondary_disabled {
            let topo = original_topology
                .map(|t| t & SDC_TOPOLOGY_SUPPLIED)
                .filter(|&t| t != 0)
                .unwrap_or(SDC_TOPOLOGY_EXTEND);
            let applied = unsafe {
                set_display_config(0, std::ptr::null(), 0, std::ptr::null(), topo | SDC_APPLY)
                    == Some(0)
            };
            if applied {
                topology_restored = true;
            } else if unsafe { count_available_display_targets() }.is_some_and(|n| n <= 1) {
                // Secondary monitor is physically disconnected; stop retrying.
                topology_restored = true;
            }
        }

        let hz_restored = match original_hz {
            None => true,
            Some(hz) => unsafe {
                let mut mode: DEVMODEW = std::mem::zeroed();
                mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
                if EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut mode) == 0 {
                    false
                } else if mode.dmDisplayFrequency == hz {
                    true
                } else {
                    mode.dmFields = DM_DISPLAYFREQUENCY;
                    mode.dmDisplayFrequency = hz;
                    ChangeDisplaySettingsExW(
                        std::ptr::null(),
                        &mode,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null(),
                    ) == DISP_CHANGE_SUCCESSFUL
                }
            },
        };

        DisplayRestoreResult {
            topology_restored,
            hz_restored,
        }
    }
}
