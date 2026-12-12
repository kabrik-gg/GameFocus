use std::fs;
use std::sync::OnceLock;

use egui::{Color32, FontData, FontDefinitions, FontFamily, Rounding, Stroke, Visuals};
use gamefocus_core::models::ThemePreference;
use gamefocus_core::native::win32::{reg_read_dword, to_wide_null};
use windows_sys::Win32::Foundation::{HANDLE, HWND};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;

#[derive(Debug, Clone)]
pub struct AppPalette {
    pub is_dark: bool,
    pub bg_window: Color32,
    pub bg_sidebar: Color32,
    pub bg_surface: Color32,
    pub bg_surface_alt: Color32,
    pub bg_control: Color32,
    pub bg_control_hover: Color32,
    pub bg_nav_selected: Color32,
    pub bg_data_grid_alt_row: Color32,
    pub border_subtle: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_strong: Color32,
    pub accent: Color32,
    pub accent_fg: Color32,
    pub status_idle: Color32,
    pub status_active: Color32,
    pub status_paused: Color32,
    pub status_warning: Color32,
}

impl AppPalette {
    pub fn resolve(pref: ThemePreference) -> Self {
        let is_dark = match pref {
            ThemePreference::Dark => true,
            ThemePreference::Light => false,
            ThemePreference::System => read_windows_apps_use_dark_theme(),
        };

        let accent = resolve_accent_color(is_dark);
        let accent_fg = readable_foreground(accent);

        if is_dark {
            Self {
                is_dark: true,
                bg_window: rgb(0x28, 0x28, 0x29),
                bg_sidebar: rgb(0x20, 0x20, 0x21),
                bg_surface: rgb(0x30, 0x30, 0x32),
                bg_surface_alt: rgb(0x26, 0x26, 0x28),
                bg_control: rgb(0x36, 0x36, 0x39),
                bg_control_hover: rgb(0x42, 0x42, 0x46),
                bg_nav_selected: rgb(0x34, 0x34, 0x38),
                bg_data_grid_alt_row: rgb(0x30, 0x30, 0x33),
                border_subtle: rgb(0x44, 0x44, 0x49),
                text_primary: rgb(0xF4, 0xF4, 0xF6),
                text_secondary: rgb(0xBD, 0xBD, 0xC4),
                text_strong: Color32::WHITE,
                accent,
                accent_fg,
                status_idle: rgb(0x3B, 0x82, 0xF6),
                status_active: rgb(0x22, 0xC5, 0x5E),
                status_paused: rgb(0x94, 0xA3, 0xB8),
                status_warning: rgb(0xF5, 0x9E, 0x0B),
            }
        } else {
            Self {
                is_dark: false,
                bg_window: rgb(0xF3, 0xF3, 0xF3),
                bg_sidebar: rgb(0xEB, 0xEB, 0xEB),
                bg_surface: rgb(0xFF, 0xFF, 0xFF),
                bg_surface_alt: rgb(0xF8, 0xF8, 0xF8),
                bg_control: rgb(0xFF, 0xFF, 0xFF),
                bg_control_hover: rgb(0xF5, 0xF5, 0xF5),
                bg_nav_selected: rgb(0xDC, 0xDC, 0xDC),
                bg_data_grid_alt_row: rgb(0xFA, 0xFA, 0xFA),
                border_subtle: rgb(0xDF, 0xDF, 0xDF),
                text_primary: rgb(0x1A, 0x1A, 0x1A),
                text_secondary: rgb(0x5F, 0x5F, 0x5F),
                text_strong: Color32::BLACK,
                accent,
                accent_fg,
                status_idle: rgb(0x3B, 0x82, 0xF6),
                status_active: rgb(0x16, 0xA3, 0x4A),
                status_paused: rgb(0x64, 0x74, 0x8B),
                status_warning: rgb(0xD9, 0x77, 0x06),
            }
        }
    }

    pub fn apply_to_egui(&self, ctx: &egui::Context) {
        let mut visuals = if self.is_dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };

        visuals.panel_fill = self.bg_window;
        visuals.window_fill = self.bg_surface;
        visuals.extreme_bg_color = self.bg_control;
        visuals.faint_bg_color = self.bg_data_grid_alt_row;
        visuals.code_bg_color = self.bg_control;
        visuals.override_text_color = Some(self.text_primary);
        visuals.selection.bg_fill = self.accent;
        visuals.selection.stroke = Stroke::new(1.0_f32, self.accent_fg);
        visuals.window_stroke = Stroke::new(1.0_f32, self.border_subtle);
        visuals.window_rounding = Rounding::same(8.0);

