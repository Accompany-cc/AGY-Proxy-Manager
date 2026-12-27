using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Linq;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;

namespace AgyProxyManager;

// Owns workers and pipes for one manager session. All callbacks may come from background threads;
// the UI marshals them to its dispatcher.
public sealed class SmartSession(
    Settings settings,
    Func<Device, bool> approve,
    Action<SshTarget, ServerStatus> reportChanged,
    Action<string> log,
    bool allowRemoteEdits = false,
    string? clientVersionOverride = null) : IAsyncDisposable
{
    public string PipeName { get; } = "agy-smart-" + Guid.NewGuid().ToString("N");

    private readonly CancellationTokenSource shutdown = new();
    private readonly object stateGate = new();
    private readonly Dictionary<SshTarget, Tunnel> tunnels = [];
    private readonly HashSet<Task> requests = [];
    private readonly HashSet<SshTarget> authorized = [];
    private readonly Dictionary<SshTarget, ServerStatus> reports = [];
    private Task<RefreshResult[]>? currentRefresh;
    public string? ClientVersion => clientVersion;
    private readonly string? clientVersion = clientVersionOverride ?? Launcher.DesktopVersion(settings.AppPath);
    private Task? listener;
    private bool _disposed;

    public ServerStatus? Report(SshTarget target)
    {
        lock (stateGate) return reports.GetValueOrDefault(target);
    }

    private Device GetDevice(SshTarget target) => target.ToDevice(settings.Hosts.FirstOrDefault(d =>
        d.Host.Equals(target.Host, StringComparison.OrdinalIgnoreCase))?.RemoteProxyPort ?? 17890);

    private void Publish(SshTarget target, ServerStatus report)
    {
        var next = report with { Client = clientVersion };
        lock (stateGate) reports[target] = next;
        reportChanged(target, next);
    }

    public void CheckLocalProcesses()
    {
        foreach (var (target, tunnel) in SnapshotTunnels())
        {
            if (!tunnel.DetectExit()) continue;
            Publish(target, ServerStatus.Simple("隧道重连中", "本机 SSH 进程已退出，等待健康检查恢复。"));
        }
    }

    private (SshTarget Target, Tunnel Tunnel)[] SnapshotTunnels()
    {
        lock (stateGate) return tunnels.Select(pair => (pair.Key, pair.Value)).ToArray();
    }

    public sealed record RefreshResult(SshTarget Target, string Message);

    public Task<RefreshResult[]> RefreshAsync()
    {
        lock (stateGate)
        {
            if (_disposed) return Task.FromResult(Array.Empty<RefreshResult>());
            if (currentRefresh is { IsCompleted: false }) return currentRefresh;
            var targets = authorized.ToArray();
            return currentRefresh = Task.WhenAll(targets.Select(RefreshOneAsync));
        }
    }

    private async Task<RefreshResult> RefreshOneAsync(SshTarget target)
    {
        Tunnel? tunnel;
        ServerStatus? previous;
        lock (stateGate)
        {
            tunnel = tunnels.GetValueOrDefault(target);
            previous = reports.GetValueOrDefault(target);
        }
        using var cancel = CancellationTokenSource.CreateLinkedTokenSource(shutdown.Token);
        cancel.CancelAfter(TimeSpan.FromSeconds(45));
        try
        {
            if (tunnel != null) return new(target, await tunnel.RefreshAsync(cancel.Token));
            var sample = await Launcher.DiagnoseOneSampleAsync(settings, GetDevice(target), cancel.Token);
            var observed = ServerStatus.FromSample(JsonSerializer.Serialize(sample), clientVersion, null, null);
            lock (stateGate)
            {
                if (_disposed || tunnels.ContainsKey(target) || !ReferenceEquals(previous, Report(target)))
                    return new(target, "会话状态已更改，忽略旧结果。");
                reports[target] = observed;
            }
            reportChanged(target, observed);
            return new(target, observed.DisplayState + "：" + observed.Reason);
        }
        catch (OperationCanceledException) { return new(target, shutdown.IsCancellationRequested ? "会话已结束，刷新取消。" : "刷新超时。"); }
        catch (Exception ex) { return new(target, "检测未完成：" + ex.Message); }
    }

    internal sealed class Tunnel(Func<int, bool>? processAlive = null)
    {
        private readonly object gate = new();
        private TaskCompletionSource<bool> ready = new(TaskCreationOptions.RunContinuationsAsynchronously);
        private bool stopped, started;
        private int pid;
        private string? refreshId;
        private TaskCompletionSource<string>? pending;
        public Task Lifetime { get; set; } = Task.CompletedTask;
        public Func<string, bool>? Send { get; set; }
        public int Pid { get { lock (gate) return pid; } }

        private static bool IsSsh(int id)
        {
            try
            {
                using var ssh = Process.GetProcessById(id);
                return !ssh.HasExited && ssh.ProcessName.Equals("ssh", StringComparison.OrdinalIgnoreCase);
            }
            catch (Exception e) when (e is ArgumentException or InvalidOperationException or System.ComponentModel.Win32Exception) { return false; }
        }

        public bool IsAlive()
        {
            lock (gate) return pid > 0 && (processAlive ?? IsSsh)(pid);
        }

        public void Online(int id)
        {
            lock (gate)
            {
                if (stopped || id <= 0) return;
                pid = id;
                started = true;
                ready.TrySetResult(true);
            }
        }

        public void Offline()
        {
            lock (gate)
            {
                pid = 0;
                // Repeated offline notices must not strand requests already waiting for recovery.
                if (!stopped && ready.Task.IsCompleted) ready = new(TaskCreationOptions.RunContinuationsAsynchronously);
            }
        }

        public bool DetectExit()
        {
            lock (gate)
            {
                if (pid == 0 || IsAlive()) return false;
                Offline();
            }
            Send?.Invoke("recover");
            return true;
        }

        public async Task<bool> WaitReadyAsync(CancellationToken token)
        {
            while (true)
            {
                token.ThrowIfCancellationRequested();
                Task<bool> signal;
                lock (gate)
                {
                    if (stopped) return false;
                    if (IsAlive()) return true;
                    signal = ready.Task;
                }
                if (signal.IsCompleted) DetectExit();
                if (!await signal.WaitAsync(token).ConfigureAwait(false)) return false;
            }
        }

        public async Task<string> RefreshAsync(CancellationToken token)
        {
            var id = Guid.NewGuid().ToString("N");
            var completion = new TaskCompletionSource<string>(TaskCreationOptions.RunContinuationsAsynchronously);
            lock (gate)
            {
                if (stopped) return "任务已结束。";
                if (!started) return "正在准备，暂不重复检查。";
                if (pending != null) return "正在检查。";
                pending = completion;
                refreshId = id;
            }
            try
            {
                token.ThrowIfCancellationRequested();
                if (Send?.Invoke("refresh " + id) != true) return "刷新指令发送失败。";
                return await completion.Task.WaitAsync(token).ConfigureAwait(false);
            }
            finally { lock (gate) { pending = null; refreshId = null; } }
        }

        public void Acknowledge(string id, string result)
        {
            lock (gate)
            {
                if (refreshId != id) return;
                pending?.TrySetResult(result switch
                {
                    "ok" => "已更新核心 API 和 Server 状态。",
                    "offline" => "隧道不可用，检查未通过。",
                    _ => "Server 状态检查未完成。"
                });
            }
        }

        public void Stop()
        {
            lock (gate)
            {
                stopped = true;
                pid = 0;
                ready.TrySetResult(false);
                pending?.TrySetResult("任务已结束，刷新取消。");
            }
        }
    }

    public async Task StartAsync()
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
        if (listener != null) throw new InvalidOperationException();
        if (!File.Exists(Entry.OpenSsh)) throw new FileNotFoundException("缺少 Windows OpenSSH 客户端。");
        var listening = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        listener = AcceptAsync(listening);
        await listening.Task;
    }

    private async Task AcceptAsync(TaskCompletionSource listening)
    {
        try
        {
            while (true)
            {
                shutdown.Token.ThrowIfCancellationRequested();
                var pipe = new NamedPipeServerStream(PipeName, PipeDirection.InOut, NamedPipeServerStream.MaxAllowedServerInstances,
                    PipeTransmissionMode.Byte, PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
                try
                {
                    var wait = pipe.WaitForConnectionAsync(shutdown.Token);
                    if (wait.IsCompleted) await wait;
                    listening.TrySetResult();
                    await wait.ConfigureAwait(false);
                }
                catch { pipe.Dispose(); throw; }
                requests.RemoveWhere(t => t.IsCompleted);
                requests.Add(ServeAsync(pipe));
            }
        }
        catch (OperationCanceledException) when (shutdown.IsCancellationRequested) { listening.TrySetCanceled(); }
        catch (Exception ex)
        {
            if (!listening.TrySetException(ex)) log("[智能] 监听已停止：" + ex.Message);
        }
    }

    private async Task ServeAsync(NamedPipeServerStream pipe)
    {
        using (pipe)
        using (var timeout = CancellationTokenSource.CreateLinkedTokenSource(shutdown.Token))
        {
            timeout.CancelAfter(TimeSpan.FromSeconds(95));
            try
            {
                byte[] bytes = new byte[2048];
                int count = 0;
                while (count < bytes.Length)
                {
                    int read = await pipe.ReadAsync(bytes.AsMemory(count), timeout.Token);
                    if (read == 0) return;
                    count += read;
                    if (bytes[count - 1] == 10) break;
                }
                if (bytes[count - 1] != 10) return;
                var target = JsonSerializer.Deserialize<SshTarget>(bytes.AsSpan(0, count)) ?? throw new InvalidDataException();
                var ok = await PrepareAsync(target, timeout.Token);
                await pipe.WriteAsync(new byte[] { ok ? (byte)1 : (byte)0 }, timeout.Token);
            }
            catch (OperationCanceledException) { if (!shutdown.IsCancellationRequested) log("[智能] 准备超时，请在 AGY 中重新连接。"); }
            catch (IOException) { if (!shutdown.IsCancellationRequested) log("[智能] AGY 已结束本次请求。"); }
            catch (Exception ex) { log("[智能] 无法准备连接：" + ex.Message); }
        }
    }

    private async Task<bool> PrepareAsync(SshTarget target, CancellationToken token)
    {
        var device = GetDevice(target);
        Tunnel tunnel;
        bool owner = false;
        lock (stateGate)
        {
            if (!tunnels.TryGetValue(target, out tunnel!))
            {
                tunnel = new Tunnel();
                tunnels.Add(target, tunnel);
                owner = true;
            }
        }
        if (owner)
        {
            try
            {
                bool approved;
                lock (stateGate) approved = authorized.Contains(target);
                if (!approved)
                {
                    Publish(target, ServerStatus.Simple("等待授权", "请确认本次会话的代理请求。"));
                    log($"[智能] AGY 请求连接 {device.Address}。本次会话首次连接需确认。");
                    if (!approve(device) || token.IsCancellationRequested)
                    {
                        bool expired = token.IsCancellationRequested && !shutdown.IsCancellationRequested;
                        Publish(target, ServerStatus.Simple(expired ? "连接超时" : "未授权",
                            expired ? "AGY 的本次连接已超时，请在 AGY 中重新连接。" : "已取消本次连接，刷新不会访问此设备。"));
                        log($"[智能] 未准备 {device.Address}，已取消连接。");
                        tunnel.Stop();
                        lock (stateGate) tunnels.Remove(target);
                        return false;
                    }
                    lock (stateGate) authorized.Add(target);
                }
                Publish(target, ServerStatus.Simple("准备代理中", "正在检查本机 Aurora 代理与 OpenSSH。"));
                lock (stateGate)
                {
                    token.ThrowIfCancellationRequested();
                    if (_disposed) throw new OperationCanceledException();
                    tunnel.Lifetime = SuperviseAsync(target, device, tunnel);
                }
            }
            catch
            {
                tunnel.Stop();
                lock (stateGate) tunnels.Remove(target);
                throw;
            }
        }
        if (!await tunnel.WaitReadyAsync(token))
        {
            log($"[智能] {device.Address} 当前没有可用隧道，未放行本次连接。");
            return false;
        }
        return true;
    }

    private async Task SuperviseAsync(SshTarget target, Device device, Tunnel tunnel)
    {
        string? failure = null, sample = null, healthError = null;
        int localPort = 0;
        void ApplySample()
        {
            if (sample == null || !tunnel.IsAlive()) return;
            try
            {
                var report = ServerStatus.FromSample(sample, clientVersion, tunnel.Pid, localPort);
                if (Report(target)?.DisplayState != report.DisplayState) log($"[智能] {device.Address} {report.DisplayState}：{report.Reason}");
                Publish(target, report);
                sample = null;
            }
            catch (JsonException ex)
            {
                log($"[智能] {device.Address} Server 状态数据无效：{ex.Message}");
                sample = null;
            }
        }
        void Receive(string line)
        {
            if (line.StartsWith("AGY_READY ") && line.Split(' ') is [_, var processId, var port] &&
                int.TryParse(processId, out var pid) && int.TryParse(port, out localPort))
            {
                if (tunnel.Pid != pid)
                {
                    tunnel.Online(pid);
                    Publish(target, new ServerStatus("隧道已建立", "等待远端进程状态。", DateTimeOffset.Now, pid, localPort));
                    log($"[智能] {device.Address} 隧道与登录环境已准备好。");
                }
                healthError = null;
                ApplySample();
                return;
            }
            if (line == "AGY_CONNECTING")
            {
                if (tunnel.Pid == 0) Publish(target, ServerStatus.Simple("正在连接", "正在通过 OpenSSH 验证主机及密钥。"));
                return;
            }
            if (line.StartsWith("AGY_SAMPLE ")) { sample = line[11..]; ApplySample(); return; }
            if (line.StartsWith("AGY_DETAIL ")) { log("[智能] " + line[11..]); return; }
            if (line.StartsWith("AGY_ERROR ")) { failure = line[10..]; log($"[智能] {device.Address} {failure}"); return; }
            if (line.StartsWith("AGY_REFRESHED ") && line.Split(' ') is [_, var id, var result])
            {
                tunnel.Acknowledge(id, result);
                return;
            }
            if (line == "AGY_OFFLINE" || line.Contains("隧道重连"))
            {
                tunnel.Offline();
                sample = null;
                Publish(target, ServerStatus.Simple("隧道重连中", healthError ?? "正在重新检查本机端口、SSH 隧道和远端代理。")
                    with { ApiStatus = "暂不可用，等待复查" });
                if (line != "AGY_OFFLINE") log(line);
                return;
            }
            if (line.Contains("失败") || line.Contains("未完成") || line.Contains("超时")) healthError = line;
            log(line);
        }
        int code = 0;
        try
        {
            var operation = allowRemoteEdits ? Operation.Launch : Operation.CheckOnly;
            code = await Launcher.RunAsync(settings with { Mode = "REMOTE", Hosts = [device] }, operation, Receive,
                workerStop: shutdown.Token, registerRefresh: send => tunnel.Send = send, clientVersion: clientVersion);
        }
        catch (Exception ex) { failure = ex.Message; log($"[智能] {device.Address}：{ex.Message}"); }
        finally
        {
            if (failure == null && code != 0)
                failure = healthError ?? $"代理任务已退出（退出码 {code}），请从 AGY 重新连接。";
            if (failure == null && Report(target)?.State == "连接异常")
                failure = Report(target)!.Reason;
            tunnel.Stop();
            lock (stateGate) tunnels.Remove(target);
            var reason = failure ?? "隧道任务已结束，请从 AGY 重新连接。";
            if (healthError != null && failure != healthError) reason += "\n" + healthError;
            Publish(target, shutdown.IsCancellationRequested
                ? ServerStatus.Simple("等待连接", "本次会话已结束。")
                : ServerStatus.Simple(failure == null ? "已断开" : "连接异常", reason));
        }
    }

    public async ValueTask DisposeAsync()
    {
        lock (stateGate)
        {
            if (_disposed) return;
            _disposed = true;
        }
        shutdown.Cancel();
        if (listener != null)
        {
            try { await listener; }
            catch (OperationCanceledException) { }
            catch (Exception ex) { log("[智能] 监听已停止：" + ex.Message); }
        }
        Task[] pendingTasks;
        lock (stateGate)
        {
            pendingTasks = requests.Concat(tunnels.Values.Select(t => t.Lifetime))
                .Append(currentRefresh ?? Task.CompletedTask).ToArray();
        }
        await Task.WhenAll(pendingTasks);
        SshTarget[] targets;
        lock (stateGate) targets = reports.Keys.ToArray();
        foreach (var target in targets)
            Publish(target, ServerStatus.Simple("等待连接", "本次会话已结束。"));
    }
}
