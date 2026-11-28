@echo off
setlocal
cd /d "%~dp0"
if exist "%~dp0ProfileClone.exe" (
  start "" "%~dp0ProfileClone.exe"
  exit /b
)
if exist ".venv\Scripts\pythonw.exe" (
  start "" ".venv\Scripts\pythonw.exe" "%~dp0app.py"
) else (
  start "" pythonw "%~dp0app.py"
)
endlocal
