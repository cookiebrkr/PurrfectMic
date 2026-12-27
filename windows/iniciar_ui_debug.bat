@echo off
cd /d "%~dp0"
if not exist ".venv-win\Scripts\python.exe" (
  echo Falta instalar. Ejecuta instalar.bat primero.
  pause
  exit /b 1
)
".venv-win\Scripts\python.exe" "ui_win.py" %*
pause
