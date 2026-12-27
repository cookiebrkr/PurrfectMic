# Modelos ONNX (Windows/Linux)

Incluidos en el repositorio para que la app y los tests funcionen al clonar (no se descargan solos):

- `dpdfnet8_48khz_hr.onnx` (15 MB): DPDFNet8 48 kHz high-resolution, modelo principal de
  PurrfectMic (paquete Python `dpdfnet==0.6.0`).
- `dpdfnet2_48khz_hr.onnx` (11 MB): DPDFNet2 48 kHz, alternativa ligera legacy.
- `3dspeaker_eres2net_base.onnx` (38 MB): embedding de hablante ERes2Net base (entrada 16 kHz)
  del release de modelos de k2-fsa/sherpa-onnx (`speaker-recongition-models`), usado por el
  filtro de voz. Script legacy: `windows/descargar_modelos.py`.

Uso: `src/win_engine.rs` los busca en `models/` junto al ejecutable empaquetado o en
`windows/models/` en desarrollo.
