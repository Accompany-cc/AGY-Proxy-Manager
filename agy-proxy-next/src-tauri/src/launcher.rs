use crate::identity::validate_host;
use std::collections::HashSet;

pub fn build_bypass_list(extra_hosts: &[String]) -> (String, String) {
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for base in ["localhost", "127.0.0.1", "::1"] {
        if seen.insert(base.to_ascii_lowercase()) {
            items.push(base.to_owned());
        }
    }
    for host in extra_hosts {
        let trimmed = host.trim();
        if !trimmed.is_empty()
            && validate_host(trimmed)
            && seen.insert(trimmed.to_ascii_lowercase())
        {
            items.push(trimmed.to_owned());
        }
    }
    let no_proxy = items.join(",");
    let electron_bypass = items
        .iter()
        .map(|item| {
            if item.contains(':') {
                format!("[{item}]")
            } else {
                item.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(";");
    (no_proxy, electron_bypass)
}

/// Returns true when any `Antigravity.exe` process exists outside the process tree rooted at `ignore_pid`.
pub fn has_external_app_process(processes: &[(u32, u32, String)], ignore_pid: Option<u32>) -> bool {
    let mut ignored = std::collections::HashSet::new();
    if let Some(root) = ignore_pid {
        ignored.insert(root);
        loop {
            let mut grew = false;
            for &(pid, ppid, _) in processes {
                if ignored.contains(&ppid) && ignored.insert(pid) {
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
    }
    processes.iter().any(|(pid, _, name)| {
        !ignored.contains(pid) && name.eq_ignore_ascii_case("Antigravity.exe")
    })
}

#[cfg(windows)]
pub use win::*;

#[cfg(windows)]
mod win {
    use super::build_bypass_list;
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
        path::{Path, PathBuf},
        process::{Child, Command},
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE, SYSTEMTIME},
        Storage::FileSystem::{
            GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
                TH32CS_SNAPPROCESS,
            },
            SystemInformation::GetLocalTime,
        },
    };

    pub fn now_hms() -> String {
        let mut st = SYSTEMTIME {
            wYear: 0,
            wMonth: 0,
            wDayOfWeek: 0,
            wDay: 0,
            wHour: 0,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        unsafe { GetLocalTime(&mut st) };
        format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond)
    }

    #[allow(dead_code)]
    pub fn now_full() -> String {
        let mut st = SYSTEMTIME {
            wYear: 0,
            wMonth: 0,
            wDayOfWeek: 0,
            wDay: 0,
            wHour: 0,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        unsafe { GetLocalTime(&mut st) };
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        )
    }

    fn candidate_paths() -> Vec<PathBuf> {
        let mut list = Vec::new();
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            list.push(
                PathBuf::from(local)
                    .join("Programs")
                    .join("antigravity")
                    .join("Antigravity.exe"),
            );
        }
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            list.push(
                PathBuf::from(pf)
                    .join("Antigravity")
                    .join("Antigravity.exe"),
            );
        }
        list
    }

    /// Resolves `Antigravity.exe`. Explicit path NEVER falls back to auto-discovered installs.
    pub fn resolve_app_path(explicit: &str) -> Result<String, String> {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let path = Path::new(trimmed);
            if path.is_file() {
                return Ok(trimmed.to_owned());
            }
            return Err(format!("指定的 Antigravity.exe 不存在：{trimmed}"));
        }
        candidate_paths()
            .into_iter()
            .find(|p| p.is_file())
            .map(|p| p.to_string_lossy().into_owned())
            .ok_or_else(|| "未检测到 Antigravity.exe，请在「设置」中手动浏览指定路径。".to_owned())
    }

    pub fn desktop_version(app_path: &str) -> Option<String> {
        if app_path.is_empty() || !Path::new(app_path).is_file() {
            return None;
        }
        let wide: Vec<u16> = Path::new(app_path)
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut handle = 0u32;
        let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        if unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
            return None;
        }
        let root: Vec<u16> = ['\\' as u16, 0].into();
        let mut ptr = null_mut();
        let mut len = 0u32;
        if unsafe { VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut ptr, &mut len) } == 0
            || ptr.is_null()
            || (len as usize) < size_of::<VS_FIXEDFILEINFO>()
        {
            return None;
        }
        let info = unsafe { &*(ptr.cast::<VS_FIXEDFILEINFO>()) };
        let major = (info.dwFileVersionMS >> 16) & 0xffff;
        let minor = info.dwFileVersionMS & 0xffff;
        let build = (info.dwFileVersionLS >> 16) & 0xffff;
        if major == 0 {
            return None;
        }
        Some(format!("{major}.{minor}.{build}"))
    }

    pub fn is_app_running(ignore_pid: Option<u32>) -> bool {
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE {
            return false;
        }
        struct Guard(windows_sys::Win32::Foundation::HANDLE);
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
        let _guard = Guard(snap);
        let mut processes = Vec::new();
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut has = unsafe { Process32FirstW(snap, &mut entry) } != 0;
        while has {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = OsString::from_wide(&entry.szExeFile[..end])
                .to_string_lossy()
                .into_owned();
            processes.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
            has = unsafe { Process32NextW(snap, &mut entry) } != 0;
        }
        super::has_external_app_process(&processes, ignore_pid)
    }

    pub fn launch_agy(
        app_path: &str,
        proxy_port: u16,
        bypass_hosts: &[String],
        smart_pipe: Option<&str>,
    ) -> Result<Child, String> {
        let proxy_url = format!("http://127.0.0.1:{proxy_port}");
        let (no_proxy, electron_bypass) = build_bypass_list(bypass_hosts);
        let mut cmd = Command::new(app_path);
        if let Some(parent) = Path::new(app_path).parent() {
            cmd.current_dir(parent);
        }
        cmd.arg(format!("--proxy-server={proxy_url}"))
            .arg(format!("--proxy-bypass-list={electron_bypass}"))
            .env("HTTP_PROXY", &proxy_url)
            .env("HTTPS_PROXY", &proxy_url)
            .env("ALL_PROXY", &proxy_url)
            .env("NO_PROXY", &no_proxy);

        match smart_pipe {
            Some(pipe) => {
                let self_exe = std::env::current_exe().map_err(|e| e.to_string())?;
                cmd.env("AGY_PROXY_SESSION_PIPE", pipe)
                    .env("ANTIGRAVITY_SSH_BIN", self_exe);
            }
            None => {
                cmd.env_remove("AGY_PROXY_SESSION_PIPE")
                    .env_remove("ANTIGRAVITY_SSH_BIN");
            }
        }

        cmd.spawn()
            .map_err(|e| format!("启动 Antigravity.exe 失败：{e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bypass_list_includes_loopback_and_deduplicates_valid_hosts() {
        let (no_proxy, electron) = build_bypass_list(&[
            "dev".into(),
            "DEV".into(),
            "192.168.10.20".into(),
            "bad host".into(),
        ]);
        assert_eq!(no_proxy, "localhost,127.0.0.1,::1,dev,192.168.10.20");
        assert_eq!(electron, "localhost;127.0.0.1;[::1];dev;192.168.10.20");
    }

    #[test]
    fn electron_child_processes_are_not_flagged_as_external() {
        let procs = vec![
            (100, 1, "Antigravity.exe".into()),
            (101, 100, "Antigravity.exe".into()),
            (102, 101, "Antigravity.exe".into()),
            (200, 1, "explorer.exe".into()),
        ];
        assert!(!has_external_app_process(&procs, Some(100)));
        assert!(has_external_app_process(&procs, None));

        let mut with_external = procs.clone();
        with_external.push((300, 200, "Antigravity.exe".into()));
        assert!(has_external_app_process(&with_external, Some(100)));
    }
}
