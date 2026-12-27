[CmdletBinding()]
param(
    [ValidateRange(0, 65535)]
    [int]$ProxyPort = 0,

    [ValidateSet(1, 5)]
    [int]$HealthMinutes = 5,
    [switch]$SmartWorker,
    [string]$AppPath = '',
    [ValidateSet('LOCAL', 'REMOTE', 'AUTO')]
    [string]$Mode = 'AUTO',
    [string]$RemoteConfig = '',
    [switch]$CheckOnly,
    [switch]$Diagnose,
    [switch]$TestRemote,
    [switch]$Cleanup
)

$ErrorActionPreference = 'Stop'
if ([Console]::IsOutputRedirected) { [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false) }
$healthMs = $HealthMinutes * 60000

function Test-LocalPort {
    param([int]$Port)
    $client = New-Object System.Net.Sockets.TcpClient
    try {
        $pending = $client.BeginConnect('127.0.0.1', $Port, $null, $null)
        if (-not $pending.AsyncWaitHandle.WaitOne(1500)) { return $false }
        $client.EndConnect($pending)
        return $client.Connected
    }
    catch { return $false }
    finally { $client.Close() }
}

function Write-Stage {
    param([string]$Stage, [string]$Message)
    Write-Host "[$Stage] $Message"
}

function Get-AuroraPort {
    if ($ProxyPort) { return $ProxyPort }
    try {
        $path = Join-Path $env:APPDATA 'Aurora Slim\box-settings.json'
        $config = Get-Content -LiteralPath $path -Raw -Encoding UTF8 | ConvertFrom-Json
        $port = 0
        if ([int]::TryParse([string]$config.inbound_settings.mixed_in.listen_port, [ref]$port) -and
            $port -ge 1 -and $port -le 65535) { return $port }
    }
    catch { }
    return 29290
}

function Resolve-Executable {
    param([string]$ExplicitPath, [string[]]$Candidates)
    if ($ExplicitPath) { $Candidates = @($ExplicitPath) }
    foreach ($path in $Candidates) {
        if (Test-Path -LiteralPath $path -PathType Leaf) { return (Get-Item -LiteralPath $path).FullName }
    }
}

function Test-HostName {
    param([string]$Name)
    return $Name -match '^[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,252}$'
}

function Get-RemoteHosts {
    if ($RemoteConfig) {
        try { $json = Get-Content -LiteralPath $RemoteConfig -Raw -Encoding UTF8 }
        catch { throw '无法读取 -RemoteConfig 指定的文件。' }
    }
    else {
        try { $manual = Get-Content -LiteralPath (Join-Path $PSScriptRoot '使用说明.txt') -Raw -Encoding UTF8 }
        catch { throw '无法读取使用说明.txt 中的远程主机配置。' }
        $sections = [regex]::Matches($manual, '(?ms)^\[REMOTE_HOSTS_JSON\][ \t]*\r?\n(.*?)^\[/REMOTE_HOSTS_JSON\][ \t]*\r?$')
        if ($sections.Count -ne 1) { throw '使用说明.txt 必须包含一段完整的 REMOTE_HOSTS_JSON 配置。' }
        $json = $sections[0].Groups[1].Value.Trim()
    }
    try { $config = ConvertFrom-Json -InputObject $json }
    catch { throw '无法解析远程主机配置，请检查 JSON 格式。' }
    if ($null -eq $config.Hosts) { throw '远程配置必须包含 Hosts 数组。' }
    $seen = @{}
    foreach ($item in $config.Hosts) {
        if ($item.Enabled -isnot [bool]) { throw '每台远程主机须显式设置布尔值 Enabled。' }
        if (-not $item.Enabled) { continue }
        if (-not (Test-HostName $item.Host) -or ($item.User -and $item.User -notmatch '^[a-zA-Z0-9_][a-zA-Z0-9_.-]*$')) {
            throw '远程配置包含无效的 SSH 主机名、别名或用户名。IPv6 主机请使用 SSH 别名。'
        }
        $sshPort = 0
        $remotePort = 0
        if (($null -ne $item.Port -and (-not [int]::TryParse([string]$item.Port, [ref]$sshPort) -or
            $sshPort -lt 1 -or $sshPort -gt 65535)) -or
            -not [int]::TryParse([string]$item.RemoteProxyPort, [ref]$remotePort) -or
            $remotePort -lt 1 -or $remotePort -gt 65535) { throw '远程配置包含无效的 SSH 或反向代理端口。' }
        if ($seen.ContainsKey($item.Host)) { throw '每个 SSH 主机或别名只能配置一次。' }
        $seen[$item.Host] = $true
        $target = @()
        if ($item.User) { $target += @('-l', [string]$item.User) }
        if ($sshPort) { $target += @('-p', [string]$sshPort) }
        $target += @('--', [string]$item.Host)
        [pscustomobject]@{
            Name = [string]$item.Host
            Target = $target
            RemotePort = $remotePort
            LocalPort = 0
            ResolvedName = ''
            Tunnel = $null
            Attempts = 0
            Failures = 0
            EnvStatus = ''
            NextHealth = 0L
            ApiStatus = '尚未检测'
        }
    }
}

