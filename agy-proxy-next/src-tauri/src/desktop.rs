use crate::{
    auth::AuthQueue,
    config::{
        self, cleanup_blocked_by_smart, maintenance_blocked_by_local,
        smart_start_blocked_by_cleanup, Device, ImportOutcome, ImportPreview, Settings,
    },
    identity::{self, DiscoveredTarget, TargetKey},
    launcher,
    lifecycle::{Action, CloseDecision, WindowState},
    proxy::{self, ProxyResolution},
    session::SmartSession,
    ssh,
    status::{AlertDeduplicator, LogBuffer, LogEntry, ServerStatus},
    worker::{self, MaintenanceOp},
};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, RunEvent, State, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use tokio::sync::watch;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    pub key: TargetKey,
    pub address: String,
    pub name: String,
    pub remote_proxy_port: u16,
    pub source: String,
    pub has_preset: bool,
    pub in_session: bool,
    pub maintenance_busy: bool,
    pub state: String,
    pub display_state: String,
    pub summary: String,
    pub tone: String,
    pub details_text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceResult {
    pub address: String,
    pub operation: String,
    pub success: bool,
    pub summary: String,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub settings: Settings,
    pub proxy: ProxyResolution,
    pub ssh_available: bool,
    pub app_path_resolved: String,
    pub app_installed_version: Option<String>,
    pub app_running_external: bool,
    pub session_active: bool,
    pub session_mode: Option<String>,
    pub session_status: String,
    pub session_locked_proxy_port: Option<u16>,
    pub session_client_version: Option<String>,
    pub proxy_changed_warning: Option<String>,
    pub latest_alert: Option<String>,
    pub config_error: Option<String>,
    pub default_beta2_path: Option<PathBuf>,
    pub refreshing_remote: bool,
    pub devices: Vec<DeviceView>,
    pub discovered_devices: Vec<DiscoveredTarget>,
    pub logs: Vec<LogEntry>,
    pub latest_log: Option<LogEntry>,
    pub active_cleanup_count: usize,
    pub session_preparing: bool,
    pub session_tearing_down: bool,
    pub any_active_tunnel: bool,
    pub pending_launch: bool,
    pub pending_exit_confirm: bool,
}

struct CoreState {
    settings_path: PathBuf,
    aurora_path: PathBuf,
    app_data_dir: Option<PathBuf>,
    beta2_candidates: Vec<PathBuf>,
    config_error: Option<String>,
    settings: Settings,
    proxy: ProxyResolution,
    ssh_available: bool,
    app_path_resolved: String,
    app_installed_version: Option<String>,
    app_running_external: bool,
    session_preparing: bool,
    session_active: bool,
    session_tearing_down: bool,
    pending_import: Option<config::ImportBinding>,
    next_preview_id: u32,
    session_mode: Option<String>,
    session_status: String,
    session_locked_proxy_port: Option<u16>,
    session_locked_proxy_source: Option<String>,
    session_client_version: Option<String>,
    proxy_changed_warning: Option<String>,
    latest_alert: Option<String>,
    latest_alert_key: Option<TargetKey>,
    agy_pid: Option<u32>,
    smart_session: Option<Arc<SmartSession>>,
    session_reports: HashMap<TargetKey, ServerStatus>,
    maintenance_notes: HashMap<TargetKey, String>,
    maintenance_targets: HashSet<TargetKey>,
    discovered: Vec<DiscoveredTarget>,
    alerts: AlertDeduplicator,
    logs: LogBuffer,
    saving: bool,
    has_unsaved_edits: bool,
    force_exit: bool,
    refreshing_remote: bool,
    active_maintenance_count: usize,
    active_cleanup_count: usize,
    pending_launch: bool,
    pending_exit_confirm: bool,
}

struct AppCore {
    inner: Arc<Mutex<CoreState>>,
    window_state: Arc<Mutex<WindowState>>,
    writer: Mutex<()>,
    auth_queue: AuthQueue,
    maintenance_cancel_tx: watch::Sender<bool>,
}

#[derive(Clone)]
struct LocalInputs {
    proxy_port: u16,
    aurora_path: PathBuf,
    app_path: String,
    agy_pid: Option<u32>,
}

struct LocalSample {
    inputs: LocalInputs,
    proxy: ProxyResolution,
    ssh_available: bool,
    app_path_resolved: String,
    app_installed_version: Option<String>,
    app_running_external: bool,
}

fn sample_local(inputs: LocalInputs) -> LocalSample {
    let proxy = proxy::detect_local_proxy(inputs.proxy_port, &inputs.aurora_path);
    let ssh_available = ssh::system_ssh().is_ok_and(|p| p.is_file());
    let app_path_resolved = launcher::resolve_app_path(&inputs.app_path).unwrap_or_default();
    let app_installed_version = launcher::desktop_version(&app_path_resolved);
    let app_running_external = launcher::is_app_running(inputs.agy_pid);
    LocalSample {
        inputs,
        proxy,
        ssh_available,
        app_path_resolved,
        app_installed_version,
        app_running_external,
    }
}

fn refresh_local_sample(inner: &Mutex<CoreState>) -> bool {
    let inputs = inner.lock().unwrap().local_inputs();
    let sample = sample_local(inputs);
    inner.lock().unwrap().apply_local_sample(sample)
}

fn take_session_for_teardown(guard: &mut CoreState) -> Option<Arc<SmartSession>> {
    let sess = guard.smart_session.take();
    if sess.is_some() {
        guard.session_tearing_down = true;
    }
    sess
}

fn reset_start_failure(guard: &mut CoreState, msg: Option<String>) {
    guard.session_tearing_down = false;
    guard.session_preparing = false;
    guard.session_mode = None;
    guard.session_status = "待启动".into();
    if let Some(msg) = msg {
        guard.log(&msg);
    }
}

async fn abort_started_session(
    inner: &Arc<Mutex<CoreState>>,
    started: Option<Arc<SmartSession>>,
    log_msg: Option<String>,
) {
    if let Some(sess) = started {
        inner.lock().unwrap().session_tearing_down = true;
        sess.shutdown().await;
    }
    let mut guard = inner.lock().unwrap();
    reset_start_failure(&mut guard, log_msg);
}

fn begin_exit(core: &AppCore) -> Option<Arc<SmartSession>> {
    let _ = core.maintenance_cancel_tx.send(true);
    let mut guard = core.inner.lock().unwrap();
    guard.force_exit = true;
    take_session_for_teardown(&mut guard)
}

async fn shutdown_exit_session(sess: Option<Arc<SmartSession>>) {
    if let Some(sess) = sess {
        sess.shutdown().await;
    }
}

fn tone_for_status(status: &ServerStatus) -> &'static str {
    if status.proxy_mismatch || ServerStatus::is_warning(&status.state) {
        "warning"
    } else if ServerStatus::is_healthy(&status.state) {
        "healthy"
    } else if matches!(
        status.state.as_str(),
        "等待授权"
            | "正在连接"
            | "准备代理中"
            | "隧道已建立"
            | "已连接"
            | "等待安装"
            | "等待远端服务"
            | "版本切换中"
    ) {
        "progress"
    } else {
        "idle"
    }
}

