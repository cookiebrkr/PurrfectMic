@echo off
setlocal
cd /d "%~dp0"
echo ============================================
echo  OpenKrisp para Windows - instalacion
echo ============================================
where py >nul 2>nul
if %errorlevel%==0 (
  set "PY=py -3.12"
) else (
  set "PY=python"
)
%PY% --version >nul 2>nul
if errorlevel 1 (
  echo.
  echo ERROR: No se encontro Python 3.12.
  echo Instala Python 3.12 de 64 bits desde https://www.python.org/downloads/
  echo y marca "Add python.exe to PATH" durante la instalacion.
  pause
  exit /b 1
)
if not exist ".venv-win\Scripts\python.exe" (
  echo Creando entorno virtual .venv-win ...
  %PY% -m venv .venv-win
  if errorlevel 1 ( echo ERROR creando el entorno virtual. & pause & exit /b 1 )
)
call ".venv-win\Scripts\activate.bat"
python -m pip install --upgrade pip
echo.
echo Instalando dependencias (puede tardar varios minutos)...
pip install -r requirements.txt
if errorlevel 1 ( echo ERROR instalando dependencias. & pause & exit /b 1 )
echo.
echo Descargando modelos...
python descargar_modelos.py
if errorlevel 1 ( echo ERROR descargando modelos. & pause & exit /b 1 )
echo.
echo ============================================
echo  Instalacion lista.
echo  1. Instala VB-CABLE: https://vb-audio.com/Cable/
echo  2. Ejecuta iniciar_ui.bat
echo  3. En la UI elige tu micro y la salida "CABLE Input"
echo  4. En Discord/Zoom/OBS elige "CABLE Output" como microfono
echo ============================================
pause
