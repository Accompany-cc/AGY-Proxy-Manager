using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Threading;
using Microsoft.Win32;
using Forms = System.Windows.Forms;

namespace AgyProxyManager;

public partial class MainWindow : Window
{
    private readonly ConfigStore store = new(Path.Combine(ConfigStore.Home, "beta-0.2"));
    private readonly Dictionary<SshTarget, string> discovered = [];
    private readonly Dictionary<SshTarget, string> smartStates = [];
    private SmartSession? smartSession;
    private string? installedVersion;
    private readonly Dictionary<SshTarget, ServerStatus> serverReports = [];
    private readonly HashSet<string> notifiedWarnings = new(StringComparer.Ordinal);
    private bool Smart => settings.Mode == "SMART";
    private bool refreshAllRunning;
    private readonly Forms.NotifyIcon tray = new() { Text = "AGY Proxy Manager" };
    private readonly System.Drawing.Icon trayIcon;
    private readonly DispatcherTimer timer = new() { Interval = TimeSpan.FromSeconds(5) };
    private readonly Dictionary<string, string> states = new(StringComparer.OrdinalIgnoreCase);
    private Settings settings = new() { Hosts = [] };
    private Operation? active;
    private bool updating, refreshing, launched;
    private bool Busy => active != null;

    public MainWindow()
    {
        InitializeComponent();
        using var iconStream = Application.GetResourceStream(new Uri("pack://application:,,,/AgyProxy.ico")).Stream;
        trayIcon = new System.Drawing.Icon(iconStream, Forms.SystemInformation.SmallIconSize);
        tray.Icon = trayIcon;
        Loaded += Initialize;
        timer.Tick += async (_, _) =>
        {
            await Refresh();
            smartSession?.CheckLocalProcesses();
        };
        Closing += OnClosing;
        Closed += (_, _) =>
        {
            timer.Stop();
            tray.Visible = false;
            tray.ContextMenuStrip?.Dispose();
            tray.Dispose();
            trayIcon.Dispose();
        };
    }

    private async void Initialize(object sender, RoutedEventArgs e)
    {
        try
        {
            if (File.Exists(store.FilePath)) settings = store.Load();
            else
            {
                var stable = new ConfigStore(ConfigStore.Home);
                if (File.Exists(stable.FilePath)) settings = stable.Load();
                else if (ConfigStore.FindManual() is string path) settings = settings with { Hosts = ConfigStore.Import(path) };
                settings = settings with { Mode = "SMART" };
                store.Save(settings);
                Log($"测试版独立配置已创建，原有 {settings.Hosts.Length} 台固定设备保留在固定模式。");
            }
        }
        catch (Exception ex)
        {
            if (File.Exists(store.FilePath))
            {
                MessageBox.Show(this, $"无法读取配置，未覆盖原文件。请检查 {store.FilePath} 或 .bak 备份。\n{ex.Message}", Title);
                Close();
                return;
            }
            settings = new Settings { Hosts = [] };
            Log("未能导入旧配置，请手动导入：" + ex.Message);
        }
        tray.DoubleClick += (_, _) => Restore();
        tray.ContextMenuStrip = new Forms.ContextMenuStrip();
        tray.ContextMenuStrip.Items.Add("打开管理器", null, (_, _) => Restore());
        tray.ContextMenuStrip.Items.Add("启动 Antigravity", null, (_, _) => { Restore(); Start(this, new RoutedEventArgs()); });
        tray.ContextMenuStrip.Items.Add("退出管理器", null, (_, _) => { Restore(); Close(); });
        tray.Visible = true;
        await RefreshAllAsync(false);
        Log("配置文件：" + store.FilePath);
        if (Launcher.AppIsRunning()) Log("检测到已有 Antigravity。可先管理设备或诊断；切换启动器前请保存并完全退出 AGY。");
        timer.Start();
        await Refresh();
    }

    private async void RefreshHosts(object sender, RoutedEventArgs e) => await RefreshAllAsync(true);
    private async void RefreshClick(object sender, RoutedEventArgs e) => await Refresh();

