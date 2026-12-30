//! Motor de audio y procesamiento para la version Windows (WASAPI via cpal).
//!
//! En Windows la UI Slint y el motor viven en el mismo proceso. La captura usa el
//! microfono real por WASAPI, el procesado (DPDFNet/DFN3 + filtro de voz + FX) corre
//! en un hilo y la salida se envia al endpoint "PurrfectMic" (VB-CABLE con los
//! endpoints renombrados a "PurrfectMic" / "PurrfectMic Mic", ver `windows/vbcable`),
//! que expone "PurrfectMic Mic" como microfono virtual para el resto del sistema.
//! Si el endpoint renombrado no existe, se usa "CABLE Input" de VB-CABLE como respaldo.

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, Once, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use cpal::platform::{Device, Host, Stream};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleFormat, SizedSample, StreamConfig, SupportedStreamConfig};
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

// ------------------------------------------------------------------ salud del audio (reanudacion)

/// Milisegundos desde el inicio del proceso; sirve para detectar callbacks de audio
/// detenidos (p. ej. tras suspender/reanudar Windows y quedar los streams WASAPI
/// invalidados).
fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[derive(Default)]
struct AudioHealth {
    in_ms: AtomicU64,
    out_ms: AtomicU64,
    monitor_ms: AtomicU64,
    error: AtomicBool,
}

impl AudioHealth {
    fn new() -> Arc<Self> {
        let now = now_ms();
        Arc::new(Self {
            in_ms: AtomicU64::new(now),
            out_ms: AtomicU64::new(now),
            monitor_ms: AtomicU64::new(now),
            error: AtomicBool::new(false),
        })
    }

    fn touch_in(&self) {
        self.in_ms.store(now_ms(), Ordering::Relaxed);
    }
    fn touch_out(&self) {
        self.out_ms.store(now_ms(), Ordering::Relaxed);
    }
    fn touch_monitor(&self) {
        self.monitor_ms.store(now_ms(), Ordering::Relaxed);
    }
    fn fail(&self) {
        self.error.store(true, Ordering::Relaxed);
    }
    fn stale(&self, expect_in: bool, expect_out: bool, expect_monitor: bool) -> bool {
        if self.error.load(Ordering::Relaxed) {
            return true;
        }
        let now = now_ms();
        let limit = 2800;
        let old = |v: &AtomicU64| now.saturating_sub(v.load(Ordering::Relaxed)) > limit;
        (expect_in && old(&self.in_ms))
            || (expect_out && old(&self.out_ms))
            || (expect_monitor && old(&self.monitor_ms))
    }
}

// ------------------------------------------------------------------ cola de audio

// En modo en vivo nunca conviene encolar mas de 100 ms: si el procesado se retrasa,
// es mejor descartar audio viejo que acumular un retraso de segundos.
const LIVE_QUEUE_MAX: usize = (OUT_SR as usize / 1000) * 100;

#[derive(Clone)]
struct AudioQueue {
    buf: Arc<Mutex<VecDeque<f32>>>,
    ready: Arc<Condvar>,
    max: usize,
}

impl AudioQueue {
    fn new(max: usize) -> Self {
        Self {
            buf: Arc::new(Mutex::new(VecDeque::new())),
            ready: Arc::new(Condvar::new()),
            max,
        }
    }
    fn len(&self) -> usize {
        self.buf.lock().map(|q| q.len()).unwrap_or(0)
    }
    fn push(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        {
            if let Ok(mut q) = self.buf.lock() {
                q.extend(samples.iter().copied());
                let len = q.len();
                if len > self.max {
                    let drop_n = len - self.max;
                    q.drain(..drop_n);
                }
            }
        }
        self.ready.notify_all();
    }
    /// Espera sin sondeo periodico hasta tener un bloque completo o hasta que se pida parar.
    fn wait_exact(&self, n: usize, out: &mut Vec<f32>, stop: &AtomicBool) -> bool {
        let Ok(mut q) = self.buf.lock() else {
            return false;
        };
        loop {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            if q.len() >= n {
                out.clear();
                out.extend(q.drain(..n));
                return true;
            }
            let (guard, _) = match self.ready.wait_timeout(q, Duration::from_millis(20)) {
                Ok(v) => v,
                Err(poisoned) => poisoned.into_inner(),
            };
            q = guard;
        }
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

// ------------------------------------------------------------------ prioridad / Windows

#[repr(C)]
struct ProcessPowerThrottlingState {
    version: u32,
    control_mask: u32,
    state_mask: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn GetCurrentThread() -> *mut c_void;
    fn SetThreadPriority(h_thread: *mut c_void, priority: i32) -> i32;
    fn SetPriorityClass(h_process: *mut c_void, priority: u32) -> i32;
    fn SetProcessInformation(
        h_process: *mut c_void,
        info_class: u32,
        info: *mut c_void,
        info_size: u32,
    ) -> i32;
}

/// Windows puede aplicar Power Throttling / EcoQoS al proceso cuando la ventana queda
/// minimizada, bajando el ritmo del hilo de procesado y acumulando retraso. Lo desactivamos.
fn disable_power_throttling() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let mut state = ProcessPowerThrottlingState {
            version: 1,
            control_mask: 0x1 | 0x4, // EXECUTION_SPEED | IGNORE_TIMER_RESOLUTION
            state_mask: 0,
        };
        SetProcessInformation(
            GetCurrentProcess(),
            4, // ProcessPowerThrottling
            &mut state as *mut _ as *mut c_void,
            std::mem::size_of::<ProcessPowerThrottlingState>() as u32,
        );
        SetPriorityClass(GetCurrentProcess(), 0x8000); // ABOVE_NORMAL_PRIORITY_CLASS
    });
}

