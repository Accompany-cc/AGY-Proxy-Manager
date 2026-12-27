using AgyProxyManager;
using System.Diagnostics;
using System.Net;
using System.Net.Sockets;
using System.Text.Json;

static void Check(bool ok, string label)
{
    if (!ok) throw new Exception("FAILED: " + label);
    Console.WriteLine("PASS " + label);
}

static ServerStatus SampleStatus(string client, string[] processes, string[] installed, int? tunnel = 1, string? error = null, string? kind = null)
    => ServerStatus.FromSample(JsonSerializer.Serialize(new ServerStatus.Sample(processes, installed, error, kind)), client, tunnel, tunnel == null ? null : 29290);

static void CheckStatusMatrix()
{
    var healthy = SampleStatus("2.43.1", ["100 VERIFIED 2.43.1"], ["2.43.1"]);
    Check(healthy.State == "环境已验证" && ServerStatus.IsHealthy(healthy.State) && healthy.Running == "2.43.1" && healthy.Summary == "Server 2.43.1", "matching running version + verified env");
    Check(SampleStatus("2.43.1", [], ["2.43.1"]).State == "等待远端服务", "installed version without running process");
    Check(SampleStatus("2.43.1", [], []).State == "等待安装", "fresh host without server");
    Check(SampleStatus("2.43.1", [], ["2.43.0"]).State == "等待更新", "old install without running process");
    Check(SampleStatus("2.43.1", [], ["2.44.0"]).State == "客户端较旧", "newer install without running process");
    Check(SampleStatus("2.43.1", ["100 VERIFIED 2.43.0"], ["2.43.0"]).State == "等待更新", "old running without new install");
    var restart = SampleStatus("2.43.1", ["100 VERIFIED 2.43.0"], ["2.43.0", "2.43.1"]);
    Check(restart.State == "等待重启" && ServerStatus.IsWarning(restart.State) && restart.Running == "2.43.0" && restart.Installed == "2.43.0, 2.43.1", "new install exists but old process still running");
    Check(SampleStatus("2.43.1", ["100 VERIFIED 2.43.0"], ["2.43.0", "2.44.0"]).State == "客户端较旧", "newer install while old process still running");
    Check(SampleStatus("2.43.1", ["100 VERIFIED 2.44.0"], ["2.44.0"]).State == "客户端较旧", "newer running than client");
    Check(SampleStatus("2.43.1", ["100 VERIFIED 2.43.0", "101 VERIFIED 2.43.1"], ["2.43.0", "2.43.1"]).State == "版本切换中", "multiple versions during switch");
    Check(SampleStatus("2.43.1", ["100 MISMATCH 2.43.1"], ["2.43.1"]).State == "需重连 AGY", "proxy environment mismatch");
    Check(SampleStatus("2.43.1", ["100 UNREADABLE 2.43.1"], ["2.43.1"]).State == "环境未知", "unreadable proxy environment");
    Check(SampleStatus("2.43.1", ["100 VERIFIED 2.43.1"], ["2.43.1"], null).State == "已断开", "running server without active tunnel");
    Check(SampleStatus("2.43.1", ["100 MISMATCH 2.43.1"], ["2.43.1"], null).State == "需重连 AGY", "old server and no tunnel");
    var probeFailure = SampleStatus("2.43.1", ["100 VERIFIED 2.43.1"], ["2.43.1"], error: "SSH 检查超时", kind: "Ssh");
    Check(probeFailure.State == "连接异常" && !ServerStatus.IsHealthy(probeFailure.State), "SSH probe failure is not a healthy state");
    foreach (var message in new[] { "主机指纹验证失败", "公钥认证失败（BatchMode）" })
    {
        var failure = SampleStatus("2.43.1", [], [], error: message, kind: "Ssh");
        Check(failure.State == "连接异常" && failure.Reason == message, "structured SSH diagnosis: " + message);
    }
    var mixed = SampleStatus("2.43.1", ["100 MISMATCH 2.43.0", "101 VERIFIED 2.43.1"], ["2.43.1"]) with { InstalledClient = "2.44.0" };
    var details = mixed.Details(new SshTarget("example", null, null).ToDevice());
    Check(mixed.ProxyMismatch && mixed.DisplayState.Contains("代理未匹配") && mixed.State == "版本切换中" &&
        details.Contains("本机安装版本：2.44.0") && details.Contains("会话启动版本：2.43.1"), "independent proxy warning and client versions");
    var otherFailure = SampleStatus("2.43.1", [], [], error: "未收到有效的 AGY 进程状态。");
    Check(otherFailure.State == "检测未完成" && !ServerStatus.IsHealthy(otherFailure.State), "malformed probe response is not healthy");
}

