#Requires -Version 5.1
# Minimal headless offline acceptance for Ubuntu-built PipeServerTests.exe only.
# Windows PowerShell 5.1, ASCII. No GUI, candidate EXE, installer, AGY or real SSH.
# Caller creates a fresh %TEMP%\agy-offline-<32hex> folder containing ONLY this script
# and PipeServerTests.exe. The controller verifies SHA-256, starts the hidden watchdog
# first, and removes the exclusive folder only after self-created processes are verified
# gone. No product inputs are copied.
#   powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File <abs>\OfflineAcceptance.ps1 -TestExe <abs>\PipeServerTests.exe -ExpectedSha256 <sha256>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$TestExe,
    [Parameter(Mandatory = $true)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ExpectedSha256,
    [switch]$Watchdog
)
$ErrorActionPreference = 'Stop'
$DeadlineSeconds = 45
$FullSuiteSeconds = 20
$ExactSeconds = 6
$ExactRounds = 2
$ReadyWaitSeconds = 10
$ScriptFull = [IO.Path]::GetFullPath($PSCommandPath)
$RootFull = [IO.Path]::GetFullPath($PSScriptRoot)
$IdentityTest = 'identity::tests::identity_matrix'
$ConcurrencyTest = 'session::tests::win_pipe_tests::concurrent_pipe_requests_single_flight_and_identity_isolation'
$ReadyFile = Join-Path $RootFull 'wd.ready'
$StateFile = Join-Path $RootFull 'wd.child'
$RunStartTicks = [DateTime]::UtcNow.Ticks
$Utf8 = New-Object -TypeName System.Text.UTF8Encoding -ArgumentList $false

function Get-NormalizedPath([string]$Path) {
    $seps = [char[]]@([IO.Path]::DirectorySeparatorChar, [IO.Path]::AltDirectorySeparatorChar)
    return [IO.Path]::GetFullPath($Path).TrimEnd($seps)
}

function Test-OwnedRootPath([string]$Path) {
    try {
        $full = [IO.Path]::GetFullPath($Path)
        $parent = [IO.Path]::GetDirectoryName($full)
        if ([string]::IsNullOrEmpty($parent)) { return $false }
        if (-not [string]::Equals((Get-NormalizedPath $parent), (Get-NormalizedPath ([IO.Path]::GetTempPath())), [StringComparison]::OrdinalIgnoreCase)) { return $false }
        if ([IO.Path]::GetFileName($full) -notmatch '^agy-offline-[0-9a-f]{32}$') { return $false }
        $attrs = [IO.File]::GetAttributes($full)
        if (($attrs -band [IO.FileAttributes]::Directory) -eq 0) { return $false }
        if (($attrs -band [IO.FileAttributes]::ReparsePoint) -ne 0) { return $false }
        return $true
    } catch { return $false }
}

