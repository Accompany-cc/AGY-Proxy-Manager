#[cfg(any(windows, test))]
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
#[cfg(any(windows, test))]
use tokio::sync::{oneshot, watch};

#[cfg(any(windows, test))]
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
#[cfg(any(windows, test))]
static NEXT_TUNNEL_GENERATION: AtomicU64 = AtomicU64::new(1);

#[cfg(any(windows, test))]
pub fn random_hex_32() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    format!(
        "{:016x}{:016x}",
        nanos ^ (pid << 32),
        seq.wrapping_mul(0x9e3779b97f4a7c15)
    )
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitSignal {
    Waiting,
    Online,
    Stopped,
}

#[cfg(any(windows, test))]
type SendFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;
#[cfg(any(windows, test))]
type AliveFn = Arc<dyn Fn(u32) -> bool + Send + Sync>;

#[cfg(any(windows, test))]
struct TunnelInner {
    stopped: bool,
    started: bool,
    pid: u32,
    refresh_id: Option<String>,
    refresh_tx: Option<oneshot::Sender<String>>,
    send: Option<SendFn>,
    waiters: usize,
}

#[cfg(any(windows, test))]
pub struct TunnelEntry {
    generation: u64,
    inner: Mutex<TunnelInner>,
    signal_tx: watch::Sender<WaitSignal>,
    signal_rx: watch::Receiver<WaitSignal>,
    process_alive: AliveFn,
    stop_tx: watch::Sender<bool>,
    stop_rx: watch::Receiver<bool>,
}

