use gamefocus_core::models::ThemePreference;
use gamefocus_core::native::win32::reg_read_dword;
use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;

pub fn is_windows_dark_theme() -> bool {
    reg_read_dword(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    )
    .is_some_and(|v| v == 0)
}

pub fn resolve_theme_mode(pref: ThemePreference) -> &'static str {
    let dark = match pref {
        ThemePreference::Dark => true,
        ThemePreference::Light => false,
        ThemePreference::System => is_windows_dark_theme(),
    };
    if dark {
        "dark"
    } else {
        "light"
    }
}
