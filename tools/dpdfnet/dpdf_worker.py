#!/usr/bin/env python3
"""Worker DPDFNet 48 kHz HR en streaming por stdin/stdout (raw f32le mono 48 kHz).

Usa dpdfnet.StreamEnhancer (causal, marcos de 20 ms): procesa bloques de 10 ms (480
muestras) y devuelve audio con ~40 ms de retardo. Logs y "READY" por stderr.
"""
import os
import sys
import time

import numpy as np
import onnxruntime as ort
import dpdfnet
import dpdfnet.onnx_backend as _dpdf_backend

SR = 48000
BLOCK = 480  # 10 ms
MODEL = os.environ.get("OPENKRISP_DPDF_MODEL", "dpdfnet8_48khz_hr")
THREADS = int(os.environ.get("OPENKRISP_DPDF_THREADS", "2"))


def _create_cpu_session(path):
    """Sesion ONNX Runtime con hilos configurables (dpdfnet fija 1 por defecto)."""
    options = ort.SessionOptions()
    options.intra_op_num_threads = THREADS
    options.inter_op_num_threads = 1
    options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    return ort.InferenceSession(str(path), sess_options=options, providers=["CPUExecutionProvider"])


_dpdf_backend.create_cpu_session = _create_cpu_session


def log(*a):
    print("[dpdf-worker]", *a, file=sys.stderr, flush=True)


def main():
    t0 = time.perf_counter()
    enh = dpdfnet.StreamEnhancer(model=MODEL)
    log("modelo %s listo en %.2f s" % (MODEL, time.perf_counter() - t0))
    print("READY", file=sys.stderr, flush=True)

    stdin = sys.stdin.buffer
    stdout = sys.stdout.buffer
    need = BLOCK * 4
    blocks = 0
    while True:
        data = bytearray()
        while len(data) < need:
            chunk = stdin.read(need - len(data))
            if not chunk:
                break
            data.extend(chunk)
        if not data:
            break
        m = len(data) // 4
        x = np.frombuffer(bytes(data[: m * 4]), dtype="<f4").astype(np.float32)
        y = enh.process(np.ascontiguousarray(x), sample_rate=SR)
        if len(y):
            stdout.write(np.asarray(y, dtype="<f4").tobytes())
            stdout.flush()
        if len(data) < need:
            break
        blocks += 1
        if blocks % 1200 == 0:
            log("bloques procesados: %d" % blocks)

    tail = enh.flush()
    if len(tail):
        stdout.write(np.asarray(tail, dtype="<f4").tobytes())
        stdout.flush()
    log("fin (%d bloques)" % blocks)


if __name__ == "__main__":
    main()