    private async Task RefreshAllAsync(bool manual)
    {
        if (refreshAllRunning) return;
        refreshAllRunning = true;
        if (manual)
        {
            ReloadHosts.IsEnabled = false;
            ReloadHosts.Content = "检测中…";
        }
        try
        {
            discovered.Clear();
            foreach (var pair in Discovery.Read(Log)) discovered.TryAdd(pair.Key, pair.Value);
            var version = Launcher.DesktopVersion(settings.AppPath);
            if (manual && installedVersion != version)
                Log($"AGY 安装版本：{version ?? "未知"}（运行中的会话不会自动更新）。");
            Render();
            await Refresh();
            if (!manual) return;
            var session = smartSession;
            if (session == null)
            {
                Log("已刷新本机与主机列表；当前没有智能会话，未访问 SSH 设备。");
                return;
            }
            var results = await session.RefreshAsync();
            if (session != smartSession) { Log("[刷新] 会话已结束，已取消远端刷新。"); return; }
            if (results.Length == 0) Log("[刷新] 本次会话尚无已授权设备。");
            foreach (var result in results) Log($"[刷新] {result.Target.ToDevice().Address}：{result.Message}");
        }
        catch (Exception ex) { Log("状态刷新失败：" + ex.Message); }
        finally
        {
            refreshAllRunning = false;
            if (manual)
            {
                ReloadHosts.Content = "刷新状态";
                ReloadHosts.IsEnabled = true;
            }
        }
    }

    private void ShowDetails(object sender, RoutedEventArgs e)
    {
        var device = Selected(sender);
        var target = new SshTarget(device.Host, device.User, device.Port);
        var report = serverReports.GetValueOrDefault(target);
        if (report != null) report = report with { InstalledClient = Launcher.DesktopVersion(settings.AppPath) };
        MessageBox.Show(this, report?.Details(device) ?? $"{device.Address}\n尚未连接。请从 AGY 发起连接，刷新不会主动访问历史设备。", "SSH 设备详情");
    }

    private bool Authorize(Device device)
    {
        if (!Dispatcher.CheckAccess())
        {
            if (Dispatcher.HasShutdownStarted || Dispatcher.HasShutdownFinished) return false;
            return Dispatcher.Invoke(() => Authorize(device));
        }
        Restore();
        return Confirm($"AGY 正在连接 {device.Address}。\n\n是否在本次会话中为该目标建立代理？\n远端 127.0.0.1:{device.RemoteProxyPort} → 本机 127.0.0.1:{Launcher.GetPort(settings.ProxyPort)}\n\n首次连接将准备本地代理隧道与登录环境，必要时使用现有 OpenSSH 密钥并备份、更新远端 ~/.bashrc 的 AGY 区块。\n\n远端 AGY Server 的下载和升级由 AGY 自己完成；管理器不自动下载、替换或停止 Server。\n\n选择否将取消本次 SSH 连接。");
    }

    private void SmartLog(string message)
    {
        if (Dispatcher.HasShutdownStarted || Dispatcher.HasShutdownFinished) return;
        Dispatcher.BeginInvoke(() => Log(message));
    }

    private void SmartStatus(SshTarget target, ServerStatus report)
    {
        if (!Dispatcher.CheckAccess())
        {
            if (!Dispatcher.HasShutdownStarted && !Dispatcher.HasShutdownFinished)
                Dispatcher.BeginInvoke(() => SmartStatus(target, report));
            return;
        }
        smartStates[target] = report.State;
        serverReports[target] = report;
        if (ServerStatus.IsWarning(report.State) || report.ProxyMismatch)
        {
            if (notifiedWarnings.Add(target.ToDevice().Address + "|" + report.DisplayState))
            {
                var device = GetSmartDevice(target);
                var title = report.ProxyMismatch ? "远端服务代理未匹配" : report.State switch
                {
                    "需重连 AGY" => "旧服务未继承代理",
                    "等待更新" or "等待重启" => "远端 AGY Server 需要升级",
                    "客户端较旧" => "本机 AGY 需要更新",
                    "已断开" => "SSH 代理隧道已断开",
                    "未授权" => "已取消 SSH 连接",
                    "连接超时" => "SSH 准备已超时",
                    "隧道重连中" => "SSH 隧道正在恢复",
                    _ => "SSH 代理检查异常"
                };
                tray.ShowBalloonTip(5000, title, $"{device.Address}：{report.Reason}", Forms.ToolTipIcon.Warning);
            }
        }
        else notifiedWarnings.RemoveWhere(key => key.StartsWith(target.ToDevice().Address + "|", StringComparison.Ordinal));
        Render();
    }

    private Device GetSmartDevice(SshTarget target)
    {
        var preset = settings.Hosts.FirstOrDefault(d => d.Host.Equals(target.Host, StringComparison.OrdinalIgnoreCase));
        return target.ToDevice(preset?.RemoteProxyPort ?? 17890);
    }