CheckStatusMatrix();
IdentityTests.Run(Check);
await RecoveryTests.Run(Check);

Check(SshTarget.FromArguments(["-V"]) == null && SshTarget.FromArguments(["-G", "test"]) == null, "local OpenSSH queries");
Check(SshTarget.FromArguments(["-T", "-o", "BatchMode=yes", "-oControlMaster=no", "-D", "127.0.0.1:4022", "-p2222", "--", "ubuntu@dev", "sh", "-s", "-p", "999"]) == new SshTarget("dev", "ubuntu", 2222), "destination only, no remote commands");
Check(SshTarget.FromArguments(["-l", "ubuntu", "-o", "Port=2022", "dev"]) == new SshTarget("dev", "ubuntu", 2022), "explicit user and port");
Check(SshTarget.Parse("ssh://ubuntu@host:22") == new SshTarget("host", "ubuntu", 22), "URI");
foreach (string[] bad in new string[][] { ["-F", "unrelated", "dev"], ["-oHostName=other", "dev"], ["--", "-oBad"], ["-p", "65536", "test"], ["xx;bad"] })
{
    try { SshTarget.FromArguments(bad); throw new Exception("unsafe destination accepted"); }
    catch (InvalidDataException) { }
}
Check(Discovery.Recent("""{"ssh.recentConnections":"[{\"host\":\"user@dev\"}]","ssh.recentHosts":["user@dev","dev2","-invalid"]}""").Distinct().Count() == 2, "AGY recent formats + deduplication");

var temp = Directory.CreateTempSubdirectory("AGY test ");
try
{
    var store = new ConfigStore(temp.FullName);
    var device = new Device { Host = "test-node", RemoteProxyPort = 17890, Enabled = true };
    var settings = new Settings { Hosts = [device] };
    store.Save(settings);
    var manual = Path.Combine(temp.FullName, "使用说明.txt");
    File.WriteAllText(manual, "说明\r\n[REMOTE_HOSTS_JSON]\r\n" + File.ReadAllText(store.FilePath) + "\r\n[/REMOTE_HOSTS_JSON]\r\n");
    Check(ConfigStore.Import(manual).Single() == device, "legacy import + optional SSH fields");
    var changed = device with { Name = "测试", Enabled = false, User = "ubuntu", Port = 2222 };
    store.Save(settings with { Hosts = [changed] });
    Check(store.Load().Hosts.Single() == changed, "device update + disable");
    Check(ConfigStore.Import(store.FilePath + ".bak").Single() == device, "backup");
    foreach (var invalid in new[] { device with { Host = "-oFoo" }, device with { Host = "TEST-node" },
        device with { Host = "other", Port = 65536 }, device with { Host = "other", RemoteProxyPort = 0 } })
    {
        try { store.Save(settings with { Hosts = [device, invalid] }); throw new Exception("invalid input accepted"); }
        catch (InvalidDataException) { }
    }
    Check(store.Load().Hosts.Single() == changed, "reject invalid devices without overwriting");
    store.Save(settings with { Hosts = [] });
    Check(store.Load().Hosts.Length == 0, "delete last device");

    if (args is ["--core"]) return;
    using var listener = new TcpListener(IPAddress.Loopback, 0);
    listener.Start();
    var port = ((IPEndPoint)listener.LocalEndpoint).Port;
    var placeholder = Path.Combine(temp.FullName, "Antigravity.exe");
    File.WriteAllText(placeholder, "");
    var lines = new List<string>();
    var code = await Launcher.RunAsync(settings with { AppPath = placeholder, ProxyPort = port }, Operation.CheckOnly, lines.Add);
    var missing = Path.Combine(temp.FullName, "missing", "Antigravity.exe");
    var failure = await Launcher.RunAsync(settings with { AppPath = missing, ProxyPort = port }, Operation.CheckOnly, _ => { });
    Check(failure != 0, "invalid explicit path never starts another installation");
    Check(code == 0 && lines.Any(line => line.Contains("找到")) && lines.Any(line => line.Contains($"127.0.0.1:{port}")), "embedded script + UTF-8 + port override");
}
finally { temp.Delete(true); }

