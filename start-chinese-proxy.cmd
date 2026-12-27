@echo off
setlocal
chcp 65001 >nul
if /i "%~1"=="--diagnose" goto diagnose
if /i "%~1"=="--test-remote" goto testremote
if /i "%~1"=="--cleanup" goto cleanup
if "%~1"=="" goto doubleclick
powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0start-chinese-proxy.ps1" %*
exit /b %errorlevel%

:diagnose
powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0start-chinese-proxy.ps1" -Diagnose
exit /b %errorlevel%

:testremote
powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0start-chinese-proxy.ps1" -TestRemote
exit /b %errorlevel%

:cleanup
powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0start-chinese-proxy.ps1" -Cleanup
exit /b %errorlevel%

:doubleclick
powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0start-chinese-proxy.ps1"
if not errorlevel 1 exit /b 0
pause
exit /b 1