impl CoreState {
    fn active_tunnel(&self, target: Option<&TargetKey>) -> bool {
        self.smart_session.as_ref().is_some_and(|sess| {
            target.is_some_and(|key| sess.has_active_tunnel(key))
                || sess
                    .requested_keys()
                    .iter()
                    .any(|key| sess.has_active_tunnel(key))
        })
    }

    fn has_active_work(&self) -> bool {
        self.session_preparing
            || self.session_active
            || self.session_tearing_down
            || self.active_maintenance_count > 0
            || self.refreshing_remote
    }

    fn default_tray_tooltip(&self) -> String {
        if self.session_active {
            if let Some(port) = self.session_locked_proxy_port {
                let mode_label = if self.session_mode.as_deref() == Some("LOCAL") {
                    "仅本机"
                } else {
                    "智能按需"
                };
                return format!("AGY Proxy Manager · {mode_label} 运行中（127.0.0.1:{port}）");
            }
        }
        "AGY Proxy Manager · v0.3.0 候选版".into()
    }

    fn log(&mut self, msg: &str) {
        self.logs.push(launcher::now_hms(), msg);
    }

    fn refresh_discovery(&mut self) {
        let (items, warnings) = identity::discover_local_targets(self.app_data_dir.as_deref());
        self.discovered = items;
        for w in warnings {
            self.log(&w);
        }
    }

    fn local_inputs(&self) -> LocalInputs {
        LocalInputs {
            proxy_port: self.settings.proxy_port,
            aurora_path: self.aurora_path.clone(),
            app_path: self.settings.app_path.clone(),
            agy_pid: self.agy_pid,
        }
    }

    fn apply_local_sample(&mut self, sample: LocalSample) -> bool {
        if self.settings.proxy_port != sample.inputs.proxy_port
            || self.aurora_path != sample.inputs.aurora_path
            || self.settings.app_path != sample.inputs.app_path
            || self.agy_pid != sample.inputs.agy_pid
        {
            return false;
        }
        let changed = self.proxy != sample.proxy
            || self.ssh_available != sample.ssh_available
            || self.app_path_resolved != sample.app_path_resolved
            || self.app_installed_version != sample.app_installed_version
            || self.app_running_external != sample.app_running_external;
        let old_warning = std::mem::take(&mut self.proxy_changed_warning);
        self.proxy = sample.proxy;
        self.ssh_available = sample.ssh_available;
        self.app_path_resolved = sample.app_path_resolved;
        self.app_installed_version = sample.app_installed_version;
        self.app_running_external = sample.app_running_external;
        self.update_proxy_warning();
        changed || self.proxy_changed_warning != old_warning
    }

    fn update_proxy_warning(&mut self) {
        if self.session_active {
            if let (Some(locked), Some(locked_source)) = (
                self.session_locked_proxy_port,
                self.session_locked_proxy_source.as_deref(),
            ) {
                self.proxy_changed_warning = config::proxy_session_warning(
                    locked,
                    locked_source,
                    self.proxy.port,
                    &self.proxy.source_label,
                    self.proxy.available,
                    &self.proxy.status_text,
                );
                return;
            }
        }
        self.proxy_changed_warning = None;
    }

    fn build_device_views(&self) -> (Vec<DeviceView>, Vec<DiscoveredTarget>) {
        let mut preset_map: HashMap<TargetKey, &Device> = HashMap::new();
        for d in &self.settings.hosts {
            preset_map.insert(d.key(), d);
        }

        let mut seen = HashSet::new();
        let mut devices = Vec::new();
        let proxy_source_label = if let Some(ref locked_src) = self.session_locked_proxy_source {
            format!("{locked_src}（会话锁定）")
        } else {
            self.proxy.source_label.clone()
        };

        if let Some(ref sess) = self.smart_session {
            for key in sess.requested_keys() {
                if !seen.insert(key.clone()) {
                    continue;
                }
                let preset = preset_map.get(&key).copied();
                let target = key.to_target();
                let device = Device {
                    name: preset.map(|d| d.name.clone()).unwrap_or_default(),
                    host: target.host,
                    user: target.user,
                    port: target.port,
                    remote_proxy_port: sess.remote_port_for(&key),
                    enabled: false,
                };
                let mut report = self.session_reports.get(&key).cloned().unwrap_or_else(|| {
                    ServerStatus::simple("等待连接", "按需连接。", launcher::now_hms())
                });
                report.installed_client = self.app_installed_version.clone();
                let tone = tone_for_status(&report).to_owned();
                let mut details_text = report.details_text(&device, &proxy_source_label);
                if let Some(note) = self.maintenance_notes.get(&key) {
                    details_text.push_str(&format!("\n\n最近维护记录：{note}"));
                }
                devices.push(DeviceView {
                    address: key.address(),
                    name: device.name,
                    remote_proxy_port: device.remote_proxy_port,
                    source: "本次会话".into(),
                    has_preset: preset.is_some(),
                    in_session: true,
                    maintenance_busy: self.maintenance_targets.contains(&key),
                    state: report.state,
                    display_state: report.display_state,
                    summary: report.summary,
                    tone,
                    details_text,
                    key,
                });
            }
        }

        for preset in &self.settings.hosts {
            let key = preset.key();
            if !seen.insert(key.clone()) {
                continue;
            }
            let report = self.session_reports.get(&key).cloned();
            let (state, display_state, summary, tone, mut details_text) = if let Some(mut rep) =
                report
            {
                rep.installed_client = self.app_installed_version.clone();
                let tone = tone_for_status(&rep).to_owned();
                let details = rep.details_text(preset, &proxy_source_label);
                (rep.state, rep.display_state, rep.summary, tone, details)
            } else {
                let addr = key.address();
                (
                    "未请求".into(),
                    "未请求".into(),
                    "未请求".into(),
                    "idle".into(),
                    format!(
                        "{addr}    ·    未请求\n远端代理端口：{}\n\n尚未在本次会话请求连接。请在 Antigravity 内发起 SSH，管理器将按需弹出授权确认。",
                        preset.remote_proxy_port
                    ),
                )
            };
            if let Some(note) = self.maintenance_notes.get(&key) {
                details_text.push_str(&format!("\n\n最近维护记录：{note}"));
            }
            devices.push(DeviceView {
                address: key.address(),
                name: preset.name.clone(),
                remote_proxy_port: preset.remote_proxy_port,
                source: "手动预设".into(),
                has_preset: true,
                in_session: false,
                maintenance_busy: self.maintenance_targets.contains(&key),
                state,
                display_state,
                summary,
                tone,
                details_text,
                key,
            });
        }

        let discovered = self
            .discovered
            .iter()
            .filter(|d| !seen.contains(&d.key))
            .cloned()
            .collect();

        (devices, discovered)
    }

