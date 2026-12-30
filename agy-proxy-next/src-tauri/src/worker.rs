use crate::status::ServerSample;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerLine {
    Connecting,
    Ready { pid: u32, port: u16 },
    Sample(ServerSample),
    InvalidSample(String),
    Detail(String),
    Error(String),
    Refreshed { id: String, result: String },
    Offline,
    Other(String),
}

pub fn parse_worker_line(line: &str) -> WorkerLine {
    if line == "AGY_CONNECTING" {
        return WorkerLine::Connecting;
    }
    if line == "AGY_OFFLINE" {
        return WorkerLine::Offline;
    }
    if let Some(rest) = line.strip_prefix("AGY_READY ") {
        let mut parts = rest.split(' ');
        if let (Some(pid_s), Some(port_s), None) = (parts.next(), parts.next(), parts.next()) {
            if let (Ok(pid), Ok(port)) = (pid_s.parse::<u32>(), port_s.parse::<u16>()) {
                return WorkerLine::Ready { pid, port };
            }
        }
    }
    if let Some(rest) = line.strip_prefix("AGY_SAMPLE ") {
        match serde_json::from_str::<ServerSample>(rest) {
            Ok(sample) => return WorkerLine::Sample(sample),
            Err(e) => {
                return WorkerLine::InvalidSample(format!("Server 状态数据格式无效：{e}"));
            }
        }
    }
    if let Some(rest) = line.strip_prefix("AGY_DETAIL ") {
        return WorkerLine::Detail(rest.to_owned());
    }
    if let Some(rest) = line.strip_prefix("AGY_ERROR ") {
        return WorkerLine::Error(rest.to_owned());
    }
    if let Some(rest) = line.strip_prefix("AGY_REFRESHED ") {
        let mut parts = rest.split(' ');
        if let (Some(id), Some(result), None) = (parts.next(), parts.next(), parts.next()) {
            return WorkerLine::Refreshed {
                id: id.to_owned(),
                result: result.to_owned(),
            };
        }
    }
    WorkerLine::Other(line.to_owned())
}

pub fn script_bytes_with_bom(script: &str) -> Vec<u8> {
    let body = script.strip_prefix('\u{feff}').unwrap_or(script);
    let mut out = Vec::with_capacity(3 + body.len());
    out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    out.extend_from_slice(body.as_bytes());
    out
}

#[cfg(any(windows, test))]
const LAUNCHER_PS1: &str = include_str!("../../../start-chinese-proxy.ps1");
#[cfg(any(windows, test))]
const SMART_WORKER_PS1: &str = include_str!("../../../AGY-Proxy-Manager/src/SmartWorker.ps1");

// The explicit -Cleanup maintenance script is the only V3-expanded script that gets
// this guard. SmartWorker keeps the original embedded launcher so its automatic
// failure rollback (`remove` while its tunnel may still listen) is untouched.
#[cfg(any(windows, test))]
const CLEANUP_FLOCK_ANCHOR: &str = "    flock -x -w 5 9 || { echo 'AGY:CONFIG BUSY'; exit 1; }\n";
#[cfg(any(windows, test))]
const CLEANUP_OWNER_ANCHOR: &str = "    if [ -L \"$rc\" ] || [ ! -f \"$rc\" ] || [ ! -O \"$rc\" ] || [ \"$(stat -c %h \"$rc\")\" != 1 ]; then\n";
#[cfg(any(windows, test))]
const CLEANUP_BLOCK_ANCHOR: &str = "        if ! cmp -s -n \"$count\" \"$block\" \"$rc\" ||\n           [ \"$(grep -cF \"$marker\" \"$rc\")\" != 1 ] || [ \"$(grep -cFx \"$end\" \"$rc\")\" != 1 ]; then\n";
#[cfg(any(windows, test))]
const CLEANUP_REMOVE_ANCHOR: &str = "        if [ \"$action\" = remove ] && [ \"$port\" != \"$oldport\" ]; then\n            echo 'AGY:CONFIG CONFLICT'\n            exit 1\n        fi\n";
#[cfg(any(windows, test))]
const CLEANUP_GUARD: &str = "        if [ \"$action\" = remove ]; then\n            listeners=$(ss -H -ltn \"sport = :$oldport\") || { echo 'AGY:CONFIG CONFLICT'; exit 1; }\n            [ -z \"$listeners\" ] || { echo 'AGY:CONFIG CONFLICT'; exit 1; }\n        fi\n";

