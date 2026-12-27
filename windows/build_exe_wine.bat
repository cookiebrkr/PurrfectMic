@echo off
cd /d "%~dp0"
"C:\Python312\python.exe" -m PyInstaller --noconfirm --clean --onefile --windowed --name OpenKrisp ^
 --hidden-import spk_gate --hidden-import soundfile --hidden-import sounddevice ^
 --collect-all dpdfnet --collect-all sherpa_onnx --collect-all librosa --collect-all numba --collect-all llvmlite --collect-all soxr ^
 --collect-binaries onnxruntime --collect-submodules onnxruntime ^
 --add-data "models;models" --add-data "spk_gate.py;." ui_win.py
echo BUILD_EXIT=%errorlevel%