    fn snapshot(&self) -> Snapshot {
        let default_beta2_path = self.beta2_candidates.iter().find(|p| p.is_file()).cloned();
        let (devices, discovered_devices) = self.build_device_views();
        Snapshot {
            settings: self.settings.clone(),
            proxy: self.proxy.clone(),
            ssh_available: self.ssh_available,
            app_path_resolved: self.app_path_resolved.clone(),
            app_installed_version: self.app_installed_version.clone(),
            app_running_external: self.app_running_external,
            session_active: self.session_active,
            session_mode: self.session_mode.clone(),
            session_status: self.session_status.clone(),
            session_locked_proxy_port: self.session_locked_proxy_port,
            session_client_version: self.session_client_version.clone(),
            proxy_changed_warning: self.proxy_changed_warning.clone(),
            latest_alert: self.latest_alert.clone(),
            config_error: self.config_error.clone(),
            default_beta2_path,
            refreshing_remote: self.refreshing_remote,
            devices,
            discovered_devices,
            logs: self.logs.items(),
            latest_log: self.logs.latest().cloned(),
            active_cleanup_count: self.active_cleanup_count,
            session_preparing: self.session_preparing,
            session_tearing_down: self.session_tearing_down,
            any_active_tunnel: self.active_tunnel(None),
            pending_launch: self.pending_launch,
            pending_exit_confirm: self.pending_exit_confirm,
        }
    }
}

fn emit_state(app: &AppHandle) {
    let _ = app.emit("state-changed", ());
}

fn update_tray_tooltip(app: &AppHandle, text: &str) {
    if let Some(tray) = app.tray_by_id("main-tray") {
        let _ = tray.set_tooltip(Some(text));
    }
}

fn spawn_local_monitor(
    app: AppHandle,
    core: Arc<Mutex<CoreState>>,
    win_state: Arc<Mutex<WindowState>>,
) {
    std::thread::Builder::new()
        .name("local-monitor".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            let (should_probe, sess_opt) = {
                let is_tray = matches!(*win_state.lock().unwrap(), WindowState::Tray);
                let guard = core.lock().unwrap();
                (
                    !is_tray || guard.session_active,
                    guard.smart_session.clone(),
                )
            };
            if let Some(ref sess) = sess_opt {
                sess.check_local_processes();
            }
            if should_probe && refresh_local_sample(&core) {
                emit_state(&app);
            }
        })
        .ok();
}

#[tauri::command]
async fn ready(window: WebviewWindow, core: State<'_, AppCore>) -> Result<Snapshot, String> {
    *core.window_state.lock().unwrap() = WindowState::Visible;
    window.show().map_err(|e| e.to_string())?;
    let _ = window.set_focus();
    let snap = {
        let mut guard = core.inner.lock().unwrap();
        let snap = guard.snapshot();
        guard.pending_launch = false;
        guard.pending_exit_confirm = false;
        snap
    };
    Ok(snap)
}

#[tauri::command]
async fn snapshot(core: State<'_, AppCore>) -> Result<Snapshot, String> {
    Ok(core.inner.lock().unwrap().snapshot())
}

