#!/usr/bin/env bash
# Construye la version Windows nativa (Rust + Slint, motor WASAPI via cpal) desde Linux.
# Genera: winbuild/purrfectmic/, dist_windows/PurrfectMic/, PurrfectMic-portable.zip y PurrfectMicSetup.exe
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
source scripts/env.sh

TARGET="x86_64-pc-windows-gnu"
if ! rustup target list --installed | grep -qx "$TARGET"; then
  rustup target add "$TARGET"
fi

echo "[build-windows] Compilando PurrfectMic.exe (Rust + Slint, $TARGET)..."
cargo build --release --target "$TARGET" --bin openkrisp-ui

STAGE="$ROOT/winbuild/purrfectmic"
rm -rf "$STAGE"
mkdir -p "$STAGE/models"

cp "target/$TARGET/release/openkrisp-ui.exe" "$STAGE/PurrfectMic.exe"
# Reducir tamano del ejecutable (mantiene icono y recursos)
if command -v x86_64-w64-mingw32-strip >/dev/null 2>&1; then
  x86_64-w64-mingw32-strip --strip-all "$STAGE/PurrfectMic.exe" || true
fi

# Runtime: ONNX Runtime 1.32 + VC++ runtime + sherpa-onnx C API (filtro de voz)
cp "$ROOT"/runtime/win-x86_64/*.dll "$STAGE/"

# Modelos
cp windows/models/dpdfnet8_48khz_hr.onnx "$STAGE/models/"
cp windows/models/3dspeaker_eres2net_base.onnx "$STAGE/models/"
cp windows/LEEME_PURRECTMIC.txt "$STAGE/LEEME.txt"

# Paquete portable
mkdir -p dist_windows
rm -rf dist_windows/PurrfectMic
cp -r "$STAGE" dist_windows/PurrfectMic
( cd dist_windows && rm -f PurrfectMic-portable.zip && zip -qr PurrfectMic-portable.zip PurrfectMic )

# VB-CABLE oficial (paquete sin modificar) para el adaptador de audio virtual.
# El instalador lo incluye y renombra sus endpoints a PurrfectMic / PurrfectMic Mic.
if [ ! -f "$ROOT/winbuild/vbcable/VBCABLE_Setup_x64.exe" ]; then
  echo "[build-windows] Descargando VB-CABLE (VB-Audio Virtual Cable, donationware)..."
  VBCABLE_URL="https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip"
  curl -fsSL -o /tmp/vbcable.zip "$VBCABLE_URL"
  rm -rf winbuild/vbcable
  mkdir -p winbuild/vbcable
  unzip -q /tmp/vbcable.zip -d winbuild/vbcable
fi
# Scripts de renombrado/instalacion de VB-CABLE (los usa el .iss desde el repo).
test -f "$ROOT/windows/vbcable/rename-endpoints.ps1"

# Instalador Inno Setup via Wine
export WINEPREFIX="$ROOT/.wine-openkrisp"
export WINEDEBUG=-all
ISCC="$WINEPREFIX/drive_c/Program Files (x86)/Inno Setup 6/ISCC.exe"
if [ ! -f "$ISCC" ]; then
  echo "[build-windows] Falta Inno Setup en $ISCC" >&2
  exit 1
fi
ISS_WIN="$(winepath -w "$ROOT/windows/installer/PurrfectMicSetup.iss" 2>/dev/null || true)"
if [ -z "$ISS_WIN" ]; then
  echo "[build-windows] winepath no pudo resolver la ruta del .iss" >&2
  exit 1
fi
ISCC_WIN="$(winepath -w "$ISCC" 2>/dev/null || "$ISCC")"
echo "[build-windows] Generando PurrfectMicSetup.exe..."
wine "$ISCC_WIN" "$ISS_WIN" /Q
ls -la "$ROOT/dist_windows/PurrfectMicSetup.exe"