#[cfg(any(windows, test))]
impl TunnelEntry {
    pub fn new(process_alive: AliveFn) -> Self {
        let (signal_tx, signal_rx) = watch::channel(WaitSignal::Waiting);
        let (stop_tx, stop_rx) = watch::channel(false);
        Self {
            generation: NEXT_TUNNEL_GENERATION.fetch_add(1, Ordering::Relaxed),
            inner: Mutex::new(TunnelInner {
                stopped: false,
                started: false,
                pid: 0,
                refresh_id: None,
                refresh_tx: None,
                send: None,
                waiters: 0,
            }),
            signal_tx,
            signal_rx,
            process_alive,
            stop_tx,
            stop_rx,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn try_add_waiter(&self) -> bool {
        let mut guard = self.inner.lock().unwrap();
        if guard.stopped {
            false
        } else {
            guard.waiters += 1;
            true
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn waiter_count(&self) -> usize {
        self.inner.lock().unwrap().waiters
    }

    pub fn is_stopped(&self) -> bool {
        self.inner.lock().unwrap().stopped
    }

    fn mark_stopped(&self, guard: &mut TunnelInner) {
        guard.stopped = true;
        guard.pid = 0;
        guard.refresh_id = None;
        if let Some(tx) = guard.refresh_tx.take() {
            let _ = tx.send("任务已结束，刷新取消。".into());
        }
        let _ = self.signal_tx.send_replace(WaitSignal::Stopped);
        let _ = self.stop_tx.send_replace(true);
    }

    /// Remove one request waiter. The last waiter leaving an unstarted
    /// preparation stops it (under the same lock as `online`, so a tunnel that
    /// became ready concurrently is never torn down). Returns true when the
    /// caller should remove this entry from the session map.
    pub fn remove_waiter(&self) -> bool {
        let mut guard = self.inner.lock().unwrap();
        if guard.waiters == 0 {
            return false;
        }
        guard.waiters -= 1;
        if guard.waiters == 0 && !guard.started {
            self.mark_stopped(&mut guard);
            true
        } else {
            false
        }
    }

    pub fn set_send(&self, send: SendFn) {
        self.inner.lock().unwrap().send = Some(send);
    }

    pub fn pid(&self) -> u32 {
        self.inner.lock().unwrap().pid
    }

    pub fn is_alive(&self) -> bool {
        let pid = self.inner.lock().unwrap().pid;
        pid > 0 && (self.process_alive)(pid)
    }

    pub fn online(&self, id: u32) -> bool {
        let mut guard = self.inner.lock().unwrap();
        if guard.stopped || id == 0 {
            return false;
        }
        guard.pid = id;
        guard.started = true;
        let _ = self.signal_tx.send_replace(WaitSignal::Online);
        true
    }

    pub fn offline(&self) {
        let mut guard = self.inner.lock().unwrap();
        guard.pid = 0;
        if !guard.stopped {
            let _ = self.signal_tx.send_replace(WaitSignal::Waiting);
        }
    }

    pub fn detect_exit(&self) -> bool {
        let send = {
            let mut guard = self.inner.lock().unwrap();
            if guard.pid == 0 || (self.process_alive)(guard.pid) {
                return false;
            }
            guard.pid = 0;
            if !guard.stopped {
                let _ = self.signal_tx.send_replace(WaitSignal::Waiting);
            }
            guard.send.clone()
        };
        if let Some(s) = send {
            let _ = s("recover");
        }
        true
    }

    pub async fn wait_ready(&self, mut cancel_rx: watch::Receiver<bool>) -> bool {
        loop {
            if *cancel_rx.borrow() {
                return false;
            }
            let (should_recover, send, mut rx) = {
                let mut guard = self.inner.lock().unwrap();
                if guard.stopped {
                    return false;
                }
                if guard.pid > 0 && (self.process_alive)(guard.pid) {
                    return true;
                }
                if guard.pid > 0 {
                    guard.pid = 0;
                    let _ = self.signal_tx.send_replace(WaitSignal::Waiting);
                    (true, guard.send.clone(), None)
                } else {
                    let mut rx = self.signal_rx.clone();
                    // Mark the current signal seen while still holding the lock so a
                    // stop/online sent right after cannot be missed.
                    rx.borrow_and_update();
                    if *rx.borrow() == WaitSignal::Stopped {
                        return false;
                    }
                    (false, None, Some(rx))
                }
            };
            if should_recover {
                if let Some(s) = send {
                    let _ = s("recover");
                }
                continue;
            }
            let Some(mut rx) = rx.take() else {
                continue;
            };
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => return false,
                res = rx.changed() => {
                    if res.is_err() {
                        return false;
                    }
                    if *rx.borrow() == WaitSignal::Stopped {
                        return false;
                    }
                }
            }
        }
    }

    pub async fn refresh(&self, mut cancel_rx: watch::Receiver<bool>) -> String {
        let id = random_hex_32();
        let (tx, rx) = oneshot::channel();
        let send = {
            let mut guard = self.inner.lock().unwrap();
            if guard.stopped {
                return "任务已结束。".into();
            }
            if !guard.started {
                return "正在准备，暂不重复检查。".into();
            }
            if guard.refresh_id.is_some() {
                return "正在检查。".into();
            }
            guard.refresh_id = Some(id.clone());
            guard.refresh_tx = Some(tx);
            guard.send.clone()
        };

        let sent = send.is_some_and(|f| f(&format!("refresh {id}")));
        if !sent {
            self.clear_refresh(&id);
            return "刷新指令发送失败。".into();
        }

        let res = tokio::select! {
            biased;
            _ = cancel_rx.changed() => "刷新取消或超时。".to_owned(),
            ans = rx => ans.unwrap_or_else(|_| "任务已结束，刷新取消。".to_owned()),
        };
        self.clear_refresh(&id);
        res
    }

    fn clear_refresh(&self, id: &str) {
        let mut guard = self.inner.lock().unwrap();
        if guard.refresh_id.as_deref() == Some(id) {
            guard.refresh_id = None;
            guard.refresh_tx = None;
        }
    }

    pub fn acknowledge(&self, id: &str, result: &str) {
        let mut guard = self.inner.lock().unwrap();
        if guard.refresh_id.as_deref() != Some(id) {
            return;
        }
        guard.refresh_id = None;
        if let Some(tx) = guard.refresh_tx.take() {
            let msg = match result {
                "ok" => "已更新核心 API 和 Server 状态。",
                "offline" => "隧道不可用，检查未通过。",
                _ => "Server 状态检查未完成。",
            };
            let _ = tx.send(msg.to_owned());
        }
    }

    pub fn stop(&self) {
        let mut guard = self.inner.lock().unwrap();
        self.mark_stopped(&mut guard);
    }

    pub fn stop_receiver(&self) -> watch::Receiver<bool> {
        self.stop_rx.clone()
    }
}

#[cfg(windows)]
pub use win::*;

#[cfg(windows)]
mod win {
    use super::{random_hex_32, TunnelEntry};
    #[cfg(not(test))]
    use crate::ssh;
    use crate::{
        auth::AuthQueue,
        config::{Device, Settings},
        identity::{decode_pipe_target, Target, TargetKey},
        launcher,
        status::{ServerSample, ServerStatus},
        worker::{self, WorkerLine},
    };
    use std::{
        collections::{HashMap, HashSet},
        ffi::{c_void, OsString},
        io,
        os::windows::{
            ffi::OsStringExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        path::Path,
        ptr::null_mut,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
        time::Duration,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::windows::named_pipe::{NamedPipeServer, PipeMode, ServerOptions},
        sync::watch,
        task::JoinSet,
        time::timeout,
    };
    use windows_sys::Win32::{
        Foundation::{LocalFree, HANDLE},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1,
            },
            GetTokenInformation, TokenUser, SECURITY_ATTRIBUTES, SECURITY_MAX_SID_SIZE,
            TOKEN_QUERY, TOKEN_USER,
        },
        System::Threading::{
            GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenProcessToken,
            QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    };

    fn is_ssh_process_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let _guard = OwnedHandle::from_raw_handle(handle);
            let mut exit_code = 0u32;
            if GetExitCodeProcess(handle, &mut exit_code) == 0 || exit_code != 259 {
                return false; // not STILL_ACTIVE
            }
            let mut buf = vec![0u16; 512];
            let mut size = buf.len() as u32;
            if QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) == 0 || size == 0
            {
                return false;
            }
            let image = OsString::from_wide(&buf[..size as usize]);
            Path::new(&image)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("ssh.exe"))
        }
    }

    struct OwnedSecurityDescriptor(*mut c_void);
    impl Drop for OwnedSecurityDescriptor {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    fn current_user_security_descriptor() -> io::Result<OwnedSecurityDescriptor> {
        unsafe {
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = OwnedHandle::from_raw_handle(token);
            let mut user = [0usize;
                (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize)
                    .div_ceil(size_of::<usize>())];
            let mut needed = 0u32;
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
            let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
            let mut sid_str = null_mut();
            if ConvertSidToStringSidW(sid, &mut sid_str) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut len = 0usize;
            while *sid_str.add(len) != 0 {
                len += 1;
            }
            let sid_text = String::from_utf16_lossy(std::slice::from_raw_parts(sid_str, len));
            LocalFree(sid_str.cast());

            // Explicit DACL granting Generic All ONLY to current user SID (protected from inheritance).
            let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid_text})")
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut sd: *mut c_void = null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(OwnedSecurityDescriptor(sd))
        }
    }

    pub fn create_current_user_pipe(pipe_name: &str, first: bool) -> io::Result<NamedPipeServer> {
        let addr = format!(r"\\.\pipe\{pipe_name}");
        let sd = current_user_security_descriptor()?;
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: 0,
        };
        let mut opts = ServerOptions::new();
        opts.access_inbound(true)
            .access_outbound(true)
            .pipe_mode(PipeMode::Byte)
            .in_buffer_size(4096)
            .out_buffer_size(4096)
            .reject_remote_clients(true)
            .first_pipe_instance(first);
        unsafe {
            opts.create_with_security_attributes_raw(
                &addr,
                (&mut sa as *mut SECURITY_ATTRIBUTES).cast(),
            )
        }
    }

    struct SessionState {
        disposed: bool,
        tunnels: HashMap<TargetKey, Arc<TunnelEntry>>,
        authorized: HashSet<TargetKey>,
        reports: HashMap<TargetKey, ServerStatus>,
        requested: Vec<TargetKey>,
        active_tasks: Vec<tokio::task::JoinHandle<()>>,
    }

    /// Identifies one concrete tunnel preparation. Every retry creates a new
    /// `TunnelEntry` with a fresh generation, so callbacks/cleanup from an old
    /// preparation can be ignored once the entry is gone or replaced.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct PrepContext {
        generation: u64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FinishReason {
        Stop,
        LastWaiter,
    }

    struct TunnelWaiter<'a> {
        tunnel: &'a TunnelEntry,
        session: &'a SmartSession,
        key: &'a TargetKey,
        context: PrepContext,
    }

    impl Drop for TunnelWaiter<'_> {
        fn drop(&mut self) {
            self.session.finish_current(
                self.key,
                self.context,
                self.tunnel,
                FinishReason::LastWaiter,
                None,
            );
        }
    }

    fn cancelled_status(authorized: bool) -> ServerStatus {
        if authorized {
            ServerStatus::simple(
                "已断开",
                "已取消本次连接准备，请在 AGY 中重新连接。",
                launcher::now_hms(),
            )
        } else {
            ServerStatus::simple(
                "未授权",
                "已取消本次连接，刷新不会访问此设备。",
                launcher::now_hms(),
            )
        }
    }

    type StatusCb = Arc<dyn Fn(&TargetKey, ServerStatus) + Send + Sync>;
    type LogCb = Arc<dyn Fn(&str) + Send + Sync>;

    #[cfg(test)]
    pub(super) type MockWorkerFn = Arc<dyn Fn(&Device) -> Option<u32> + Send + Sync>;

    const PIPE_POOL_SIZE: usize = 32;
    const REQUEST_TIMEOUT: Duration = Duration::from_secs(95);

    fn new_prep_context(tunnel: &TunnelEntry) -> PrepContext {
        PrepContext {
            generation: tunnel.generation(),
        }
    }

    fn is_current_generation(state: &SessionState, key: &TargetKey, context: PrepContext) -> bool {
        state
            .tunnels
            .get(key)
            .is_some_and(|tunnel| tunnel.generation() == context.generation)
    }

    fn context_active(state: &SessionState, key: &TargetKey, context: PrepContext) -> bool {
        !state.disposed && is_current_generation(state, key, context)
    }

    enum RequestError {
        Disconnected,
        Malformed,
        Shutdown,
    }

    async fn wait_true(rx: &mut watch::Receiver<bool>) {
        loop {
            if *rx.borrow() {
                return;
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    }

    pub struct SmartSession {
        pub pipe_name: String,
        pub locked_proxy_port: u16,
        pub client_version: Option<String>,
        settings: Settings,
        auth_queue: AuthQueue,
        auth_timeout: Duration,
        request_timeout: Duration,
        #[cfg(test)]
        mock_worker: Option<MockWorkerFn>,
        shutdown_tx: watch::Sender<bool>,
        shutdown_rx: watch::Receiver<bool>,
        state: Arc<Mutex<SessionState>>,
        publish_lock: Mutex<()>,
        on_status: StatusCb,
        on_log: LogCb,
    }

    impl SmartSession {
        pub fn start<FS, FL>(
            settings: Settings,
            locked_proxy_port: u16,
            client_version: Option<String>,
            auth_queue: AuthQueue,
            on_status: FS,
            on_log: FL,
        ) -> Result<Arc<Self>, String>
        where
            FS: Fn(&TargetKey, ServerStatus) + Send + Sync + 'static,
            FL: Fn(&str) + Send + Sync + 'static,
        {
            Self::start_with_options(
                settings,
                locked_proxy_port,
                client_version,
                auth_queue,
                Duration::from_secs(94),
                #[cfg(test)]
                None,
                on_status,
                on_log,
            )
        }

        #[allow(clippy::too_many_arguments)]
        pub(super) fn start_with_options<FS, FL>(
            settings: Settings,
            locked_proxy_port: u16,
            client_version: Option<String>,
            auth_queue: AuthQueue,
            auth_timeout: Duration,
            #[cfg(test)] mock_worker: Option<MockWorkerFn>,
            on_status: FS,
            on_log: FL,
        ) -> Result<Arc<Self>, String>
        where
            FS: Fn(&TargetKey, ServerStatus) + Send + Sync + 'static,
            FL: Fn(&str) + Send + Sync + 'static,
        {
            Self::start_with_durations(
                settings,
                locked_proxy_port,
                client_version,
                auth_queue,
                auth_timeout,
                REQUEST_TIMEOUT,
                #[cfg(test)]
                mock_worker,
                on_status,
                on_log,
            )
        }

        #[allow(clippy::too_many_arguments)]
        pub(super) fn start_with_durations<FS, FL>(
            settings: Settings,
            locked_proxy_port: u16,
            client_version: Option<String>,
            auth_queue: AuthQueue,
            auth_timeout: Duration,
            request_timeout: Duration,
            #[cfg(test)] mock_worker: Option<MockWorkerFn>,
            on_status: FS,
            on_log: FL,
        ) -> Result<Arc<Self>, String>
        where
            FS: Fn(&TargetKey, ServerStatus) + Send + Sync + 'static,
            FL: Fn(&str) + Send + Sync + 'static,
        {
            #[cfg(not(test))]
            {
                let ssh_path =
                    ssh::system_ssh().map_err(|_| "缺少 Windows OpenSSH 客户端。".to_owned())?;
                if !ssh_path.is_file() {
                    return Err("缺少 Windows OpenSSH 客户端 ssh.exe。".into());
                }
            }

            let pipe_name = format!("agy-smart-{}", random_hex_32());
            let first_server = create_current_user_pipe(&pipe_name, true)
                .map_err(|e| format!("无法创建当前用户授权管道：{e}"))?;
            // Create the remaining listener instances up front so a client burst never sees
            // a half-closed listener and multiple connections can be queued while one is
            // being accepted.
            let mut listener_pool = Vec::with_capacity(PIPE_POOL_SIZE);
            listener_pool.push(first_server);
            for _ in 1..PIPE_POOL_SIZE {
                listener_pool.push(
                    create_current_user_pipe(&pipe_name, false)
                        .map_err(|e| format!("无法创建当前用户授权管道：{e}"))?,
                );
            }

            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let session = Arc::new(Self {
                pipe_name,
                locked_proxy_port,
                client_version,
                settings,
                auth_queue,
                auth_timeout,
                request_timeout,
                #[cfg(test)]
                mock_worker,
                shutdown_tx,
                shutdown_rx,
                state: Arc::new(Mutex::new(SessionState {
                    disposed: false,
                    tunnels: HashMap::new(),
                    authorized: HashSet::new(),
                    reports: HashMap::new(),
                    requested: Vec::new(),
                    active_tasks: Vec::new(),
                })),
                publish_lock: Mutex::new(()),
                on_status: Arc::new(on_status),
                on_log: Arc::new(on_log),
            });

            let sess_loop = session.clone();
            let handle = tokio::spawn(async move {
                sess_loop.accept_loop(listener_pool).await;
            });
            session.state.lock().unwrap().active_tasks.push(handle);
            Ok(session)
        }

        pub fn remote_port_for(&self, key: &TargetKey) -> u16 {
            self.settings.resolve_remote_port(key)
        }

        fn device_for(&self, key: &TargetKey) -> Device {
            let remote_proxy_port = self.remote_port_for(key);
            let name = self
                .settings
                .hosts
                .iter()
                .find(|d| d.key() == *key)
                .map(|d| d.name.clone())
                .unwrap_or_default();
            Device {
                name,
                host: key.host.clone(),
                user: key.user.clone(),
                port: key.port,
                remote_proxy_port,
                enabled: true,
            }
        }

        fn store_report(
            &self,
            state: &mut SessionState,
            key: &TargetKey,
            mut report: ServerStatus,
        ) -> ServerStatus {
            report.session_client = self.client_version.clone();
            if !state.requested.contains(key) {
                state.requested.insert(0, key.clone());
            }
            state.reports.insert(key.clone(), report.clone());
            report
        }

        fn publish(&self, key: &TargetKey, report: ServerStatus) {
            let _publish_guard = self.publish_lock.lock().unwrap();
            let report = {
                let mut guard = self.state.lock().unwrap();
                self.store_report(&mut guard, key, report)
            };
            (self.on_status)(key, report);
        }

        /// Publish a status only while `context` is still the live preparation for
        /// `key`. Stale supervision/auth callbacks from a cancelled attempt must
        /// never overwrite a retry's status or send a late allow.
        fn publish_if_current(
            &self,
            key: &TargetKey,
            context: PrepContext,
            report: ServerStatus,
        ) -> bool {
            let _publish_guard = self.publish_lock.lock().unwrap();
            let report = {
                let mut guard = self.state.lock().unwrap();
                if !context_active(&guard, key, context) {
                    return false;
                }
                self.store_report(&mut guard, key, report)
            };
            (self.on_status)(key, report);
            true
        }

        fn is_context_current(&self, key: &TargetKey, context: PrepContext) -> bool {
            let state = self.state.lock().unwrap();
            context_active(&state, key, context)
        }

        /// Finish the current preparation generation under one state lock, release it
        /// before `on_status`, and keep publication ordered with `publish_if_current`.
        fn finish_current(
            &self,
            key: &TargetKey,
            context: PrepContext,
            tunnel: &TunnelEntry,
            reason: FinishReason,
            report: Option<ServerStatus>,
        ) -> bool {
            let _publish_guard = self.publish_lock.lock().unwrap();
            let report = {
                let mut state = self.state.lock().unwrap();
                let last_waiter = reason == FinishReason::LastWaiter;
                if last_waiter && !tunnel.remove_waiter() {
                    return false;
                }
                if !is_current_generation(&state, key, context) {
                    return false;
                }
                if state.disposed {
                    if last_waiter {
                        state.tunnels.remove(key);
                    }
                    return false;
                }
                let report = match reason {
                    FinishReason::LastWaiter => {
                        Some(cancelled_status(state.authorized.contains(key)))
                    }
                    FinishReason::Stop => {
                        tunnel.stop();
                        report
                    }
                };
                state.tunnels.remove(key);
                report.map(|report| self.store_report(&mut state, key, report))
            };
            if let Some(report) = report {
                (self.on_status)(key, report);
            }
            true
        }

        pub fn report(&self, key: &TargetKey) -> Option<ServerStatus> {
            self.state.lock().unwrap().reports.get(key).cloned()
        }

        pub fn requested_keys(&self) -> Vec<TargetKey> {
            self.state.lock().unwrap().requested.clone()
        }

        pub fn has_active_tunnel(&self, key: &TargetKey) -> bool {
            self.state.lock().unwrap().tunnels.contains_key(key)
        }

        pub fn check_local_processes(&self) {
            let snapshot: Vec<(TargetKey, Arc<TunnelEntry>)> = {
                let guard = self.state.lock().unwrap();
                guard
                    .tunnels
                    .iter()
                    .map(|(k, t)| (k.clone(), t.clone()))
                    .collect()
            };
            for (key, tunnel) in snapshot {
                if tunnel.detect_exit() {
                    let context = new_prep_context(&tunnel);
                    self.publish_if_current(
                        &key,
                        context,
                        ServerStatus::simple(
                            "隧道重连中",
                            "本机 SSH 进程已退出，等待健康检查恢复。",
                            launcher::now_hms(),
                        ),
                    );
                }
            }
        }

        pub async fn refresh_all(&self) -> Vec<(TargetKey, String)> {
            let targets: Vec<TargetKey> = {
                let guard = self.state.lock().unwrap();
                if guard.disposed {
                    return Vec::new();
                }
                guard.authorized.iter().cloned().collect()
            };
            let mut results = Vec::with_capacity(targets.len());
            let mut futures = Vec::with_capacity(targets.len());
            for key in targets {
                futures.push(self.refresh_one(key));
            }
            for fut in futures {
                results.push(fut.await);
            }
            results
        }

        async fn refresh_one(&self, key: TargetKey) -> (TargetKey, String) {
            let (tunnel, previous) = {
                let guard = self.state.lock().unwrap();
                (
                    guard.tunnels.get(&key).cloned(),
                    guard.reports.get(&key).cloned(),
                )
            };

            let (cancel_tx, cancel_rx) = watch::channel(false);
            let mut sd_rx = self.shutdown_rx.clone();
            let cancel_tx_timer = cancel_tx.clone();
            let timer_task = tokio::spawn(async move {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(45)) => {
                        let _ = cancel_tx_timer.send(true);
                    }
                    _ = sd_rx.changed() => {
                        if *sd_rx.borrow() {
                            let _ = cancel_tx_timer.send(true);
                        }
                    }
                }
            });

            let result = if let Some(t) = tunnel {
                t.refresh(cancel_rx).await
            } else {
                let settings = self.settings.clone();
                let device = self.device_for(&key);
                let port = self.locked_proxy_port;
                let client_ver = self.client_version.clone();
                let sample_res = tokio::task::spawn_blocking(move || {
                    worker::diagnose_one_sample(&settings, &device, port, cancel_rx)
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));

                match sample_res {
                    Ok(sample) => {
                        let observed = ServerStatus::from_sample(
                            &sample,
                            client_ver.as_deref(),
                            None,
                            None,
                            launcher::now_hms(),
                        );
                        let stale = {
                            let mut guard = self.state.lock().unwrap();
                            if guard.disposed
                                || guard.tunnels.contains_key(&key)
                                || guard.reports.get(&key) != previous.as_ref()
                            {
                                true
                            } else {
                                guard.reports.insert(key.clone(), observed.clone());
                                false
                            }
                        };
                        if stale {
                            "会话状态已更改，忽略旧结果。".into()
                        } else {
                            (self.on_status)(&key, observed.clone());
                            format!("{}：{}", observed.display_state, observed.reason)
                        }
                    }
                    Err(err) => {
                        if *self.shutdown_rx.borrow() {
                            "会话已结束，刷新取消。".into()
                        } else {
                            format!("检测未完成：{err}")
                        }
                    }
                }
            };

            let _ = cancel_tx.send(true);
            timer_task.abort();
            (key, result)
        }

        async fn accept_loop(self: Arc<Self>, listener_pool: Vec<NamedPipeServer>) {
            let mut shutdown_rx = self.shutdown_rx.clone();
            let mut acceptors = JoinSet::new();
            for pipe in listener_pool {
                acceptors.spawn(async move {
                    pipe.connect().await?;
                    Ok::<NamedPipeServer, io::Error>(pipe)
                });
            }
            loop {
                let joined = tokio::select! {
                    biased;
                    _ = wait_true(&mut shutdown_rx) => break,
                    res = acceptors.join_next() => res,
                };
                let Some(joined) = joined else {
                    break;
                };
                match joined {
                    Ok(Ok(client_pipe)) => {
                        let sess = self.clone();
                        let jh = tokio::spawn(async move {
                            sess.serve_client(client_pipe).await;
                        });
                        {
                            let mut guard = self.state.lock().unwrap();
                            guard.active_tasks.retain(|h| !h.is_finished());
                            if guard.disposed {
                                jh.abort();
                                break;
                            }
                            guard.active_tasks.push(jh);
                        }
                        match create_current_user_pipe(&self.pipe_name, false) {
                            Ok(next) => {
                                acceptors.spawn(async move {
                                    next.connect().await?;
                                    Ok::<NamedPipeServer, io::Error>(next)
                                });
                            }
                            Err(err) => {
                                (self.on_log)(&format!("[智能] 无法重建管道实例：{err}"));
                                break;
                            }
                        }
                    }
                    Ok(Err(err)) => {
                        (self.on_log)(&format!("[智能] 管道监听异常：{err}"));
                        break;
                    }
                    Err(join_err) => {
                        (self.on_log)(&format!("[智能] 管道监听任务异常：{join_err}"));
                        break;
                    }
                }
            }
            acceptors.abort_all();
        }

        async fn wait_for_peer_close(pipe: &NamedPipeServer) -> RequestError {
            let mut scratch = [0u8; 1];
            loop {
                if pipe.readable().await.is_err() {
                    return RequestError::Disconnected;
                }
                match pipe.try_read(&mut scratch) {
                    Ok(0) => return RequestError::Disconnected,
                    Ok(_) => return RequestError::Malformed,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(_) => return RequestError::Disconnected,
                }
            }
        }

        async fn serve_client(self: Arc<Self>, mut pipe: NamedPipeServer) {
            let outcome = timeout(self.request_timeout, async {
                let shutdown_rx = self.shutdown_rx.clone();
                if *shutdown_rx.borrow() {
                    return Err(RequestError::Shutdown);
                }
                let mut buf = [0u8; 2048];
                let mut len = 0usize;
                let mut cancel_for_read = shutdown_rx.clone();
                loop {
                    if len >= buf.len() {
                        return Err(RequestError::Malformed);
                    }
                    if *shutdown_rx.borrow() {
                        return Err(RequestError::Shutdown);
                    }
                    let n = tokio::select! {
                        biased;
                        _ = wait_true(&mut cancel_for_read) => return Err(RequestError::Shutdown),
                        res = pipe.read(&mut buf[len..]) => res.map_err(|_| RequestError::Disconnected)?,
                    };
                    if n == 0 {
                        return Err(RequestError::Disconnected);
                    }
                    len += n;
                    if buf[len - 1] == b'\n' {
                        break;
                    }
                }
                let target = decode_pipe_target(&buf[..len]).map_err(|_| RequestError::Malformed)?;
                let mut cancel_for_wait = shutdown_rx.clone();
                let ok = {
                    let peer = Self::wait_for_peer_close(&pipe);
                    tokio::pin!(peer);
                    tokio::select! {
                        biased;
                        _ = wait_true(&mut cancel_for_wait) => return Err(RequestError::Shutdown),
                        err = &mut peer => return Err(err),
                        res = self.prepare_target(target, shutdown_rx.clone()) => res,
                    }
                };
                if *shutdown_rx.borrow() {
                    return Err(RequestError::Shutdown);
                }
                let byte = if ok { 1u8 } else { 0u8 };
                let mut cancel_for_write = shutdown_rx.clone();
                tokio::select! {
                    biased;
                    _ = wait_true(&mut cancel_for_write) => Err(RequestError::Shutdown),
                    res = async {
                        pipe.write_all(&[byte]).await.map_err(|_| RequestError::Disconnected)?;
                        pipe.flush().await.map_err(|_| RequestError::Disconnected)?;
                        Ok(())
                    } => res,
                }
            })
            .await;

            match outcome {
                Err(_elapsed) if !*self.shutdown_rx.borrow() => {
                    (self.on_log)("[智能] 连接准备超时，请在 AGY 中重试。");
                }
                Ok(Err(RequestError::Malformed)) if !*self.shutdown_rx.borrow() => {
                    (self.on_log)("[智能] 收到无效的管道请求，已拒绝连接。");
                }
                Ok(Err(RequestError::Disconnected)) if !*self.shutdown_rx.borrow() => {
                    (self.on_log)("[智能] 当前连接准备超时或请求已中断，请在 AGY 中重试。");
                }
                _ => {}
            }
        }

        async fn prepare_target(
            self: &Arc<Self>,
            target: Target,
            cancel_rx: watch::Receiver<bool>,
        ) -> bool {
            let key = target.key();
            let device = self.device_for(&key);
            let (tunnel, context) = {
                let mut guard = self.state.lock().unwrap();
                if guard.disposed {
                    return false;
                }
                let existing = guard
                    .tunnels
                    .get(&key)
                    .cloned()
                    .filter(|tunnel| !tunnel.is_stopped());
                if let Some(existing) = existing {
                    if !existing.try_add_waiter() {
                        return false;
                    }
                    (existing.clone(), new_prep_context(&existing))
                } else {
                    if guard.tunnels.contains_key(&key) {
                        guard.tunnels.remove(&key);
                    }
                    #[cfg(test)]
                    let alive_fn: Arc<dyn Fn(u32) -> bool + Send + Sync> =
                        if self.mock_worker.is_some() {
                            Arc::new(|pid| pid != 0)
                        } else {
                            Arc::new(is_ssh_process_alive)
                        };
                    #[cfg(not(test))]
                    let alive_fn: Arc<dyn Fn(u32) -> bool + Send + Sync> =
                        Arc::new(is_ssh_process_alive);
                    let created = Arc::new(TunnelEntry::new(alive_fn));
                    let context = new_prep_context(&created);
                    if !created.try_add_waiter() {
                        return false;
                    }
                    guard.tunnels.insert(key.clone(), created.clone());
                    let sess = self.clone();
                    let key_sup = key.clone();
                    let dev_sup = device.clone();
                    let tun_sup = created.clone();
                    let handle = tokio::spawn(async move {
                        sess.run_preparation(key_sup, dev_sup, tun_sup, context)
                            .await;
                    });
                    guard.active_tasks.retain(|h| !h.is_finished());
                    guard.active_tasks.push(handle);
                    (created, context)
                }
            };
            let _waiter = TunnelWaiter {
                tunnel: tunnel.as_ref(),
                session: self.as_ref(),
                key: &key,
                context,
            };

            if tunnel.wait_ready(cancel_rx).await {
                true
            } else {
                (self.on_log)(&format!(
                    "[智能] {} 当前没有可用隧道，未放行本次连接。",
                    key.address()
                ));
                false
            }
        }

        async fn run_preparation(
            self: Arc<Self>,
            key: TargetKey,
            device: Device,
            tunnel: Arc<TunnelEntry>,
            context: PrepContext,
        ) {
            if tunnel.is_stopped() || *self.shutdown_rx.borrow() {
                return;
            }
            let already_authorized = {
                let state = self.state.lock().unwrap();
                context_active(&state, &key, context) && state.authorized.contains(&key)
            };

            if !already_authorized {
                if !self.publish_if_current(
                    &key,
                    context,
                    ServerStatus::simple(
                        "等待授权",
                        "请确认本次会话的代理请求。",
                        launcher::now_hms(),
                    ),
                ) {
                    return;
                }
                (self.on_log)(&format!(
                    "[智能] AGY 请求连接 {}。本次会话首次连接需确认。",
                    key.address()
                ));

                let (auth_cancel_tx, auth_cancel_rx) = watch::channel(false);
                let timed_out_flag = Arc::new(AtomicBool::new(false));
                let timer_tx = auth_cancel_tx.clone();
                let timer_timed_out = timed_out_flag.clone();
                let auth_timeout = self.auth_timeout;
                let mut timer_stop_rx = tunnel.stop_receiver();
                let mut timer_sd_rx = self.shutdown_rx.clone();
                let timer_guard = tokio::spawn(async move {
                    if *timer_stop_rx.borrow() || *timer_sd_rx.borrow() {
                        let _ = timer_tx.send(true);
                        return;
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(auth_timeout) => {
                            timer_timed_out.store(true, Ordering::SeqCst);
                            let _ = timer_tx.send(true);
                        }
                        _ = wait_true(&mut timer_stop_rx) => {
                            let _ = timer_tx.send(true);
                        }
                        _ = wait_true(&mut timer_sd_rx) => {
                            let _ = timer_tx.send(true);
                        }
                    }
                });
                let approved = self
                    .auth_queue
                    .prompt(&device, self.locked_proxy_port, auth_cancel_rx)
                    .await;
                let _ = auth_cancel_tx.send(true);
                timer_guard.abort();

                let shutdown = *self.shutdown_rx.borrow();
                let timed_out = timed_out_flag.load(Ordering::SeqCst) && !shutdown;
                let stopped = tunnel.is_stopped() || shutdown;
                if !approved || timed_out || stopped {
                    if !shutdown {
                        if approved && (stopped || timed_out) {
                            (self.on_log)(&format!("[智能] 已忽略 {} 的迟到授权。", key.address()));
                        }
                        if stopped && !timed_out {
                            (self.on_log)(&format!("[智能] {} 的共享准备已取消。", key.address()));
                        }
                    }
                    let report = if shutdown {
                        None
                    } else if timed_out && !stopped {
                        Some(ServerStatus::simple(
                            "连接超时",
                            "AGY 的本次连接已超时，请在 AGY 中重新连接。",
                            launcher::now_hms(),
                        ))
                    } else {
                        Some(cancelled_status(false))
                    };
                    if report.is_some() {
                        (self.on_log)(&format!("[智能] 未准备 {}，已取消连接。", key.address()));
                    }
                    self.finish_current(&key, context, &tunnel, FinishReason::Stop, report);
                    return;
                }

                let approved_currently = {
                    let mut guard = self.state.lock().unwrap();
                    if context_active(&guard, &key, context)
                        && !tunnel.is_stopped()
                        && !*self.shutdown_rx.borrow()
                    {
                        guard.authorized.insert(key.clone());
                        true
                    } else {
                        false
                    }
                };
                if !approved_currently {
                    let report = if *self.shutdown_rx.borrow() {
                        None
                    } else {
                        Some(cancelled_status(false))
                    };
                    self.finish_current(&key, context, &tunnel, FinishReason::Stop, report);
                    return;
                }
            }

            if tunnel.is_stopped()
                || *self.shutdown_rx.borrow()
                || !self.is_context_current(&key, context)
            {
                return;
            }
            if !self.publish_if_current(
                &key,
                context,
                ServerStatus::simple(
                    "准备代理中",
                    "正在检查本机代理与 OpenSSH。",
                    launcher::now_hms(),
                ),
            ) {
                return;
            }
            self.supervise_worker(key, device, tunnel, context).await;
        }

        async fn supervise_worker(
            self: Arc<Self>,
            key: TargetKey,
            device: Device,
            tunnel: Arc<TunnelEntry>,
            context: PrepContext,
        ) {
            struct SupState {
                failure: Option<String>,
                sample: Option<ServerSample>,
                health_error: Option<String>,
                local_port: u16,
            }
            let sup = Arc::new(Mutex::new(SupState {
                failure: None,
                sample: None,
                health_error: None,
                local_port: self.locked_proxy_port,
            }));

            let apply_sample = {
                let sess = self.clone();
                let key = key.clone();
                let tunnel = tunnel.clone();
                let sup = sup.clone();
                move || {
                    let (sample_opt, port) = {
                        let mut g = sup.lock().unwrap();
                        if !tunnel.is_alive() {
                            return;
                        }
                        (g.sample.take(), g.local_port)
                    };
                    if let Some(sample) = sample_opt {
                        let report = ServerStatus::from_sample(
                            &sample,
                            sess.client_version.as_deref(),
                            Some(tunnel.pid()),
                            Some(port),
                            launcher::now_hms(),
                        );
                        if sess.is_context_current(&key, context)
                            && sess.report(&key).as_ref().map(|r| &r.display_state)
                                != Some(&report.display_state)
                        {
                            (sess.on_log)(&format!(
                                "[智能] {} {}：{}",
                                key.address(),
                                report.display_state,
                                report.reason
                            ));
                        }
                        sess.publish_if_current(&key, context, report);
                    }
                }
            };

            let sess_cb = self.clone();
            let key_cb = key.clone();
            let tunnel_cb = tunnel.clone();
            let sup_cb = sup.clone();
            let apply_cb = apply_sample.clone();
            let reconnect = {
                let sess = self.clone();
                let key = key.clone();
                let tunnel = tunnel.clone();
                let sup = sup.clone();
                move || {
                    if tunnel.is_stopped() || !sess.is_context_current(&key, context) {
                        return false;
                    }
                    tunnel.offline();
                    sup.lock().unwrap().sample = None;
                    let reason = sup
                        .lock()
                        .unwrap()
                        .health_error
                        .clone()
                        .unwrap_or_else(|| "正在重新检查本机端口、SSH 隧道和远端代理。".into());
                    let mut st = ServerStatus::simple("隧道重连中", reason, launcher::now_hms());
                    st.api_status = Some("暂不可用，等待复查".into());
                    sess.publish_if_current(&key, context, st);
                    true
                }
            };

            let on_line = move |line: WorkerLine| match line {
                WorkerLine::Ready { pid, port } => {
                    sup_cb.lock().unwrap().local_port = port;
                    sup_cb.lock().unwrap().health_error = None;
                    if tunnel_cb.pid() != pid {
                        if !tunnel_cb.online(pid) {
                            return;
                        }
                        let mut st = ServerStatus::simple(
                            "隧道已建立",
                            "等待远端进程状态。",
                            launcher::now_hms(),
                        );
                        st.tunnel_pid = Some(pid);
                        st.local_port = Some(port);
                        st.summary = "隧道已建立".into();
                        if sess_cb.publish_if_current(&key_cb, context, st) {
                            (sess_cb.on_log)(&format!(
                                "[智能] {} 隧道与登录环境已准备好。",
                                key_cb.address()
                            ));
                        }
                    }
                    apply_cb();
                }
                WorkerLine::Connecting => {
                    if tunnel_cb.pid() == 0 {
                        sess_cb.publish_if_current(
                            &key_cb,
                            context,
                            ServerStatus::simple(
                                "正在连接",
                                "正在通过 OpenSSH 验证主机及密钥。",
                                launcher::now_hms(),
                            ),
                        );
                    }
                }
                WorkerLine::Sample(sample) => {
                    sup_cb.lock().unwrap().sample = Some(sample);
                    apply_cb();
                }
                WorkerLine::InvalidSample(msg) => {
                    (sess_cb.on_log)(&format!("[智能] {} {msg}", key_cb.address()));
                }
                WorkerLine::Detail(msg) => {
                    (sess_cb.on_log)(&format!("[智能] {msg}"));
                }
                WorkerLine::Error(msg) => {
                    sup_cb.lock().unwrap().failure = Some(msg.clone());
                    (sess_cb.on_log)(&format!("[智能] {} {msg}", key_cb.address()));
                }
                WorkerLine::Refreshed { id, result } => {
                    tunnel_cb.acknowledge(&id, &result);
                }
                WorkerLine::Offline => {
                    reconnect();
                }
                WorkerLine::Other(text) => {
                    if text.contains("隧道重连") {
                        if reconnect() {
                            (sess_cb.on_log)(&text);
                        }
                        return;
                    }
                    if text.contains("失败") || text.contains("未完成") || text.contains("超时")
                    {
                        sup_cb.lock().unwrap().health_error = Some(text.clone());
                    }
                    (sess_cb.on_log)(&text);
                }
            };

            #[cfg(test)]
            if self.mock_worker.is_none() {
                // Test builds never fall back to the production Worker. Tests that expect
                // an approved tunnel must inject a mock Worker explicitly.
                self.finish_current(
                    &key,
                    context,
                    &tunnel,
                    FinishReason::Stop,
                    Some(ServerStatus::simple(
                        "连接异常",
                        "测试未提供模拟 Worker。",
                        launcher::now_hms(),
                    )),
                );
                return;
            }

            #[cfg(test)]
            if let Some(ref mock_worker) = self.mock_worker {
                if !tunnel.is_stopped() && self.is_context_current(&key, context) {
                    match mock_worker(&device) {
                        Some(pid) => {
                            if !tunnel.is_stopped() {
                                on_line(WorkerLine::Ready {
                                    pid,
                                    port: self.locked_proxy_port,
                                });
                            }
                            let mut stop_rx = tunnel.stop_receiver();
                            while !*stop_rx.borrow() {
                                if stop_rx.changed().await.is_err() {
                                    break;
                                }
                            }
                        }
                        None => {
                            self.finish_current(
                                &key,
                                context,
                                &tunnel,
                                FinishReason::Stop,
                                Some(ServerStatus::simple(
                                    "连接异常",
                                    "代理 Worker 未就绪，请从 AGY 重新连接。",
                                    launcher::now_hms(),
                                )),
                            );
                        }
                    }
                }
                return;
            }

            let settings = self.settings.clone();
            let locked_port = self.locked_proxy_port;
            let client_ver = self.client_version.clone();
            let stop_rx = tunnel.stop_receiver();
            let tunnel_ctrl = tunnel.clone();

            let exit_res = tokio::task::spawn_blocking(move || {
                worker::run_smart_worker(
                    &settings,
                    &device,
                    locked_port,
                    client_ver.as_deref(),
                    stop_rx,
                    move |ctrl| {
                        tunnel_ctrl.set_send(Arc::new(move |cmd| ctrl.send(cmd)));
                    },
                    on_line,
                )
            })
            .await;

            let (mut failure, health_error) = {
                let mut g = sup.lock().unwrap();
                (g.failure.take(), g.health_error.take())
            };
            match exit_res {
                Ok(Ok(code)) if code != 0 && failure.is_none() => {
                    failure = Some(health_error.clone().unwrap_or_else(|| {
                        format!("代理任务已退出（退出码 {code}），请从 AGY 重新连接。")
                    }));
                }
                Ok(Err(err)) => {
                    if failure.is_none() {
                        failure = Some(err.clone());
                    }
                    (self.on_log)(&format!("[智能] {}：{err}", key.address()));
                }
                Err(join_err) if failure.is_none() => {
                    failure = Some(format!("Worker 执行异常：{join_err}"));
                }
                _ => {}
            }
            if failure.is_none()
                && self.is_context_current(&key, context)
                && self
                    .report(&key)
                    .as_ref()
                    .is_some_and(|r| r.state == "连接异常")
            {
                failure = self.report(&key).map(|r| r.reason);
            }

            let report = if *self.shutdown_rx.borrow() {
                ServerStatus::simple("等待连接", "本次会话已结束。", launcher::now_hms())
            } else {
                let is_err = failure.is_some();
                let mut reason =
                    failure.unwrap_or_else(|| "隧道任务已结束，请从 AGY 重新连接。".into());
                if let Some(he) = health_error {
                    if !reason.contains(&he) {
                        reason.push('\n');
                        reason.push_str(&he);
                    }
                }
                ServerStatus::simple(
                    if is_err { "连接异常" } else { "已断开" },
                    reason,
                    launcher::now_hms(),
                )
            };
            self.finish_current(&key, context, &tunnel, FinishReason::Stop, Some(report));
        }
        pub async fn shutdown(&self) {
            let (tunnels, tasks, keys) = {
                let mut guard = self.state.lock().unwrap();
                if guard.disposed {
                    return;
                }
                guard.disposed = true;
                let tunnels: Vec<_> = guard.tunnels.values().cloned().collect();
                let tasks = std::mem::take(&mut guard.active_tasks);
                let keys: Vec<_> = guard.reports.keys().cloned().collect();
                (tunnels, tasks, keys)
            };

            let _ = self.shutdown_tx.send_replace(true);
            for t in tunnels {
                t.stop();
            }
            let _ = timeout(Duration::from_secs(4), async {
                for task in tasks {
                    let _ = task.await;
                }
            })
            .await;

            for key in keys {
                self.publish(
                    &key,
                    ServerStatus::simple("等待连接", "本次会话已结束。", launcher::now_hms()),
                );
            }
        }

        #[cfg(test)]
        pub(super) fn is_authorized(&self, key: &TargetKey) -> bool {
            self.state.lock().unwrap().authorized.contains(key)
        }

        #[cfg(test)]
        pub(super) fn waiters_for(&self, key: &TargetKey) -> usize {
            self.state
                .lock()
                .unwrap()
                .tunnels
                .get(key)
                .map(|tunnel| tunnel.waiter_count())
                .unwrap_or(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[tokio::test]
    async fn tunnel_recovery_waiters_and_late_refresh_guard() {
        let alive_pid = Arc::new(AtomicU32::new(1));
        let cmds = Arc::new(Mutex::new(Vec::<String>::new()));
        let cmds_clone = cmds.clone();
        let pid_check = alive_pid.clone();

        let tunnel = Arc::new(TunnelEntry::new(Arc::new(move |id| {
            let cur = pid_check.load(Ordering::SeqCst);
            id == cur && cur > 0
        })));
        tunnel.set_send(Arc::new(move |cmd| {
            cmds_clone.lock().unwrap().push(cmd.to_owned());
            true
        }));

        let (cancel_tx, cancel_rx) = watch::channel(false);
        tunnel.online(1);
        assert!(tunnel.wait_ready(cancel_rx.clone()).await);

        // Offline blocks 16 concurrent waiters until Online(2)
        tunnel.offline();
        let mut waiters = Vec::new();
        for _ in 0..16 {
            let t = tunnel.clone();
            let rx = cancel_rx.clone();
            waiters.push(tokio::spawn(async move { t.wait_ready(rx).await }));
        }
        tunnel.offline(); // repeated offline must not break waiters
        tokio::task::yield_now().await;
        for w in &waiters {
            assert!(!w.is_finished());
        }

        // Cancelled waiter does not block remaining waiters
        let (imp_tx, imp_rx) = watch::channel(false);
        let t_imp = tunnel.clone();
        let imp = tokio::spawn(async move { t_imp.wait_ready(imp_rx).await });
        let _ = imp_tx.send(true);
        assert!(!imp.await.unwrap());

        alive_pid.store(2, Ordering::SeqCst);
        tunnel.online(2);
        for w in waiters {
            assert!(w.await.unwrap());
        }

        // Dead local pid triggers recover and blocks until new PID arrives
        alive_pid.store(0, Ordering::SeqCst);
        let t_rec = tunnel.clone();
        let rx_rec = cancel_rx.clone();
        let rec = tokio::spawn(async move { t_rec.wait_ready(rx_rec).await });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!rec.is_finished());
        assert_eq!(cmds.lock().unwrap().as_slice(), &["recover"]);
        alive_pid.store(3, Ordering::SeqCst);
        tunnel.online(3);
        assert!(rec.await.unwrap());

        // Late refresh acknowledgement after cancel must be ignored
        let (r1_tx, r1_rx) = watch::channel(false);
        let t_r1 = tunnel.clone();
        let r1 = tokio::spawn(async move { t_r1.refresh(r1_rx).await });
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        let old_id = cmds
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .split(' ')
            .nth(1)
            .unwrap()
            .to_owned();
        let _ = r1_tx.send(true);
        let r1_res = r1.await.unwrap();
        assert!(r1_res.contains("取消"));

        let t_r2 = tunnel.clone();
        let rx_r2 = cancel_rx.clone();
        let r2 = tokio::spawn(async move { t_r2.refresh(rx_r2).await });
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        let cur_id = cmds
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .split(' ')
            .nth(1)
            .unwrap()
            .to_owned();
        assert_ne!(old_id, cur_id);
        tunnel.acknowledge(&old_id, "ok"); // stale ack ignored
        tokio::task::yield_now().await;
        assert!(!r2.is_finished());
        assert!(tunnel.refresh(cancel_rx.clone()).await.contains("正在检查"));

        tunnel.acknowledge(&cur_id, "offline");
        assert!(r2.await.unwrap().contains("未通过"));

        // Stop cancels pending waiters and refreshes cleanly
        tunnel.offline();
        let t_blk = tunnel.clone();
        let rx_blk = cancel_rx.clone();
        let blk = tokio::spawn(async move { t_blk.wait_ready(rx_blk).await });
        let t_last = tunnel.clone();
        let rx_last = cancel_rx.clone();
        let last = tokio::spawn(async move { t_last.refresh(rx_last).await });
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        tunnel.stop();
        assert!(!blk.await.unwrap());
        assert!(last.await.unwrap().contains("取消"));
        let _ = cancel_tx.send(true);
    }

    #[cfg(windows)]
    mod win_pipe_tests {
        use super::*;
        use crate::{
            auth::AuthQueue,
            config::{Device, Settings},
            identity::{Target, TargetKey},
            status::ServerStatus,
        };
        use std::{
            sync::atomic::{AtomicBool, AtomicUsize},
            time::{Duration, Instant},
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::windows::named_pipe::ClientOptions;

        const TEST_TIMEOUT: Duration = Duration::from_secs(5);
        const LOCKED_PORT: u16 = 29290;

        fn target(host: &str, user: Option<&str>, port: Option<u16>) -> Target {
            Target {
                host: host.to_owned(),
                user: user.map(str::to_owned),
                port,
            }
        }

        fn ready_worker(pid: u32) -> MockWorkerFn {
            Arc::new(move |_dev| Some(pid))
        }

        fn start_default<FS, FL>(
            auth: AuthQueue,
            worker: Option<MockWorkerFn>,
            on_status: FS,
            on_log: FL,
        ) -> Arc<SmartSession>
        where
            FS: Fn(&TargetKey, ServerStatus) + Send + Sync + 'static,
            FL: Fn(&str) + Send + Sync + 'static,
        {
            SmartSession::start_with_options(
                Settings::default(),
                LOCKED_PORT,
                Some("2.43.1".into()),
                auth,
                TEST_TIMEOUT,
                worker,
                on_status,
                on_log,
            )
            .unwrap()
        }

        async fn connect_pipe(pipe_name: &str) -> tokio::net::windows::named_pipe::NamedPipeClient {
            let path = format!(r"\\.\pipe\{pipe_name}");
            for _ in 0..40 {
                match ClientOptions::new().open(&path) {
                    Ok(c) => return c,
                    Err(_) => tokio::time::sleep(Duration::from_millis(15)).await,
                }
            }
            ClientOptions::new().open(&path).unwrap()
        }

        async fn read_answer(
            client: &mut tokio::net::windows::named_pipe::NamedPipeClient,
        ) -> (usize, u8) {
            let mut ans = [9u8; 1];
            let n = tokio::time::timeout(Duration::from_secs(3), client.read(&mut ans))
                .await
                .expect("pipe response timed out")
                .unwrap_or(0);
            (n, ans[0])
        }

        fn encoded_frame(target: &Target) -> Vec<u8> {
            let mut payload = serde_json::to_vec(target).unwrap();
            payload.push(b'\n');
            payload
        }

        async fn raw_request(pipe_name: &str, payload: &[u8]) -> (usize, u8) {
            let mut client = connect_pipe(pipe_name).await;
            client.write_all(payload).await.ok();
            read_answer(&mut client).await
        }

        async fn request_target(pipe_name: &str, target: &Target) -> (usize, u8) {
            let mut client = connect_pipe(pipe_name).await;
            client.write_all(&encoded_frame(target)).await.unwrap();
            read_answer(&mut client).await
        }

        fn spawned_request(
            pipe_name: &str,
            target: &Target,
        ) -> tokio::task::JoinHandle<(usize, u8)> {
            let pipe = pipe_name.to_owned();
            let target = target.clone();
            tokio::spawn(async move { request_target(&pipe, &target).await })
        }

        async fn wait_until<F: Fn() -> bool>(what: &str, cond: F) {
            tokio::time::timeout(Duration::from_secs(3), async {
                while !cond() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        }

        fn wait_for_cancel(cancel: &watch::Receiver<bool>) -> bool {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !*cancel.borrow() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            *cancel.borrow()
        }

        async fn spawn_waiting_auth(
            sess: &Arc<SmartSession>,
            target: &Target,
            calls: &AtomicUsize,
        ) -> tokio::task::JoinHandle<(usize, u8)> {
            let key = target.key();
            let client = spawned_request(&sess.pipe_name, target);
            wait_until("auth pending", || {
                sess.waiters_for(&key) == 1 && calls.load(Ordering::SeqCst) == 1
            })
            .await;
            client
        }

        async fn wait_cancelled(sess: &SmartSession, key: &TargetKey, cancel_seen: &AtomicBool) {
            wait_until("waiting auth cancelled", || {
                !sess.has_active_tunnel(key)
                    && !sess.is_authorized(key)
                    && sess.waiters_for(key) == 0
                    && cancel_seen.load(Ordering::SeqCst)
            })
            .await;
        }

        async fn wait_terminal_cancel(
            sess: &SmartSession,
            key: &TargetKey,
            cancel_seen: &AtomicBool,
        ) {
            wait_until("cancelled terminal status reported", || {
                cancel_seen.load(Ordering::SeqCst)
                    && sess.waiters_for(key) == 0
                    && sess.report(key).map(|r| r.state).as_deref() == Some("未授权")
            })
            .await;
        }

        #[tokio::test]
        async fn concurrent_pipe_requests_single_flight_and_identity_isolation() {
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_cb = calls.clone();
            let auth = AuthQueue::with_mock(move |_dev, _port, _cancel| {
                calls_cb.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(80));
                false
            });
            let sess = start_default(auth, None, |_, _| {}, |_| {});

            // 16 concurrent clients for same (Host, User, Port) trigger exactly ONE auth prompt
            let same = target("dev", Some("alice"), Some(22));
            let mut futs = Vec::new();
            for _ in 0..16 {
                futs.push(spawned_request(&sess.pipe_name, &same));
            }
            for f in futs {
                let (n, byte) = f.await.unwrap();
                assert!(n == 0 || byte == 0);
            }
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            // Different user or port triggers isolated auth requests
            for t in [
                target("dev", Some("bob"), Some(22)),
                target("dev", Some("alice"), Some(2222)),
            ] {
                let (n, byte) = request_target(&sess.pipe_name, &t).await;
                assert!(n == 0 || byte == 0);
            }
            assert_eq!(calls.load(Ordering::SeqCst), 3);

            // Oversized and malformed frames are rejected without calling auth
            let (n, byte) = raw_request(&sess.pipe_name, &vec![b'a'; 2050]).await;
            assert!(n == 0 || byte == 0);
            let (n2, byte2) = raw_request(&sess.pipe_name, b"{bad\n").await;
            assert!(n2 == 0 || byte2 == 0);
            assert_eq!(calls.load(Ordering::SeqCst), 3);
            sess.shutdown().await;
        }

        #[tokio::test]
        async fn auth_timeout_reports_timeout_status_and_rejects_client() {
            let states: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let states_cb = states.clone();
            let auth = AuthQueue::with_mock(|_dev, _port, cancel| {
                wait_for_cancel(&cancel);
                false
            });
            let sess = SmartSession::start_with_options(
                Settings::default(),
                LOCKED_PORT,
                Some("2.43.1".into()),
                auth,
                Duration::from_millis(120),
                None,
                move |_key, st| states_cb.lock().unwrap().push(st.state),
                |_| {},
            )
            .unwrap();

            let target = target("timeout-host", None, None);
            let (n, byte) = request_target(&sess.pipe_name, &target).await;
            assert!(n == 0 || byte == 0);
            assert!(
                states.lock().unwrap().iter().any(|s| s == "连接超时"),
                "expected 连接超时 in {:?}",
                *states.lock().unwrap()
            );
            assert!(!sess.has_active_tunnel(&target.key()));
            sess.shutdown().await;
        }

        #[tokio::test]
        async fn approved_request_with_ready_worker_allows_pipe_client() {
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_cb = calls.clone();
            let auth = AuthQueue::with_mock(move |_dev, _port, _cancel| {
                calls_cb.fetch_add(1, Ordering::SeqCst);
                true
            });
            let sess = start_default(auth, Some(ready_worker(4242)), |_, _| {}, |_| {});
            let target = target("ok-host", Some("alice"), Some(22));
            for _ in 0..2 {
                let (n, byte) = request_target(&sess.pipe_name, &target).await;
                assert_eq!((n, byte), (1, 1));
            }
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            sess.shutdown().await;
        }

        #[tokio::test]
        async fn shutdown_cancels_waiting_auth_and_pipe_client() {
            let auth = AuthQueue::with_mock(|_dev, _port, cancel| {
                wait_for_cancel(&cancel);
                false
            });
            let sess = start_default(auth, None, |_, _| {}, |_| {});
            let target = target("dev", None, None);
            let client = spawned_request(&sess.pipe_name, &target);
            tokio::time::sleep(Duration::from_millis(80)).await;
            sess.shutdown().await;
            let (n, byte) = tokio::time::timeout(Duration::from_secs(3), client)
                .await
                .unwrap()
                .unwrap();
            assert!(n == 0 || byte == 0);
        }

        #[tokio::test]
        async fn retry_after_rejection_and_preparation_failure() {
            let target = target("retry-host", Some("alice"), Some(22));
            let key = target.key();
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_cb = calls.clone();
            let auth = AuthQueue::with_mock(move |_dev, _port, _cancel| {
                // First prompt is rejected; a later explicit retry is approved.
                calls_cb.fetch_add(1, Ordering::SeqCst) != 0
            });
            let worker_calls = Arc::new(AtomicUsize::new(0));
            let worker_calls_cb = worker_calls.clone();
            let worker: MockWorkerFn = Arc::new(move |_dev| {
                // First approved preparation fails; the next one becomes ready.
                if worker_calls_cb.fetch_add(1, Ordering::SeqCst) == 0 {
                    None
                } else {
                    Some(5151)
                }
            });
            let states: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let states_cb = states.clone();
            let sess = start_default(
                auth,
                Some(worker),
                move |_key, report| states_cb.lock().unwrap().push(report.state),
                |_| {},
            );

            // Rejection returns 0 and does not permanently cache the denial.
            let (n, byte) = request_target(&sess.pipe_name, &target).await;
            assert!(n == 0 || byte == 0);
            wait_until("rejection status", || {
                states.lock().unwrap().iter().any(|s| s == "未授权")
            })
            .await;
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert!(!sess.is_authorized(&key));
            assert!(!sess.has_active_tunnel(&key));
            assert_eq!(worker_calls.load(Ordering::SeqCst), 0);

            // Retry prompts again and is approved, but preparation fails.
            let (n, byte) = request_target(&sess.pipe_name, &target).await;
            assert!(n == 0 || byte == 0);
            wait_until("preparation failure status", || {
                states.lock().unwrap().iter().any(|s| s == "连接异常")
            })
            .await;
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            assert_eq!(worker_calls.load(Ordering::SeqCst), 1);
            assert!(!sess.has_active_tunnel(&key));

            // Retrying after preparation failure reuses the approved identity and succeeds.
            let (n, byte) = request_target(&sess.pipe_name, &target).await;
            assert_eq!((n, byte), (1, 1));
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            assert_eq!(worker_calls.load(Ordering::SeqCst), 2);
            assert!(sess.is_authorized(&key));
            assert!(sess.has_active_tunnel(&key));
            sess.shutdown().await;
        }

        #[tokio::test]
        async fn first_waiter_disconnect_keeps_shared_preparation_alive() {
            let target = target("shared-host", Some("alice"), Some(22));
            let key = target.key();
            let calls = Arc::new(AtomicUsize::new(0));
            let cancel_seen = Arc::new(AtomicBool::new(false));
            let (gate_tx, gate_rx) = std::sync::mpsc::channel::<bool>();
            let gate_rx = Arc::new(Mutex::new(gate_rx));
            let calls_cb = calls.clone();
            let cancel_cb = cancel_seen.clone();
            let auth = AuthQueue::with_mock(move |_dev, _port, cancel| {
                calls_cb.fetch_add(1, Ordering::SeqCst);
                let guard = gate_rx.lock().unwrap();
                loop {
                    if *cancel.borrow() {
                        cancel_cb.store(true, Ordering::SeqCst);
                        return false;
                    }
                    match guard.recv_timeout(Duration::from_millis(5)) {
                        Ok(decision) => return decision,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return false,
                    }
                }
            });
            let worker_calls = Arc::new(AtomicUsize::new(0));
            let worker_calls_cb = worker_calls.clone();
            let worker: MockWorkerFn = Arc::new(move |_dev| {
                worker_calls_cb.fetch_add(1, Ordering::SeqCst);
                Some(7001)
            });
            let sess = start_default(auth, Some(worker), |_, _| {}, |_| {});

            // Start only the first client and wait until its auth prompt is pending, so
            // the waiter aborted below is definitely the one that entered auth first.
            let first = spawn_waiting_auth(&sess, &target, &calls).await;
            let mut clients = Vec::new();
            for _ in 0..2 {
                clients.push(spawned_request(&sess.pipe_name, &target));
            }
            wait_until("three waiters sharing one preparation", || {
                sess.waiters_for(&key) == 3 && calls.load(Ordering::SeqCst) == 1
            })
            .await;

            // The first waiter disappears; remaining waiters keep the shared preparation.
            first.abort();
            let _ = first.await;
            wait_until("first waiter removed", || sess.waiters_for(&key) == 2).await;
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert!(!cancel_seen.load(Ordering::SeqCst));
            assert!(sess.has_active_tunnel(&key));
            assert!(!sess.is_authorized(&key));

            gate_tx.send(true).unwrap();
            for handle in clients {
                let (n, byte) = tokio::time::timeout(Duration::from_secs(3), handle)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!((n, byte), (1, 1));
            }
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert_eq!(worker_calls.load(Ordering::SeqCst), 1);
            assert!(sess.is_authorized(&key));
            wait_until("all waiters released", || sess.waiters_for(&key) == 0).await;
            assert!(sess.has_active_tunnel(&key));
            sess.shutdown().await;
        }

        #[tokio::test]
        async fn last_waiter_disconnect_cancels_and_late_approval_is_ignored() {
            let target = target("late-host", Some("alice"), Some(22));
            let key = target.key();
            let calls = Arc::new(AtomicUsize::new(0));
            let cancel_seen = Arc::new(AtomicBool::new(false));
            let old_approved = Arc::new(AtomicBool::new(false));
            let calls_cb = calls.clone();
            let cancel_cb = cancel_seen.clone();
            let old_approved_cb = old_approved.clone();
            let auth = AuthQueue::with_mock(move |_dev, _port, cancel| {
                let call = calls_cb.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    let cancelled = wait_for_cancel(&cancel);
                    cancel_cb.store(cancelled, Ordering::SeqCst);
                    // Even if a late approval arrives after cancellation, it must be ignored.
                    old_approved_cb.store(true, Ordering::SeqCst);
                    true
                } else {
                    true
                }
            });
            let sess = start_default(auth, Some(ready_worker(8101)), |_, _| {}, |_| {});
            let first = spawn_waiting_auth(&sess, &target, &calls).await;
            first.abort();
            let _ = first.await;
            wait_cancelled(&sess, &key, &cancel_seen).await;
            wait_until("old auth mock exited", || {
                old_approved.load(Ordering::SeqCst)
            })
            .await;
            wait_terminal_cancel(&sess, &key, &cancel_seen).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(!sess.is_authorized(&key));
            assert!(!sess.has_active_tunnel(&key));
            assert_eq!(
                sess.report(&key).map(|r| r.state).as_deref(),
                Some("未授权")
            );

            // Explicit retry after cancellation prompts again and succeeds.
            let (n, byte) = request_target(&sess.pipe_name, &target).await;
            assert_eq!((n, byte), (1, 1));
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            assert!(sess.is_authorized(&key));
            assert!(sess.has_active_tunnel(&key));
            assert_eq!(
                sess.report(&key).map(|r| r.state).as_deref(),
                Some("隧道已建立")
            );
            sess.shutdown().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn old_worker_failure_cannot_remove_or_override_new_retry() {
            let target = target("stale-host", Some("alice"), Some(22));
            let key = target.key();
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_cb = calls.clone();
            let auth = AuthQueue::with_mock(move |_dev, _port, _cancel| {
                calls_cb.fetch_add(1, Ordering::SeqCst);
                true
            });
            let worker_calls = Arc::new(AtomicUsize::new(0));
            let old_entered = Arc::new(AtomicBool::new(false));
            let old_returned = Arc::new(AtomicBool::new(false));
            let (gate_tx, gate_rx) = std::sync::mpsc::channel::<bool>();
            let gate_rx = Arc::new(Mutex::new(gate_rx));
            let worker_calls_cb = worker_calls.clone();
            let old_entered_cb = old_entered.clone();
            let old_returned_cb = old_returned.clone();
            let worker: MockWorkerFn = Arc::new(move |_dev| {
                if worker_calls_cb.fetch_add(1, Ordering::SeqCst) == 0 {
                    old_entered_cb.store(true, Ordering::SeqCst);
                    let guard = gate_rx.lock().unwrap();
                    let _ = guard.recv();
                    old_returned_cb.store(true, Ordering::SeqCst);
                    None
                } else {
                    Some(9101)
                }
            });
            let sess = start_default(auth, Some(worker), |_, _| {}, |_| {});
            let first = spawned_request(&sess.pipe_name, &target);
            wait_until("old worker entered", || {
                old_entered.load(Ordering::SeqCst) && sess.waiters_for(&key) == 1
            })
            .await;
            first.abort();
            let _ = first.await;
            wait_until("authorized preparation cancelled status", || {
                !sess.has_active_tunnel(&key)
                    && sess.waiters_for(&key) == 0
                    && sess.report(&key).map(|r| r.state).as_deref() == Some("已断开")
            })
            .await;
            assert!(sess.is_authorized(&key));
            assert!(!sess.has_active_tunnel(&key));

            // A new retry creates a fresh preparation/tunnel while the old supervisor is
            // still blocked inside its Worker call.
            let second = spawned_request(&sess.pipe_name, &target);
            let (n, byte) = tokio::time::timeout(Duration::from_secs(3), second)
                .await
                .unwrap()
                .unwrap();
            assert_eq!((n, byte), (1, 1));
            assert_eq!(worker_calls.load(Ordering::SeqCst), 2);
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert!(sess.has_active_tunnel(&key));

            // The stale Worker failure returns now; it must not remove the retry's tunnel,
            // overwrite its status, or allow/deny based on the old attempt.
            gate_tx.send(true).unwrap();
            wait_until("old worker returned", || {
                old_returned.load(Ordering::SeqCst)
            })
            .await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(sess.has_active_tunnel(&key));
            assert!(sess.is_authorized(&key));
            assert_eq!(
                sess.report(&key).map(|r| r.state).as_deref(),
                Some("隧道已建立")
            );
            let (n, byte) = request_target(&sess.pipe_name, &target).await;
            assert_eq!((n, byte), (1, 1));
            assert_eq!(worker_calls.load(Ordering::SeqCst), 2);
            sess.shutdown().await;
        }

        #[tokio::test]
        async fn malformed_frames_and_bad_reads_never_call_auth() {
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_cb = calls.clone();
            let auth = AuthQueue::with_mock(move |_dev, _port, _cancel| {
                calls_cb.fetch_add(1, Ordering::SeqCst);
                true
            });
            let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let logs_cb = logs.clone();
            let sess = SmartSession::start_with_durations(
                Settings::default(),
                LOCKED_PORT,
                Some("2.43.1".into()),
                auth,
                Duration::from_secs(2),
                Duration::from_millis(200),
                Some(ready_worker(9102)),
                |_, _| {},
                move |msg| logs_cb.lock().unwrap().push(msg.to_owned()),
            )
            .unwrap();

            let bad_frames: Vec<Vec<u8>> = vec![
                b"{\"Host\":\"dev\"}\n".to_vec(),
                b"{\"Host\":\"dev\",\"User\":null,\"Port\":null,\"Extra\":1}\n".to_vec(),
                b"{\"host\":\"dev\",\"User\":null,\"Port\":null}\n".to_vec(),
                b"{\"Host\":\"dev\",\"User\":\"\",\"Port\":null}\n".to_vec(),
                b"{\"Host\":\"dev\",\"User\":null,\"Port\":0}\n".to_vec(),
                b"{\"Host\":\"dev\",\"User\":null,\"Port\":null}\r\n".to_vec(),
                b"{\"Host\":\"dev\",\"User\":null,\"Port\":null}\n{\"Host\":\"x\",\"User\":null,\"Port\":null}\n".to_vec(),
                b"not-json\n".to_vec(),
            ];
            for frame in bad_frames {
                let before_logs = logs.lock().unwrap().len();
                let (n, byte) = raw_request(&sess.pipe_name, &frame).await;
                assert!(n == 0 || byte == 0);
                wait_until("invalid frame log", || {
                    logs.lock()
                        .unwrap()
                        .iter()
                        .skip(before_logs)
                        .any(|line| line.contains("无效的管道请求"))
                })
                .await;
            }

            // Partial frame followed by client disconnect.
            let before_logs = logs.lock().unwrap().len();
            let mut partial = connect_pipe(&sess.pipe_name).await;
            partial.write_all(b"{\"Host\":\"dev\"").await.ok();
            drop(partial);
            wait_until("disconnect log", || {
                logs.lock()
                    .unwrap()
                    .iter()
                    .skip(before_logs)
                    .any(|line| line.contains("请求已中断"))
            })
            .await;

            // Wait for the full frame without sending anything: times out without auth.
            let before_logs = logs.lock().unwrap().len();
            let mut idle = connect_pipe(&sess.pipe_name).await;
            let (n, byte) = read_answer(&mut idle).await;
            assert!(n == 0 || byte == 0);
            wait_until("timeout log", || {
                logs.lock()
                    .unwrap()
                    .iter()
                    .skip(before_logs)
                    .any(|line| line.contains("连接准备超时"))
            })
            .await;

            assert_eq!(calls.load(Ordering::SeqCst), 0);
            assert!(sess.requested_keys().is_empty());
            assert!(!sess.has_active_tunnel(&target("dev", None, None).key()));

            // Extra bytes split across writes while auth is already pending are rejected
            // as malformed instead of being drained as a peer close.
            let tail_calls = Arc::new(AtomicUsize::new(0));
            let tail_entered = Arc::new(AtomicBool::new(false));
            let tail_cancel_seen = Arc::new(AtomicBool::new(false));
            let tail_calls_cb = tail_calls.clone();
            let tail_entered_cb = tail_entered.clone();
            let tail_cancel_cb = tail_cancel_seen.clone();
            let tail_auth = AuthQueue::with_mock(move |_dev, _port, cancel| {
                tail_calls_cb.fetch_add(1, Ordering::SeqCst);
                tail_entered_cb.store(true, Ordering::SeqCst);
                let cancelled = wait_for_cancel(&cancel);
                tail_cancel_cb.store(cancelled, Ordering::SeqCst);
                false
            });
            let tail_sess = start_default(tail_auth, Some(ready_worker(9103)), |_, _| {}, |_| {});
            let tail_target = target("tail-host", Some("alice"), Some(22));
            let tail_key = tail_target.key();
            let mut tail_client = connect_pipe(&tail_sess.pipe_name).await;
            tail_client
                .write_all(&encoded_frame(&tail_target))
                .await
                .unwrap();
            wait_until("auth pending before trailing bytes", || {
                tail_entered.load(Ordering::SeqCst) && tail_sess.waiters_for(&tail_key) == 1
            })
            .await;
            tail_client.write_all(b"{").await.unwrap();
            tail_client.write_all(b"bad}\n").await.ok();
            let (n, byte) = read_answer(&mut tail_client).await;
            assert!(n == 0 || byte == 0);
            wait_terminal_cancel(&tail_sess, &tail_key, &tail_cancel_seen).await;
            assert_eq!(tail_calls.load(Ordering::SeqCst), 1);
            assert!(!tail_sess.is_authorized(&tail_key));
            assert!(!tail_sess.has_active_tunnel(&tail_key));
            tail_sess.shutdown().await;
            sess.shutdown().await;
        }

        #[tokio::test]
        async fn disconnect_while_waiting_for_auth_cancels_and_retry_prompts_again() {
            let target = target("cancel-host", Some("alice"), Some(22));
            let key = target.key();
            let calls = Arc::new(AtomicUsize::new(0));
            let cancel_seen = Arc::new(AtomicBool::new(false));
            let calls_cb = calls.clone();
            let cancel_cb = cancel_seen.clone();
            let auth = AuthQueue::with_mock(move |_dev, _port, cancel| {
                if calls_cb.fetch_add(1, Ordering::SeqCst) == 0 {
                    if wait_for_cancel(&cancel) {
                        cancel_cb.store(true, Ordering::SeqCst);
                    }
                    false
                } else {
                    true
                }
            });
            let sess = start_default(auth, Some(ready_worker(8102)), |_, _| {}, |_| {});
            let first = spawn_waiting_auth(&sess, &target, &calls).await;
            first.abort();
            let _ = first.await;
            wait_cancelled(&sess, &key, &cancel_seen).await;
            wait_terminal_cancel(&sess, &key, &cancel_seen).await;
            assert_eq!(
                sess.report(&key).map(|r| r.state).as_deref(),
                Some("未授权")
            );

            let (n, byte) = request_target(&sess.pipe_name, &target).await;
            assert_eq!((n, byte), (1, 1));
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            assert!(sess.is_authorized(&key));
            assert!(sess.has_active_tunnel(&key));
            sess.shutdown().await;
        }

        #[tokio::test]
        async fn shutdown_while_waiting_auth_ignores_late_approval() {
            let target = target("shutdown-host", None, None);
            let key = target.key();
            let calls = Arc::new(AtomicUsize::new(0));
            let cancel_seen = Arc::new(AtomicBool::new(false));
            let calls_cb = calls.clone();
            let cancel_cb = cancel_seen.clone();
            let auth = AuthQueue::with_mock(move |_dev, _port, cancel| {
                calls_cb.fetch_add(1, Ordering::SeqCst);
                if wait_for_cancel(&cancel) {
                    cancel_cb.store(true, Ordering::SeqCst);
                }
                // Return approval late, after cancellation; it must never allow the request.
                true
            });
            let sess = start_default(auth, Some(ready_worker(8103)), |_, _| {}, |_| {});
            let client = spawn_waiting_auth(&sess, &target, &calls).await;
            sess.shutdown().await;
            let (n, byte) = tokio::time::timeout(Duration::from_secs(3), client)
                .await
                .unwrap()
                .unwrap();
            assert!(n == 0 || byte == 0);
            wait_until("auth observed shutdown cancel", || {
                cancel_seen.load(Ordering::SeqCst)
            })
            .await;
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert!(!sess.is_authorized(&key));
            assert!(!sess.has_active_tunnel(&key));
        }

        #[tokio::test]
        async fn identity_isolation_and_frozen_remote_port_mapping() {
            let seen: Arc<Mutex<Vec<(TargetKey, u16)>>> = Arc::new(Mutex::new(Vec::new()));
            let calls = Arc::new(AtomicUsize::new(0));
            let seen_cb = seen.clone();
            let calls_cb = calls.clone();
            let auth = AuthQueue::with_mock(move |dev, local_port, _cancel| {
                assert_eq!(local_port, 29290);
                calls_cb.fetch_add(1, Ordering::SeqCst);
                seen_cb
                    .lock()
                    .unwrap()
                    .push((dev.key(), dev.remote_proxy_port));
                false
            });
            let settings = Settings {
                hosts: vec![
                    Device {
                        name: "通用".into(),
                        host: "dev".into(),
                        user: None,
                        port: None,
                        remote_proxy_port: 18000,
                        enabled: false,
                    },
                    Device {
                        name: "专用".into(),
                        host: "dev".into(),
                        user: Some("alice".into()),
                        port: Some(22),
                        remote_proxy_port: 19000,
                        enabled: false,
                    },
                ],
                ..Settings::default()
            };
            let sess = SmartSession::start(
                settings,
                29290,
                Some("2.43.1".into()),
                auth,
                |_, _| {},
                |_| {},
            )
            .unwrap();

            let exact = target("Dev", Some("alice"), Some(22)).key();
            let fallback = target("dev", Some("alice"), Some(2222)).key();
            let other = target("other", Some("bob"), None).key();
            assert_eq!(sess.remote_port_for(&exact), 19000);
            assert_eq!(
                sess.remote_port_for(&target("DEV", Some("alice"), Some(22)).key()),
                19000
            );
            assert_eq!(sess.remote_port_for(&fallback), 18000);
            assert_eq!(sess.remote_port_for(&other), 17890);

            for target in [
                target("Dev", Some("alice"), Some(22)),
                target("dev", Some("alice"), Some(2222)),
                target("other", Some("bob"), None),
            ] {
                let (n, byte) = request_target(&sess.pipe_name, &target).await;
                assert!(n == 0 || byte == 0);
            }
            assert_eq!(calls.load(Ordering::SeqCst), 3);
            let seen = seen.lock().unwrap().clone();
            assert_eq!(
                seen,
                vec![(exact, 19000), (fallback, 18000), (other, 17890),]
            );
            sess.shutdown().await;
        }
    }
}
