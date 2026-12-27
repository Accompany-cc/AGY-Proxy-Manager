using AgyProxyManager;

internal static class RecoveryTests
{
    public static async Task Run(Action<bool, string> check)
    {
        var legacy = ConfigStore.Parse("{\"Hosts\":[]}");
        check(legacy.HealthMinutes == 5 && (legacy with { HealthMinutes = 1 }).Validate().HealthMinutes == 1, "health defaults and 1 minute option");
        try { (legacy with { HealthMinutes = 2 }).Validate(); throw new Exception("invalid interval accepted"); }
        catch (InvalidDataException) { }
        using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        var commands = new List<string>();
        var tunnel = new SmartSession.Tunnel(id => id is 1 or 2) { Send = s => { commands.Add(s); return true; } };
        tunnel.Online(1);
        check(await tunnel.WaitReadyAsync(deadline.Token), "initial online");
        tunnel.Offline();
        var waiting = Enumerable.Range(0, 16).Select(_ => tunnel.WaitReadyAsync(deadline.Token)).ToArray();
        tunnel.Offline();
        check(waiting.All(t => !t.IsCompleted), "offline requests wait, never bypass");
        using var timeout = new CancellationTokenSource();
        var impatient = tunnel.WaitReadyAsync(timeout.Token);
        timeout.Cancel();
        try { await impatient; throw new Exception("offline request not cancelled"); }
        catch (OperationCanceledException) { }
        tunnel.Online(2);
        check((await Task.WhenAll(waiting)).All(ok => ok), "all remaining requests resume after recovery");
        tunnel.Online(3);
        var afterExit = tunnel.WaitReadyAsync(deadline.Token);
        check(!afterExit.IsCompleted && commands.SequenceEqual(["recover"]), "dead process wakes worker");
        tunnel.Online(1);
        check(await afterExit, "recovered pid releases pending request");
        using var cancel = new CancellationTokenSource();
        var first = tunnel.RefreshAsync(cancel.Token);
        var old = commands.Last().Split(' ')[1];
        cancel.Cancel();
        try { await first; throw new Exception("refresh not cancelled"); }
        catch (OperationCanceledException) { }
        var next = tunnel.RefreshAsync(deadline.Token);
        var current = commands.Last().Split(' ')[1];
        tunnel.Acknowledge(old, "ok");
        check(!next.IsCompleted && old != current, "late refresh acknowledgement ignored");
        check((await tunnel.RefreshAsync(deadline.Token)).Contains("正在检查") && commands.Count == 3, "no duplicate refresh command");
        tunnel.Acknowledge(current, "offline");
        check((await next).Contains("未通过"), "offline refresh is not success");
        var last = tunnel.RefreshAsync(deadline.Token);
        tunnel.Offline();
        var blocked = tunnel.WaitReadyAsync(deadline.Token);
        tunnel.Stop();
        check(!await blocked && (await last).Contains("取消"), "exit cancels pending requests and refresh");
    }
}
