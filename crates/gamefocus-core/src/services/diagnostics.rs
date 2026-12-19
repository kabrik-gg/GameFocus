use serde::Serialize;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

use crate::native::win32::{
    nt_query_timer_resolution, power_get_active_scheme, power_read_ac_value_index,
    power_set_active_scheme, power_write_ac_value_index, reg_delete_value, reg_read_dword,
    reg_write_dword, GuidRaw,
};
use crate::services::power_plan::PowerPlanService;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticAction {
    pub action_id: String,
    pub enable: bool,
    pub label: String,
    pub requires_reboot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticCheckItem {
    pub id: String,
    pub title: String,
    pub status: String,
    pub current_value: String,
    pub recommendation: String,
    pub actions: Vec<DiagnosticAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticApplyOutcome {
    pub ok: bool,
    pub message: String,
    pub requires_reboot: bool,
}

fn action(action_id: &str, enable: bool, label: &str, requires_reboot: bool) -> DiagnosticAction {
    DiagnosticAction {
        action_id: action_id.to_string(),
        enable,
        label: label.to_string(),
        requires_reboot,
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDiagnosticsService;

impl SystemDiagnosticsService {
    pub fn run_all(&self, power_plan_service: &PowerPlanService) -> Vec<DiagnosticCheckItem> {
        self.run_all_with_timer_flag(power_plan_service, true)
    }

    pub fn run_all_with_timer_flag(
        &self,
        power_plan_service: &PowerPlanService,
        high_timer_in_game_enabled: bool,
    ) -> Vec<DiagnosticCheckItem> {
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
                recommendation: "Включите для корректного приоритета потоков игры.".to_string(),
                actions: vec![action("game_mode", true, "Включить", false)],
            },
            _ => DiagnosticCheckItem {
                id: "game_mode".to_string(),
                title: "Игровой режим Windows (Game Mode)".to_string(),
                status: "ok".to_string(),
                current_value: "Включён".to_string(),
                recommendation: "Состояние оптимально.".to_string(),
                actions: vec![action("game_mode", false, "Выключить", false)],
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
                actions: vec![action("hags", false, "Выключить", true)],
            }
        } else {
            DiagnosticCheckItem {
                id: "hags".to_string(),
                title: "Аппаратное планирование GPU (HAGS)".to_string(),
                status: "info".to_string(),
                current_value: "Выключено".to_string(),
                recommendation: "На видеокартах RTX/RX последних поколений включение снижает задержку ввода.".to_string(),
                actions: vec![action("hags", true, "Включить", true)],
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
                recommendation: "HVCI отнимает 5–10% FPS в CPU-зависимых играх.".to_string(),
                actions: vec![action("vbs_hvci", false, "Выключить", true)],
            }
        } else {
            DiagnosticCheckItem {
                id: "vbs_hvci".to_string(),
                title: "Изоляция ядра / VBS (Memory Integrity)".to_string(),
                status: "ok".to_string(),
                current_value: "Отключена".to_string(),
                recommendation: "Накладных расходов гипервизора на FPS нет.".to_string(),
                actions: vec![action("vbs_hvci", true, "Включить", true)],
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
                recommendation: "Отключён вручную. Помогает при статтерах в borderless на старых драйверах.".to_string(),
                actions: vec![action("mpo", true, "Включить", true)],
            }
        } else {
            DiagnosticCheckItem {
                id: "mpo".to_string(),
                title: "Multiplane Overlay (MPO)".to_string(),
                status: "ok".to_string(),
                current_value: "Включён (по умолчанию)".to_string(),
                recommendation: "Снижает задержку вывода кадров в оконном/borderless режиме.".to_string(),
                actions: vec![action("mpo", false, "Отключить", true)],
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
                recommendation: "Постоянная запись клипов тратит GPU-энкодер и RAM.".to_string(),
                actions: vec![action("game_dvr", false, "Отключить", false)],
            }
        } else {
            DiagnosticCheckItem {
                id: "game_dvr".to_string(),
                title: "Фоновая запись Xbox Game Bar (Game DVR)".to_string(),
                status: "ok".to_string(),
                current_value: "Отключена".to_string(),
                recommendation: "Фоновый видеозахват не нагружает систему.".to_string(),
                actions: vec![action("game_dvr", true, "Включить", false)],
            }
        });

        // 6. Active Power Plan
        let plans = power_plan_service.get_available_plans();
        let has_perf_plan = plans.iter().any(|p| {
            let g = p.guid_string.to_lowercase();
            g.starts_with("e9a42b02") || g.starts_with("8c5e7fda")
        });
        let active_plan = plans.into_iter().find(|p| p.is_active);
        let (pp_status, pp_val, pp_rec, pp_actions) = match active_plan {
            Some(p) => {
                let g = p.guid_string.to_lowercase();
                if g.starts_with("a1841308") {
                    (
                        "warn",
                        p.name,
                        "Активна схема «Экономия энергии»: частоты CPU зажаты.",
                        vec![action("power_plan", true, "Высокая произв.", false)],
                    )
                } else if g.starts_with("8c5e7fda") || g.starts_with("e9a42b02") {
                    (
                        "ok",
                        p.name,
                        "Используется производительная схема питания.",
                        vec![action("power_plan", false, "Сбалансированная", false)],
                    )
                } else if !has_perf_plan && g.starts_with("381b4222") {
                    (
                        "ok",
                        p.name,
                        "Modern Standby (S0ix): производительность управляется через сбалансированную схему и режим питания Windows.",
                        Vec::new(),
                    )
                } else {
                    (
                        "info",
                        p.name,
                        "Для стабильного frame-time можно переключить на высокую производительность.",
                        vec![action("power_plan", true, "Высокая произв.", false)],
                    )
                }
            }
            None => (
                "info",
                "Не определена".to_string(),
                "Не удалось прочитать текущую схему электропитания Windows.",
                vec![action("power_plan", true, "Высокая произв.", false)],
            ),
        };
        checks.push(DiagnosticCheckItem {
            id: "power_plan".to_string(),
            title: "Схема электропитания Windows".to_string(),
            status: pp_status.to_string(),
            current_value: pp_val,
            recommendation: pp_rec.to_string(),
            actions: pp_actions,
        });

        // 7. System Timer Resolution
        let timer_info = unsafe { nt_query_timer_resolution() };
        let timer_action = if high_timer_in_game_enabled {
            action("timer_resolution", false, "0.5 мс в играх: Выкл.", false)
        } else {
            action("timer_resolution", true, "0.5 мс в играх: Вкл.", false)
        };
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
                    recommendation: if high_timer_in_game_enabled {
                        "GameFocus автоматически включает 0.5 мс во время игры."
                    } else {
                        "Автопереключение 0.5 мс в играх отключено в настройках GameFocus."
                    }
                    .to_string(),
                    actions: vec![timer_action],
                }
            }
            None => DiagnosticCheckItem {
                id: "timer_resolution".to_string(),
                title: "Разрешение системного таймера".to_string(),
                status: "info".to_string(),
                current_value: "Недоступно".to_string(),
                recommendation: "Не удалось запросить NtQueryTimerResolution.".to_string(),
                actions: vec![timer_action],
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
                let mut actions = Vec::new();
                if let Some(u) = usb {
                    actions.push(if u > 0 {
                        action("usb_suspend", false, "USB: Выкл.", false)
                    } else {
                        action("usb_suspend", true, "USB: Вкл.", false)
                    });
                }
                if let Some(p) = pcie {
                    actions.push(if p > 0 {
                        action("pcie_aspm", false, "PCIe ASPM: Выкл.", false)
                    } else {
                        action("pcie_aspm", true, "PCIe ASPM: Вкл.", false)
                    });
                }
                DiagnosticCheckItem {
                    id: "usb_pcie_pm".to_string(),
                    title: "Энергосбережение USB и PCIe Link State (AC)".to_string(),
                    status: if any_saving { "warn" } else { "ok" }.to_string(),
                    current_value: format!("{} · {}", usb_txt, pcie_txt),
                    recommendation: if any_saving {
                        "Отключение USB Selective Suspend и PCIe ASPM от сети снижает микро-задержки периферии и GPU.".to_string()
                    } else {
                        "Энергосбережение портов отключено для минимальной задержки.".to_string()
                    },
                    actions,
                }
            }
            None => DiagnosticCheckItem {
                id: "usb_pcie_pm".to_string(),
                title: "Энергосбережение USB и PCIe Link State (AC)".to_string(),
                status: "info".to_string(),
                current_value: "Не определено".to_string(),
                recommendation: "Проверьте параметры в «Управление электропитанием» Windows.".to_string(),
                actions: Vec::new(),
            },
        });

        checks
    }

    pub fn apply_action(
        &self,
        action_id: &str,
        enable: bool,
        power_plan_service: &PowerPlanService,
    ) -> DiagnosticApplyOutcome {
        match action_id {
            "game_mode" => {
                let ok = reg_write_dword(
                    HKEY_CURRENT_USER,
                    r"Software\Microsoft\GameBar",
                    "AutoGameModeEnabled",
                    u32::from(enable),
                );
                DiagnosticApplyOutcome {
                    ok,
                    message: if ok {
                        if enable {
                            "Игровой режим Windows включён".to_string()
                        } else {
                            "Игровой режим Windows выключен".to_string()
                        }
                    } else {
                        "Не удалось изменить параметр Game Mode".to_string()
                    },
                    requires_reboot: false,
                }
            }
            "hags" => {
                let ok = reg_write_dword(
                    HKEY_LOCAL_MACHINE,
                    r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers",
                    "HwSchMode",
                    if enable { 2 } else { 1 },
                );
                DiagnosticApplyOutcome {
                    ok,
                    message: if ok {
                        if enable {
                            "HAGS включён (потребуется перезагрузка ПК)".to_string()
                        } else {
                            "HAGS выключен (потребуется перезагрузка ПК)".to_string()
                        }
                    } else {
                        "Нужны права администратора для изменения HAGS".to_string()
                    },
                    requires_reboot: ok,
                }
            }
            "vbs_hvci" => {
                let ok = reg_write_dword(
                    HKEY_LOCAL_MACHINE,
                    r"SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity",
                    "Enabled",
                    u32::from(enable),
                );
                DiagnosticApplyOutcome {
                    ok,
                    message: if ok {
                        if enable {
                            "Изоляция ядра (HVCI) включена (потребуется перезагрузка ПК)".to_string()
                        } else {
                            "Изоляция ядра (HVCI) отключена (потребуется перезагрузка ПК)".to_string()
                        }
                    } else {
                        "Нужны права администратора для изменения HVCI".to_string()
                    },
                    requires_reboot: ok,
                }
            }
            "mpo" => {
                let ok = if enable {
                    reg_delete_value(
                        HKEY_LOCAL_MACHINE,
                        r"SOFTWARE\Microsoft\Windows\Dwm",
                        "OverlayTestMode",
                    )
                } else {
                    reg_write_dword(
                        HKEY_LOCAL_MACHINE,
                        r"SOFTWARE\Microsoft\Windows\Dwm",
                        "OverlayTestMode",
                        5,
                    )
                };
                DiagnosticApplyOutcome {
                    ok,
                    message: if ok {
                        if enable {
                            "Multiplane Overlay (MPO) включён (потребуется перезагрузка ПК)".to_string()
                        } else {
                            "Multiplane Overlay (MPO) отключён (потребуется перезагрузка ПК)".to_string()
                        }
                    } else {
                        "Нужны права администратора для изменения MPO".to_string()
                    },
                    requires_reboot: ok,
                }
            }
            "game_dvr" => {
                let v = u32::from(enable);
                let ok1 = reg_write_dword(
                    HKEY_CURRENT_USER,
                    r"System\GameConfigStore",
                    "GameDVR_Enabled",
                    v,
                );
                let ok2 = reg_write_dword(
                    HKEY_CURRENT_USER,
                    r"Software\Microsoft\Windows\CurrentVersion\GameDVR",
                    "AppCaptureEnabled",
                    v,
                );
                let ok = ok1 && ok2;
                DiagnosticApplyOutcome {
                    ok,
                    message: if ok {
                        if enable {
                            "Фоновая запись Game DVR включена".to_string()
                        } else {
                            "Фоновая запись Game DVR отключена".to_string()
                        }
                    } else {
                        "Не удалось обновить параметры Game DVR".to_string()
                    },
                    requires_reboot: false,
                }
            }
            "power_plan" => {
                let plans = power_plan_service.get_available_plans();
                let target = if enable {
                    plans
                        .iter()
                        .find(|p| p.guid_string.to_lowercase().starts_with("e9a42b02"))
                        .or_else(|| {
                            plans
                                .iter()
                                .find(|p| p.guid_string.to_lowercase().starts_with("8c5e7fda"))
                        })
                        .map(|p| p.guid_string.clone())
                        .unwrap_or_else(|| "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c".to_string())
                } else {
                    plans
                        .iter()
                        .find(|p| p.guid_string.to_lowercase().starts_with("381b4222"))
                        .map(|p| p.guid_string.clone())
                        .unwrap_or_else(|| "381b4222-f694-41f0-9685-ff5bb260df2e".to_string())
                };
                let ok = power_plan_service.set_active_plan(&target);
                DiagnosticApplyOutcome {
                    ok,
                    message: if ok {
                        if enable {
                            "Включена производительная схема питания".to_string()
                        } else {
                            "Включена сбалансированная схема питания".to_string()
                        }
                    } else {
                        "Не удалось переключить схему электропитания".to_string()
                    },
                    requires_reboot: false,
                }
            }
            "usb_suspend" => {
                let ok = unsafe {
                    if let Some(scheme) = power_get_active_scheme() {
                        let sub = GuidRaw::parse("2a737441-1930-4402-8d77-b2bebba308a3").unwrap();
                        let set = GuidRaw::parse("48e6b7a6-50f5-4782-a5d4-53bb8f07e226").unwrap();
                        power_write_ac_value_index(&scheme, &sub, &set, u32::from(enable))
                            && power_set_active_scheme(&scheme)
                    } else {
                        false
                    }
                };
                DiagnosticApplyOutcome {
                    ok,
                    message: if ok {
                        if enable {
                            "USB Selective Suspend (от сети) включён".to_string()
                        } else {
                            "USB Selective Suspend (от сети) отключён".to_string()
                        }
                    } else {
                        "Нужны права администратора для настройки USB-питания".to_string()
                    },
                    requires_reboot: false,
                }
            }
            "pcie_aspm" => {
                let ok = unsafe {
                    if let Some(scheme) = power_get_active_scheme() {
                        let sub = GuidRaw::parse("501a4d13-42af-4429-9fd1-a8218c268e20").unwrap();
                        let set = GuidRaw::parse("ee12f906-d277-404b-b6da-e5fa1a576df5").unwrap();
                        power_write_ac_value_index(&scheme, &sub, &set, u32::from(enable))
                            && power_set_active_scheme(&scheme)
                    } else {
                        false
                    }
                };
                DiagnosticApplyOutcome {
                    ok,
                    message: if ok {
                        if enable {
                            "PCIe Link State Power Management (от сети) включён".to_string()
                        } else {
                            "PCIe Link State Power Management (от сети) отключён".to_string()
                        }
                    } else {
                        "Нужны права администратора для настройки PCIe ASPM".to_string()
                    },
                    requires_reboot: false,
                }
            }
            _ => DiagnosticApplyOutcome {
                ok: false,
                message: "Неизвестное диагностическое действие".to_string(),
                requires_reboot: false,
            },
        }
    }
}
