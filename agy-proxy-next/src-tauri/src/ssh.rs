//! Windows SSH client for the Beta 2 authorization protocol. No WebView, settings or GUI mutex.
use crate::identity::{parse, Target};
use std::{
    ffi::{OsStr, OsString},
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    ptr::null_mut,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient},
    time::{sleep, timeout},
};
use windows_sys::Win32::{
    Foundation::{LocalFree, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY},
    Security::{
        Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT},
        EqualSid, GetTokenInformation, TokenUser, OWNER_SECURITY_INFORMATION,
        SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER,
    },
    System::{
        SystemInformation::GetSystemDirectoryW,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

const SESSION: &str = "AGY_PROXY_SESSION_PIPE";

pub(crate) fn system_ssh() -> io::Result<PathBuf> {
    let mut buf = [0u16; 32768];
    // SAFETY: the Windows API receives the writable buffer size in UTF-16 units.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(OsString::from_wide(&buf[..n]))
        .join("OpenSSH")
        .join("ssh.exe"))
}

fn check_owner(pipe: &NamedPipeClient) -> io::Result<()> {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut user = [0usize;
            (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>())];
        let mut needed = 0;
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut needed,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut owner = null_mut();
        let mut descriptor = null_mut();
        let code = GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        );
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let same = !owner.is_null()
            && EqualSid(owner, (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid) != 0;
        LocalFree(descriptor);
        if !same {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

async fn authorize(name: &str, target: &Target) -> io::Result<()> {
    let path = format!(r"\\.\pipe\{name}");
    let mut pipe = timeout(Duration::from_secs(4), async {
        loop {
            match ClientOptions::new().open(&path) {
                Err(err)
                    if matches!(
                        err.raw_os_error(),
                        Some(code)
                            if code == ERROR_FILE_NOT_FOUND as i32
                                || code == ERROR_PIPE_BUSY as i32
                    ) =>
                {
                    sleep(Duration::from_millis(25)).await
                }
                other => return other,
            }
        }
    })
    .await??;
    check_owner(&pipe)?;
    let mut request = serde_json::to_vec(target)?;
    request.push(b'\n');
    if request.len() > 2048 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    pipe.write_all(&request).await?;
    if pipe.read_u8().await? != 1 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn forward(args: &[OsString]) -> io::Result<i32> {
    let status = Command::new(system_ssh()?)
        .args(args)
        .env_remove(SESSION)
        .env_remove("ANTIGRAVITY_SSH_BIN")
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .creation_flags(0x08000000)
        .status()?;
    Ok(status.code().unwrap_or(255))
}

fn dispatch(pipe: &OsStr) -> Result<i32, String> {
    let raw: Vec<_> = std::env::args_os().skip(1).collect();
    let args = raw
        .iter()
        .map(|arg| arg.to_str().map(str::to_owned).ok_or("SSH 参数编码无效"))
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(target) = parse(&args)? {
        let name = pipe
            .to_str()
            .filter(|s| {
                s.starts_with("agy-smart-")
                    && s.len() <= 128
                    && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            .ok_or("会话名称无效")?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "无法初始化管道")?;
        let allowed = rt
            .block_on(async { timeout(Duration::from_secs(100), authorize(name, &target)).await });
        if !matches!(allowed, Ok(Ok(()))) {
            return Err("未获授权或代理未就绪，请查看 AGY Proxy Manager 日志。".into());
        }
    }
    forward(&raw).map_err(|_| "系统 OpenSSH 不可用。".into())
}

pub fn run(pipe: OsString) -> i32 {
    dispatch(&pipe).unwrap_or_else(|message| {
        eprintln!("AGY Proxy Manager: {message}");
        255
    })
}
