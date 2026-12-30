import { useEffect, useRef, useState, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import './style.css';

type TargetKey = { host: string; user: string | null; port: number | null };
type Device = {
  Name: string;
  Host: string;
  User: string | null;
  Port: number | null;
  RemoteProxyPort: number;
  Enabled: boolean;
};
type DeviceView = {
  key: TargetKey;
  address: string;
  name: string;
  remoteProxyPort: number;
  source: string;
  hasPreset: boolean;
  inSession: boolean;
  maintenanceBusy: boolean;
  state: string;
  displayState: string;
  summary: string;
  tone: 'healthy' | 'warning' | 'progress' | 'idle';
  detailsText: string;
};
type MaintenanceResult = {
  address: string;
  operation: string;
  success: boolean;
  summary: string;
  lines: string[];
};
type DiscoveredTarget = {
  key: TargetKey;
  address: string;
  source: string;
};
type Settings = {
  Mode: 'SMART' | 'LOCAL';
  ProxyPort: number;
  HealthMinutes: number;
  AppPath: string;
  Hosts: Device[];
};
type ProxyResolution = {
  source: 'manual' | 'aurora' | 'auroraDefault' | 'windowsStatic' | 'none';
  sourceLabel: string;
  port: number;
  tcpOk: boolean;
  httpOk: boolean;
  available: boolean;
  statusText: string;
  detail: string;
};
type LogEntry = { time: string; message: string };
type Snapshot = {
  settings: Settings;
  proxy: ProxyResolution;
  sshAvailable: boolean;
  appPathResolved: string;
  appInstalledVersion: string | null;
  appRunningExternal: boolean;
  sessionActive: boolean;
  sessionMode: string | null;
  sessionStatus: string;
  sessionLockedProxyPort: number | null;
  sessionClientVersion: string | null;
  proxyChangedWarning: string | null;
  latestAlert: string | null;
  configError: string | null;
  defaultBeta2Path: string | null;
  refreshingRemote: boolean;
  devices: DeviceView[];
  discoveredDevices: DiscoveredTarget[];
  logs: LogEntry[];
  latestLog: LogEntry | null;
  activeCleanupCount: number;
  sessionPreparing: boolean;
  sessionTearingDown: boolean;
  anyActiveTunnel: boolean;
  pendingLaunch: boolean;
  pendingExitConfirm: boolean;
};
type ImportConflict = { existing: Device; incoming: Device };
type ImportPreview = {
  sourceMode: string;
  modeCompatible: boolean;
  proxyPort: number;
  healthMinutes: number;
  appPath: string;
  added: Device[];
  duplicates: Device[];
  conflicts: ImportConflict[];
  ignoredEnabledCount: number;
  previewId: number;
};

type ModalState =
  | { kind: 'settings' }
  | { kind: 'device'; originalKey?: TargetKey; initial: Device }
  | { kind: 'remove'; device: DeviceView }
  | { kind: 'cleanupConfirm'; device: DeviceView }
  | { kind: 'maintenanceResult'; result: MaintenanceResult }
  | { kind: 'import'; initialPath: string }
  | { kind: 'details'; device: DeviceView }
  | { kind: 'exitConfirm' }
  | { kind: 'unsavedConfirm'; action: 'tray' | 'close'; returnTo: ModalState };

const formatKeyAddr = (k: TargetKey) =>
  `${k.user ? `${k.user}@` : ''}${k.host}${k.port ? `:${k.port}` : ''}`;

const formatDevAddr = (d: { Host: string; User: string | null; Port: number | null }) =>
  `${d.User ? `${d.User}@` : ''}${d.Host}${d.Port ? `:${d.Port}` : ''}`;

function Modal({
  title,
  onCancel,
  children,
  wide,
}: {
  title: string;
  onCancel: () => void;
  children: ReactNode;
  wide?: boolean;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    ref.current?.showModal();
  }, []);
  return (
    <dialog
      ref={ref}
      className={wide ? 'wide' : undefined}
      onCancel={(e) => {
        e.preventDefault();
        onCancel();
      }}
    >
      <h2>{title}</h2>
      {children}
    </dialog>
  );
}

