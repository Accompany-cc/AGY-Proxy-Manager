using System;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Net.Sockets;
using System.Text;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;

namespace AgyProxyManager;

public enum Operation { Launch, Diagnose, TestRemote, Cleanup, CheckOnly }

public static class Launcher
{
    public static int GetPort(int configured)
    {
        if (configured != 0) return configured;
        try
        {
            string path = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "Aurora Slim", "box-settings.json");
            using var config = JsonDocument.Parse(File.ReadAllText(path));
            var value = config.RootElement.GetProperty("inbound_settings").GetProperty("mixed_in").GetProperty("listen_port");
            if (int.TryParse(value.ToString(), out int port) && port is > 0 and <= 65535) return port;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException or InvalidOperationException or System.Collections.Generic.KeyNotFoundException) { }
        return 29290;
    }

    public static async Task<bool> IsListening(int port)
    {
        using var client = new TcpClient();
        using var timeout = new CancellationTokenSource(1500);
        try { await client.ConnectAsync(System.Net.IPAddress.Loopback, port, timeout.Token); return true; }
        catch (Exception ex) when (ex is SocketException or OperationCanceledException) { return false; }
    }

    public static bool AppIsRunning()
    {
        var processes = Process.GetProcessesByName("Antigravity");
        foreach (var p in processes) p.Dispose();
        return processes.Length > 0;
    }

    public static string Resolve(string? appPath)
    {
        if (!string.IsNullOrWhiteSpace(appPath)) return appPath;
        return new[] {
            Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Programs", "antigravity", "Antigravity.exe"),
            Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "Antigravity", "Antigravity.exe")
        }.FirstOrDefault(File.Exists) ?? "";
    }

    public static string? DesktopVersion(string appPath)
    {
        var path = Resolve(appPath);
        if (!File.Exists(path)) return null;
        try
        {
            var info = FileVersionInfo.GetVersionInfo(path);
            if (info.FileMajorPart > 0) return $"{info.FileMajorPart}.{info.FileMinorPart}.{info.FileBuildPart}";
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or System.ComponentModel.Win32Exception) { }
        return null;
    }

    public static string GetScript(bool worker)
    {
        static string Resource(string name)
        {
            using var stream = typeof(Launcher).Assembly.GetManifestResourceStream(name) ?? throw new InvalidDataException(name);
            using var reader = new StreamReader(stream);
            return reader.ReadToEnd();
        }
        return Resource(worker ? "SmartWorker.ps1" : "Launcher.ps1");
    }

    public static async Task<ServerStatus.Sample> DiagnoseOneSampleAsync(Settings settings, Device device, CancellationToken cancel)
    {
        ServerStatus.Sample? data = null;
        string? failure = null;
        await RunAsync(settings with { Mode = "REMOTE", Hosts = [device] }, Operation.Diagnose, line =>
        {
            if (cancel.IsCancellationRequested) return;
            if (line.StartsWith("AGY_SAMPLE "))
            {
                try
                {
                    var sample = JsonSerializer.Deserialize<ServerStatus.Sample>(line[11..]);
                    if (sample != null) data = sample;
                }
                catch (JsonException) { failure = "Server 状态格式异常。"; }
            }
            else if (line.StartsWith("AGY_ERROR ")) failure = line[10..];
        }, workerStop: cancel);
        cancel.ThrowIfCancellationRequested();
        if (failure != null || data == null) throw new InvalidOperationException(failure ?? "SSH 诊断未返回有效的 Server 状态。");
        return data;
    }

    public static async Task<int> RunAsync(Settings settings, Operation operation, Action<string> output,
        string? session = null, CancellationToken? workerStop = null, Action<Func<string, bool>>? registerRefresh = null,
        string? clientVersion = null)
    {
        settings.Validate();
        bool worker = workerStop.HasValue;
        if (settings.Mode == "SMART") throw new InvalidOperationException("智能模式需先建立会话。");
        var temp = Directory.CreateTempSubdirectory("AgyProxy-");
        try
        {
            var script = Path.Combine(temp.FullName, "Launcher.ps1");
            File.WriteAllText(script, GetScript(false), new UTF8Encoding(true));
            if (worker) File.WriteAllText(Path.Combine(temp.FullName, "SmartWorker.ps1"), GetScript(true), new UTF8Encoding(true));
            var snapshot = new ConfigStore(temp.FullName);
            snapshot.Save(settings);
            var info = new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "WindowsPowerShell", "v1.0", "powershell.exe"))
            {
                UseShellExecute = false, CreateNoWindow = true, WorkingDirectory = temp.FullName,
                RedirectStandardOutput = true, RedirectStandardError = true,
                StandardOutputEncoding = Encoding.UTF8, StandardErrorEncoding = Encoding.UTF8
            };
            foreach (var arg in new[] { "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", script,
                         "-Mode", settings.Mode, "-RemoteConfig", snapshot.FilePath, "-ProxyPort", settings.ProxyPort.ToString() })
                info.ArgumentList.Add(arg);
            info.ArgumentList.Add("-HealthMinutes");
            info.ArgumentList.Add(settings.HealthMinutes.ToString());
            if (worker) info.ArgumentList.Add("-SmartWorker");
            // Preserve an explicit path even if the installation was removed since saving.
            var app = Resolve(settings.AppPath);
            if (app.Length != 0)
            {
                info.ArgumentList.Add("-AppPath");
                info.ArgumentList.Add(app);
            }
            if (operation != Operation.Launch) info.ArgumentList.Add("-" + operation);
            if (session != null)
            {
                info.Environment[Entry.PipeKey] = session;
                info.Environment["ANTIGRAVITY_SSH_BIN"] = Environment.ProcessPath!;
            }
            if (worker)
            {
                info.RedirectStandardInput = true;
                info.Environment.Remove(Entry.PipeKey);
                info.Environment["ANTIGRAVITY_SSH_BIN"] = Entry.OpenSsh;
                info.Environment["AGY_DESKTOP_VERSION"] = clientVersion ?? "";
            }
            using var process = Process.Start(info) ?? throw new InvalidOperationException("无法启动 Windows PowerShell。");
            var input = worker ? process.StandardInput : null;
            var inputLock = new object();
            if (registerRefresh != null && input != null)
            {
                registerRefresh(command =>
                {
                    lock (inputLock)
                    {
                        try
                        {
                            if (process.HasExited) return false;
                            input.WriteLine(command);
                            input.Flush();
                            return true;
                        }
                        catch (Exception ex) when (ex is IOException or InvalidOperationException or ObjectDisposedException) { return false; }
                    }
                });
            }
            using var stopRegistration = workerStop?.Register(() =>
            {
                lock (inputLock)
                {
                    try
                    {
                        input?.Close();
                        // A read-only diagnostic doesn't poll stdin while waiting for its child ssh.
                        if (operation == Operation.Diagnose && !process.HasExited) process.Kill(entireProcessTree: true);
                    }
                    catch (Exception ex) when (ex is IOException or InvalidOperationException or System.ComponentModel.Win32Exception or AggregateException) { }
                }
            });
            async Task ReadLines(StreamReader stream)
            {
                while (await stream.ReadLineAsync() is { } line)
                    if (line.Length > 0) output(line);
            }
            await Task.WhenAll(process.WaitForExitAsync(), ReadLines(process.StandardOutput), ReadLines(process.StandardError));
            return process.ExitCode;
        }
        finally
        {
            try { temp.Delete(true); }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { output("临时配置清理失败：" + ex.Message); }
        }
    }
}