#[tauri::command]
async fn refresh_local(core: State<'_, AppCore>) -> Result<Snapshot, String> {
    let inner = core.inner.clone();
    tokio::task::spawn_blocking(move || {
        let (inputs, app_data) = {
            let guard = inner.lock().unwrap();
            (guard.local_inputs(), guard.app_data_dir.clone())
        };
        let sample = sample_local(inputs);
        let (discovered, disc_warns) = identity::discover_local_targets(app_data.as_deref());

        let mut guard = inner.lock().unwrap();
        guard.apply_local_sample(sample);
        guard.discovered = discovered;
        for w in disc_warns {
            guard.log(&w);
        }
        guard.log("已刷新本机代理、Antigravity、OpenSSH 与发现列表。");
        guard.snapshot()
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn refresh_all(app: AppHandle, core: State<'_, AppCore>) -> Result<Snapshot, String> {
    {
        let mut guard = core.inner.lock().unwrap();
        if guard.refreshing_remote {
            return Err("正在刷新远端状态，请稍候。".into());
        }
        guard.refreshing_remote = true;
    }
    emit_state(&app);

    let local_res = refresh_local(core.clone()).await;
    if let Err(err) = local_res {
        core.inner.lock().unwrap().refreshing_remote = false;
        emit_state(&app);
        return Err(err);
    }

    let session_opt = core.inner.lock().unwrap().smart_session.clone();
    let Some(session) = session_opt else {
        let snap = {
            let mut guard = core.inner.lock().unwrap();
            guard.refreshing_remote = false;
            guard.log("当前没有活动智能会话，仅刷新本机与发现列表，未访问 SSH 设备。");
            guard.snapshot()
        };
        emit_state(&app);
        return Ok(snap);
    };

    let results = session.refresh_all().await;
    {
        let mut guard = core.inner.lock().unwrap();
        guard.refreshing_remote = false;
        let same_session = guard
            .smart_session
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &session));
        if !same_session {
            guard.log("[刷新] 会话已结束，已忽略旧会话远端刷新结果。");
        } else if results.is_empty() {
            guard.log("[刷新] 本次会话尚无已授权设备，未访问未授权预设或历史设备。");
        } else {
            for (key, msg) in results {
                guard.log(&format!("[刷新] {}：{msg}", key.address()));
            }
        }
    }
    emit_state(&app);
    Ok(core.inner.lock().unwrap().snapshot())
}

#[tauri::command]
async fn run_maintenance(
    app: AppHandle,
    core: State<'_, AppCore>,
    target: TargetKey,
    op: String,
) -> Result<MaintenanceResult, String> {
    let parsed_op = match op.as_str() {
        "diagnose" => MaintenanceOp::Diagnose,
        "testRemote" => MaintenanceOp::TestRemote,
        "cleanup" => MaintenanceOp::Cleanup,
        _ => return Err("不支持的维护操作类型。".into()),
    };
    let op_title = match parsed_op {
        MaintenanceOp::Diagnose => "只读诊断",
        MaintenanceOp::TestRemote => "临时测试隧道",
        MaintenanceOp::Cleanup => "清理远端托管区块",
    };

    let (settings, device, aurora_path, locked_port) = {
        let mut guard = core.inner.lock().unwrap();
        if maintenance_blocked_by_local(&guard.settings.mode) {
            return Err(
                "当前为「仅本机 (LOCAL)」模式，管理器不启动 SSH 代理链路，禁止直接触发远端维护操作（不会隐式切换模式）；如需维护请先在设置中手动切换为 SMART。"
                    .into(),
            );
        }
        if !ssh::system_ssh().is_ok_and(|p| p.is_file()) {
            return Err("未找到系统 OpenSSH 客户端（ssh.exe），无法执行远端维护。".into());
        }
        if guard.maintenance_targets.contains(&target) {
            return Err(format!(
                "{} 正在执行另一项维护操作，请稍候。",
                target.address()
            ));
        }
        if parsed_op == MaintenanceOp::Cleanup && guard.active_cleanup_count > 0 {
            return Err(
                "已有远端清理任务正在执行；为避免不同 SSH 别名指向同一远端时并发清理，请等待现有清理完成后再试。"
                    .into(),
            );
        }
        if matches!(
            parsed_op,
            MaintenanceOp::TestRemote | MaintenanceOp::Cleanup
        ) {
            if cleanup_blocked_by_smart(
                guard.session_preparing,
                guard.session_active,
                guard.session_tearing_down,
                guard.session_mode.as_deref(),
            ) {
                let reason = if parsed_op == MaintenanceOp::Cleanup {
                    "SMART 会话正在准备、运行或收尾期间禁止显式清理远端托管区块（同端口或不同 SSH 别名亦可能指向同一远端），请先退出 SMART 会话并等待收尾完成后再清理。"
                } else {
                    "SMART 会话正在准备、运行或收尾期间暂不能执行临时测试隧道（不同 SSH 别名也可能指向同一远端）；只读诊断不受影响。"
                };
                return Err(reason.into());
            }
            if guard.active_tunnel(Some(&target)) {
                return Err(format!(
                    "{} 当前存在活动自管隧道（不同 SSH 别名也可能指向同一远端），请先结束 SMART 会话或断开隧道后再执行{op_title}。",
                    target.address()
                ));
            }
        }

        let t = target.to_target();
        let preset = guard.settings.hosts.iter().find(|d| d.key() == target);
        let remote_port = guard
            .smart_session
            .as_ref()
            .filter(|sess| sess.requested_keys().contains(&target))
            .map(|sess| sess.remote_port_for(&target))
            .unwrap_or_else(|| guard.settings.resolve_remote_port(&target));
        let device = Device {
            name: preset.map(|d| d.name.clone()).unwrap_or_default(),
            host: t.host,
            user: t.user,
            port: t.port,
            remote_proxy_port: remote_port,
            enabled: true,
        };

        guard.active_maintenance_count += 1;
        if parsed_op == MaintenanceOp::Cleanup {
            guard.active_cleanup_count += 1;
        }
        guard.maintenance_targets.insert(target.clone());
        guard.log(&format!(
            "[维护] 开始对 {} 执行{op_title}…",
            target.address()
        ));
        (
            guard.settings.clone(),
            device,
            guard.aurora_path.clone(),
            guard.session_locked_proxy_port,
        )
    };
    emit_state(&app);

    let proxy_port_res = tokio::task::spawn_blocking(move || -> Result<u16, String> {
        if let Some(p) = locked_port {
            if parsed_op == MaintenanceOp::TestRemote {
                let (tcp, http, detail) =
                    proxy::probe_http_proxy_sync(p, Duration::from_millis(900));
                if !(tcp && http) {
                    return Err(format!("本机会话代理 127.0.0.1:{p} 不可用：{detail}"));
                }
            }
            return Ok(p);
        }
        let res = proxy::detect_local_proxy(settings.proxy_port, &aurora_path);
        match parsed_op {
            MaintenanceOp::TestRemote => {
                if !res.available {
                    return Err(format!(
                        "本机代理不可用（{} · 127.0.0.1:{}）：{}",
                        res.source_label, res.port, res.detail
                    ));
                }
                Ok(res.port)
            }
            MaintenanceOp::Diagnose => Ok(if res.port > 0 { res.port } else { 29290 }),
            MaintenanceOp::Cleanup => Ok(if res.port > 0 { res.port } else { 29290 }),
        }
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));

    let proxy_port = match proxy_port_res {
        Ok(p) => p,
        Err(err) => {
            let mut guard = core.inner.lock().unwrap();
            clear_maintenance(&mut guard, parsed_op, &target);
            guard.log(&format!(
                "[维护] {} {op_title}未开始：{err}",
                target.address()
            ));
            emit_state(&app);
            return Err(err);
        }
    };

    let (op_cancel_tx, op_cancel_rx) = watch::channel(false);
    let mut global_cancel_rx = core.maintenance_cancel_tx.subscribe();
    let timed_out_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let timed_out_timer = timed_out_flag.clone();
    let op_cancel_for_watcher = op_cancel_tx.clone();
    let cancel_watcher = tokio::spawn(async move {
        let timeout_fut = tokio::time::sleep(Duration::from_secs(120));
        tokio::pin!(timeout_fut);
        loop {
            if *global_cancel_rx.borrow() {
                let _ = op_cancel_for_watcher.send(true);
                break;
            }
            tokio::select! {
                _ = &mut timeout_fut => {
                    timed_out_timer.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = op_cancel_for_watcher.send(true);
                    break;
                }
                changed = global_cancel_rx.changed() => {
                    if changed.is_err() || *global_cancel_rx.borrow() {
                        let _ = op_cancel_for_watcher.send(true);
                        break;
                    }
                }
            }
        }
    });

    let inner_log = core.inner.clone();
    let app_log = app.clone();
    let settings_run = core.inner.lock().unwrap().settings.clone();

    let run_res = tokio::task::spawn_blocking(move || {
        // Each maintenance child runs in its own Job Object (see worker.rs), so the
        // remote-side flock/AGY:CONFIG check covers the whole PowerShell -> ssh tree
        // and cannot overlap with another maintenance process group.
        worker::run_maintenance(
            parsed_op,
            &settings_run,
            &device,
            proxy_port,
            op_cancel_rx,
            move |line| {
                {
                    let mut guard = inner_log.lock().unwrap();
                    guard.log(line);
                }
                emit_state(&app_log);
            },
        )
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    let _ = op_cancel_tx.send(true);
    cancel_watcher.abort();
    let op_timed_out = timed_out_flag.load(std::sync::atomic::Ordering::SeqCst);

    let result = {
        let mut guard = core.inner.lock().unwrap();
        clear_maintenance(&mut guard, parsed_op, &target);

        match run_res {
            Ok((code, lines)) => {
                let success = code == 0 && !op_timed_out;
                let summary = if op_timed_out {
                    format!("{op_title}超时（120 秒），已自动终止子进程并释放临时资源。")
                } else {
                    match (parsed_op, success) {
                        (MaintenanceOp::Diagnose, true) => {
                            "只读诊断完成（SSH 与远端探针已采样；网络可达不等同于模型可用）。"
                                .into()
                        }
                        (MaintenanceOp::Diagnose, false) => {
                            "只读诊断完成，但存在未通过项，请查看下方详细日志。".into()
                        }
                        (MaintenanceOp::TestRemote, true) => {
                            "临时测试隧道验证通过，已释放临时隧道且未修改 ~/.bashrc。".into()
                        }
                        (MaintenanceOp::TestRemote, false) => {
                            "临时测试隧道未通过，已确保释放临时资源。".into()
                        }
                        (MaintenanceOp::Cleanup, true) => {
                            "已完成远端 ~/.bashrc 托管区块清理（仅处理精确匹配区块并保留备份）。"
                                .into()
                        }
                        (MaintenanceOp::Cleanup, false) => {
                            "远端清理未完成或存在冲突，已保护现有配置未强改。".into()
                        }
                    }
                };
                guard.maintenance_notes.insert(
                    target.clone(),
                    format!("{} · {op_title}：{}", launcher::now_hms(), summary),
                );
                guard.log(&format!("[维护] {} {summary}", target.address()));
                let redacted_lines = lines
                    .iter()
                    .map(|line| crate::status::sanitize_log_message(line))
                    .collect();
                Ok(MaintenanceResult {
                    address: target.address(),
                    operation: op_title.into(),
                    success,
                    summary,
                    lines: redacted_lines,
                })
            }
            Err(err) => {
                guard.log(&format!(
                    "[维护] {} {op_title}失败：{err}",
                    target.address()
                ));
                Err(err)
            }
        }
    };
    emit_state(&app);
    result
}

fn session_busy(guard: &CoreState) -> bool {
    guard.session_preparing || guard.session_active || guard.session_tearing_down
}

fn clear_maintenance(guard: &mut CoreState, op: MaintenanceOp, target: &TargetKey) {
    guard.active_maintenance_count = guard.active_maintenance_count.saturating_sub(1);
    if op == MaintenanceOp::Cleanup {
        guard.active_cleanup_count = guard.active_cleanup_count.saturating_sub(1);
    }
    guard.maintenance_targets.remove(target);
}

fn commit_config<F, T>(
    core: &AppCore,
    build: F,
) -> Result<(Snapshot, T, Option<LocalInputs>), String>
where
    F: FnOnce(&mut CoreState) -> Result<(Settings, T, String), String>,
{
    let _writer_guard = core.writer.lock().map_err(|_| "配置写入被占用")?;
    let (next, result, log_msg, path, old_inputs) = {
        let mut guard = core.inner.lock().unwrap();
        if let Some(ref err) = guard.config_error {
            return Err(format!("原配置文件已损坏且未覆盖：{err}"));
        }
        guard.saving = true;
        let (next, result, log_msg) = match build(&mut guard) {
            Ok(built) => built,
            Err(err) => {
                guard.saving = false;
                return Err(err);
            }
        };
        let next = next.normalized();
        (
            next,
            result,
            log_msg,
            guard.settings_path.clone(),
            guard.local_inputs(),
        )
    };
    let save_res = config::save(&path, &next);
    let mut guard = core.inner.lock().unwrap();
    guard.saving = false;
    save_res?;
    guard.settings = next;
    guard.pending_import = None;
    let changed_inputs = guard.settings.proxy_port != old_inputs.proxy_port
        || guard.settings.app_path != old_inputs.app_path;
    if session_busy(&guard) {
        guard.log(&format!(
            "{log_msg} 当前会话固定的设置与端口不变，改动将于下次启动 AGY 时生效。"
        ));
    } else {
        guard.log(&log_msg);
    }
    let snap = guard.snapshot();
    let refresh_inputs = changed_inputs.then(|| guard.local_inputs());
    Ok((snap, result, refresh_inputs))
}

async fn finish_commit<T>(
    core: &AppCore,
    (mut snap, result, refresh_inputs): (Snapshot, T, Option<LocalInputs>),
) -> (Snapshot, T) {
    let Some(inputs) = refresh_inputs else {
        return (snap, result);
    };
    if let Ok(sample) = tokio::task::spawn_blocking(move || sample_local(inputs)).await {
        let mut guard = core.inner.lock().unwrap();
        guard.apply_local_sample(sample);
        snap = guard.snapshot();
    }
    (snap, result)
}

#[tauri::command]
async fn save_settings(core: State<'_, AppCore>, settings: Settings) -> Result<Snapshot, String> {
    let next = settings.normalized();
    next.validate()?;
    if !next.app_path.is_empty() && !Path::new(&next.app_path).is_file() {
        return Err(format!("找不到指定的程序：{}", next.app_path));
    }
    let target_mode = next.mode.clone();
    let committed = commit_config(&core, move |guard| {
        if session_busy(guard) && target_mode != guard.settings.mode {
            return Err("当前会话正在准备或运行中，无法切换启动模式。".into());
        }
        Ok((next, (), "设置已保存。".into()))
    })?;
    Ok(finish_commit(&core, committed).await.0)
}

#[tauri::command]
async fn upsert_preset(
    core: State<'_, AppCore>,
    original_key: Option<TargetKey>,
    device: Device,
) -> Result<Snapshot, String> {
    let label = if original_key.is_some() {
        "已更新设备预设"
    } else {
        "已保存设备预设"
    };
    let committed = commit_config(&core, move |guard| {
        let next = guard
            .settings
            .upsert_preset(original_key.as_ref(), device)?;
        Ok((next, (), label.into()))
    })?;
    Ok(finish_commit(&core, committed).await.0)
}

#[tauri::command]
async fn remove_preset(core: State<'_, AppCore>, key: TargetKey) -> Result<Snapshot, String> {
    let log_msg = format!("已从本地预设移除 {}（未修改远端文件）。", key.address());
    let committed = commit_config(&core, move |guard| {
        let next = guard.settings.remove_preset(&key)?;
        Ok((next, (), log_msg))
    })?;
    Ok(finish_commit(&core, committed).await.0)
}

#[tauri::command]
async fn preview_import(core: State<'_, AppCore>, path: PathBuf) -> Result<ImportPreview, String> {
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) => {
            core.inner.lock().unwrap().pending_import = None;
            return Err(format!("无法读取所选旧版配置文件：{e}"));
        }
    };
    let mut guard = core.inner.lock().unwrap();
    let next_id = guard.next_preview_id.wrapping_add(1).max(1);
    match config::preview_beta2_import(&guard.settings, &bytes, next_id) {
        Ok(preview) => {
            guard.next_preview_id = next_id;
            guard.pending_import = Some(config::ImportBinding::new(
                &guard.settings,
                &bytes,
                &path,
                next_id,
            ));
            Ok(preview)
        }
        Err(e) => {
            guard.pending_import = None;
            Err(e)
        }
    }
}

#[tauri::command]
async fn apply_import(
    core: State<'_, AppCore>,
    path: PathBuf,
    preview_id: u32,
    import_settings: bool,
    target_mode: Option<String>,
) -> Result<(Snapshot, ImportOutcome), String> {
    let read_path = path.clone();
    let read_res = tokio::task::spawn_blocking(move || fs::read(&read_path))
        .await
        .map_err(|e| format!("读取旧版配置文件任务失败：{e}"))
        .and_then(|r| r.map_err(|e| format!("无法读取所选旧版配置文件：{e}")));
    let committed = commit_config(&core, move |guard| {
        let binding = guard
            .pending_import
            .take()
            .ok_or("缺少预览校验状态，请先重新预览旧版配置。")?;
        if session_busy(guard) && import_settings {
            return Err(
                "当前会话正在准备或运行中，导入全局设置请先结束会话；您仍可仅导入设备预设。".into(),
            );
        }
        let bytes = read_res?;
        let (next, outcome) = config::apply_beta2_import(
            &guard.settings,
            &bytes,
            &path,
            preview_id,
            &binding,
            import_settings,
            target_mode.as_deref(),
        )?;
        let log_msg = format!(
            "已导入旧版配置：新增 {} 台预设，跳过重复 {} 台，保留冲突 {} 台（已忽略旧版固定预连标记 {} 项）。",
            outcome.added_count,
            outcome.duplicate_count,
            outcome.conflict_count,
            outcome.ignored_enabled_count
        );
        Ok((next, outcome, log_msg))
    })?;
    Ok(finish_commit(&core, committed).await)
}

#[tauri::command]
async fn start_agy(app: AppHandle, core: State<'_, AppCore>) -> Result<Snapshot, String> {
    let (settings, aurora_path) = {
        let mut guard = core.inner.lock().unwrap();
        if let Some(ref err) = guard.config_error {
            return Err(format!("配置文件损坏，请先处理或恢复备份后再启动：{err}"));
        }
        if guard.saving {
            return Err("正在保存配置，请稍候再启动。".into());
        }
        if session_busy(&guard) {
            return Err("本次会话正在准备或已在运行中，无需重复启动。".into());
        }
        if guard.settings.mode == "SMART"
            && smart_start_blocked_by_cleanup(guard.active_cleanup_count)
        {
            return Err(
                "正在执行远端清理任务；为避免与远端托管区块清理并发冲突，清理完成前不能启动 SMART 会话。".into(),
            );
        }
        guard.session_preparing = true;
        guard.session_mode = Some(guard.settings.mode.clone());
        guard.session_status = "正在准备…".into();
        (guard.settings.clone(), guard.aurora_path.clone())
    };
    emit_state(&app);

    let is_smart = settings.mode == "SMART";
    let session_start_settings = settings.clone();

    // Step 1: Perform local blocking preflight checks (AGY not already running, AGY exe exists, proxy HTTP check, OpenSSH if SMART)
    let preflight_inner = core.inner.clone();
    let preflight = tokio::task::spawn_blocking(
        move || -> Result<(String, Option<String>, ProxyResolution), String> {
            if launcher::is_app_running(None) {
                return Err("检测到已有 Antigravity 实例正在运行。请先保存工作并完全退出（包括系统托盘），管理器不会接管或重复启动。".into());
            }
            let app_path = launcher::resolve_app_path(&settings.app_path)?;
            let client_ver = launcher::desktop_version(&app_path);
            if is_smart && !ssh::system_ssh().is_ok_and(|p| p.is_file()) {
                return Err("未找到系统 OpenSSH 客户端（ssh.exe），智能按需模式不可用。您可手动切换为「仅本机 (LOCAL)」模式。".into());
            }
            let proxy_res = proxy::detect_local_proxy(settings.proxy_port, &aurora_path);
            if !proxy_res.available {
                return Err(format!(
                    "本机代理不可用（{} · 127.0.0.1:{}）：{}",
                    proxy_res.source_label, proxy_res.port, proxy_res.detail
                ));
            }
            Ok((app_path, client_ver, proxy_res))
        },
    )
    .await
    .unwrap_or_else(|e| Err(e.to_string()));

    let (app_path, client_ver, proxy_res) = match preflight {
        Ok(ok) => ok,
        Err(err) => {
            let _ =
                tokio::task::spawn_blocking(move || refresh_local_sample(&preflight_inner)).await;
            let mut guard = core.inner.lock().unwrap();
            reset_start_failure(&mut guard, Some(format!("启动检查未通过：{err}")));
            drop(guard);
            emit_state(&app);
            return Err(err);
        }
    };

    if core.inner.lock().unwrap().force_exit {
        abort_started_session(&core.inner, None, None).await;
        return Err("管理器正在退出，已中止本次启动。".into());
    }

    // Step 2: If SMART, start current-user named pipe server BEFORE launching Antigravity.exe
    let mut started_session: Option<Arc<SmartSession>> = None;
    if is_smart {
        let inner_status = core.inner.clone();
        let app_status = app.clone();
        let inner_log = core.inner.clone();
        let app_log = app.clone();

        let session_res = SmartSession::start(
            session_start_settings.clone(),
            proxy_res.port,
            client_ver.clone(),
            core.auth_queue.clone(),
            move |key, report| {
                let tooltip_update = {
                    let mut guard = inner_status.lock().unwrap();
                    guard.session_reports.insert(key.clone(), report.clone());
                    if let Some(title) = guard.alerts.record(key, &report) {
                        let reason = crate::status::sanitize_log_message(&report.reason);
                        let line = format!("{title}：{} — {}", key.address(), reason);
                        guard.latest_alert = Some(line.clone());
                        guard.latest_alert_key = Some(key.clone());
                        guard.log(&format!("[告警] {line}"));
                        Some(format!("AGY Proxy Manager · {title}（{}）", key.address()))
                    } else if ServerStatus::is_healthy(&report.state)
                        && guard.latest_alert_key.as_ref() == Some(key)
                    {
                        guard.latest_alert = None;
                        guard.latest_alert_key = None;
                        Some(guard.default_tray_tooltip())
                    } else {
                        None
                    }
                };
                if let Some(tip) = tooltip_update {
                    update_tray_tooltip(&app_status, &tip);
                }
                emit_state(&app_status);
            },
            move |msg| {
                {
                    let mut guard = inner_log.lock().unwrap();
                    guard.log(msg);
                }
                emit_state(&app_log);
            },
        );

        match session_res {
            Ok(sess) => started_session = Some(sess),
            Err(err) => {
                {
                    let mut guard = core.inner.lock().unwrap();
                    reset_start_failure(
                        &mut guard,
                        Some(format!("无法启动智能按需管道服务端：{err}")),
                    );
                }
                emit_state(&app);
                return Err(err);
            }
        }
    }

    if core.inner.lock().unwrap().force_exit {
        abort_started_session(&core.inner, started_session.take(), None).await;
        return Err("管理器正在退出，已中止本次启动。".into());
    }

    // Step 3: Launch Antigravity.exe directly
    let pipe_for_launch = started_session.as_ref().map(|s| s.pipe_name.clone());
    let bypass_hosts: Vec<String> = session_start_settings
        .hosts
        .iter()
        .map(|d| d.host.clone())
        .collect();

    let spawn_res = tokio::task::spawn_blocking({
        let app_path = app_path.clone();
        let port = proxy_res.port;
        move || launcher::launch_agy(&app_path, port, &bypass_hosts, pipe_for_launch.as_deref())
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));

    let mut child = match spawn_res {
        Ok(c) => c,
        Err(err) => {
            abort_started_session(
                &core.inner,
                started_session.take(),
                Some(format!("启动 Antigravity 失败：{err}")),
            )
            .await;
            emit_state(&app);
            return Err(err);
        }
    };

    let pid = child.id();
    let mode_str = if is_smart { "SMART" } else { "LOCAL" };
    let (snap, tooltip) = {
        let mut guard = core.inner.lock().unwrap();
        guard.proxy = proxy_res.clone();
        guard.app_path_resolved = app_path;
        guard.app_installed_version = client_ver.clone();
        guard.app_running_external = false;
        guard.agy_pid = Some(pid);
        guard.smart_session = started_session.clone();
        guard.session_reports.clear();
        guard.alerts.clear();
        guard.latest_alert = None;
        guard.latest_alert_key = None;
        guard.session_preparing = false;
        guard.session_active = true;
        guard.session_mode = Some(mode_str.into());
        guard.session_status = "本次会话运行中".into();
        guard.session_locked_proxy_port = Some(proxy_res.port);
        guard.session_locked_proxy_source = Some(proxy_res.source_label.clone());
        guard.session_client_version = client_ver;
        guard.proxy_changed_warning = None;
        if is_smart {
            guard.log(&format!(
                "[智能] 已通过 {}（127.0.0.1:{}）启动 Antigravity（PID {}），按需监听本机 SSH 请求。",
                proxy_res.source_label, proxy_res.port, pid
            ));
        } else {
            guard.log(&format!(
                "[仅本机] 已通过 {}（127.0.0.1:{}）启动 Antigravity（PID {}），不为 SSH 准备代理。",
                proxy_res.source_label, proxy_res.port, pid
            ));
        }
        (guard.snapshot(), guard.default_tray_tooltip())
    };

    update_tray_tooltip(&app, &tooltip);
    emit_state(&app);

    let inner_wait = core.inner.clone();
    let app_wait = app.clone();
    tokio::task::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = child.wait();
        })
        .await;

        let sess_to_close = {
            let mut guard = inner_wait.lock().unwrap();
            take_session_for_teardown(&mut guard)
        };
        if let Some(sess) = sess_to_close {
            sess.shutdown().await;
        }
        {
            let mut guard = inner_wait.lock().unwrap();
            guard.agy_pid = None;
            guard.session_preparing = false;
            guard.session_active = false;
            guard.session_tearing_down = false;
            guard.session_mode = None;
            guard.session_status = "待启动".into();
            guard.session_locked_proxy_port = None;
            guard.session_locked_proxy_source = None;
            guard.session_client_version = None;
            guard.proxy_changed_warning = None;
            guard.session_reports.clear();
            guard.alerts.clear();
            guard.latest_alert = None;
            guard.latest_alert_key = None;
            guard.app_running_external = launcher::is_app_running(None);
            guard.log("Antigravity 已退出，本次会话授权与自管隧道已结束。");
        }
        update_tray_tooltip(&app_wait, "AGY Proxy Manager · v0.3.0 候选版");
        emit_state(&app_wait);
    });

    Ok(snap)
}

