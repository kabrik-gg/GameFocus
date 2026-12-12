use crate::native::win32::run_hidden_command;
use crate::services::startup::StartupService;

const DEFENDER_SCHEDULED_SCAN_TASK: &str =
    r"\Microsoft\Windows\Windows Defender\Windows Defender Scheduled Scan";

#[derive(Debug, Default, Clone, Copy)]
pub struct DefenderControlService;

impl DefenderControlService {
    pub fn defer_scheduled_scan(&self) -> bool {
        if !StartupService::is_current_process_elevated() {
            return false;
        }

        let (ok, output) = run_hidden_command(
            "schtasks.exe",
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

        let (disabled_ok, _) = run_hidden_command(
            "schtasks.exe",
            &["/Change", "/TN", DEFENDER_SCHEDULED_SCAN_TASK, "/DISABLE"],
            3500,
        );
        disabled_ok
    }

    pub fn restore_scheduled_scan(&self, was_disabled_by_us: bool) {
        if !was_disabled_by_us || !StartupService::is_current_process_elevated() {
            return;
        }

        let _ = run_hidden_command(
            "schtasks.exe",
            &["/Change", "/TN", DEFENDER_SCHEDULED_SCAN_TASK, "/ENABLE"],
            3500,
        );
    }
}
