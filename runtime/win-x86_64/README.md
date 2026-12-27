# Runtime Windows x86_64

DLLs necesarias junto a PurrfectMic.exe (se copian en el instalador y en el portable):

- `onnxruntime.dll`, `onnxruntime_providers_shared.dll` - ONNX Runtime 1.24.4 con DirectML (NuGet oficial `Microsoft.ML.OnnxRuntime.DirectML` 1.24.4, win-x64). Incluye el Execution Provider de CPU y el de GPU DirectML (modo "DPDFNet8 GPU").
- `sherpa-onnx-c-api.dll` - sherpa-onnx 2.0.4 C API (release oficial `sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-lib`).
- `msvcp140.dll`, `msvcp140_1.dll`, `vcruntime140.dll`, `vcruntime140_1.dll` - VC++ runtime requerido por ONNX Runtime.

El modo GPU usa `DirectML.dll`, que es un componente del sistema en Windows 10 (1903 o posterior) y Windows 11; no se copia con la app. Hace falta una placa de video compatible con DirectX 12. Si DirectML no está disponible, el modo GPU muestra un error y se puede seguir usando "DPDFNet8" en CPU.