function Initialize-Ssh {
    $override = $env:ANTIGRAVITY_SSH_BIN
    if ($override) {
        $script:sshExe = Resolve-Executable $override @()
        if (-not $script:sshExe -or [IO.Path]::GetExtension($script:sshExe) -ne '.exe') {
            throw 'ANTIGRAVITY_SSH_BIN 未指向可用的 OpenSSH EXE。'
        }
    }
    else {
        $ssh = Get-Command ssh.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $ssh) { throw '找不到 Windows OpenSSH 客户端 ssh.exe。' }
        $script:sshExe = $ssh.Source
    }
    $version = Invoke-Ssh @('-V') 5
    if ($version.ExitCode -ne 0 -or $version.ErrorText -notmatch 'OpenSSH') {
        throw 'SSH 客户端无法运行，或不是 OpenSSH。'
    }
    $agent = Get-Service -Name ssh-agent -ErrorAction SilentlyContinue
    $agentStatus = '未找到'
    if ($agent) { $agentStatus = [string]$agent.Status }
    $agentSocket = '未设置'
    if ($env:SSH_AUTH_SOCK) { $agentSocket = '已设置' }
    Write-Stage SSH "OpenSSH 可用，Windows SSH Agent $agentStatus，SSH_AUTH_SOCK $agentSocket。以非交互认证结果为准。"
    # Embed the POSIX helper so the launcher stays portable.
    $script:remoteScript = @'
# Read by OpenSSH on stdin. Output is a small protocol with no environment values.
set -eu
action=$1
port=$2
case "$port" in ''|*[!0-9]*) exit 2 ;; esac
[ "$port" -ge 1 ] && [ "$port" -le 65535 ] || exit 2
proxy=http://127.0.0.1:$port
bypass=localhost,127.0.0.1,::1
rc=$HOME/.bashrc
marker='# >>> AGY AURORA PROXY V2'
end='# <<< AGY AURORA PROXY V2'

login_shell() {
    entry=$(getent passwd "$(id -u)") || return 1
    shell=${entry##*:}
    [ "${shell##*/}" = bash ] && [ -x "$shell" ]
}

listeners() {
    ss -H -ltn "sport = :$port"
}

check_listener() {
    sockets=$(listeners) || { echo 'AGY:BIND UNKNOWN'; return 1; }
    if [ -z "$sockets" ]; then
        echo 'AGY:BIND MISSING'
        return 1
    fi
    if ! printf '%s\n' "$sockets" | awk -v addr="127.0.0.1:$port" '$4 != addr {bad=1} END {exit (bad || NR != 1)}'; then
        echo 'AGY:BIND UNSAFE'
        return 1
    fi
    echo 'AGY:BIND LOOPBACK'
}

probe_url() {
    domain=$1
    code=0
    result=$(LC_ALL=C curl -q -sS -I --noproxy '' --proxy "$proxy" \
        --connect-timeout 5 --max-time 15 -o /dev/null \
        -w '%{http_connect} %{http_code}' "https://$domain" 2>/dev/null) || code=$?
    printf 'AGY:CURL %s %s %s\n' "$domain" "$code" "$result"
}

probe_login() {
    phase=$1
    # Match the Bash environment reader in the 2.38.0 bootstrap. A startup
    # file may emit text, so the client accepts only the probe's fixed records.
    login_shell || { echo 'AGY:LOGIN UNSUPPORTED'; return; }
    check='
        matched=0; conflict=0
        for key in HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy NO_PROXY no_proxy; do
            expected=$1
            case "$key" in NO_PROXY|no_proxy) expected=$2 ;; esac
            value=$(printenv "$key") || continue
            if [ "$value" = "$expected" ]; then ((matched+=1)); else ((conflict+=1)); fi
        done
        if (( conflict )); then echo "AGY:LOGIN CONFLICT"
        elif (( matched == 8 )); then echo "AGY:LOGIN VERIFIED"
        else echo "AGY:LOGIN MISSING"; fi
    '
    if [ "$phase" = agy ]; then
        ANTIGRAVITY_RESOLVING_ENVIRONMENT=1 DISABLE_AUTO_UPDATE=true \
            ZSH_TMUX_AUTOSTARTED=true ZSH_TMUX_AUTOSTART=false \
            timeout 10 "$shell" -l -i -c "$check" bash "$proxy" "$bypass" </dev/null 2>/dev/null || :
    else
        # The actual AGY settings must not appear solely from this launcher's hook here.
        env -u ANTIGRAVITY_RESOLVING_ENVIRONMENT timeout 10 "$shell" -l -i -c "$check" bash "$proxy" "$bypass" </dev/null 2>/dev/null || :
    fi
}

emit_block() {
    endpoint=http://127.0.0.1:$1
    printf '%s %s\n' "$marker" "$1"
    printf '%s\n' 'if [ "${ANTIGRAVITY_RESOLVING_ENVIRONMENT-}" = 1 ] && [ -n "${SSH_CONNECTION-}" ] && [ "${SSH_TTY-}" = "" ] &&'
    for key in HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy NO_PROXY no_proxy; do
        value=$endpoint
        case "$key" in NO_PROXY|no_proxy) value=$bypass ;; esac
        printf '   [ "${%s-%s}" = "%s" ] &&\n' "$key" "$value" "$value"
    done
    # Add the exports only while a loopback listener is available.
    printf '   ss -H -ltn "sport = :%s" 2>/dev/null | awk '\''$4 != "127.0.0.1:%s" {bad=1} END {exit (bad || NR != 1)}'\''; then\n' "$1" "$1"
    for key in HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy NO_PROXY no_proxy; do
        value=$endpoint
        case "$key" in NO_PROXY|no_proxy) value=$bypass ;; esac
        printf '    export %s=%s\n' "$key" "$value"
    done
    printf 'fi\n%s\n' "$end"
}

