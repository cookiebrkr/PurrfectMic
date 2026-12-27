# Runtime Windows x86_64

DLLs necesarias junto a PurrfectMic.exe (se copian en el instalador y en el portable):

- `onnxruntime.dll`, `onnxruntime_providers_shared.dll` — ONNX Runtime 1.32.0 (wheel oficial PyPI `onnxruntime==1.32.0`, win_amd64).
- `sherpa-onnx-c-api.dll` — sherpa-onnx 2.0.4 C API (release oficial `sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-lib`).
- `msvcp140.dll`, `msvcp140_1.dll`, `vcruntime140.dll`, `vcruntime140_1.dll` — VC++ runtime requerido por ONNX Runtime.
