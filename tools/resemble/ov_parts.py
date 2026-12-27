"""Ejecuta las cuatro redes de Resemble Enhance ONNX sobre OpenVINO (CPU o GPU Intel)."""
import json
import time
from pathlib import Path

import numpy as np


class OvParts:
    def __init__(self, folder, device="CPU"):
        import openvino as ov
        self.folder = Path(folder)
        self.device = device
        self.cfg = json.loads((self.folder / "config.json").read_text())
        self.core = ov.Core()
        self.cache = {}
        self.stats = {}
        self.model_outputs = {}
        for part in ("denoiser", "encoder", "cfm", "decoder"):
            m = self.core.read_model(str(self.folder / f"{part}.onnx"))
            self.model_outputs[part] = len(m.outputs)

    def _compiled(self, part, shapes):
        key = (part, tuple(sorted(shapes.items())))
        if key in self.cache:
            return self.cache[key]
        m = self.core.read_model(str(self.folder / f"{part}.onnx"))
        try:
            m.reshape({k: list(v) for k, v in shapes.items()})
        except Exception:
            pass
        is_gpu = self.device.upper().startswith("GPU")
        cfg = {
            "INFERENCE_PRECISION_HINT": "f16" if is_gpu else "f32",
            "PERFORMANCE_HINT": "LATENCY",
            "NUM_STREAMS": "1",
        }
        c = self.core.compile_model(m, self.device, cfg)
        self.cache[key] = c
        return c

    def __call__(self, part, **xs):
        t0 = time.perf_counter()
        shapes = {k: tuple(np.asarray(v).shape) for k, v in xs.items()}
        c = self._compiled(part, shapes)
        res = c({k: np.ascontiguousarray(v, dtype=np.float32) for k, v in xs.items()})
        out = [np.array(res[o]) for o in c.outputs]
        dt = time.perf_counter() - t0
        s = self.stats.setdefault(part, [0.0, 0])
        s[0] += dt
        s[1] += 1
        return out