fn boost_current_thread(priority: i32) {
    thread_local! {
        static DONE: Cell<bool> = Cell::new(false);
    }
    DONE.with(|done| {
        if !done.get() {
            done.set(true);
            unsafe {
                SetThreadPriority(GetCurrentThread(), priority);
            }
        }
    });
}

// ------------------------------------------------------------------ resampleo continuo

/// Interpolación cúbica de Catmull-Rom entre y1 (t=0) e y2 (t=1).
#[inline]
fn cubic_interp(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let a0 = -0.5 * y0 + 1.5 * y1 - 1.5 * y2 + 0.5 * y3;
    let a1 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let a2 = -0.5 * y0 + 0.5 * y2;
    ((a0 * t + a1) * t + a2) * t + y1
}

/// Resampleo continuo con interpolación cúbica. La relación `ratio` (muestras de
/// entrada por muestra de salida) se puede ajustar en caliente para compensar la
/// deriva de reloj entre dos dispositivos (p. ej. el micro y la salida real).
struct MonoResampler {
    ratio: f64,
    passthrough: bool,
    buf: Vec<f32>,
    pos: f64,
}

impl MonoResampler {
    fn new(src: u32, dst: u32) -> Self {
        Self {
            ratio: src as f64 / dst as f64,
            passthrough: src == dst,
            buf: Vec::with_capacity(4096),
            pos: 0.0,
        }
    }
    fn set_ratio(&mut self, ratio: f64) {
        self.ratio = ratio.clamp(0.25, 4.0);
        self.passthrough = false;
    }
    fn buffered(&self) -> usize {
        self.buf.len()
    }
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        if self.passthrough {
            out.extend_from_slice(input);
            return;
        }
        self.buf.extend_from_slice(input);
        let len = self.buf.len();
        let mut pos = self.pos;
        // Hacen falta 4 puntos (i-1, i, i+1, i+2) para interpolar en `pos`.
        while pos + 2.0 < len as f64 {
            let i = pos.floor() as usize;
            let t = (pos - i as f64) as f32;
            let y0 = if i > 0 { self.buf[i - 1] } else { self.buf[0] };
            let y1 = self.buf[i];
            let y2 = self.buf[i + 1];
            let y3 = self.buf[i + 2];
            out.push(cubic_interp(y0, y1, y2, y3, t));
            pos += self.ratio;
        }
        // Conservar una muestra anterior a `pos` como historial para la próxima llamada.
        let drop_n = (pos.floor() as usize).saturating_sub(1).min(len);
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
    monitor: Option<(AudioQueue, Arc<AtomicBool>)>,
    channels: usize,
    src_rate: u32,
    health: Option<Arc<AudioHealth>>,
) -> Result<Stream> {
    let mut resampler = MonoResampler::new(src_rate, OUT_SR);
    let mut mono = Vec::<f32>::with_capacity(4096);
    let mut out = Vec::<f32>::with_capacity(4096);
    let cb_health = health.clone();
    let stream = device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _info| {
                boost_current_thread(15); // THREAD_PRIORITY_TIME_CRITICAL
                if let Some(h) = &cb_health {
                    h.touch_in();
                }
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
                // Copia opcional para "Escucharse" (solo en el paso directo del micro).
                if let Some((monitor_queue, monitor_enabled)) = &monitor {
                    if monitor_enabled.load(Ordering::Relaxed) {
                        monitor_queue.push(&out);
                    }
                }
            },
            move |e| {
                if let Some(h) = &health {
                    h.fail();
                }
                eprintln!("[purrfectmic-win] error de captura: {e}");
            },
            None,
        )
        .map_err(|e| anyhow!("no se pudo abrir el micrófono: {e}"))?;
    Ok(stream)
}