if (args is ["--beta", var executable])
{
    var recent = Discovery.Read(Console.WriteLine);
    Console.WriteLine($"Discovered {recent.Count} entries without connecting");
    using var unavailable = new Socket(AddressFamily.InterNetwork, SocketType.Stream, ProtocolType.Tcp);
    unavailable.Bind(new IPEndPoint(IPAddress.Loopback, 0)); // Reserve but do not listen.
    var device = new Device { Host = "127.0.0.1", User = "user", Port = 2222, RemoteProxyPort = 17890, Enabled = true };
    var unrelated = new Device { Host = "unrelated.example.invalid", User = "testuser", Port = 22, RemoteProxyPort = 17890, Enabled = true };
    var settings = new Settings { Mode = "SMART", Hosts = [device, unrelated], ProxyPort = ((IPEndPoint)unavailable.LocalEndPoint!).Port };
    var states = new List<string>();
    var logs = new List<string>();
    int requests = 0;
    object gate = new();
    await using var session = new SmartSession(settings, d => ++requests > 1 && d.Host == "127.0.0.1",
        (_, report) => { lock (gate) states.Add(report.State); }, line => { lock (gate) logs.Add(line); Console.WriteLine(line); },
        clientVersionOverride: "2.43.1");
    await session.StartAsync();
    var started = Stopwatch.StartNew();
    await session.RefreshAsync();
    Check(started.ElapsedMilliseconds < 1500 && requests == 0 && session.Report(new SshTarget(device.Host, device.User, device.Port)) == null,
        "refresh does not contact unapproved/history hosts");
    async Task<(int Code, string Output, string Error)> Invoke(params string[] parameters)
    {
        var info = new ProcessStartInfo(Path.GetFullPath(executable))
        {
            CreateNoWindow = true, UseShellExecute = false, RedirectStandardInput = true,
            RedirectStandardOutput = true, RedirectStandardError = true
        };
        info.Environment["AGY_PROXY_SESSION_PIPE"] = session.PipeName;
        foreach (var parameter in parameters) info.ArgumentList.Add(parameter);
        using var child = Process.Start(info)!;
        child.StandardInput.Close();
        var stdout = child.StandardOutput.ReadToEndAsync();
        var stderr = child.StandardError.ReadToEndAsync();
        try { await child.WaitForExitAsync().WaitAsync(TimeSpan.FromSeconds(20)); }
        finally { if (!child.HasExited) child.Kill(true); }
        return (child.ExitCode, await stdout, await stderr);
    }
    var version = await Invoke("-V");
    Check(version.Code == 0 && version.Error.Contains("OpenSSH") && requests == 0, "published EXE forwards stderr");
    var query = await Invoke("-G", "-T", "-p", "2202", "--", "localhost");
    Check(query.Code == 0 && query.Output.Contains("port 2202") && requests == 0, "config query without authorization");
    var target = new SshTarget("127.0.0.1", "user", 2222);
    var denied = await Invoke("-T", "-p", "2222", "--", "user@127.0.0.1", "private-command");
    Check(denied.Code == 255 && denied.Output.Length == 0 && states.Contains("未授权") && requests == 1, "denied request never starts SSH");
    var deniedReport = session.Report(target);
    await session.RefreshAsync();
    Check(requests == 1 && ReferenceEquals(deniedReport, session.Report(target)), "refresh never retries a denied host");
    var failed = await Invoke("-T", "-p", "2222", "--", "user@127.0.0.1", "private-command");
    Check(failed.Code == 255 && requests == 2 && session.Report(target)!.State == "连接异常" && logs.Any(x => x.Contains("本机代理端口不可用")) &&
        !logs.Any(x => x.Contains("private-command")), "unavailable proxy blocks connection without command logging");
}

