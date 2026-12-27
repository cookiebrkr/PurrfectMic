#!/usr/bin/env bash
# Compara modelos sobre las mezclas de samples/eval y muestra tiempos + SI-SDR.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/env.sh
BIN="$CARGO_TARGET_DIR/release/openkrisp-dsp"
EVAL=samples/eval
for mix in noisy_room_snr5 noisy_pink_snr5; do
  for m in none rnnoise dfn3; do
    "$BIN" process --model "$m" -i "$EVAL/$mix.wav" -o "$EVAL/${mix}_${m}.wav" 2>/dev/null
    "$BIN" bench --model "$m" -i "$EVAL/$mix.wav" --clean "$EVAL/speech_clean.wav" --repeats 2 \
      | sed "s/^/[${mix}][${m}] /"
  done
done
