"""Motor de OpenKrisp para Windows.

Captura/entrega por WASAPI (sounddevice/PortAudio a 48 kHz mono), mejora con
DPDFNet (dpdfnet, ONNX Runtime CPU) y filtro opcional por huella de voz
(sherpa-onnx ERes2Net, mismo modelo que en Linux). Todo en un solo proceso.
"""
from __future__ import annotations

import os
import re
import sys
import threading
import time
import queue
from collections import deque
from pathlib import Path

import numpy as np
from scipy.signal import lfilter

try:
    import sounddevice as sd
    _SD_ERROR = None
except Exception as _e:  # pragma: no cover
    sd = None
    _SD_ERROR = _e

SR = 48000
BLOCK = 480  # 10 ms
BASE_DIR = Path(getattr(sys, "_MEIPASS", Path(__file__).resolve().parent))
MODELS_DIR = BASE_DIR / "models"
SPK_MODEL = MODELS_DIR / "3dspeaker_eres2net_base.onnx"
VIRTUAL_RE = re.compile(r"cable input|voicemeeter (input|aux)|virtual cable|vb-audio|virtual audio", re.I)

ENGINES = [
    {"key": "dpdf8", "label": "DPDFNet8 48 kHz", "detail": "recomendado", "model": "dpdfnet8_48khz_hr", "bypass": False},
    {"key": "dpdf2", "label": "DPDFNet2 48 kHz", "detail": "mas liviano", "model": "dpdfnet2_48khz_hr", "bypass": False},
    {"key": "bypass", "label": "Bypass", "detail": "sin procesar", "model": "", "bypass": True},
]


def _require_sd():
    if sd is None:
        raise RuntimeError("sounddevice no esta instalado: %s" % (_SD_ERROR,))


def list_audio_devices():
    """Devuelve (entradas, salidas) con los dispositivos WASAPI primero."""
    _require_sd()
    devs = sd.query_devices()
    apis = sd.query_hostapis()
    ins, outs = [], []
    for i, d in enumerate(devs):
        hi = d.get("hostapi")
        api = apis[hi]["name"] if hi is not None and hi < len(apis) else ""
        entry = {"index": i, "name": str(d["name"]), "hostapi": api}
        if d.get("max_input_channels", 0) > 0:
            ins.append(entry)
        if d.get("max_output_channels", 0) > 0:
            outs.append(entry)

    def order(e):
        return (0 if "wasapi" in e["hostapi"].lower() else 1, e["name"].lower())

    ins.sort(key=order)
    outs.sort(key=order)
    return ins, outs


def default_input_index(ins):
    _require_sd()
    try:
        idx = int(sd.default.device[0])
        if any(e["index"] == idx for e in ins):
            return idx
    except Exception:
        pass
    for e in ins:
        if "wasapi" in e["hostapi"].lower():
            return e["index"]
    return ins[0]["index"] if ins else -1


def default_output_index(outs):
    _require_sd()
    try:
        idx = int(sd.default.device[1])
        if any(e["index"] == idx for e in outs):
            return idx
    except Exception:
        pass
    for e in outs:
        if "wasapi" in e["hostapi"].lower():
            return e["index"]
    return outs[0]["index"] if outs else -1


def find_virtual_output(outs):
    for e in outs:
        if VIRTUAL_RE.search(e["name"]):
            return e
    return None


def resolve_device(spec, devices, fallback=None):
    if spec is None or spec == "":
        return fallback
    if isinstance(spec, int):
        return spec if any(e["index"] == spec for e in devices) else fallback
    s = str(spec).strip().lower()
    if s.isdigit():
        idx = int(s)
        return idx if any(e["index"] == idx for e in devices) else fallback
    for e in devices:
        if s == e["name"].lower():
            return e["index"]
    for e in devices:
        if s in e["name"].lower():
            return e["index"]
    return fallback


def _peaking(f0, q, gain_db, fs=SR):
    """Biquad peaking RBJ (devuelve b, a normalizados)."""
    a_gain = 10.0 ** (gain_db / 40.0)
    w0 = 2.0 * np.pi * f0 / fs
    alpha = np.sin(w0) / (2.0 * q)
    cos_w0 = np.cos(w0)
    b = np.array([1.0 + alpha * a_gain, -2.0 * cos_w0, 1.0 - alpha * a_gain], dtype=np.float64)
    a = np.array([1.0 + alpha / a_gain, -2.0 * cos_w0, 1.0 - alpha / a_gain], dtype=np.float64)
    return b / a[0], a / a[0]


