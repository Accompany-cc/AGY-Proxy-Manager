using System;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;

namespace AgyProxyManager;

public static class Entry
{
    internal const string PipeKey = "AGY_PROXY_SESSION_PIPE";
    public static string OpenSsh => Path.Combine(Environment.SystemDirectory, "OpenSSH", "ssh.exe");

    [STAThread]
    public static int Main(string[] args)
    {
        // Enter the SSH role before WPF initialization, including its single-instance mutex.
        var name = Environment.GetEnvironmentVariable(PipeKey);
        if (!string.IsNullOrEmpty(name)) return RunSsh(args, name).GetAwaiter().GetResult();
        if (args.Length != 0) return 255;
        var app = new App();
        app.InitializeComponent();
        return app.Run();
    }

    public static async Task<int> RunSsh(string[] args, string pipeName)
    {
        try
        {
            var target = SshTarget.FromArguments(args);
            if (target != null)
            {
                using var pipe = new NamedPipeClientStream(".", pipeName, PipeDirection.InOut,
                    PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly, System.Security.Principal.TokenImpersonationLevel.Identification);
                using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(100));
                await pipe.ConnectAsync(4000, timeout.Token);
                var payload = JsonSerializer.SerializeToUtf8Bytes(target);
                await pipe.WriteAsync(payload, timeout.Token);
                await pipe.WriteAsync(new byte[] { 10 }, timeout.Token);
                var answer = new byte[1];
                if (await pipe.ReadAsync(answer, timeout.Token) != 1 || answer[0] != 1)
                    throw new InvalidDataException("代理未就绪或授权已取消，请查看 AGY Proxy Manager 日志。");
            }
            return await Forward(args);
        }
        catch (Exception ex)
        {
            Console.Error.WriteLine("AGY Proxy Manager: " + (ex is InvalidDataException ? ex.Message : "SSH 入口不可用或等待超时，请检查管理器后重试。"));
            return 255;
        }
    }

    private static async Task<int> Forward(string[] args)
    {
        var info = new ProcessStartInfo(OpenSsh)
        {
            UseShellExecute = false, CreateNoWindow = true,
            RedirectStandardInput = true, RedirectStandardOutput = true, RedirectStandardError = true
        };
        info.Environment.Remove(PipeKey);
        info.Environment.Remove("ANTIGRAVITY_SSH_BIN");
        foreach (var arg in args) info.ArgumentList.Add(arg);
        using var ssh = Process.Start(info) ?? throw new IOException();
        // AGY streams bootstrap data and tunnel traffic; no text transcoding or protocol logs here.
        _ = Task.Run(async () =>
        {
            try { await Console.OpenStandardInput().CopyToAsync(ssh.StandardInput.BaseStream); }
            catch (IOException) { }
            finally { ssh.StandardInput.Close(); }
        });
        try
        {
            await Task.WhenAll(ssh.StandardOutput.BaseStream.CopyToAsync(Console.OpenStandardOutput()),
                ssh.StandardError.BaseStream.CopyToAsync(Console.OpenStandardError()), ssh.WaitForExitAsync());
            return ssh.ExitCode;
        }
        finally { if (!ssh.HasExited) ssh.Kill(); }
    }
}
