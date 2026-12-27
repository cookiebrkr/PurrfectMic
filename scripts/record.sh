#!/usr/bin/env bash
# Uso: scripts/record.sh <salida.wav> <segundos> [nombre_o_id_fuente]
# Graba a 48 kHz mono float32 desde el microfono por defecto (o el indicado).
set -euo pipefail
out="$1"; secs="$2"; src="${3:-}"
mkdir -p "$(dirname "$out")"
tmp="$(mktemp "${TMPDIR:-/tmp}/openkrisp-rec-XXXXXX.raw")"
trap 'rm -f "$tmp"' EXIT
args=(-r -a --rate 48000 --channels 1 --format f32 --sample-count $((secs * 48000)))
if [[ -n "$src" ]]; then args+=(--target "$src"); fi
# pw-cat devuelve codigo 1 al terminar por --sample-count aunque grabe bien.
pw-cat "${args[@]}" "$tmp" >/dev/null 2>&1 || true
if [[ ! -s "$tmp" ]]; then
  echo "No se grabó audio (revisa que el micrófono esté disponible)" >&2
  exit 1
fi
ffmpeg -hide_banner -loglevel error -y -f f32le -ar 48000 -ac 1 -i "$tmp" -c:a pcm_f32le "$out"
echo "Grabado: $out (${secs}s)"