    private async Task<int> RunSmart()
    {
        smartStates.Clear();
        serverReports.Clear();
        notifiedWarnings.Clear();
        var session = new SmartSession(settings, Authorize, SmartStatus, SmartLog, allowRemoteEdits: true);
        smartSession = session;
        try
        {
            await session.StartAsync();
            Log("[智能] 仅监听本次 AGY 发起的 SSH 请求。请在 AGY 里选择主机，首次连接请留意授权窗口。");
            return await Launcher.RunAsync(settings with { Mode = "LOCAL" }, Operation.Launch, OnOutput, session.PipeName);
        }
        finally
        {
            if (ReferenceEquals(smartSession, session)) smartSession = null;
            await session.DisposeAsync();
        }
    }

    private void Render()
    {
        updating = true;
        ModeBox.SelectedValue = settings.Mode;
        updating = false;
        ModeBox.IsEnabled = OptionsButton.IsEnabled = DeviceTools.IsEnabled = !Busy;
        LaunchButton.IsEnabled = !Busy;
        LaunchButton.Content = active switch { Operation.Launch => launched ? "代理运行中" : "正在准备…", null => "启动 Antigravity", _ => "检查中…" };
        ReloadHosts.Visibility = Smart ? Visibility.Visible : Visibility.Collapsed;
        DeviceTools.Visibility = Smart ? Visibility.Collapsed : Visibility.Visible;
        EnabledHeader.Text = Smart ? "来源" : "启用";
        ActionsHeader.Text = Smart ? "连接策略" : "设备操作";
        EmptyHint.Text = Smart ? "请在 Antigravity 中连接 SSH 主机，不需要在这里添加。" : "还没有设备。请添加 SSH 主机或导入配置。";
        if (Smart)
        {
            var rows = smartStates.Keys.Concat(discovered.Keys).Distinct().Select(target =>
            {
                var device = GetSmartDevice(target);
                var report = serverReports.GetValueOrDefault(target);
                string state = report?.DisplayState ?? "等待连接";
                string color = report?.ProxyMismatch == true ? "#B34B12" : ServerStatus.IsHealthy(state) ? "#007468" :
                    ServerStatus.IsWarning(state) ? "#B34B12" : ServerStatus.IsProgress(state) ? "#2564A8" : "#536D85";
                return new DeviceRow(device, state, color, false, smartStates.ContainsKey(target) ? "AGY" : discovered[target],
                    report?.Summary ?? "按需连接");
            }).ToArray();
            Devices.ItemsSource = rows;
            CountText.Text = $"{rows.Length} 个目标 · 按需连接";
            EmptyHint.Visibility = rows.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
            Summary.Text = "在 AGY 中连接 SSH 主机即可。不会预连历史设备；每次启动后，首次连接各目标需确认。固定设备的启用开关仅在固定模式生效。";
            return;
        }
        CountText.Text = $"{settings.Hosts.Count(d => d.Enabled)} / {settings.Hosts.Length} 启用";
        EmptyHint.Visibility = settings.Hosts.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
        Devices.ItemsSource = settings.Hosts.Select(d =>
        {
            string state = states.GetValueOrDefault(d.Host, d.Enabled ? "未检查" : "已禁用");
            string color = state switch
            {
                "已连接" or "环境已验证" or "测试通过" or "SSH 可达" => "#007468",
                "需重连 AGY" or "未通过" or "隧道重连中" or "检查异常" or "连接异常" => "#B34B12",
                _ => "#536D85"
            };
            return new DeviceRow(d, state, color, !Busy);
        }).ToArray();
        Summary.Text = settings.Mode switch
        {
            "LOCAL" => "仅配置本机代理，不连接 SSH 设备。",
            "REMOTE" => "至少一台启用的设备通过代理检查后才会启动。",
            _ => "启动时连接已启用的设备。所有远端均不可用时，仍使用本机代理启动。"
        };
    }

    private async Task Refresh()
    {
        if (refreshing) return;
        refreshing = true;
        try
        {
            var port = Launcher.GetPort(settings.ProxyPort);
            var ok = await Launcher.IsListening(port);
            PortCaption.Text = (settings.ProxyPort == 0 ? "Aurora Slim" : "自定义代理") + (ok ? " · TCP 可用" : " · 无法连接");
            PortDot.Fill = ok ? Brushes.SeaGreen : Brushes.IndianRed;
            PortText.Text = $"127.0.0.1:{port}";
            installedVersion = Launcher.DesktopVersion(settings.AppPath);
            var installed = installedVersion == null ? "未找到安装" : $"安装 v{installedVersion}";
            AppText.Text = launched && smartSession != null ? $"{installed}\n会话 v{smartSession.ClientVersion ?? "未知"}" :
                $"{installed}  ·  {(launched ? "本次启动" : Launcher.AppIsRunning() ? "已运行" : "未运行")}";
        }
        catch (Exception ex) { Log(ex.Message); }
        finally { refreshing = false; }
    }

