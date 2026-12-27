# Dot-sourced by Launcher.ps1, sharing its validated parameters and remote helper.
$script:stateFile = Join-Path $PSScriptRoot 'smart-tunnel.json'
$script:tunnelJob = $null
$control = [IO.StreamReader]::new([Console]::OpenStandardInput())
$command = $control.ReadLineAsync()
$clock = [Diagnostics.Stopwatch]::StartNew()
$script:nextSample = [long]::MaxValue

# Both startup and Update-TunnelHealth call this. Send a complete snapshot even if nothing changed.
function Write-RemoteProcessStatus {
    param($HostEntry, [switch]$Force)
    $check = Invoke-Remote $HostEntry process
    $versions = @{}
    $installed = @()
    $rows = @()
    $errorText = $null
    foreach ($line in $check.Output) {
        if ($line -cmatch '^AGY:VERSION (\d+) (\d+\.\d+\.\d+)$') { $versions[$Matches[1]] = $Matches[2] }
        if ($line -cmatch '^AGY:INSTALLED (\d+\.\d+\.\d+)$') { $installed += $Matches[1] }
    }
    foreach ($line in $check.Output) {
        if ($line -cmatch '^AGY:PROCESS (\d+) (VERIFIED|MISMATCH|UNREADABLE)$') {
            $version = $versions[$Matches[1]]
            if (!$version) { $version = '?' }
            $rows += "$($Matches[1]) $($Matches[2]) $version"
        }
    }
    $errorKind = $null
    if ($check.ExitCode -ne 0) {
        $errorText = Get-SshFailure $check
        $errorKind = if ($check.ExitCode -in -1,255) { 'Ssh' } else { 'Probe' }
    }
    elseif (!$rows -and $check.Output -notcontains 'AGY:PROCESS NONE') {
        $errorText = '未收到有效的 AGY 进程状态。'
        $errorKind = 'Probe'
    }
    $data = @{ Processes = $rows; Installed = $installed; Error = $errorText; ErrorKind = $errorKind; ApiStatus = $HostEntry.ApiStatus }
    Write-Host ('AGY_SAMPLE ' + (ConvertTo-Json -InputObject $data -Compress))
    $script:sampleFailed = [bool]$errorText
    $script:nextSample = [long]::MaxValue
    # AGY starts the server after READY. Sample only the process while it starts or upgrades.
    if ($clock.Elapsed.TotalMinutes -lt 5 -and (!$rows -or $rows.Count -gt 1 -or ($env:AGY_DESKTOP_VERSION -and $versions.Values -notcontains $env:AGY_DESKTOP_VERSION))) {
        $script:nextSample = $clock.ElapsedMilliseconds + 15000
    }
}

$entry = $null
$exitCode = 0
try {
    $script:ownedHosts = @(Get-RemoteHosts)
    if ($script:ownedHosts.Count -ne 1) { throw '需要且仅需要一个 SSH 目标。' }
    $entry = $script:ownedHosts[0]
    $localPort = Get-AuroraPort
    if (-not $Diagnose -and -not (Test-LocalPort $localPort)) { throw '本机代理端口不可用。' }
    Initialize-Ssh
    if ($Diagnose) {
        Write-RemoteProcessStatus $entry
        return
    }
    Write-Host 'AGY_CONNECTING'
    if (-not (Test-RemoteHost $entry)) { throw "远端端口 $($entry.RemotePort) 已占用，未接管现有监听。" }
    $script:tunnelJob = New-TunnelJob
    Start-Tunnel $entry $localPort
    if (-not (Test-RemoteProxy $entry -Detailed)) { throw '远端 OAuth 或 Code Assist 代理检查未通过。' }
    if ($command.IsCompleted -and $null -eq $command.Result) { throw '管理器已退出。' }
    if ($CheckOnly) {
        $login = Invoke-Remote $entry login 20
        if ($login.ExitCode -ne 0 -or $login.Output -notcontains 'AGY:LOGIN VERIFIED') {
            throw '只读检查未找到已配置的登录环境，不写入远端。'
        }
    }
    else { Set-RemoteEnvironment $entry }
    if ($entry.Tunnel.Process.HasExited) { throw '隧道提前断开。' }
    Write-Host "AGY_READY $($entry.Tunnel.Process.Id) $localPort"
    Write-RemoteProcessStatus $entry -Force
    Set-HealthDeadline $entry $clock.ElapsedMilliseconds
    Write-Host "AGY_DETAIL 稳定期每 $HealthMinutes 分钟复查核心 API 和远端进程；Server 更新与重启由 AGY 管理。"
    while ($true) {
        $refreshId = $null
        $wake = $command.Wait(5000)
        if ($wake) {
            $request = $command.Result
            if ($null -eq $request) { break }
            $command = $control.ReadLineAsync()
            if ($request -match '^refresh ([0-9a-f]{32})$') { $refreshId = $Matches[1] }
            elseif ($request -ne 'recover') { continue }
        }
        $port = Get-AuroraPort
        if (!$wake -and !(Test-HealthDue $entry $port $clock.ElapsedMilliseconds)) {
            if ($entry.Tunnel -and !$entry.Failures -and $clock.ElapsedMilliseconds -ge $script:nextSample) {
                Write-RemoteProcessStatus $entry
            }
            continue
        }
        Update-TunnelHealth $entry $port
        Set-HealthDeadline $entry $clock.ElapsedMilliseconds
        $result = 'offline'
        if ($entry.Tunnel -and -not $entry.Tunnel.Process.HasExited -and $entry.Failures -eq 0) {
            Write-Host "AGY_READY $($entry.Tunnel.Process.Id) $port"
            $result = if ($script:sampleFailed) { 'failed' } else { 'ok' }
        } else {
            Write-Host 'AGY_OFFLINE'
        }
        if ($refreshId) { Write-Host "AGY_REFRESHED $refreshId $result" }
        if ($entry.Attempts -ge 3) { throw '隧道重试结束，请在 AGY 中再次连接。' }
    }
}
catch { Write-Host "AGY_ERROR $($_.Exception.Message)"; $exitCode = 1 }
finally {
    if ($script:tunnelJob) { $script:tunnelJob.Dispose() }
    if ($entry -and $entry.Tunnel) { Stop-OwnedProcess $entry.Tunnel.Process }
    $control.Dispose()
}
exit $exitCode
