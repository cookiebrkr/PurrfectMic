//! Motor de audio y procesamiento para la version Windows (WASAPI via cpal).
//!
//! En Windows la UI Slint y el motor viven en el mismo proceso. La captura usa el
//! microfono real por WASAPI, el procesado (DPDFNet/DFN3 + filtro de voz + FX) corre
//! en un hilo y la salida se envia al endpoint "PurrfectMic" (VB-CABLE con los
//! endpoints renombrados a "PurrfectMic" / "PurrfectMic Mic", ver `windows/vbcable`),
//! que expone "PurrfectMic Mic" como microfono virtual para el resto del sistema.
//! Si el endpoint renombrado no existe, se usa "CABLE Input" de VB-CABLE como respaldo.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use cpal::platform::{Device, Host, Stream};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SizedSample, StreamConfig, SupportedStreamConfig};
use serde::Serialize;
use serde_json::Value;

use crate::denoise::{self, Denoiser, FRAME};
use crate::dpdf::DpdfNet;
use crate::enhance::{Preset, VoiceChain};
use crate::fx::{Enhancement, FxConfig};
use crate::speaker::{
    choose_threshold, dot, enroll_file, normalize, speech_ratio, EnhanceConfig, SpeakerExtractor,
    SR,
};

const OUT_SR: u32 = 48_000;

// ------------------------------------------------------------------ conversion helpers

trait SampleToF32: SizedSample + Copy + Send + 'static {
    fn to_f32(self) -> f32;
}
impl SampleToF32 for f32 {
    fn to_f32(self) -> f32 {
        self
    }
}
impl SampleToF32 for f64 {
    fn to_f32(self) -> f32 {
        self as f32
    }
}
impl SampleToF32 for i16 {
    fn to_f32(self) -> f32 {
        self as f32 / 32768.0
    }
}
impl SampleToF32 for i32 {
    fn to_f32(self) -> f32 {
        self as f32 / 2147483648.0
    }
}
impl SampleToF32 for u16 {
    fn to_f32(self) -> f32 {
        (self as f32 - 32768.0) / 32768.0
    }
}

trait F32ToSample: SizedSample + Copy + Send + 'static {
    fn from_f32(x: f32) -> Self;
}
impl F32ToSample for f32 {
    fn from_f32(x: f32) -> Self {
        x
    }
}
impl F32ToSample for f64 {
    fn from_f32(x: f32) -> Self {
        x as f64
    }
}
impl F32ToSample for i16 {
    fn from_f32(x: f32) -> Self {
        (x.clamp(-1.0, 1.0) * 32767.0) as i16
    }
}
impl F32ToSample for i32 {
    fn from_f32(x: f32) -> Self {
        (x.clamp(-1.0, 1.0) * 2147483647.0) as i32
    }
}
impl F32ToSample for u16 {
    fn from_f32(x: f32) -> Self {
        ((x.clamp(-1.0, 1.0) * 32767.0) + 32768.0) as u16
    }
}

// ------------------------------------------------------------------ cola de audio

#[derive(Clone)]
struct AudioQueue {
    buf: Arc<Mutex<VecDeque<f32>>>,
    max: usize,
}

impl AudioQueue {
    fn new(max: usize) -> Self {
        Self {
            buf: Arc::new(Mutex::new(VecDeque::new())),
            max,
        }
    }
    fn push(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        if let Ok(mut q) = self.buf.lock() {
            q.extend(samples.iter().copied());
            let len = q.len();
            if len > self.max {
                let drop_n = len - self.max;
                q.drain(..drop_n);
            }
        }
    }
    fn pop_exact(&self, n: usize, out: &mut Vec<f32>) -> bool {
        let Ok(mut q) = self.buf.lock() else {
            return false;
        };
        if q.len() < n {
            return false;
        }
        out.clear();
        out.extend(q.drain(..n));
        true
    }
    fn drain_up_to(&self, max: usize, out: &mut Vec<f32>) -> usize {
        let Ok(mut q) = self.buf.lock() else {
            return 0;
        };
        let n = q.len().min(max);
        out.extend(q.drain(..n));
        n
    }
    fn clear(&self) {
        if let Ok(mut q) = self.buf.lock() {
            q.clear();
        }
    }
}

// ------------------------------------------------------------------ resampleo lineal continuo

struct MonoResampler {
    src: u32,
    dst: u32,
    buf: Vec<f32>,
    pos: f64,
}

impl MonoResampler {
    fn new(src: u32, dst: u32) -> Self {
        Self {
            src,
            dst,
            buf: Vec::with_capacity(4096),
            pos: 0.0,
        }
    }
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        if self.src == self.dst {
            out.extend_from_slice(input);
            return;
        }
        self.buf.extend_from_slice(input);
        let ratio = self.src as f64 / self.dst as f64;
        let mut pos = self.pos;
        loop {
            let i = pos.floor() as usize;
            if i + 1 >= self.buf.len() {
                break;
            }
            let frac = (pos - i as f64) as f32;
            let a = self.buf[i];
            let b = self.buf[i + 1];
            out.push(a + (b - a) * frac);
            pos += ratio;
        }
        let drop_n = (pos.floor() as usize).min(self.buf.len());
        if drop_n > 0 {
            self.buf.drain(..drop_n);
            pos -= drop_n as f64;
        }
        self.pos = pos;
    }
}

// ------------------------------------------------------------------ dispositivos y streams

fn default_host() -> Host {
    cpal::default_host()
}

fn device_id(dev: &Device) -> String {
    dev.id()
        .map(|id| id.to_string())
        .unwrap_or_else(|_| dev.to_string())
}

