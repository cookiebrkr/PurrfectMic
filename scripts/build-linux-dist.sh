#!/usr/bin/env bash
# Construye el paquete Linux x86_64 descargable (tar.gz) con binarios, runtime,
# modelos, lanzadores e instalador de escritorio.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
source scripts/env.sh

cargo build --release --bin openkrisp --bin openkrisp-ui --bin openkrisp-dpdf-worker --bin openkrisp-spk-worker

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
STAGE="$ROOT/dist_linux/PurrfectMic"
rm -rf "$STAGE"
mkdir -p "$STAGE/bin" "$STAGE/runtime/linux-x86_64" "$STAGE/windows/models" "$STAGE/assets"

for b in openkrisp openkrisp-ui openkrisp-dpdf-worker openkrisp-spk-worker; do
  cp "target/release/$b" "$STAGE/bin/$b"
done
if command -v strip >/dev/null 2>&1; then
  strip --strip-unneeded "$STAGE/bin/"* || true
fi
cp runtime/linux-x86_64/* "$STAGE/runtime/linux-x86_64/"
cp windows/models/dpdfnet8_48khz_hr.onnx "$STAGE/windows/models/"
cp windows/models/dpdfnet2_48khz_hr.onnx "$STAGE/windows/models/"
cp windows/models/3dspeaker_eres2net_base.onnx "$STAGE/windows/models/"
cp windows/models/README.md "$STAGE/windows/models/"
cp assets/purrfectmic.svg assets/purrfectmic.png "$STAGE/assets/"
cp packaging/linux/purrfectmic-ui packaging/linux/openkrisp packaging/linux/install.sh "$STAGE/"
cp packaging/linux/LEEME.txt "$STAGE/LEEME.txt"
chmod +x "$STAGE/purrfectmic-ui" "$STAGE/openkrisp" "$STAGE/install.sh"

ARCHIVE="$ROOT/dist_linux/PurrfectMic-linux-x86_64.tar.gz"
rm -f "$ARCHIVE"
tar -C "$ROOT/dist_linux" -czf "$ARCHIVE" PurrfectMic
( cd "$ROOT/dist_linux" && sha256sum PurrfectMic-linux-x86_64.tar.gz > PurrfectMic-linux-x86_64.tar.gz.sha256 )
echo "Generado: $ARCHIVE (v$VERSION)"
ls -lh "$ARCHIVE"
