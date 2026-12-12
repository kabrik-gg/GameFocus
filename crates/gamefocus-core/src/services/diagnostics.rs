use serde::Serialize;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

use crate::native::win32::{
    nt_query_timer_resolution, power_get_active_scheme, power_read_ac_value_index, reg_read_dword,
    GuidRaw,
};
use crate::services::power_plan::PowerPlanService;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticCheckItem {
    pub id: String,
    pub title: String,
    pub status: String,
    pub current_value: String,
    pub recommendation: String,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDiagnosticsService;

impl SystemDiagnosticsService {
    pub fn run_all(&self, power_plan_service: &PowerPlanService) -> Vec<DiagnosticCheckItem> {
        let mut checks = Vec::new();

        // 1. Windows Game Mode
        let gm = reg_read_dword(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\GameBar",
            "AutoGameModeEnabled",
        );
        checks.push(match gm {
            Some(0) => DiagnosticCheckItem {
                id: "game_mode".to_string(),
                title: "Игровой режим Windows (Game Mode)".to_string(),
                status: "warn".to_string(),
                current_value: "Выключен".to_string(),
                recommendation: "Включите в Параметрах Windows → Игры → Игровой режим для корректного планировщика потоков.".to_string(),
            },
            _ => DiagnosticCheckItem {
                id: "game_mode".to_string(),
                title: "Игровой режим Windows (Game Mode)".to_string(),
                status: "ok".to_string(),
                current_value: "Включён".to_string(),
                recommendation: "Состояние оптимально.".to_string(),
            },
        });

        // 2. HAGS (Hardware-accelerated GPU scheduling)
        let hags = reg_read_dword(
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers",
            "HwSchMode",
        );
        checks.push(if hags == Some(2) {
            DiagnosticCheckItem {
                id: "hags".to_string(),
                title: "Аппаратное планирование GPU (HAGS)".to_string(),
                status: "ok".to_string(),
                current_value: "Включено (HwSchMode = 2)".to_string(),
                recommendation: "Нужно для Frame Generation и снижает задержку рендера на современных GPU.".to_string(),
            }
        } else {
            DiagnosticCheckItem {
                id: "hags".to_string(),
                title: "Аппаратное планирование GPU (HAGS)".to_string(),
                status: "info".to_string(),
                current_value: "Выключено".to_string(),
                recommendation: "На видеокартах RTX/RX последних поколений включение в Параметрах графики Windows может снизить задержку ввода.".to_string(),
            }
        });

        // 3. VBS / HVCI (Core Isolation Memory Integrity)
        let hvci = reg_read_dword(
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity",
            "Enabled",
        );
        checks.push(if hvci == Some(1) {
            DiagnosticCheckItem {
                id: "vbs_hvci".to_string(),
                title: "Изоляция ядра / VBS (Memory Integrity)".to_string(),
                status: "warn".to_string(),
                current_value: "Включена".to_string(),
                recommendation: "HVCI защищает ядро, но в CPU-зависимых играх отнимает 5–10% FPS. Если приоритет — игры, можно отключить в Безопасности Windows.".to_string(),
            }
        } else {
            DiagnosticCheckItem {
                id: "vbs_hvci".to_string(),
                title: "Изоляция ядра / VBS (Memory Integrity)".to_string(),
                status: "ok".to_string(),
                current_value: "Отключена".to_string(),
                recommendation: "Накладных расходов гипервизора на FPS нет.".to_string(),
            }
        });

        // 4. MPO (Multiplane Overlay)
        let mpo = reg_read_dword(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\Dwm",
            "OverlayTestMode",
        );
        checks.push(if mpo == Some(5) {
            DiagnosticCheckItem {
                id: "mpo".to_string(),
                title: "Multiplane Overlay (MPO)".to_string(),
                status: "info".to_string(),
                current_value: "Отключён (OverlayTestMode = 5)".to_string(),
                recommendation: "Отключён вручную. Помогает при статтерах или мерцании в borderless на старых драйверах, но чуть повышает нагрузку на DWM.".to_string(),
            }
        } else {
            DiagnosticCheckItem {
                id: "mpo".to_string(),
                title: "Multiplane Overlay (MPO)".to_string(),
                status: "ok".to_string(),
                current_value: "Включён (по умолчанию)".to_string(),
                recommendation: "Снижает задержку вывода кадров в оконном/borderless режиме.".to_string(),
            }
        });

        // 5. Game DVR / Background Recording
        let dvr1 = reg_read_dword(
            HKEY_CURRENT_USER,
            r"System\GameConfigStore",
            "GameDVR_Enabled",
        );
        let dvr2 = reg_read_dword(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\GameDVR",
            "AppCaptureEnabled",
        );
        checks.push(if dvr1 == Some(1) || dvr2 == Some(1) {
            DiagnosticCheckItem {
                id: "game_dvr".to_string(),
                title: "Фоновая запись Xbox Game Bar (Game DVR)".to_string(),
                status: "warn".to_string(),
                current_value: "Активна".to_string(),
                recommendation: "Постоянная запись клипов тратит GPU-энкодер и RAM. Отключите «Запись в фоновом режиме» в Параметрах Xbox Game Bar.".to_string(),
            }
        } else {
            DiagnosticCheckItem {
                id: "game_dvr".to_string(),
                title: "Фоновая запись Xbox Game Bar (Game DVR)".to_string(),
                status: "ok".to_string(),
                current_value: "Отключена".to_string(),
                recommendation: "Фоновый видеозахват не нагружает систему.".to_string(),
            }
        });

        // 6. Active Power Plan
        let plans = power_plan_service.get_available_plans();
        let active_plan = plans.into_iter().find(|p| p.is_active);
        let (pp_status, pp_val, pp_rec) = match active_plan {
            Some(p) => {
                let g = p.guid_string.to_lowercase();
                if g.starts_with("a1841308") {
                    (
                        "warn",
                        p.name,
                        "Активна схема «Экономия энергии»: частоты CPU сильно зажаты. Переключитесь на «Сбалансированную» или «Высокую производительность».",
                    )
                } else if g.starts_with("8c5e7fda") || g.starts_with("e9a42b02") {
                    (
                        "ok",
                        p.name,
                        "Используется производительная схема питания.",
                    )
                } else {
                    (
                        "info",
                        p.name,
                        "Для игр с чувствительным frame-time можно включить автопереключение схемы питания в настройках GameFocus.",
                    )
                }
            }
            None => (
                "info",
                "Не определена".to_string(),
                "Не удалось прочитать текущую схему электропитания Windows.",
            ),
        };
        checks.push(DiagnosticCheckItem {
            id: "power_plan".to_string(),
            title: "Схема электропитания Windows".to_string(),
            status: pp_status.to_string(),
            current_value: pp_val,
            recommendation: pp_rec.to_string(),
        });

        // 7. System Timer Resolution
        let timer_info = unsafe { nt_query_timer_resolution() };
        checks.push(match timer_info {
            Some((max_coarse, min_fine, cur)) => {
                let cur_ms = (cur as f64) / 10_000.0;
                let min_ms = (min_fine as f64) / 10_000.0;
                let max_ms = (max_coarse as f64) / 10_000.0;
                DiagnosticCheckItem {
                    id: "timer_resolution".to_string(),
                    title: "Разрешение системного таймера".to_string(),
                    status: if cur_ms <= 1.05 { "ok" } else { "info" }.to_string(),
                    current_value: format!(
                        "{:.2} мс (диапазон {:.2}–{:.1} мс)",
                        cur_ms, min_ms, max_ms
                    ),
                    recommendation: if cur_ms <= 1.05 {
                        "Таймер уже на высокой точности."
                    } else {
                        "Во время игры GameFocus автоматически переведёт таймер в 0.5 мс (опция «Высокое разрешение таймера»)."
                    }
                    .to_string(),
                }
            }
            None => DiagnosticCheckItem {
                id: "timer_resolution".to_string(),
                title: "Разрешение системного таймера".to_string(),
                status: "info".to_string(),
                current_value: "Недоступно".to_string(),
                recommendation: "Не удалось запросить NtQueryTimerResolution.".to_string(),
            },
        });

        // 8. USB Selective Suspend & PCIe ASPM (Active AC scheme)
        let usb_pcie = unsafe {
            power_get_active_scheme().map(|scheme| {
                let usb_sub = GuidRaw::parse("2a737441-1930-4402-8d77-b2bebba308a3").unwrap();
                let usb_set = GuidRaw::parse("48e6b7a6-50f5-4782-a5d4-53bb8f07e226").unwrap();
                let pcie_sub = GuidRaw::parse("501a4d13-42af-4429-9fd1-a8218c268e20").unwrap();
                let pcie_set = GuidRaw::parse("ee12f906-d277-404b-b6da-e5fa1a576df5").unwrap();
                let usb = power_read_ac_value_index(&scheme, &usb_sub, &usb_set);
                let pcie = power_read_ac_value_index(&scheme, &pcie_sub, &pcie_set);
                (usb, pcie)
            })
        };
        checks.push(match usb_pcie {
            Some((usb, pcie)) => {
                let usb_txt = match usb {
                    Some(0) => "USB: выкл.",
                    Some(_) => "USB: вкл.",
                    None => "USB: н/д",
                };
                let pcie_txt = match pcie {
                    Some(0) => "PCIe ASPM: выкл.",
                    Some(1) => "PCIe ASPM: среднее",
                    Some(_) => "PCIe ASPM: макс.",
                    None => "PCIe ASPM: н/д",
                };
                let any_saving = usb.is_some_and(|v| v > 0) || pcie.is_some_and(|v| v > 0);
                DiagnosticCheckItem {
                    id: "usb_pcie_pm".to_string(),
                    title: "Энергосбережение USB и PCIe Link State (AC)".to_string(),
                    status: if any_saving { "warn" } else { "ok" }.to_string(),
                    current_value: format!("{} · {}", usb_txt, pcie_txt),
                    recommendation: if any_saving {
                        "При питании от сети отключение USB Selective Suspend и PCIe Link State Power Management снижает микро-задержки периферии и GPU.".to_string()
                    } else {
                        "Энергосбережение портов отключено для минимальной задержки.".to_string()
                    },
                }
            }
            None => DiagnosticCheckItem {
                id: "usb_pcie_pm".to_string(),
                title: "Энергосбережение USB и PCIe Link State (AC)".to_string(),
                status: "info".to_string(),
                current_value: "Не определено".to_string(),
                recommendation: "Проверьте параметры в «Управление электропитанием» Windows.".to_string(),
            },
        });

        checks
    }
}
