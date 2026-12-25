@echo off
setlocal
cd /d "%~dp0"
set "CARGO_TARGET_DIR=%CD%\target"
cargo build --release --locked || exit /b 1
cargo test --release --locked --lib --bin Loopback || exit /b 1
for %%F in (UMC22Pulse.dll Check.exe MicTest.exe ResetTest.exe QueueTest.exe Loopback.exe) do (
    copy /y "target\release\%%F" "%%F" >nul || exit /b 1
)
ResetTest.exe || exit /b 1
QueueTest.exe || exit /b 1
MicTest.exe local list
if errorlevel 1 echo Check the input setting in Settings.cmd.
echo Build complete. Run Test.cmd for output or MicCheck.cmd for microphone levels.
exit /b 0
