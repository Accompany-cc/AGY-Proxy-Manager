using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text.Json;
using System.Text.RegularExpressions;

namespace AgyProxyManager;

// Only forward the connection identity to the manager. Never send commands, key paths or stdin.
public sealed record SshTarget(string Host, string? User, int? Port)
{
    public Device ToDevice(int remotePort = 17890)
    {
        var device = new Device { Host = Host, User = User, Port = Port, Enabled = true, RemoteProxyPort = remotePort };
        device.Validate();
        return device;
    }

    public static SshTarget Parse(string address)
    {
        var match = Regex.Match(address, @"\A(?:ssh://)?(?:([a-zA-Z0-9_.-]+)@)?([a-zA-Z0-9_.-]+)(?::([0-9]{1,5}))?/?\z");
        if (!match.Success) throw new InvalidDataException("不支持此 SSH 地址，IPv6 请使用 SSH 别名。");
        var result = new SshTarget(match.Groups[2].Value.ToLowerInvariant(), match.Groups[1].Success ? match.Groups[1].Value : null,
            match.Groups[3].Success ? int.Parse(match.Groups[3].Value) : null);
        result.ToDevice();
        return result;
    }

    private static readonly HashSet<string> TransportOptions = new(StringComparer.OrdinalIgnoreCase)
    {
        "BatchMode", "ConnectTimeout", "ConnectionAttempts", "ControlMaster", "ControlPersist",
        "ExitOnForwardFailure", "ForwardAgent", "ForwardX11", "ForwardX11Trusted", "LogLevel", "PermitLocalCommand",
        "RemoteCommand", "RequestTTY", "ServerAliveCountMax", "ServerAliveInterval", "StdinNull", "TCPKeepAlive",
        "UpdateHostKeys", "ClearAllForwardings", "StreamLocalBindUnlink", "StrictHostKeyChecking", "ForkAfterAuthentication",
        "NumberOfPasswordPrompts", "PasswordAuthentication", "KbdInteractiveAuthentication", "PreferredAuthentications",
        "Compression", "SetEnv", "SendEnv", "LocalForward", "DynamicForward", "RemoteForward"
    };

    // null means a local OpenSSH query. Unsupported routing options must not prepare a different host.
    public static SshTarget? FromArguments(string[] args)
    {
        string? user = null;
        int? port = null;
        SshTarget? target = null;
        bool options = true;
        for (int i = 0; i < args.Length; i++)
        {
            string arg = args[i];
            // OpenSSH resumes option parsing after the destination unless -- ended it.
            // The first command word (including a lone '-') makes the entire tail opaque.
            if (options && arg == "--") { options = false; continue; }
            if (!options || !arg.StartsWith('-') || arg == "-")
            {
                if (target != null) break;
                // Unlike recent-address entries, a bare host:port or host/ is a literal hostname.
                if (!arg.StartsWith("ssh://", StringComparison.Ordinal) && (arg.Contains(':') || arg.Contains('/')))
                    throw new InvalidDataException("请使用 SSH 别名、-p 端口或 ssh:// 地址。");
                target = Parse(arg);
                continue;
            }
            for (int j = 1; j < arg.Length; j++)
            {
                char option = arg[j];
                if (option is 'V' or 'Q' or 'G') return null;
                if ("46AaCfKkMNnqsTtvXxYy".Contains(option)) continue;
                if (!"oFplDLRSEW".Contains(option)) throw new InvalidDataException($"暂不支持 SSH 参数 -{option}，请使用默认配置中的别名。");
                string value = j + 1 < arg.Length ? arg[(j+1)..] : ++i < args.Length ? args[i] : throw new InvalidDataException("SSH 选项缺少参数。");
                if (value == "--") throw new InvalidDataException("无法确认 SSH 选项结束位置。");
                if (option == 'o')
                {
                    var setting = Regex.Match(value, @"\A[ \t]*([a-zA-Z0-9]+)(?:[ \t]*=[ \t]*|[ \t]+)([^\r\n]+)\z");
                    if (!setting.Success) throw new InvalidDataException("无法解析 SSH 选项。");
                    var key = setting.Groups[1].Value;
                    if (key.Equals("User", StringComparison.OrdinalIgnoreCase)) option = 'l';
                    else if (key.Equals("Port", StringComparison.OrdinalIgnoreCase)) option = 'p';
                    else if (key.Equals("ControlPath", StringComparison.OrdinalIgnoreCase)) option = 'S';
                    else if (!TransportOptions.Contains(key)) throw new InvalidDataException("SSH 连接使用了未支持的覆盖选项，请改用默认配置别名。");
                    value = setting.Groups[2].Value;
                }
                if (option == 'S' && value != "none")
                    throw new InvalidDataException("智能模式不能复用未经确认的 SSH 控制连接。");
                if (option == 'F' && value != Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".ssh", "config"))
                    throw new InvalidDataException("智能模式仅支持默认 SSH 配置文件。");
                if (option == 'p')
                {
                    if (!ushort.TryParse(value, System.Globalization.NumberStyles.None, System.Globalization.CultureInfo.InvariantCulture, out var n) || n == 0)
                        throw new InvalidDataException("无效 SSH 端口。");
                    if (port != null && port != n) throw new InvalidDataException("SSH 端口存在冲突。");
                    port = n;
                }
                if (option == 'l')
                {
                    if (value.Length == 0 || user != null && user != value) throw new InvalidDataException("SSH 用户为空或存在冲突。");
                    user = value;
                }
                break;
            }
        }
        if (target == null) throw new InvalidDataException("没有找到 SSH 目标。");
        if (target.User != null && user != null && target.User != user || target.Port != null && port != null && target.Port != port)
            throw new InvalidDataException("SSH 用户或端口存在冲突。");
        target = target with { User = user ?? target.User, Port = port ?? target.Port };
        target.ToDevice();
        return target;
    }
}

