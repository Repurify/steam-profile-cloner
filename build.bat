@echo off
setlocal
cd /d "%~dp0"
cargo build --release
if errorlevel 1 (
  pause
  exit /b 1
)
copy /Y "target\release\profile-clone.exe" "SteamProfileCloner.exe" >nul
echo Built SteamProfileCloner.exe
endlocal
