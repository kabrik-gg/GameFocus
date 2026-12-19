use std::collections::HashSet;
use std::sync::OnceLock;

use crate::models::AppRule;

pub struct ProtectedProcesses;

impl ProtectedProcesses {
    fn system_core() -> &'static HashSet<&'static str> {
        static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
        SET.get_or_init(|| {
            [
                "idle",
                "system",
                "registry",
                "smss",
                "csrss",
                "wininit",
                "winlogon",
                "services",
                "lsass",
                "svchost",
                "fontdrvhost",
                "dwm",
                "explorer",
                "sihost",
                "taskhostw",
                "ctfmon",
                "audiodg",
                "conhost",
                "openconsole",
                "shellexperiencehost",
                "startmenuexperiencehost",
                "searchhost",
                "searchindexer",
                "textinputhost",
                "runtimebroker",
                "dllhost",
                "securityhealthsystray",
                "securityhealthservice",
                "msmpeng",
                "nissrv",
                "wlanext",
                "spoolsv",
                "taskmgr",
                "applicationframehost",
                "systemsettings",
                "lockapp",
                "nvcontainer",
                "nvdisplay.container",
                "amdow",
                "amdrsserv",
                "radeonsoftware",
                "rtss",
                "msiafterburner",
                "presentmon",
            ]
            .into_iter()
            .collect()
        })
    }

    fn anti_cheat() -> &'static HashSet<&'static str> {
        static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
        SET.get_or_init(|| {
            [
                "easyanticheat",
                "easyanticheat_eos",
                "easyanticheat_x64",
                "easyanticheat_x86",
                "easyanticheat_launcher",
                "eac",
                "beservice",
                "bedaisy",
                "vgtray",
                "vgc",
                "vgk",
                "faceit",
                "faceitac",
                "faceitclient",
                "faceitservice",
                "eaanticheat.gameservice",
                "eaanticheat.gameservicelauncher",
                "pnkbstra",
                "pnkbstrb",
                "battleye",
                "beclient",
                "beclient_x64",
                "start_protected_game",
                "randgrid",
                "ricochet",
                "gameguard",
                "gamemon",
                "gamemon.des",
                "gamemon64",
                "gamemon64.des",
                "gamemondes",
                "npggnt",
                "npggnt.des",
                "npggntdes",
                "sguard64",
                "sguardsvc64",
                "xigncode",
            ]
            .into_iter()
            .collect()
        })
    }

    fn utility_prefixes() -> &'static [&'static str] {
        &[
            "unins",
            "setup",
            "redist",
            "vcredist",
            "vc_redist",
            "dxsetup",
            "crashhandler",
            "crashreporter",
            "unitycrashhandler",
            "ue4prereq",
            "ueprereq",
            "easyanticheat",
            "battleye",
            "beservice",
            "cleanup",
            "touchup",
            "activationui",
            "dotnet",
        ]
    }

    fn non_game_steam_app_ids() -> &'static HashSet<&'static str> {
        static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
        SET.get_or_init(|| {
            [
                "228980",  // Steamworks Common Redistributables
                "431960",  // Wallpaper Engine
                "993090",  // Lossless Scaling
                "629520",  // Soundpad
                "365670",  // Blender
                "431730",  // Aseprite
                "1070560", // Steam Linux Runtime
                "1391110",
                "1628350",
                "1493710", // Proton Experimental
            ]
            .into_iter()
            .collect()
        })
    }

    fn non_game_title_keywords() -> &'static [&'static str] {
        &[
            "redistributable",
            "steamworks common",
            "wallpaper engine",
            "lossless scaling",
            "proton ",
            "steam linux runtime",
            "dedicated server",
            "sdk",
        ]
    }

    pub fn is_hard_protected(process_name: &str) -> bool {
        let norm = AppRule::normalize_process_name(Some(process_name));
        if norm.is_empty() {
            return true;
        }
        Self::system_core().contains(norm.as_str()) || Self::anti_cheat().contains(norm.as_str())
    }

    pub fn is_utility_executable(process_name: &str) -> bool {
        let norm = AppRule::normalize_process_name(Some(process_name));
        if norm.is_empty() {
            return true;
        }
        Self::utility_prefixes()
            .iter()
            .any(|p| norm.starts_with(p))
    }

    fn safe_session0_background() -> &'static HashSet<&'static str> {
        static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
        SET.get_or_init(|| {
            [
                // Индексаторы и обработчики поиска
                "searchprotocolhost",
                "searchfilterhost",
                "everything",
                // Фоновые обновляторы и клиенты обновлений
                "officeclicktorun",
                "googleupdate",
                "googleupdater",
                "edgeupdate",
                "microsoftedgeupdate",
                "braveupdate",
                "adobearmservice",
                "adobeupdateservice",
                "armsvc",
                "dropboxupdate",
                "onedriveupdater",
                "lghub_updater",
                "maintenanceservice",
                "opera_autoupdate",
                "vivaldi_update_notifier",
                "eabackgroundservice",
                "eaupdater",
                "epicgameslauncherupdater",
                "jetbrains-toolbox",
                "adobedesktopservice",
                // RGB / подсветка и периферийные службы (без сервисов охлаждения/вентиляторов)
                "armourycrate.service",
                "rogliveservice",
                "lightingservice",
                "aac3572dramhal_x86",
                "aackingstondramhal_x64",
                "aackingstondramhal_x86",
                "extensioncardhal_x86",
                "sonixddrservice_x64",
                "icue.service",
                "corsair.service",
                "corsaircpuidservice",
                "razercentralservice",
                "razercortexservice",
                "razerappengine",
                "applemobiledeviceservice",
                "mdnsresponder",
            ]
            .into_iter()
            .collect()
        })
    }

    pub fn is_safe_throttleable_session0(process_name: &str) -> bool {
        let norm = AppRule::normalize_process_name(Some(process_name));
        if norm.is_empty() || Self::is_hard_protected(&norm) || Self::is_utility_executable(&norm)
        {
            return false;
        }
        Self::safe_session0_background().contains(norm.as_str())
    }

    pub fn is_default_disabled_steam_app(app_id: &str, name: &str) -> bool {
        if Self::non_game_steam_app_ids().contains(app_id) {
            return true;
        }
        let lower_name = name.to_lowercase();
        Self::non_game_title_keywords()
            .iter()
            .any(|k| lower_name.contains(k))
    }
}