public static class Discovery
{
    public static IEnumerable<SshTarget> Recent(string json)
    {
        using var document = JsonDocument.Parse(json);
        if (document.RootElement.ValueKind != JsonValueKind.Object) yield break;
        foreach (string key in new[] { "ssh.recentConnections", "ssh.recentHosts" })
        {
            if (!document.RootElement.TryGetProperty(key, out var field)) continue;
            JsonElement rows;
            try { rows = field.ValueKind == JsonValueKind.String ? JsonSerializer.Deserialize<JsonElement>(field.GetString()!) : field; }
            catch (JsonException) { continue; }
            if (rows.ValueKind != JsonValueKind.Array) continue;
            foreach (var row in rows.EnumerateArray())
            {
                var element = row;
                if (row.ValueKind == JsonValueKind.Object && !row.TryGetProperty("host", out element)) continue;
                if (element.ValueKind != JsonValueKind.String) continue;
                SshTarget target;
                try { target = SshTarget.Parse(element.GetString()!); }
                catch (InvalidDataException) { continue; }
                yield return target;
            }
        }
    }

    public static Dictionary<SshTarget, string> Read(Action<string> log)
    {
        var items = new Dictionary<SshTarget, string>();
        var storage = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "Antigravity", "app_storage.json");
        var config = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".ssh", "config");
        try
        {
            if (File.Exists(storage)) foreach (var target in Recent(File.ReadAllText(storage))) items.TryAdd(target, "AGY 最近");
        }
        catch (Exception ex) when (ex is JsonException or IOException or UnauthorizedAccessException) { log("无法读取 AGY 最近主机，不影响按需连接。"); }
        try
        {
            if (File.Exists(config)) foreach (string line in File.ReadLines(config))
            {
                var match = Regex.Match(line, @"^\s*Host[=\s]+([^#]+)", RegexOptions.IgnoreCase);
                if (!match.Success) continue;
                foreach (string alias in match.Groups[1].Value.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries))
                {
                    try { items.TryAdd(SshTarget.Parse(alias.Trim('"')), "SSH 配置"); }
                    catch (InvalidDataException) { }
                }
            }
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { log("无法列出 SSH 别名，不影响按需连接。"); }
        return items;
    }
}