edit_rc() (
    umask 077
    flock -x -w 5 9 || { echo 'AGY:CONFIG BUSY'; exit 1; }
    if [ -L "$rc" ] || [ ! -f "$rc" ] || [ ! -O "$rc" ] || [ "$(stat -c %h "$rc")" != 1 ]; then
        echo 'AGY:CONFIG UNSUPPORTED'
        exit 1
    fi
    block=$(mktemp "$HOME/.agy-aurora-block.XXXXXXXX")
    next=''
    trap 'rm -f -- "$block"; if [ -n "$next" ]; then rm -f -- "$next"; fi' EXIT
    next=$(mktemp "$HOME/.agy-aurora-rc.XXXXXXXX")
    first=$(head -n 1 "$rc")
    if grep -qFx "$end" "$rc" || grep -qF "$marker" "$rc"; then
        oldport=${first#"$marker "}
        case "$oldport" in ''|*[!0-9]*) echo 'AGY:CONFIG CONFLICT'; exit 1 ;; esac
        [ "$oldport" -ge 1 ] && [ "$oldport" -le 65535 ] || exit 1
        emit_block "$oldport" > "$block"
        count=$(wc -c < "$block")
        if ! cmp -s -n "$count" "$block" "$rc" ||
           [ "$(grep -cF "$marker" "$rc")" != 1 ] || [ "$(grep -cFx "$end" "$rc")" != 1 ]; then
            echo 'AGY:CONFIG CONFLICT'
            exit 1
        fi
        if [ "$action" = remove ] && [ "$port" != "$oldport" ]; then
            echo 'AGY:CONFIG CONFLICT'
            exit 1
        fi
        if [ "$action" = configure ]; then
            if [ "$port" = "$oldport" ]; then echo 'AGY:CONFIG PRESENT'; exit 0; fi
            # Replacing another active instance's port would break its next restart.
            [ -z "$(ss -H -ltn "sport = :$oldport")" ] || { echo 'AGY:CONFIG CONFLICT'; exit 1; }
            emit_block "$port" > "$next"
        fi
        tail -c "+$((count + 1))" "$rc" >> "$next"
    else
        if [ "$action" = remove ]; then echo 'AGY:CONFIG ABSENT'; exit 0; fi
        emit_block "$port" > "$next"
        cat "$rc" >> "$next"
    fi
    bash -n "$next" || { echo 'AGY:CONFIG SYNTAX'; exit 1; }
    backup=$(mktemp "$HOME/.bashrc.agy-aurora.XXXXXXXX")
    cat "$rc" > "$backup"
    chmod --reference="$rc" "$next"
    cmp -s "$backup" "$rc" || { echo 'AGY:CONFIG CONFLICT'; exit 1; }
    mv -fT -- "$next" "$rc"
    printf 'AGY:CONFIG %s %s\n' "$action" "${backup##*/}"
) 9< "$HOME"

check_processes() {
    found=0
    for dir in /proc/[0-9]*; do
        [ -O "$dir" ] || continue
        exe=$(readlink "$dir/exe" 2>/dev/null) || continue
        case "$exe" in
            "$HOME"/.antigravity-hub-server/bin/*/language_server|"$HOME"/.antigravity-hub-server/bin/*/'language_server (deleted)') ;;
            *) continue ;;
        esac
        found=1
        parent=${exe%/*}; version=${parent##*/}
        printf 'AGY:VERSION %s %s\n' "${dir##*/}" "${version%%-*}"
        state=$(awk -v RS='\0' -v p="$proxy" -v n="$bypass" '
            BEGIN {split("HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy NO_PROXY no_proxy", a, " ");
                   for (i in a) expected[a[i]]=(tolower(a[i])=="no_proxy" ? n : p)}
            {j=index($0,"="); k=substr($0,1,j-1);
             if (k in expected && substr($0,j+1)==expected[k]) seen[k]=1}
            END {for (k in seen) count++; if (count==8) print "VERIFIED"; else print "MISMATCH"}
        ' "$dir/environ" 2>/dev/null) || state=UNREADABLE
        printf 'AGY:PROCESS %s %s\n' "${dir##*/}" "$state"
    done
    if [ "$found" = 0 ]; then echo 'AGY:PROCESS NONE'; fi
}

check_oauth_log() {
    for log in "$HOME"/.antigravity-hub-server/data/ls-*.log; do
        [ -f "$log" ] && [ -r "$log" ] || continue
        tail -n 5000 "$log" | awk '
            /step=callback_received/ {callbacks++}
            /oauth2\.googleapis\.com\/token/ && /deadline exceeded|timed out|[Tt]imeout/ {timeouts++}
            /User location is not supported for the API|Your location is not eligible for this service/ {location++}
            END {
                printf "AGY:OAUTH %d %d\n", callbacks, timeouts
                if (location) printf "AGY:MODEL LOCATION %d\n", location
            }
        '
    done
}

case "$action" in
    precheck)
        [ "$(uname -s)" = Linux ] || exit 2
        echo 'AGY:AUTH OK'
        for tool in ss curl awk timeout flock getent; do
            command -v "$tool" >/dev/null || { echo "AGY:TOOL $tool"; exit 2; }
        done
        socket_list=$(listeners) || exit 2
        if [ -n "$socket_list" ]; then echo 'AGY:PORT IN_USE'; else echo 'AGY:PORT FREE'; fi
        ;;
    bind) check_listener ;;
    verify|health)
        check_listener || exit 2
        domains='oauth2.googleapis.com daily-cloudcode-pa.googleapis.com'
        if [ "$action" = verify ]; then domains="$domains accounts.google.com antigravity.google www.google.com"; fi
        for url in $domains; do
            probe_url "$url" &
        done
        wait
        ;;
    login) probe_login agy ;;
    ordinary) probe_login ordinary ;;
    configure|remove) edit_rc ;;
    process)
        for server in "$HOME"/.antigravity-hub-server/bin/*/language_server; do
            [ -x "$server" ] || continue
            parent=${server%/*}; version=${parent##*/}
            printf 'AGY:INSTALLED %s\n' "${version%%-*}"
        done
        check_processes ;;
    logs) check_oauth_log ;;
    *) exit 2 ;;
esac
'@
    $script:remoteScript = $script:remoteScript.Replace([string][char]13, '')
}