function Get-CheckedConfig {
    if (-not (Test-OwnedRootPath $RootFull)) { throw 'bad temp path' }
    $allowed = @('OfflineAcceptance.ps1', 'PipeServerTests.exe')
    if ($Watchdog) { $allowed += @('wd.ready', 'wd.child') }
    $names = @(Get-ChildItem -LiteralPath $RootFull -Force | ForEach-Object { $_.Name })
    foreach ($n in $names) {
        if ($allowed -notcontains $n) { throw 'unexpected file' }
        $item = Join-Path $RootFull $n
        $a = [IO.File]::GetAttributes($item)
        if (($a -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw 'reparse point' }
        if (($a -band [IO.FileAttributes]::Directory) -ne 0) { throw 'unexpected directory' }
    }
    $exe = [IO.Path]::GetFullPath($TestExe)
    $expectedExe = [IO.Path]::GetFullPath((Join-Path $RootFull 'PipeServerTests.exe'))
    if (-not [string]::Equals($exe, $expectedExe, [StringComparison]::OrdinalIgnoreCase)) { throw 'bad exe path' }
    if (-not [IO.File]::Exists($exe)) { throw 'missing exe' }
    if ((([IO.File]::GetAttributes($exe)) -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw 'reparse point' }
    if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant() -ne $ExpectedSha256.ToLowerInvariant()) { throw 'sha256 mismatch' }
    return [pscustomobject]@{ Root = $RootFull; Exe = $exe }
}

function Get-StartTicks([Diagnostics.Process]$Process) {
    if ($null -eq $Process) { return [long]0 }
    for ($i = 0; $i -lt 5; $i++) {
        try {
            $Process.Refresh()
            if ($Process.HasExited) { return [long]0 }
            $t = $Process.StartTime.ToUniversalTime().Ticks
            if ($t -gt 0) { return $t }
        } catch {
            try { if ($Process.HasExited) { return [long]0 } } catch { return [long]0 }
        }
        Start-Sleep -Milliseconds 10
    }
    return [long]0
}

function Stop-OwnedProcess([Diagnostics.Process]$Process, [int]$ProcessId, [long]$Ticks, [string]$Path, [string]$ExpectedArgs = '') {
    # Only a verified self-created process is killed: PID + start time + exact unique path (+ known args).
    if ($null -eq $Process) { return $true }
    try {
        if ($Process.Id -ne $ProcessId) { return $false }
        if ($Process.HasExited) { return $true }
        if ($Ticks -le 0) {
            $Ticks = Get-StartTicks $Process
            if ($Ticks -le 0) { return $false }
        }
        if ($Process.HasExited) { return $true }
        if ($Process.StartTime.ToUniversalTime().Ticks -ne $Ticks) { return $false }
        $full = [IO.Path]::GetFullPath($Path)
        if (-not [string]::Equals([IO.Path]::GetFullPath($Process.MainModule.FileName), $full, [StringComparison]::OrdinalIgnoreCase)) { return $false }
        if ($ExpectedArgs.Length -gt 0) {
            $si = $Process.StartInfo
            if ($null -ne $si -and -not [string]::IsNullOrEmpty($si.FileName)) {
                if (-not [string]::Equals([IO.Path]::GetFullPath($si.FileName), $full, [StringComparison]::OrdinalIgnoreCase)) { return $false }
                if (-not [string]::Equals($si.Arguments, $ExpectedArgs, [StringComparison]::Ordinal)) { return $false }
            }
        }
        try { $Process.Kill() } catch {
            try { if ($Process.HasExited) { return $true } } catch {}
            return $false
        }
        return $Process.WaitForExit(2000)
    } catch {
        try { if ($Process.HasExited) { return $true } } catch {}
        return $false
    }
}

function Stop-RecoveredTarget($Target, [string]$ExePath) {
    if ($null -eq $Target) { return $true }
    $p = $null
    try {
        try { $p = [Diagnostics.Process]::GetProcessById($Target.Id) }
        catch [System.ArgumentException] { return $true }
        catch { return $false }
        if ($p.HasExited) { return $true }
        if ($p.StartTime.ToUniversalTime().Ticks -ne $Target.Ticks) { return $true }
        $full = [IO.Path]::GetFullPath($ExePath)
        if (-not [string]::Equals([IO.Path]::GetFullPath($p.MainModule.FileName), $full, [StringComparison]::OrdinalIgnoreCase)) { return $true }
        return (Stop-OwnedProcess $p $Target.Id $Target.Ticks $ExePath)
    } catch {
        try { if ($null -ne $p -and $p.HasExited) { return $true } } catch {}
        return $false
    } finally {
        if ($null -ne $p) { try { $p.Dispose() } catch {} }
    }
}

function Read-StateTarget([string]$ExePath) {
    $fs = $null
    $sr = $null
    try {
        if (-not [IO.File]::Exists($StateFile)) { return $null }
        $fs = [IO.File]::Open($StateFile, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
        $sr = New-Object -TypeName IO.StreamReader -ArgumentList $fs, $Utf8
        $text = $sr.ReadToEnd()
        if ($null -eq $text) { return $null }
        $parts = $text.Trim().Split('|')
        if ($parts.Length -ne 3) { return $null }
        $cpid = 0
        $cticks = [long]0
        if (-not [int]::TryParse($parts[0], [ref]$cpid) -or -not [long]::TryParse($parts[1], [ref]$cticks) -or $cpid -le 0 -or $cticks -le 0) { return $null }
        $cpath = $null
        try { $cpath = [IO.Path]::GetFullPath($parts[2]) } catch { return $null }
        if (-not [string]::Equals($cpath, [IO.Path]::GetFullPath($ExePath), [StringComparison]::OrdinalIgnoreCase)) { return $null }
        return [pscustomobject]@{ Id = $cpid; Ticks = $cticks; Path = $cpath }
    } catch { return $null } finally {
        if ($null -ne $sr) { try { $sr.Dispose() } catch {} }
        if ($null -ne $fs) { try { $fs.Dispose() } catch {} }
    }
}

function Write-StateTarget([Diagnostics.Process]$Process, [long]$Ticks, [string]$Path) {
    $bytes = $Utf8.GetBytes(('{0}|{1}|{2}' -f $Process.Id, $Ticks, $Path))
    $last = $null
    for ($i = 0; $i -lt 50; $i++) {
        $fs = $null
        try {
            $fs = [IO.File]::Open($StateFile, [IO.FileMode]::Create, [IO.FileAccess]::Write, [IO.FileShare]::None)
            $fs.Write($bytes, 0, $bytes.Length)
            $fs.Flush($true)
            return
        } catch [IO.IOException] {
            $last = $_
            Start-Sleep -Milliseconds 10
        } finally {
            if ($null -ne $fs) { try { $fs.Dispose() } catch {} }
        }
    }
    throw $last
}

function Stop-StateChild([string]$ExePath) {
    $clean = $true
    $fullExe = [IO.Path]::GetFullPath($ExePath)
    $procName = [IO.Path]::GetFileNameWithoutExtension($fullExe)
    for ($pass = 0; $pass -lt 3; $pass++) {
        if ($pass -gt 0) { Start-Sleep -Milliseconds 100 }
        if ([IO.File]::Exists($StateFile)) {
            $target = Read-StateTarget $ExePath
            if ($null -ne $target) {
                try { if (-not (Stop-RecoveredTarget $target $ExePath)) { $clean = $false } } catch { $clean = $false }
            } else {
                # Present but unreadable/corrupt: never report cleanup success.
                $clean = $false
            }
        }
        # Recover a child that was started from this exclusive root but not yet registered,
        # or whose state file was missing/stale/corrupt. Verify exact path and start time.
        try {
            $scanNames = @($procName)
            if ($procName -notmatch '\.exe$') { $scanNames += ($procName + '.exe') }
            $procs = @()
            foreach ($sn in $scanNames) { $procs += @(Get-Process -Name $sn -ErrorAction SilentlyContinue) }
            foreach ($p in $procs) {
                if ($null -eq $p) { continue }
                try {
                    if ($p.HasExited) { continue }
                    $ticks = [long]0
                    $procPath = $null
                    for ($try = 0; $try -lt 5; $try++) {
                        try {
                            $ticks = $p.StartTime.ToUniversalTime().Ticks
                            $procPath = [IO.Path]::GetFullPath($p.MainModule.FileName)
                            break
                        } catch {
                            try { if ($p.HasExited) { break } } catch { break }
                            Start-Sleep -Milliseconds 50
                        }
                    }
                    if ($ticks -gt 0 -and $ticks -lt $RunStartTicks) { continue }
                    if ($null -eq $procPath -or $ticks -le 0) {
                        $exitedNow = $false
                        try { $exitedNow = $p.HasExited } catch {}
                        if (-not $exitedNow) { $clean = $false }
                        continue
                    }
                    if (-not [string]::Equals($procPath, $fullExe, [StringComparison]::OrdinalIgnoreCase)) { continue }
                    $procId = $p.Id
                    if (-not (Stop-OwnedProcess $p $procId $ticks $fullExe)) { $clean = $false }
                } catch { $clean = $false } finally {
                    if ($null -ne $p) { try { $p.Dispose() } catch {} }
                }
            }
        } catch {
            $clean = $false
        }
    }
    return $clean
}

function Get-SafeSummary([string]$Out, [string]$Err) {
    $picked = @()
    foreach ($line in (($Out + "`n" + $Err) -split "`r?`n")) {
        if ($line -match 'test result:|panicked at|assertion failed|^test .*FAILED|^\s*left:|^\s*right:') {
            $s = $line
            $s = $s -replace '[A-Za-z]:\\.*$', '<path>'
            $s = $s -replace '\\\\[^\r\n]*$', '<path>'
            $s = ($s -replace '[\x00-\x1f]+', ' ').Trim()
            if ($s.Length -gt 240) { $s = $s.Substring(0, 240) }
            $picked += $s
        }
    }
    $r = $picked -join ' | '
    if ($r.Length -gt 600) { $r = $r.Substring(0, 600) }
    return $r
}

function Test-SuiteResult($Result, [switch]$Exact) {
    if ($Result -is [string]) { $Result = [pscustomobject]@{ Out = $Result; Failed = $false; TimedOut = $false; Code = 0 } }
    if ($null -eq $Result -or $null -eq $Result.Out -or $Result.Failed -or $Result.TimedOut -or $Result.Code -ne 0) { return $false }
    $m = [regex]::Match($Result.Out, 'test result: ok\.\s+(\d+) passed;\s+0 failed;')
    if (-not $m.Success -or ($Exact -and $m.Groups[1].Value -ne '1') -or (-not $Exact -and [int]$m.Groups[1].Value -lt 2)) { return $false }
    $names = if ($Exact) { @($ConcurrencyTest) } else { @($IdentityTest, $ConcurrencyTest) }
    foreach ($n in $names) {
        if (-not [regex]::IsMatch($Result.Out, '(?m)^test ' + [regex]::Escape($n) + ' \.\.\. ok\r?$')) { return $false }
    }
    return $true
}

function Test-WatchdogOutput([string]$Text) {
    if ([string]::IsNullOrEmpty($Text)) { return $false }
    $parts = @($Text -csplit '(?m)^(?=(?:FULL_SUITE |CONCURRENCY_\d+ |ACCEPTANCE ))')
    if ($parts.Count -ne $ExactRounds + 3 -or $parts[0].Length -ne 0) { return $false }
    for ($i = 1; $i -le $ExactRounds + 1; $i++) {
        $name = if ($i -eq 1) { 'FULL_SUITE' } else { 'CONCURRENCY_' + ($i - 1) }
        if ($parts[$i] -cnotmatch ('^' + $name + ' PASS exit=0 timedOut=False\r?\n([\s\S]*)\z')) { return $false }
        if (-not (Test-SuiteResult $Matches[1] -Exact:($i -gt 1))) { return $false }
    }
    return ($parts[$ExactRounds + 2] -cmatch '^ACCEPTANCE PASS(?:\r?\n\s*)?\z')
}

function Get-RemainMs {
    if ($null -eq $script:WdTimer) { return 0 }
    $ms = [int](($DeadlineSeconds - $script:WdTimer.Elapsed.TotalSeconds) * 1000)
    if ($ms -lt 0) { return 0 }
    return $ms
}

function Invoke-Child([string]$ArgLine, [int]$MaxSeconds) {
    $remainMs = Get-RemainMs
    if ($remainMs -le 0) { return [pscustomobject]@{ Code = $null; TimedOut = $true; Failed = $true; Out = ''; Err = 'deadline exhausted' } }
    $timeoutMs = [Math]::Min($MaxSeconds * 1000, $remainMs)
    if ($timeoutMs -lt 1) { $timeoutMs = 1 }
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = $cfg.Exe
    $psi.Arguments = $ArgLine
    $psi.WorkingDirectory = $cfg.Root
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    foreach ($n in @('AGY_PROXY_SESSION_PIPE', 'ANTIGRAVITY_SSH_BIN', 'HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'NO_PROXY')) { [void]$psi.EnvironmentVariables.Remove($n) }
    foreach ($n in @('USERPROFILE', 'HOME', 'APPDATA', 'LOCALAPPDATA')) { $psi.EnvironmentVariables[$n] = $cfg.Root }
    $p = $null
    $ticks = [long]0
    $result = $null
    try {
        $p = [Diagnostics.Process]::Start($psi)
        if ($null -eq $p) { throw 'start failed' }
        $ticks = Get-StartTicks $p
        if ($ticks -le 0) {
            $startedExited = $false
            try { $startedExited = $p.HasExited } catch {}
            if (-not $startedExited) { throw 'missing start time' }
        }
        if ($ticks -gt 0) { Write-StateTarget $p $ticks $cfg.Exe }
        try { $p.StandardInput.Close() } catch {}
        $outTask = $p.StandardOutput.ReadToEndAsync()
        $errTask = $p.StandardError.ReadToEndAsync()
        $exited = $p.WaitForExit($timeoutMs)
        if (-not $exited -and -not (Stop-OwnedProcess $p $p.Id $ticks $cfg.Exe $ArgLine)) { throw 'timeout cleanup failed' }
        $code = $null
        try { if ($p.HasExited) { $code = $p.ExitCode } } catch {}
        $out = ''
        $waitMs = [Math]::Min(1000, (Get-RemainMs))
        if ($waitMs -gt 0) { try { if ($outTask.Wait($waitMs)) { $out = [string]$outTask.Result } } catch {} }
        $err = ''
        $waitMs = [Math]::Min(1000, (Get-RemainMs))
        if ($waitMs -gt 0) { try { if ($errTask.Wait($waitMs)) { $err = [string]$errTask.Result } } catch {} }
        $result = [pscustomobject]@{ Code = $code; TimedOut = (-not $exited); Failed = $false; Out = $out; Err = $err }
    } catch {
        $result = [pscustomobject]@{ Code = $null; TimedOut = $true; Failed = $true; Out = ''; Err = 'child-run-error' }
    } finally {
        $clean = $true
        if ($null -ne $p) {
            try { $clean = Stop-OwnedProcess $p $p.Id $ticks $cfg.Exe $ArgLine } catch { $clean = $false }
            try { $p.Dispose() } catch {}
        }
        if (-not $clean) { throw 'child cleanup failed' }
    }
    return $result
}

function Remove-OwnedRoot {
    $root = $RootFull
    try {
        if (-not (Test-OwnedRootPath $root)) { return $false }
        $allowed = @('OfflineAcceptance.ps1', 'PipeServerTests.exe', 'wd.ready', 'wd.child')
        $names = @(Get-ChildItem -LiteralPath $root -Force | ForEach-Object { $_.Name })
        foreach ($n in $names) {
            if ($allowed -notcontains $n) { return $false }
            $p = Join-Path $root $n
            $a = [IO.File]::GetAttributes($p)
            if (($a -band [IO.FileAttributes]::ReparsePoint) -ne 0) { return $false }
            if (($a -band [IO.FileAttributes]::Directory) -ne 0) { return $false }
        }
        foreach ($n in $names) {
            $p = Join-Path $root $n
            try { [IO.File]::Delete($p) } catch { return $false }
        }
        try { [IO.Directory]::SetCurrentDirectory([IO.Path]::GetTempPath()) } catch {}
        try { Set-Location -LiteralPath ([IO.Path]::GetTempPath()) -ErrorAction SilentlyContinue } catch {}
        for ($i = 0; $i -lt 10; $i++) {
            try {
                if ([IO.Directory]::GetFileSystemEntries($root).Length -ne 0) { return $false }
                [IO.Directory]::Delete($root, $false)
            } catch {}
            if (-not [IO.Directory]::Exists($root)) { return $true }
            Start-Sleep -Milliseconds 100
        }
        return $false
    } catch { return $false }
}

$script:WdTimer = [Diagnostics.Stopwatch]::StartNew()
try {
    $cfg = Get-CheckedConfig
} catch {
    if (-not $Watchdog) { [Console]::Out.WriteLine('ACCEPTANCE FAIL config') }
    exit 1
}

if ($Watchdog) {
    $ok = $false
    $cleanupOk = $true
    try {
        [IO.File]::WriteAllText($ReadyFile, [string]$PID, $Utf8)
        $full = Invoke-Child '--test-threads=1' $FullSuiteSeconds
        $fullPass = Test-SuiteResult $full
        Write-Output ('FULL_SUITE ' + $(if ($fullPass) { 'PASS' } else { 'FAIL' }) + ' exit=' + $full.Code + ' timedOut=' + $full.TimedOut)
        if ($fullPass) {
            Write-Output $full.Out
            $ok = $true
            for ($i = 1; $i -le $ExactRounds; $i++) {
                $one = Invoke-Child ($ConcurrencyTest + ' --exact --test-threads=1') $ExactSeconds
                $onePass = Test-SuiteResult $one -Exact
                Write-Output ('CONCURRENCY_' + $i + ' ' + $(if ($onePass) { 'PASS' } else { 'FAIL' }) + ' exit=' + $one.Code + ' timedOut=' + $one.TimedOut)
                if ($onePass) {
                    Write-Output $one.Out
                } else {
                    $s = Get-SafeSummary $one.Out $one.Err
                    if ($s.Length -gt 0) { Write-Output ('SUMMARY ' + $s) }
                    $ok = $false
                    break
                }
            }
        } else {
            $s = Get-SafeSummary $full.Out $full.Err
            if ($s.Length -gt 0) { Write-Output ('SUMMARY ' + $s) }
            $ok = $false
        }
    } catch {
        Write-Output 'SUITE_ERROR'
        $ok = $false
    } finally {
        try { if (-not (Stop-StateChild $cfg.Exe)) { $cleanupOk = $false } } catch { $cleanupOk = $false }
    }
    if ($ok -and $cleanupOk) { Write-Output 'ACCEPTANCE PASS'; exit 0 }
    if (-not $cleanupOk) { Write-Output 'CLEANUP FAIL' }
    Write-Output 'ACCEPTANCE FAIL'
    exit 1
}

$wd = $null
$wdTicks = [long]0
$wdOut = $null
$wdErr = $null
$psExe = ''
$argLine = ''
$outText = ''
$errText = ''
$wdCode = $null
$ready = $false
$stopped = $false
$fatal = $false
$clock = [Diagnostics.Stopwatch]::StartNew()
try {
    $selfProc = $null
    try {
        $selfProc = [Diagnostics.Process]::GetCurrentProcess()
        $psExe = $selfProc.MainModule.FileName
    } catch { $psExe = '' } finally {
        if ($null -ne $selfProc) { try { $selfProc.Dispose() } catch {} }
    }
    if ([string]::IsNullOrEmpty($psExe) -or -not [IO.File]::Exists($psExe)) {
        $psDir = $PSHOME
        if ([string]::IsNullOrEmpty($psDir)) { throw 'watchdog shell missing' }
        $psExe = Join-Path $psDir 'powershell.exe'
    }
    if (-not [IO.File]::Exists($psExe)) { throw 'watchdog shell missing' }
    if ([IO.Path]::GetFileName($psExe) -notmatch '^(powershell|pwsh)(\.exe)?$') { throw 'bad watchdog shell' }
    $argLine = '-NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -File "' + $ScriptFull +
        '" -Watchdog -TestExe "' + $cfg.Exe + '" -ExpectedSha256 ' + $ExpectedSha256.ToLowerInvariant()
    if ($PSVersionTable.PSEdition -eq 'Core' -and -not $IsWindows) { $argLine = $argLine -replace ' -WindowStyle Hidden', '' }
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = $psExe
    $psi.Arguments = $argLine
    $psi.WorkingDirectory = $cfg.Root
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $wd = [Diagnostics.Process]::Start($psi)
    if ($null -eq $wd) { throw 'watchdog start failed' }
    $wdTicks = Get-StartTicks $wd
    try { $wd.StandardInput.Close() } catch {}
    $wdOut = $wd.StandardOutput.ReadToEndAsync()
    $wdErr = $wd.StandardError.ReadToEndAsync()
    while ($clock.Elapsed.TotalSeconds -lt $ReadyWaitSeconds) {
        if ([IO.File]::Exists($ReadyFile)) {
            $readyText = ''
            for ($rt = 0; $rt -lt 5; $rt++) {
                try { $readyText = [IO.File]::ReadAllText($ReadyFile, $Utf8).Trim() } catch { $readyText = '' }
                if ($readyText.Length -gt 0) { break }
                Start-Sleep -Milliseconds 20
            }
            if ($readyText -eq [string]$wd.Id) { $ready = $true; break }
        }
        if ($wd.HasExited) { break }
        [void]$wd.WaitForExit(100)
    }
    if (-not $ready) {
        $stopped = $true
    } else {
        $hardSeconds = $DeadlineSeconds
        while (-not $wd.HasExited -and $clock.Elapsed.TotalSeconds -lt $hardSeconds) {
            $names = @(Get-ChildItem -LiteralPath $cfg.Root -Force | ForEach-Object { $_.Name })
            foreach ($n in $names) {
                if ($n -ne 'OfflineAcceptance.ps1' -and $n -ne 'PipeServerTests.exe' -and $n -ne 'wd.ready' -and $n -ne 'wd.child') { $stopped = $true; break }
                try {
                    $na = [IO.File]::GetAttributes((Join-Path $cfg.Root $n))
                    if (($na -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or ($na -band [IO.FileAttributes]::Directory) -ne 0) { $stopped = $true; break }
                } catch { $stopped = $true; break }
            }
            if ($stopped) { break }
            [void]$wd.WaitForExit(100)
        }
        if (-not $stopped -and -not $wd.HasExited) { $stopped = $true }
    }
} catch {
    $stopped = $true
} finally {
    if ($null -ne $wd) {
        try {
            $wdExited = $false
            try { $wdExited = $wd.HasExited } catch {}
            if ($stopped -or -not $wdExited) {
                if (-not (Stop-OwnedProcess $wd $wd.Id $wdTicks $psExe $argLine)) { $fatal = $true }
            }
        } catch { $fatal = $true }
    }
    try { if (-not (Stop-StateChild $cfg.Exe)) { $fatal = $true } } catch { $fatal = $true }
    if ($null -ne $wd) {
        $budget = [Diagnostics.Stopwatch]::StartNew()
        if ($null -ne $wdOut) { try { if ($wdOut.Wait(1000)) { $outText = [string]$wdOut.Result } } catch {} }
        $left = 2000 - [int]$budget.ElapsedMilliseconds
        if ($null -ne $wdErr -and $left -gt 0) { try { if ($wdErr.Wait($left)) { $errText = [string]$wdErr.Result } } catch {} }
        try { if ($wd.HasExited) { $wdCode = $wd.ExitCode } } catch {}
        try { $wd.Dispose() } catch {}
    }
}
if (-not $fatal) {
    if (-not (Remove-OwnedRoot)) { $fatal = $true }
}

$success = (-not $fatal) -and $ready -and (-not $stopped) -and ($wdCode -eq 0) -and (Test-WatchdogOutput $outText)
if ($success) {
    if ($outText.Length -gt 0) { [Console]::Out.Write($outText); [Console]::Out.Flush() }
    exit 0
}
$safe = @()
$haveSummary = $false
foreach ($l in ($outText -split "`r?`n")) {
    if ($l -match '^(FULL_SUITE (PASS|FAIL) exit=[0-9]* timedOut=(True|False)|CONCURRENCY_[0-9]+ (PASS|FAIL) exit=[0-9]* timedOut=(True|False)|SUITE_ERROR|CLEANUP FAIL)$') { $safe += $l }
    elseif ($l -match '^SUMMARY ') { $safe += $l; $haveSummary = $true }
}
if (-not $haveSummary) {
    $s = Get-SafeSummary ($outText + "`n" + $errText)
    if ($s.Length -gt 0) { $safe += ('SUMMARY ' + $s) }
}
foreach ($l in $safe) { [Console]::Out.WriteLine($l) }
[Console]::Out.WriteLine('ACCEPTANCE FAIL watchdogReady=' + $ready + ' stoppedByController=' + $stopped + ' cleanupFailed=' + $fatal + ' exit=' + $wdCode)
exit 1
