using System;
using System.IO;
using System.Linq;
using System.Windows;
using Microsoft.Win32;

namespace AgyProxyManager;

public partial class Editor : Window
{
    public Settings Result { get; private set; }
    private readonly Device? original;
    private readonly bool options;

    public Editor(Settings settings, Device? device = null, bool options = false)
    {
        InitializeComponent();
        Result = settings;
        original = device;
        this.options = options;
        Title = options ? "启动设置" : device == null ? "添加 SSH 设备" : "编辑 SSH 设备";
        if (options)
        {
            DevicePanel.Visibility = Visibility.Collapsed;
            OptionsPanel.Visibility = Visibility.Visible;
            ProxyPort.Text = settings.ProxyPort == 0 ? "" : settings.ProxyPort.ToString();
            Executable.Text = settings.AppPath;
            HealthInterval.SelectedIndex = settings.HealthMinutes == 1 ? 1 : 0;
        }
        else if (device != null)
        {
            DeviceName.Text = device.Name;
            Host.Text = device.Host;
            User.Text = device.User;
            Port.Text = device.Port?.ToString();
            RemotePort.Text = device.RemoteProxyPort.ToString();
            EnabledBox.IsChecked = device.Enabled;
        }
        Loaded += (_, _) => (options ? ProxyPort : Host).Focus();
    }

    private void Browse(object sender, RoutedEventArgs e)
    {
        var file = new OpenFileDialog { Filter = "Antigravity|Antigravity.exe" };
        if (file.ShowDialog(this) == true) Executable.Text = file.FileName;
    }

    private static int ReadPort(string value) => int.TryParse(value, out var n) && n is > 0 and <= 65535
        ? n : throw new InvalidDataException("端口必须是 1 到 65535 之间的整数。");

    private void Save(object sender, RoutedEventArgs e)
    {
        try
        {
            if (options)
            {
                var path = Executable.Text.Trim();
                if (path.Length > 0 && !File.Exists(path)) throw new InvalidDataException("找不到选择的程序。");
                Result = (Result with { AppPath = path, HealthMinutes = HealthInterval.SelectedIndex == 1 ? 1 : 5, ProxyPort = string.IsNullOrWhiteSpace(ProxyPort.Text) ? 0 : ReadPort(ProxyPort.Text) }).Validate();
            }
            else
            {
                var next = new Device
                {
                    Name = DeviceName.Text.Trim(), Host = Host.Text.Trim(), User = User.Text.Trim(),
                    Port = string.IsNullOrWhiteSpace(Port.Text) ? null : ReadPort(Port.Text),
                    RemoteProxyPort = ReadPort(RemotePort.Text), Enabled = EnabledBox.IsChecked == true
                };
                var list = Result.Hosts.ToList();
                if (original == null) list.Add(next);
                else list[list.IndexOf(original)] = next;
                Result = (Result with { Hosts = list.ToArray() }).Validate();
            }
            DialogResult = true;
        }
        catch (InvalidDataException ex) { ErrorHint.Text = ex.Message; }
    }
}
