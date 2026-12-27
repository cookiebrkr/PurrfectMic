#!/usr/bin/env python3
"""Corre Resemble Enhance ONNX (modo enhance o denoise) midiendo tiempos por etapa.

Uso: bench.py entrada.wav salida.wav [--mode enhance|denoise] [--nfe 32] [--threads 4] [--dir carpeta]
"""
import argparse
import json
import sys
import time
from pathlib import Path

import numpy as np
import soundfile as sf

DEFAULT_DIR = Path(__file__).resolve().parents[2] / "models" / "resemble-enhance-onnx" / "fp16"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("input")
    ap.add_argument("output")
    ap.add_argument("--mode", choices=["enhance", "denoise"], default="enhance")
    ap.add_argument("--nfe", type=int, default=32)
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--dir", default=str(DEFAULT_DIR))
    a = ap.parse_args()

    d = Path(a.dir)
    sys.path.insert(0, str(d))
    import pipeline as P
    import torch

    torch.set_num_threads(a.threads)
    P.NFE = a.nfe
    parts = P.OrtParts(str(d), "cpu")
    for sess in parts.s.values():
        so = sess._sess_options if hasattr(sess, "_sess_options") else None
        _ = so

    stats = {}
    real_call = P.OrtParts.__call__

    def timed(self, part, **xs):
        t = time.perf_counter()
        out = real_call(self, part, **xs)
        dt = time.perf_counter() - t
        s = stats.setdefault(part, [0.0, 0])
        s[0] += dt
        s[1] += 1
        return out

    P.OrtParts.__call__ = timed

    w, sr = sf.read(a.input, dtype="float32", always_2d=False)
    if w.ndim > 1:
        w = w.mean(1)
    t0 = time.perf_counter()
    y, osr = P.run(parts, parts.cfg, np.asarray(w, np.float32), sr, a.mode, a.seed)
    dt = time.perf_counter() - t0
    sf.write(a.output, y, osr)
    dur = len(w) / sr
    print(json.dumps({
        "file": a.input,
        "dur_s": round(dur, 2),
        "mode": a.mode,
        "nfe": a.nfe,
        "threads": a.threads,
        "wall_s": round(dt, 2),
        "rtf": round(dt / dur, 2),
        "stats_s": {k: [round(v[0], 2), v[1]] for k, v in stats.items()},
    }, ensure_ascii=False))


if __name__ == "__main__":
    main()
