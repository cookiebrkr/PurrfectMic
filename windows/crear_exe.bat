@echo off
rem Opcional (experimental): empaqueta la UI en un .exe con PyInstaller.
cd /d "%~dp0"
if not exist ".venv-win\Scripts\python.exe" (
  echo Falta instalar. Ejecuta instalar.bat primero.
  pause
  exit /b 1
)
call ".venv-win\Scripts\activate.bat"
pip install pyinstaller
python descargar_modelos.py
pyinstaller --noconfirm --clean --windowed --name OpenKrisp ^
  --hidden-import spk_gate --collect-all sherpa_onnx --collect-all dpdfnet ^
  --add-data "models;models" --add-data "spk_gate.py;." ui_win.py
echo.
echo Si termino bien: dist\OpenKrisp\OpenKrisp.exe
pause