def _highshelf(f0, gain_db, slope=0.8, fs=SR):
    a_gain = 10.0 ** (gain_db / 40.0)
    w0 = 2.0 * np.pi * f0 / fs
    alpha = np.sin(w0) / 2.0 * np.sqrt((a_gain + 1.0 / a_gain) * (1.0 / slope - 1.0) + 2.0)
    cos_w0 = np.cos(w0)
    sqrt_a_2alpha = 2.0 * np.sqrt(a_gain) * alpha
    b = np.array([
        a_gain * ((a_gain + 1.0) + (a_gain - 1.0) * cos_w0 + sqrt_a_2alpha),
        -2.0 * a_gain * ((a_gain - 1.0) + (a_gain + 1.0) * cos_w0),
        a_gain * ((a_gain + 1.0) + (a_gain - 1.0) * cos_w0 - sqrt_a_2alpha),
    ], dtype=np.float64)
    a = np.array([
        (a_gain + 1.0) - (a_gain - 1.0) * cos_w0 + sqrt_a_2alpha,
        2.0 * ((a_gain - 1.0) - (a_gain + 1.0) * cos_w0),
        (a_gain + 1.0) - (a_gain - 1.0) * cos_w0 - sqrt_a_2alpha,
    ], dtype=np.float64)
    return b / a[0], a / a[0]


class Enhancement:
    """Cadena de mejoras opcional: EQ (cuerpo/claridad/aire), compresor, ganancia y limitador.

    Todos los valores por defecto son neutros (0 dB, sin compresion, limitador -1 dBFS)
    para que sin tocar nada el sonido sea el de DPDFNet.
    """

    def __init__(self, cfg=None, fs=SR):
        cfg = cfg or {}
        self.fs = fs
        self.gain_db = float(cfg.get("gain_db", 0.0) or 0.0)
        self.body_db = float(cfg.get("body_db", 0.0) or 0.0)
        self.clarity_db = float(cfg.get("clarity_db", 0.0) or 0.0)
        self.air_db = float(cfg.get("air_db", 0.0) or 0.0)
        self.compression = float(cfg.get("compression", 0.0) or 0.0)
        self.limiter = bool(cfg.get("limiter", True))
        self._filters = []
        if abs(self.body_db) > 0.05:
            self._add_filter(_peaking(180.0, 0.9, self.body_db, fs))
        if abs(self.clarity_db) > 0.05:
            self._add_filter(_peaking(3200.0, 0.9, self.clarity_db, fs))
        if abs(self.air_db) > 0.05:
            self._add_filter(_highshelf(8500.0, self.air_db, 0.8, fs))
        self._gain = 10.0 ** (self.gain_db / 20.0)
        self._comp_on = self.compression > 0.5
        if self._comp_on:
            self._ratio = 1.0 + 3.0 * min(100.0, max(0.0, self.compression)) / 100.0
            self._thresh_db = -18.0
        self._att = float(np.exp(-1.0 / (0.005 * fs)))
        self._rel = float(np.exp(-1.0 / (0.100 * fs)))
        self._env = 0.0
        self._lim_gain = 1.0
        self._lim_ceiling = 10.0 ** (-1.0 / 20.0)  # -1 dBFS
        self._lim_rel = float(np.exp(-1.0 / (0.080 * fs)))

    def _add_filter(self, coeffs):
        b, a = coeffs
        self._filters.append([b, a, np.zeros(max(len(a), len(b)) - 1, dtype=np.float64)])

    def active(self):
        return bool(
            self._filters
            or self._comp_on
            or abs(self._gain - 1.0) > 1e-4
            or self.limiter
        )

    def apply(self, x):
        y = np.asarray(x, dtype=np.float32)
        if y.size == 0:
            return y
        for f in self._filters:
            b, a, zi = f
            out, zf = lfilter(b, a, y, zi=zi)
            f[2] = zf
            y = out.astype(np.float32, copy=False)
        if not self._comp_on and not self.limiter:
            if abs(self._gain - 1.0) > 1e-6:
                y = (y * self._gain).astype(np.float32, copy=False)
            return y

        n = len(y)
        out = np.empty(n, dtype=np.float32)
        env = self._env
        lim = self._lim_gain
        att, rel = self._att, self._rel
        lim_rel = self._lim_rel
        ceiling = self._lim_ceiling
        comp_on = self._comp_on
        if comp_on:
            ratio = self._ratio
            th = self._thresh_db
            slope = 1.0 - 1.0 / ratio
        gain = self._gain
        limiter = self.limiter
        for i in range(n):
            s = float(y[i])
            if comp_on:
                ax = s if s >= 0.0 else -s
                if ax > env:
                    env = att * env + (1.0 - att) * ax
                else:
                    env = rel * env + (1.0 - rel) * ax
                env_db = 20.0 * np.log10(env + 1e-9)
                if env_db > th:
                    gr_db = -(env_db - th) * slope
                    s *= 10.0 ** (gr_db / 20.0)
            s *= gain
            if limiter:
                mag = s if s >= 0.0 else -s
                if mag * lim > ceiling and mag > 1e-9:
                    lim = ceiling / mag
                    if lim > 1.0:
                        lim = 1.0
                else:
                    lim = 1.0 - (1.0 - lim) * lim_rel
                s *= lim
            out[i] = s
        self._env = env
        self._lim_gain = lim
        return out


