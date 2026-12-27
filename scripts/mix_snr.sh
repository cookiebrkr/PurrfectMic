#!/usr/bin/env bash
# Uso: scripts/mix_snr.sh <voz_limpia.wav> <ruido.wav> <snr_db> <salida.wav>
# Mezcla ruido sobre voz con la relacion SNR indicada (48 kHz mono). El ruido se repite en loop.
set -euo pipefail
speech="$1"; noise="$2"; snr="$3"; out="$4"
mean_db() {
  ffmpeg -hide_banner -i "$1" -af volumedetect -f null - 2>&1 \
    | awk -F'mean_volume: ' '/mean_volume:/{print $2}' | awk '{print $1}'
}
s_db="$(mean_db "$speech")"
n_db="$(mean_db "$noise")"
gain="$(python3 -c "print(f'{$s_db - $n_db - $snr:.2f}')")"
dur="$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$speech")"
ffmpeg -hide_banner -loglevel error -y -i "$speech" -stream_loop -1 -i "$noise" \
  -filter_complex "[1:a]volume=${gain}dB[n];[0:a][n]amix=inputs=2:duration=first:normalize=0" \
  -t "$dur" -ar 48000 -ac 1 -c:a pcm_f32le "$out"
echo "Mezcla SNR ${snr} dB: $out"
