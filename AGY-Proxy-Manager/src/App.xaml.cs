using System;
using System.Threading;
using System.Windows;

namespace AgyProxyManager;

public partial class App : Application
{
    private Mutex? instance;

    protected override void OnStartup(StartupEventArgs e)
    {
        instance = new Mutex(false, @"Local\AGY.ProxyManager." + System.Security.Principal.WindowsIdentity.GetCurrent().User, out bool first);
        if (!first)
        {
            MessageBox.Show("已有管理器在运行。切换版本前，请保存工作、退出 AGY，再从托盘退出原管理器。", "AGY Proxy Manager 0.2.0");
            Shutdown();
            return;
        }
        base.OnStartup(e);
    }

    protected override void OnExit(ExitEventArgs e)
    {
        instance?.Dispose();
        base.OnExit(e);
    }
}
