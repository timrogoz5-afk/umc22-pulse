@echo off
setlocal
set "id={8DD397EE-6801-4CA3-95B7-9653AB71EF19}"
set "base=HKLM\SOFTWARE\Classes\CLSID\%id%"
set "asio=HKLM\SOFTWARE\ASIO\UMC22 Pulse"
set "dir=%ProgramFiles%\UMC22 Pulse"
tasklist /fi "imagename eq FL64.exe" | find /i "FL64.exe" >nul && (echo Save your project and close FL Studio first. & pause & exit /b 1)
if /i "%~1"=="remove" goto remove
if not exist "%~dp0UMC22Pulse.dll" goto error
if not exist "%dir%" mkdir "%dir%" || goto error
copy /y "%~dp0UMC22Pulse.dll" "%dir%\UMC22Pulse.dll" || goto error
reg add "%base%\InprocServer32" /ve /d "%dir%\UMC22Pulse.dll" /f /reg:64 || goto error
reg add "%base%\InprocServer32" /v ThreadingModel /d Both /f /reg:64 || goto error
reg add "%asio%" /v CLSID /d "%id%" /f /reg:64 || goto error
reg add "%asio%" /v Description /d "UMC22 Pulse" /f /reg:64 || goto error
reg query "%asio%" /v CLSID /reg:64 || goto error
reg query "%base%\InprocServer32" /ve /reg:64 || goto error
fc /b "%~dp0UMC22Pulse.dll" "%dir%\UMC22Pulse.dll" >nul || goto error
echo UMC22 Pulse 4.0 installed.
echo Select UMC22 Pulse in FL Studio x64 at 48000 Hz.
pause
exit /b 0
:remove
rem Missing keys are fine. Fail closed if access or verification fails.
powershell.exe -NoProfile -NonInteractive -Command "$ErrorActionPreference='Stop'; $root=[Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine','Registry64'); $failed=0; foreach($key in $env:asio,$env:base){try{$path=$key.Substring(5); $item=$root.OpenSubKey($path); if($item){$item.Dispose(); $root.DeleteSubKeyTree($path,$false)}; if($root.OpenSubKey($path)){throw 'Key still exists'}}catch{Write-Host $key $_; $failed=1}}; exit $failed"
if errorlevel 1 goto error
if exist "%dir%\UMC22Pulse.dll" del "%dir%\UMC22Pulse.dll"
if exist "%dir%\UMC22Pulse.dll" goto error
pause
exit /b 0
:error
echo Close audio apps and run as administrator.
pause
exit /b 1




