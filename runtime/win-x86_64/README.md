# Runtime Windows x86_64

DLLs necesarias junto a PurrfectMic.exe (se copian en el instalador y en el portable):

- `onnxruntime.dll`, `onnxruntime_providers_shared.dll` - ONNX Runtime 1.24.4 con DirectML (NuGet oficial `Microsoft.ML.OnnxRuntime.DirectML` 1.24.4, win-x64). Incluye el Execution Provider de CPU y el de GPU DirectML (modo "DPDFNet8 GPU").
- `DirectML.dll` - DirectML 1.15.4 (NuGet oficial `Microsoft.AI.DirectML` 1.15.4, `bin/x64-win`), la versión que requiere ONNX Runtime 1.24.4. Se copia junto al ejecutable porque el `DirectML.dll` que trae Windows 10 en `System32` es más antiguo y el modo GPU falla al cargar el modelo. Licencia en `DirectML-LICENSE.txt`.
- `sherpa-onnx-c-api.dll` - sherpa-onnx 2.0.4 C API (release oficial `sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-lib`).
- `msvcp140.dll`, `msvcp140_1.dll`, `vcruntime140.dll`, `vcruntime140_1.dll` - VC++ runtime requerido por ONNX Runtime.

El modo GPU usa el `DirectML.dll` incluido con la app y necesita Windows 10 (1903 o posterior) o Windows 11 y una placa de video compatible con DirectX 12. Si DirectML no está disponible, el modo GPU muestra un error y se puede seguir usando "DPDFNet8" en CPU.