/// Buffer WASAPI corto (10 ms). En WASAPI compartido el periodo de callback lo fija el
/// dispositivo, pero el tamaño de buffer por defecto puede ser mucho mayor y añadir
/// latencia; pedimos 10 ms y caemos al valor por defecto si el dispositivo lo rechaza.
fn low_latency_buffer_frames(rate: u32) -> u32 {
    ((rate as u64 * 10 + 500) / 1000).max(64) as u32
}

fn build_capture_stream_with_monitor(
    device: &Device,
    queue: AudioQueue,
    monitor: Option<(AudioQueue, Arc<AtomicBool>)>,
    health: Option<Arc<AudioHealth>>,
) -> Result<Stream> {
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
    let mut last_err = None;
    for attempt in 0..2 {
        let mut config: StreamConfig = cfg.config();
        if attempt == 0 {
            config.buffer_size = BufferSize::Fixed(low_latency_buffer_frames(rate));
        }
        let q = queue.clone();
        let mon = monitor.clone();
        let h = health.clone();
        let res = (|| -> Result<Stream> {
            let stream = match format {
                SampleFormat::F32 => build_input_typed::<f32>(device, config, q, mon, channels, rate, h)?,
                SampleFormat::F64 => build_input_typed::<f64>(device, config, q, mon, channels, rate, h)?,
                SampleFormat::I16 => build_input_typed::<i16>(device, config, q, mon, channels, rate, h)?,
                SampleFormat::I32 => build_input_typed::<i32>(device, config, q, mon, channels, rate, h)?,
                SampleFormat::U16 => build_input_typed::<u16>(device, config, q, mon, channels, rate, h)?,
                other => bail!("formato de captura no soportado: {other:?}"),
            };
            stream
                .play()
                .map_err(|e| anyhow!("no se pudo iniciar la captura: {e}"))?;
            Ok(stream)
        })();
        match res {
            Ok(stream) => return Ok(stream),
            Err(e) => {
                if attempt == 0 {
                    last_err = Some(e);
                } else {
                    return Err(e);
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("no se pudo abrir el micrófono")))
}

fn build_capture_stream(device: &Device, queue: AudioQueue) -> Result<Stream> {
    build_capture_stream_with_monitor(device, queue, None, None)
}

/// Alimenta el callback del dispositivo de salida con muestras mono a 48 kHz.
///
/// Antes de empezar a sonar espera a tener un colchón (~20 ms) para no quedarse sin
/// datos por el jitter de los callbacks. Si el reloj del dispositivo de salida no es
/// exactamente igual al del micro, ajusta muy suavemente la relación del resampler
/// para que el colchón ni se vacíe (cortes) ni crezca sin límite.
struct OutFeeder {
    queue: AudioQueue,
    channels: usize,
    resampler: MonoResampler,
    pending: VecDeque<f32>,
    scratch_in: Vec<f32>,
    scratch_out: Vec<f32>,
    base_ratio: f64,
    corr: f64,
    prefill: usize,
    primed: bool,
}

impl OutFeeder {
    /// Tamaño del bloque que se saca de la cola (10 ms a 48 kHz).
    const CHUNK: usize = 480;

    fn new(queue: AudioQueue, channels: usize, out_rate: u32) -> Self {
        let base_ratio = OUT_SR as f64 / out_rate as f64;
        let mut resampler = MonoResampler::new(OUT_SR, out_rate);
        resampler.set_ratio(base_ratio);
        Self {
            queue,
            channels: channels.max(1),
            resampler,
            pending: VecDeque::with_capacity(8192),
            scratch_in: Vec::with_capacity(2048),
            scratch_out: Vec::with_capacity(2048),
            base_ratio,
            corr: 0.0,
            prefill: (OUT_SR as usize / 1000) * 20,
            primed: false,
        }
    }

    /// Nivel del colchón expresado en muestras de entrada (48 kHz).
    fn buffered_source(&self) -> usize {
        self.queue.len()
            + self.resampler.buffered()
            + (self.pending.len() as f64 * self.base_ratio) as usize
    }

    /// Saca un bloque de la cola, lo resamplea y lo agrega a `pending`.
    /// Devuelve false si la cola está vacía.
    fn pull_chunk(&mut self, target: usize) -> bool {
        // Control suave de deriva: el nivel del colchón es la integral de la diferencia
        // de relojes entre el micro y la salida. Si está por encima del objetivo se
        // consume un poco más rápido (ratio mayor) y si está por debajo, más lento.
        let level = self.buffered_source() as f64;
        self.scratch_in.clear();
        let got = self.queue.drain_up_to(Self::CHUNK, &mut self.scratch_in);
        if got == 0 {
            return false;
        }
        let err = (level - target as f64) / target.max(1) as f64;
        let desired = (err * 0.004).clamp(-0.004, 0.004);
        self.corr += (desired - self.corr) * 0.1;
        self.resampler
            .set_ratio(self.base_ratio * (1.0 + self.corr));
        self.scratch_out.clear();
        self.resampler.process(&self.scratch_in, &mut self.scratch_out);
        self.pending.extend(self.scratch_out.iter().copied());
        true
    }

    fn write_silence<T: F32ToSample>(&self, data: &mut [T]) {
        for x in data.iter_mut() {
            *x = T::from_f32(0.0);
        }
    }

    fn fill<T: F32ToSample>(&mut self, data: &mut [T]) {
        let frames = data.len() / self.channels;
        if frames == 0 {
            return;
        }
        let target = self.prefill;
        if !self.primed {
            // Esperar a tener el colchón completo antes de empezar a sonar.
            let mut guard = 0;
            while (self.buffered_source() + 4 < target || self.pending.len() < frames)
                && guard < 64
            {
                guard += 1;
                if !self.pull_chunk(target) {
                    break;
                }
            }
            if self.buffered_source() + 4 < target || self.pending.len() < frames {
                self.write_silence(data);
                return;
            }
            self.primed = true;
        }
        // Pasar todo lo disponible de la cola a pending para que el control de deriva y
        // el chequeo de underrun trabajen sobre el audio realmente listo para sonar.
        let mut guard = 0;
        while guard < 64 && self.queue.len() > 0 {
            guard += 1;
            if !self.pull_chunk(target) {
                break;
            }
        }
        // Tope duro de latencia: si por un paron del dispositivo se acumulo audio viejo,
        // descartarlo y quedarnos con lo mas reciente.
        let target_out = ((target as f64) / self.base_ratio.max(0.001)) as usize;
        let max_pending = target_out.max(frames) + frames * 2;
        if self.pending.len() > max_pending {
            let drop_n = self.pending.len() - max_pending;
            self.pending.drain(..drop_n);
        }
        if self.pending.len() < frames {
            // Underrun: silencio breve y se vuelve a llenar el colchón antes de sonar de
            // nuevo (evita chasquidos por huecos a mitad de un bloque).
            self.primed = false;
            self.write_silence(data);
            return;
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
    health: Option<Arc<AudioHealth>>,
    is_monitor: bool,
) -> Result<Stream> {
    let mut feeder = OutFeeder::new(queue, channels, out_rate);
    let cb_health = health.clone();
    let stream = device
        .build_output_stream::<T, _, _>(
            config,
            move |data: &mut [T], _info| {
                boost_current_thread(15); // THREAD_PRIORITY_TIME_CRITICAL
                if let Some(h) = &cb_health {
                    if is_monitor {
                        h.touch_monitor();
                    } else {
                        h.touch_out();
                    }
                }
                feeder.fill(data);
            },
            move |e| {
                if let Some(h) = &health {
                    h.fail();
                }
                eprintln!("[purrfectmic-win] error de salida: {e}");
            },
            None,
        )
        .map_err(|e| anyhow!("no se pudo abrir la salida de audio: {e}"))?;
    Ok(stream)
}

fn build_output_stream(
    device: &Device,
    queue: AudioQueue,
    health: Option<Arc<AudioHealth>>,
    is_monitor: bool,
) -> Result<Stream> {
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
    let mut last_err = None;
    for attempt in 0..2 {
        let mut config: StreamConfig = cfg.config();
        if attempt == 0 {
            config.buffer_size = BufferSize::Fixed(low_latency_buffer_frames(rate));
        }
        let q = queue.clone();
        let h = health.clone();
        let res = (|| -> Result<Stream> {
            let stream = match format {
                SampleFormat::F32 => build_output_typed::<f32>(device, config, q, channels, rate, h, is_monitor)?,
                SampleFormat::F64 => build_output_typed::<f64>(device, config, q, channels, rate, h, is_monitor)?,
                SampleFormat::I16 => build_output_typed::<i16>(device, config, q, channels, rate, h, is_monitor)?,
                SampleFormat::I32 => build_output_typed::<i32>(device, config, q, channels, rate, h, is_monitor)?,
                SampleFormat::U16 => build_output_typed::<u16>(device, config, q, channels, rate, h, is_monitor)?,
                other => bail!("formato de salida no soportado: {other:?}"),
            };
            stream
                .play()
                .map_err(|e| anyhow!("no se pudo iniciar la salida de audio: {e}"))?;
            Ok(stream)
        })();
        match res {
            Ok(stream) => return Ok(stream),
            Err(e) => {
                if attempt == 0 {
                    last_err = Some(e);
                } else {
                    return Err(e);
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("no se pudo abrir la salida de audio")))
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
            if !self.capture.wait_exact(FRAME, &mut block, &self.stop) {
                break;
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
    voice: Vec<String>,
    voice_threshold: Option<f32>,
    fx: FxConfig,
    health: Arc<AudioHealth>,
}

/// Paso directo del micro real al adaptador virtual cuando el motor esta apagado:
/// "PurrfectMic Mic" sigue recibiendo el micro crudo para el resto de apps. Si
/// "Escucharse" esta activo, la misma captura cruda se envia a la salida real.
struct RawPass {
    _capture: Stream,
    _output: Stream,
    monitor_stream: Option<Stream>,
    monitor_queue: AudioQueue,
    monitor_enabled: Arc<AtomicBool>,
    health: Arc<AudioHealth>,
}

/// Reinicio pendiente del motor tras una reanudacion o una perdida de streams.
/// Se reintenta unas veces mientras el paso directo mantiene el micro disponible.
struct PendingStart {
    req: Value,
    attempts: u32,
    next_try: Instant,
    since: Instant,
}

const MAX_RECOVERY_ATTEMPTS: u32 = 8;

// ------------------------------------------------------------------ motor / IPC en proceso

#[derive(Default)]
struct WinEngine {
    active: Option<ActivePipeline>,
    passthrough: Option<RawPass>,
    /// Microfono elegido en la UI (para el paso directo con el motor apagado).
    source: Option<String>,
    monitor: bool,
    fx: FxConfig,
    last_tick: Option<(SystemTime, Instant)>,
    pending_start: Option<PendingStart>,
    passthrough_retry_at: Option<Instant>,
    passthrough_wanted: bool,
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
            active: self.active.is_some() || self.pending_start.is_some(),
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
        } else if let Some(p) = &self.pending_start {
            let s = |k: &str| p.req.get(k).and_then(Value::as_str).map(str::to_string);
            r.engine = s("engine");
            r.model = s("model");
            r.preset = s("preset");
            r.source = s("source").filter(|v| !v.is_empty());
            r.uptime_s = Some(p.since.elapsed().as_secs());
            r.level_in = Some(0.0);
            r.level_out = Some(0.0);
            let voice_len = p
                .req
                .get("voice")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            if voice_len > 0 {
                r.voice_mode = s("voice_mode");
                r.voice_count = Some(voice_len);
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
        let queue = AudioQueue::new(LIVE_QUEUE_MAX);
        let monitor_queue = AudioQueue::new(LIVE_QUEUE_MAX);
        let monitor_enabled = Arc::new(AtomicBool::new(false));
        let health = AudioHealth::new();
        let output = build_output_stream(&out_dev, queue.clone(), Some(health.clone()), false)?;
        let capture = build_capture_stream_with_monitor(
            &in_dev,
            queue,
            Some((monitor_queue.clone(), monitor_enabled.clone())),
            Some(health.clone()),
        )?;
        self.passthrough = Some(RawPass {
            _capture: capture,
            _output: output,
            monitor_stream: None,
            monitor_queue,
            monitor_enabled,
            health,
        });
        self.passthrough_retry_at = None;
        // Si "Escucharse" estaba activo, seguir escuchando el micro crudo.
        if self.monitor {
            if let Err(e) = self.enable_passthrough_monitor() {
                eprintln!("[purrfectmic-win] monitoreo directo: {e:#}");
                self.monitor = false;
            }
        }
        Ok(())
    }

    /// Abre la salida real para "Escucharse" en el paso directo (motor apagado).
    fn enable_passthrough_monitor(&mut self) -> Result<()> {
        let host = default_host();
        let dev = select_default_output(&host)?;
        let Some(p) = self.passthrough.as_mut() else {
            bail!("no hay paso directo activo");
        };
        if p.monitor_stream.is_none() {
            p.monitor_queue.clear();
            let health = p.health.clone();
            let stream =
                build_output_stream(&dev, p.monitor_queue.clone(), Some(health), true)?;
            p.monitor_stream = Some(stream);
        }
        p.monitor_queue.clear();
        p.monitor_enabled.store(true, Ordering::SeqCst);
        self.monitor = true;
        Ok(())
    }

    fn disable_passthrough_monitor(&mut self) {
        if let Some(p) = self.passthrough.as_mut() {
            p.monitor_enabled.store(false, Ordering::SeqCst);
            p.monitor_queue.clear();
            p.monitor_stream.take();
        }
        self.monitor = false;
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
        self.passthrough_wanted = true;
        if let Some(p) = self.pending_start.as_mut() {
            if let Some(o) = p.req.as_object_mut() {
                o.insert(
                    "source".into(),
                    self.source
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                );
            }
        }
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
    }

    fn set_monitor(&mut self, enabled: bool, _source: Option<String>) -> Result<()> {
        if self.active.is_some() {
            let (queue, monitor_enabled, need_stream) = {
                let p = self.active.as_ref().unwrap();
                (
                    p.monitor_queue.clone(),
                    p.monitor_enabled.clone(),
                    p.monitor_stream.is_none(),
                )
            };
            if enabled {
                if need_stream {
                    let host = default_host();
                    let dev = select_default_output(&host)?;
                    let health = self.active.as_ref().unwrap().health.clone();
                    let stream = build_output_stream(
                        &dev,
                        queue.clone(),
                        Some(health),
                        true,
                    )?;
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
            // Con el motor apagado se monitorea el micro crudo (lo mismo que recibe el
            // adaptador virtual). Conviene usar auriculares para evitar acople.
            self.ensure_passthrough()?;
            if let Err(e) = self.enable_passthrough_monitor() {
                self.monitor = false;
                return Err(e);
            }
            Ok(())
        } else {
            self.disable_passthrough_monitor();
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
        if let Some(p) = self.pending_start.as_mut() {
            if let Some(o) = p.req.as_object_mut() {
                if let Ok(v) = serde_json::to_value(&fx) {
                    o.insert("fx".into(), v);
                }
            }
        }
    }

    /// Arma la peticion de arranque a partir del motor activo para poder reconstruirlo
    /// sin perder motor, modelo, filtro de voz ni mejoras.
    fn recovery_req(&self, p: &ActivePipeline) -> Value {
        serde_json::json!({
            "cmd": "start",
            "engine": p.engine,
            "model": p.model,
            "preset": p.preset,
            "source": p.source,
            "voice": p.voice,
            "voice_mode": p.voice_mode,
            "voice_threshold": p.voice_threshold,
            "fx": p.fx,
            "monitor": self.monitor,
        })
    }

    fn queue_active_recovery(&mut self, reason: &str) {
        let Some(p) = self.active.as_ref() else {
            return;
        };
        let req = self.recovery_req(p);
        eprintln!("[purrfectmic-win] reiniciando motor de audio ({reason})");
        self.stop_pipeline();
        self.pending_start = Some(PendingStart {
            req,
            attempts: 0,
            next_try: Instant::now(),
            since: Instant::now(),
        });
    }

    fn retry_pending_start(&mut self) {
        let Some(mut p) = self.pending_start.take() else {
            return;
        };
        if Instant::now() < p.next_try {
            self.pending_start = Some(p);
            return;
        }
        p.attempts += 1;
        if let Some(o) = p.req.as_object_mut() {
            o.insert("monitor".into(), Value::Bool(self.monitor));
        }
        match self.start(&p.req) {
            Ok(()) => {
                eprintln!(
                    "[purrfectmic-win] motor de audio recuperado (intento {})",
                    p.attempts
                );
            }
            Err(e) => {
                eprintln!(
                    "[purrfectmic-win] no se pudo recuperar el motor ({}/{}): {e:#}",
                    p.attempts, MAX_RECOVERY_ATTEMPTS
                );
                // Mantener el micro crudo disponible mientras se reintenta.
                if let Err(pe) = self.ensure_passthrough() {
                    eprintln!("[purrfectmic-win] paso directo de respaldo: {pe:#}");
                }
                if p.attempts < MAX_RECOVERY_ATTEMPTS {
                    p.next_try = Instant::now() + Duration::from_millis(1200);
                    self.pending_start = Some(p);
                } else {
                    eprintln!(
                        "[purrfectmic-win] se agotaron los reintentos; queda el paso directo del micro"
                    );
                }
            }
        }
    }

    fn restart_passthrough(&mut self, reason: &str) {
        eprintln!("[purrfectmic-win] reiniciando paso directo del micro ({reason})");
        let src = self.source.clone();
        let want_monitor = self.monitor;
        self.stop_passthrough();
        self.monitor = want_monitor;
        match self.start_passthrough(src.as_deref()) {
            Ok(()) => self.passthrough_retry_at = None,
            Err(e) => {
                eprintln!("[purrfectmic-win] no se pudo reiniciar el paso directo: {e:#}");
                self.monitor = want_monitor;
                self.passthrough_retry_at =
                    Some(Instant::now() + Duration::from_millis(1500));
            }
        }
    }

    /// Vigilancia llamada desde el sondeo de estado: detecta reanudaciones tras
    /// suspender Windows y streams WASAPI que dejaron de entregar audio.
    fn watchdog(&mut self) {
        let now_wall = SystemTime::now();
        let now_inst = Instant::now();
        let mut resumed = false;
        if let Some((w, i)) = self.last_tick {
            let dw = now_wall
                .duration_since(w)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            let di = now_inst.duration_since(i).as_secs_f64();
            if dw > di + 1.5 {
                resumed = true;
            }
        }
        self.last_tick = Some((now_wall, now_inst));

        if resumed {
            eprintln!("[purrfectmic-win] reanudación del sistema detectada");
            if self.active.is_some() {
                self.queue_active_recovery("reanudación");
            } else if self.passthrough.is_some() {
                self.restart_passthrough("reanudación");
            }
        }

        let active_stale = self
            .active
            .as_ref()
            .map(|p| {
                let expect_monitor = self.monitor && p.monitor_stream.is_some();
                p.health.stale(true, true, expect_monitor)
            })
            .unwrap_or(false);
        if active_stale {
            self.queue_active_recovery("stream de audio detenido");
        }

        if self.pending_start.is_some() {
            self.retry_pending_start();
        }

        if self.active.is_none() && self.pending_start.is_none() {
            let now = Instant::now();
            let due = self
                .passthrough_retry_at
                .map(|t| now >= t)
                .unwrap_or(true);
            let stale = self
                .passthrough
                .as_ref()
                .map(|p| {
                    let expect_monitor = self.monitor && p.monitor_stream.is_some();
                    p.health.stale(true, true, expect_monitor)
                })
                .unwrap_or(false);
            if due && stale {
                self.restart_passthrough("stream de audio detenido");
            } else if due && self.passthrough.is_none() && self.passthrough_wanted {
                // Si el paso directo fallo al iniciar o al recuperarse, reintentar.
                self.restart_passthrough("paso directo ausente");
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
        // Estado deseado de "Escucharse" durante el arranque; al final queda el real.
        self.monitor = monitor;

        let res = resolve_resources(&engine, &model)?;
        let host = default_host();
        let in_dev = match select_input_device(&host, source.as_deref()) {
            Ok(dev) => dev,
            Err(e) if source.is_some() => {
                // El micro elegido pudo desaparecer tras suspender/reanudar: usar el
                // predeterminado real para no dejar el micro virtual en silencio.
                eprintln!(
                    "[purrfectmic-win] micro seleccionado no disponible ({e:#}); usando el predeterminado"
                );
                select_input_device(&host, None)?
            }
            Err(e) => return Err(e),
        };
        let virtual_dev = select_virtual_output(&host)?;

        let capture_q = AudioQueue::new(LIVE_QUEUE_MAX);
        let virtual_q = AudioQueue::new(LIVE_QUEUE_MAX);
        let monitor_q = AudioQueue::new(LIVE_QUEUE_MAX);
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
        disable_power_throttling();
        let thread = thread::spawn(move || {
            boost_current_thread(2); // THREAD_PRIORITY_HIGHEST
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

        let health = AudioHealth::new();
        let capture_stream = match build_capture_stream_with_monitor(
            &in_dev,
            capture_q,
            None,
            Some(health.clone()),
        ) {
            Ok(s) => s,
            Err(e) => {
                stop.store(true, Ordering::SeqCst);
                let _ = thread.join();
                return Err(e);
            }
        };
        let output_stream = match build_output_stream(
            &virtual_dev,
            virtual_q,
            Some(health.clone()),
            false,
        ) {
            Ok(s) => s,
            Err(e) => {
                stop.store(true, Ordering::SeqCst);
                drop(capture_stream);
                let _ = thread.join();
                return Err(e);
            }
        };

        let monitor_stream = if monitor {
            let health_mon = health.clone();
            match select_default_output(&host)
                .and_then(|dev| {
                    build_output_stream(&dev, monitor_q.clone(), Some(health_mon), true)
                })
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
            voice: voice.clone(),
            voice_threshold,
            fx: fx.clone(),
            health,
        });
        self.monitor = monitor_on;
        Ok(())
    }

    fn handle(&mut self, req: &Value) -> WinReply {
        let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("");
        match cmd {
            "start" => {
                self.pending_start = None;
                self.passthrough_retry_at = None;
                match self.start(req) {
                    Ok(()) => self.status_reply(),
                    Err(e) => {
                        // Aunque el motor falle al arrancar, el adaptador sigue pasando el micro
                        // crudo. "Escucharse" se apaga (la UI tambien lo apaga al recibir el error).
                        self.monitor = false;
                        if let Err(pe) = self.ensure_passthrough() {
                            eprintln!("[purrfectmic-win] paso directo: {pe:#}");
                        }
                        self.error_reply(format!("{e:#}"))
                    }
                }
            }
            "stop" => {
                // Al apagar el motor se mantiene "Escucharse" si estaba activo: ahora se
                // monitorea el micro crudo a traves del paso directo.
                self.pending_start = None;
                self.passthrough_retry_at = None;
                self.stop_pipeline();
                if let Err(e) = self.ensure_passthrough() {
                    eprintln!("[purrfectmic-win] paso directo: {e:#}");
                    self.monitor = false;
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
            "status" => {
                self.watchdog();
                self.status_reply()
            }
            "quit" => {
                self.pending_start = None;
                self.stop_all();
                self.status_reply()
            }
            other => self.error_reply(format!("comando desconocido: {other}")),
        }
    }
}

static ENGINE: OnceLock<Mutex<WinEngine>> = OnceLock::new();

pub fn handle_request(req: Value, _timeout: Duration) -> Result<Value> {
    disable_power_throttling();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_44100_sigue_una_senoide() {
        let mut r = MonoResampler::new(48_000, 44_100);
        let f = 440.0f32;
        let input: Vec<f32> = (0..48_000)
            .map(|n| (2.0 * std::f32::consts::PI * f * n as f32 / 48_000.0).sin())
            .collect();
        let mut out = Vec::new();
        for chunk in input.chunks(480) {
            r.process(chunk, &mut out);
        }
        assert!(out.len() > 43_000, "salida corta: {}", out.len());
        let mut err = 0.0f64;
        let mut sig = 0.0f64;
        for (i, &y) in out.iter().enumerate().skip(200).take(40_000) {
            let ideal =
                (2.0 * std::f64::consts::PI * f as f64 * i as f64 / 44_100.0).sin() as f32;
            let d = (y - ideal) as f64;
            err += d * d;
            sig += (ideal as f64) * (ideal as f64);
        }
        let rel = (err / sig).sqrt();
        assert!(rel < 0.01, "error relativo alto: {rel}");
    }

    #[test]
    fn out_feeder_mantiene_colchon_con_jitter_y_deriva() {
        // Productor: 480 muestras cada 10 ms (48 kHz). Consumidor: bloques de 480 frames
        // con jitter y, en algunos casos, reloj 500 ppm mas rapido o mas lento.
        for &(ppm, jitter) in &[
            (0.0f64, 0.0f64),
            (0.0, 0.0015),
            (500.0, 0.0015),
            (-500.0, 0.0015),
        ] {
            let q = AudioQueue::new(OUT_SR as usize * 2);
            let mut feeder = OutFeeder::new(q.clone(), 2, 48_000);
            let period = 10.0 * (1.0 - ppm * 1e-6);
            let mut block = vec![0.0f32; 480 * 2];
            let mut produced = 0.0f64;
            let mut t_cons = 0.0f64;
            let mut t_prod_next = 0.0f64;
            let mut phase = 0usize;
            let mut silencios = 0;
            let mut total = 0;
            while t_cons < 20_000.0 {
                while t_prod_next <= t_cons {
                    let chunk: Vec<f32> = (0..480)
                        .map(|k| ((produced + k as f64) as f32 * 0.05).sin())
                        .collect();
                    produced += 480.0;
                    q.push(&chunk);
                    t_prod_next += 10.0;
                }
                feeder.fill(&mut block);
                total += 1;
                if t_cons > 500.0 && block.iter().all(|&x| x == 0.0) {
                    silencios += 1;
                }
                phase += 1;
                let j = if jitter == 0.0 {
                    0.0
                } else if phase % 2 == 0 {
                    jitter
                } else {
                    -jitter
                };
                t_cons += period * (1.0 + j);
            }
            assert_eq!(
                silencios, 0,
                "ppm={ppm} jitter={jitter}: {silencios}/{total} bloques en silencio"
            );
            assert!(feeder.primed, "ppm={ppm} jitter={jitter}: quedo sin primar");
        }
    }
}