function App() {
  const [info, setInfo] = useState<Snapshot>();
  const [modal, setModal] = useState<ModalState>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [modalError, setModalError] = useState('');
  const [dirty, setDirty] = useState(false);
  const [logsExpanded, setLogsExpanded] = useState(false);
  const [discoveredExpanded, setDiscoveredExpanded] = useState(false);
  const [importBannerDismissed, setImportBannerDismissed] = useState(false);
  const [moreKey, setMoreKey] = useState<string | null>(null);

  const [setPort, setSetPort] = useState('');
  const [setIntervalMin, setSetIntervalMin] = useState('5');
  const [setAppPath, setSetAppPath] = useState('');

  const [devName, setDevName] = useState('');
  const [devHost, setDevHost] = useState('');
  const [devUser, setDevUser] = useState('');
  const [devPort, setDevPort] = useState('');
  const [devRemotePort, setDevRemotePort] = useState('17890');

  const [impPath, setImpPath] = useState('');
  const [impPreview, setImpPreview] = useState<ImportPreview | null>(null);
  const [impSettings, setImpSettings] = useState(true);
  const [impMode, setImpMode] = useState<'' | 'SMART' | 'LOCAL'>('');

  const modalRef = useRef<ModalState | undefined>(undefined);
  const dirtyRef = useRef(false);
  const importReqRef = useRef(0);
  modalRef.current = modal;
  dirtyRef.current = dirty;

  useEffect(() => {
    void invoke('set_dirty', { dirty });
  }, [dirty]);

  const syncSnapshot = (next: Snapshot, consumePending = false) => {
    setInfo(next);
    if (consumePending && next.pendingExitConfirm) {
      setModal({ kind: 'exitConfirm' });
    }
    if (consumePending && next.pendingLaunch) {
      void handleStartAgy();
    }
  };

  async function loadSnapshot() {
    try {
      const next = await invoke<Snapshot>('snapshot');
      syncSnapshot(next);
    } catch (e) {
      setError(String(e));
    }
  }

  async function handleStartAgy() {
    setError('');
    setBusy(true);
    try {
      const next = await invoke<Snapshot>('start_agy');
      syncSnapshot(next);
    } catch (e) {
      setError(String(e));
      await loadSnapshot();
    } finally {
      setBusy(false);
    }
  }

  useEffect(() => {
    let active = true;
    const unlisteners: Array<() => void> = [];

    void (async () => {
      try {
        const fns = await Promise.all([
          listen('state-changed', () => {
            if (active) void loadSnapshot();
          }),
          listen('confirm-exit', () => {
            if (active) setModal({ kind: 'exitConfirm' });
          }),
          listen('confirm-unsaved-close', () => {
            if (!active) return;
            const current = modalRef.current;
            if (dirtyRef.current && current && current.kind !== 'unsavedConfirm') {
              setModal({ kind: 'unsavedConfirm', action: 'close', returnTo: current });
            } else {
              void invoke('confirm_exit');
            }
          }),
          listen('trigger-start', () => {
            if (active) void handleStartAgy();
          }),
        ]);
        if (!active) {
          fns.forEach((fn) => fn());
          return;
        }
        unlisteners.push(...fns);

        const snap = await invoke<Snapshot>('snapshot');
        if (!active) return;
        syncSnapshot(snap);
        requestAnimationFrame(() => {
          void invoke<Snapshot>('ready')
            .then((readySnap) => {
              if (active) syncSnapshot(readySnap, true);
            })
            .catch((e) => {
              if (active) setError(String(e));
            });
        });
      } catch (e) {
        if (active) setError(String(e));
      }
    })();

    return () => {
      active = false;
      unlisteners.forEach((fn) => fn());
    };
  }, []);

  const settings = info?.settings;
  const isSmart = settings?.Mode === 'SMART';
  const sessionLocked = Boolean(info?.sessionActive);
  const sessionPreparing = Boolean(info?.sessionPreparing);
  const sessionTearingDown = Boolean(info?.sessionTearingDown);
  const sessionBusy = sessionLocked || sessionPreparing || sessionTearingDown;
  const effectiveSessionMode = info?.sessionMode ?? settings?.Mode;
  const smartSessionBusy = sessionBusy && effectiveSessionMode === 'SMART';
  const activeCleanup = (info?.activeCleanupCount ?? 0) > 0;
  const anyActiveTunnel = Boolean(info?.anyActiveTunnel);
  const smartStartBlockedByCleanup = isSmart && activeCleanup;

  function openSettings() {
    if (!settings) return;
    setSetPort(settings.ProxyPort ? String(settings.ProxyPort) : '');
    setSetIntervalMin(String(settings.HealthMinutes));
    setSetAppPath(settings.AppPath);
    setModalError('');
    setDirty(false);
    setModal({ kind: 'settings' });
  }

  function openDeviceModal(opts?: { originalKey?: TargetKey; device: Device }) {
    const d = opts?.device ?? {
      Name: '',
      Host: '',
      User: null,
      Port: null,
      RemoteProxyPort: 17890,
      Enabled: false,
    };
    setDevName(d.Name);
    setDevHost(d.Host);
    setDevUser(d.User ?? '');
    setDevPort(d.Port ? String(d.Port) : '');
    setDevRemotePort(String(d.RemoteProxyPort));
    setModalError('');
    setDirty(false);
    setMoreKey(null);
    setModal({ kind: 'device', originalKey: opts?.originalKey, initial: d });
  }

  function editPresetFromView(view: DeviceView) {
    const preset = settings?.Hosts.find(
      (h) =>
        h.Host.toLowerCase() === view.key.host &&
        (h.User || null) === view.key.user &&
        (h.Port ?? null) === view.key.port,
    );
    if (preset) {
      openDeviceModal({ originalKey: view.key, device: preset });
    } else {
      openDeviceModal({
        device: {
          Name: view.name,
          Host: view.key.host,
          User: view.key.user,
          Port: view.key.port,
          RemoteProxyPort: view.remoteProxyPort,
          Enabled: false,
        },
      });
    }
  }

  function invalidateImportPreview(clearError = false) {
    importReqRef.current += 1;
    setImpPreview(null);
    setImpMode('');
    if (clearError) setModalError('');
  }

  function editImportPath(next: string) {
    setImpPath(next);
    invalidateImportPreview(true);
  }

  async function runPreview(path: string) {
    const reqId = ++importReqRef.current;
    setModalError('');
    setImpPreview(null);
    setImpMode('');
    if (!path.trim()) return;
    try {
      const preview = await invoke<ImportPreview>('preview_import', { path });
      if (reqId !== importReqRef.current) return;
      setImpPreview(preview);
      setImpMode(preview.modeCompatible ? (preview.sourceMode === 'LOCAL' ? 'LOCAL' : 'SMART') : '');
    } catch (e) {
      if (reqId !== importReqRef.current) return;
      setModalError(String(e));
    }
  }

  function openImportModal(initialPath?: string) {
    const path = initialPath ?? info?.defaultBeta2Path ?? '';
    invalidateImportPreview(true);
    setImpPath(path);
    setImpSettings(true);
    setModalError('');
    setDirty(false);
    setModal({ kind: 'import', initialPath: path });
    if (path) void runPreview(path);
  }

  async function handleModeChange(mode: 'SMART' | 'LOCAL') {
    if (!settings || sessionBusy || mode === settings.Mode) return;
    setError('');
    setBusy(true);
    try {
      const next = await invoke<Snapshot>('save_settings', {
        settings: { ...settings, Mode: mode },
      });
      syncSnapshot(next);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function handleSaveSettings() {
    if (!settings) return;
    const rawPort = setPort.trim();
    const portNum = rawPort === '' ? 0 : Number(rawPort);
    if (!Number.isInteger(portNum) || portNum < 0 || portNum > 65535) {
      setModalError('本机代理端口留空表示自动检测，或输入 1–65535 的整数。');
      return;
    }
    setBusy(true);
    setModalError('');
    try {
      const next = await invoke<Snapshot>('save_settings', {
        settings: {
          ...settings,
          ProxyPort: portNum,
          HealthMinutes: Number(setIntervalMin),
          AppPath: setAppPath.trim(),
        },
      });
      syncSnapshot(next);
      setDirty(false);
      setModal(undefined);
    } catch (e) {
      setModalError(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function handleSaveDevice() {
    if (modal?.kind !== 'device') return;
    const sshPortNum = devPort.trim() === '' ? null : Number(devPort.trim());
    if (sshPortNum !== null && (!Number.isInteger(sshPortNum) || sshPortNum < 1 || sshPortNum > 65535)) {
      setModalError('SSH 端口留空继承 OpenSSH 配置，或填写 1–65535。');
      return;
    }
    const remoteNum = Number(devRemotePort.trim());
    if (!Number.isInteger(remoteNum) || remoteNum < 1 || remoteNum > 65535) {
      setModalError('远端代理端口必须为 1–65535 的整数。');
      return;
    }
    setBusy(true);
    setModalError('');
    try {
      const next = await invoke<Snapshot>('upsert_preset', {
        originalKey: modal.originalKey ?? null,
        device: {
          Name: devName.trim(),
          Host: devHost.trim(),
          User: devUser.trim() || null,
          Port: sshPortNum,
          RemoteProxyPort: remoteNum,
          Enabled: false,
        },
      });
      syncSnapshot(next);
      setDirty(false);
      setModal(undefined);
    } catch (e) {
      setModalError(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function handleRemoveDevice(view: DeviceView) {
    setBusy(true);
    setModalError('');
    try {
      const next = await invoke<Snapshot>('remove_preset', { key: view.key });
      syncSnapshot(next);
      setModal(undefined);
    } catch (e) {
      setModalError(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function handleApplyImport() {
    if (!impPath.trim() || !impPreview || !impPreview.previewId) return;
    const doImportSettings = impSettings && !sessionBusy;
    if (doImportSettings && !impMode) {
      setModalError('旧版配置使用固定预连模式，请先显式选择新版启动模式（SMART 或 LOCAL）。');
      return;
    }
    setBusy(true);
    setModalError('');
    try {
      const [next] = await invoke<[Snapshot, unknown]>('apply_import', {
        path: impPath,
        previewId: impPreview.previewId,
        importSettings: doImportSettings,
        targetMode: doImportSettings ? impMode : null,
      });
      importReqRef.current += 1;
      syncSnapshot(next);
      setDirty(false);
      setImportBannerDismissed(true);
      setModal(undefined);
    } catch (e) {
      // Any change on disk or in current settings invalidates the preview; force re-preview.
      setImpPreview(null);
      setImpMode('');
      setModalError(`${String(e)} 请重新预览后再确认导入。`);
    } finally {
      setBusy(false);
    }
  }

  async function handleRefreshLocal() {
    setError('');
    setBusy(true);
    try {
      syncSnapshot(await invoke<Snapshot>('refresh_local'));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function handleRefreshAll() {
    setError('');
    setBusy(true);
    try {
      syncSnapshot(await invoke<Snapshot>('refresh_all'));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function handleMaintenance(target: TargetKey, op: 'diagnose' | 'testRemote' | 'cleanup') {
    setMoreKey(null);
    setError('');
    if (!isSmart) {
      setError('当前为「仅本机 (LOCAL)」模式，管理器不启动 SSH 代理链路，禁止直接触发远端维护操作；请先手动切换为 SMART。');
      return;
    }
    if (op !== 'diagnose') {
      if (op === 'cleanup' && (smartSessionBusy || anyActiveTunnel || activeCleanup)) {
        setError(
          'SMART 会话准备、运行或收尾期间（或存在活动隧道/清理任务时）禁止显式清理远端托管区块，请先结束会话并等待收尾完成；只读诊断不受影响。',
        );
        return;
      }
      if (op === 'testRemote' && (smartSessionBusy || anyActiveTunnel)) {
        setError(
          'SMART 会话正在准备、运行或收尾期间，或存在活动自管隧道（不同 SSH 别名可能指向同一远端），暂不能执行临时测试隧道；只读诊断不受影响。',
        );
        return;
      }
    }
    setBusy(true);
    try {
      const result = await invoke<MaintenanceResult>('run_maintenance', { target, op });
      await loadSnapshot();
      setModal({ kind: 'maintenanceResult', result });
    } catch (e) {
      setError(String(e));
      await loadSnapshot();
    } finally {
      setBusy(false);
    }
  }

  async function handleToTray() {
    if (dirty && modal && modal.kind !== 'unsavedConfirm') {
      setModal({ kind: 'unsavedConfirm', action: 'tray', returnTo: modal });
      return;
    }
    setError('');
    try {
      await invoke('to_tray');
    } catch (e) {
      setError(String(e));
    }
  }

  const proxyBadgeClass = info?.proxy.available ? 'ok' : info?.proxy.tcpOk ? 'warn' : 'bad';
  const agyStatusText = info?.sessionActive
    ? '本次会话运行中'
    : info?.appRunningExternal
      ? '外部实例运行中'
      : info?.appPathResolved
        ? '已安装 · 未运行'
        : '未找到安装';

  return (
    <>
      <header>
        <div className="brand">
          <img src="/agy.png" alt="" />
          <div>
            <h1>AGY Proxy Manager</h1>
            <small>Windows x64 个人精简版 · v0.3.0 候选版</small>
          </div>
        </div>
        <div className="actions">
          <button disabled={!info || busy} onClick={openSettings}>
            设置
          </button>
          <button disabled={busy} onClick={handleToTray}>
            收起到托盘
          </button>
        </div>
      </header>

      <main>
        {info?.configError && (
          <div className="banner danger-banner" role="alert">
            <div>
              <strong>配置文件异常，已保护原文件不覆盖</strong>
              <p>
                {info.configError}（位置：当前用户本地应用数据目录下的 AGY-Proxy-Manager-V3/settings.json）。请检查该文件或同目录 `.bak` 备份后再保存或启动。
              </p>
            </div>
          </div>
        )}

        {info?.proxyChangedWarning && (
          <div className="banner warn-banner" role="alert">
            <strong>本机代理变更提示：</strong>
            <span>{info.proxyChangedWarning}</span>
          </div>
        )}

        {info?.latestAlert && (
          <div className="banner warn-banner" role="alert">
            <strong>最近异常提示：</strong>
            <span>{info.latestAlert}</span>
          </div>
        )}

        {smartStartBlockedByCleanup && (
          <div className="banner warn-banner" role="alert">
            <strong>远端清理任务进行中：</strong>
            <span>
              清理完成前禁止启动 SMART 会话，避免与远端 ~/.bashrc 托管区块清理并发冲突；只读诊断不受影响。如需仅本机运行，可手动切换为 LOCAL。
            </span>
          </div>
        )}

        {isSmart && !info?.sshAvailable && (
          <div className="banner warn-banner" role="alert">
            <div>
              <strong>未检测到 Windows OpenSSH 客户端：</strong>
              <span>智能按需模式不可用（不会静默降级）。如需仅代理本机窗口，请手动切换为「仅本机」。</span>
            </div>
          </div>
        )}

        {info?.defaultBeta2Path && !importBannerDismissed && (settings?.Hosts.length ?? 0) === 0 && (
          <div className="banner info-banner">
            <div>
              <strong>检测到旧版配置：</strong>
              <span>发现 {info.defaultBeta2Path}，可预览并选择性导入到新版独立配置（不改动旧版）。</span>
            </div>
            <div className="banner-actions">
              <button onClick={() => openImportModal(info.defaultBeta2Path ?? undefined)}>预览导入</button>
              <button className="ghost" onClick={() => setImportBannerDismissed(true)}>
                跳过
              </button>
            </div>
          </div>
        )}

        {error && (
          <div className="banner danger-banner" role="alert">
            <span>{error}</span>
          </div>
        )}

        <section className="top-card">
          <div className="top-grid">
            <div className="stat-col">
              <small>本机代理</small>
              <strong>
                <i className={`dot ${proxyBadgeClass}`} />
                {info ? `${info.proxy.sourceLabel} · 127.0.0.1:${info.proxy.port}` : '检测中…'}
              </strong>
              <span className={`subtext ${proxyBadgeClass}`}>
                {info?.proxy.statusText ?? '正在检查'}
                {info?.proxy.detail ? ` — ${info.proxy.detail}` : ''}
              </span>
            </div>

            <div className="stat-col">
              <small>Antigravity &amp; OpenSSH</small>
              <strong>
                <i className={`dot ${info?.appPathResolved && !info.appRunningExternal ? 'ok' : 'warn'}`} />
                {agyStatusText}
              </strong>
              <span className="subtext">
                安装：{info?.appInstalledVersion ? `v${info.appInstalledVersion}` : '未知'}
                {info?.sessionClientVersion ? ` · 会话 v${info.sessionClientVersion}` : ''}
                {' · '}
                OpenSSH：{info?.sshAvailable ? '可用' : '缺失'}
                {info?.sessionLockedProxyPort ? ` · 锁定 ${info.sessionLockedProxyPort}` : ''}
              </span>
            </div>

            <div className="stat-col mode-col">
              <small>启动模式</small>
              <div className="mode-row">
                <select
                  aria-label="启动模式"
                  disabled={!info || busy || sessionBusy}
                  value={settings?.Mode ?? 'SMART'}
                  onChange={(e) => void handleModeChange(e.target.value as 'SMART' | 'LOCAL')}
                >
                  <option value="SMART">智能按需</option>
                  <option value="LOCAL">仅本机</option>
                </select>
                <button
                  className="primary launch-btn"
                  disabled={
                    !info ||
                    busy ||
                    sessionBusy ||
                    smartStartBlockedByCleanup ||
                    Boolean(info.configError) ||
                    (isSmart && !info.sshAvailable)
                  }
                  onClick={() => void handleStartAgy()}
                >
                  {info?.sessionStatus === '正在准备…'
                    ? '正在准备…'
                    : sessionLocked
                      ? '本次会话运行中'
                      : '启动 AGY'}
                </button>
              </div>
              <div className="mode-foot">
                <span className="subtext">
                  {sessionBusy
                    ? '运行中锁定当前模式'
                    : smartStartBlockedByCleanup
                      ? '清理任务完成前不可启动 SMART'
                      : '启动成功后保留本窗口'}
                </span>
                <button className="link" disabled={!info || busy} onClick={() => void handleRefreshLocal()}>
                  刷新本机
                </button>
              </div>
            </div>
          </div>
        </section>

        <section className="devices-card">
          <div className="section-head">
            <div className="title-group">
              <h2>SSH 设备</h2>
              <span className="count-pill">{info?.devices.length ?? 0} 项</span>
            </div>
            {isSmart && (
              <div className="section-actions">
                <button disabled={!info || busy || info.refreshingRemote} onClick={() => void handleRefreshAll()}>
                  {info?.refreshingRemote ? '检查中…' : '刷新状态'}
                </button>
                <button className="primary" disabled={!info || busy} onClick={() => openDeviceModal()}>
                  ＋ 添加设备
                </button>
              </div>
            )}
          </div>

          {!isSmart ? (
            <div className="local-notice">
              <strong>管理器不为 SSH 准备代理</strong>
              <p>
                当前为「仅本机 (LOCAL)」模式：仅给本次启动的 Antigravity 设置本地 HTTP 代理与回环绕过规则，不注入管理器 SSH 入口、不预连、不修改远端配置（不禁止 AGY 自身使用系统 SSH）。
              </p>
            </div>
          ) : (
            <>
              {info?.devices.length ? (
                <table>
                  <thead>
                    <tr>
                      <th>设备 / SSH 目标</th>
                      <th>来源</th>
                      <th>远端代理端口</th>
                      <th>状态</th>
                      <th>操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    {info.devices.map((d) => {
                      const menuOpen = moreKey === d.address;
                      return (
                        <tr key={d.address}>
                          <td>
                            <div className="dev-title">{d.name ? `${d.name} · ${d.address}` : d.address}</div>
                            {d.name && <div className="dev-sub">{d.address}</div>}
                          </td>
                          <td>
                            <span className={`source-tag ${d.inSession ? 'session' : ''}`}>
                              {d.source}
                            </span>
                          </td>
                          <td className="mono">{d.remoteProxyPort}</td>
                          <td>
                            <span className={`status-pill ${d.tone}`}>{d.displayState}</span>
                          </td>
                          <td className="op-cell">
                            <button className="link" onClick={() => setModal({ kind: 'details', device: d })}>
                              详情
                            </button>
                            <div className="more-wrap">
                              <button
                                className="link"
                                aria-label="更多操作"
                                onClick={() => setMoreKey(menuOpen ? null : d.address)}
                              >
                                ⋯
                              </button>
                              {menuOpen && (
                                <div className="menu-pop" onMouseLeave={() => setMoreKey(null)}>
                                  <button onClick={() => editPresetFromView(d)}>
                                    {d.hasPreset ? '编辑预设' : '另存为预设'}
                                  </button>
                                  <button
                                    disabled={busy || d.maintenanceBusy}
                                    title="只读诊断不连接授权流程、不修改远端，也不受 SMART 会话或清理任务限制"
                                    onClick={() => void handleMaintenance(d.key, 'diagnose')}
                                  >
                                    {d.maintenanceBusy ? '正在维护…' : '只读诊断'}
                                  </button>
                                  <button
                                    disabled={
                                      busy || d.maintenanceBusy || anyActiveTunnel || smartSessionBusy
                                    }
                                    title={
                                      smartSessionBusy
                                        ? 'SMART 会话准备、运行或收尾期间暂不可用（避免并发冲突）'
                                        : anyActiveTunnel
                                          ? '存在活动自管隧道（含指向同一远端的不同 SSH 别名）时不可用'
                                          : '临时建立并立即释放隧道，不写远端配置'
                                    }
                                    onClick={() => void handleMaintenance(d.key, 'testRemote')}
                                  >
                                    {anyActiveTunnel ? '临时测试隧道（隧道运行中）' : '临时测试隧道'}
                                  </button>
                                  <button
                                    disabled={
                                      busy ||
                                      d.maintenanceBusy ||
                                      anyActiveTunnel ||
                                      smartSessionBusy ||
                                      activeCleanup
                                    }
                                    title={
                                      smartSessionBusy || activeCleanup
                                        ? 'SMART 会话准备、运行或收尾期间（或有清理任务时）禁用显式清理'
                                        : anyActiveTunnel
                                          ? '存在活动自管隧道（含同一远端的其他别名）时禁用清理'
                                          : '仅清理 ~/.bashrc 中精确匹配的 AGY 托管区块'
                                    }
                                    onClick={() => {
                                      setMoreKey(null);
                                      setModalError('');
                                      setModal({ kind: 'cleanupConfirm', device: d });
                                    }}
                                  >
                                    {smartSessionBusy || activeCleanup
                                      ? '清理远端区块（SMART 会话/清理进行中）'
                                      : anyActiveTunnel
                                        ? '清理远端区块（隧道运行中）'
                                        : '清理远端托管区块…'}
                                  </button>
                                  {d.hasPreset && (
                                    <button
                                      className="danger-text"
                                      onClick={() => {
                                        setMoreKey(null);
                                        setModalError('');
                                        setModal({ kind: 'remove', device: d });
                                      }}
                                    >
                                      移除本地预设
                                    </button>
                                  )}
                                </div>
                              )}
                            </div>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              ) : (
                <div className="empty-box">
                  <strong>尚未请求设备，也没有手动预设</strong>
                  <p>空列表也能直接启动。请在 Antigravity 内发起 SSH，首次连接时弹窗确认授权。</p>
                </div>
              )}

              <div className="collapse-group">
                <button
                  className="collapse-toggle"
                  onClick={() => setDiscoveredExpanded((v) => !v)}
                >
                  {discoveredExpanded ? '▾' : '▸'} 发现的设备（AGY 历史和 SSH 别名 · {info?.discoveredDevices.length ?? 0}）
                </button>
                {discoveredExpanded && (
                  <div className="discovered-list">
                    {info?.discoveredDevices.length ? (
                      info.discoveredDevices.map((item) => (
                        <div key={item.address} className="discovered-row">
                          <div>
                            <strong>{item.address}</strong>
                            <span className="source-tag">{item.source}</span>
                          </div>
                          <button
                            className="link"
                            onClick={() =>
                              openDeviceModal({
                                device: {
                                  Name: '',
                                  Host: item.key.host,
                                  User: item.key.user,
                                  Port: item.key.port,
                                  RemoteProxyPort: 17890,
                                  Enabled: false,
                                },
                              })
                            }
                          >
                            另存为预设
                          </button>
                        </div>
                      ))
                    ) : (
                      <p className="collapse-hint">未发现额外的 AGY 历史主机或 SSH 别名（或已在主列表显示）。</p>
                    )}
                  </div>
                )}
                <p className="footnote">未请求的设备不会自动连接。请在 AGY 内发起 SSH。</p>
              </div>
            </>
          )}
        </section>

        <section className="logs-card">
          <div className="logs-head">
            <button className="collapse-toggle" onClick={() => setLogsExpanded((v) => !v)}>
              {logsExpanded ? '▾' : '▸'} 运行日志
            </button>
            <span className="latest-log">
              {info?.latestLog ? `${info.latestLog.time}  ${info.latestLog.message}` : '暂无事件'}
            </span>
            <button
              className="link"
              disabled={!info?.logs.length}
              onClick={() => void invoke<Snapshot>('clear_logs').then(syncSnapshot)}
            >
              清空
            </button>
          </div>
          {logsExpanded && (
            <div className="log-panel">
              {info?.logs.length ? (
                info.logs.map((entry, idx) => (
                  <div key={`${entry.time}-${idx}`} className="log-line">
                    <span className="log-time">{entry.time}</span>
                    <span>{entry.message}</span>
                  </div>
                ))
              ) : (
                <div className="log-empty">暂无运行日志。</div>
              )}
            </div>
          )}
        </section>
      </main>

      {modal?.kind === 'settings' && (
        <Modal
          title="设置"
          onCancel={() => {
            setDirty(false);
            setModal(undefined);
          }}
        >
          <div className="form-body">
            <label>
              本机代理端口（留空自动检测 Aurora / Windows 静态代理）
              <input
                type="number"
                min={1}
                max={65535}
                value={setPort}
                placeholder="自动检测（Aurora 混合端口或 29290 / 系统静态代理）"
                onChange={(e) => {
                  setSetPort(e.target.value);
                  setDirty(true);
                }}
              />
            </label>
            <small className="field-hint">
              手动指定时仅探测 127.0.0.1 的该端口，失败不会私自回退。
            </small>

            <label>
              Antigravity.exe 路径（留空自动检测）
              <div className="input-with-btn">
                <input
                  value={setAppPath}
                  placeholder="留空自动检测默认安装位置"
                  onChange={(e) => {
                    setSetAppPath(e.target.value);
                    setDirty(true);
                  }}
                />
                <button
                  type="button"
                  onClick={() =>
                    void invoke<string | null>('pick_file', { kind: 'agy' }).then((p) => {
                      if (p) {
                        setSetAppPath(p);
                        setDirty(true);
                      }
                    })
                  }
                >
                  浏览
                </button>
              </div>
            </label>

            <label>
              健康检查间隔
              <select
                value={setIntervalMin}
                onChange={(e) => {
                  setSetIntervalMin(e.target.value);
                  setDirty(true);
                }}
              >
                <option value="5">5 分钟（推荐）</option>
                <option value="1">1 分钟</option>
              </select>
            </label>

            <div className="import-entry">
              <span>从旧版 Beta 2 导入设置与设备预设（只读旧配置，不影响回退）</span>
              <button type="button" onClick={() => openImportModal()}>
                导入 Beta 2…
              </button>
            </div>

            {sessionBusy && (
              <p className="field-hint warn-text">
                当前会话正在准备或运行中，已授权的端口与错误/状态显示保持会话启动时的固定设置；此处的改动将于下次启动 AGY 时生效。
              </p>
            )}
            {modalError && <p role="alert">{modalError}</p>}
          </div>
          <footer>
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setDirty(false);
                setModal(undefined);
              }}
            >
              取消
            </button>
            <button
              type="button"
              className="primary"
              disabled={busy}
              onClick={() => void handleSaveSettings()}
            >
              保存
            </button>
          </footer>
        </Modal>
      )}

      {modal?.kind === 'device' && (
        <Modal
          title={modal.originalKey ? '编辑设备预设' : '添加设备预设'}
          onCancel={() => {
            setDirty(false);
            setModal(undefined);
          }}
        >
          <div className="form-body">
            <label>
              设备名称（可选）
              <input
                maxLength={60}
                value={devName}
                placeholder="例如：开发机"
                onChange={(e) => {
                  setDevName(e.target.value);
                  setDirty(true);
                }}
              />
            </label>
            <label>
              主机地址或 SSH 别名
              <input
                autoFocus
                value={devHost}
                placeholder="例如：dev 或 10.0.0.8"
                onChange={(e) => {
                  setDevHost(e.target.value);
                  setDirty(true);
                }}
              />
            </label>
            <div className="pair">
              <label>
                SSH 用户（可选）
                <input
                  value={devUser}
                  placeholder="留空继承 OpenSSH"
                  onChange={(e) => {
                    setDevUser(e.target.value);
                    setDirty(true);
                  }}
                />
              </label>
              <label>
                SSH 端口（可选）
                <input
                  type="number"
                  min={1}
                  max={65535}
                  value={devPort}
                  placeholder="留空继承 OpenSSH"
                  onChange={(e) => {
                    setDevPort(e.target.value);
                    setDirty(true);
                  }}
                />
              </label>
            </div>
            <label>
              远端代理端口
              <input
                type="number"
                min={1}
                max={65535}
                value={devRemotePort}
                onChange={(e) => {
                  setDevRemotePort(e.target.value);
                  setDirty(true);
                }}
              />
            </label>
            <small className="field-hint">
              预设仅用于保存目标的远端代理端口与备注名称，不会自动预连。按 Host / User / Port 区分不同身份。
            </small>
            {sessionBusy && (
              <small className="field-hint warn-text">
                当前会话已固定的远端端口与状态不会因编辑预设而改变；改动将于下次启动 AGY 时生效。
              </small>
            )}
            {modalError && <p role="alert">{modalError}</p>}
          </div>
          <footer>
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                setDirty(false);
                setModal(undefined);
              }}
            >
              取消
            </button>
            <button
              type="button"
              className="primary"
              disabled={busy}
              onClick={() => void handleSaveDevice()}
            >
              保存
            </button>
          </footer>
        </Modal>
      )}

      {modal?.kind === 'remove' && (
        <Modal title="移除本地预设" onCancel={() => setModal(undefined)}>
          <p>
            确认从本机预设列表移除 <strong>{formatKeyAddr(modal.device.key)}</strong>？不会修改远端服务器或 SSH 配置文件。
          </p>
          {modalError && <p role="alert">{modalError}</p>}
          <footer>
            <button type="button" disabled={busy} onClick={() => setModal(undefined)}>
              取消
            </button>
            <button
              type="button"
              className="danger"
              disabled={busy}
              onClick={() => void handleRemoveDevice(modal.device)}
            >
              确认移除
            </button>
          </footer>
        </Modal>
      )}

      {modal?.kind === 'details' && (
        <Modal title="SSH 设备详情" wide onCancel={() => setModal(undefined)}>
          <pre className="details-pre">{modal.device.detailsText}</pre>
          <footer>
            <button type="button" className="primary" onClick={() => setModal(undefined)}>
              关闭
            </button>
          </footer>
        </Modal>
      )}

      {modal?.kind === 'cleanupConfirm' && (
        <Modal title="清理远端托管区块" onCancel={() => setModal(undefined)}>
          <p>
            确认连接 <strong>{modal.device.address}</strong> 并从其 <code>~/.bashrc</code> 删除管理器写入的{' '}
            <code># &gt;&gt;&gt; AGY AURORA PROXY V2</code> 托管区块（端口 {modal.device.remoteProxyPort}）？
          </p>
          <p className="field-hint">
            仅处理精确匹配的托管区块，保留备份（~/.bashrc.agy-aurora.*）和其他用户配置；如存在冲突或版本不匹配将自动中止而不改写。
          </p>
          <p className="field-hint warn-text">
            保守限制：SMART 会话准备、运行或收尾期间，或存在活动自管隧道（不同 SSH 别名可能指向同一远端）、清理任务进行中，均禁止执行清理；只读诊断不受影响。
          </p>
          <footer>
            <button type="button" autoFocus onClick={() => setModal(undefined)}>
              取消
            </button>
            <button
              type="button"
              className="danger"
              disabled={busy || smartSessionBusy || anyActiveTunnel || activeCleanup}
              onClick={() => {
                const target = modal.device.key;
                setModal(undefined);
                void handleMaintenance(target, 'cleanup');
              }}
            >
              确认清理远端区块
            </button>
          </footer>
        </Modal>
      )}

      {modal?.kind === 'maintenanceResult' && (
        <Modal
          title={`${modal.result.operation} · ${modal.result.address}`}
          wide
          onCancel={() => setModal(undefined)}
        >
          <div className={`banner ${modal.result.success ? 'info-banner' : 'warn-banner'}`}>
            <span>{modal.result.summary}</span>
          </div>
          <pre className="details-pre">
            {modal.result.lines.length ? modal.result.lines.join('\n') : '无输出日志。'}
          </pre>
          <footer>
            <button type="button" className="primary" onClick={() => setModal(undefined)}>
              关闭
            </button>
          </footer>
        </Modal>
      )}

      {modal?.kind === 'import' && (
        <Modal
          title="从 Beta 2 导入配置"
          wide
          onCancel={() => {
            importReqRef.current += 1;
            setDirty(false);
            setModal(undefined);
          }}
        >
          <div className="form-body">
            <label>
              旧版配置文件路径（只读，不修改原文件）
              <div className="input-with-btn">
                <input
                  value={impPath}
                  placeholder="选择 Beta 2 settings.json"
                  onChange={(e) => editImportPath(e.target.value)}
                />
                <button
                  type="button"
                  onClick={() =>
                    void invoke<string | null>('pick_file', { kind: 'beta2' })
                      .then((p) => {
                        if (p) {
                          editImportPath(p);
                          void runPreview(p);
                        }
                      })
                      .catch((e) => setModalError(String(e)))
                  }
                >
                  浏览
                </button>
                <button
                  type="button"
                  disabled={busy || !impPath.trim()}
                  onClick={() => void runPreview(impPath)}
                >
                  预览
                </button>
              </div>
            </label>
            <small className="field-hint">
              修改路径会立即使当前预览失效；预览后如文件内容或当前配置发生变化，确认时将拒绝并要求重新预览。取消不会写入任何配置。
            </small>

            {impPreview && (
              <div className="preview-box">
                <div>
                  旧版模式：<strong>{impPreview.sourceMode}</strong>
                  {!impPreview.modeCompatible && '（新版不含固定预连，导入全局设置需显式选择新模式）'}
                </div>
                <div>
                  设备扫描：新增 <strong>{impPreview.added.length}</strong> 台 · 重复跳过{' '}
                  <strong>{impPreview.duplicates.length}</strong> 台 · 冲突保留现有{' '}
                  <strong>{impPreview.conflicts.length}</strong> 台
                </div>
                {impPreview.added.length > 0 && (
                  <div className="field-hint">
                    待新增：
                    {impPreview.added
                      .map((d) => formatDevAddr(d))
                      .join('、')}
                  </div>
                )}
                {impPreview.duplicates.length > 0 && (
                  <div className="field-hint">
                    重复跳过：
                    {impPreview.duplicates
                      .map((d) => formatDevAddr(d))
                      .join('、')}
                  </div>
                )}
                <div>
                  <strong>待导入重要全局设置：</strong>
                  <div>
                    启动模式：{impPreview.sourceMode}
                    {impPreview.modeCompatible ? '' : '（不兼容，需显式选择 SMART 或 LOCAL）'}
                    {impSettings && !sessionBusy ? ` → ${impMode || '未选择'}` : '（本次不导入）'}
                  </div>
                  <div>
                    本机代理端口：
                    {impPreview.proxyPort === 0
                      ? '自动检测（0）'
                      : `127.0.0.1:${impPreview.proxyPort}`}
                    {' · '}健康检查间隔：{impPreview.healthMinutes} 分钟
                  </div>
                  <div>
                    AGY 路径：{impPreview.appPath || '留空自动检测'}
                  </div>
                </div>
                {impPreview.ignoredEnabledCount > 0 && (
                  <small className="field-hint">
                    其中 {impPreview.ignoredEnabledCount} 台旧设备含固定预连标记（Enabled=true），导入后均不触发自动预连。
                  </small>
                )}
                {impPreview.conflicts.length > 0 && (
                  <div className="conflict-list">
                    <strong>冲突项（不覆盖现有预设）：</strong>
                    {impPreview.conflicts.map((c) => (
                      <div key={formatDevAddr(c.existing)}>
                        {formatDevAddr(c.existing)}：保留端口 {c.existing.RemoteProxyPort}，跳过旧版 {c.incoming.RemoteProxyPort}
                      </div>
                    ))}
                  </div>
                )}

                <label className="check">
                  <input
                    type="checkbox"
                    disabled={sessionBusy}
                    checked={impSettings && !sessionBusy}
                    onChange={(e) => setImpSettings(e.target.checked)}
                  />
                  同时导入代理端口、检查间隔、AGY 路径与启动模式
                </label>
                {sessionBusy && (
                  <small className="field-hint warn-text">
                    当前会话正在准备或运行中，不能导入全局设置；仅可导入设备预设（冲突项仍保留现有）。
                  </small>
                )}

                {impSettings && !sessionBusy && (
                  <label>
                    导入后启动模式
                    <select
                      value={impMode}
                      onChange={(e) => setImpMode(e.target.value as '' | 'SMART' | 'LOCAL')}
                    >
                      {!impPreview.modeCompatible && <option value="">请选择新版启动模式…</option>}
                      <option value="SMART">智能按需（SMART）</option>
                      <option value="LOCAL">仅本机（LOCAL）</option>
                    </select>
                  </label>
                )}
                {impSettings && !sessionBusy && !impMode && (
                  <small className="field-hint">
                    旧版模式为 {impPreview.sourceMode}，需显式选择新版启动模式后才可导入全局设置（或取消勾选上方选项，仅导入设备预设）。
                  </small>
                )}
              </div>
            )}
            {modalError && <p role="alert">{modalError}</p>}
          </div>
          <footer>
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                importReqRef.current += 1;
                setDirty(false);
                setModal(undefined);
              }}
            >
              取消
            </button>
            <button
              type="button"
              className="primary"
              disabled={
                busy ||
                !impPreview ||
                !impPreview.previewId ||
                (impSettings && !sessionBusy && !impMode)
              }
              onClick={() => void handleApplyImport()}
            >
              确认导入
            </button>
          </footer>
        </Modal>
      )}

      {modal?.kind === 'exitConfirm' && (
        <Modal title="确认退出管理器？" onCancel={() => setModal(undefined)}>
          <p>
            当前存在活动会话或后台任务。确认退出将停止管理器自有 Worker 与隧道（不会强制关闭正在运行的 Antigravity，也不会自动清理远端文件）。
          </p>
          <footer>
            <button type="button" autoFocus onClick={() => setModal(undefined)}>
              取消
            </button>
            <button
              type="button"
              onClick={() => {
                setModal(undefined);
                void invoke('to_tray');
              }}
            >
              改为收起到托盘
            </button>
            <button
              type="button"
              className="danger"
              onClick={() => void invoke('confirm_exit')}
            >
              确认退出
            </button>
          </footer>
        </Modal>
      )}

      {modal?.kind === 'unsavedConfirm' && (
        <Modal title="有未保存的编辑" onCancel={() => setModal(modal.returnTo)}>
          <p>
            {modal.action === 'tray'
              ? '收起到托盘会关闭当前窗口并放弃弹窗中尚未保存的更改，是否继续？'
              : '关闭窗口将放弃弹窗中尚未保存的更改并退出管理器，是否继续？'}
          </p>
          <footer>
            <button type="button" autoFocus onClick={() => setModal(modal.returnTo)}>
              返回编辑
            </button>
            <button
              type="button"
              className={modal.action === 'close' ? 'danger' : 'primary'}
              onClick={() => {
                const act = modal.action;
                setDirty(false);
                setModal(undefined);
                void invoke(act === 'tray' ? 'to_tray' : 'confirm_exit');
              }}
            >
              {modal.action === 'tray' ? '放弃并收起' : '放弃并退出'}
            </button>
          </footer>
        </Modal>
      )}
    </>
  );
}

createRoot(document.getElementById('root')!).render(<App />);
