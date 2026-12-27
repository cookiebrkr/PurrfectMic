#!/usr/bin/env python3
"""GigaEdge Enhance (SaluteDevices, MIT, 2026) en ONNX Runtime CPU.

Variantes: quality48 (mascara compleja), hybrid48 (hibrido con etapa generativa), fast8 (8 kHz).
Uso: giga_bench.py entrada.wav salida.wav [--variant hybrid48] [--threads 1]
"""
import argparse
import json
import sys
import time
from pathlib import Path

import numpy as np
import soundfile as sf

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE))
from gigaedge import VARIANTS, OnnxRunner  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("input")
    ap.add_argument("output")
    ap.add_argument("--variant", choices=list(VARIANTS), default="hybrid48")
    ap.add_argument("--threads", type=int, default=1)
    ap.add_argument("--model-dir", default=str(ROOT / "models" / "gigaedge-enhance"))
    a = ap.parse_args()

    w, sr = sf.read(a.input, dtype="float32", always_2d=False)
    if w.ndim > 1:
        w = w.mean(1)
    model = Path(a.model_dir) / a.variant / "model.onnx"
    t0 = time.perf_counter()
    runner = OnnxRunner(str(model), a.variant, engine_threads=a.threads)
    t_init = time.perf_counter() - t0
    t1 = time.perf_counter()
    y = runner.enhance(np.asarray(w, np.float32), int(sr))
    dt = time.perf_counter() - t1
    sf.write(a.output, y, sr)
    dur = len(w) / sr
    print(json.dumps({
        "file": a.input,
        "dur_s": round(dur, 2),
        "variant": a.variant,
        "threads": a.threads,
        "init_s": round(t_init, 2),
        "wall_s": round(dt, 2),
        "rtf": round(dt / dur, 3),
        "peak": round(float(np.abs(y).max()), 4),
        "rms": round(float(np.sqrt((y * y).mean())), 5),
    }, ensure_ascii=False))


if __name__ == "__main__":
    main()
