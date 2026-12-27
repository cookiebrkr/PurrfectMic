#!/usr/bin/env python3
"""Simula el modo streaming de Resemble Enhance: procesa en ventanas con solape y crossfade.

Sirve para medir el costo real (RTF) y escuchar posibles artefactos en los bordes antes de
integrarlo al daemon. No es el worker definitivo.
"""
import argparse
import json
import sys
import time
from pathlib import Path

import numpy as np
import soundfile as sf

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_DIR = ROOT / "models" / "resemble-enhance-onnx" / "fp16"
sys.path.insert(0, str(DEFAULT_DIR))
sys.path.insert(0, str(Path(__file__).resolve().parent))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("input")
    ap.add_argument("output")
    ap.add_argument("--chunk-s", type=float, default=2.0)
    ap.add_argument("--overlap-s", type=float, default=0.2)
    ap.add_argument("--nfe", type=int, default=8)
    ap.add_argument("--device", default="GPU")
    ap.add_argument("--backend", choices=["ov", "ort"], default="ov")
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--dir", default=str(DEFAULT_DIR))
    a = ap.parse_args()

    import pipeline as P

    P.NFE = a.nfe
    if a.backend == "ov":
        from ov_parts import OvParts
        parts = OvParts(a.dir, device=a.device)
        stats = parts.stats
    else:
        parts = P.OrtParts(a.dir, "cpu")
        stats = {}

    w, sr = sf.read(a.input, dtype="float32", always_2d=False)
    if w.ndim > 1:
        w = w.mean(1)
    if sr != 44100:
        raise SystemExit("stream_sim espera WAV a 44.1 kHz")
    chunk = int(round(a.chunk_s * sr))
    ov = int(round(a.overlap_s * sr))
    hop = max(1, chunk - ov)
    out = np.zeros(len(w), dtype=np.float32)
    norm = np.zeros(len(w), dtype=np.float32)
    rng = np.random.default_rng(a.seed)
    times = []
    start = 0
    n = 0
    while start < len(w):
        c = w[start:start + chunk]
        t0 = time.perf_counter()
        y, _ = P.run(parts, parts.cfg, np.ascontiguousarray(c), sr, "enhance", int(rng.integers(1 << 30)))
        dt = time.perf_counter() - t0
        times.append(dt)
        y = np.asarray(y[: len(c)], dtype=np.float32)
        win = np.ones(len(c), dtype=np.float32)
        if start > 0:
            k = min(ov, len(c))
            win[:k] = np.linspace(0, 1, k, endpoint=False, dtype=np.float32)
        if start + chunk < len(w):
            k = min(ov, len(c))
            win[-k:] *= np.linspace(1, 0, k, endpoint=False, dtype=np.float32)
        out[start:start + len(c)] += y * win
        norm[start:start + len(c)] += win
        start += hop
        n += 1
    out /= np.maximum(norm, 1e-6)
    sf.write(a.output, out, sr)
    dur = len(w) / sr
    total = float(sum(times))
    print(json.dumps({
        "chunks": n,
        "chunk_s": a.chunk_s,
        "overlap_s": a.overlap_s,
        "nfe": a.nfe,
        "backend": a.backend,
        "device": a.device,
        "dur_s": round(dur, 2),
        "proc_s": round(total, 2),
        "rtf_stream": round(total / dur, 2),
        "per_chunk_s": [round(t, 2) for t in times],
        "max_chunk_s": round(max(times), 2),
        "stats_s": {k: [round(v[0], 2), v[1]] for k, v in stats.items()},
    }, ensure_ascii=False))


if __name__ == "__main__":
    main()
