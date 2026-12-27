using System;
using System.IO;
using System.Linq;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Text.RegularExpressions;

namespace AgyProxyManager;

public sealed record Device
{
    public string Name { get; init; } = "";
    public required string Host { get; init; }
    public string? User { get; init; }
    public int? Port { get; init; }
    public required int RemoteProxyPort { get; init; }
    public required bool Enabled { get; init; }
    [JsonIgnore] public string Title => string.IsNullOrWhiteSpace(Name) ? Host : Name;
    [JsonIgnore] public string Address => (string.IsNullOrEmpty(User) ? "" : User + "@") + Host + (Port is null ? "" : $":{Port}");

    public void Validate()
    {
        if (Name == null || Name.Length > 60 || Name.Any(char.IsControl))
            throw new InvalidDataException("设备名不能超过 60 个字符或包含控制字符。");
        if (!Regex.IsMatch(Host ?? "", @"\A[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,252}\z"))
            throw new InvalidDataException("请输入主机名、IPv4 地址或 SSH 别名。IPv6 请使用别名。");
        if (!string.IsNullOrEmpty(User) && !Regex.IsMatch(User, @"\A[a-zA-Z0-9_][a-zA-Z0-9_.-]*\z"))
            throw new InvalidDataException("SSH 用户名格式不正确。");
        if (Port is < 1 or > 65535 || RemoteProxyPort is < 1 or > 65535)
            throw new InvalidDataException("端口应在 1 到 65535 之间。");
    }
}

public sealed record Settings
{
    public required Device[] Hosts { get; init; }
    public string Mode { get; init; } = "AUTO";
    public int ProxyPort { get; init; }
    public int HealthMinutes { get; init; } = 5;
    public string AppPath { get; init; } = "";

    public Settings Validate()
    {
        if (Mode is not ("AUTO" or "LOCAL" or "REMOTE" or "SMART") || ProxyPort is < 0 or > 65535 || AppPath == null)
            throw new InvalidDataException("启动设置无效。");
        if (HealthMinutes is not (1 or 5)) throw new InvalidDataException("远端检查间隔仅支持 1 或 5 分钟。");
        if (AppPath.Length > 0 && (!Path.IsPathFullyQualified(AppPath) || !string.Equals(Path.GetFileName(AppPath), "Antigravity.exe", StringComparison.OrdinalIgnoreCase)))
            throw new InvalidDataException("请选择 Antigravity.exe 的完整路径。");
        if (Hosts == null || Hosts.Any(d => d == null)) throw new InvalidDataException("缺少有效的 Hosts 列表。");
        foreach (var d in Hosts) d.Validate();
        if (Hosts.Select(d => d.Host).Distinct(StringComparer.OrdinalIgnoreCase).Count() != Hosts.Length)
            throw new InvalidDataException("主机已存在。连接同一地址的不同账号时，请使用不同 SSH 别名。");
        return this;
    }
}

public sealed class ConfigStore(string directory)
{
    public static string Home => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "AGY-Proxy-Manager");
    public string FilePath => Path.Combine(directory, "settings.json");
    private static readonly JsonSerializerOptions Format = new() { WriteIndented = true, PropertyNameCaseInsensitive = true };

    public static Settings Parse(string json) => (JsonSerializer.Deserialize<Settings>(json, Format)
        ?? throw new InvalidDataException("配置为空。")).Validate();

    public static Device[] Import(string path)
    {
        var text = File.ReadAllText(path);
        if (!text.TrimStart().StartsWith('{'))
        {
            var sections = Regex.Matches(text, @"(?ms)^\[REMOTE_HOSTS_JSON\][ \t]*\r?\n(.*?)^\[/REMOTE_HOSTS_JSON\][ \t]*\r?$");
            if (sections.Count != 1) throw new InvalidDataException("找不到唯一的 REMOTE_HOSTS_JSON 配置段。");
            text = sections[0].Groups[1].Value;
        }
        return Parse(text).Hosts;
    }

    public Settings Load() => Parse(File.ReadAllText(FilePath));

    public void Save(Settings settings)
    {
        var json = JsonSerializer.Serialize(settings.Validate(), Format);
        Directory.CreateDirectory(directory);
        var tmp = FilePath + "." + Guid.NewGuid().ToString("N");
        try
        {
            File.WriteAllText(tmp, json);
            if (File.Exists(FilePath)) File.Replace(tmp, FilePath, FilePath + ".bak");
            else File.Move(tmp, FilePath);
        }
        finally { File.Delete(tmp); }
    }

    public static string? FindManual()
    {
        var folder = new DirectoryInfo(AppContext.BaseDirectory);
        for (int i = 0; folder != null && i < 9; i++, folder = folder.Parent)
        {
            var path = Path.Combine(folder.FullName, "使用说明.txt");
            if (File.Exists(path) && File.Exists(Path.Combine(folder.FullName, "start-chinese-proxy.ps1"))) return path;
        }
        return null;
    }
}
