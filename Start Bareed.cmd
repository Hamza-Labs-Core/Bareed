@echo off
setlocal
pushd "%~dp0" || exit /b 1
if not exist "target\release\bareed-desktop.exe" (
  cargo build --release --locked || goto failed
)
start "" "target\release\bareed-desktop.exe" %*
popd
exit /b 0
:failed
echo Build Bareed from an x64 Visual Studio Developer Command Prompt with Rust and libclang installed.
pause
popd
exit /b 1