class _SpeakerGate:
    """Clasificador de hablante en segundo plano sobre el audio ya mejorado."""

    def __init__(self, files, mode, threshold, dpdf_model):
        import spk_gate as sg
        self.sg = sg
        os.environ["OPENKRISP_DPDF_MODEL"] = dpdf_model or "dpdfnet8_48khz_hr"
        model_path = SPK_MODEL
        alt = Path(__file__).resolve().parent / "models" / "3dspeaker_eres2net_base.onnx"
        if not model_path.exists() and alt.exists():
            model_path = alt
        if not model_path.exists():
            raise RuntimeError("falta el modelo de huella de voz: %s (ejecuta instalar.bat)" % model_path)
        self.mode = mode
        self.emb = sg.Embedder(str(model_path))
        all_e = []
        for f in files:
            if not Path(f).exists():
                raise RuntimeError("no existe el WAV de voz: %s" % f)
            all_e.extend(sg.enroll(self.emb, f, enhance=True))
        self.target = np.mean(all_e, axis=0)
        self.target /= np.linalg.norm(self.target) + 1e-9
        if threshold is None:
            if len(all_e) >= 2:
                sims = [float(all_e[i] @ all_e[j]) for i in range(len(all_e)) for j in range(i + 1, len(all_e))]
                self.threshold = float(np.clip(np.median(sims) - 0.07, 0.52, 0.70))
            else:
                self.threshold = 0.58
        else:
            self.threshold = float(threshold)
        self.desired_open = 1.0 if mode == "exclude" else 0.0
        self.cur_gain = self.desired_open
        self.last_score = None
        self._lock = threading.Lock()
        self._hist = deque()
        self._samples = 0
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._loop, daemon=True)
        self._thread.start()

    def push(self, y):
        arr = np.array(y, dtype=np.float32, copy=True)
        with self._lock:
            self._hist.append(arr)
            self._samples += len(arr)
            while self._samples - len(self._hist[0]) >= 3 * SR and len(self._hist) > 1:
                self._samples -= len(self._hist.popleft())

    def apply(self, y):
        with self._lock:
            target = float(self.desired_open)
        n = len(y)
        if abs(self.cur_gain - target) < 1e-4:
            self.cur_gain = target
            return y * target
        tau = 0.02 if target > self.cur_gain else 0.12
        tt = np.arange(n, dtype=np.float32) / SR
        curve = (target + (self.cur_gain - target) * np.exp(-tt / tau)).astype(np.float32)
        self.cur_gain = float(curve[-1])
        return y * curve

    def _loop(self):
        while not self._stop.wait(0.5):
            with self._lock:
                if not self._hist:
                    continue
                parts, total = [], 0
                for b in reversed(self._hist):
                    parts.append(b)
                    total += len(b)
                    if total >= 2 * SR:
                        break
                hist = np.concatenate(parts[::-1])[-2 * SR:]
            try:
                if self.sg.speech_ratio(hist) < 0.2:
                    continue
                e = self.emb.embed(hist)
                if e is None:
                    continue
                score = float(self.target @ e)
                matched = score >= self.threshold
                want_open = (not matched) if self.mode == "exclude" else matched
                with self._lock:
                    self.desired_open = 1.0 if want_open else 0.0
                    self.last_score = score
            except Exception:
                continue

    def close(self):
        self._stop.set()
        self._thread.join(timeout=1.5)