pub fn list_input_devices() -> Vec<(String, String)> {
    let host = default_host();
    let mut raw = Vec::<(String, String)>::new();
    let Ok(devices) = host.input_devices() else {
        return raw;
    };
    for dev in devices {
        let name = dev.to_string();
        let low = name.to_lowercase();
        if low.contains("cable output") || low.contains("purrfectmic") {
            continue;
        }
        let id = device_id(&dev);
        if raw.iter().any(|(i, _): &(String, String)| i == &id) {
            continue;
        }
        raw.push((id, name));
    }
    // Etiqueta completa (sin recortar) y, si dos micros se llaman exactamente igual,
    // se numeran para poder distinguirlos en la lista de la app.
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for (_, label) in &raw {
        *counts.entry(label.clone()).or_default() += 1;
    }
    let mut seen = std::collections::HashMap::<String, usize>::new();
    raw.into_iter()
        .map(|(id, label)| {
            if counts.get(&label).copied().unwrap_or(0) > 1 {
                let n = seen.entry(label.clone()).or_insert(0);
                *n += 1;
                (id, format!("{label} ({n})"))
            } else {
                (id, label)
            }
        })
        .collect()
}

/// True para los endpoints del micrófono virtual (PurrfectMic / VB-CABLE). Nunca deben
/// usarse como micro real de captura ni como salida de monitoreo ("Escucharse").
fn is_virtual_endpoint(name: &str) -> bool {
    let low = name.to_lowercase();
    low.contains("purrfectmic") || low.contains("cable input") || low.contains("cable output")
}

fn select_input_device(host: &Host, source: Option<&str>) -> Result<Device> {
    if let Some(src) = source.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(devices) = host.input_devices() {
            for dev in devices {
                let id = device_id(&dev);
                if id == src || dev.to_string() == src {
                    return Ok(dev);
                }
            }
        }
        bail!("no se encontró el micrófono seleccionado");
    }
    // Preferir el micro por defecto si es real; si Windows tiene como predeterminado el
    // micrófono virtual (p.ej. tras instalar VB-CABLE), usar el primer micro real.
    if let Some(dev) = host.default_input_device() {
        if !is_virtual_endpoint(&dev.to_string()) {
            return Ok(dev);
        }
    }
    if let Ok(devices) = host.input_devices() {
        for dev in devices {
            if !is_virtual_endpoint(&dev.to_string()) {
                return Ok(dev);
            }
        }
    }
    bail!("no hay micrófono de entrada real disponible")
}

/// Destino de la voz procesada: el endpoint de salida `PurrfectMic` (VB-CABLE con los
/// endpoints renombrados por `windows/vbcable`) y, como respaldo, `CABLE Input`. El
/// microfono virtual que ven las demas apps es el endpoint de captura `PurrfectMic Mic`
/// (o `CABLE Output`).
fn select_virtual_output(host: &Host) -> Result<Device> {
    let mut fallback: Option<Device> = None;
    if let Ok(devices) = host.output_devices() {
        for dev in devices {
            let name = dev.to_string().to_lowercase();
            if name.contains("purrfectmic") {
                return Ok(dev);
            }
            if fallback.is_none() && name.contains("cable input") {
                fallback = Some(dev);
            }
        }
    }
    if let Some(dev) = fallback {
        return Ok(dev);
    }
    bail!(
        "no se encontró el adaptador de audio virtual ('PurrfectMic' / 'CABLE Input'). \
         Instala PurrfectMic (incluye VB-CABLE y renombra los endpoints) y reinicia PurrfectMic."
    )
}

/// Salida para "Escucharse": la salida por defecto de Windows, pero nunca el micrófono
/// virtual (si Windows lo tiene como predeterminado se usa otra salida real).
fn select_default_output(host: &Host) -> Result<Device> {
    if let Some(dev) = host.default_output_device() {
        if !is_virtual_endpoint(&dev.to_string()) {
            return Ok(dev);
        }
    }
    if let Ok(devices) = host.output_devices() {
        for dev in devices {
            if !is_virtual_endpoint(&dev.to_string()) {
                return Ok(dev);
            }
        }
    }
    bail!("no hay ninguna salida de audio real disponible (distinta del micrófono virtual)")
}

fn pick_stream_config(
    default: SupportedStreamConfig,
    ranges: Option<Vec<cpal::SupportedStreamConfigRange>>,
) -> SupportedStreamConfig {
    if let Some(ranges) = ranges {
        let mut best: Option<SupportedStreamConfig> = None;
        for r in ranges {
            if r.contains_rate(OUT_SR) {
                let cand = r.with_sample_rate(OUT_SR);
                let cand_score = (if cand.sample_format() == SampleFormat::F32 { 0 } else { 10 })
                    + cand.channels() as i32;
                let best_score = best
                    .map(|b| {
                        (if b.sample_format() == SampleFormat::F32 { 0 } else { 10 })
                            + b.channels() as i32
                    })
                    .unwrap_or(i32::MAX);
                if cand_score < best_score {
                    best = Some(cand);
                }
            }
        }
        if let Some(b) = best {
            return b;
        }
    }
    default
}