function Start-Ssh {
    param([string[]]$Arguments, [string]$InputText = '')
    $info = New-Object Diagnostics.ProcessStartInfo
    $info.FileName = $script:sshExe
    # ProcessStartInfo.Arguments uses Windows command-line quoting on both PS editions.
    $info.Arguments = ($Arguments | ForEach-Object {
        '"' + ($_ -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"'
    }) -join ' '
    $info.CreateNoWindow = $true
    $info.UseShellExecute = $false
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = [Diagnostics.Process]::Start($info)
    try {
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        $inputTask = $null
        if ($InputText) {
            $bytes = [Text.Encoding]::UTF8.GetBytes($InputText + [char]10)
            $inputTask = $process.StandardInput.BaseStream.WriteAsync($bytes, 0, $bytes.Length)
        }
        else { $process.StandardInput.Close() }
        return [pscustomobject]@{ Process = $process; Stdout = $stdout; Stderr = $stderr; InputTask = $inputTask }
    }
    catch {
        if (-not $process.HasExited) { $process.Kill() }
        $process.Dispose()
        throw '无法将检查脚本交给 OpenSSH。'
    }
}

function Stop-OwnedProcess {
    param($Process)
    if ($Process) {
        try {
            if (-not $Process.HasExited) {
                $Process.Kill()
                $null = $Process.WaitForExit(3000)
            }
        }
        finally { $Process.Dispose() }
    }
}

function Invoke-Ssh {
    param([string[]]$Arguments, [int]$Seconds, [string]$InputText = '')
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    $call = Start-Ssh $Arguments $InputText
    try {
        if ($call.InputTask) {
            try {
                if (-not $call.InputTask.Wait([Math]::Max(0, $Seconds * 1000 - [int]$deadline.ElapsedMilliseconds))) {
                    return [pscustomobject]@{ ExitCode = -1; Output = ''; ErrorText = '' }
                }
            }
            catch [AggregateException] {
                # ssh may exit before it reads stdin. Keep its stderr for the failure classifier.
            }
            $call.Process.StandardInput.Close()
        }
        if (-not $call.Process.WaitForExit([Math]::Max(0, $Seconds * 1000 - [int]$deadline.ElapsedMilliseconds)) -or
            -not $call.Stdout.Wait(1000) -or -not $call.Stderr.Wait(1000)) {
            return [pscustomobject]@{ ExitCode = -1; Output = ''; ErrorText = '' }
        }
        return [pscustomobject]@{
            ExitCode = $call.Process.ExitCode
            Output = $call.Stdout.Result
            ErrorText = $call.Stderr.Result
        }
    }
    finally { Stop-OwnedProcess $call.Process }
}

$sshOptions = @('-T', '-S', 'none', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=7',
    '-o', 'ConnectionAttempts=1', '-o', 'StrictHostKeyChecking=yes', '-o', 'UpdateHostKeys=no',
    '-o', 'ForwardAgent=no', '-o', 'ForwardX11=no', '-o', 'PermitLocalCommand=no',
    '-o', 'RemoteCommand=none', '-o', 'StdinNull=no', '-o', 'ForkAfterAuthentication=no',
    '-o', 'ServerAliveInterval=15', '-o', 'ServerAliveCountMax=3', '-o', 'LogLevel=ERROR')

function Invoke-Remote {
    param($HostEntry, [string]$Action, [int]$Seconds = 13)
    $result = Invoke-Ssh ($sshOptions + @('-o', 'ClearAllForwardings=yes') + $HostEntry.Target +
        @("sh -s -- $Action $($HostEntry.RemotePort)")) $Seconds $script:remoteScript
    $result.Output = @($result.Output -split '\r?\n' | Where-Object { $_ -cmatch '^AGY:' })
    return $result
}

function Get-SshFailure {
    param($Result)
    if ($Result.ExitCode -eq -1) { return 'SSH 检查超时' }
    switch -Regex ($Result.ErrorText) {
        'host key verification failed|host identification has changed|no .*host key is known' { return '主机指纹验证失败' }
        'permission denied \(' { return '公钥认证失败（BatchMode）' }
        'could not resolve hostname' { return 'SSH 主机名解析失败' }
        'remote port forwarding failed' { return 'SSH 反向转发申请失败（端口占用或转发受限）' }
        'connection refused|no route to host|timed out|network is unreachable|connect to host|connection closed|connection reset|kex_exchange_identification' { return 'SSH 主机或端口不可达，或连接提前关闭' }
        'bad configuration option|bad owner or permissions|could not open' { return 'OpenSSH 配置或权限错误' }
    }
    return "SSH 连接或远端检查未完成，退出码 $($Result.ExitCode)"
}

function Test-RemoteHost {
    param($HostEntry)
    $effective = Invoke-Ssh (@('-G') + $sshOptions + $HostEntry.Target) 9
    if ($effective.ExitCode -ne 0) { throw (Get-SshFailure $effective) }
    if ($effective.Output -match '(?m)^hostname ([^\r\n]+)') { $HostEntry.ResolvedName = $Matches[1] }
    if ($effective.Output -match '(?m)^clearallforwardings yes\r?$|^(?:localforward|remoteforward|dynamicforward) ') {
        throw '该 SSH 配置含转发规则或 ClearAllForwardings。请为启动器使用保留认证设置的独立 SSH 别名。'
    }
    $pre = Invoke-Remote $HostEntry precheck
    if ($pre.Output -contains 'AGY:AUTH OK') { Write-Stage SSH "$($HostEntry.Name) Authentication verified（Linux）" }
    if ($pre.ExitCode -ne 0) {
        $missing = @($pre.Output | Where-Object { $_ -cmatch '^AGY:TOOL (ss|curl|awk|timeout|flock|getent)$' })
        if ($missing) { throw "Ubuntu 缺少检查命令 $($missing[0].Substring(9))。" }
        throw (Get-SshFailure $pre)
    }
    return ($pre.Output -contains 'AGY:PORT FREE')
}

function New-TunnelJob {
    if (-not ('AgyAurora.SshJob' -as [type])) {
        $null = Add-Type -TypeDefinition @"
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace AgyAurora {
    public sealed class SshJob : IDisposable {
        [StructLayout(LayoutKind.Sequential)]
        private struct BasicLimits {
            public long ProcessTime, JobTime;
            public uint Flags;
            public UIntPtr MinWorkingSet, MaxWorkingSet;
            public uint ActiveProcessLimit;
            public UIntPtr Affinity;
            public uint Priority, Scheduling;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct IoCounters {
            public ulong ReadOps, WriteOps, OtherOps, ReadBytes, WriteBytes, OtherBytes;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct ExtendedLimits {
            public BasicLimits Basic;
            public IoCounters Io;
            public UIntPtr ProcessMemory, JobMemory, PeakProcessMemory, PeakJobMemory;
        }

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern SafeFileHandle CreateJobObject(IntPtr security, string name);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool SetInformationJobObject(SafeFileHandle job, int kind, ref ExtendedLimits info, int size);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool AssignProcessToJobObject(SafeFileHandle job, IntPtr process);

        private readonly SafeFileHandle handle;
        public SshJob() {
            handle = CreateJobObject(IntPtr.Zero, null);
            if (handle.IsInvalid) throw new Win32Exception();
            var limits = new ExtendedLimits();
            limits.Basic.Flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            if (!SetInformationJobObject(handle, 9, ref limits, Marshal.SizeOf(limits))) {
                var error = new Win32Exception();
                handle.Dispose();
                throw error;
            }
        }
        public void Add(Process process) {
            if (!AssignProcessToJobObject(handle, process.Handle)) throw new Win32Exception();
        }
        public void Dispose() { handle.Dispose(); }
    }
}
"@
    }
    return (New-Object AgyAurora.SshJob)
}

function Save-TunnelState {
    $items = @(
        foreach ($entry in $script:ownedHosts) {
            if ($entry.Tunnel -and -not $entry.Tunnel.Process.HasExited) {
                [ordered]@{
                    Host = $entry.Name
                    Pid = $entry.Tunnel.Process.Id
                    StartedUtc = $entry.Tunnel.Process.StartTime.ToUniversalTime().ToString('o')
                    LocalPort = $entry.LocalPort
                    RemotePort = $entry.RemotePort
                }
            }
        }
    )
    if ($items.Count -eq 0) {
        Remove-Item -LiteralPath $script:stateFile -ErrorAction SilentlyContinue
        return
    }
    $temp = "$($script:stateFile).$PID.tmp"
    try {
        [IO.File]::WriteAllText($temp, (ConvertTo-Json -InputObject $items))
        if ([IO.File]::Exists($script:stateFile)) { [IO.File]::Replace($temp, $script:stateFile, $null) }
        else { [IO.File]::Move($temp, $script:stateFile) }
    }
    finally { if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) } }
}

function Stop-Tunnel {
    param($HostEntry)
    if ($HostEntry.Tunnel) {
        Stop-OwnedProcess $HostEntry.Tunnel.Process
        $HostEntry.Tunnel = $null
        Save-TunnelState
    }
}

function Start-Tunnel {
    param($HostEntry, [int]$LocalPort)
    $map = "127.0.0.1:$($HostEntry.RemotePort):127.0.0.1:$LocalPort"
    $HostEntry.Tunnel = Start-Ssh ($sshOptions + @('-N', '-o', 'ExitOnForwardFailure=yes', '-R', $map) + $HostEntry.Target)
    try {
        $script:tunnelJob.Add($HostEntry.Tunnel.Process)
        $HostEntry.LocalPort = $LocalPort
        Save-TunnelState
        for ($attempt = 0; $attempt -lt 3; $attempt++) {
            if ($HostEntry.Tunnel.Process.WaitForExit(250)) {
                $err = ''
                if ($HostEntry.Tunnel.Stderr.Wait(500)) { $err = $HostEntry.Tunnel.Stderr.Result }
                throw (Get-SshFailure @{ ExitCode = $HostEntry.Tunnel.Process.ExitCode; ErrorText = $err })
            }
            $bound = Invoke-Remote $HostEntry bind
            if ($bound.Output -contains 'AGY:BIND UNSAFE') { throw 'sshd 将监听绑定到非回环地址，已撤销该转发。' }
            if ($bound.ExitCode -eq 0 -and $bound.Output -contains 'AGY:BIND LOOPBACK' -and
                -not $HostEntry.Tunnel.Process.WaitForExit(250)) {
                Write-Stage SSH "$($HostEntry.Name) Reverse tunnel established（127.0.0.1:$($HostEntry.RemotePort)，PID $($HostEntry.Tunnel.Process.Id)）"
                return
            }
        }
        throw 'SSH 反向转发建立失败，未确认远端回环监听。'
    }
    catch {
        Stop-Tunnel $HostEntry
        throw
    }
}

function Test-RemoteProxy {
    param($HostEntry, [switch]$Detailed)
    $action = 'health'
    if ($Detailed) { $action = 'verify' }
    $HostEntry.ApiStatus = '未通过'
    $probe = Invoke-Remote $HostEntry $action 27
    if ($probe.ExitCode -ne 0 -or $probe.Output -notcontains 'AGY:BIND LOOPBACK') {
        Write-Stage Remote "$($HostEntry.Name) 反向监听验证失败。"
        return $false
    }
    $reachable = @{}
    foreach ($row in $probe.Output) {
        if ($row -cnotmatch '^AGY:CURL (oauth2\.googleapis\.com|daily-cloudcode-pa\.googleapis\.com|accounts\.google\.com|antigravity\.google|www\.google\.com) (\d+) (\d{3}) (\d{3})$') { continue }
        $domain = $Matches[1]
        $exitCode, $connectCode, $httpCode = [int]$Matches[2], [int]$Matches[3], [int]$Matches[4]
        if ($connectCode -eq 407 -or $httpCode -eq 407) { $status = '代理认证失败（407）' }
        elseif ($exitCode -eq 0 -and $connectCode -eq 200 -and $httpCode -ge 200 -and $httpCode -le 599) {
            $status = "HTTP $httpCode"
            $reachable[$domain] = $true
        }
        elseif ($connectCode -ge 300) { $status = "代理 CONNECT 被拒绝（HTTP $connectCode）" }
        else {
            $status = switch ($exitCode) {
                { $_ -in 5,6 } { 'DNS 解析失败' }
                7 { 'TCP 连接失败' }
                28 { '网络连接超时' }
                { $_ -in 35,51,53,54,58,59,60,64,66,77,82,83,90,91 } { 'TLS 握手或证书验证失败' }
                default { "代理请求失败（curl $exitCode）" }
            }
        }
        if ($Detailed -or -not $reachable[$domain]) { Write-Stage Remote "$($HostEntry.Name) $domain $status" }
    }
    $oauthReachable = $reachable.ContainsKey('oauth2.googleapis.com')
    $modelReachable = $reachable.ContainsKey('daily-cloudcode-pa.googleapis.com')
    if ($oauthReachable -and $modelReachable) {
        $HostEntry.ApiStatus = 'OAuth 与 Code Assist 可达'
        if ($Detailed) { Write-Stage Remote "$($HostEntry.Name) OAuth 与 Code Assist 代理连接已验证（全部探测 $($reachable.Count)/5）。" }
        return $true
    }
    Write-Stage Remote "$($HostEntry.Name) OAuth 或 Code Assist 代理连接失败，请检查上面的 API 域名结果。"
    return $false
}

function Write-RemoteProcessStatus {
    param($HostEntry, [switch]$Force)
    $check = Invoke-Remote $HostEntry process
    $rows = @($check.Output | Where-Object { $_ -cmatch '^AGY:PROCESS (?:NONE|\d+ (?:VERIFIED|MISMATCH|UNREADABLE))$' })
    $status = $rows -join '|'
    if ($check.ExitCode -ne 0 -or -not $status) {
        if ($Force) { Write-Stage Remote "$($HostEntry.Name) 无法检查 AGY 进程环境。" }
        return
    }
    if (-not $Force -and $status -eq $HostEntry.EnvStatus) { return }
    $HostEntry.EnvStatus = $status
    foreach ($row in $rows) {
        if ($row -eq 'AGY:PROCESS NONE') { Write-Stage Remote "$($HostEntry.Name) 尚无 AGY Server 进程可验证。" }
        elseif ($row -match '^AGY:PROCESS (\d+) VERIFIED$') {
            Write-Stage Remote "$($HostEntry.Name) AGY environment verified（language_server PID $($Matches[1])）"
        }
        elseif ($row -match '^AGY:PROCESS (\d+) MISMATCH$') {
            Write-Stage Remote "$($HostEntry.Name) AGY PID $($Matches[1]) 代理环境未匹配。保存远端工作后，使用 AGY 的 Stop SSH Server… 并重新连接。"
        }
        else { Write-Stage Remote "$($HostEntry.Name) AGY 进程存在，当前无法读取其环境。" }
    }
}

function Set-RemoteEnvironment {
    param($HostEntry)
    $before = Invoke-Remote $HostEntry login 20
    if ($before.Output -contains 'AGY:LOGIN CONFLICT') { throw 'AGY 登录 shell 已有不同代理设置，保留现有配置。' }
    if ($before.Output -contains 'AGY:LOGIN VERIFIED') {
        Write-Stage Remote "$($HostEntry.Name) AGY 登录 shell 代理已验证。"
        return
    }
    if ($before.ExitCode -ne 0 -or $before.Output -notcontains 'AGY:LOGIN MISSING') {
        throw '无法验证 Bash 登录 shell 的环境，跳过写入。'
    }
    $edit = Invoke-Remote $HostEntry configure
    $backup = @($edit.Output | Where-Object { $_ -cmatch '^AGY:CONFIG configure \.bashrc\.agy-aurora\.[a-zA-Z0-9]+$' })
    if ($edit.ExitCode -ne 0 -or (-not $backup -and $edit.Output -notcontains 'AGY:CONFIG PRESENT')) {
        throw '无法安全更新 ~/.bashrc，请检查文件所有权、托管区块和端口。'
    }
    if ($backup) { Write-Stage Remote "$($HostEntry.Name) 已更新 ~/.bashrc，备份为 ~/$($backup[0].Split(' ')[2])。" }
    $after = Invoke-Remote $HostEntry login 20
    if ($after.ExitCode -ne 0 -or $after.Output -notcontains 'AGY:LOGIN VERIFIED') {
        if ($backup) {
            $undo = Invoke-Remote $HostEntry remove
            if ($undo.ExitCode -eq 0 -and ($undo.Output -match '^AGY:CONFIG remove ')) {
                Write-Stage Remote "$($HostEntry.Name) 已撤销登录 shell 未采集到的托管区块。"
            }
            else { Write-Stage Remote "$($HostEntry.Name) 自动撤销失败，可运行 --cleanup。" }
        }
        throw 'AGY 登录 shell 未获得全部八个变量，请检查 Bash 登录文件是否加载 ~/.bashrc。'
    }
    Write-Stage Remote "$($HostEntry.Name) AGY 登录 shell 代理已验证。"
}

function Update-TunnelHealth {
    param($HostEntry, [int]$CurrentPort)
    if ($HostEntry.Tunnel -and -not $HostEntry.Tunnel.Process.HasExited -and $HostEntry.LocalPort -eq $CurrentPort) {
        if (Test-LocalPort $CurrentPort) {
            if (Test-RemoteProxy $HostEntry) {
                $HostEntry.Failures = 0
                $HostEntry.Attempts = 0
                Write-RemoteProcessStatus $HostEntry
                return
            }
        }
        $HostEntry.Failures++
        if ($HostEntry.Failures -lt 2) { return }
    }
    if ($HostEntry.Tunnel) { Stop-Tunnel $HostEntry }
    if ($HostEntry.Attempts -ge 3) { return }
    $HostEntry.Attempts++
    Write-Stage SSH "$($HostEntry.Name) 隧道重连 $($HostEntry.Attempts)/3。"
    try {
        if (-not (Test-LocalPort $CurrentPort)) { throw 'Aurora 端口不可用' }
        $pre = Invoke-Remote $HostEntry precheck
        if ($pre.ExitCode -ne 0 -or $pre.Output -notcontains 'AGY:PORT FREE') { throw '主机不可达或远端端口仍在使用' }
        Start-Tunnel $HostEntry $CurrentPort
        if (-not (Test-RemoteProxy $HostEntry)) { throw '重连后的 OAuth 或 Code Assist 代理检查失败' }
        $HostEntry.Failures = 0
        $HostEntry.Attempts = 0
        Write-RemoteProcessStatus $HostEntry
    }
    catch {
        Stop-Tunnel $HostEntry
        Write-Stage SSH "$($HostEntry.Name) 重连未完成。$($_.Exception.Message)"
    }
}

function Test-HealthDue {
    param($HostEntry, [int]$CurrentPort, [long]$Now)
    if ($Now -ge $HostEntry.NextHealth) { return $true }
    if ($HostEntry.Failures -or !$HostEntry.Tunnel) { return $false }
    return ($HostEntry.Tunnel.Process.HasExited -or $HostEntry.LocalPort -ne $CurrentPort -or !(Test-LocalPort $CurrentPort))
}

function Set-HealthDeadline {
    param($HostEntry, [long]$Now)
    $delay = $healthMs
    if (($HostEntry.Failures -or !$HostEntry.Tunnel) -and $HostEntry.Attempts -lt 3) { $delay = 10000 }
    $HostEntry.NextHealth = $Now + $delay
}

if ($SmartWorker) {
    . (Join-Path $PSScriptRoot 'SmartWorker.ps1')
    return
}

$mutex = $null
$hasLock = $false
$script:tunnelJob = $null
$script:stateFile = $null
$script:ownedHosts = @()
$app = $null
$exitCode = 0
try {
    if (@($CheckOnly, $Diagnose, $TestRemote, $Cleanup).Where({ $_ }).Count -gt 1) {
        throw 'CheckOnly、Diagnose、TestRemote、Cleanup 只能选择一个。'
    }
    if (-not ($Diagnose -or $CheckOnly)) {
        $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        $mutex = New-Object Threading.Mutex($false, "Global\AntigravityAuroraLauncher-$sid")
        try { $hasLock = $mutex.WaitOne(0) }
        catch [Threading.AbandonedMutexException] { $hasLock = $true }
        if (-not $hasLock) {
            if ($Cleanup -or $TestRemote) { throw '已有启动器在运行，请先正常退出 AGY。' }
            Write-Stage AGY '启动器已在运行，将继续使用当前实例。'
            return
        }
    }
    if (-not ($Cleanup -or $TestRemote)) {
        $AppPath = Resolve-Executable $AppPath @(
            (Join-Path $env:LOCALAPPDATA 'Programs\antigravity\Antigravity.exe'),
            (Join-Path $env:USERPROFILE 'AppData\Local\Programs\antigravity\Antigravity.exe'),
            (Join-Path $env:ProgramFiles 'Antigravity\Antigravity.exe')
        )
        if ($AppPath) { Write-Stage AGY "找到 $AppPath" }
        elseif ($Diagnose) { Write-Stage AGY '未找到 Antigravity.exe。' }
        else { throw '找不到 Antigravity.exe，请检查安装位置。' }
        if (-not ($Diagnose -or $CheckOnly) -and (Get-Process -Name Antigravity -ErrorAction SilentlyContinue)) {
            throw 'Antigravity 仍在运行。请保存工作并完全退出（包括系统托盘）后重试。'
        }
    }
    $localPort = 0
    if (-not $Cleanup) {
        $localPort = Get-AuroraPort
        $available = Test-LocalPort $localPort
        if ($available) { Write-Stage Aurora "Proxy detected（127.0.0.1:$localPort，TCP 可连接）" }
        else {
            $message = "Aurora 本地端口 $localPort 无法连接。请先启动 Aurora 并确认混合代理已启用。"
            if ($Diagnose) { Write-Stage Aurora $message; $exitCode = 1 }
            else { throw $message }
        }
    }
    if ($CheckOnly) { return }

    $hosts = @()
    $readyHosts = @()
    if ($Mode -eq 'LOCAL' -and -not ($TestRemote -or $Cleanup)) {
        # Read host names for bypass rules without invoking SSH in LOCAL mode.
        try { $hosts = @(Get-RemoteHosts) }
        catch { Write-Stage AGY '无法读取远程主机名单，LOCAL 模式仅配置回环绕过。' }
    }
    if ($Mode -ne 'LOCAL' -or $TestRemote -or $Cleanup) {
        try {
            $hosts = @(Get-RemoteHosts)
            if (-not $hosts) { throw '没有已启用的远程主机。' }
            Initialize-Ssh
            if (-not ($Diagnose -or $Cleanup)) {
                $stateDir = Join-Path $env:LOCALAPPDATA 'AntigravityAuroraLauncher'
                $null = New-Item -ItemType Directory -Path $stateDir -Force
                $script:stateFile = Join-Path $stateDir 'tunnels.json'
                $script:tunnelJob = New-TunnelJob
                $script:ownedHosts = $hosts
                Save-TunnelState
            }
            foreach ($entry in $hosts) {
                try {
                    if ($Cleanup) {
                        $clean = Invoke-Remote $entry remove
                        if ($clean.ExitCode -ne 0 -or -not ($clean.Output -match '^AGY:CONFIG (?:remove \.bashrc\.agy-aurora\.[a-zA-Z0-9]+|ABSENT)$')) {
                            throw '清理失败。检查 SSH 连接及 ~/.bashrc 托管区块。'
                        }
                        Write-Stage Remote "$($entry.Name) 已确认托管区块不存在。"
                        continue
                    }
                    $portFree = Test-RemoteHost $entry
                    if ($Diagnose) {
                        if ($portFree) { Write-Stage SSH "$($entry.Name) 远端端口 $($entry.RemotePort) 可用。" }
                        else { Write-Stage SSH "$($entry.Name) 远端端口 $($entry.RemotePort) 正在监听。" }
                        Write-RemoteProcessStatus $entry -Force
                        $logs = Invoke-Remote $entry logs
                        foreach ($line in $logs.Output) {
                            if ($line -match '^AGY:OAUTH (\d+) (\d+)$') {
                                Write-Stage Remote "$($entry.Name) 最近日志回调事件 $($Matches[1])，Token 请求超时 $($Matches[2])。"
                            }
                            elseif ($line -match '^AGY:MODEL LOCATION (\d+)$') {
                                Write-Stage Remote "$($entry.Name) 最近日志记录 $($Matches[1]) 条 Google 模型地区不可用错误。请核对 Google Antigravity 支持地区与账号关联地区。"
                            }
                        }
                        continue
                    }
                    if (-not $portFree) { throw "远程端口 $($entry.RemotePort) 已被占用。" }
                    Start-Tunnel $entry $localPort
                    if (-not (Test-RemoteProxy $entry -Detailed)) { throw '远程 OAuth 或 Code Assist 代理检查未通过。' }
                    if (-not $TestRemote) { Set-RemoteEnvironment $entry }
                    Write-RemoteProcessStatus $entry -Force
                    $readyHosts += $entry
                }
                catch {
                    Stop-Tunnel $entry
                    Write-Stage Remote "$($entry.Name) $($_.Exception.Message)"
                    if ($Diagnose -or $Cleanup -or $TestRemote) { $exitCode = 1 }
                }
            }
        }
        catch {
            Write-Stage Remote $_.Exception.Message
            if ($Diagnose -or $Cleanup -or $TestRemote) { $exitCode = 1 }
        }
        if ($Diagnose -or $Cleanup -or $TestRemote) { exit $exitCode }
        if (-not $readyHosts) {
            if ($Mode -eq 'REMOTE') { throw 'REMOTE 模式没有通过检查的主机。' }
            Write-Stage AGY '远程准备未通过，继续使用 LOCAL 模式。'
        }
    }
    if ($Diagnose) { exit $exitCode }

    $proxy = "http://127.0.0.1:$localPort"
    $bypassHosts = @('localhost', '127.0.0.1', '::1')
    foreach ($entry in $hosts) {
        $bypassHosts += $entry.Name
        $address = $null
        if ((Test-HostName $entry.ResolvedName) -or
            [Net.IPAddress]::TryParse($entry.ResolvedName, [ref]$address)) { $bypassHosts += $entry.ResolvedName }
    }
    $bypassHosts = @($bypassHosts | Select-Object -Unique)
    $electronBypass = ($bypassHosts | ForEach-Object {
        if ($_ -match ':') { '[' + $_ + ']' } else { $_ }
    }) -join ';'
    $env:HTTP_PROXY = $proxy
    $env:HTTPS_PROXY = $proxy
    $env:ALL_PROXY = $proxy
    $env:NO_PROXY = $bypassHosts -join ','
    $launchArgs = @("--proxy-server=$proxy", "--proxy-bypass-list=$electronBypass")
    Write-Stage AGY 'Local proxy configured'
    $app = Start-Process -FilePath $AppPath -ArgumentList $launchArgs -WorkingDirectory (Split-Path -Parent $AppPath) -PassThru
    Write-Stage AGY "Application started（PID $($app.Id)）"
    $lastAuroraPort = $localPort
    $clock = [Diagnostics.Stopwatch]::StartNew()
    foreach ($entry in $readyHosts) { Set-HealthDeadline $entry 0 }
    while (-not $app.WaitForExit(5000)) {
        if (-not $readyHosts) { continue }
        $currentPort = Get-AuroraPort
        if ($currentPort -ne $lastAuroraPort) {
            Write-Stage Aurora "混合代理端口变为 $currentPort。SSH 隧道将更新，Windows AGY 需要保存工作并重新启动以更新其进程代理。"
            $lastAuroraPort = $currentPort
            foreach ($entry in $readyHosts) { $entry.Attempts = 0; $entry.NextHealth = 0 }
        }
        foreach ($entry in $readyHosts) {
            if ($app.HasExited) { break }
            if (Test-HealthDue $entry $currentPort $clock.ElapsedMilliseconds) {
                Update-TunnelHealth $entry $currentPort
                Set-HealthDeadline $entry $clock.ElapsedMilliseconds
            }
        }
    }
}
catch {
    Write-Stage Launcher $_.Exception.Message
    $exitCode = 1
}
finally {
    # The job object also closes tunnels if the console or launcher is terminated.
    if ($script:tunnelJob) { $script:tunnelJob.Dispose() }
    foreach ($entry in $script:ownedHosts) {
        if ($entry.Tunnel) {
            try { Stop-OwnedProcess $entry.Tunnel.Process } catch { }
            $entry.Tunnel = $null
        }
    }
    if ($script:stateFile) { Remove-Item -LiteralPath $script:stateFile -ErrorAction SilentlyContinue }
    if ($app) { $app.Dispose() }
    if ($hasLock) { $mutex.ReleaseMutex() }
    if ($mutex) { $mutex.Dispose() }
}
exit $exitCode