#[tauri::command]
async fn clear_logs(app: AppHandle, core: State<'_, AppCore>) -> Result<Snapshot, String> {
    let (snap, tip) = {
        let mut guard = core.inner.lock().unwrap();
        guard.logs.clear();
        guard.latest_alert = None;
        guard.latest_alert_key = None;
        (guard.snapshot(), guard.default_tray_tooltip())
    };
    update_tray_tooltip(&app, &tip);
    Ok(snap)
}

#[tauri::command]
fn set_dirty(core: State<'_, AppCore>, dirty: bool) {
    core.inner.lock().unwrap().has_unsaved_edits = dirty;
}

#[tauri::command]
fn to_tray(window: WebviewWindow, core: State<'_, AppCore>) -> Result<(), String> {
    {
        let mut guard = core.inner.lock().unwrap();
        if guard.saving {
            return Err("正在保存配置，请稍后再收起。".into());
        }
        guard.has_unsaved_edits = false;
    }
    if core.window_state.lock().unwrap().begin_collapse() {
        if let Err(e) = window.destroy() {
            *core.window_state.lock().unwrap() = WindowState::Visible;
            return Err(e.to_string());
        }
    }
    Ok(())
}

#[tauri::command]
async fn confirm_exit(app: AppHandle, core: State<'_, AppCore>) -> Result<(), String> {
    shutdown_exit_session(begin_exit(&core)).await;
    app.exit(0);
    Ok(())
}