class Engine:
    def __init__(self):
        self.state = "stopped"  # stopped | starting | running | stopping | error
        self.error = ""
        self.uptime = 0
        self.levels = {"in": 0.0, "out": 0.0}
        self._cfg = {}
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._run_thread = None
        self._proc_thread = None
        self._in_stream = None
        self._out_stream = None
        self._monitor_stream = None
        self._in_q = queue.Queue(maxsize=400)
        self._out_q = queue.Queue(maxsize=400)
        self._monitor_q = queue.Queue(maxsize=400)

    # ------------------------------------------------------------ API UI/CLI
    def status(self):
        return {
            "state": self.state,
            "error": self.error,
            "uptime_s": self.uptime,
            "level_in": float(self.levels["in"]),
            "level_out": float(self.levels["out"]),
        }

    def start_async(self, cfg):
        with self._lock:
            if self.state in ("starting", "running", "stopping"):
                return
            self._cfg = dict(cfg)
            self.state = "starting"
            self.error = ""
            self.uptime = 0
            self.levels = {"in": 0.0, "out": 0.0}
            self._stop = threading.Event()
            for q in (self._in_q, self._out_q, self._monitor_q):
                while not q.empty():
                    try: q.get_nowait()
                    except queue.Empty: break
            self._run_thread = threading.Thread(target=self._run, daemon=True)
            self._run_thread.start()

    def stop_async(self):
        with self._lock:
            if self.state == "running":
                self.state = "stopping"
            self._stop.set()

    def stop_and_wait(self, timeout=5.0):
        self.stop_async()
        t = self._run_thread
        if t is not None:
            t.join(timeout=timeout)

    # --------------------------------------------------------------- audio cb
    def _in_cb(self, indata, frames, time_info, status):
        arr = indata[:, 0] if indata.ndim > 1 else indata
        try:
            self._in_q.put_nowait(np.array(arr, dtype=np.float32, copy=True))
        except queue.Full:
            pass

    @staticmethod
    def _fill_out(outdata, frames, q):
        try:
            blk = q.get_nowait()
        except queue.Empty:
            blk = None
        if outdata.ndim > 1:
            ch = outdata.shape[1]
            if blk is None:
                outdata[:, :] = 0
            else:
                n = min(frames, len(blk))
                outdata[:n, 0] = blk[:n]
                if n < frames:
                    outdata[n:, 0] = 0
                if ch > 1:
                    outdata[:, 1:] = 0
        else:
            if blk is None:
                outdata[:] = 0
            else:
                n = min(frames, len(blk))
                outdata[:n] = blk[:n]
                if n < frames:
                    outdata[n:] = 0

    def _out_cb(self, outdata, frames, time_info, status):
        self._fill_out(outdata, frames, self._out_q)

    def _monitor_cb(self, outdata, frames, time_info, status):
        self._fill_out(outdata, frames, self._monitor_q)

    def _process_loop(self, enh, gate, monitor_active=False, fx=None):
        pending = np.zeros(0, dtype=np.float32)
        levels = self.levels

        def push(q, chunk):
            try:
                q.put_nowait(chunk)
            except queue.Full:
                try:
                    q.get_nowait()
                except queue.Empty:
                    pass
                try:
                    q.put_nowait(chunk)
                except queue.Full:
                    pass

        try:
            while not self._stop.is_set():
                try:
                    block = self._in_q.get(timeout=0.15)
                except queue.Empty:
                    continue
                rin = float(np.sqrt(np.mean(block * block)) + 1e-12)
                levels["in"] = (0.55 * levels["in"] + 0.45 * rin) if rin > levels["in"] else (0.8 * levels["in"] + 0.2 * rin)
                if enh is None:
                    y = block
                else:
                    out = enh.process(np.ascontiguousarray(block, dtype=np.float32), sample_rate=SR)
                    if len(out) == 0:
                        continue
                    y = np.asarray(out, dtype=np.float32)
                if gate is not None:
                    gate.push(y)
                    y = gate.apply(y)
                if fx is not None:
                    y = fx.apply(y)
                rout = float(np.sqrt(np.mean(y * y)) + 1e-12)
                levels["out"] = (0.55 * levels["out"] + 0.45 * rout) if rout > levels["out"] else (0.8 * levels["out"] + 0.2 * rout)
                pending = np.concatenate((pending, y.astype(np.float32)))
                while len(pending) >= BLOCK:
                    chunk = pending[:BLOCK].copy()
                    pending = pending[BLOCK:]
                    push(self._out_q, chunk)
                    if monitor_active:
                        push(self._monitor_q, chunk.copy())
        except Exception as e:
            self.error = "procesamiento: %s" % e
            self._stop.set()

    def _run(self):
        cfg = self._cfg
        enh = None
        gate = None
        err = ""
        try:
            _require_sd()
            in_idx = int(cfg.get("input_index", -1))
            out_idx = int(cfg.get("output_index", -1))
            if in_idx < 0 or out_idx < 0:
                raise RuntimeError("elige microfono de entrada y dispositivo de salida")
            bypass = bool(cfg.get("bypass", False))
            model = cfg.get("model") or "dpdfnet8_48khz_hr"
            if not bypass:
                import dpdfnet
                bundled = MODELS_DIR / (model + ".onnx")
                enh = dpdfnet.StreamEnhancer(
                    model=model, onnx_path=str(bundled) if bundled.exists() else None
                )
            vfiles = [f for f in cfg.get("voice_files", []) if f]
            vmode = cfg.get("voice_mode", "exclude")
            if not bypass and vfiles and vmode in ("exclude", "only"):
                gate = _SpeakerGate(vfiles, vmode, cfg.get("voice_threshold"), model)
            fx = None
            if not bypass:
                fx = Enhancement(cfg.get("fx") or {})
            monitor_enabled = bool(cfg.get("monitor_enabled", False))
            monitor_idx = int(cfg.get("monitor_output_index", -1) or -1)
            self._in_stream = sd.InputStream(
                device=in_idx, channels=1, samplerate=SR, blocksize=BLOCK, dtype="float32",
                callback=self._in_cb, latency="low",
            )
            self._out_stream = sd.OutputStream(
                device=out_idx, channels=1, samplerate=SR, blocksize=BLOCK, dtype="float32",
                callback=self._out_cb, latency="low",
            )
            if monitor_enabled and monitor_idx >= 0 and monitor_idx != out_idx:
                self._monitor_stream = sd.OutputStream(
                    device=monitor_idx, channels=1, samplerate=SR, blocksize=BLOCK, dtype="float32",
                    callback=self._monitor_cb, latency="low",
                )
            self._in_stream.start()
            self._out_stream.start()
            monitor_active = False
            if self._monitor_stream is not None:
                self._monitor_stream.start()
                monitor_active = True
            self._proc_thread = threading.Thread(
                target=self._process_loop, args=(enh, gate, monitor_active, fx), daemon=True
            )
            self._proc_thread.start()
            t0 = time.monotonic()
            with self._lock:
                self.state = "running"
            while not self._stop.wait(0.2):
                self.uptime = int(time.monotonic() - t0)
                if not self._proc_thread.is_alive():
                    if not self.error:
                        self.error = "el procesamiento de audio se detuvo"
                    break
        except Exception as e:
            err = str(e)
        finally:
            self._stop.set()
            if self._proc_thread is not None:
                self._proc_thread.join(timeout=2.0)
                self._proc_thread = None
            for s in (self._in_stream, self._out_stream, self._monitor_stream):
                if s is not None:
                    try:
                        s.stop()
                    except Exception:
                        pass
                    try:
                        s.close()
                    except Exception:
                        pass
            self._in_stream = None
            self._out_stream = None
            self._monitor_stream = None
            if gate is not None:
                try:
                    gate.close()
                except Exception:
                    pass
            with self._lock:
                if err and not self.error:
                    self.error = err
                self.state = "stopped"
                self.uptime = 0


def record_sample(device_index, seconds, out_path):
    """Graba una muestra mono 48 kHz float WAV desde el micro indicado."""
    _require_sd()
    frames = int(seconds * SR)
    data = sd.rec(frames, samplerate=SR, channels=1, dtype="float32", device=device_index)
    sd.wait()
    try:
        import soundfile as sf
        sf.write(str(out_path), np.asarray(data, dtype=np.float32).reshape(-1), SR, subtype="FLOAT")
    except ImportError:
        import wave, struct
        pcm = np.clip(np.asarray(data).reshape(-1) * 32767.0, -32768, 32767).astype("<i2")
        with wave.open(str(out_path), "wb") as w:
            w.setnchannels(1); w.setsampwidth(2); w.setframerate(SR)
            w.writeframes(pcm.tobytes())
    return str(out_path)
