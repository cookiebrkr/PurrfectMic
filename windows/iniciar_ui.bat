@echo off
cd /d "%~dp0"
if not exist ".venv-win\Scripts\pythonw.exe" (
  echo Falta instalar. Ejecuta instalar.bat primero.
  pause
  exit /b 1
)
start "" ".venv-win\Scripts\pythonw.exe" "ui_win.py" %*