fn build_input_typed<T: SampleToF32>(
    device: &Device,
    config: StreamConfig,
    queue: AudioQueue,
    channels: usize,
    src_rate: u32,
) -> Result<Stream> {
    let mut resampler = MonoResampler::new(src_rate, OUT_SR);
    let mut mono = Vec::<f32>::with_capacity(4096);
    let mut out = Vec::<f32>::with_capacity(4096);
    let stream = device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _info| {
                if data.is_empty() {
                    return;
                }
                mono.clear();
                for frame in data.chunks_exact(channels) {
                    let mut sum = 0.0f32;
                    for s in frame {
                        sum += s.to_f32();
                    }
                    mono.push(sum / channels as f32);
                }
                out.clear();
                resampler.process(&mono, &mut out);
                queue.push(&out);
            },
            |e| eprintln!("[purrfectmic-win] error de captura: {e}"),
            None,
        )
        .map_err(|e| anyhow!("no se pudo abrir el micrófono: {e}"))?;
    Ok(stream)
}

fn build_capture_stream(device: &Device, queue: AudioQueue) -> Result<Stream> {
    let cfg = device
        .default_input_config()
        .map_err(|e| anyhow!("no se pudo leer la configuración del micrófono: {e}"))?;
    let ranges = device
        .supported_input_configs()
        .ok()
        .map(|it| it.collect::<Vec<_>>());
    let cfg = pick_stream_config(cfg, ranges);
    let format = cfg.sample_format();
    let rate = cfg.sample_rate();
    let channels = cfg.channels() as usize;
    let config: StreamConfig = cfg.config();
    let stream = match format {
        SampleFormat::F32 => build_input_typed::<f32>(device, config, queue, channels, rate)?,
        SampleFormat::F64 => build_input_typed::<f64>(device, config, queue, channels, rate)?,
        SampleFormat::I16 => build_input_typed::<i16>(device, config, queue, channels, rate)?,
        SampleFormat::I32 => build_input_typed::<i32>(device, config, queue, channels, rate)?,
        SampleFormat::U16 => build_input_typed::<u16>(device, config, queue, channels, rate)?,
        other => bail!("formato de captura no soportado: {other:?}"),
    };
    stream
        .play()
        .map_err(|e| anyhow!("no se pudo iniciar la captura: {e}"))?;
    Ok(stream)
}

struct OutFeeder {
    queue: AudioQueue,
    channels: usize,
    resampler: MonoResampler,
    pending: VecDeque<f32>,
    scratch_in: Vec<f32>,
    scratch_out: Vec<f32>,
    out_rate: u32,
}

impl OutFeeder {
    fn new(queue: AudioQueue, channels: usize, out_rate: u32) -> Self {
        Self {
            queue,
            channels,
            resampler: MonoResampler::new(OUT_SR, out_rate),
            pending: VecDeque::with_capacity(8192),
            scratch_in: Vec::with_capacity(2048),
            scratch_out: Vec::with_capacity(4096),
            out_rate,
        }
    }
    fn fill<T: F32ToSample>(&mut self, data: &mut [T]) {
        let frames = data.len() / self.channels;
        if self.pending.len() < frames {
            if self.out_rate == OUT_SR {
                self.scratch_in.clear();
                self.queue.drain_up_to(frames, &mut self.scratch_in);
                self.pending.extend(self.scratch_in.iter().copied());
            }
            let mut guard = 0;
            while self.pending.len() < frames && guard < 8 {
                guard += 1;
                self.scratch_in.clear();
                let got = self.queue.drain_up_to(2048, &mut self.scratch_in);
                if got == 0 {
                    break;
                }
                self.scratch_out.clear();
                self.resampler.process(&self.scratch_in, &mut self.scratch_out);
                self.pending.extend(self.scratch_out.iter().copied());
            }
        }
        for frame in 0..frames {
            let s = self.pending.pop_front().unwrap_or(0.0);
            let base = frame * self.channels;
            for ch in 0..self.channels {
                data[base + ch] = T::from_f32(s);
            }
        }
        for x in data.iter_mut().skip(frames * self.channels) {
            *x = T::from_f32(0.0);
        }
    }
}

fn build_output_typed<T: F32ToSample>(
    device: &Device,
    config: StreamConfig,
    queue: AudioQueue,
    channels: usize,
    out_rate: u32,
) -> Result<Stream> {
    let mut feeder = OutFeeder::new(queue, channels, out_rate);
    let stream = device
        .build_output_stream::<T, _, _>(
            config,
            move |data: &mut [T], _info| feeder.fill(data),
            |e| eprintln!("[purrfectmic-win] error de salida: {e}"),
            None,
        )
        .map_err(|e| anyhow!("no se pudo abrir la salida de audio: {e}"))?;
    Ok(stream)
}

fn build_output_stream(device: &Device, queue: AudioQueue) -> Result<Stream> {
    let cfg = device
        .default_output_config()
        .map_err(|e| anyhow!("no se pudo leer la configuración de salida: {e}"))?;
    let ranges = device
        .supported_output_configs()
        .ok()
        .map(|it| it.collect::<Vec<_>>());
    let cfg = pick_stream_config(cfg, ranges);
    let format = cfg.sample_format();
    let rate = cfg.sample_rate();
    let channels = cfg.channels() as usize;
    let config: StreamConfig = cfg.config();
    let stream = match format {
        SampleFormat::F32 => build_output_typed::<f32>(device, config, queue, channels, rate)?,
        SampleFormat::F64 => build_output_typed::<f64>(device, config, queue, channels, rate)?,
        SampleFormat::I16 => build_output_typed::<i16>(device, config, queue, channels, rate)?,
        SampleFormat::I32 => build_output_typed::<i32>(device, config, queue, channels, rate)?,
        SampleFormat::U16 => build_output_typed::<u16>(device, config, queue, channels, rate)?,
        other => bail!("formato de salida no soportado: {other:?}"),
    };
    stream
        .play()
        .map_err(|e| anyhow!("no se pudo iniciar la salida de audio: {e}"))?;
    Ok(stream)
}

