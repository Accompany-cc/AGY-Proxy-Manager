using System;
using System.Linq;
using System.Text.Json;

namespace AgyProxyManager;

public sealed record ServerStatus(string State, string Reason, DateTimeOffset Checked, int? TunnelPid = null,
    int? LocalPort = null, string? ServerPids = null, string? Running = null, string? Installed = null,
    string? EnvironmentState = null, string? Client = null)
{
    public static ServerStatus Simple(string state, string reason) => new(state, reason, DateTimeOffset.Now);

    public string? ApiStatus { get; init; }
    public string? InstalledClient { get; init; }
    public bool ProxyMismatch => EnvironmentState == "未匹配";
    public string Summary => State == "等待连接" ? "按需连接" : Running != null ? $"Server {Running}" : Checked.ToString("HH:mm:ss");
    public string DisplayState => ProxyMismatch && State != "需重连 AGY" ? $"{State} · 代理未匹配" : State;

    public static bool IsHealthy(string state) => state == "环境已验证";
    public static bool IsWarning(string state) => state is "需重连 AGY" or "等待更新" or "等待重启" or "客户端较旧"
        or "连接异常" or "已断开" or "未授权" or "连接超时" or "隧道重连中" or "环境未知" or "检测未完成";
    public static bool IsProgress(string state) => state is "等待授权" or "正在连接" or "准备代理中" or "隧道已建立"
        or "已连接" or "等待安装" or "等待远端服务" or "版本切换中";

    public string Details(Device device) =>
        $"{device.Address}    ·    {DisplayState}\n最近检测：{Checked:yyyy-MM-dd HH:mm:ss}\n\n" +
        $"隧道 PID：{TunnelPid?.ToString() ?? "无活动隧道"}\n远端代理端口：{device.RemoteProxyPort}    本机端口：{LocalPort?.ToString() ?? "—"}\n" +
        $"本机安装版本：{InstalledClient ?? "未知"}\n会话启动版本：{Client ?? "未知"}\n远端运行版本：{Running ?? "未检测到"}\n远端已安装：{Installed ?? "未检测到"}\n" +
        $"Server PID：{ServerPids ?? "—"}\n进程代理环境：{EnvironmentState ?? "未检测"}\n核心 API：{ApiStatus ?? "未检测"}（仅网络可达性）\n\n{Reason}\n\n" +
        "Server 更新说明：AGY 客户端负责下载和替换远端 Server（2.40 及以上支持连接时升级）。管理器只读检查版本、保持代理隧道，不自行下载、替换或停止服务。忙碌的服务可能需要按 AGY 提示保存任务并确认重启。";

    public sealed record Sample(string[] Processes, string[] Installed, string? Error, string? ErrorKind = null, string? ApiStatus = null);

    // Only the running executable proves an upgrade took effect. Old install directories can coexist.
    public static ServerStatus FromSample(string json, string? client, int? tunnel, int? port)
    {
        var sample = JsonSerializer.Deserialize<Sample>(json) ?? throw new JsonException();
        var processes = (sample.Processes ?? []).Select(row => (row ?? "").Split(' ')).Where(parts => parts.Length == 3).ToArray();
        var installed = (sample.Installed ?? []).Where(v => Version.TryParse(v, out _)).Distinct().ToArray();
        var versions = processes.Select(p => p[2]).Distinct().ToArray();
        var env = processes.Length == 0 ? null : processes.Any(p => p[1] == "MISMATCH") ? "未匹配" :
            processes.All(p => p[1] == "VERIFIED") ? "已验证" : "无法读取";
        static string? List(string[] items) => items.Length == 0 ? null : string.Join(", ", items);
        ServerStatus Result(string state, string reason) => new(state, reason, DateTimeOffset.Now, tunnel, port,
            List(processes.Select(p => p[0]).ToArray()), List(versions), List(installed), env, client) { ApiStatus = sample.ApiStatus };
        bool TryVersion(string? value, out Version version) => Version.TryParse(value, out version!) && value!.Contains('.');
        if (sample.Error != null)
            return Result(sample.ErrorKind == "Ssh" ? "连接异常" : "检测未完成", sample.Error);
        if (tunnel == null)
        {
            if (processes.Length > 0 && env == "未匹配")
                return Result("需重连 AGY", "SSH 可达，但本次会话没有活动代理隧道，旧 Server 未继承代理。请保存远端任务后重新连接。");
            return Result("已断开", processes.Length > 0
                ? "SSH 可达，远端 Server 仍在运行，但本次会话没有活动代理隧道。请在 AGY 重新连接该主机。"
                : "SSH 可达，本次会话没有活动代理隧道。请在 AGY 重新连接该主机。仅刷新不会接管端口或更改远端配置。");
        }
        var haveClient = TryVersion(client, out var desktop);
        var installedVersions = installed.Select(v => Version.Parse(v)).ToArray();
        if (processes.Length == 0)
        {
            if (installed.Length == 0) return Result("等待安装", "隧道正常，尚未检测到 AGY Server。首次安装可能需要几分钟，请查看 AGY 的安装提示。");
            if (haveClient)
            {
                if (installedVersions.Any(v => v > desktop))
                    return Result("客户端较旧", "远端已安装较新版本。请先检查本机 AGY 更新；管理器不会降级 Server。");
                if (installedVersions.All(v => v < desktop))
                    return Result("等待更新", "仅发现旧版 Server。请在 AGY 中查看升级提示；管理器保持隧道并继续检测，由 AGY 下载并启动匹配版本。");
            }
            return Result("等待远端服务", "隧道正常，已发现 Server 文件，等待 AGY 启动或重启服务。");
        }
        if (versions.Length > 1) return Result("版本切换中", "检测到多个运行版本，等待旧进程退出。若持续存在请在 AGY 中检查更新提示。");
        if (haveClient && TryVersion(versions[0], out var remote))
        {
            if (remote < desktop)
            {
                if (installedVersions.Contains(desktop))
                    return Result("等待重启", "新版已存在，旧进程仍在运行。请保存远端任务后在 AGY 中确认重启，或选择稍后处理。");
                if (installedVersions.Any(v => v > desktop))
                    return Result("客户端较旧", "远端已有较新版本。请先检查本机 AGY 更新；管理器不会降级 Server。");
                return Result("等待更新", "远端版本较旧。请在 AGY 中查看升级提示；若更新停滞，保存任务后通过 AGY 重新连接。");
            }
            if (remote > desktop) return Result("客户端较旧", "远端版本较新，请先检查本机 AGY 更新。管理器不会降级 Server。");
        }
        if (env == "未匹配") return Result("需重连 AGY", "请保存远端任务，执行 Stop SSH Server… 后重新连接。管理器不会自动停止服务。");
        if (env != "已验证") return Result("环境未知", "隧道正常，但当前无法确认进程环境。");
        return Result("环境已验证", haveClient && TryVersion(versions[0], out var running) && running == desktop
            ? "当前运行的 Server 版本与客户端一致，代理环境已匹配。"
            : "代理环境已匹配，暂时无法核对运行版本。");
    }
}
