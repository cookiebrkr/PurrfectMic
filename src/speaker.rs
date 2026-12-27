//! Filtro de hablante (huella de voz) en Rust.
//!
//! Usa la C API de sherpa-onnx (cargada dinamicamente con libloading) para calcular
//! embeddings ERes2Net y replica la logica de tools/speaker/spk_gate.py:
//! matricula de una o mas muestras, umbral adaptativo, remuestreo polyphase Kaiser y
//! compuerta temporal con suavizado de ganancia.

use std::ffi::{c_char, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use libloading::Library;

use crate::dpdf::DpdfNet;

pub const SR: usize = 48_000;
pub const EMB_SR: usize = 16_000;

#[repr(C)]
struct ExtractorConfig {
    model: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
}

pub struct EnhanceConfig {
    pub model: PathBuf,
    pub ort_lib: PathBuf,
    pub threads: usize,
}

pub struct SpeakerExtractor {
    _lib: Arc<Library>,
    ptr: *const c_void,
    dim: usize,
    create_stream: unsafe extern "C" fn(*const c_void) -> *const c_void,
    destroy_stream: unsafe extern "C" fn(*const c_void),
    accept_waveform: unsafe extern "C" fn(*const c_void, i32, *const f32, i32),
    input_finished: unsafe extern "C" fn(*const c_void),
    is_ready: unsafe extern "C" fn(*const c_void, *const c_void) -> i32,
    compute_embedding: unsafe extern "C" fn(*const c_void, *const c_void) -> *const f32,
    destroy_embedding: unsafe extern "C" fn(*const f32),
    destroy_extractor: unsafe extern "C" fn(*const c_void),
}

unsafe fn load_sym<T: Copy>(lib: &Library, name: &[u8]) -> Result<T> {
    let sym = lib.get::<T>(name).with_context(|| {
        format!(
            "simbolo no encontrado en la libreria sherpa-onnx: {}",
            String::from_utf8_lossy(&name[..name.len().saturating_sub(1)])
        )
    })?;
    Ok(*sym)
}

impl SpeakerExtractor {
    pub fn new(lib_path: &Path, model_path: &Path, threads: i32) -> Result<Self> {
        if !lib_path.is_file() {
            bail!("no existe la libreria sherpa-onnx: {}", lib_path.display());
        }
        if !model_path.is_file() {
            bail!("no existe el modelo de voz: {}", model_path.display());
        }
        let lib = Arc::new(
            unsafe { Library::new(lib_path) }
                .with_context(|| format!("no se pudo cargar {}", lib_path.display()))?,
        );
        unsafe {
            let create: unsafe extern "C" fn(*const ExtractorConfig) -> *const c_void = load_sym(
                &lib,
                b"SherpaOnnxCreateSpeakerEmbeddingExtractor\0",
            )?;
            let destroy_extractor: unsafe extern "C" fn(*const c_void) = load_sym(
                &lib,
                b"SherpaOnnxDestroySpeakerEmbeddingExtractor\0",
            )?;
            let get_dim: unsafe extern "C" fn(*const c_void) -> i32 = load_sym(
                &lib,
                b"SherpaOnnxSpeakerEmbeddingExtractorDim\0",
            )?;
            let create_stream: unsafe extern "C" fn(*const c_void) -> *const c_void = load_sym(
                &lib,
                b"SherpaOnnxSpeakerEmbeddingExtractorCreateStream\0",
            )?;
            let is_ready: unsafe extern "C" fn(*const c_void, *const c_void) -> i32 = load_sym(
                &lib,
                b"SherpaOnnxSpeakerEmbeddingExtractorIsReady\0",
            )?;
            let compute_embedding: unsafe extern "C" fn(*const c_void, *const c_void) -> *const f32 =
                load_sym(
                    &lib,
                    b"SherpaOnnxSpeakerEmbeddingExtractorComputeEmbedding\0",
                )?;
            let destroy_embedding: unsafe extern "C" fn(*const f32) = load_sym(
                &lib,
                b"SherpaOnnxSpeakerEmbeddingExtractorDestroyEmbedding\0",
            )?;
            let destroy_stream: unsafe extern "C" fn(*const c_void) =
                load_sym(&lib, b"SherpaOnnxDestroyOnlineStream\0")?;
            let accept_waveform: unsafe extern "C" fn(*const c_void, i32, *const f32, i32) =
                load_sym(&lib, b"SherpaOnnxOnlineStreamAcceptWaveform\0")?;
            let input_finished: unsafe extern "C" fn(*const c_void) =
                load_sym(&lib, b"SherpaOnnxOnlineStreamInputFinished\0")?;

            let model_c = CString::new(model_path.to_string_lossy().as_bytes())
                .map_err(|_| anyhow!("ruta de modelo con byte nulo"))?;
            let provider_c = CString::new("cpu").unwrap();
            let cfg = ExtractorConfig {
                model: model_c.as_ptr(),
                num_threads: threads.max(1),
                debug: 0,
                provider: provider_c.as_ptr(),
            };
            let ptr = create(&cfg);
            if ptr.is_null() {
                bail!(
                    "no se pudo crear el extractor de voz con {}",
                    model_path.display()
                );
            }
            let dim = get_dim(ptr) as usize;
            if dim == 0 {
                destroy_extractor(ptr);
                bail!("el modelo de voz devolvio dimension 0");
            }
            Ok(Self {
                _lib: lib,
                ptr,
                dim,
                create_stream,
                destroy_stream,
                accept_waveform,
                input_finished,
                is_ready,
                compute_embedding,
                destroy_embedding,
                destroy_extractor,
            })
        }
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    pub fn embed(&self, x48: &[f32]) -> Option<Vec<f32>> {
        if x48.len() < SR * 3 / 10 {
            return None;
        }
        let x16 = resample_poly(x48, 1, 3);
        unsafe {
            let stream = (self.create_stream)(self.ptr);
            if stream.is_null() {
                return None;
            }
            (self.accept_waveform)(stream, EMB_SR as i32, x16.as_ptr(), x16.len() as i32);
            (self.input_finished)(stream);
            let ready = (self.is_ready)(self.ptr, stream) == 1;
            let mut out = None;
            if ready {
                let ptr = (self.compute_embedding)(self.ptr, stream);
                if !ptr.is_null() {
                    let e = std::slice::from_raw_parts(ptr, self.dim).to_vec();
                    (self.destroy_embedding)(ptr);
                    let norm = e.iter().map(|v| v * v).sum::<f32>().sqrt();
                    if norm > 0.0 {
                        out = Some(e.into_iter().map(|v| v / norm).collect());
                    }
                }
            }
            (self.destroy_stream)(stream);
            out
        }
    }
}

impl Drop for SpeakerExtractor {
    fn drop(&mut self) {
        unsafe {
            (self.destroy_extractor)(self.ptr);
        }
    }
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    let y = x * x / 4.0;
    for k in 1..60 {
        term *= y / (k as f64 * k as f64);
        sum += term;
        if term.abs() < 1e-15 * sum.abs() {
            break;
        }
    }
    sum
}

fn firwin_lowpass(taps: usize, fc_nyq: f64, beta: f64) -> Vec<f64> {
    let mid = (taps - 1) as f64 / 2.0;
    let denom = bessel_i0(beta);
    let mut h = Vec::with_capacity(taps);
    for i in 0..taps {
        let n = i as f64 - mid;
        let x = fc_nyq * n;
        let sinc = if x.abs() < 1e-12 {
            1.0
        } else {
            let px = std::f64::consts::PI * x;
            px.sin() / px
        };
        let r = 2.0 * i as f64 / (taps as f64 - 1.0) - 1.0;
        let arg = beta * (1.0 - r * r).max(0.0).sqrt();
        let w = bessel_i0(arg) / denom;
        h.push(fc_nyq * sinc * w);
    }
    let sum: f64 = h.iter().sum();
    if sum.abs() > 0.0 {
        for v in &mut h {
            *v /= sum;
        }
    }
    h
}

/// Remuestreo racional equivalente a scipy.signal.resample_poly con ventana Kaiser(5).
pub fn resample_poly(x: &[f32], up_in: usize, down_in: usize) -> Vec<f32> {
    if x.is_empty() || up_in == down_in {
        return x.to_vec();
    }
    let g = gcd(up_in, down_in);
    let up = up_in / g;
    let down = down_in / g;
    let n_in = x.len();
    let n_out = (n_in * up + down - 1) / down;
    let max_rate = up.max(down);
    let half_len = 10 * max_rate;
    let taps = 2 * half_len + 1;
    let fc = 1.0 / max_rate as f64;
    let mut h = firwin_lowpass(taps, fc, 5.0);
    let scale = up as f64;
    for v in &mut h {
        *v *= scale;
    }
    let n_pre_pad = down - (half_len % down);
    let n_pre_remove = (half_len + n_pre_pad) / down;
    let mut h_pad = Vec::with_capacity(n_pre_pad + h.len());
    h_pad.resize(n_pre_pad, 0.0);
    h_pad.extend_from_slice(&h);
    // n_post_pad es 0 en la practica para estos factores; se replica el calculo de scipy.
    loop {
        let total_up = ((n_in - 1) * up + 1) + h_pad.len() - 1;
        let out_len = (total_up + down - 1) / down;
        if out_len >= n_out + n_pre_remove {
            break;
        }
        h_pad.push(0.0);
    }

    let mut out = Vec::with_capacity(n_out);
    let h_len = h_pad.len();
    for idx in 0..n_out {
        let q = ((n_pre_remove + idx) * down) as i64;
        let rem = q.rem_euclid(up as i64) as usize;
        let mut sum = 0.0f64;
        let mut j = rem;
        while j < h_len && (j as i64) <= q {
            let xi = ((q - j as i64) / up as i64) as usize;
            if xi < n_in {
                sum += h_pad[j] * x[xi] as f64;
            }
            j += up;
        }
        out.push(sum as f32);
    }
    out
}

pub fn resample_to(x: &[f32], src_sr: u32, dst_sr: u32) -> Vec<f32> {
    if src_sr == dst_sr || x.is_empty() {
        return x.to_vec();
    }
    let g = gcd(src_sr as usize, dst_sr as usize);
    resample_poly(x, (dst_sr as usize) / g, (src_sr as usize) / g)
}

pub fn resample_48_to_16(x48: &[f32]) -> Vec<f32> {
    resample_poly(x48, 1, 3)
}

pub fn speech_ratio(x48: &[f32], frame: usize, thresh_db: f32) -> f32 {
    let k = x48.len() / frame;
    if k == 0 {
        return 0.0;
    }
    let mut count = 0usize;
    for i in 0..k {
        let fr = &x48[i * frame..(i + 1) * frame];
        let mean = fr.iter().map(|v| v * v).sum::<f32>() / frame as f32;
        let db = 20.0 * (mean.sqrt() + 1e-12).log10();
        if db > thresh_db {
            count += 1;
        }
    }
    count as f32 / k as f32
}

pub fn read_wav_mono_48k(path: &Path) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::open(path)
        .with_context(|| format!("no se pudo abrir WAV {}", path.display()))?;
    let spec = reader.spec();
    let data: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Float, _) => reader
            .samples::<f32>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .with_context(|| format!("leer {}", path.display()))?,
        (hound::SampleFormat::Int, 16) => reader
            .samples::<i16>()
            .map(|s| s.map(|v| v as f32 / 32768.0))
            .collect::<std::result::Result<Vec<_>, _>>()
            .with_context(|| format!("leer {}", path.display()))?,
        (hound::SampleFormat::Int, 24) | (hound::SampleFormat::Int, 32) => {
            let scale = (1u64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 / scale))
                .collect::<std::result::Result<Vec<_>, _>>()
                .with_context(|| format!("leer {}", path.display()))?
        }
        (fmt, bits) => bail!(
            "formato WAV no soportado en {}: {:?} {} bits",
            path.display(),
            fmt,
            bits
        ),
    };
    let channels = spec.channels.max(1) as usize;
    let mono: Vec<f32> = if channels == 1 {
        data
    } else {
        data.chunks_exact(channels)
            .map(|c| c.iter().sum::<f32>() / channels as f32)
            .collect()
    };
    Ok(resample_to(&mono, spec.sample_rate, SR as u32))
}