// ------------------------------------------------------------------ recursos y rutas

fn resource_roots() -> Vec<PathBuf> {
    let mut roots = Vec::<PathBuf>::new();
    if let Some(v) = std::env::var_os("OPENKRISP_ROOT") {
        roots.push(PathBuf::from(v));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.to_path_buf());
            roots.push(dir.join("resources"));
            if let Some(target_dir) = dir.parent() {
                if let Some(repo) = target_dir.parent() {
                    roots.push(repo.to_path_buf());
                }
            }
        }
    }
    roots.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    roots.dedup();
    roots
}

fn find_resource(rels: &[String]) -> Option<PathBuf> {
    for root in resource_roots() {
        for rel in rels {
            let p = root.join(rel);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn find_resource_named(name: &str, subdirs: &[&str]) -> Option<PathBuf> {
    let rels: Vec<String> = subdirs
        .iter()
        .map(|d| format!("{d}/{name}"))
        .chain(std::iter::once(name.to_string()))
        .collect();
    find_resource(&rels)
}

#[derive(Clone)]
struct Resources {
    dpdf_model: PathBuf,
    ort_dll: PathBuf,
    speaker_model: Option<PathBuf>,
    sherpa_dll: Option<PathBuf>,
}

fn resolve_resources(engine: &str, model: &str) -> Result<Resources> {
    let ort_dll = find_resource_named(
        "onnxruntime.dll",
        &["runtime/win-x86_64", "runtime/windows-x86_64", "windows/runtime"],
    )
    .context("falta onnxruntime.dll junto a la aplicación")?;
    let dpdf_model = if engine == "dpdf" || engine == "gpu" {
        let m = if model.starts_with("dpdfnet") {
            model
        } else {
            "dpdfnet8_48khz_hr"
        };
        find_resource_named(&format!("{m}.onnx"), &["models", "windows/models"])
            .ok_or_else(|| anyhow!("falta el modelo DPDFNet {m}.onnx"))?
    } else {
        PathBuf::new()
    };
    let speaker_model =
        find_resource_named("3dspeaker_eres2net_base.onnx", &["models", "windows/models"]);
    let sherpa_dll = find_resource_named(
        "sherpa-onnx-c-api.dll",
        &["runtime/win-x86_64", "runtime/windows-x86_64", "windows/runtime"],
    );
    Ok(Resources {
        dpdf_model,
        ort_dll,
        speaker_model,
        sherpa_dll,
    })
}

// ------------------------------------------------------------------ niveles

#[derive(Default)]
struct Levels {
    rms_in: AtomicU32,
    rms_out: AtomicU32,
}
impl Levels {
    fn rms(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum: f32 = samples.iter().map(|&x| x * x).sum();
        (sum / samples.len() as f32).sqrt()
    }
    fn set(atom: &AtomicU32, v: f32) {
        atom.store(v.to_bits(), Ordering::Relaxed);
    }
    fn get(atom: &AtomicU32) -> f32 {
        f32::from_bits(atom.load(Ordering::Relaxed))
    }
    fn get_in(&self) -> f32 {
        Self::get(&self.rms_in)
    }
    fn get_out(&self) -> f32 {
        Self::get(&self.rms_out)
    }
}

// ------------------------------------------------------------------ filtro de voz (ERes2Net)

struct SpeakerGate {
    ext: SpeakerExtractor,
    target: Vec<f32>,
    threshold: f32,
    exclude: bool,
    win: usize,
    step: usize,
    look: usize,
    hist_min: usize,
    hist: Vec<f32>,
    pending: Vec<f32>,
    inbox: Vec<f32>,
    last_state: Option<(bool, bool)>,
    cur_gain: f32,
    target_gain: f32,
}

struct GainEmitter {
    cur_gain: f32,
    target_gain: f32,
}

impl GainEmitter {
    fn emit(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        if samples.is_empty() {
            return;
        }
        if self.cur_gain == self.target_gain {
            let g = self.target_gain;
            out.extend(samples.iter().map(|s| s * g));
            return;
        }
        let tau = if self.target_gain > self.cur_gain {
            0.02f32
        } else {
            0.12f32
        };
        let mut last_gain = self.cur_gain;
        for (i, &s) in samples.iter().enumerate() {
            let tt = i as f32 / SR as f32;
            let g = self.target_gain
                + (self.cur_gain - self.target_gain) * (-tt / tau).exp();
            out.push(s * g);
            last_gain = g;
        }
        self.cur_gain = last_gain;
    }
}

impl SpeakerGate {
    fn new(
        res: &Resources,
        voice: &[String],
        mode: &str,
        threshold: Option<f32>,
    ) -> Result<Self> {
        if mode != "exclude" && mode != "only" {
            bail!("modo de filtro de voz inválido: {mode}");
        }
        let sherpa_dll = res
            .sherpa_dll
            .as_ref()
            .ok_or_else(|| anyhow!("falta sherpa-onnx-c-api.dll"))?;
        let speaker_model = res
            .speaker_model
            .as_ref()
            .ok_or_else(|| anyhow!("falta el modelo de voz 3dspeaker_eres2net_base.onnx"))?;
        let ext = SpeakerExtractor::new(sherpa_dll, speaker_model, 1)
            .with_context(|| format!("cargar extractor {}", speaker_model.display()))?;
        let enhance = EnhanceConfig {
            model: res.dpdf_model.clone(),
            ort_lib: res.ort_dll.clone(),
            threads: 2,
        };
        let mut all_embs: Vec<Vec<f32>> = Vec::new();
        for path in voice {
            let p = PathBuf::from(path);
            if !p.is_file() {
                bail!("no existe el WAV de voz: {path}");
            }
            let embs = enroll_file(&ext, &p, Some(&enhance))?;
            all_embs.extend(embs);
        }
        if all_embs.is_empty() {
            bail!("no hay huellas de voz para matricular");
        }
        let mut target = vec![0f32; ext.dim()];
        for e in &all_embs {
            for (t, x) in target.iter_mut().zip(e.iter()) {
                *t += *x;
            }
        }
        for t in &mut target {
            *t /= all_embs.len() as f32;
        }
        normalize(&mut target);
        let (thr, _med) = choose_threshold(&all_embs, threshold);
        let _ = ext.embed(&vec![0.0f32; SR]);
        let exclude = mode == "exclude";
        let initial_gain = if exclude { 1.0 } else { 0.0 };
        let win = (2.0 * SR as f32).round() as usize;
        let step = (0.5 * SR as f32).round() as usize;
        let look = (0.4 * SR as f32).round() as usize;
        let hist_min = (0.4 * SR as f32).round() as usize;
        Ok(Self {
            ext,
            target,
            threshold: thr,
            exclude,
            win,
            step,
            look,
            hist_min,
            hist: Vec::new(),
            pending: Vec::new(),
            inbox: Vec::new(),
            last_state: None,
            cur_gain: initial_gain,
            target_gain: initial_gain,
        })
    }

    fn feed(&mut self, input: &[f32]) -> Vec<f32> {
        self.inbox.extend_from_slice(input);
        let mut out = Vec::new();
        while self.inbox.len() >= self.step {
            let x: Vec<f32> = self.inbox.drain(..self.step).collect();
            self.hist.extend_from_slice(&x);
            if self.hist.len() > self.win {
                let drop_n = self.hist.len() - self.win;
                self.hist.drain(..drop_n);
            }
            self.pending.extend_from_slice(&x);
            if self.hist.len() >= self.hist_min && speech_ratio(&self.hist, 960, -45.0) >= 0.2 {
                if let Some(e) = self.ext.embed(&self.hist) {
                    let score = dot(&self.target, &e);
                    let matched = score >= self.threshold;
                    let want_open = if self.exclude { !matched } else { matched };
                    self.target_gain = if want_open { 1.0 } else { 0.0 };
                    self.last_state = Some((matched, want_open));
                }
            }
            if self.pending.len() >= self.look + self.step {
                let chunk: Vec<f32> = self.pending.drain(..self.step).collect();
                let mut em = GainEmitter {
                    cur_gain: self.cur_gain,
                    target_gain: self.target_gain,
                };
                em.emit(&chunk, &mut out);
                self.cur_gain = em.cur_gain;
            }
        }
        out
    }

    fn flush(&mut self) -> Vec<f32> {
        let mut out = Vec::new();
        let mut em = GainEmitter {
            cur_gain: self.cur_gain,
            target_gain: self.target_gain,
        };
        if !self.inbox.is_empty() {
            let chunk = std::mem::take(&mut self.inbox);
            em.emit(&chunk, &mut out);
        }
        if !self.pending.is_empty() {
            let chunk = std::mem::take(&mut self.pending);
            em.emit(&chunk, &mut out);
        }
        self.cur_gain = em.cur_gain;
        out
    }
}

// ------------------------------------------------------------------ pipeline activo

struct Processor {
    dpdf: Option<DpdfNet>,
    denoiser: Option<Box<dyn Denoiser>>,
    gate: Option<SpeakerGate>,
    fx_shared: Arc<Mutex<Enhancement>>,
    capture: AudioQueue,
    virtual_out: AudioQueue,
    monitor_out: AudioQueue,
    monitor_enabled: Arc<AtomicBool>,
    levels: Arc<Levels>,
    stop: Arc<AtomicBool>,
}

impl Processor {
    fn emit(&self, mut samples: Vec<f32>) {
        if samples.is_empty() {
            return;
        }
        if let Ok(mut fx) = self.fx_shared.lock() {
            fx.apply(&mut samples);
        }
        let rms = Levels::rms(&samples);
        let prev = Levels::get(&self.levels.rms_out);
        Levels::set(&self.levels.rms_out, 0.55 * prev + 0.45 * rms);
        self.virtual_out.push(&samples);
        if self.monitor_enabled.load(Ordering::Relaxed) {
            self.monitor_out.push(&samples);
        }
    }

    fn run(mut self) {
        let mut block = Vec::<f32>::with_capacity(FRAME);
        let mut dpdf_out = Vec::<f32>::new();
        loop {
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            if !self.capture.pop_exact(FRAME, &mut block) {
                thread::sleep(Duration::from_millis(2));
                continue;
            }
            let rms_in = Levels::rms(&block);
            let prev_in = Levels::get(&self.levels.rms_in);
            Levels::set(&self.levels.rms_in, 0.55 * prev_in + 0.45 * rms_in);

            let processed: Vec<f32> = if let Some(dpdf) = self.dpdf.as_mut() {
                dpdf_out.clear();
                if let Err(e) = dpdf.process(&block, &mut dpdf_out) {
                    eprintln!("[purrfectmic-win] DPDFNet: {e:#}");
                    continue;
                }
                if let Some(gate) = self.gate.as_mut() {
                    gate.feed(&dpdf_out)
                } else {
                    dpdf_out.clone()
                }
            } else if let Some(den) = self.denoiser.as_mut() {
                let mut out = [0f32; FRAME];
                let arr: &[f32; FRAME] = match block.as_slice().try_into() {
                    Ok(a) => a,
                    Err(_) => continue,
                };
                if let Err(e) = den.process(arr, &mut out) {
                    eprintln!("[purrfectmic-win] denoiser: {e:#}");
                    continue;
                }
                out.to_vec()
            } else {
                Vec::new()
            };
            self.emit(processed);
        }
        if let Some(dpdf) = self.dpdf.as_mut() {
            let mut tail = Vec::new();
            if dpdf.flush(&mut tail).is_ok() {
                let processed = if let Some(gate) = self.gate.as_mut() {
                    let mut v = gate.feed(&tail);
                    v.extend(gate.flush());
                    v
                } else {
                    tail
                };
                self.emit(processed);
            }
        }
    }
}

struct ActivePipeline {
    _capture_stream: Stream,
    _output_stream: Stream,
    monitor_stream: Option<Stream>,
    monitor_queue: AudioQueue,
    monitor_enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    levels: Arc<Levels>,
    fx_shared: Arc<Mutex<Enhancement>>,
    started_at: Instant,
    engine: String,
    model: String,
    preset: String,
    source: Option<String>,
    voice_mode: String,
    voice_count: usize,
}

/// Paso directo del micro real al adaptador virtual cuando el motor esta apagado:
/// "PurrfectMic Mic" sigue recibiendo el micro crudo para el resto de apps.
struct RawPass {
    _capture: Stream,
    _output: Stream,
}

// ------------------------------------------------------------------ motor / IPC en proceso

#[derive(Default)]
struct WinEngine {
    active: Option<ActivePipeline>,
    passthrough: Option<RawPass>,
    /// Microfono elegido en la UI (para el paso directo con el motor apagado).
    source: Option<String>,
    monitor: bool,
    fx: FxConfig,
}

#[derive(Serialize, Default)]
struct WinReply {
    ok: bool,
    active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    engine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uptime_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    voice_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    voice_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    level_in: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    level_out: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fx: Option<FxConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    monitor: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    passthrough: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

impl WinEngine {
    fn status_reply(&self) -> WinReply {
        let mut r = WinReply {
            ok: true,
            active: self.active.is_some(),
            fx: Some(self.fx.clone()),
            monitor: Some(self.monitor),
            passthrough: Some(self.passthrough.is_some()),
            ..Default::default()
        };
        if let Some(p) = &self.active {
            r.engine = Some(p.engine.clone());
            r.model = Some(p.model.clone());
            r.preset = Some(p.preset.clone());
            r.source = p.source.clone();
            r.uptime_s = Some(p.started_at.elapsed().as_secs());
            r.level_in = Some(p.levels.get_in());
            r.level_out = Some(p.levels.get_out());
            if p.voice_count > 0 {
                r.voice_mode = Some(p.voice_mode.clone());
                r.voice_count = Some(p.voice_count);
            }
        }
        r
    }

    fn error_reply(&self, msg: impl Into<String>) -> WinReply {
        let mut r = self.status_reply();
        r.ok = false;
        r.message = Some(msg.into());
        r
    }

    fn stop_pipeline(&mut self) {
        if let Some(mut p) = self.active.take() {
            p.stop.store(true, Ordering::SeqCst);
            p.monitor_enabled.store(false, Ordering::SeqCst);
            p.monitor_stream.take();
            if let Some(t) = p.thread.take() {
                let _ = t.join();
            }
        }
    }

    fn stop_passthrough(&mut self) {
        self.passthrough.take();
    }

    fn start_passthrough(&mut self, source: Option<&str>) -> Result<()> {
        self.stop_passthrough();
        let host = default_host();
        let in_dev = match select_input_device(&host, source) {
            Ok(dev) => dev,
            Err(e) if source.is_some() => {
                // Si el micro guardado ya no esta disponible, usar el micro real por defecto
                // para que el adaptador no se quede mudo.
                eprintln!(
                    "[purrfectmic-win] micro seleccionado no disponible ({e:#}); usando el predeterminado"
                );
                select_input_device(&host, None)?
            }
            Err(e) => return Err(e),
        };
        let out_dev = select_virtual_output(&host)?;
        let queue = AudioQueue::new(OUT_SR as usize * 2);
        let output = build_output_stream(&out_dev, queue.clone())?;
        let capture = build_capture_stream(&in_dev, queue)?;
        self.passthrough = Some(RawPass {
            _capture: capture,
            _output: output,
        });
        Ok(())
    }

    /// Con el motor apagado, deja el micro crudo pasando al adaptador virtual.
    fn ensure_passthrough(&mut self) -> Result<()> {
        if self.active.is_some() || self.passthrough.is_some() {
            return Ok(());
        }
        let src = self.source.clone();
        self.start_passthrough(src.as_deref())
    }

    fn set_source(&mut self, source: Option<String>) -> Result<()> {
        self.source = source;
        if self.active.is_some() {
            // Con el motor activo, la fuente se cambia con "start" (reinicio en caliente).
            return Ok(());
        }
        let src = self.source.clone();
        self.start_passthrough(src.as_deref())
    }

    fn stop_all(&mut self) {
        self.stop_pipeline();
        self.stop_passthrough();
        self.monitor = false;
    }

    fn set_monitor(&mut self, enabled: bool, _source: Option<String>) -> Result<()> {
        if self.active.is_some() {
            let (queue, monitor_enabled) = {
                let p = self.active.as_ref().unwrap();
                (p.monitor_queue.clone(), p.monitor_enabled.clone())
            };
            if enabled {
                let need_stream = self
                    .active
                    .as_ref()
                    .map(|p| p.monitor_stream.is_none())
                    .unwrap_or(false);
                if need_stream {
                    let host = default_host();
                    let dev = select_default_output(&host)?;
                    let stream = build_output_stream(&dev, queue.clone())?;
                    if let Some(p) = self.active.as_mut() {
                        p.monitor_stream = Some(stream);
                    }
                }
                monitor_enabled.store(true, Ordering::SeqCst);
                self.monitor = true;
            } else {
                monitor_enabled.store(false, Ordering::SeqCst);
                queue.clear();
                if let Some(p) = self.active.as_mut() {
                    p.monitor_stream.take();
                }
                self.monitor = false;
            }
            Ok(())
        } else if enabled {
            // Sin el motor encendido no se abre ningun audio: nada de monitoreo directo
            // micro -> salida, que provocaba acople y eco aunque el motor estuviera apagado.
            bail!("enciende el micrófono para escucharte");
        } else {
            self.monitor = false;
            Ok(())
        }
    }

    fn set_fx(&mut self, fx: FxConfig) {
        self.fx = fx.clone();
        if let Some(p) = &self.active {
            if let Ok(mut g) = p.fx_shared.lock() {
                *g = Enhancement::new(&fx);
            }
        }
    }

    fn start(&mut self, req: &Value) -> Result<()> {
        let engine = req
            .get("engine")
            .and_then(Value::as_str)
            .filter(|s| *s == "dpdf" || *s == "gpu" || *s == "dsp")
            .unwrap_or("dpdf")
            .to_string();
        let model = req
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(if engine == "dpdf" || engine == "gpu" {
                "dpdfnet8_48khz_hr"
            } else {
                "dfn3"
            })
            .to_string();
        let preset = req
            .get("preset")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("podcast")
            .to_string();
        let source = req
            .get("source")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let voice: Vec<String> = req
            .get("voice")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let voice_mode = req
            .get("voice_mode")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("exclude")
            .to_string();
        let voice_threshold = req
            .get("voice_threshold")
            .and_then(Value::as_f64)
            .map(|v| v as f32);
        let fx: FxConfig = req
            .get("fx")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_else(|| self.fx.clone());
        let monitor = req
            .get("monitor")
            .and_then(Value::as_bool)
            .unwrap_or(self.monitor);

        if engine == "dsp" && !voice.is_empty() {
            bail!("el filtro de voz solo está disponible con el motor DPDFNet");
        }
        if !voice.is_empty() && voice_mode != "exclude" && voice_mode != "only" {
            bail!("modo de filtro de voz inválido: {voice_mode}");
        }
        for f in &voice {
            if !Path::new(f).is_file() {
                bail!("no existe el WAV de voz: {f}");
            }
        }

        self.source = source.clone();
        self.stop_all();
        self.fx = fx.clone();
        self.monitor = false;

        let res = resolve_resources(&engine, &model)?;
        let host = default_host();
        let in_dev = select_input_device(&host, source.as_deref())?;
        let virtual_dev = select_virtual_output(&host)?;

        let capture_q = AudioQueue::new(OUT_SR as usize * 2);
        let virtual_q = AudioQueue::new(OUT_SR as usize * 2);
        let monitor_q = AudioQueue::new(OUT_SR as usize * 2);
        let stop = Arc::new(AtomicBool::new(false));
        let monitor_enabled = Arc::new(AtomicBool::new(false));
        let levels = Arc::new(Levels::default());
        let fx_shared = Arc::new(Mutex::new(Enhancement::new(&fx)));

        let (init_tx, init_rx) = mpsc::sync_channel::<std::result::Result<(), String>>(1);
        let th_engine = engine.clone();
        let th_preset = preset.clone();
        let th_voice = voice.clone();
        let th_mode = voice_mode.clone();
        let th_res = res.clone();
        let th_capture = capture_q.clone();
        let th_virtual = virtual_q.clone();
        let th_monitor = monitor_q.clone();
        let th_stop = stop.clone();
        let th_monitor_enabled = monitor_enabled.clone();
        let th_levels = levels.clone();
        let th_fx = fx_shared.clone();
        let thread = thread::spawn(move || {
            let built = (|| -> Result<Processor> {
                let is_dpdf = th_engine == "dpdf" || th_engine == "gpu";
                let (dpdf, denoiser) = if is_dpdf {
                    let d = if th_engine == "gpu" {
                        DpdfNet::new_gpu(&th_res.dpdf_model, &th_res.ort_dll, 2).with_context(
                            || format!("cargar DPDFNet GPU {}", th_res.dpdf_model.display()),
                        )?
                    } else {
                        DpdfNet::new(&th_res.dpdf_model, &th_res.ort_dll, 2).with_context(|| {
                            format!("cargar DPDFNet {}", th_res.dpdf_model.display())
                        })?
                    };
                    (Some(d), None)
                } else {
                    let den =
                        denoise::make("dfn3").context("cargar DFN3")?;
                    let chain = VoiceChain::wrap(den, Preset::parse(&th_preset)?);
                    (None, Some(chain))
                };
                let gate = if is_dpdf && !th_voice.is_empty() {
                    Some(SpeakerGate::new(
                        &th_res,
                        &th_voice,
                        &th_mode,
                        voice_threshold,
                    )?)
                } else {
                    None
                };
                Ok(Processor {
                    dpdf,
                    denoiser,
                    gate,
                    fx_shared: th_fx,
                    capture: th_capture,
                    virtual_out: th_virtual,
                    monitor_out: th_monitor,
                    monitor_enabled: th_monitor_enabled,
                    levels: th_levels,
                    stop: th_stop,
                })
            })();
            match built {
                Ok(proc) => {
                    let _ = init_tx.send(Ok(()));
                    proc.run();
                }
                Err(e) => {
                    let _ = init_tx.send(Err(format!("{e:#}")));
                }
            }
        });

        match init_rx.recv_timeout(Duration::from_secs(75)) {
            Ok(Ok(())) => {}
            Ok(Err(msg)) => {
                stop.store(true, Ordering::SeqCst);
                let _ = thread.join();
                bail!("{msg}");
            }
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                let _ = thread.join();
                bail!("el motor de audio no terminó de iniciar a tiempo");
            }
        }

        let capture_stream = match build_capture_stream(&in_dev, capture_q) {
            Ok(s) => s,
            Err(e) => {
                stop.store(true, Ordering::SeqCst);
                let _ = thread.join();
                return Err(e);
            }
        };
        let output_stream = match build_output_stream(&virtual_dev, virtual_q) {
            Ok(s) => s,
            Err(e) => {
                stop.store(true, Ordering::SeqCst);
                drop(capture_stream);
                let _ = thread.join();
                return Err(e);
            }
        };

        let monitor_stream = if monitor {
            match select_default_output(&host)
                .and_then(|dev| build_output_stream(&dev, monitor_q.clone()))
            {
                Ok(s) => {
                    monitor_enabled.store(true, Ordering::SeqCst);
                    Some(s)
                }
                Err(e) => {
                    stop.store(true, Ordering::SeqCst);
                    drop(output_stream);
                    drop(capture_stream);
                    let _ = thread.join();
                    return Err(e.context("no se pudo iniciar Escucharse"));
                }
            }
        } else {
            None
        };

        let monitor_on = monitor_stream.is_some();
        self.active = Some(ActivePipeline {
            _capture_stream: capture_stream,
            _output_stream: output_stream,
            monitor_stream,
            monitor_queue: monitor_q,
            monitor_enabled,
            stop,
            thread: Some(thread),
            levels,
            fx_shared,
            started_at: Instant::now(),
            engine: engine.clone(),
            model: model.clone(),
            preset: preset.clone(),
            source: source.clone(),
            voice_mode: voice_mode.clone(),
            voice_count: voice.len(),
        });
        self.monitor = monitor_on;
        Ok(())
    }

    fn handle(&mut self, req: &Value) -> WinReply {
        let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("");
        match cmd {
            "start" => match self.start(req) {
                Ok(()) => self.status_reply(),
                Err(e) => {
                    // Aunque el motor falle al arrancar, el adaptador sigue pasando el micro crudo.
                    if let Err(pe) = self.ensure_passthrough() {
                        eprintln!("[purrfectmic-win] paso directo: {pe:#}");
                    }
                    self.error_reply(format!("{e:#}"))
                }
            },
            "stop" => {
                self.stop_all();
                if let Err(e) = self.ensure_passthrough() {
                    eprintln!("[purrfectmic-win] paso directo: {e:#}");
                }
                self.status_reply()
            }
            "set_source" => {
                let source = req
                    .get("source")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                match self.set_source(source) {
                    Ok(()) => self.status_reply(),
                    Err(e) => self.error_reply(format!("no se pudo usar el micrófono: {e:#}")),
                }
            }
            "set_fx" => {
                if let Some(v) = req.get("fx") {
                    if let Ok(fx) = serde_json::from_value::<FxConfig>(v.clone()) {
                        self.set_fx(fx);
                    }
                }
                self.status_reply()
            }
            "set_monitor" => {
                let enabled = req.get("enabled").and_then(Value::as_bool).unwrap_or(false);
                let source = req
                    .get("source")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                match self.set_monitor(enabled, source) {
                    Ok(()) => self.status_reply(),
                    Err(e) => self.error_reply(format!("no se pudo cambiar Escucharse: {e:#}")),
                }
            }
            "status" => self.status_reply(),
            "quit" => {
                self.stop_all();
                self.status_reply()
            }
            other => self.error_reply(format!("comando desconocido: {other}")),
        }
    }
}

static ENGINE: OnceLock<Mutex<WinEngine>> = OnceLock::new();

pub fn handle_request(req: Value, _timeout: Duration) -> Result<Value> {
    let engine = ENGINE.get_or_init(|| Mutex::new(WinEngine::default()));
    let mut guard = engine
        .lock()
        .map_err(|_| anyhow!("el motor de audio quedó bloqueado"))?;
    let reply = guard.handle(&req);
    Ok(serde_json::to_value(reply)?)
}

pub fn record_sample(device: Option<&str>, path: &Path) -> Result<()> {
    let host = default_host();
    let dev = select_input_device(&host, device)?;
    let queue = AudioQueue::new(OUT_SR as usize * 12);
    let stream = build_capture_stream(&dev, queue.clone())?;
    let mut samples = Vec::<f32>::with_capacity(OUT_SR as usize * 9);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(8) {
        thread::sleep(Duration::from_millis(100));
        queue.drain_up_to(OUT_SR as usize, &mut samples);
    }
    drop(stream);
    queue.drain_up_to(OUT_SR as usize, &mut samples);
    if samples.len() < 1000 {
        bail!("la grabación quedó vacía");
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: OUT_SR,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec)
        .with_context(|| format!("no se pudo crear {}", path.display()))?;
    for s in samples {
        w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16)?;
    }
    w.finalize()?;
    Ok(())
}
