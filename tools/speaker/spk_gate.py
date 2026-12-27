#!/usr/bin/env python3
"""Compuerta por huella de voz (filtro de hablante) por stdin/stdout raw f32le 48 kHz mono.

- Matricula una o mas muestras (--enroll a.wav b.wav ...) con el modelo 3D-Speaker
  ERes2Net (sherpa-onnx, 16 kHz) y promedia sus embeddings.
- Modo `exclude`: silencia cuando detecta la voz matriculada.
- Modo `only`: deja pasar solo cuando detecta la voz matriculada.
- Clasifica una ventana movil de 2 s cada 0.5 s; agrega ~0.5 s de lookahead.
  Pensado para conversaciones por turnos (sin voces encimadas).

Logs y "READY" por stderr; audio por stdout.
"""
import argparse
import os
import sys
import time
from math import gcd
from pathlib import Path

import numpy as np
import sherpa_onnx as so
import soundfile as sf
from scipy.signal import resample_poly

SR = 48000
EMB_SR = 16000
ROOT = Path(__file__).resolve().parents[2]
DEFAULT_MODEL = ROOT / "models" / "speaker" / "3dspeaker_eres2net_base.onnx"


def log(*a):
    print("[spk-gate]", *a, file=sys.stderr, flush=True)


class Embedder:
    def __init__(self, model_path):
        cfg = so.SpeakerEmbeddingExtractorConfig(
            model=str(model_path), num_threads=1, debug=False, provider="cpu"
        )
        self.ex = so.SpeakerEmbeddingExtractor(cfg)
        self.dim = self.ex.dim

    def embed(self, x48):
        x = np.asarray(x48, dtype=np.float32)
        if len(x) < int(0.3 * SR):
            return None
        x16 = resample_poly(x, 1, 3).astype(np.float32)
        stream = self.ex.create_stream()
        stream.accept_waveform(sample_rate=EMB_SR, waveform=x16)
        stream.input_finished()
        e = np.array(self.ex.compute(stream), dtype=np.float32)
        n = float(np.linalg.norm(e))
        return e / n if n > 0 else None


def speech_ratio(x48, frame=960, thresh_db=-45.0):
    k = len(x48) // frame
    if k == 0:
        return 0.0
    fr = x48[: k * frame].reshape(k, frame)
    db = 20 * np.log10(np.sqrt((fr * fr).mean(1)) + 1e-12)
    return float(np.mean(db > thresh_db))