fn enhance_with_dpdfnet(w: &[f32], cfg: &EnhanceConfig) -> Result<Vec<f32>> {
    let mut enh = DpdfNet::new(&cfg.model, &cfg.ort_lib, cfg.threads.max(1))?;
    let mut out = Vec::with_capacity(w.len() + 960);
    enh.process(w, &mut out)?;
    enh.flush(&mut out)?;
    if out.len() < w.len() {
        out.resize(w.len(), 0.0);
    }
    out.truncate(w.len());
    Ok(out)
}

/// Matricula un WAV: devuelve uno o mas embeddings (ventanas utiles de 2 s).
pub fn enroll_file(
    ext: &SpeakerExtractor,
    path: &Path,
    enhance: Option<&EnhanceConfig>,
) -> Result<Vec<Vec<f32>>> {
    let mut w = read_wav_mono_48k(path)?;
    if let Some(cfg) = enhance {
        w = enhance_with_dpdfnet(&w, cfg)
            .with_context(|| format!("mejorar matricula {}", path.display()))?;
    }
    let win = 2 * SR;
    let hop = SR;
    let chunks: Vec<&[f32]> = if w.len() <= win {
        vec![&w[..]]
    } else {
        (0..=(w.len() - win)).step_by(hop).map(|i| &w[i..i + win]).collect()
    };
    let mut embs = Vec::new();
    for c in chunks {
        if speech_ratio(c, 960, -45.0) < 0.25 {
            continue;
        }
        if let Some(e) = ext.embed(c) {
            embs.push(e);
        }
    }
    if embs.is_empty() {
        let fallback = &w[..w.len().min(win)];
        if let Some(e) = ext.embed(fallback) {
            embs.push(e);
        }
    }
    if embs.is_empty() {
        bail!("no se pudo calcular la huella de {}", path.display());
    }
    Ok(embs)
}

pub fn normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in v {
            *x /= norm;
        }
    }
}

pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

/// Umbral adaptativo segun la similitud entre ventanas de la matricula.
/// Devuelve (umbral, mediana opcional para log).
pub fn choose_threshold(
    all_embs: &[Vec<f32>],
    explicit: Option<f32>,
) -> (f32, Option<f32>) {
    if let Some(t) = explicit {
        return (t, None);
    }
    if all_embs.len() >= 2 {
        let mut sims = Vec::new();
        for i in 0..all_embs.len() {
            for j in (i + 1)..all_embs.len() {
                sims.push(dot(&all_embs[i], &all_embs[j]));
            }
        }
        sims.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let n = sims.len();
        let med = if n % 2 == 1 {
            sims[n / 2]
        } else {
            (sims[n / 2 - 1] + sims[n / 2]) / 2.0
        };
        ((med - 0.07).clamp(0.52, 0.70), Some(med))
    } else {
        (0.58, None)
    }
}
