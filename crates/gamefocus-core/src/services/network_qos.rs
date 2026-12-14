use std::collections::HashSet;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::Serialize;

use crate::native::win32::{run_hidden_command_with_env, system32_executable};
use crate::services::startup::StartupService;

#[derive(Debug, Default)]
pub struct NetworkQoSService {
    throttled_exe_names: HashSet<String>,
    applied_limit_kbps: Option<i32>,
    prioritized_game_exes: HashSet<String>,
    applied_dscp: Option<u8>,
}

#[derive(Serialize)]
struct QosPolicyTarget<'a> {
    name: &'a str,
    exe: &'a str,
}

fn is_safe_exe_target(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | '/' | '<' | '>' | ':' | '"' | '|' | '?' | '*'))
}

pub fn policy_name_for_exe(prefix: &str, exe: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in exe.to_lowercase().as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let clean_stem: String = exe
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(20)
        .collect();
    if clean_stem.is_empty() {
        format!("{}{:016x}", prefix, hash)
    } else {
        format!("{}{}_{:016x}", prefix, clean_stem, hash)
    }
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
            if !is_safe_exe_target(trimmed) {
                continue;
            }
            let exe = if trimmed.len() >= 4
                && trimmed.as_bytes()[trimmed.len() - 4..].eq_ignore_ascii_case(b".exe")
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

        let clamped_kbps = limit_kbps.max(64);
        let target_set: HashSet<String> = targets.iter().map(|s| s.to_lowercase()).collect();
        if self.throttled_exe_names == target_set && self.applied_limit_kbps == Some(clamped_kbps) {
            return true;
        }

        let bps = (clamped_kbps as i64) * 8192;
        let policy_pairs: Vec<(String, &str)> = targets
            .iter()
            .map(|exe| (policy_name_for_exe("GameFocus_Bg_", exe), exe.as_str()))
            .collect();
        let payload: Vec<QosPolicyTarget<'_>> = policy_pairs
            .iter()
            .map(|(name, exe)| QosPolicyTarget { name, exe })
            .collect();
        let Ok(targets_json) = serde_json::to_string(&payload) else {
            return false;
        };

        let script = format!(
            "Remove-NetQosPolicy -Name 'GameFocus_Bg_*' -Confirm:$false -ErrorAction SilentlyContinue\n\
             $items = @($env:GAMEFOCUS_QOS_TARGETS | ConvertFrom-Json)\n\
             foreach ($item in $items) {{\n\
                 if ($item.name -and $item.exe) {{\n\
                     New-NetQosPolicy -Name $item.name -AppPathNameMatchCondition $item.exe -ThrottleRateActionBitsPerSecond {} -ErrorAction SilentlyContinue | Out-Null\n\
                 }}\n\
             }}\n",
            bps
        );

        if run_powershell_with_env(&script, &[("GAMEFOCUS_QOS_TARGETS", &targets_json)]) {
            self.throttled_exe_names = target_set;
            self.applied_limit_kbps = Some(clamped_kbps);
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
            let _ = run_powershell_with_env(
                "Remove-NetQosPolicy -Name 'GameFocus_Bg_*' -Confirm:$false -ErrorAction SilentlyContinue",
                &[],
            );
        }
        self.throttled_exe_names.clear();
        self.applied_limit_kbps = None;
    }

    pub fn apply_game_dscp_policies(&mut self, game_process_names: &[String], dscp_value: u8) -> bool {
        if !StartupService::is_current_process_elevated() {
            return false;
        }

        let targets = Self::normalize_exe_targets(game_process_names, 8);
        if targets.is_empty() {
            return false;
        }

        let dscp = dscp_value.min(63);
        let target_set: HashSet<String> = targets.iter().map(|s| s.to_lowercase()).collect();
        if self.prioritized_game_exes == target_set && self.applied_dscp == Some(dscp) {
            return true;
        }

        let policy_pairs: Vec<(String, &str)> = targets
            .iter()
            .map(|exe| (policy_name_for_exe("GameFocus_GameDscp_", exe), exe.as_str()))
            .collect();
        let payload: Vec<QosPolicyTarget<'_>> = policy_pairs
            .iter()
            .map(|(name, exe)| QosPolicyTarget { name, exe })
            .collect();
        let Ok(targets_json) = serde_json::to_string(&payload) else {
            return false;
        };

        let script = format!(
            "Remove-NetQosPolicy -Name 'GameFocus_GameDscp_*' -Confirm:$false -ErrorAction SilentlyContinue\n\
             $items = @($env:GAMEFOCUS_QOS_TARGETS | ConvertFrom-Json)\n\
             foreach ($item in $items) {{\n\
                 if ($item.name -and $item.exe) {{\n\
                     New-NetQosPolicy -Name $item.name -AppPathNameMatchCondition $item.exe -DSCPAction {} -ErrorAction SilentlyContinue | Out-Null\n\
                 }}\n\
             }}\n",
            dscp
        );

        if run_powershell_with_env(&script, &[("GAMEFOCUS_QOS_TARGETS", &targets_json)]) {
            self.prioritized_game_exes = target_set;
            self.applied_dscp = Some(dscp);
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
            let _ = run_powershell_with_env(
                "Remove-NetQosPolicy -Name 'GameFocus_GameDscp_*' -Confirm:$false -ErrorAction SilentlyContinue",
                &[],
            );
        }
        self.prioritized_game_exes.clear();
        self.applied_dscp = None;
    }

    pub fn clear_policies(&mut self) {
        if !StartupService::is_current_process_elevated() {
            self.throttled_exe_names.clear();
            self.applied_limit_kbps = None;
            self.prioritized_game_exes.clear();
            self.applied_dscp = None;
            return;
        }

        let _ = run_powershell_with_env(
            "Remove-NetQosPolicy -Name 'GameFocus_*' -Confirm:$false -ErrorAction SilentlyContinue",
            &[],
        );
        self.throttled_exe_names.clear();
        self.applied_limit_kbps = None;
        self.prioritized_game_exes.clear();
        self.applied_dscp = None;
    }
}

fn run_powershell_with_env(script: &str, env_vars: &[(&str, &str)]) -> bool {
    let utf16_bytes: Vec<u8> = script
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let encoded = STANDARD.encode(utf16_bytes);
    let ps_exe = system32_executable(r"WindowsPowerShell\v1.0\powershell.exe");
    let (ok, _) = run_hidden_command_with_env(
        &ps_exe,
        &[
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-EncodedCommand",
            &encoded,
        ],
        env_vars,
        6000,
    );
    ok
}
