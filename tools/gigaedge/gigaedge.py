"""Pure-Python port of the GigaEdge-Enhance native ONNX pipeline.

Faithful 1:1 port of the C++ reference (giga-edge-enhance v1.0.0) using
numpy + onnxruntime, so the demo needs no native toolchain. Windowing,
STFT/iSTFT, mask math, ONNX packing, streaming state machine, flush and
latency compensation all mirror the C++ sources (`core/src/windowing.cpp`,
`core/src/feature_extractor.cpp`, `core/src/feature_extractor_runner.cpp`,
`core/src/handler/denoiser_audio_handler.cpp`,
`core/util/onnx/denoise_onnx_runner.*`).

Only deviation: input/output rate conversion uses whole-file
`scipy.signal.resample_poly` instead of the streaming soxr resampler
(equivalent for file-based processing; the model itself always runs at its
native rate on a same-rate stream, exactly like the native pipeline).
"""

from __future__ import annotations

import numpy as np
import onnxruntime as ort

# ---------------------------------------------------------------------------
# Variant configuration (from <variant>/onnx/config.yaml in the model repo).
# model_type drives the mask-vs-spectrum semantics:
#   denoiser_discr_web_model  -> complex cIRM mask (quality48)
#   denoiser_discr_hq_model    -> magnitude-only mask + zero-chunk shortcut (fast8)
#   denoiser_hybrid_web_model  -> network output IS the enhanced spectrum
# ---------------------------------------------------------------------------
VARIANTS = {
    "quality48": {
        "sample_rate": 48000,
        "frame_size_ms": 32,
        "frame_stride_ms": 16,
        "model_type": "denoiser_discr_web_model",
    },
    "hybrid48": {
        "sample_rate": 48000,
        "frame_size_ms": 32,
        "frame_stride_ms": 16,
        "model_type": "denoiser_hybrid_web_model",
    },
    "fast8": {
        "sample_rate": 8000,
        "frame_size_ms": 32,
        "frame_stride_ms": 16,
        "model_type": "denoiser_discr_hq_model",
    },
}

CIRM_K = 10.0
CIRM_LIMIT = 9.9


def _frame_size_samples(variant: dict) -> int:
    return int(round(1e-3 * variant["frame_size_ms"] * variant["sample_rate"]))


def _hop_samples(variant: dict) -> int:
    return int(round(1e-3 * variant["frame_stride_ms"] * variant["sample_rate"]))


def _num_frames(size: int, frame_size: int, hop: int) -> int:
    """FeatureParams::num_frames."""
    if size < frame_size:
        return 0
    return 1 + int(np.floor((size - frame_size) / hop))


