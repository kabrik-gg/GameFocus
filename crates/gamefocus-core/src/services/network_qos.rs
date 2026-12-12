use std::collections::HashSet;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;

use crate::native::win32::run_hidden_command;
use crate::services::startup::StartupService;

#[derive(Debug, Default)]
pub struct NetworkQoSService {
    throttled_exe_names: HashSet<String>,
    prioritized_game_exes: HashSet<String>,
}

impl NetworkQoSService {
    pub fn has_active_policies(&self) -> bool {
        !self.throttled_exe_names.is_empty() || !self.prioritized_game_exes.is_empty()
    }

    pub fn has_active_game_dscp(&self) -> bool {
        !self.prioritized_game_exes.is_empty()
    }

    pub fn normalize_exe_targets(process_names: &[String], max_count: usize) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut targets = Vec::new();
        for n in process_names {
            let trimmed = n.trim();
            if trimmed.is_empty() {
                continue;
            }
            let exe = if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".exe")
            {
                trimmed.to_string()
            } else {
                format!("{}.exe", trimmed)
            };
            let key = exe.to_lowercase();
            if seen.insert(key) {
                targets.push(exe);
                if targets.len() >= max_count {
                    break;
                }
            }
        }
        targets
    }

    pub fn apply_policies(&mut self, process_names: &[String], limit_kbps: i32) -> bool {
        if !StartupService::is_current_process_elevated() {
            return false;
        }

        let targets = Self::normalize_exe_targets(process_names, 15);
        if targets.is_empty() {
            return false;
        }

        let target_set: HashSet<String> = targets.iter().map(|s| s.to_lowercase()).collect();
        if self.throttled_exe_names == target_set {
            return true;
        }

        let bps = (limit_kbps.max(64) as i64) * 8192;
        let mut script = String::from(
            "Remove-NetQosPolicy -Name 'GameFocus_Bg_*' -Confirm:$false -ErrorAction SilentlyContinue\n",
        );
        for exe in &targets {
            let safe_exe = exe.replace('\'', "''");
            let suffix: String = exe
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect();
            let policy_name = format!("GameFocus_Bg_{}", suffix);
            script.push_str(&format!(
                "New-NetQosPolicy -Name '{}' -AppPathNameMatchCondition '{}' -ThrottleRateActionBitsPerSecond {} -ErrorAction SilentlyContinue | Out-Null\n",
                policy_name, safe_exe, bps
            ));
        }

        if run_powershell(&script) {
            self.throttled_exe_names = target_set;
            true
        } else {
            false
        }
    }

    pub fn clear_background_policies(&mut self) {
        if self.throttled_exe_names.is_empty() {
            return;
        }
        if StartupService::is_current_process_elevated() {
            let _ = run_powershell(
                "Remove-NetQosPolicy -Name 'GameFocus_Bg_*' -Confirm:$false -ErrorAction SilentlyContinue",
            );
        }
        self.throttled_exe_names.clear();
    }

    pub fn apply_game_dscp_policies(&mut self, game_process_names: &[String], dscp_value: u8) -> bool {
        if !StartupService::is_current_process_elevated() {
            return false;
        }

        let targets = Self::normalize_exe_targets(game_process_names, 8);
        if targets.is_empty() {
            return false;
        }

        let target_set: HashSet<String> = targets.iter().map(|s| s.to_lowercase()).collect();
        if self.prioritized_game_exes == target_set {
            return true;
        }

        let dscp = dscp_value.min(63);
        let mut script = String::from(
            "Remove-NetQosPolicy -Name 'GameFocus_GameDscp_*' -Confirm:$false -ErrorAction SilentlyContinue\n",
        );
        for exe in &targets {
            let safe_exe = exe.replace('\'', "''");
            let suffix: String = exe
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect();
            let policy_name = format!("GameFocus_GameDscp_{}", suffix);
            script.push_str(&format!(
                "New-NetQosPolicy -Name '{}' -AppPathNameMatchCondition '{}' -DSCPAction {} -ErrorAction SilentlyContinue | Out-Null\n",
                policy_name, safe_exe, dscp
            ));
        }

        if run_powershell(&script) {
            self.prioritized_game_exes = target_set;
            true
        } else {
            false
        }
    }

    pub fn clear_game_dscp_policies(&mut self) {
        if self.prioritized_game_exes.is_empty() {
            return;
        }
        if StartupService::is_current_process_elevated() {
            let _ = run_powershell(
                "Remove-NetQosPolicy -Name 'GameFocus_GameDscp_*' -Confirm:$false -ErrorAction SilentlyContinue",
            );
        }
        self.prioritized_game_exes.clear();
    }

    pub fn clear_policies(&mut self) {
        if !StartupService::is_current_process_elevated() {
            self.throttled_exe_names.clear();
            self.prioritized_game_exes.clear();
            return;
        }

        let _ = run_powershell(
            "Remove-NetQosPolicy -Name 'GameFocus_*' -Confirm:$false -ErrorAction SilentlyContinue",
        );
        self.throttled_exe_names.clear();
        self.prioritized_game_exes.clear();
    }
}

fn run_powershell(script: &str) -> bool {
    let utf16_bytes: Vec<u8> = script
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let encoded = STANDARD.encode(utf16_bytes);
    let (ok, _) = run_hidden_command(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
            &encoded,
        ],
        6000,
    );
    ok
}