        visuals.widgets.noninteractive.bg_fill = self.bg_surface;
        visuals.widgets.noninteractive.weak_bg_fill = self.bg_surface;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, self.border_subtle);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, self.text_primary);
        visuals.widgets.noninteractive.rounding = Rounding::same(6.0);

        visuals.widgets.inactive.bg_fill = self.bg_control;
        visuals.widgets.inactive.weak_bg_fill = self.bg_control;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, self.border_subtle);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, self.text_primary);
        visuals.widgets.inactive.rounding = Rounding::same(5.0);

        visuals.widgets.hovered.bg_fill = self.bg_control_hover;
        visuals.widgets.hovered.weak_bg_fill = self.bg_control_hover;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, self.accent);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, self.text_strong);
        visuals.widgets.hovered.rounding = Rounding::same(5.0);

        visuals.widgets.active.bg_fill = self.bg_nav_selected;
        visuals.widgets.active.weak_bg_fill = self.bg_nav_selected;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, self.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, self.text_strong);
        visuals.widgets.active.rounding = Rounding::same(5.0);

        visuals.widgets.open.bg_fill = self.bg_surface;
        visuals.widgets.open.weak_bg_fill = self.bg_surface;
        visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, self.accent);
        visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, self.text_primary);

        let mut style = (*ctx.style()).clone();
        style.visuals = visuals;
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.interact_size.y = 26.0;
        ctx.set_style(style);
    }
}

pub fn install_windows_cyrillic_fonts(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        r"C:\Windows\Fonts\tahoma.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = fs::read(path) {
            let mut fonts = FontDefinitions::default();
            fonts
                .font_data
                .insert("win_ui".to_owned(), FontData::from_owned(bytes).into());
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "win_ui".to_owned());
            if let Ok(mono) = fs::read(r"C:\Windows\Fonts\consola.ttf") {
                fonts
                    .font_data
                    .insert("win_mono".to_owned(), FontData::from_owned(mono).into());
                fonts
                    .families
                    .entry(FontFamily::Monospace)
                    .or_default()
                    .insert(0, "win_mono".to_owned());
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
}

pub fn apply_dwm_dark_titlebar(hwnd: HWND, dark: bool) {
    if hwnd.is_null() {
        return;
    }
    type DwmSetAttrFn = unsafe extern "system" fn(HWND, u32, *const i32, u32) -> i32;
    static DWM_FN: OnceLock<Option<DwmSetAttrFn>> = OnceLock::new();
    let f = DWM_FN.get_or_init(|| unsafe {
        let name = to_wide_null("dwmapi.dll");
        let hmod = LoadLibraryW(name.as_ptr());
        if hmod.is_null() {
            return None;
        }
        let proc = GetProcAddress(hmod, b"DwmSetWindowAttribute\0".as_ptr());
        proc.map(|p| std::mem::transmute(p))
    });
    if let Some(func) = f {
        let val: i32 = if dark { 1 } else { 0 };
        unsafe {
            let _ = func(hwnd, 20, &val as *const i32, 4);
        }
    }
    let _ = HANDLE::default();
}

fn read_windows_apps_use_dark_theme() -> bool {
    reg_read_dword(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    )
    .is_some_and(|v| v == 0)
}

fn resolve_accent_color(dark_theme: bool) -> Color32 {
    if let Some(abgr) = reg_read_dword(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\DWM",
        "AccentColor",
    ) {
        let r = (abgr & 0xFF) as u8;
        let g = ((abgr >> 8) & 0xFF) as u8;
        let b = ((abgr >> 16) & 0xFF) as u8;
        let a = ((abgr >> 24) & 0xFF) as u8;
        if a > 0 && !(r == g && g == b && (r < 20 || r > 235)) {
            let luma = 0.299 * (r as f64) + 0.587 * (g as f64) + 0.114 * (b as f64);
            let c = rgb(r, g, b);
            if dark_theme && luma < 90.0 {
                return adjust_brightness(c, 0.28);
            }
            if !dark_theme && luma > 200.0 {
                return adjust_brightness(c, -0.25);
            }
            return c;
        }
    }

    if dark_theme {
        rgb(0x4C, 0xC2, 0xFF)
    } else {
        rgb(0x00, 0x67, 0xC0)
    }
}

fn adjust_brightness(c: Color32, delta: f64) -> Color32 {
    let shift = |ch: u8| -> u8 {
        let f = ch as f64;
        let adj = if delta >= 0.0 {
            f + (255.0 - f) * delta
        } else {
            f * (1.0 + delta)
        };
        adj.round().clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(shift(c.r()), shift(c.g()), shift(c.b()))
}

fn readable_foreground(bg: Color32) -> Color32 {
    let luma = 0.299 * (bg.r() as f64) + 0.587 * (bg.g() as f64) + 0.114 * (bg.b() as f64);
    if luma > 165.0 {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}

#[inline]
pub const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}
