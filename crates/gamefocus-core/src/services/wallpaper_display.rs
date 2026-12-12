use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplaySettingsW, CDS_TEST, DEVMODEW, DISP_CHANGE_SUCCESSFUL,
    DM_DISPLAYFREQUENCY, ENUM_CURRENT_SETTINGS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS};

use crate::native::win32::{set_display_config, CREATE_NO_WINDOW};
use crate::services::process_controller::RunningProcessSnapshot;

const SDC_TOPOLOGY_INTERNAL: u32 = 0x0000_0001;
const SDC_TOPOLOGY_EXTEND: u32 = 0x0000_0004;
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
}

impl DisplayApplyResult {
    pub fn is_managed(&self) -> bool {
        self.applied_hz.is_some() || self.secondary_disabled
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayModeCandidate {
    pub width: u32,
    pub height: u32,
    pub bits_per_pel: u32,
    pub frequency_hz: u32,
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
                    let wp64 = dir.join("wallpaper64.exe");
                    let wp32 = dir.join("wallpaper32.exe");
                    if wp64.exists() {
                        result.wallpaper_engine_exe = Some(wp64.to_string_lossy().into_owned());
                    } else if wp32.exists() {
                        result.wallpaper_engine_exe = Some(wp32.to_string_lossy().into_owned());
                    } else {
                        result.wallpaper_engine_exe = Some(exe.to_string());
                    }
                }
            } else {
                result.wallpaper_engine_exe = Some(exe.to_string());
            }
        }

        if result.lively_exe.is_none() && matches!(norm.as_str(), "lively" | "lively.wpf") {
            let path = Path::new(exe);
            if let Some(dir) = path.parent() {
                let cu = dir.join("Livelycu.exe");
                if cu.exists() {
                    result.lively_exe = Some(cu.to_string_lossy().into_owned());
                } else {
                    result.lively_exe = Some(exe.to_string());
                }
            } else {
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

fn spawn_hidden(exe: &str, args: &[&str]) -> bool {
    Command::new(exe)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok()
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WallpaperDisplayService;

impl WallpaperDisplayService {
    pub fn pause_live_wallpapers(&self, running: &[RunningProcessSnapshot]) -> WallpaperPauseState {
        let detected = find_wallpaper_cli_targets(running);
        let mut applied = WallpaperPauseState::default();

        if let Some(ref we) = detected.wallpaper_engine_exe {
            if spawn_hidden(we, &["-control", "pause"]) {
                applied.wallpaper_engine_exe = Some(we.clone());
            }
        }
        if let Some(ref lively) = detected.lively_exe {
            if spawn_hidden(lively, &["app", "--pause", "true"]) {
                applied.lively_exe = Some(lively.clone());
            }
        }
        applied
    }

    pub fn resume_live_wallpapers(&self, state: &WallpaperPauseState) {
        if let Some(ref we) = state.wallpaper_engine_exe {
            let _ = spawn_hidden(we, &["-control", "play"]);
        }
        if let Some(ref lively) = state.lively_exe {
            let _ = spawn_hidden(lively, &["app", "--pause", "false"]);
        }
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
                    if let Some(0) = set_display_config(
                        0,
                        std::ptr::null(),
                        0,
                        std::ptr::null(),
                        SDC_TOPOLOGY_INTERNAL | SDC_APPLY,
                    ) {
                        res.secondary_disabled = true;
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
                                0,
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

    pub fn restore_display_settings(&self, original_hz: Option<u32>, secondary_disabled: bool) {
        if secondary_disabled {
            unsafe {
                let _ = set_display_config(
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    SDC_TOPOLOGY_EXTEND | SDC_APPLY,
                );
            }
        }

        if let Some(hz) = original_hz {
            unsafe {
                let mut cur_dm: DEVMODEW = std::mem::zeroed();
                cur_dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
                if EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut cur_dm) != 0
                {
                    if cur_dm.dmDisplayFrequency != hz {
                        cur_dm.dmFields = DM_DISPLAYFREQUENCY;
                        cur_dm.dmDisplayFrequency = hz;
                        let _ = ChangeDisplaySettingsExW(
                            std::ptr::null(),
                            &cur_dm,
                            std::ptr::null_mut(),
                            0,
                            std::ptr::null(),
                        );
                    }
                }
            }
        }
    }
}
