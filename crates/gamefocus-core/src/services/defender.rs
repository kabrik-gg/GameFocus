use crate::native::win32::{run_hidden_command, system32_executable};
use crate::services::startup::StartupService;

const DEFENDER_SCHEDULED_SCAN_TASK: &str =
    r"\Microsoft\Windows\Windows Defender\Windows Defender Scheduled Scan";

pub fn is_task_xml_enabled(xml: &str) -> bool {
    let lower = xml.to_ascii_lowercase();
    let Some(start) = lower.find("<settings>") else {
        return false;
    };
    let rest = &lower[start + "<settings>".len()..];
    let Some(end) = rest.find("</settings>") else {
        return false;
    };
    let settings_body: String = rest[..end].chars().filter(|c| !c.is_whitespace()).collect();
    !settings_body.contains("<enabled>false</enabled>")
}

#[derive(Debug, Default, Clone, Copy)]
pub struct DefenderControlService;

impl DefenderControlService {
    pub fn defer_scheduled_scan(&self) -> bool {
        if !StartupService::is_current_process_elevated() {
            return false;
        }

        let schtasks = system32_executable("schtasks.exe");
        let (xml_ok, xml_out) = run_hidden_command(
            &schtasks,
            &["/Query", "/TN", DEFENDER_SCHEDULED_SCAN_TASK, "/XML"],
            3500,
        );
        if xml_ok && xml_out.to_ascii_lowercase().contains("<settings>") {
            if !is_task_xml_enabled(&xml_out) {
                return false;
            }
        } else {
            let (ok, output) = run_hidden_command(
                &schtasks,
                &["/Query", "/TN", DEFENDER_SCHEDULED_SCAN_TASK, "/FO", "LIST"],
                3500,
            );
            if !ok {
                return false;
            }
            let lower = output.to_lowercase();
            if !lower.contains("ready")
                && !lower.contains("готово")
                && !lower.contains("running")
                && !lower.contains("выполняется")
            {
                return false;
            }
        }

        let (disabled_ok, _) = run_hidden_command(
            &schtasks,
            &["/Change", "/TN", DEFENDER_SCHEDULED_SCAN_TASK, "/DISABLE"],
            3500,
        );
        disabled_ok
    }

    pub fn restore_scheduled_scan(&self, was_disabled_by_us: bool) -> bool {
        if !was_disabled_by_us {
            return true;
        }
        if !StartupService::is_current_process_elevated() {
            return false;
        }

        let schtasks = system32_executable("schtasks.exe");
        run_hidden_command(
            &schtasks,
            &["/Change", "/TN", DEFENDER_SCHEDULED_SCAN_TASK, "/ENABLE"],
            3500,
        ).0
    }
}
