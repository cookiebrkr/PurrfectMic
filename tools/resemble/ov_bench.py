#!/usr/bin/env python3
"""Igual que bench.py pero con OpenVINO (CPU o GPU Intel)."""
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
    ap.add_argument("--mode", choices=["enhance", "denoise"], default="enhance")
    ap.add_argument("--nfe", type=int, default=32)
    ap.add_argument("--device", default="CPU")
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--dir", default=str(DEFAULT_DIR))
    a = ap.parse_args()

    import pipeline as P
    from ov_parts import OvParts

    P.NFE = a.nfe
    parts = OvParts(a.dir, device=a.device)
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
        "device": a.device,
        "wall_s": round(dt, 2),
        "rtf": round(dt / dur, 2),
        "stats_s": {k: [round(v[0], 2), v[1]] for k, v in parts.stats.items()},
    }, ensure_ascii=False))


if __name__ == "__main__":
    main()
