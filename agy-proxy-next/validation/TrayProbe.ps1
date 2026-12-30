#Requires -Version 5.1
param([ValidateSet('gui','repeat','continuity')][string]$Mode='gui',[ValidateRange(1,1000)][int]$Rounds=5)
$ErrorActionPreference='Stop'
Set-Location $PSScriptRoot
if ($env:AGY_PROXY_SESSION_PIPE -or (Get-Process agy-proxy-manager -ErrorAction SilentlyContinue)) {throw 'Candidate manager already running or session environment present'}
Add-Type -AssemblyName System.Windows.Forms,System.Drawing
$asm=[Windows.Forms.Control].Assembly
$native=$asm.GetType('System.Windows.Forms.UnsafeNativeMethods')
$flags=[Reflection.BindingFlags]'Static,NonPublic,Public'
$rect=$asm.GetType('System.Windows.Forms.NativeMethods+RECT')
$exists=$native.GetMethod('IsWindow',$flags)
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes,WindowsBase
$ae=[Windows.Automation.AutomationElement]
$ds=[Windows.Automation.TreeScope]::Descendants
$buttons=[Windows.Automation.PropertyCondition]::new($ae::ControlTypeProperty,[Windows.Automation.ControlType]::Button)
$invoke=[Windows.Automation.InvokePattern]::Pattern

function Tree($p) {
    $all=@(Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId,Name)
    $ids=@($p.Id)
    do {
        $kids=@($all | Where-Object { $_.ParentProcessId -in $ids -and $_.ProcessId -notin $ids } | ForEach-Object ProcessId)
        $ids+=$kids
    } while($kids.Count)
    $items=@(Get-Process -Id $ids -ErrorAction SilentlyContinue)
    if ($p.HasExited) {throw 'Core exited'}
    $p.Refresh()
    [pscustomobject]@{
        ids=@($items.Id); processes=$items.Count; webviews=@($items|Where-Object ProcessName -eq msedgewebview2).Count
        privateMiB=[math]::Round(($items|Measure-Object PrivateMemorySize64 -Sum).Sum/1MB,2)
        workingSetMiB=[math]::Round(($items|Measure-Object WorkingSet64 -Sum).Sum/1MB,2)
        cpuMs=[math]::Round(($items|ForEach-Object {$_.TotalProcessorTime.TotalMilliseconds}|Measure-Object -Sum).Sum,2)
        coreMiB=[math]::Round($p.PrivateMemorySize64/1MB,2); handles=$p.HandleCount; threads=$p.Threads.Count
    }
}
function Main($p) {
    $p.Refresh()
    if($p.HasExited){throw 'Core exited'}
    $p.MainWindowTitle -eq 'AGY Proxy Manager' -and $p.MainWindowHandle -ne [IntPtr]::Zero
}
function Ready($p,$timer) {
    $shown=$null
    while($timer.ElapsedMilliseconds -lt 15000){
        if(Main $p){
            if($null -eq $shown){$shown=$timer.ElapsedMilliseconds}
            $win=$ae::FromHandle($p.MainWindowHandle)
            $action=$win.FindAll($ds,$buttons) | Where-Object {$_.Current.IsEnabled -and $_.Current.Name -eq [regex]::Unescape('\u6536\u8d77\u5230\u6258\u76d8')} | Select-Object -First 1
            if($action){return [pscustomobject]@{shownMs=$shown;readyMs=$timer.ElapsedMilliseconds;hwnd=$p.MainWindowHandle.ToInt64();button=$action}}
        }
        Start-Sleep -Milliseconds 15
    }
    throw 'No usable React window'
}
function FindIcon {
    foreach($cls in 'Shell_TrayWnd','TopLevelWindowForOverflowXamlIsland','NotifyIconOverflowWindow'){
        $shell=$ae::RootElement.FindFirst([Windows.Automation.TreeScope]::Children,[Windows.Automation.PropertyCondition]::new($ae::ClassNameProperty,$cls))
        if($shell){
            $icon=$shell.FindAll($ds,[Windows.Automation.Condition]::TrueCondition)|Where-Object {$_.Current.Name -like 'AGY Proxy Manager *'}|Select-Object -First 1
            if($icon){return $icon}
        }
    }
}
function TrayIcon {
    $icon=FindIcon
    if(!$icon){
        $tb=$ae::RootElement.FindFirst([Windows.Automation.TreeScope]::Children,[Windows.Automation.PropertyCondition]::new($ae::ClassNameProperty,'Shell_TrayWnd'))
        $overflow=$tb.FindAll($ds,[Windows.Automation.Condition]::TrueCondition)|Where-Object {$_.Current.Name -match '\u663e\u793a\u9690\u85cf\u7684?\u56fe\u6807|Show hidden icons|\u9690\u85cf\u7684\u56fe\u6807\u83dc\u5355'}|Select-Object -First 1
        if($overflow){$overflow.GetCurrentPattern($invoke).Invoke(); Start-Sleep -Milliseconds 450; $icon=FindIcon}
    }
    if(!$icon){throw 'No notification icon'}
    $icon
}
function RectOf($h) {
    $a=@($h,[Activator]::CreateInstance($rect))
    if(!$native.GetMethod('GetWindowRect',$flags).Invoke($null,$a)){throw 'Window rect'}
    $a[1]
}
function Finish($p,$exe) {
    if(!$p.HasExited){
        if(!(Main $p)){
            $s=Start-Process $exe -PassThru
            if(!$s.WaitForExit(5000)){throw 'Second instance did not exit'}
            for($i=0;$i -lt 100 -and !(Main $p);$i++){Start-Sleep -Milliseconds 80}
        }
        if(!(Main $p) -or !$p.CloseMainWindow() -or !$p.WaitForExit(6000)){throw 'Clean exit failed'}
    }
    if($p.ExitCode -ne 0){throw "Exit code $($p.ExitCode)"}
    Start-Sleep -Milliseconds 750
    if(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'"|Where-Object {$_.CommandLine -like '*dev.agyproxy.manager.v3\EBWebView*'}){throw 'WebView still active after exit'}
}
function Record($row){
    $line=$row|ConvertTo-Json -Compress -Depth 6
    Add-Content -LiteralPath "$PSScriptRoot\results\$Mode.jsonl" -Encoding Ascii -Value $line
    Write-Host $line
}
if(Test-Path "results\$Mode.jsonl"){throw 'Refusing to overwrite previous observations'}
New-Item -ItemType Directory -Force -Path "$PSScriptRoot\results" | Out-Null
if($Mode -eq 'continuity'){. "$PSScriptRoot\Continuity.ps1"; return}

$exe=(Resolve-Path 'Candidate\agy-proxy-manager.exe').Path
foreach($round in 1..$Rounds){
    $timer=[Diagnostics.Stopwatch]::StartNew()
    $p=Start-Process $exe -WorkingDirectory (Split-Path $exe) -PassThru
    try {
        $w=Ready $p $timer
        $h=[Runtime.InteropServices.HandleRef]::new($p,[IntPtr]$w.hwnd)
        $w.button.GetCurrentPattern($invoke).Invoke()
        Start-Sleep -Seconds 2
        if((Main $p) -or $exists.Invoke($null,@($h)) -or (Tree $p).processes -ne 1){throw 'WebView still resident'}
        $icon=TrayIcon
        $clock=[Diagnostics.Stopwatch]::StartNew()
        $icon.GetCurrentPattern($invoke).Invoke()
        $w=Ready $p $clock
        Record @{round=$round;shownMs=$w.shownMs;readyMs=$w.readyMs;tray=(Tree $p)}
    } finally {Finish $p $exe}
}
