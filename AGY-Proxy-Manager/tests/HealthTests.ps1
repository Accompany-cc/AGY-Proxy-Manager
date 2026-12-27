# Offline: import function definitions only, never execute either launcher entry point.
$ErrorActionPreference = 'Stop'
$root = Split-Path (Split-Path $PSScriptRoot)
foreach ($file in @('start-chinese-proxy.ps1', 'AGY-Proxy-Manager/src/SmartWorker.ps1')) {
    $errors = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile((Join-Path $root $file), [ref]$null, [ref]$errors)
    if ($errors) { throw $errors[0] }
    foreach ($fn in $ast.EndBlock.Statements) {
        if ($fn -is [Management.Automation.Language.FunctionDefinitionAst]) { . ([scriptblock]::Create($fn.Extent.Text)) }
    }
}
function Assert($condition, $label) {
    if (!$condition) { throw $label }
    Write-Host "PASS $label"
}
function Test-LocalPort { return $true }
function Write-Stage { }
function Invoke-Remote($device, $action) {
    if ($action -eq 'process') { return $processResponse }
    if ($action -eq 'precheck') { return @{ ExitCode = 0; Output = 'AGY:PORT FREE' } }
    if ($action -notin 'health','verify') { throw 'unexpected action' }
    return @{ ExitCode = 0; Output = $records }
}
function Start-Tunnel($device, $port) { $device.Tunnel = @{ Process = @{ HasExited = $false } }; $device.LocalPort = $port }
function Stop-Tunnel($device) { $device.Tunnel = $null }
$clock = [Diagnostics.Stopwatch]::StartNew()
$device = @{ Name = 'test'; Failures = 0; Attempts = 0 }
Start-Tunnel $device 29290
foreach ($healthMs in 60000,300000) {
    Set-HealthDeadline $device 0
    Assert (!(Test-HealthDue $device 29290 ($healthMs - 1))) "no early remote poll ($healthMs ms)"
    Assert (Test-HealthDue $device 29290 $healthMs) 'scheduled poll'
    Assert (Test-HealthDue $device 29291 1) 'port change wakes early'
    $device.Tunnel.Process.HasExited = $true
    Assert (Test-HealthDue $device 29290 1) 'process exit wakes early'
    $device.Tunnel.Process.HasExited = $false
}
$records = @('AGY:BIND LOOPBACK','AGY:CURL oauth2.googleapis.com 0 200 404')
Assert (!(Test-RemoteProxy $device)) 'OAuth alone is insufficient'
Update-TunnelHealth $device 29290
Set-HealthDeadline $device 0
Assert ($device.Failures -eq 1 -and $device.NextHealth -eq 10000) 'short retry after first failure'
Update-TunnelHealth $device 29290
Assert (!$device.Tunnel -and $device.Attempts -eq 1) 'reconnect also requires Code Assist'
$records += 'AGY:CURL daily-cloudcode-pa.googleapis.com 0 200 403'
$processResponse = @{ ExitCode = 0; Output = @('AGY:VERSION 123 2.43.1','AGY:INSTALLED 2.43.1','AGY:PROCESS 123 VERIFIED') }
$sample = (Update-TunnelHealth $device 29290 6>&1).ToString().Substring(11) | ConvertFrom-Json
Assert ($sample.Processes[0] -eq '123 VERIFIED 2.43.1' -and $sample.ApiStatus -eq $device.ApiStatus -and $device.Attempts -eq 0) 'recovery and process snapshot'
$processResponse = @{ ExitCode = 255; Output = @(); ErrorText = 'Host key verification failed' }
$sample = (Write-RemoteProcessStatus $device 6>&1).ToString().Substring(11) | ConvertFrom-Json
Assert ($sample.ErrorKind -eq 'Ssh' -and $sample.Error) 'structured fingerprint error'
$processResponse.ErrorText = 'Permission denied (publickey).'
$sample = (Write-RemoteProcessStatus $device 6>&1).ToString().Substring(11) | ConvertFrom-Json
Assert ($sample.ErrorKind -eq 'Ssh' -and $sample.Error.Contains('BatchMode')) 'structured public key error'
$records = @('AGY:BIND LOOPBACK','AGY:CURL daily-cloudcode-pa.googleapis.com 0 200 200','AGY:CURL oauth2.googleapis.com 0 407 000')
Assert (!(Test-RemoteProxy $device)) 'Code Assist alone is insufficient when OAuth is rejected'
