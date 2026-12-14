use std::path::Path;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::native::win32::{
    create_admin_only_temp_file, reg_delete_value, reg_read_string, run_hidden_command,
    system32_executable, ScopedHandle,
};

const RUN_KEY_PATH: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
const APP_VALUE_NAME: &str = "GameFocus";
const SCHEDULED_TASK_NAME: &str = "GameFocus";

#[derive(Debug, Default, Clone, Copy)]
pub struct StartupService;

impl StartupService {
    pub fn is_current_process_elevated() -> bool {
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let _guard = ScopedHandle(token);
            let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut ret_len: u32 = 0;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                &mut elevation as *mut TOKEN_ELEVATION as *mut _,
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            );
            ok != 0 && elevation.TokenIsElevated != 0
        }
    }

    pub fn is_enabled(&self) -> bool {
        if Self::query_scheduled_task_exists() {
            return true;
        }
        reg_read_string(HKEY_CURRENT_USER, RUN_KEY_PATH, APP_VALUE_NAME)
            .is_some_and(|v| !v.trim().is_empty())
    }

    pub fn build_task_xml(exe_path: &str, start_minimized: bool) -> String {
        let escaped_exe = xml_escape(exe_path.trim());
        let working_dir = Path::new(exe_path.trim())
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_default();
        let args_xml = if start_minimized {
            "\n      <Arguments>--minimized</Arguments>"
        } else {
            ""
        };
        let work_dir_xml = if working_dir.is_empty() {
            String::new()
        } else {
            format!("\n      <WorkingDirectory>{}</WorkingDirectory>", xml_escape(&working_dir))
        };

        format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{}</Command>{}{}
    </Exec>
  </Actions>
</Task>
"#,
            escaped_exe, args_xml, work_dir_xml
        )
    }

    pub fn set_enabled(&self, enabled: bool, start_minimized: bool) -> bool {
        let _ = reg_delete_value(HKEY_CURRENT_USER, RUN_KEY_PATH, APP_VALUE_NAME);
        let schtasks = system32_executable("schtasks.exe");

        if !enabled {
            let (ok, _) =
                run_hidden_command(&schtasks, &["/Delete", "/TN", SCHEDULED_TASK_NAME, "/F"], 4000);
            return ok || !Self::query_scheduled_task_exists();
        }

        if !Self::is_current_process_elevated() {
            return false;
        }

        let Ok(exe_path) = std::env::current_exe() else {
            return false;
        };
        let path_str = exe_path.to_string_lossy();
        let xml = Self::build_task_xml(&path_str, start_minimized);

        let mut utf16_le = Vec::with_capacity(2 + xml.len() * 2);
        utf16_le.extend_from_slice(&[0xFF, 0xFE]); // UTF-16 LE BOM
        for unit in xml.encode_utf16() {
            utf16_le.extend_from_slice(&unit.to_le_bytes());
        }

        let Some(locked_xml) =
            create_admin_only_temp_file(&std::env::temp_dir(), "gf_task", "xml", &utf16_le)
        else {
            return false;
        };

        let xml_arg = locked_xml.path.to_string_lossy().into_owned();
        let (ok, _) = run_hidden_command(
            &schtasks,
            &[
                "/Create",
                "/TN",
                SCHEDULED_TASK_NAME,
                "/XML",
                &xml_arg,
                "/F",
            ],
            5000,
        );
        drop(locked_xml);
        ok
    }

    pub fn ensure_synced(&self, enabled: bool, start_minimized: bool) -> bool {
        let _ = reg_delete_value(HKEY_CURRENT_USER, RUN_KEY_PATH, APP_VALUE_NAME);
        let schtasks = system32_executable("schtasks.exe");

        if !enabled {
            if Self::query_scheduled_task_exists() {
                let _ = run_hidden_command(
                    &schtasks,
                    &["/Delete", "/TN", SCHEDULED_TASK_NAME, "/F"],
                    4000,
                );
            }
            return true;
        }

        if !Self::is_current_process_elevated() {
            return false;
        }

        let Ok(exe_path) = std::env::current_exe() else {
            return false;
        };
        let exe_lower = exe_path.to_string_lossy().to_lowercase();
        let escaped_lower = xml_escape(&exe_path.to_string_lossy()).to_lowercase();

        let (ok, raw_xml) = run_hidden_command(
            &schtasks,
            &["/Query", "/TN", SCHEDULED_TASK_NAME, "/XML"],
            4000,
        );
        if ok && !raw_xml.trim().is_empty() {
            let clean: String = raw_xml.chars().filter(|&c| c != '\0').collect();
            let clean_lower = clean.to_lowercase();
            let has_exe =
                clean_lower.contains(&exe_lower) || clean_lower.contains(&escaped_lower);
            let has_minimized = clean_lower.contains("--minimized");
            let has_highest = clean_lower.contains("<runlevel>highestavailable</runlevel>");
            let has_battery_ok =
                clean_lower.contains("<disallowstartifonbatteries>false</disallowstartifonbatteries>");
            if has_exe && has_minimized == start_minimized && has_highest && has_battery_ok {
                return true;
            }
        }

        self.set_enabled(true, start_minimized)
    }

    fn query_scheduled_task_exists() -> bool {
        let schtasks = system32_executable("schtasks.exe");
        let (ok, _) =
            run_hidden_command(&schtasks, &["/Query", "/TN", SCHEDULED_TASK_NAME], 4000);
        ok
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}