def _resample(audio: np.ndarray, src_rate: int, dst_rate: int) -> np.ndarray:
    from scipy.signal import resample_poly

    g = np.gcd(int(src_rate), int(dst_rate))
    return resample_poly(audio, dst_rate // g, src_rate // g).astype(np.float32)


# ---------------------------------------------------------------------------
# Periodic Hann windowing (windowing.cpp). `coefs` conceptually holds n + 1
# entries: coefs[i] = 0.5*(1-cos(2*pi*i/n)) for i in [0, n), coefs[n] = 0.
# ---------------------------------------------------------------------------
class Windowing:
    def __init__(self, n: int, hop: int) -> None:
        self.n = n
        self.hop = hop
        idx = np.arange(n + 1, dtype=np.float64)
        coefs = 0.5 * (1.0 - np.cos(2.0 * np.pi * idx / n))
        coefs[n] = 0.0
        self.coefs = coefs.astype(np.float32)
        self.coefs2 = (self.coefs * self.coefs).astype(np.float32)

    def apply_frame(self, frame: np.ndarray) -> None:
        """Analysis window (apply_frame_in_place): frame[i] *= coefs[i]."""
        frame *= self.coefs[: self.n]

    def apply_signal(self, signal: np.ndarray) -> None:
        """Synthesis window (apply_in_place): sample[pos] *= coefs[pos % n]."""
        reps = signal.shape[0] // self.n
        signal *= np.tile(self.coefs[: self.n], reps)

    def sum_square(self, buf: np.ndarray) -> None:
        """Dual-counter normalization (sum_square_in_place) of the n+hop buffer."""
        L = buf.shape[0]
        pos = np.arange(L, dtype=np.int64)
        idx = pos % (self.n + 1)  # counter n: wraps at coefs.size() == n + 1
        i = pos % self.n  # counter i: wraps at n (periodic window)
        c_n = self.coefs[idx]
        active = c_n > 1e-5
        addition = np.zeros(L, dtype=np.float32)
        inner = active & (self.hop < idx) & (idx < (L - self.hop))
        addition[inner] = self.coefs2[(idx[inner] - self.hop) % (self.n + 1)]
        denom = self.coefs2[i].astype(np.float64) + addition.astype(np.float64)
        with np.errstate(divide="ignore", invalid="ignore"):
            out = buf.astype(np.float64) / denom
        buf[:] = np.where(active, out.astype(np.float32), buf)


# ---------------------------------------------------------------------------
# STFT / iSTFT (feature_extractor.cpp, fft_calculator.cpp, ifft_calculator.cpp)
# ---------------------------------------------------------------------------
def stft(waveform: np.ndarray, n: int, hop: int, win: Windowing) -> np.ndarray:
    """Complex spectrogram [T, n // 2 + 1]; pocketfft r2c FORWARD == np.fft.rfft."""
    frames = _num_frames(waveform.shape[0], n, hop)
    feats = n // 2 + 1
    out = np.empty((frames, feats), dtype=np.complex64)
    for f in range(frames):
        frame = waveform[f * hop : f * hop + n].astype(np.float32).copy()
        win.apply_frame(frame)
        out[f] = np.fft.rfft(frame).astype(np.complex64)  # nfft == n
    return out


def istft_pair(prev: np.ndarray, cur: np.ndarray, win: Windowing) -> np.ndarray:
    """iSTFT of two adjacent frames -> hop samples (frames_num_for_istft == 2)."""
    n = win.n
    hop = win.hop
    feats = n // 2 + 1

    def full(frame: np.ndarray) -> np.ndarray:
        spec = np.zeros(n, dtype=np.complex128)
        spec[:feats] = frame.astype(np.complex128)
        spec[0] = complex(spec[0].real, 0.0)
        spec[n // 2] = complex(spec[n // 2].real, 0.0)
        spec[n - 1 : 0 : -1][: feats - 1] = np.conj(spec[1:feats])
        return spec

    signal0 = np.fft.irfft(full(prev), n=n).astype(np.float32)
    signal1 = np.fft.irfft(full(cur), n=n).astype(np.float32)
    win.apply_signal(signal0)
    win.apply_signal(signal1)

    lookuped = np.zeros(n + hop, dtype=np.float32)
    lookuped[0:n] += signal0  # lookup_add: frame 0 at offset 0
    lookuped[hop : hop + n] += signal1  # frame 1 at offset hop
    win.sum_square(lookuped)
    return lookuped[hop : 2 * hop].copy()


# ---------------------------------------------------------------------------
# cIRM decompression + mask application (feature_extractor.cpp)
# ---------------------------------------------------------------------------
def decompress_cirm(mask: np.ndarray) -> np.ndarray:
    """Clamp to +/-CIRM_LIMIT then m = -K*ln((K-m)/(K+m))."""
    m = np.clip(mask.astype(np.float64), -CIRM_LIMIT, CIRM_LIMIT)
    return (-CIRM_K * np.log((CIRM_K - m) / (CIRM_K + m))).astype(np.float32)


def apply_mask(in_spec: np.ndarray, mask_re: np.ndarray, mask_im: np.ndarray, complex_mask: bool) -> np.ndarray:
    """calc_enhanced_parts_in_place: decompress the mask, apply to noisy spec."""
    mask_re = decompress_cirm(mask_re)
    mask_im = decompress_cirm(mask_im)
    abs_mask = np.sqrt(mask_re.astype(np.float64) ** 2 + mask_im.astype(np.float64) ** 2)
    if complex_mask:
        scale = np.maximum(abs_mask, 1.0)
        mr = (mask_re / scale).astype(np.float32)
        mi = (mask_im / scale).astype(np.float32)
        re = in_spec.real * mr - in_spec.imag * mi
        im = in_spec.real * mi + in_spec.imag * mr
    else:
        mult = np.minimum(abs_mask, 1.0).astype(np.float32)
        re = in_spec.real * mult
        im = in_spec.imag * mult
    return (re + 1j * im).astype(np.complex64)


# ---------------------------------------------------------------------------
# ONNX runner per variant (denoise_onnx_runner.*)
# ---------------------------------------------------------------------------
class OnnxRunner:
    """One ONNX session + the mutable recurrent state for one variant."""

    STATE_SPECS = {
        "quality48": [
            ("prev_fb_hidden_in", (2, 1, 256)),
            ("prev_fb_snr_noise_psd_in", (1, 160)),
            ("prev_fb_snr_noise_pg_in", (1, 160)),
            ("prev_sb_snr_noise_psd_in", (1, 160)),
            ("prev_sb_snr_noise_pg_in", (1, 160)),
            ("prev_fb_conv1_buf_in", (1, 320, 2)),
            ("prev_fb_conv3_buf_in", (1, 320, 2)),
        ],
        "hybrid48": [
            ("prev_fb_hidden_in", (2, 1, 256)),
            ("prev_fb_snr_noise_psd_in", (1, 160)),
            ("prev_fb_snr_prev_gamma_in", (1, 160)),
            ("prev_sb_snr_noise_psd_in", (1, 160)),
            ("prev_sb_snr_prev_gamma_in", (1, 160)),
            ("prev_b1_buf_in", (1, 320, 2)),
            ("prev_b3_buf_in", (1, 320, 2)),
            ("prev_stage2_hidden_in", (2, 1, 160, 64)),
        ],
        "fast8": [
            ("prev_fb_h_in", (2, 1, 96)),
            ("prev_fb_c_in", (2, 1, 96)),
            ("prev_fb_conv1_buf_in", (1, 272, 2)),
            ("prev_fb_conv3_buf_in", (1, 272, 2)),
        ],
    }

    def __init__(self, model_path: str, variant: str, engine_threads: int = 1) -> None:
        if variant not in VARIANTS:
            raise ValueError(f"Unknown variant: {variant}")
        self.variant = variant
        cfg = VARIANTS[variant]
        self.sample_rate = cfg["sample_rate"]
        self.model_type = cfg["model_type"]
        self.is_hybrid = self.model_type == "denoiser_hybrid_web_model"
        self.complex_mask = self.model_type == "denoiser_discr_web_model"
        self.skip_zero_chunks = self.model_type == "denoiser_discr_hq_model"  # config: skip_zeroed_chunks
        self.n = _frame_size_samples(cfg)
        self.hop = _hop_samples(cfg)
        self.feats = self.n // 2 + 1
        self.win = Windowing(self.n, self.hop)
        so = ort.SessionOptions()
        so.intra_op_num_threads = engine_threads
        so.inter_op_num_threads = 1
        self.session = ort.InferenceSession(str(model_path), sess_options=so, providers=["CPUExecutionProvider"])
        self.input_names = [i.name for i in self.session.get_inputs()]
        self.output_names = [o.name for o in self.session.get_outputs()]
        self.state_names = [name for name, _ in self.STATE_SPECS[variant]]
        self.state_shapes = {name: shape for name, shape in self.STATE_SPECS[variant]}
        self._reset_state()

    def _reset_state(self) -> None:
        self.state = {name: np.zeros(shape, dtype=np.float32) for name, shape in self.state_shapes.items()}

    # -- ONNX input packing -------------------------------------------------
    def _pack_input(self, spec: np.ndarray, num_frames: int) -> np.ndarray:
        """Freq-major packing: index (f * num_frames + t)."""
        if self.is_hybrid:  # noisy_ri[(f*num_frames + t)*2 + {0,1}]
            ri = np.empty((self.feats, num_frames, 2), dtype=np.float32)
            ri[:, :, 0] = np.transpose(spec).real
            ri[:, :, 1] = np.transpose(spec).imag
            return np.ascontiguousarray(ri.reshape(1, self.feats, num_frames, 2))
        mag = np.sqrt(spec.real.astype(np.float64) ** 2 + spec.imag.astype(np.float64) ** 2).astype(np.float32)
        flat = np.ascontiguousarray(np.transpose(mag).reshape(-1))  # [f * num_frames + t]
        if self.variant == "quality48":
            return flat.reshape(1, 1, self.feats, num_frames)
        return flat.reshape(1, self.feats, num_frames)

    def _store_states(self, outs: list) -> None:
        """parse_results: each state gets the first `size` elements of its output."""
        for name, out in zip(self.state_names, outs):
            wanted = self.state[name]
            flat = np.asarray(out, dtype=np.float32).reshape(-1)
            if self.is_hybrid and flat.size != wanted.size:
                raise RuntimeError("Hybrid recurrent output size mismatch")
            if flat.size < wanted.size:
                raise RuntimeError(f"Recurrent output {name} too small: {flat.size} < {wanted.size}")
            self.state[name] = np.ascontiguousarray(flat[: wanted.size].reshape(wanted.shape))

    def _infer_frame(self, spec: np.ndarray) -> np.ndarray:
        """Run one STFT frame through the model; return the enhanced spectrum."""
        feeds = {self.input_names[0]: self._pack_input(spec[None, :], 1)}
        for name in self.state_names:
            feeds[name] = self.state[name]
        outs = self.session.run(self.output_names, feeds)
        self._store_states(outs[:-1])
        # unpack_complex_mask: src[(f*num_frames + t)*2 + {0,1}] -> dst[t*feats + f]
        ri = np.asarray(outs[-1], dtype=np.float32).reshape(self.feats, 1, 2)
        re = np.ascontiguousarray(ri[:, 0, 0])
        im = np.ascontiguousarray(ri[:, 0, 1])
        if self.is_hybrid:  # network output IS the enhanced spectrum
            return (re + 1j * im).astype(np.complex64)
        return apply_mask(spec, re, im, self.complex_mask)

    # -- streaming state machine (denoiser_audio_handler.cpp) ----------------
    def _process_mono(self, audio: np.ndarray) -> np.ndarray:
        """Same-rate hop-by-hop file path; returns the raw (H+1)*hop stream."""
        self._reset_state()
        prev_chunk: np.ndarray | None = None
        prev_spec: np.ndarray | None = None
        outputs: list[np.ndarray] = []
        hop = self.hop

        def is_zeroed(chunk: np.ndarray) -> bool:
            return bool(np.all(np.abs(chunk) <= 0.0) and np.isfinite(chunk).all())

        def process_hop(chunk: np.ndarray, allow_zero_shortcut: bool) -> None:
            nonlocal prev_chunk, prev_spec
            skip = allow_zero_shortcut and self.skip_zero_chunks and is_zeroed(chunk)
            # Waveform assembly + prev_chunk update always run (C++ order).
            if prev_chunk is None:
                # prepare_first_input_frame: [0] + reversed(first hop) + chunk[1:]
                prev_chunk = chunk[-hop:].copy()
                waveform = np.concatenate(
                    (np.zeros(1, dtype=np.float32), chunk[:hop][::-1], chunk[1:])
                ).astype(np.float32)
            else:
                waveform = np.concatenate((prev_chunk, chunk)).astype(np.float32)
                prev_chunk = chunk[-min(hop, chunk.shape[0]) :].copy()
            if skip:
                outputs.append(chunk.copy())
                return
            spec = stft(waveform, self.n, hop, self.win)[0]
            new_spec = self._infer_frame(spec)
            if prev_spec is None:  # handle_model_output Case 1: warm-up
                prev_spec = new_spec.copy()
                outputs.append(np.zeros(hop, dtype=np.float32))
            else:  # Case 2: overlap-add previous + current
                outputs.append(istft_pair(prev_spec, new_spec, self.win))
                prev_spec = new_spec.copy()

        complete = audio.shape[0] // hop * hop
        for off in range(0, complete, hop):
            process_hop(audio[off : off + hop], True)
        tail = audio[complete:]
        if tail.shape[0]:
            process_hop(np.pad(tail, (0, hop - tail.shape[0])), True)
        # finalize_inference: ctx_len == 0 -> exactly one zero-context chunk.
        process_hop(np.zeros(hop, dtype=np.float32), False)

        return np.concatenate(outputs) if outputs else np.zeros(0, dtype=np.float32)

    # -- public API ----------------------------------------------------------
    def enhance(self, audio: np.ndarray, sample_rate: int) -> np.ndarray:
        """Enhance a mono/stereo float32 waveform; returns float32 at `sample_rate`.

        Mirrors the Python SDK's `Denoiser.process`: each channel runs through
        an independent model context, and the result is trimmed by one frame of
        algorithmic latency and cut to the input length.
        """
        values = np.asarray(audio, dtype=np.float32)
        if values.ndim == 1:
            values = values[:, None]
        if values.ndim != 2:
            raise ValueError("audio must be (samples,) or (samples, channels)")
        if not np.isfinite(values).all():
            raise ValueError("Audio samples must be finite")
        in_rate = int(sample_rate)
        n_in = values.shape[0]
        if n_in == 0:
            return np.zeros(0, dtype=np.float32) if audio.ndim == 1 else np.zeros((0, values.shape[1]), dtype=np.float32)

        channels = []
        for ch in range(values.shape[1]):
            mono = np.ascontiguousarray(values[:, ch])
            if in_rate != self.sample_rate:
                mono = _resample(mono, in_rate, self.sample_rate)
            out = self._process_mono(mono)
            if in_rate != self.sample_rate:
                out = _resample(out, self.sample_rate, in_rate)
            channels.append(out)

        # Latency compensation (Python SDK Denoiser.process / DenoiserStream):
        # latency_frames = 1; latency_samples in output-rate samples.
        start = (self.hop * in_rate + self.sample_rate // 2) // self.sample_rate
        expected = (n_in * in_rate + in_rate - 1) // in_rate  # ceil(n_in * out/in) == n_in
        result = np.empty((expected, values.shape[1]), dtype=np.float32)
        for ch, out in enumerate(channels):
            trimmed = out[start : start + expected]
            if trimmed.shape[0] < expected:  # rate-conversion rounding guard
                trimmed = np.pad(trimmed, (0, expected - trimmed.shape[0]))
            result[:, ch] = trimmed
        if np.asarray(audio).ndim == 1:
            return np.ascontiguousarray(result[:, 0])
        return np.ascontiguousarray(result)