#[cfg(any(windows, test))]
fn patch_explicit_cleanup_script(source: &str) -> Result<String, String> {
    if source.contains(CLEANUP_GUARD) {
        return Err("显式清理的远端脚本已被额外修改，已拒绝执行清理。".into());
    }
    for anchor in [
        CLEANUP_FLOCK_ANCHOR,
        CLEANUP_OWNER_ANCHOR,
        CLEANUP_BLOCK_ANCHOR,
        CLEANUP_REMOVE_ANCHOR,
    ] {
        if source.matches(anchor).count() != 1 {
            return Err("显式清理的远端脚本锚点缺失或不唯一，已拒绝执行清理。".into());
        }
    }
    Ok(source.replacen(
        CLEANUP_REMOVE_ANCHOR,
        &format!("{CLEANUP_REMOVE_ANCHOR}{CLEANUP_GUARD}"),
        1,
    ))
}

#[cfg(any(windows, test))]
fn launcher_script(patch_cleanup: bool) -> Result<String, String> {
    if patch_cleanup {
        patch_explicit_cleanup_script(LAUNCHER_PS1)
    } else {
        Ok(LAUNCHER_PS1.to_owned())
    }
}

#[cfg(windows)]
pub use win::*;

#[cfg(windows)]
mod win {
    use super::{
        launcher_script, parse_worker_line, script_bytes_with_bom, WorkerLine, SMART_WORKER_PS1,
    };
    use crate::{
        config::{Device, Settings},
        launcher, ssh,
        status::ServerSample,
    };
    use std::{
        fs,
        io::{BufRead, BufReader, Read, Write},
        os::windows::{
            io::AsRawHandle,
            process::{ChildExt, CommandExt},
        },
        path::PathBuf,
        process::{Child, ChildStdin, Command, ExitStatus, Stdio},
        ptr::null_mut,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
        thread::{self, JoinHandle},
        time::{Duration, Instant},
    };
    use tempfile::TempDir;
    use tokio::sync::watch;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
                SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            },
            SystemInformation::GetSystemDirectoryW,
            Threading::{GetProcessIdOfThread, ResumeThread, CREATE_NO_WINDOW, CREATE_SUSPENDED},
        },
    };

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MaintenanceOp {
        Diagnose,
        TestRemote,
        Cleanup,
    }

    struct JobGuard(HANDLE);

    impl JobGuard {
        fn new() -> Result<Self, String> {
            let h = unsafe { CreateJobObjectW(null_mut(), null_mut()) };
            if h.is_null() {
                return Err("无法创建进程组 Job Object".into());
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                unsafe { CloseHandle(h) };
                return Err("无法配置 Job Object 回收策略".into());
            }
            Ok(Self(h))
        }

        fn assign(&self, child: &Child) -> Result<(), String> {
            let ok = unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE) };
            if ok == 0 {
                return Err("无法将 Worker 纳入 Job Object".into());
            }
            Ok(())
        }

        fn terminate(&self) {
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn powershell_exe() -> PathBuf {
        let mut buf = [0u16; 32768];
        let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        let sys = if n > 0 && n < buf.len() {
            String::from_utf16_lossy(&buf[..n])
        } else {
            r"C:\Windows\System32".to_owned()
        };
        PathBuf::from(sys)
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe")
    }

    struct PreparedDir {
        _temp: TempDir,
        launcher_path: PathBuf,
        config_path: PathBuf,
    }

    fn prepare_worker_dir(
        settings: &Settings,
        device: &Device,
        locked_proxy_port: u16,
        include_smart_worker: bool,
        patch_cleanup: bool,
    ) -> Result<PreparedDir, String> {
        let temp = tempfile::Builder::new()
            .prefix("AgyProxyV3-")
            .tempdir()
            .map_err(|e| format!("无法创建临时目录：{e}"))?;
        let launcher_path = temp.path().join("Launcher.ps1");
        let launcher = launcher_script(patch_cleanup)?;
        fs::write(&launcher_path, script_bytes_with_bom(&launcher))
            .map_err(|e| format!("写入 Launcher.ps1 失败：{e}"))?;
        if include_smart_worker {
            fs::write(
                temp.path().join("SmartWorker.ps1"),
                script_bytes_with_bom(SMART_WORKER_PS1),
            )
            .map_err(|e| format!("写入 SmartWorker.ps1 失败：{e}"))?;
        }

        // In temp config only, mark the single target Enabled=true so Get-RemoteHosts accepts it.
        let mut worker_dev = device.normalized();
        worker_dev.enabled = true;
        let worker_cfg = serde_json::json!({
            "Mode": "REMOTE",
            "ProxyPort": locked_proxy_port,
            "HealthMinutes": settings.health_minutes,
            "AppPath": "",
            "Hosts": [worker_dev],
        });
        let config_path = temp.path().join("settings.json");
        fs::write(
            &config_path,
            serde_json::to_vec_pretty(&worker_cfg).map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("写入临时主机配置失败：{e}"))?;

        Ok(PreparedDir {
            _temp: temp,
            launcher_path,
            config_path,
        })
    }

    #[derive(Clone)]
    pub struct WorkerControl {
        stdin: Arc<Mutex<Option<ChildStdin>>>,
        closing: Arc<AtomicBool>,
    }

    impl WorkerControl {
        pub fn send(&self, cmd: &str) -> bool {
            if self.closing.load(Ordering::SeqCst) {
                return false;
            }
            let mut guard = lock_or_recover(&self.stdin);
            if self.closing.load(Ordering::SeqCst) {
                *guard = None;
                return false;
            }
            let Some(stdin) = guard.as_mut() else {
                return false;
            };
            if writeln!(stdin, "{cmd}").is_err() || stdin.flush().is_err() {
                *guard = None;
                return false;
            }
            true
        }

        pub fn close(&self) {
            self.closing.store(true, Ordering::SeqCst);
            // Never block the stop path on a writer stuck inside a pipe write.
            if let Ok(mut guard) = self.stdin.try_lock() {
                *guard = None;
            }
        }
    }

    fn lock_or_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_cancelled(rx: &watch::Receiver<bool>) -> bool {
        *rx.borrow() || rx.is_closed()
    }

    fn spawn_line_reader<R, F>(
        name: &'static str,
        stream: R,
        mut on_line: F,
    ) -> std::io::Result<JoinHandle<()>>
    where
        R: Read + Send + 'static,
        F: FnMut(String) + Send + 'static,
    {
        thread::Builder::new().name(name.into()).spawn(move || {
            let reader = BufReader::new(stream);
            for line in reader.lines().map_while(Result::ok) {
                if !line.is_empty() {
                    on_line(line);
                }
            }
        })
    }

    fn join_readers(readers: Vec<JoinHandle<()>>) {
        let deadline = Instant::now() + Duration::from_secs(2);
        for handle in readers {
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }

    fn terminate_and_wait(child: &mut Child, job: &JobGuard) -> Result<ExitStatus, String> {
        job.terminate();
        let _ = child.kill();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok(status),
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => {
                    job.terminate();
                    let _ = child.kill();
                    return Err("等待 Worker 强制退出超时".into());
                }
                Err(e) => {
                    job.terminate();
                    return Err(format!("等待 Worker 退出失败：{e}"));
                }
            }
        }
    }

    fn abort_output_readers(
        child: &mut Child,
        job: &JobGuard,
        control: Option<&WorkerControl>,
        readers: Vec<JoinHandle<()>>,
        err: std::io::Error,
    ) -> std::io::Error {
        if let Some(control) = control {
            control.close();
        }
        let _ = terminate_and_wait(child, job);
        join_readers(readers);
        err
    }

    fn spawn_output_readers<F>(
        child: &mut Child,
        job: &JobGuard,
        control: Option<&WorkerControl>,
        on_line: F,
    ) -> std::io::Result<Vec<JoinHandle<()>>>
    where
        F: FnMut(String) + Clone + Send + 'static,
    {
        let mut readers = Vec::new();
        if let Some(stream) = child.stdout.take() {
            match spawn_line_reader("worker-out", stream, on_line.clone()) {
                Ok(handle) => readers.push(handle),
                Err(err) => return Err(abort_output_readers(child, job, control, readers, err)),
            }
        }
        if let Some(stream) = child.stderr.take() {
            match spawn_line_reader("worker-err", stream, on_line) {
                Ok(handle) => readers.push(handle),
                Err(err) => return Err(abort_output_readers(child, job, control, readers, err)),
            }
        }
        Ok(readers)
    }

    fn wait_child_exit(
        child: &mut Child,
        job: &JobGuard,
        cancel_rx: &watch::Receiver<bool>,
    ) -> std::io::Result<i32> {
        loop {
            if is_cancelled(cancel_rx) {
                return Ok(terminate_and_wait(child, job)
                    .ok()
                    .and_then(|status| status.code())
                    .unwrap_or(1));
            }
            match child.try_wait() {
                Ok(Some(status)) => return Ok(status.code().unwrap_or(1)),
                Ok(None) => thread::sleep(Duration::from_millis(25)),
                Err(err) => {
                    let _ = terminate_and_wait(child, job);
                    return Err(err);
                }
            }
        }
    }

    fn resume_worker_thread(child: &Child) -> Result<(), String> {
        let thread = child.main_thread_handle();
        let raw = thread.as_raw_handle() as HANDLE;
        if raw.is_null() {
            return Err("无法获取 Worker 主线程句柄".into());
        }
        unsafe {
            if GetProcessIdOfThread(raw) != child.id() {
                return Err("Worker 主线程归属校验失败".into());
            }
            let previous = ResumeThread(raw);
            if previous == u32::MAX {
                return Err("无法恢复已纳管的 Worker 线程".into());
            }
            if previous != 1 {
                return Err("Worker 主线程挂起计数异常，已拒绝恢复".into());
            }
            Ok(())
        }
    }

    fn spawn_ps(
        prepared: &PreparedDir,
        locked_proxy_port: u16,
        health_minutes: u8,
        smart_worker: bool,
        op_flag: Option<&str>,
        desktop_version: Option<&str>,
        resolved_app: Option<&str>,
    ) -> Result<(Child, JobGuard), String> {
        let open_ssh = ssh::system_ssh().map_err(|_| "缺少 Windows OpenSSH 客户端".to_owned())?;
        if !open_ssh.is_file() {
            return Err("缺少 Windows OpenSSH 客户端 ssh.exe。".into());
        }

        let job = JobGuard::new()?;
        let mut cmd = Command::new(powershell_exe());
        cmd.current_dir(prepared._temp.path())
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&prepared.launcher_path)
            .args(["-Mode", "REMOTE", "-RemoteConfig"])
            .arg(&prepared.config_path)
            .args([
                "-ProxyPort",
                &locked_proxy_port.to_string(),
                "-HealthMinutes",
                &health_minutes.to_string(),
            ]);

        if smart_worker {
            cmd.arg("-SmartWorker");
        }
        if let Some(app) = resolved_app.filter(|s| !s.is_empty()) {
            cmd.args(["-AppPath", app]);
        }
        if let Some(flag) = op_flag {
            cmd.arg(flag);
        }

        cmd.env_remove("AGY_PROXY_SESSION_PIPE")
            .env("ANTIGRAVITY_SSH_BIN", open_ssh)
            .env("AGY_DESKTOP_VERSION", desktop_version.unwrap_or(""))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("无法启动 Windows PowerShell：{e}"))?;
        if let Err(err) = job.assign(&child) {
            // Still suspended: no PowerShell/SSH code has run. Reap our own child only.
            let _ = terminate_and_wait(&mut child, &job);
            return Err(err);
        }
        if let Err(err) = resume_worker_thread(&child) {
            let _ = terminate_and_wait(&mut child, &job);
            return Err(err);
        }
        Ok((child, job))
    }

    pub fn run_smart_worker<F, R>(
        settings: &Settings,
        device: &Device,
        locked_proxy_port: u16,
        desktop_version: Option<&str>,
        stop_rx: watch::Receiver<bool>,
        register_control: R,
        on_line: F,
    ) -> Result<i32, String>
    where
        F: Fn(WorkerLine) + Send + Sync + 'static,
        R: FnOnce(WorkerControl),
    {
        if is_cancelled(&stop_rx) {
            return Ok(1);
        }
        let prepared = prepare_worker_dir(settings, device, locked_proxy_port, true, false)?;
        if is_cancelled(&stop_rx) {
            return Ok(1);
        }
        let (mut child, job) = spawn_ps(
            &prepared,
            locked_proxy_port,
            settings.health_minutes,
            true,
            None,
            desktop_version,
            None,
        )?;
        if is_cancelled(&stop_rx) {
            let _ = terminate_and_wait(&mut child, &job);
            return Ok(1);
        }

        let stdin = child.stdin.take();
        let control = WorkerControl {
            stdin: Arc::new(Mutex::new(stdin)),
            closing: Arc::new(AtomicBool::new(false)),
        };
        register_control(control.clone());

        let cb = Arc::new(on_line);
        let readers = spawn_output_readers(&mut child, &job, Some(&control), move |line| {
            cb(parse_worker_line(&line))
        })
        .map_err(|err| format!("无法启动 Worker 输出读取线程：{err}"))?;

        let status_code = {
            let mut stopped_at: Option<Instant> = None;
            loop {
                if stopped_at.is_none() && is_cancelled(&stop_rx) {
                    control.close();
                    stopped_at = Some(Instant::now());
                }
                match child.try_wait() {
                    Ok(Some(status)) => break status.code().unwrap_or(1),
                    Ok(None) => {}
                    Err(err) => {
                        control.close();
                        let _ = terminate_and_wait(&mut child, &job);
                        join_readers(readers);
                        return Err(format!("等待 Worker 退出失败：{err}"));
                    }
                }
                if let Some(at) = stopped_at {
                    if at.elapsed() >= Duration::from_secs(2) {
                        job.terminate();
                        control.close();
                        break match terminate_and_wait(&mut child, &job) {
                            Ok(status) => status.code().unwrap_or(1),
                            Err(_) => 1,
                        };
                    }
                }
                thread::sleep(Duration::from_millis(25));
            }
        };
        job.terminate();
        control.close();
        join_readers(readers);
        Ok(status_code)
    }

    pub fn diagnose_one_sample(
        settings: &Settings,
        device: &Device,
        locked_proxy_port: u16,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<ServerSample, String> {
        if is_cancelled(&cancel_rx) {
            return Err("刷新已取消或超时。".into());
        }
        let prepared = prepare_worker_dir(settings, device, locked_proxy_port, true, false)?;
        if is_cancelled(&cancel_rx) {
            return Err("刷新已取消或超时。".into());
        }
        let (mut child, job) = spawn_ps(
            &prepared,
            locked_proxy_port,
            settings.health_minutes,
            true,
            Some("-Diagnose"),
            None,
            None,
        )?;
        let _ = child.stdin.take();

        let sample = Arc::new(Mutex::new(None::<ServerSample>));
        let failure = Arc::new(Mutex::new(None::<String>));
        let (sample_cb, failure_cb) = (sample.clone(), failure.clone());
        let readers =
            spawn_output_readers(
                &mut child,
                &job,
                None,
                move |line| match parse_worker_line(&line) {
                    WorkerLine::Sample(s) => *lock_or_recover(&sample_cb) = Some(s),
                    WorkerLine::Error(e) => *lock_or_recover(&failure_cb) = Some(e),
                    _ => {}
                },
            )
            .map_err(|err| format!("无法启动 Worker 输出读取线程：{err}"))?;

        let wait_result = wait_child_exit(&mut child, &job, &cancel_rx);
        job.terminate();
        join_readers(readers);

        if is_cancelled(&cancel_rx) {
            return Err("刷新已取消或超时。".into());
        }
        if let Err(err) = wait_result {
            return Err(format!("等待 Worker 退出失败：{err}"));
        }
        if let Some(err) = lock_or_recover(&failure).take() {
            return Err(err);
        }
        let sample_opt = lock_or_recover(&sample).take();
        sample_opt.ok_or_else(|| "SSH 诊断未返回有效的 Server 状态。".to_owned())
    }

    pub fn run_maintenance<F>(
        op: MaintenanceOp,
        settings: &Settings,
        device: &Device,
        proxy_port: u16,
        cancel_rx: watch::Receiver<bool>,
        on_log: F,
    ) -> Result<(i32, Vec<String>), String>
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        if is_cancelled(&cancel_rx) {
            return Ok((1, Vec::new()));
        }
        // Only explicit -Cleanup gets the guarded launcher; SMART auto-rollback keeps
        // the original embedded script.
        let patch_cleanup = op == MaintenanceOp::Cleanup;
        let prepared = prepare_worker_dir(settings, device, proxy_port, false, patch_cleanup)?;
        if is_cancelled(&cancel_rx) {
            return Ok((1, Vec::new()));
        }
        let flag = match op {
            MaintenanceOp::Diagnose => "-Diagnose",
            MaintenanceOp::TestRemote => "-TestRemote",
            MaintenanceOp::Cleanup => "-Cleanup",
        };
        let app_resolved = launcher::resolve_app_path(&settings.app_path).ok();
        let (mut child, job) = spawn_ps(
            &prepared,
            proxy_port,
            settings.health_minutes,
            false,
            Some(flag),
            None,
            app_resolved.as_deref(),
        )?;
        let _ = child.stdin.take();

        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let cb = Arc::new(on_log);
        let (lines_cb, cb_cb) = (lines.clone(), cb.clone());
        let readers = spawn_output_readers(&mut child, &job, None, move |line| {
            cb_cb(&line);
            lock_or_recover(&lines_cb).push(line);
        })
        .map_err(|err| format!("无法启动维护命令输出读取线程：{err}"))?;

        let wait_result = wait_child_exit(&mut child, &job, &cancel_rx);
        job.terminate();
        join_readers(readers);
        let code = wait_result.map_err(|err| format!("等待维护命令退出失败：{err}"))?;
        let collected = lock_or_recover(&lines).clone();
        Ok((code, collected))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_protocol_parsing_and_bom() {
        assert_eq!(parse_worker_line("AGY_CONNECTING"), WorkerLine::Connecting);
        assert_eq!(parse_worker_line("AGY_OFFLINE"), WorkerLine::Offline);
        assert_eq!(
            parse_worker_line("AGY_READY 4321 29290"),
            WorkerLine::Ready {
                pid: 4321,
                port: 29290
            }
        );
        assert_eq!(
            parse_worker_line("AGY_REFRESHED abc123 ok"),
            WorkerLine::Refreshed {
                id: "abc123".into(),
                result: "ok".into()
            }
        );
        assert_eq!(
            parse_worker_line("AGY_ERROR 远端端口已被占用"),
            WorkerLine::Error("远端端口已被占用".into())
        );

        let sample = parse_worker_line(
            r#"AGY_SAMPLE {"Processes":null,"Installed":["2.43.1"],"Error":null,"ErrorKind":null,"ApiStatus":"OAuth 与 Code Assist 可达"}"#,
        );
        match sample {
            WorkerLine::Sample(s) => {
                assert!(s.processes.is_empty());
                assert_eq!(s.installed, vec!["2.43.1"]);
            }
            other => panic!("unexpected: {other:?}"),
        }

        let bad_sample = parse_worker_line("AGY_SAMPLE {not-json");
        assert!(matches!(bad_sample, WorkerLine::InvalidSample(_)));

        let bom = script_bytes_with_bom("\u{feff}Write-Host '中文'");
        assert_eq!(&bom[..3], &[0xEF, 0xBB, 0xBF]);
        assert_eq!(&bom[3..], "Write-Host '中文'".as_bytes());
    }

    #[test]
    fn explicit_cleanup_guard_only_patches_cleanup_script() {
        let original = launcher_script(false).expect("original launcher");
        assert_eq!(original, LAUNCHER_PS1);
        assert!(!original.contains("listeners=$(ss -H -ltn \"sport = :$oldport\")"));

        let patched = launcher_script(true).expect("patched launcher");
        assert_eq!(
            patched
                .matches("listeners=$(ss -H -ltn \"sport = :$oldport\")")
                .count(),
            1
        );
        let guard_pos = patched
            .find("listeners=$(ss -H -ltn \"sport = :$oldport\")")
            .unwrap();
        let match_pos = patched.find(CLEANUP_BLOCK_ANCHOR).unwrap();
        let remove_pos = patched.find(CLEANUP_REMOVE_ANCHOR).unwrap();
        let flock_pos = patched.find(CLEANUP_FLOCK_ANCHOR).unwrap();
        assert!(flock_pos < match_pos);
        assert!(match_pos < remove_pos);
        assert!(remove_pos < guard_pos);

        let missing_remove = LAUNCHER_PS1.replace(CLEANUP_REMOVE_ANCHOR, "");
        assert!(patch_explicit_cleanup_script(&missing_remove).is_err());
        let missing_flock = LAUNCHER_PS1.replace(CLEANUP_FLOCK_ANCHOR, "");
        assert!(patch_explicit_cleanup_script(&missing_flock).is_err());
        let missing_block = LAUNCHER_PS1.replace(CLEANUP_BLOCK_ANCHOR, "");
        assert!(patch_explicit_cleanup_script(&missing_block).is_err());
        let duplicated_anchor = format!("{LAUNCHER_PS1}{CLEANUP_REMOVE_ANCHOR}");
        assert!(patch_explicit_cleanup_script(&duplicated_anchor).is_err());

        // SMART automatic failure rollback must keep using the unpatched script.
        assert!(!original.contains(CLEANUP_GUARD));
        assert_eq!(original.matches(CLEANUP_REMOVE_ANCHOR).count(), 1);
        assert!(patch_explicit_cleanup_script(&patched).is_err());
    }

    #[cfg(unix)]
    fn run_remote_script(
        home: &std::path::Path,
        action: &str,
        port: u16,
        script: &str,
    ) -> std::process::Output {
        use std::{
            io::Write as _,
            process::{Command, Stdio},
        };
        let mut child = Command::new("sh")
            .arg("-s")
            .arg("--")
            .arg(action)
            .arg(port.to_string())
            .env_clear()
            .env("HOME", home)
            .env(
                "PATH",
                format!(
                    "{}:/usr/local/bin:/usr/bin:/bin",
                    home.join("bin").display()
                ),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn sh");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    #[cfg(unix)]
    fn extract_remote_script(ps1: &str) -> String {
        let marker = "$script:remoteScript = @'";
        let start = ps1.find(marker).expect("remoteScript marker") + marker.len();
        let rest = ps1[start..].strip_prefix('\n').unwrap_or(&ps1[start..]);
        let end = rest.find("\n'@").expect("remoteScript terminator");
        rest[..end].to_owned()
    }

    #[cfg(unix)]
    fn write_fake_ss(home: &std::path::Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = bin.join("ss");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn explicit_cleanup_remote_guard_synthetic() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        write_fake_ss(home, "exit 0");
        let rc = home.join(".bashrc");
        std::fs::write(&rc, "# synthetic rc\n").unwrap();

        let patched = launcher_script(true).expect("patched launcher");
        let script = extract_remote_script(&patched);
        assert!(script.contains("listeners=$(ss -H -ltn \"sport = :$oldport\")"));

        let configure = run_remote_script(home, "configure", 17890, &script);
        assert!(
            configure.status.success(),
            "configure failed: {:?} {:?}",
            String::from_utf8_lossy(&configure.stdout),
            String::from_utf8_lossy(&configure.stderr)
        );
        let configured = std::fs::read_to_string(&rc).unwrap();
        assert!(configured.contains("# >>> AGY AURORA PROXY V2 17890"));

        // Port has a listener: explicit cleanup must refuse and keep the block.
        write_fake_ss(
            home,
            "echo 'LISTEN 0 128 127.0.0.1:17890 0.0.0.0:*'\nexit 0",
        );
        let listening = run_remote_script(home, "remove", 17890, &script);
        assert!(!listening.status.success());
        assert!(String::from_utf8_lossy(&listening.stdout).contains("AGY:CONFIG CONFLICT"));
        assert!(std::fs::read_to_string(&rc)
            .unwrap()
            .contains("# >>> AGY AURORA PROXY V2 17890"));

        // ss failure: refuse as well, block remains.
        write_fake_ss(home, "echo 'ss: synthetic failure' >&2\nexit 1");
        let failed = run_remote_script(home, "remove", 17890, &script);
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stdout).contains("AGY:CONFIG CONFLICT"));
        assert!(std::fs::read_to_string(&rc)
            .unwrap()
            .contains("# >>> AGY AURORA PROXY V2 17890"));

        // No listener: cleanup succeeds and removes only the managed block.
        write_fake_ss(home, "exit 0");
        let clean = run_remote_script(home, "remove", 17890, &script);
        assert!(
            clean.status.success(),
            "cleanup failed: {:?} {:?}",
            String::from_utf8_lossy(&clean.stdout),
            String::from_utf8_lossy(&clean.stderr)
        );
        assert!(String::from_utf8_lossy(&clean.stdout).contains("AGY:CONFIG remove"));
        let after = std::fs::read_to_string(&rc).unwrap();
        assert!(!after.contains("# >>> AGY AURORA PROXY V2"));
        assert!(after.contains("# synthetic rc"));

        // SMART automatic failure rollback uses the unpatched script while its
        // tunnel still listens; `remove` must still succeed there.
        let original = launcher_script(false).expect("original launcher");
        let original_script = extract_remote_script(&original);
        write_fake_ss(home, "exit 0");
        let reconfigure = run_remote_script(home, "configure", 17890, &original_script);
        assert!(reconfigure.status.success());
        write_fake_ss(
            home,
            "echo 'LISTEN 0 128 127.0.0.1:17890 0.0.0.0:*'\nexit 0",
        );
        let rollback = run_remote_script(home, "remove", 17890, &original_script);
        assert!(
            rollback.status.success(),
            "SMART rollback failed: {:?} {:?}",
            String::from_utf8_lossy(&rollback.stdout),
            String::from_utf8_lossy(&rollback.stderr)
        );
        assert!(!std::fs::read_to_string(&rc)
            .unwrap()
            .contains("# >>> AGY AURORA PROXY V2"));
    }
}