#[tauri::command]
async fn pick_file(window: WebviewWindow, kind: String) -> Result<Option<String>, String> {
    use windows_sys::Win32::{
        Foundation::HWND,
        UI::Controls::Dialogs::{
            GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST, OPENFILENAMEW,
        },
    };
    let owner: HWND = window
        .hwnd()
        .map(|h| h.0 as HWND)
        .unwrap_or(std::ptr::null_mut());
    let owner_addr = owner as usize;

    tokio::task::spawn_blocking(move || {
        let filter_str = if kind == "agy" {
            "Antigravity 主程序 (Antigravity.exe)\0Antigravity.exe\0所有可执行文件 (*.exe)\0*.exe\0\0"
        } else {
            "Beta 2 配置文件 (*.json)\0*.json\0\0"
        };
        let title_str = if kind == "agy" {
            "选择 Antigravity.exe\0"
        } else {
            "选择旧版 Beta 2 settings.json\0"
        };
        let filter: Vec<u16> = filter_str.encode_utf16().collect();
        let title: Vec<u16> = title_str.encode_utf16().collect();
        let mut file_buf = vec![0u16; 4096];
        let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner_addr as HWND;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = file_buf.as_mut_ptr();
        ofn.nMaxFile = file_buf.len() as u32;
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY;

        if unsafe { GetOpenFileNameW(&mut ofn) } != 0 {
            let end = file_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(file_buf.len());
            Ok(Some(String::from_utf16_lossy(&file_buf[..end])))
        } else {
            Ok(None)
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

fn restore(app: &AppHandle) {
    let core = app.state::<AppCore>();
    let action = core.window_state.lock().unwrap().restore();
    match action {
        Action::Wait => (),
        Action::Focus => {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
                let (launch, confirm_exit) = {
                    let mut guard = core.inner.lock().unwrap();
                    (
                        std::mem::take(&mut guard.pending_launch),
                        std::mem::take(&mut guard.pending_exit_confirm),
                    )
                };
                if launch {
                    let _ = app.emit("trigger-start", ());
                }
                if confirm_exit {
                    let _ = app.emit("confirm-exit", ());
                }
            }
        }
        Action::Create => {
            let app = app.clone();
            let win_state = core.window_state.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let config = &app.config().app.windows[0];
                if let Err(err) =
                    WebviewWindowBuilder::from_config(&app, config).and_then(|b| b.build())
                {
                    *win_state.lock().unwrap() = WindowState::Tray;
                    eprintln!("Cannot reopen window: {err}");
                    let should_confirm = {
                        let core = app.state::<AppCore>();
                        let mut guard = core.inner.lock().unwrap();
                        std::mem::take(&mut guard.pending_exit_confirm)
                    };
                    if should_confirm {
                        use windows_sys::Win32::UI::WindowsAndMessaging::{
                            MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO,
                        };
                        let text: Vec<u16> = "当前存在活动会话或后台任务。确认退出将停止管理器自有隧道与 Worker（不强制关闭 Antigravity，不清理远端配置）。\n\n确认退出管理器？\0".encode_utf16().collect();
                        let cap: Vec<u16> = "AGY Proxy Manager\0".encode_utf16().collect();
                        let choice = unsafe {
                            MessageBoxW(
                                std::ptr::null_mut(),
                                text.as_ptr(),
                                cap.as_ptr(),
                                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                            )
                        };
                        if choice == IDYES {
                            let core = app.state::<AppCore>();
                            let sess = begin_exit(&core);
                            tauri::async_runtime::block_on(shutdown_exit_session(sess));
                            app.exit(0);
                        }
                    }
                }
            });
        }
    }
}

fn request_tray_start(app: &AppHandle) {
    {
        let core = app.state::<AppCore>();
        core.inner.lock().unwrap().pending_launch = true;
    }
    restore(app);
}

fn request_tray_exit(app: &AppHandle) {
    let active = {
        let core = app.state::<AppCore>();
        let mut guard = core.inner.lock().unwrap();
        if guard.has_active_work() {
            guard.pending_exit_confirm = true;
            true
        } else {
            guard.force_exit = true;
            false
        }
    };
    if active {
        restore(app);
    } else {
        app.exit(0);
    }
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| restore(app)))
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() != "main" {
                    return;
                }
                let app = window.app_handle();
                let core = app.state::<AppCore>();
                let (has_active_work, has_unsaved_edits, force_exit) = {
                    let guard = core.inner.lock().unwrap();
                    (
                        guard.has_active_work(),
                        guard.has_unsaved_edits,
                        guard.force_exit,
                    )
                };
                let decision = core
                    .window_state
                    .lock()
                    .unwrap()
                    .decide_close(has_active_work, force_exit);
                match decision {
                    CloseDecision::ConfirmActiveExit => {
                        api.prevent_close();
                        let _ = app.emit("confirm-exit", ());
                    }
                    CloseDecision::ExitImmediately if has_unsaved_edits && !force_exit => {
                        api.prevent_close();
                        let _ = app.emit("confirm-unsaved-close", ());
                    }
                    CloseDecision::ExitImmediately | CloseDecision::Ignore => (),
                }
            }
        })
        .setup(|app| {
            let local_data = app.path().local_data_dir()?;
            let app_data_dir = app.path().config_dir().ok();
            let settings_path = local_data.join("AGY-Proxy-Manager-V3/settings.json");
            let aurora_path = app
                .path()
                .config_dir()?
                .join("Aurora Slim/box-settings.json");
            let beta2_candidates = vec![
                local_data.join("AGY-Proxy-Manager/beta-0.2/settings.json"),
                local_data.join("AGY-Proxy-Manager/settings.json"),
            ];

            let (settings, config_error) = match config::load(&settings_path) {
                Ok(s) => (s, None),
                Err(err) => (Settings::default(), Some(err)),
            };

            let mut state = CoreState {
                settings_path: settings_path.clone(),
                aurora_path,
                app_data_dir,
                beta2_candidates,
                config_error: config_error.clone(),
                settings,
                proxy: proxy::ProxyResolution {
                    source: proxy::ProxySource::None,
                    source_label: "检测中".into(),
                    port: 0,
                    tcp_ok: false,
                    http_ok: false,
                    available: false,
                    status_text: "检测中".into(),
                    detail: String::new(),
                },
                ssh_available: false,
                app_path_resolved: String::new(),
                app_installed_version: None,
                app_running_external: false,
                session_preparing: false,
                session_active: false,
                session_tearing_down: false,
                pending_import: None,
                next_preview_id: 0,
                session_mode: None,
                session_status: "待启动".into(),
                session_locked_proxy_port: None,
                session_locked_proxy_source: None,
                session_client_version: None,
                proxy_changed_warning: None,
                latest_alert: None,
                latest_alert_key: None,
                agy_pid: None,
                smart_session: None,
                session_reports: HashMap::new(),
                maintenance_notes: HashMap::new(),
                maintenance_targets: HashSet::new(),
                discovered: Vec::new(),
                alerts: AlertDeduplicator::default(),
                logs: LogBuffer::new(500),
                saving: false,
                has_unsaved_edits: false,
                force_exit: false,
                refreshing_remote: false,
                active_maintenance_count: 0,
                active_cleanup_count: 0,
                pending_launch: false,
                pending_exit_confirm: false,
            };
            let sample = sample_local(state.local_inputs());
            let _ = state.apply_local_sample(sample);
            state.refresh_discovery();
            state.log(
                "配置文件：AGY-Proxy-Manager-V3/settings.json（位于当前用户本地应用数据目录）",
            );
            if let Some(err) = config_error {
                state.log(&format!("配置文件加载异常：{err}"));
            }
            if state.app_running_external {
                state.log("检测到已有 Antigravity 正在运行，启动新会话前请先保存工作并完全退出。");
            }

            let inner = Arc::new(Mutex::new(state));
            let window_state = Arc::new(Mutex::new(WindowState::default()));
            let (maintenance_cancel_tx, _) = watch::channel(false);
            spawn_local_monitor(app.handle().clone(), inner.clone(), window_state.clone());

            app.manage(AppCore {
                inner,
                window_state,
                writer: Mutex::new(()),
                auth_queue: AuthQueue::default(),
                maintenance_cancel_tx,
            });

            let open = MenuItem::with_id(app, "restore", "打开管理器", true, None::<&str>)?;
            let launch = MenuItem::with_id(app, "start", "启动 AGY", true, None::<&str>)?;
            let exit = MenuItem::with_id(app, "quit", "退出管理器", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &launch, &exit])?;
            TrayIconBuilder::with_id("main-tray")
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip("AGY Proxy Manager · v0.3.0 候选版")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "restore" => restore(app),
                    "start" => request_tray_start(app),
                    "quit" => request_tray_exit(app),
                    _ => (),
                })
                .on_tray_icon_event(|tray, event| {
                    if matches!(
                        event,
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        }
                    ) {
                        restore(tray.app_handle());
                    }
                })
                .build(app)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            ready,
            snapshot,
            refresh_local,
            refresh_all,
            run_maintenance,
            save_settings,
            upsert_preset,
            remove_preset,
            preview_import,
            apply_import,
            start_agy,
            clear_logs,
            set_dirty,
            to_tray,
            confirm_exit,
            pick_file
        ])
        .build(tauri::generate_context!())
        .expect("AGY Proxy Manager startup failed")
        .run(|app, event| {
            if let RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                let core = app.state::<AppCore>();
                let reopen = core.window_state.lock().unwrap().last_window_closed();
                if let Some(reopen) = reopen {
                    api.prevent_exit();
                    if reopen {
                        restore(app);
                    }
                }
            }
        });
}