def enroll(emb, path, enhance=True):
    w, sr = sf.read(str(path), dtype="float32", always_2d=False)
    if w.ndim > 1:
        w = w.mean(1)
    if sr != SR:
        g = gcd(int(sr), SR)
        w = resample_poly(w, SR // g, int(sr) // g).astype(np.float32)
    if enhance:
        # El audio en vivo que ve esta compuerta ya paso por DPDFNet; para que las
        # huellas sean comparables, la matricula se mejora con el mismo modelo.
        import dpdfnet  # import perezoso: solo cuando se usa la mejora
        model = os.environ.get("OPENKRISP_DPDF_MODEL", "dpdfnet8_48khz_hr")
        t0 = time.perf_counter()
        w = np.asarray(
            dpdfnet.enhance(w, sample_rate=SR, model=model), dtype=np.float32
        )
        log("matricula mejorada con %s en %.1f s" % (model, time.perf_counter() - t0))
    win = int(2.0 * SR)
    hop = int(1.0 * SR)
    if len(w) <= win:
        chunks = [w]
    else:
        chunks = [w[i : i + win] for i in range(0, len(w) - win + 1, hop)]
    embs = []
    for c in chunks:
        if speech_ratio(c) < 0.25:
            continue
        e = emb.embed(c)
        if e is not None:
            embs.append(e)
    if not embs:
        e = emb.embed(w[:win] if len(w) > win else w)
        if e is not None:
            embs.append(e)
    if not embs:
        raise RuntimeError("no se pudo calcular la huella de %s" % path)
    log("matriculado %s: %d ventanas utiles" % (Path(path).name, len(embs)))
    return embs


def read_exact(stream, nbytes):
    data = bytearray()
    while len(data) < nbytes:
        chunk = stream.read(nbytes - len(data))
        if not chunk:
            break
        data.extend(chunk)
    return bytes(data)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--enroll", nargs="+", required=True, help="WAV(s) de la voz a detectar")
    ap.add_argument("--mode", choices=["exclude", "only"], default="exclude")
    ap.add_argument("--threshold", type=float, default=None)
    ap.add_argument("--model", default=str(DEFAULT_MODEL))
    ap.add_argument("--win-s", type=float, default=2.0)
    ap.add_argument("--step-s", type=float, default=0.5)
    ap.add_argument("--lookahead-s", type=float, default=0.4)
    ap.add_argument(
        "--no-enhance",
        action="store_true",
        help="no mejorar la matricula con DPDFNet (para motores que no son DPDF)",
    )
    a = ap.parse_args()

    t0 = time.perf_counter()
    emb = Embedder(a.model)
    all_embs = []
    for p in a.enroll:
        all_embs.extend(enroll(emb, p, enhance=not a.no_enhance))
    target = np.mean(all_embs, axis=0)
    target /= np.linalg.norm(target) + 1e-9

    # Umbral adaptativo: similitud entre las ventanas de matricula (misma voz).
    if a.threshold is not None:
        threshold = a.threshold
    elif len(all_embs) >= 2:
        sims = []
        for i in range(len(all_embs)):
            for j in range(i + 1, len(all_embs)):
                sims.append(float(all_embs[i] @ all_embs[j]))
        threshold = float(np.clip(np.median(sims) - 0.07, 0.52, 0.70))
        log("similitud mediana de matricula %.2f" % np.median(sims))
    else:
        threshold = 0.58

    # calentar el extractor con un vector nulo para que el primer bloque no pague inicializacion
    emb.embed(np.zeros(int(1.0 * SR), dtype=np.float32))
    log("modelo listo en %.1f s (umbral %.2f, modo %s)" % (time.perf_counter() - t0, threshold, a.mode))
    print("READY", file=sys.stderr, flush=True)

    win = int(a.win_s * SR)
    step = int(a.step_s * SR)
    look = int(a.lookahead_s * SR)
    stdin = sys.stdin.buffer
    stdout = sys.stdout.buffer

    hist = np.zeros(0, dtype=np.float32)
    pending = np.zeros(0, dtype=np.float32)
    cur_gain = 1.0 if a.mode == "exclude" else 0.0
    target_gain = cur_gain
    last_state = None
    t_stream = np.arange(step, dtype=np.float32) / SR
    total_written = 0

    def emit(chunk):
        nonlocal cur_gain, total_written
        n = len(chunk)
        if n == 0:
            return
        if cur_gain == target_gain:
            g = np.full(n, target_gain, dtype=np.float32)
        else:
            tau = 0.02 if target_gain > cur_gain else 0.12
            tt = np.arange(n, dtype=np.float32) / SR
            g = (target_gain + (cur_gain - target_gain) * np.exp(-tt / tau)).astype(np.float32)
            cur_gain = float(g[-1])
        stdout.write((chunk * g).astype("<f4").tobytes())
        stdout.flush()
        total_written += n

    while True:
        data = read_exact(stdin, step * 4)
        if not data:
            break
        m = len(data) // 4
        x = np.frombuffer(data[: m * 4], dtype="<f4").astype(np.float32)
        hist = np.concatenate((hist, x))[-win:]
        pending = np.concatenate((pending, x))

        if len(hist) >= int(0.4 * SR) and speech_ratio(hist) >= 0.2:
            e = emb.embed(hist)
            if e is not None:
                score = float(target @ e)
                matched = score >= threshold
                want_open = (not matched) if a.mode == "exclude" else matched
                new_target = 1.0 if want_open else 0.0
                state = (matched, new_target)
                if state != last_state:
                    log("score %.2f -> %s (%s)" % (
                        score,
                        "pasa" if new_target else "silencio",
                        "coincide con la voz" if matched else "voz distinta",
                    ))
                    last_state = state
                target_gain = new_target

        # emitir manteniendo 'look' muestras de colchon
        while len(pending) >= look + step:
            emit(pending[:step])
            pending = pending[step:]

    # EOF: emitir lo que queda
    while len(pending) > 0:
        emit(pending[:step])
        pending = pending[step:]


if __name__ == "__main__":
    main()