    private bool Commit(Settings next)
    {
        try
        {
            store.Save(next);
            settings = next;
            states.Clear();
            return true;
        }
        catch (Exception ex) { MessageBox.Show(this, ex.Message, "未保存更改"); return false; }
        finally { Render(); }
    }

    private sealed record DeviceRow(Device Device, string Status, string Color, bool Editable, string? Source = null, string Summary = "")
    {
        public Visibility SmartVisibility => Source == null ? Visibility.Collapsed : Visibility.Visible;
        public Visibility FixedVisibility => Source == null ? Visibility.Visible : Visibility.Collapsed;
    }
    private static Device Selected(object sender) => ((DeviceRow)((FrameworkElement)sender).DataContext).Device;
    private void Add(object sender, RoutedEventArgs e) => EditSettings();
    private void Edit(object sender, RoutedEventArgs e) => EditSettings(Selected(sender));
    private void Options(object sender, RoutedEventArgs e) => EditSettings(options: true);
    private void EditSettings(Device? device = null, bool options = false)
    {
        var dialog = new Editor(settings, device, options) { Owner = this };
        if (dialog.ShowDialog() == true && Commit(dialog.Result)) { Log("设置已保存。"); _ = Refresh(); }
    }
    private void Toggle(object sender, RoutedEventArgs e)
    {
        var device = Selected(sender);
        Commit(settings with { Hosts = settings.Hosts.Select(d => d == device ? d with { Enabled = !d.Enabled } : d).ToArray() });
    }
    private void ModeChanged(object sender, SelectionChangedEventArgs e)
    {
        if (!updating && ModeBox.SelectedValue is string mode) Commit(settings with { Mode = mode });
    }
    private void More(object sender, RoutedEventArgs e)
    {
        var device = Selected(sender);
        var menu = new ContextMenu { PlacementTarget = (Button)sender };
        var clean = new MenuItem { Header = "清理远端代理配置…" };
        clean.Click += async (_, _) =>
        {
            if (Confirm($"从 {device.Address} 的 ~/.bashrc 删除启动器管理的代理区块？\n只移除匹配的区块，保留备份和其他配置。"))
                await Run(Operation.Cleanup, device);
        };
        var remove = new MenuItem { Header = "从列表移除…" };
        remove.Click += (_, _) =>
        {
            if (Confirm($"从本机列表移除 {device.Address}？\n不会修改远端文件。如需清理代理区块，请先执行远端清理。"))
                Commit(settings with { Hosts = settings.Hosts.Where(d => d != device).ToArray() });
        };
        menu.Items.Add(clean);
        menu.Items.Add(remove);
        menu.IsOpen = true;
    }
    private bool Confirm(string text) => MessageBox.Show(this, text, Title, MessageBoxButton.YesNo,
        MessageBoxImage.Question, MessageBoxResult.No) == MessageBoxResult.Yes;

    private void Import(object sender, RoutedEventArgs e)
    {
        var file = new OpenFileDialog { Filter = "旧使用说明或设备配置|*.txt;*.json" };
        if (file.ShowDialog(this) != true) return;
        try
        {
            var source = ConfigStore.Import(file.FileName);
            var hosts = settings.Hosts.UnionBy(source, d => d.Host, StringComparer.OrdinalIgnoreCase).ToArray();
            int added = hosts.Length - settings.Hosts.Length;
            if (added == 0 || Commit(settings with { Hosts = hosts })) Log($"新增 {added} 台，忽略重复设备 {source.Length - added} 台。");
        }
        catch (Exception ex) { MessageBox.Show(this, ex.Message, "导入失败"); }
    }

    private async void Start(object sender, RoutedEventArgs e)
    {
        if (Busy) return;
        if (Launcher.AppIsRunning())
        {
            MessageBox.Show(this, "请先保存工作并退出当前 Antigravity（包括托盘）。管理器不会接管或关闭其他会话。", Title);
            return;
        }
        if (!Smart && settings.Mode != "LOCAL" && settings.Hosts.Any(d => d.Enabled) &&
            !Confirm("将通过 OpenSSH 连接以下设备，并在必要时备份和更新远端 ~/.bashrc 的 AGY 代理区块。\n\n" +
                string.Join("\n", settings.Hosts.Where(d => d.Enabled).Select(d => d.Address)) + "\n\n确认启动？")) return;
        await Run(Operation.Launch);
    }
    private async void DiagnoseAll(object sender, RoutedEventArgs e) => await Run(Operation.Diagnose);
    private async void Diagnose(object sender, RoutedEventArgs e) => await Run(Operation.Diagnose, Selected(sender));
    private async void Test(object sender, RoutedEventArgs e) => await Run(Operation.TestRemote, Selected(sender));

