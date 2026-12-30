# Called by TrayProbe.ps1 -Mode continuity, on Windows PowerShell 5.1.
$exe=(Resolve-Path 'Candidate\agy-proxy-manager.exe').Path
$server=(Resolve-Path 'Loopback.exe').Path
$root=$PSScriptRoot
$configDir="$env:LOCALAPPDATA\AGY-Proxy-Manager-V3"
$settings="$configDir\settings.json"
$events="$root\results\forward.jsonl"
if((Test-Path $configDir) -or (Test-Path $events)){throw 'Use a clean test profile; never replace existing settings or observations'}
$work=Join-Path $root ('session-'+[guid]::NewGuid().ToString('N'))
$null=New-Item -ItemType Directory -Path $work
$identity=[Security.Principal.WindowsIdentity]::GetCurrent().User
$acl=Get-Acl $work
$acl.SetAccessRuleProtection($true,$false)
$acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($identity,'FullControl','ContainerInherit,ObjectInherit','None','Allow'))
Set-Acl $work $acl
$pipeName='agy-smart-'+[guid]::NewGuid().ToString('N')
$security=[IO.Pipes.PipeSecurity]::new()
$security.SetOwner($identity)
$security.AddAccessRule([IO.Pipes.PipeAccessRule]::new($identity,'FullControl','Allow'))
$pipe=[IO.Pipes.NamedPipeServerStream]::new($pipeName,'InOut',1,'Byte','Asynchronous',4096,4096,$security)
function StartRole($arguments){
    $info=[Diagnostics.ProcessStartInfo]::new($exe,$arguments)
    $info.UseShellExecute=$false; $info.CreateNoWindow=$true
    $info.WorkingDirectory=$work
    $info.RedirectStandardError=$true; $info.RedirectStandardInput=$true; $info.RedirectStandardOutput=$true
    $info.EnvironmentVariables['USERPROFILE']=$work
    $info.EnvironmentVariables['AGY_PROXY_SESSION_PIPE']=$pipeName
    $info.EnvironmentVariables['ANTIGRAVITY_SSH_BIN']=$exe
    [Diagnostics.Process]::Start($info)
}
function CheckQuery($visible){
    $q=StartRole '-V'
    if(!$q.WaitForExit(5000) -or $q.ExitCode -ne 0 -or $q.StandardError.ReadToEnd() -notmatch 'OpenSSH'){throw 'Query failed'}
    if((Main $p) -ne $visible -or ($visible -and $p.MainWindowHandle.ToInt64() -ne $window.hwnd)){throw 'SSH triggered GUI'}
}
function Exchange($phase){
    if($role.HasExited -or $fixture.HasExited){throw 'Session ended early'}
    $frame='sample-'+[guid]::NewGuid().ToString('N')
    $role.StandardInput.WriteLine($frame); $role.StandardInput.Flush()
    $reply=$role.StandardOutput.ReadLineAsync()
    if(!$reply.Wait(4000) -or $reply.Result -cne $frame){throw 'Session echo mismatch'}
    $last=Get-Content $events -Tail 10|ConvertFrom-Json|Where-Object seq|Select-Object -Last 1
    Record @{utc=[datetime]::UtcNow.ToString('o');phase=$phase;core=$p.Id;role=$role.Id;ssh=$sshId;seq=$last.seq;frame=$frame;gui=(Main $p)}
}
$fixture=$role=$p=$null
$hash=$null
try {
    $fixture=Start-Process $server -WorkingDirectory $work -PassThru -WindowStyle Hidden -RedirectStandardOutput $events -RedirectStandardError "$work\fixture.err"
    $null=$fixture.Handle
    for($i=0;$i -lt 100 -and !(Get-Content $events -First 1 -ea SilentlyContinue);$i++){Start-Sleep -Milliseconds 50}
    $ports=Get-Content $events -First 1|ConvertFrom-Json
    if(!$ports.server -or !$ports.reverse -or !$ports.echo){throw 'Fixture did not start'}
    $argsLine='-F "'+$work+'\.ssh\config" -T -p '+$ports.server+' -R 127.0.0.1:'+$ports.reverse+':127.0.0.1:'+$ports.echo+' -- poc@127.0.0.1 echo-only'
    $accept=$pipe.WaitForConnectionAsync()
    $role=StartRole $argsLine
    if(!$accept.Wait(6000)){throw 'Pipe timeout'}
    $reader=[IO.StreamReader]::new($pipe,[Text.Encoding]::UTF8,$false,2048,$true)
    $line=$reader.ReadLineAsync()
    if(!$line.Wait(3000) -or $line.Result -cne ('{"Host":"127.0.0.1","User":"poc","Port":'+$ports.server+'}')){throw 'Authorization mismatch'}
    $pipe.WriteByte(1); $pipe.Flush(); $pipe.Dispose()
    for($i=0;$i -lt 100 -and !(Select-String '"seq":' $events -Quiet);$i++){if($role.HasExited){throw 'OpenSSH exited'}; Start-Sleep -Milliseconds 100}
    if(!(Select-String '"seq":' $events -Quiet)){throw 'No reverse traffic'}
    $sshId=(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($role.Id) AND Name='ssh.exe'").ProcessId
    if(!$sshId){throw 'No Windows OpenSSH child'}
    $null=New-Item -ItemType Directory $configDir
    $cfg=@{Mode='SMART';ProxyPort=$ports.reverse;HealthMinutes=1;Hosts=@(@{Name='Loopback';Host='127.0.0.1';User='poc';Port=$ports.server;Enabled=$false;RemoteProxyPort=$ports.reverse})}|ConvertTo-Json -Compress -Depth 4
    [IO.File]::WriteAllText($settings,$cfg)
    $hash=(Get-FileHash $settings).Hash
    $clock=[Diagnostics.Stopwatch]::StartNew()
    $p=Start-Process $exe -PassThru
    $window=Ready $p $clock
    CheckQuery $true
    Exchange 'initial'
    foreach($j in 1..3){
        $h=[Runtime.InteropServices.HandleRef]::new($p,[IntPtr]$window.hwnd)
        $window.button.GetCurrentPattern($invoke).Invoke()
        Start-Sleep -Seconds 2
        if($exists.Invoke($null,@($h)) -or (Tree $p).processes -ne 1){throw 'GUI was not destroyed'}
        CheckQuery $false
        Exchange "tray-$j"
        $icon=TrayIcon
        $watch=[Diagnostics.Stopwatch]::StartNew()
        $icon.GetCurrentPattern($invoke).Invoke()
        $window=Ready $p $watch
        CheckQuery $true
        Exchange "reopen-$j"
        if((Get-FileHash $settings).Hash -ne $hash){throw 'Settings changed unexpectedly'}
    }
    $role.StandardInput.Close()
    if(!$role.WaitForExit(7000)){throw 'SSH exit timeout'}
    if(!$fixture.WaitForExit(5000)){throw 'Fixture exit timeout'}
    $fixture.WaitForExit()
    if($role.ExitCode -ne 0 -or $fixture.ExitCode -ne 0){throw "Exit codes: ssh=[$($role.ExitCode)] fixture=[$($fixture.ExitCode)]"}
    $all=Get-Content $events|ConvertFrom-Json
    $seq=@($all|Where-Object seq)
    for($i=0;$i -lt $seq.Count;$i++){if($seq[$i].seq -ne ($i+1)){throw 'Missing reverse sequence'}}
    if($seq.Count -lt 30){throw 'Unexpected low reverse traffic'}
    $null=$p.CloseMainWindow()
    if(!$p.WaitForExit(6000)){throw 'Clean exit failed'}
    Record @{passed=$true;rebuilds=3;queries=7;frames=$seq.Count;sshExit=$role.ExitCode;guiExit=$p.ExitCode;fixtureExit=$fixture.ExitCode}
} finally {
    $pipe.Dispose()
    if($role -and !$role.HasExited){$role.StandardInput.Close(); $null=$role.WaitForExit(3000)}
    if($fixture -and !$fixture.HasExited){$fixture.Kill();$fixture.WaitForExit()}
    if($p){Finish $p $exe}
    if($hash -and (Test-Path $settings) -and (Get-FileHash $settings).Hash -eq $hash){Remove-Item -LiteralPath $settings; [IO.Directory]::Delete($configDir)}
    foreach($leaf in 'id','config','known'){
        $f="$work\.ssh\$leaf"
        if(Test-Path -LiteralPath $f){Remove-Item -LiteralPath $f}
    }
}
