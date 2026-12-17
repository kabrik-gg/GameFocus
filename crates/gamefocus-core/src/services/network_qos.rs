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
    background_cleanup_pending: bool,
    game_cleanup_pending: bool,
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
        self.background_cleanup_pending || self.game_cleanup_pending
            || self.applied_limit_kbps.is_some() || self.applied_dscp.is_some()
    }

    pub fn has_confirmed_background_limit(&self) -> bool {
        self.applied_limit_kbps.is_some()
    }

    pub fn has_active_game_dscp(&self) -> bool {
        self.applied_dscp.is_some()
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

        let bps = i64::from(clamped_kbps) * 8192;
        self.applied_limit_kbps = None;
        self.background_cleanup_pending = true;
        if replace_policies("GameFocus_Bg_", &targets, &format!("-ThrottleRateActionBitsPerSecond {bps}")) {
            self.throttled_exe_names = target_set;
            self.applied_limit_kbps = Some(clamped_kbps);
            self.background_cleanup_pending = false;
            true
        } else {
            false
        }
    }

    pub fn clear_background_policies(&mut self) -> bool {
        if self.applied_limit_kbps.is_none() && !self.background_cleanup_pending {
            return true;
        }
        self.applied_limit_kbps = None;
        self.background_cleanup_pending = !remove_policies("GameFocus_Bg_*");
        if self.background_cleanup_pending {
            return false;
        }
        self.throttled_exe_names.clear();
        true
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

        self.applied_dscp = None;
        self.game_cleanup_pending = true;
        if replace_policies("GameFocus_GameDscp_", &targets, &format!("-DSCPAction {dscp}")) {
            self.prioritized_game_exes = target_set;
            self.applied_dscp = Some(dscp);
            self.game_cleanup_pending = false;
            true
        } else {
            false
        }
    }

    pub fn clear_game_dscp_policies(&mut self) -> bool {
        if self.applied_dscp.is_none() && !self.game_cleanup_pending {
            return true;
        }
        self.applied_dscp = None;
        self.game_cleanup_pending = !remove_policies("GameFocus_GameDscp_*");
        if self.game_cleanup_pending {
            return false;
        }
        self.prioritized_game_exes.clear();
        true
    }

    pub fn clear_policies(&mut self) -> bool {
        self.applied_limit_kbps = None;
        self.applied_dscp = None;
        self.background_cleanup_pending = !remove_policies("GameFocus_Bg_*");
        self.game_cleanup_pending = !remove_policies("GameFocus_GameDscp_*");
        self.throttled_exe_names.clear();
        self.prioritized_game_exes.clear();
        !self.has_active_policies()
    }
}

fn cleanup_script(pattern: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'
\
         Get-NetQosPolicy | Where-Object {{ $_.Name -like '{pattern}' }} | ForEach-Object {{
\
             Remove-NetQosPolicy -Name $_.Name -Confirm:$false
\
         }}
\
         Get-NetQosPolicy -PolicyStore ActiveStore | Where-Object {{ $_.Name -like '{pattern}' }} | ForEach-Object {{
\
             Remove-NetQosPolicy -Name $_.Name -PolicyStore ActiveStore -Confirm:$false
\
         }}
"
    )
}

fn remove_policies(pattern: &str) -> bool {
    StartupService::is_current_process_elevated()
        && run_powershell_with_env(&cleanup_script(pattern), &[])
}

fn replace_policies(prefix: &str, targets: &[String], action: &str) -> bool {
    let names: Vec<_> = targets.iter().map(|exe| policy_name_for_exe(prefix, exe)).collect();
    let payload: Vec<_> = names.iter().zip(targets).map(|(name, exe)| QosPolicyTarget { name, exe }).collect();
    let Ok(targets_json) = serde_json::to_string(&payload) else {
        return false;
    };
    run_powershell_with_env(
        &replace_policies_script(prefix, action),
        &[("GAMEFOCUS_QOS_TARGETS", &targets_json)],
    )
}

fn replace_policies_script(prefix: &str, action: &str) -> String {
    let cleanup = cleanup_script(&format!("{prefix}*"));
    format!(
        "{cleanup}
\
         foreach ($item in ($env:GAMEFOCUS_QOS_TARGETS | ConvertFrom-Json)) {{
\
             New-NetQosPolicy -PolicyStore ActiveStore -Name $item.name -AppPathNameMatchCondition $item.exe {action} | Out-Null
\
         }}
"
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_powershell_applies_each_active_policy_and_reports_partial_failure() {
        let fake_cmdlets = r#"
$seen = [System.Collections.Generic.List[string]]::new()
function Get-NetQosPolicy($PolicyStore) {
    $name = if ($PolicyStore -eq 'ActiveStore') { 'GameFocus_Bg_temporary' } else { 'GameFocus_Bg_legacy' }
    [pscustomobject]@{Name=$name}
    [pscustomobject]@{Name='Unrelated'}
}
function Remove-NetQosPolicy($Name,$PolicyStore,$Confirm) {
    $seen.Add("$Name/$PolicyStore")
}
function New-NetQosPolicy($Name,$PolicyStore,$AppPathNameMatchCondition,$ThrottleRateActionBitsPerSecond) {
    if ($env:GAMEFOCUS_QOS_TEST_FAIL -eq $Name) {
        Write-Error 'Simulated failure applying the second policy'
    }
    $seen.Add("$Name/$PolicyStore")
}
"#;
        let script = format!(
            "{fake_cmdlets}{}",
            replace_policies_script("GameFocus_Bg_", "-ThrottleRateActionBitsPerSecond 524288")
        );
        let verify = r#"
if (($seen -join ',') -ne 'GameFocus_Bg_legacy/,GameFocus_Bg_temporary/ActiveStore,first/ActiveStore,second/ActiveStore') {
    throw ($seen -join ',')
}
"#;
        let targets = r#"[{"name":"first","exe":"a.exe"},{"name":"second","exe":"b.exe"}]"#;
        assert!(run_powershell_with_env(
            &format!("{script}{verify}"),
            &[("GAMEFOCUS_QOS_TARGETS", targets), ("GAMEFOCUS_QOS_TEST_FAIL", "")],
        ));
        assert!(!run_powershell_with_env(
            &script,
            &[("GAMEFOCUS_QOS_TARGETS", targets), ("GAMEFOCUS_QOS_TEST_FAIL", "second")],
        ));
    }
}
