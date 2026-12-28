# Runtime Linux x86_64

Bibliotecas necesarias junto al daemon/worker de PurrfectMic:

- `libonnxruntime.so`, `libonnxruntime.so.1.32.0` — ONNX Runtime 1.32.0 (CPU) y API para sherpa-onnx.
- `libsherpa-onnx-c-api.so` — sherpa-onnx 2.0.4 C API (filtro de voz ERes2Net).
- `libonnxruntime.so.1.24.1`, `libonnxruntime_providers_openvino.so`,
  `libonnxruntime_providers_shared.so` — ONNX Runtime 1.24.1 con proveedor OpenVINO
  (wheel oficial PyPI `onnxruntime-openvino==1.24.1`, manylinux x86_64), usado solo por el
  worker DPDFNet en **Modo GPU**.
- `libopenvino.so.2541`, `libopenvino_onnx_frontend.so.2541`,
  `libopenvino_intel_gpu_plugin.so`, `libtbb.so.12` — OpenVINO 2025.4 incluido en el
  wheel para ejecutar en GPU Intel.

El Modo GPU en Linux usa OpenVINO GPU. Si el modelo o la GPU no son compatibles, el daemon
vuelve automáticamente a DPDFNet en CPU (motor `dpdf`).
