use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    EqualSid, GetAce, GetFileSecurityW, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
    GetTokenInformation, IsWellKnownSid, TokenElevation, WinBuiltinAdministratorsSid,
    WinLocalSystemSid, ACCESS_ALLOWED_ACE, ACE_HEADER, DACL_SECURITY_INFORMATION,
    INHERIT_ONLY_ACE, OWNER_SECURITY_INFORMATION, PSID, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::native::win32::{
    create_admin_only_temp_file, reg_delete_value, reg_read_string, run_hidden_command,
    system32_executable, to_wide_null, ScopedHandle,
};

const RUN_KEY_PATH: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
const APP_VALUE_NAME: &str = "GameFocus";
const SCHEDULED_TASK_NAME: &str = "GameFocus";
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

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

        let Some(exe_path) = trusted_install_executable().filter(|path| is_current_executable(path)) else {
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
        if !enabled {
            return self.set_enabled(false, start_minimized);
        }
        let _ = reg_delete_value(HKEY_CURRENT_USER, RUN_KEY_PATH, APP_VALUE_NAME);
        if !Self::is_current_process_elevated() {
            return false;
        }

        let trusted_exe = trusted_install_executable();
        let schtasks = system32_executable("schtasks.exe");
        let (exists, raw_xml) = run_hidden_command(
            &schtasks,
            &["/Query", "/TN", SCHEDULED_TASK_NAME, "/XML"],
            4000,
        );
        let trusted_task = trusted_exe.as_ref().is_some_and(|path| {
            let xml: String = raw_xml.chars().filter(|&c| c != '\0').collect();
            let xml = xml.to_lowercase();
            let command = format!("<command>{}</command>", xml_escape(&path.to_string_lossy()).to_lowercase());
            xml.contains(&command)
                && xml.matches("<exec>").count() == 1
                && xml.contains("<runlevel>highestavailable</runlevel>")
                && xml.contains("<disallowstartifonbatteries>false</disallowstartifonbatteries>")
                && xml.contains("<arguments>--minimized</arguments>") == start_minimized
        });
        if exists && trusted_task {
            return true;
        }

        // Retire old elevated tasks targeting portable or otherwise untrusted copies.
        if exists && !self.set_enabled(false, start_minimized) {
            return false;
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

fn trusted_install_executable() -> Option<PathBuf> {
    let program_files = reg_read_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion",
        "ProgramFilesDir",
    )?;
    let program_files = PathBuf::from(program_files);
    if !program_files.is_absolute() {
        return None;
    }
    let dir = program_files.join("GameFocus");
    let exe = dir.join("GameFocus.exe");
    let loader = dir.join("WebView2Loader.dll");
    for path in [&program_files, &dir, &exe, &loader] {
        let metadata = std::fs::symlink_metadata(path).ok()?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || !has_protected_file_acl(path)
        {
            return None;
        }
    }
    (exe.is_file() && loader.is_file()).then_some(exe)
}

fn has_protected_file_acl(path: &Path) -> bool {
    let path = to_wide_null(&path.to_string_lossy());
    let info = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    // Generic all/write, delete, write DACL/owner, and file/directory mutation rights.
    const WRITE_OR_REPLACE: u32 = 0x500d_0156;
    unsafe {
        let mut bytes = 0;
        GetFileSecurityW(path.as_ptr(), info, std::ptr::null_mut(), 0, &mut bytes);
        if bytes == 0 {
            return false;
        }
        let mut buffer = vec![0u32; (bytes as usize).div_ceil(4)];
        let descriptor = buffer.as_mut_ptr().cast();
        if GetFileSecurityW(path.as_ptr(), info, descriptor, bytes, &mut bytes) == 0 {
            return false;
        }
        let mut owner = std::ptr::null_mut();
        let mut defaulted = 0;
        if GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) == 0
            || !privileged_file_sid(owner)
        {
            return false;
        }
        let mut acl = std::ptr::null_mut();
        let mut present = 0;
        if GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted) == 0
            || present == 0
            || acl.is_null()
        {
            return false;
        }
        for i in 0..u32::from((*acl).AceCount) {
            let mut raw = std::ptr::null_mut();
            if GetAce(acl, i, &mut raw) == 0 || raw.is_null() {
                return false;
            }
            let header = &*raw.cast::<ACE_HEADER>();
            if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 {
                continue;
            }
            match header.AceType {
                // Standard allow ACE. Deny ACEs cannot grant writes, so ignoring
                // them here makes the check conservative for custom ACLs.
                0 => {
                    let ace = &*raw.cast::<ACCESS_ALLOWED_ACE>();
                    let sid = (&ace.SidStart as *const u32).cast_mut().cast();
                    if ace.Mask & WRITE_OR_REPLACE != 0 && !privileged_file_sid(sid) {
                        return false;
                    }
                }
                1 | 6 | 10 | 12 => {}
                _ => return false,
            }
        }
        true
    }
}

unsafe fn privileged_file_sid(sid: PSID) -> bool {
    // NT SERVICE\TrustedInstaller (S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464).
    let mut trusted_installer = [
        u32::from_le_bytes([1, 6, 0, 0]),
        u32::from_le_bytes([0, 0, 0, 5]),
        80, 956008885, 3418522649, 1831038044, 1853292631, 2271478464,
    ];
    !sid.is_null()
        && (IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
            || IsWellKnownSid(sid, WinLocalSystemSid) != 0
            || EqualSid(sid, trusted_installer.as_mut_ptr().cast()) != 0)
}

fn is_current_executable(expected: &Path) -> bool {
    let Some(actual) = std::env::current_exe().ok().and_then(|path| path.canonicalize().ok()) else {
        return false;
    };
    expected.canonicalize().is_ok_and(|trusted| {
        actual.to_string_lossy().eq_ignore_ascii_case(&trusted.to_string_lossy())
    })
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
