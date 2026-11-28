@echo off
setlocal
cd /d "%~dp0"
if exist "SteamProfileCloner.exe" (
  start "" "%~dp0SteamProfileCloner.exe"
) else if exist "target\release\profile-clone.exe" (
  start "" "%~dp0target\release\profile-clone.exe"
) else (
  echo Build it first with build.bat
  pause
)
endlocal