    private async Task Run(Operation operation, Device? one = null)
    {
        if (Busy) return;
        var snapshot = one == null ? settings : settings with { Hosts = [one with { Enabled = true }] };
        bool hasDevices = snapshot.Hosts.Any(d => d.Enabled);
        if (operation == Operation.Diagnose) snapshot = snapshot with { Mode = hasDevices ? "AUTO" : "LOCAL" };
        if (operation == Operation.Launch && snapshot.Mode == "REMOTE" && !hasDevices)
        {
            MessageBox.Show(this, "远端模式至少需要启用一台设备。", Title);
            return;
        }
        if (operation == Operation.Launch && !hasDevices) snapshot = snapshot with { Mode = "LOCAL" };
        active = operation;
        if (one == null) states.Clear(); else states.Remove(one.Host);
        Render();
        Log(operation switch { Operation.Launch => "准备启动 AGY…", Operation.Diagnose => "正在诊断…", Operation.TestRemote => "临时测试隧道，不写入远端配置…", _ => "正在清理远端代理区块…" });
        try
        {
            int code = Smart && operation == Operation.Launch ? await RunSmart() : await Launcher.RunAsync(snapshot, operation, OnOutput);
            if (one != null && code != 0) states[one.Host] = "未通过";
            if (operation == Operation.Launch)
            {
                states.Clear();
                Log(launched ? "会话已结束。" : "未创建新会话，请检查上方提示。");
            }
            else Log(code == 0 ? "操作完成。" : "部分检查未通过，请查看上方日志。");
        }
        catch (Exception ex) { Log("操作失败：" + ex.Message); }
        finally { active = null; launched = false; Render(); await Refresh(); }
    }

    private void OnOutput(string line)
    {
        Log(line);
        if (line.StartsWith("[AGY] Application started")) { launched = true; Render(); _ = Refresh(); }
        if (line.Contains("检测到已有 Antigravity")) Log("原有 AGY 实例可能仍在使用旧客户端版本，请先完全退出后再启动以更新。");
        if (line.Contains("无法读取 Aurora")) Log("会话无法访问 Aurora；请检查本地代理。");
        foreach (var d in settings.Hosts)
        {
            if (!line.StartsWith($"[SSH] {d.Host} ") && !line.StartsWith($"[Remote] {d.Host} ")) continue;
            var status = line switch
            {
                _ when line.Contains("代理环境未匹配") => "需重连 AGY",
                _ when line.Contains("AGY environment verified") => "环境已验证",
                _ when line.Contains("Authentication verified") => "SSH 可达",
                _ when line.Contains("Reverse tunnel established") => "已连接",
                _ when line.Contains("隧道重连") => "隧道重连中",
                _ when line.Contains("代理连接已验证") && active == Operation.TestRemote => "测试通过",
                _ when line.Contains("托管区块不存在") => "已清理",
                _ when line.Contains("失败") || line.Contains("未通过") || line.Contains("不可达") || line.Contains("被占用") || line.Contains("无法") => "连接异常",
                _ => null
            };
            if (status != null) { states[d.Host] = status; Render(); }
            if (status == "需重连 AGY" && active == Operation.Launch)
                tray.ShowBalloonTip(5000, "需重连 AGY", $"{d.Title} 未继承代理。保存远端工作，执行 Stop SSH Server 后重连。", Forms.ToolTipIcon.Warning);
            break;
        }
    }

    private void Log(string message)
    {
        if (LogBox.Text.Length > 80000) LogBox.Text = LogBox.Text[^40000..];
        LogBox.AppendText($"{DateTime.Now:HH:mm:ss}   {message}\r\n");
        LogBox.ScrollToEnd();
    }
    private void ClearLog(object sender, RoutedEventArgs e) => LogBox.Clear();
    private void ToTray(object sender, RoutedEventArgs e) => Hide();
    private void Restore() { Show(); WindowState = WindowState.Normal; Activate(); }
    private void OnClosing(object? sender, CancelEventArgs e)
    {
        if (!Busy) return;
        e.Cancel = true;
        Hide();
        tray.ShowBalloonTip(3500, Title, "任务仍在执行，管理器已收起。请在任务结束或退出 AGY 后关闭管理器。", Forms.ToolTipIcon.Info);
    }
}