if (args is ["--verify-live", var program, var address, .. var extra])
{
    Device device;
    Settings settings;
    if (extra.Length >= 2)
    {
        device = new Device { Host = address, User = extra[0], Port = int.Parse(extra[1]), RemoteProxyPort = 17890, Enabled = true };
        settings = new Settings { Hosts = [device], Mode = "SMART" };
    }
    else
    {
        settings = new ConfigStore(ConfigStore.Home).Load();
        device = settings.Hosts.Single(d => d.Enabled && d.Host == address);
    }
    var target = new SshTarget(device.Host, device.User, device.Port);
    int approvals = 0;
    await using var session = new SmartSession(settings, d =>
        d.Address == target.ToDevice().Address && ++approvals == 1, (_, report) => Console.WriteLine(report.State + ": " + report.Details(target.ToDevice())), Console.WriteLine,
        allowRemoteEdits: false);
    await session.StartAsync();
    for (int attempt = 0; attempt < 2; attempt++)
    {
        var start = new ProcessStartInfo(Path.GetFullPath(program))
        {
            UseShellExecute = false, CreateNoWindow = true, RedirectStandardInput = true,
            RedirectStandardOutput = true, RedirectStandardError = true
        };
        start.Environment["AGY_PROXY_SESSION_PIPE"] = session.PipeName;
        foreach (var arg in new[] { "-T", "-o", "BatchMode=yes", "-o", "ClearAllForwardings=yes", "-o", "StrictHostKeyChecking=yes", "-o", "UpdateHostKeys=no", "-o", "PermitLocalCommand=no", "-o", "ForwardAgent=no", "-o", "RemoteCommand=none", "-o", "ConnectTimeout=6" })
            start.ArgumentList.Add(arg);
        if (device.Port != null) { start.ArgumentList.Add("-p"); start.ArgumentList.Add(device.Port.ToString()!); }
        start.ArgumentList.Add("--");
        start.ArgumentList.Add(string.IsNullOrEmpty(device.User) ? device.Host : device.User + "@" + device.Host);
        start.ArgumentList.Add("sh -s");
        using var child = Process.Start(start)!;
        var stdout = child.StandardOutput.ReadToEndAsync();
        var stderr = child.StandardError.ReadToEndAsync();
        await child.StandardInput.WriteAsync("printf 'AGY_READ_ONLY_OK'; exit 17\n");
        child.StandardInput.Close();
        try { await child.WaitForExitAsync().WaitAsync(TimeSpan.FromSeconds(100)); }
        finally { if (!child.HasExited) child.Kill(true); }
        if (child.ExitCode != 17) Console.WriteLine(await stderr);
        Check(child.ExitCode == 17 && await stdout == "AGY_READ_ONLY_OK" && approvals == 1,
            attempt == 0 ? "live tunnel + SSH stdin/stdout/exit code" : "live session reuses the same tunnel");
        if (attempt == 0)
        {
            await session.RefreshAsync();
            var r = session.Report(target);
            Console.WriteLine(r?.Details(target.ToDevice()));
            Check(r != null && r.Checked > DateTimeOffset.Now.AddSeconds(-2) && r.State != "等待连接", "manual refresh revisits authorized tunnel");
        }
    }
}

if (args is ["--diagnose", var host])
{
    var config = new ConfigStore(ConfigStore.Home).Load();
    var target = config.Hosts.Single(d => d.Host == host && d.Enabled);
    var result = await Launcher.RunAsync(config with { Mode = "AUTO", Hosts = [target] }, Operation.Diagnose, Console.WriteLine);
    Check(result == 0, "read-only remote diagnostics");
}
