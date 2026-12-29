use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};

use openkrisp::denoise::{self, Denoiser, FRAME};
use openkrisp::enhance::{Preset, VoiceChain};
use openkrisp::fx::{Enhancement, FxConfig};

const SINK_NAME: &str = "purrfectmic_sink";
const MIC_NAME: &str = "purrfectmic_mic";
const MIC_DESC: &str = "PurrfectMic Mic";
const SINK_DESC: &str = "PurrfectMic";
const DEFAULT_MODEL: &str = "dfn3";
const DEFAULT_ENGINE: &str = "dpdf";
const DEFAULT_DPDF_MODEL: &str = "dpdfnet8_48khz_hr";
const DEFAULT_LATENCY: &str = "10ms";

#[derive(Parser)]
#[command(name = "openkrisp", version, about = "Microfono virtual con IA para Linux")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Enciende el microfono virtual OpenKrisp Mic
    On {
        /// Motor: dpdf (DPDFNet8 48 kHz, ~40 ms) o dsp (DFN3)
        #[arg(long, default_value = DEFAULT_ENGINE)]
        engine: String,
        #[arg(long, default_value = DEFAULT_MODEL)]
        model: String,
        /// Cadena de voz: podcast (denoise + aire + EQ + master) o none (solo denoise)
        #[arg(long, default_value = "podcast")]
        preset: String,
        /// Nombre o id del microfono real (por defecto, el microfono del sistema)
        #[arg(long)]
        source: Option<String>,
        /// No cambiar el microfono por defecto del sistema
        #[arg(long)]
        no_default: bool,
        /// WAV(s) de la voz a detectar (huella de voz) para el filtro de hablante
        #[arg(long = "voice")]
        voice: Vec<String>,
        /// Que hacer con la voz matriculada: exclude (silenciarla) u only (dejar solo esa)
        #[arg(long, default_value = "exclude")]
        voice_mode: String,
        /// Umbral de similitud de voz (0-1); por defecto se calibra con la matricula
        #[arg(long)]
        voice_threshold: Option<f32>,
    },
    /// Apaga el microfono virtual
    Off,
    /// Muestra el estado
    Status,
    /// Apaga todo y cierra el daemon
    Quit,
    /// Ejecuta el daemon en primer plano (lo usan los comandos on/off/status)
    Daemon,
}

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn socket_path() -> PathBuf {
    runtime_dir().join("openkrisp.sock")
}

fn state_dir() -> PathBuf {
    match std::env::var_os("XDG_STATE_HOME") {
        Some(v) => PathBuf::from(v),
        None => PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join(".local")
            .join("state"),
    }
    .join("openkrisp")
}

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
enum Request {
    Start {
        engine: Option<String>,
        model: Option<String>,
        preset: Option<String>,
        source: Option<String>,
        set_default: Option<bool>,
        voice: Option<Vec<String>>,
        voice_mode: Option<String>,
        voice_threshold: Option<f32>,
        fx: Option<FxConfig>,
        monitor: Option<bool>,
    },
    #[serde(rename = "set_fx")]
    SetFx {
        fx: FxConfig,
    },
    #[serde(rename = "set_monitor")]
    SetMonitor {
        enabled: bool,
        source: Option<String>,
    },
    #[serde(rename = "set_source")]
    SetSource {
        source: Option<String>,
    },
    Stop,
    Status,
    Quit,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Reply {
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
    message: Option<String>,
}

impl Reply {
    fn error(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: Some(message.into()),
            ..Default::default()
        }
    }
}

/// Niveles RMS (0..1) compartidos entre los hilos de audio y el daemon.
#[derive(Default)]
struct Levels {
    rms_in: AtomicU32,
    rms_out: AtomicU32,
}

impl Levels {
    fn set(atom: &AtomicU32, v: f32) {
        let clamped = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        atom.store(clamped.to_bits(), Ordering::Relaxed);
    }
    fn get(atom: &AtomicU32) -> f32 {
        f32::from_bits(atom.load(Ordering::Relaxed))
    }
    fn rms(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum: f32 = samples.iter().map(|&x| x * x).sum();
        (sum / samples.len() as f32).sqrt()
    }
    fn get_in(&self) -> f32 {
        Self::get(&self.rms_in)
    }
    fn get_out(&self) -> f32 {
        Self::get(&self.rms_out)
    }
}

struct Pipeline {
    capture: Child,
    playback: Child,
    monitor: Option<Child>,
    monitor_in: Arc<Mutex<Option<WavWriter>>>,
    workers: Vec<Child>,
    pumps: Vec<JoinHandle<()>>,
    levels: Arc<Levels>,
}

struct PendingRestart {
    attempts: u32,
    next_try: Instant,
    since: Instant,
    was_virtual_default: bool,
    monitor: bool,
}

const MAX_RESTART_ATTEMPTS: u32 = 8;

#[derive(Default)]
struct Engine {
    pipeline: Option<Pipeline>,
    engine: String,
    model: String,
    preset: String,
    source: Option<String>,
    capture_source: Option<String>,
    started_at: Option<Instant>,
    loopback: Option<Child>,
    prev_default_source: Option<String>,
    voice_mode: String,
    voice_count: usize,
    start_voice: Vec<String>,
    start_voice_threshold: Option<f32>,
    start_set_default: bool,
    fx: FxConfig,
    fx_shared: Option<Arc<Mutex<Enhancement>>>,
    monitor: bool,
    last_idle_check: Option<Instant>,
    /// La UI pidio mantener el micro virtual con paso directo del micro crudo.
    passthrough_requested: bool,
    raw_pass: Option<Child>,
    raw_monitor: Option<Child>,
    raw_source: Option<String>,
    default_is_virtual: bool,
    pending_restart: Option<PendingRestart>,
    idle_retry_at: Option<Instant>,
    last_link_check: Option<Instant>,
}

fn configure_child(cmd: &mut Command) {
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
}

fn child_alive(slot: &mut Option<Child>) -> bool {
    match slot.as_mut() {
        Some(c) => matches!(c.try_wait(), Ok(None)),
        None => false,
    }
}

fn node_is_muted(id: u32) -> Option<bool> {
    let out = Command::new("wpctl")
        .args(["get-volume", &id.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    Some(text.to_ascii_uppercase().contains("[MUTED]"))
}

fn node_volume(id: u32) -> Option<f32> {
    let out = Command::new("wpctl")
        .args(["get-volume", &id.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let rest = text.trim().strip_prefix("Volume:")?;
    rest.split_whitespace().next()?.parse::<f32>().ok()
}

/// Desmutea un nodo (micro real o virtual) sin tocar su volumen. Si es virtual y
/// quedo en volumen 0, lo devuelve a 1.0 para que las apps no reciban silencio.
fn ensure_node_unmuted(id: u32, restore_volume: bool) {
    if node_is_muted(id).unwrap_or(false) {
        let _ = Command::new("wpctl")
            .args(["set-mute", &id.to_string(), "0"])
            .output();
    }
    if restore_volume {
        if let Some(v) = node_volume(id) {
            if v < 0.001 {
                let _ = Command::new("wpctl")
                    .args(["set-volume", &id.to_string(), "1.0"])
                    .output();
            }
        }
    }
}

fn find_source_id_by_name(name: &str) -> Option<u32> {
    let status = wpctl_status();
    for id in source_ids_from_status(&status) {
        if node_name_for_id(id).as_deref() == Some(name) {
            return Some(id);
        }
    }
    None
}

fn source_exists_in_status(status: &str, name: &str) -> bool {
    for id in source_ids_from_status(status) {
        if node_name_for_id(id).as_deref() == Some(name) {
            return true;
        }
    }
    false
}

fn pw_link_pairs() -> Vec<(String, String)> {
    let out = match Command::new("pw-link").arg("-l").output() {
        Ok(o) => o,
        Err(_) => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut pairs = Vec::new();
    let mut current: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        let leading = line.len() != trimmed.len();
        if let Some(rest) = trimmed
            .strip_prefix("|->")
            .or_else(|| trimmed.strip_prefix("|<-"))
        {
            if let (Some(cur), Some(other)) = (&current, rest.split_whitespace().next()) {
                pairs.push((cur.clone(), other.to_string()));
                pairs.push((other.to_string(), cur.clone()));
            }
        } else if !leading && trimmed.contains(':') {
            current = Some(trimmed.to_string());
        }
    }
    pairs
}

fn node_part(port: &str) -> &str {
    port.split(':').next().unwrap_or(port)
}

fn raw_pass_linked(resolved: Option<&str>, pairs: &[(String, String)]) -> bool {
    if pairs.is_empty() {
        return true;
    }
    let mut has_capture = resolved.is_none();
    let mut has_output = false;
    for (a, b) in pairs {
        let (na, nb) = (node_part(a), node_part(b));
        if na == "input.openkrisp-rawpass" {
            if let Some(src) = resolved {
                if nb == src {
                    has_capture = true;
                }
            } else if nb != "purrfectmic_mic" && nb != "purrfectmic_sink" {
                has_capture = true;
            }
        }
        if (na == "output.openkrisp-rawpass" && nb == SINK_NAME)
            || (na == SINK_NAME && nb == "output.openkrisp-rawpass")
        {
            has_output = true;
        }
    }
    has_capture && has_output
}

fn pipeline_linked(capture_source: Option<&str>, pairs: &[(String, String)]) -> bool {
    if pairs.is_empty() {
        return true;
    }
    let mut has_capture = capture_source.is_none();
    let mut has_output = false;
    for (a, b) in pairs {
        let (na, nb) = (node_part(a), node_part(b));
        if na == "pw-cat" && nb == "pw-cat" {
            continue;
        }
        if let Some(src) = capture_source {
            if nb == "pw-cat" && na == src {
                has_capture = true;
            }
        } else if nb == "pw-cat" && na.starts_with("alsa_") && na != SINK_NAME {
            has_capture = true;
        }
        if (na == "pw-cat" && nb == SINK_NAME) || (na == SINK_NAME && nb == "pw-cat") {
            has_output = true;
        }
    }
    has_capture && has_output
}

fn spawn_loopback() -> Result<Child> {
    let capture_props = format!(
        "media.class=Audio/Sink node.name={SINK_NAME} node.description=\"{SINK_DESC}\" audio.channels=1 audio.position=MONO"
    );
    let playback_props = format!(
        "media.class=Audio/Source node.name={MIC_NAME} node.description=\"{MIC_DESC}\" audio.channels=1 audio.position=MONO"
    );
    let mut cmd = Command::new("pw-loopback");
    cmd.args([
        "-n",
        "openkrisp",
        "--channels",
        "1",
        "-m",
        "MONO",
        "--capture-props",
        &capture_props,
        "--playback-props",
        &playback_props,
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    configure_child(&mut cmd);
    cmd.spawn().context("no se pudo ejecutar pw-loopback")
}

fn kill_child(slot: &mut Option<Child>) {
    if let Some(mut child) = slot.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Paso directo del micro real al sink del micro virtual (motor apagado).
/// Enlaza el microfono con `purrfectmic_sink` dentro de PipeWire, sin pasar por Rust.
fn spawn_raw_passthrough(source: Option<&str>) -> Result<Child> {
    let mut cmd = Command::new("pw-loopback");
    cmd.args([
        "-n",
        "openkrisp-rawpass",
        "-c",
        "1",
        "-m",
        "MONO",
        "-l",
        "10",
    ]);
    if let Some(src) = source.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.args(["-C", src]);
    }
    cmd.args(["-P", SINK_NAME]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_child(&mut cmd);
    cmd.spawn().context("no se pudo iniciar el paso directo del micro")
}

/// Monitoreo directo (Escucharse con el motor apagado): micro real -> salida por defecto.
fn spawn_raw_monitor(source: Option<&str>) -> Result<Child> {
    let mut cmd = Command::new("pw-loopback");
    cmd.args([
        "-n",
        "openkrisp-monitor",
        "-c",
        "1",
        "-m",
        "MONO",
        "-l",
        "10",
    ]);
    if let Some(src) = source.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.args(["-C", src]);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_child(&mut cmd);
    cmd.spawn().context("no se pudo iniciar el monitoreo directo")
}

fn source_ids_from_status(status: &str) -> Vec<u32> {
    let mut in_sources = false;
    let mut ids = Vec::new();
    for line in status.lines() {
        if line.contains("Sources:") {
            in_sources = true;
            continue;
        }
        if in_sources
            && (line.contains("Filters:")
                || line.contains("Streams:")
                || line.contains("Devices:")
                || line.contains("Sinks:")
                || line.contains("Video"))
        {
            break;
        }
        if !in_sources {
            continue;
        }
        let cleaned = line.replace('│', " ");
        for tok in cleaned.split_whitespace() {
            if let Some(num) = tok.strip_suffix('.') {
                if let Ok(id) = num.parse::<u32>() {
                    ids.push(id);
                    break;
                }
            }
        }
    }
    ids
}

fn pump_audio(
    mut input: impl Read,
    mut output: impl Write,
    monitor_in: Arc<Mutex<Option<WavWriter>>>,
    denoiser: &mut dyn Denoiser,
    levels: Arc<Levels>,
    fx_shared: Arc<Mutex<Enhancement>>,
) -> Result<()> {
    let mut raw = [0u8; FRAME * 4];
    let mut inp = [0f32; FRAME];
    let mut out = [0f32; FRAME];
    let mut bytes = [0u8; FRAME * 4];
    loop {
        let mut filled = 0;
        while filled < raw.len() {
            match input.read(&mut raw[filled..]) {
                Ok(0) => return Ok(()),
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
        for i in 0..FRAME {
            inp[i] = f32::from_le_bytes([
                raw[4 * i],
                raw[4 * i + 1],
                raw[4 * i + 2],
                raw[4 * i + 3],
            ]);
        }
        Levels::set(&levels.rms_in, Levels::rms(&inp));
        denoiser.process(&inp, &mut out)?;
        if let Ok(mut fx) = fx_shared.lock() {
            fx.apply(&mut out);
        }
        Levels::set(&levels.rms_out, Levels::rms(&out));
        for i in 0..FRAME {
            bytes[4 * i..4 * i + 4].copy_from_slice(&out[i].to_le_bytes());
        }
        output.write_all(&bytes)?;
        write_monitor(&monitor_in, &bytes);
    }
}

fn project_root() -> PathBuf {
    std::env::var_os("OPENKRISP_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
}

fn sibling_binary(root: &PathBuf, name: &str) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        let p = exe.with_file_name(name);
        if p.is_file() {
            return Some(p);
        }
    }
    let p = root.join("target").join("release").join(name);
    p.is_file().then_some(p)
}

fn ort_lib_path(root: &PathBuf) -> Option<PathBuf> {
    if let Some(env_path) = std::env::var_os("OPENKRISP_ORT_LIB").map(PathBuf::from) {
        if env_path.is_file() {
            return Some(env_path);
        }
    }
    let p = root
        .join("runtime")
        .join("linux-x86_64")
        .join("libonnxruntime.so.1.32.0");
    p.is_file().then_some(p)
}

/// ONNX Runtime 1.24.1 con OpenVINO: solo para el worker DPDFNet en modo GPU.
fn ort_gpu_lib_path(root: &PathBuf) -> Option<PathBuf> {
    if let Some(env_path) = std::env::var_os("OPENKRISP_ORT_GPU_LIB").map(PathBuf::from) {
        if env_path.is_file() {
            return Some(env_path);
        }
    }
    let p = root
        .join("runtime")
        .join("linux-x86_64")
        .join("libonnxruntime.so.1.24.1");
    p.is_file().then_some(p)
}

fn speaker_runtime_paths(root: &PathBuf) -> Option<(PathBuf, PathBuf)> {
    let lib = root
        .join("runtime")
        .join("linux-x86_64")
        .join("libsherpa-onnx-c-api.so");
    if !lib.is_file() {
        return None;
    }
    let model = [
        root.join("models").join("speaker").join("3dspeaker_eres2net_base.onnx"),
        root.join("windows").join("models").join("3dspeaker_eres2net_base.onnx"),
    ]
    .into_iter()
    .find(|p| p.is_file())?;
    Some((lib, model))
}

/// Worker DPDFNet en Rust puro (src/bin/openkrisp-dpdf-worker.rs) + ONNX Runtime del runtime.
fn worker_command(engine: &str, model: &str) -> Result<Command> {
    if engine != "dpdf" && engine != "gpu" {
        bail!("no hay worker para el motor {engine}");
    }
    let root = project_root();
    let dpdf_model = if model.starts_with("dpdfnet") {
        model
    } else {
        DEFAULT_DPDF_MODEL
    };
    let worker = sibling_binary(&root, "openkrisp-dpdf-worker")
        .ok_or_else(|| anyhow!("falta openkrisp-dpdf-worker; compila el proyecto Rust"))?;
    let model_path = root
        .join("windows")
        .join("models")
        .join(format!("{dpdf_model}.onnx"));
    if !model_path.is_file() {
        bail!("no existe el modelo DPDFNet: {}", model_path.display());
    }
    let ort_lib = if engine == "gpu" {
        ort_gpu_lib_path(&root).ok_or_else(|| {
            anyhow!("no existe ONNX Runtime GPU (runtime/linux-x86_64/libonnxruntime.so.1.24.1)")
        })?
    } else {
        ort_lib_path(&root).ok_or_else(|| {
            anyhow!("no existe ONNX Runtime (runtime/linux-x86_64/libonnxruntime.so.1.32.0)")
        })?
    };
    let mut cmd = Command::new(worker);
    cmd.arg("--model")
        .arg(model_path)
        .arg("--ort-lib")
        .arg(ort_lib)
        .arg("--threads")
        .arg("2");
    if engine == "gpu" {
        cmd.arg("--gpu");
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_child(&mut cmd);
    Ok(cmd)
}

/// Filtro de hablante en Rust (openkrisp-spk-worker + sherpa-onnx C API + runtime propio).
fn gate_command(
    voice: &[String],
    mode: &str,
    threshold: Option<f32>,
    enhance_enroll: bool,
) -> Result<Command> {
    let root = project_root();
    let worker = sibling_binary(&root, "openkrisp-spk-worker")
        .ok_or_else(|| anyhow!("falta openkrisp-spk-worker; compila el proyecto Rust"))?;
    let (lib, model) = speaker_runtime_paths(&root).ok_or_else(|| {
        anyhow!(
            "faltan runtime de sherpa-onnx (runtime/linux-x86_64/libsherpa-onnx-c-api.so) o el modelo de voz"
        )
    })?;
    let mut cmd = Command::new(worker);
    cmd.arg("--model")
        .arg(model)
        .arg("--lib")
        .arg(lib)
        .arg("--mode")
        .arg(mode)
        .arg("--enroll");
    for v in voice {
        let path = PathBuf::from(v);
        if !path.exists() {
            bail!("no existe el WAV de voz: {v}");
        }
        cmd.arg(path);
    }
    if let Some(t) = threshold {
        cmd.arg("--threshold").arg(format!("{t}"));
    }
    if !enhance_enroll {
        cmd.arg("--no-enhance");
    } else {
        let enh_model = root
            .join("windows")
            .join("models")
            .join(format!("{DEFAULT_DPDF_MODEL}.onnx"));
        if enh_model.is_file() {
            cmd.arg("--enhance-model").arg(enh_model);
        }
        if let Some(ort) = ort_lib_path(&root) {
            cmd.arg("--ort-lib").arg(ort);
        }
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_child(&mut cmd);
    Ok(cmd)
}

fn spawn_capture(source: &Option<String>) -> Result<Child> {
    let mut cap_cmd = Command::new("pw-cat");
    let mut cap_args: Vec<String> = [
        "-r",
        "-a",
        "--rate",
        "48000",
        "--channels",
        "1",
        "--format",
        "f32",
        "--latency",
        DEFAULT_LATENCY,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Some(src) = source {
        cap_args.push("--target".to_string());
        cap_args.push(src.clone());
    }
    cap_args.push("-".to_string());
    cap_cmd.args(&cap_args);
    cap_cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_child(&mut cap_cmd);
    cap_cmd.spawn().context("no se pudo iniciar la captura")
}

/// Cabecera WAV IEEE float 48 kHz mono con tamano de streaming "infinito".
/// pw-cat -p en modo raw (-a) por stdin rellena con ceros los bloques que le
/// llegan incompletos (1 de cada 4 bloques => glitches cada 21 ms, sonido
/// robotico). Leyendo un WAV por stdin, libsndfile bloquea hasta completar el
/// bloque y no inserta silencios.
fn write_wav_stream_header(out: &mut impl Write) -> std::io::Result<()> {
    const STREAM: u32 = 0x7000_0000;
    const RIFF: u32 = 50 + STREAM;
    let mut h = Vec::with_capacity(58);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&RIFF.to_le_bytes());
    h.extend_from_slice(b"WAVE");
    h.extend_from_slice(b"fmt ");
    h.extend_from_slice(&18u32.to_le_bytes());
    h.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
    h.extend_from_slice(&1u16.to_le_bytes()); // mono
    h.extend_from_slice(&48_000u32.to_le_bytes());
    h.extend_from_slice(&192_000u32.to_le_bytes());
    h.extend_from_slice(&4u16.to_le_bytes());
    h.extend_from_slice(&32u16.to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes()); // cbSize
    h.extend_from_slice(b"fact");
    h.extend_from_slice(&4u32.to_le_bytes());
    h.extend_from_slice(&0x1C00_0000u32.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&STREAM.to_le_bytes());
    out.write_all(&h)
}

/// Escritor con colchon inicial (~43 ms = 2 cuantos de PipeWire a 48 kHz mono f32).
/// pw-cat -p lee stdin en bloques de 1024 frames y rellena con ceros si el pipe
/// tiene menos bytes en ese instante (glitches cada 21 ms). Acumular este colchon
/// antes de empezar a escribir mantiene el pipe siempre por delante del lector.
const WAV_PREFILL_BYTES: usize = 8192;

struct WavWriter {
    inner: ChildStdin,
    pending: Vec<u8>,
    primed: bool,
}

impl WavWriter {
    fn new(mut inner: ChildStdin) -> Result<Self> {
        write_wav_stream_header(&mut inner).context("no se pudo iniciar el flujo WAV")?;
        Ok(Self {
            inner,
            pending: Vec::with_capacity(WAV_PREFILL_BYTES),
            primed: false,
        })
    }
}

impl Write for WavWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.primed {
            return self.inner.write(buf);
        }
        let need = WAV_PREFILL_BYTES - self.pending.len();
        let take = need.min(buf.len());
        self.pending.extend_from_slice(&buf[..take]);
        if self.pending.len() >= WAV_PREFILL_BYTES {
            let p = std::mem::take(&mut self.pending);
            self.inner.write_all(&p)?;
            self.primed = true;
        }
        Ok(take)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.pending.is_empty() {
            self.inner.write_all(&self.pending)?;
            self.pending.clear();
        }
        self.inner.flush()
    }
}

fn take_wav_stdin(child: &mut Child) -> Result<WavWriter> {
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("sin tuberia de entrada de audio"))?;
    WavWriter::new(stdin)
}

fn spawn_playback() -> Result<Child> {
    let mut play_cmd = Command::new("pw-cat");
    play_cmd
        .args(["-p", "--latency", DEFAULT_LATENCY, "--target", SINK_NAME, "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_child(&mut play_cmd);
    play_cmd.spawn().context("no se pudo iniciar la reproduccion")
}

/// Reproduccion al altavoz/auriculares por defecto (monitoreo "Escucharse").
fn spawn_monitor_playback() -> Result<Child> {
    let mut play_cmd = Command::new("pw-cat");
    play_cmd
        .args(["-p", "--latency", DEFAULT_LATENCY, "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_child(&mut play_cmd);
    play_cmd
        .spawn()
        .context("no se pudo iniciar el monitoreo (pw-cat)")
}

fn write_monitor(monitor_in: &Arc<Mutex<Option<WavWriter>>>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    if let Ok(mut guard) = monitor_in.lock() {
        let failed = match guard.as_mut() {
            Some(writer) => writer.write_all(bytes).is_err(),
            None => false,
        };
        if failed {
            guard.take();
        }
    }
}

fn spawn_pipeline_dsp(
    denoiser: Box<dyn Denoiser>,
    source: Option<String>,
    fx_shared: Arc<Mutex<Enhancement>>,
    monitor_on: bool,
) -> Result<Pipeline> {
    let mut capture = spawn_capture(&source)?;
    let input = capture
        .stdout
        .take()
        .ok_or_else(|| anyhow!("sin tuberia de salida en la captura"))?;
    let mut playback = spawn_playback()?;
    let output = take_wav_stdin(&mut playback)?;

    let monitor_in = Arc::new(Mutex::new(None));
    let monitor = if monitor_on {
        match spawn_monitor_playback() {
            Ok(mut child) => match take_wav_stdin(&mut child) {
                Ok(stdin) => {
                    *monitor_in.lock().unwrap() = Some(stdin);
                    Some(child)
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
            },
            Err(e) => {
                let _ = capture.kill();
                let _ = capture.wait();
                let _ = playback.kill();
                let _ = playback.wait();
                return Err(e);
            }
        }
    } else {
        None
    };

    let levels = Arc::new(Levels::default());
    let levels_pump = levels.clone();
    let monitor_pump = monitor_in.clone();
    let mut denoiser = denoiser;
    let pump = thread::spawn(move || {
        if let Err(e) = pump_audio(
            input,
            output,
            monitor_pump,
            denoiser.as_mut(),
            levels_pump,
            fx_shared,
        ) {
            eprintln!("[openkrisp] el pipeline termino: {e:#}");
        }
    });

    Ok(Pipeline {
        capture,
        playback,
        monitor,
        monitor_in,
        workers: Vec::new(),
        pumps: vec![pump],
        levels,
    })
}

fn copy_pump_metered(
    mut input: impl Read,
    mut output: impl Write,
    meter: Option<(Arc<Levels>, bool)>,
) {
    let mut buf = [0u8; 8192];
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::BrokenPipe {
                    eprintln!("[openkrisp] copia de audio terminada: {e}");
                }
                break;
            }
        };
        if let Some((lv, is_in)) = &meter {
            let mut sum = 0f32;
            let mut cnt = 0usize;
            for c in buf[..n].chunks_exact(4) {
                let x = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                if x.is_finite() {
                    sum += x * x;
                    cnt += 1;
                }
            }
            if cnt > 0 {
                let rms = (sum / cnt as f32).sqrt();
                let atom = if *is_in { &lv.rms_in } else { &lv.rms_out };
                let prev = Levels::get(atom);
                Levels::set(atom, 0.55 * prev + 0.45 * rms);
            }
        }
        if let Err(e) = output.write_all(&buf[..n]) {
            if e.kind() != std::io::ErrorKind::BrokenPipe {
                eprintln!("[openkrisp] escritura de audio terminada: {e}");
            }
            break;
        }
    }
}

/// Etapa final en el propio daemon: aplica las mejoras de voz en tiempo real y escribe al
/// microfono virtual. El estado compartido permite cambiar la configuracion en vivo.
fn spawn_fx_pump(
    mut input: impl Read + Send + 'static,
    mut output: impl Write + Send + 'static,
    monitor_in: Arc<Mutex<Option<WavWriter>>>,
    fx_shared: Arc<Mutex<Enhancement>>,
    levels: Arc<Levels>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut raw = [0u8; 8192];
        let mut pending: Vec<u8> = Vec::with_capacity(8192);
        loop {
            let n = match input.read(&mut raw) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    if e.kind() != std::io::ErrorKind::BrokenPipe {
                        eprintln!("[openkrisp] lectura de audio terminada: {e}");
                    }
                    break;
                }
            };
            pending.extend_from_slice(&raw[..n]);
            let count = pending.len() / 4;
            if count == 0 {
                continue;
            }
            let used = count * 4;
            let mut samples: Vec<f32> = Vec::with_capacity(count);
            for c in pending[..used].chunks_exact(4) {
                let x = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                samples.push(if x.is_finite() { x } else { 0.0 });
            }
            if let Ok(mut fx) = fx_shared.lock() {
                fx.apply(&mut samples);
            }
            let rms = Levels::rms(&samples);
            let prev = Levels::get(&levels.rms_out);
            Levels::set(&levels.rms_out, 0.55 * prev + 0.45 * rms);
            let mut out = Vec::with_capacity(used);
            for s in &samples {
                out.extend_from_slice(&s.to_le_bytes());
            }
            pending.drain(..used);
            if let Err(e) = output.write_all(&out) {
                if e.kind() != std::io::ErrorKind::BrokenPipe {
                    eprintln!("[openkrisp] escritura de audio terminada: {e}");
                }
                break;
            }
            write_monitor(&monitor_in, &out);
        }
        if let Ok(mut guard) = monitor_in.lock() {
            guard.take();
        }
    })
}

fn kill_workers(workers: &mut Vec<Child>) {
    for w in workers.iter_mut() {
        let _ = w.kill();
    }
    for w in workers.iter_mut() {
        let _ = w.wait();
    }
}

/// Arranca uno o mas workers en cadena (p. ej. DPDFNet -> filtro de voz) y los conecta
/// entre la captura y la reproduccion. Todos deben avisar READY por stderr.
fn spawn_pipeline_worker(
    worker_cmds: Vec<Command>,
    source: Option<String>,
    fx_shared: Arc<Mutex<Enhancement>>,
    monitor_on: bool,
) -> Result<Pipeline> {
    if worker_cmds.is_empty() {
        bail!("no hay workers de audio que iniciar");
    }
    let n = worker_cmds.len();
    let mut workers: Vec<Child> = Vec::with_capacity(n);
    let (tx, rx) = mpsc::channel::<(usize, String)>();

    for (idx, mut cmd) in worker_cmds.into_iter().enumerate() {
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                kill_workers(&mut workers);
                return Err(e).context("no se pudo iniciar un worker de audio");
            }
        };
        let stderr = match child.stderr.take() {
            Some(s) => s,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                kill_workers(&mut workers);
                bail!("un worker de audio no tiene stderr");
            }
        };
        let tx = tx.clone();
        thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(std::result::Result::ok) {
                let _ = tx.send((idx, line));
            }
        });
        workers.push(child);
    }
    drop(tx);

    let mut ready = vec![false; n];
    let deadline = Instant::now() + Duration::from_secs(45);
    while ready.iter().any(|r| !r) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            kill_workers(&mut workers);
            bail!("un worker de audio no estuvo listo a tiempo");
        }
        match rx.recv_timeout(left) {
            Ok((i, line)) => {
                eprintln!("[worker {i}] {line}");
                if line.contains("READY") {
                    ready[i] = true;
                }
            }
            Err(_) => {
                kill_workers(&mut workers);
                bail!("un worker de audio no estuvo listo a tiempo");
            }
        }
    }

    let mut capture = match spawn_capture(&source) {
        Ok(c) => c,
        Err(e) => {
            kill_workers(&mut workers);
            return Err(e);
        }
    };
    let cap_out = capture
        .stdout
        .take()
        .ok_or_else(|| anyhow!("sin tuberia de captura"))?;
    let mut playback = match spawn_playback() {
        Ok(p) => p,
        Err(e) => {
            kill_workers(&mut workers);
            return Err(e);
        }
    };
    let play_in = match take_wav_stdin(&mut playback) {
        Ok(s) => s,
        Err(e) => {
            kill_workers(&mut workers);
            return Err(e);
        }
    };

    let monitor_in = Arc::new(Mutex::new(None));
    let monitor = if monitor_on {
        match spawn_monitor_playback() {
            Ok(mut child) => match take_wav_stdin(&mut child) {
                Ok(stdin) => {
                    *monitor_in.lock().unwrap() = Some(stdin);
                    Some(child)
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    kill_workers(&mut workers);
                    return Err(e);
                }
            },
            Err(e) => {
                let _ = capture.kill();
                let _ = capture.wait();
                let _ = playback.kill();
                let _ = playback.wait();
                kill_workers(&mut workers);
                return Err(e);
            }
        }
    } else {
        None
    };

    // cadena: captura -> worker[0] -> ... -> worker[n-1] -> reproduccion
    let levels = Arc::new(Levels::default());
    let mut pumps = Vec::with_capacity(n + 1);
    let mut prev_out: Box<dyn Read + Send> = Box::new(cap_out);
    for (idx, w) in workers.iter_mut().enumerate() {
        let w_in = match w.stdin.take() {
            Some(s) => s,
            None => {
                kill_workers(&mut workers);
                bail!("un worker de audio no tiene stdin");
            }
        };
        let src = prev_out;
        let meter = if idx == 0 {
            Some((levels.clone(), true))
        } else {
            None
        };
        pumps.push(thread::spawn(move || copy_pump_metered(src, w_in, meter)));
        match w.stdout.take() {
            Some(s) => prev_out = Box::new(s),
            None => {
                kill_workers(&mut workers);
                bail!("un worker de audio no tiene stdout");
            }
        }
    }
    pumps.push(spawn_fx_pump(
        prev_out,
        play_in,
        monitor_in.clone(),
        fx_shared,
        levels.clone(),
    ));

    Ok(Pipeline {
        capture,
        playback,
        monitor,
        monitor_in,
        workers,
        pumps,
        levels,
    })
}

fn wpctl_status() -> String {
    match Command::new("wpctl").arg("status").output() {
        Ok(out) => String::from_utf8_lossy(&out.stdout).into_owned(),
        Err(_) => String::new(),
    }
}

fn extract_id(line: &str) -> Option<u32> {
    line.split_whitespace()
        .find_map(|tok| tok.strip_suffix('.').and_then(|n| n.parse::<u32>().ok()))
}

fn parse_default_source(status: &str) -> Option<u32> {
    let mut in_sources = false;
    for line in status.lines() {
        if line.contains("Sources:") {
            in_sources = true;
            continue;
        }
        if in_sources
            && (line.contains("Filters:")
                || line.contains("Streams:")
                || line.contains("Devices:")
                || line.contains("Sinks:")
                || line.contains("Video"))
        {
            break;
        }
        if in_sources && line.contains('*') {
            if let Some(id) = extract_id(line) {
                return Some(id);
            }
        }
    }
    None
}

fn find_node_id(status: &str, name: &str) -> Option<u32> {
    for line in status.lines() {
        if line.contains(name) {
            if let Some(id) = extract_id(line) {
                return Some(id);
            }
        }
    }
    None
}

fn node_name_for_id(id: u32) -> Option<String> {
    let out = Command::new("wpctl")
        .args(["inspect", &id.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(rest) = line.split("node.name =").nth(1) {
            let name = rest.trim().trim_matches('"');
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

impl Engine {
    fn status_reply(&self) -> Reply {
        let pending = self.pending_restart.as_ref();
        let active = self.pipeline.is_some() || pending.is_some();
        let (level_in, level_out) = match &self.pipeline {
            Some(p) => (Some(p.levels.get_in()), Some(p.levels.get_out())),
            None => (None, None),
        };
        let uptime = self
            .started_at
            .map(|t| t.elapsed().as_secs())
            .or_else(|| pending.map(|p| p.since.elapsed().as_secs()));
        Reply {
            ok: true,
            active,
            level_in,
            level_out,
            fx: Some(self.fx.clone()),
            monitor: Some(self.monitor),
            engine: active.then(|| self.engine.clone()),
            model: active.then(|| self.model.clone()),
            preset: active.then(|| self.preset.clone()),
            source: if active { self.source.clone() } else { None },
            uptime_s: uptime,
            voice_mode: (active && self.voice_count > 0).then(|| self.voice_mode.clone()),
            voice_count: (active && self.voice_count > 0).then_some(self.voice_count),
            message: None,
        }
    }

    fn stop_processing(&mut self) {
        if let Some(mut p) = self.pipeline.take() {
            if let Ok(mut guard) = p.monitor_in.lock() {
                guard.take();
            }
            if let Some(mut m) = p.monitor.take() {
                let _ = m.kill();
                let _ = m.wait();
            }
            let _ = p.capture.kill();
            let _ = p.playback.kill();
            for w in p.workers.iter_mut() {
                let _ = w.kill();
            }
            let _ = p.capture.wait();
            let _ = p.playback.wait();
            for w in p.workers.iter_mut() {
                let _ = w.wait();
            }
            for t in p.pumps {
                let _ = t.join();
            }
        }
        self.fx_shared = None;
        self.started_at = None;
    }

    fn stop_loopback(&mut self) {
        kill_child(&mut self.loopback);
    }

    fn kill_raw_pass(&mut self) {
        kill_child(&mut self.raw_pass);
        self.raw_source = None;
    }

    fn kill_raw_monitor(&mut self) {
        kill_child(&mut self.raw_monitor);
    }

    fn restore_default_source(&mut self) {
        if self.default_is_virtual {
            let mut restored = false;
            if let Some(prev) = self.prev_default_source.clone() {
                if let Some(id) = find_source_id_by_name(&prev) {
                    let _ = Command::new("wpctl")
                        .args(["set-default", &id.to_string()])
                        .output();
                    restored = true;
                }
            }
            if !restored {
                // El nodo fisico pudo cambiar de id/desaparecer tras suspender.
                let status = wpctl_status();
                for id in source_ids_from_status(&status) {
                    if let Some(name) = node_name_for_id(id) {
                        if name != MIC_NAME && !name.contains("purrfectmic") {
                            let _ = Command::new("wpctl")
                                .args(["set-default", &id.to_string()])
                                .output();
                            break;
                        }
                    }
                }
            }
            self.default_is_virtual = false;
        }
    }

    fn loopback_ok(&mut self) -> bool {
        if !child_alive(&mut self.loopback) {
            return false;
        }
        let status = wpctl_status();
        find_node_id(&status, MIC_NAME).is_some() && find_node_id(&status, SINK_NAME).is_some()
    }

    fn ensure_virtual_unmuted(&self) {
        let status = wpctl_status();
        if let Some(id) = find_node_id(&status, MIC_NAME) {
            ensure_node_unmuted(id, true);
        }
        if let Some(id) = find_node_id(&status, SINK_NAME) {
            ensure_node_unmuted(id, true);
        }
    }

    fn ensure_capture_unmuted(&self, resolved: Option<&str>) {
        if let Some(src) = resolved {
            if let Some(id) = find_source_id_by_name(src) {
                ensure_node_unmuted(id, false);
            }
        }
    }

    fn ensure_loopback(&mut self) -> Result<()> {
        if self.loopback_ok() {
            self.ensure_virtual_unmuted();
            return Ok(());
        }
        self.stop_loopback();
        let mut lb = spawn_loopback()?;
        let mut ready = false;
        for _ in 0..30 {
            thread::sleep(Duration::from_millis(50));
            if let Ok(Some(st)) = lb.try_wait() {
                bail!("pw-loopback termino antes de tiempo ({st})");
            }
            let status = wpctl_status();
            if find_node_id(&status, MIC_NAME).is_some()
                && find_node_id(&status, SINK_NAME).is_some()
            {
                ready = true;
                break;
            }
        }
        if !ready {
            let _ = lb.kill();
            let _ = lb.wait();
            bail!("pw-loopback no creo los nodos virtuales");
        }
        self.loopback = Some(lb);
        self.ensure_virtual_unmuted();
        Ok(())
    }

    fn set_virtual_default(&mut self) {
        let status = wpctl_status();
        let cur_id = parse_default_source(&status);
        let cur_name = cur_id.and_then(node_name_for_id);
        let cur_is_virtual = cur_name
            .as_deref()
            .map(|n| n == MIC_NAME || n.contains("purrfectmic"))
            .unwrap_or(false);
        if !cur_is_virtual && self.prev_default_source.is_none() {
            if let Some(name) = cur_name {
                if name != MIC_NAME && !name.contains("purrfectmic") {
                    self.prev_default_source = Some(name);
                }
            }
        }
        if let Some(id) = find_node_id(&status, MIC_NAME) {
            let _ = Command::new("wpctl")
                .args(["set-default", &id.to_string()])
                .output();
            self.default_is_virtual = true;
            ensure_node_unmuted(id, true);
            if let Some(sink_id) = find_node_id(&status, SINK_NAME) {
                ensure_node_unmuted(sink_id, true);
            }
        } else {
            eprintln!("[openkrisp] no se encontro el nodo virtual {MIC_NAME} para fijarlo por defecto");
        }
    }

    fn resolve_capture_source(&self, requested: Option<&str>) -> Option<String> {
        if let Some(s) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            if s != MIC_NAME && !s.contains("purrfectmic") {
                return Some(s.to_string());
            }
        }
        let status = wpctl_status();
        if let Some(id) = parse_default_source(&status) {
            if let Some(name) = node_name_for_id(id) {
                if name != MIC_NAME && !name.contains("purrfectmic") {
                    return Some(name);
                }
            }
        }
        if let Some(prev) = &self.prev_default_source {
            if prev != MIC_NAME
                && !prev.contains("purrfectmic")
                && source_exists_in_status(&status, prev)
            {
                return Some(prev.clone());
            }
        }
        for id in source_ids_from_status(&status) {
            if let Some(name) = node_name_for_id(id) {
                if name != MIC_NAME && !name.contains("purrfectmic") {
                    return Some(name);
                }
            }
        }
        None
    }

    fn start_raw_monitor_for(&mut self, source: Option<String>) -> Result<()> {
        self.kill_raw_monitor();
        let child = spawn_raw_monitor(source.as_deref())?;
        self.raw_monitor = Some(child);
        Ok(())
    }

    fn start_raw_passthrough_for(
        &mut self,
        requested_source: Option<&str>,
        force_restart: bool,
    ) -> Result<()> {
        let resolved = self.resolve_capture_source(requested_source);
        let alive = child_alive(&mut self.raw_pass);
        let loop_ok = self.loopback_ok();
        if alive && !force_restart && self.raw_source == resolved && loop_ok {
            self.ensure_virtual_unmuted();
            self.ensure_capture_unmuted(resolved.as_deref());
            return Ok(());
        }
        self.kill_raw_pass();
        self.kill_raw_monitor();
        self.ensure_loopback()?;
        if self.default_is_virtual {
            self.set_virtual_default();
        }
        self.ensure_virtual_unmuted();
        self.ensure_capture_unmuted(resolved.as_deref());
        let child = spawn_raw_passthrough(resolved.as_deref())?;
        self.raw_pass = Some(child);
        self.raw_source = resolved;
        self.idle_retry_at = None;
        self.last_link_check = Some(Instant::now());
        Ok(())
    }

    fn stop_for_start(&mut self) {
        self.pending_restart = None;
        self.idle_retry_at = None;
        self.stop_processing();
        self.kill_raw_pass();
        self.kill_raw_monitor();
        self.stop_loopback();
        self.restore_default_source();
        self.monitor = false;
        self.prev_default_source = None;
        self.raw_source = None;
        self.capture_source = None;
        self.last_link_check = None;
    }

    /// Apaga el motor procesado. Si la UI pidio el paso directo, el micro virtual
    /// sigue disponible con el micro crudo y "Escucharse" pasa a monitorear el crudo.
    fn stop_for_idle(&mut self) {
        self.pending_restart = None;
        self.idle_retry_at = None;
        self.capture_source = None;
        self.stop_processing();
        self.kill_raw_monitor();
        if self.passthrough_requested {
            let src = self.source.clone();
            if let Err(e) = self.start_raw_passthrough_for(src.as_deref(), true) {
                eprintln!("[openkrisp] no se pudo mantener el paso directo del micro: {e:#}");
                self.kill_raw_pass();
                self.stop_loopback();
                self.restore_default_source();
                self.monitor = false;
                self.idle_retry_at = Some(Instant::now() + Duration::from_millis(1500));
                return;
            }
            if self.monitor {
                let resolved = self.raw_source.clone();
                if let Err(e) = self.start_raw_monitor_for(resolved) {
                    eprintln!("[openkrisp] no se pudo iniciar el monitoreo directo: {e:#}");
                    self.monitor = false;
                }
            }
        } else {
            self.kill_raw_pass();
            self.stop_loopback();
            self.restore_default_source();
            self.monitor = false;
        }
    }

    fn stop_for_quit(&mut self) {
        self.pending_restart = None;
        self.idle_retry_at = None;
        self.capture_source = None;
        self.stop_processing();
        self.kill_raw_pass();
        self.kill_raw_monitor();
        self.stop_loopback();
        self.restore_default_source();
        self.monitor = false;
        self.passthrough_requested = false;
        self.source = None;
        self.prev_default_source = None;
        self.last_link_check = None;
    }

    fn recover_after_start_error(&mut self) {
        self.stop_processing();
        self.monitor = false;
        if self.passthrough_requested {
            let src = self.source.clone();
            if let Err(e) = self.start_raw_passthrough_for(src.as_deref(), true) {
                eprintln!("[openkrisp] no se pudo restaurar el paso directo: {e:#}");
            }
        } else {
            self.stop_loopback();
            self.restore_default_source();
        }
    }

    fn set_source(&mut self, source: Option<String>) -> Result<()> {
        self.source = source;
        self.passthrough_requested = true;
        if self.pipeline.is_some() {
            return Ok(());
        }
        let src = self.source.clone();
        self.start_raw_passthrough_for(src.as_deref(), false)?;
        if self.monitor && self.raw_monitor.is_none() {
            let resolved = self.raw_source.clone();
            if let Err(e) = self.start_raw_monitor_for(resolved) {
                self.monitor = false;
                return Err(e);
            }
        }
        Ok(())
    }

    fn set_monitor(&mut self, enabled: bool, _source: Option<String>) -> Result<()> {
        if let Some(p) = self.pending_restart.as_mut() {
            p.monitor = enabled;
        }
        if let Some(p) = self.pipeline.as_mut() {
            if enabled {
                if p.monitor.is_none() {
                    let mut child = spawn_monitor_playback()?;
                    let stdin = take_wav_stdin(&mut child)?;
                    if let Ok(mut guard) = p.monitor_in.lock() {
                        *guard = Some(stdin);
                    }
                    p.monitor = Some(child);
                }
            } else {
                if let Ok(mut guard) = p.monitor_in.lock() {
                    guard.take();
                }
                if let Some(mut child) = p.monitor.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            self.monitor = enabled;
        } else if enabled {
            // Con el motor apagado se monitorea el micro crudo (lo mismo que recibe
            // el micro virtual), usando pw-loopback nativo.
            self.passthrough_requested = true;
            let src = self.source.clone();
            self.start_raw_passthrough_for(src.as_deref(), false)?;
            let resolved = self.raw_source.clone();
            self.monitor = true;
            if let Err(e) = self.start_raw_monitor_for(resolved) {
                self.monitor = false;
                return Err(e);
            }
        } else {
            self.kill_raw_monitor();
            self.monitor = false;
        }
        Ok(())
    }

    fn set_fx(&mut self, fx: FxConfig) {
        self.fx = fx;
        if let Some(shared) = &self.fx_shared {
            if let Ok(mut guard) = shared.lock() {
                *guard = Enhancement::new(&self.fx);
            }
        }
    }

    fn schedule_pipeline_restart(&mut self, reason: &str) {
        if self.pending_restart.is_some() {
            return;
        }
        eprintln!("[openkrisp] reiniciando motor de audio ({reason})");
        let was_virtual_default = self.default_is_virtual;
        let monitor = self.monitor;
        self.stop_processing();
        self.kill_raw_monitor();
        self.pending_restart = Some(PendingRestart {
            attempts: 0,
            next_try: Instant::now(),
            since: Instant::now(),
            was_virtual_default,
            monitor,
        });
    }

    fn retry_pending_restart(&mut self) {
        let Some(mut p) = self.pending_restart.take() else {
            return;
        };
        if Instant::now() < p.next_try {
            self.pending_restart = Some(p);
            return;
        }
        p.attempts += 1;
        let engine = self.engine.clone();
        let model = self.model.clone();
        let preset = self.preset.clone();
        let source = self.source.clone();
        let set_default = self.start_set_default;
        let voice = self.start_voice.clone();
        let voice_mode = self.voice_mode.clone();
        let threshold = self.start_voice_threshold;
        let fx = Some(self.fx.clone());
        let monitor = Some(p.monitor);
        match self.start(
            &engine,
            &model,
            &preset,
            source,
            set_default,
            voice,
            &voice_mode,
            threshold,
            fx,
            monitor,
        ) {
            Ok(()) => {
                eprintln!(
                    "[openkrisp] motor de audio recuperado (intento {})",
                    p.attempts
                );
            }
            Err(e) => {
                eprintln!(
                    "[openkrisp] no se pudo recuperar el motor ({}/{}): {e:#}",
                    p.attempts, MAX_RESTART_ATTEMPTS
                );
                self.monitor = p.monitor;
                if self.passthrough_requested {
                    let src = self.source.clone();
                    match self.start_raw_passthrough_for(src.as_deref(), true) {
                        Ok(()) => {
                            if p.was_virtual_default {
                                self.set_virtual_default();
                            }
                            if self.monitor && self.raw_monitor.is_none() {
                                let resolved = self.raw_source.clone();
                                if let Err(me) = self.start_raw_monitor_for(resolved) {
                                    eprintln!(
                                        "[openkrisp] no se pudo reiniciar el monitoreo directo: {me:#}"
                                    );
                                    self.monitor = false;
                                }
                            }
                        }
                        Err(pe) => {
                            eprintln!("[openkrisp] paso directo de respaldo: {pe:#}");
                        }
                    }
                } else {
                    self.stop_loopback();
                    self.restore_default_source();
                    self.monitor = false;
                }
                if p.attempts < MAX_RESTART_ATTEMPTS {
                    p.next_try = Instant::now() + Duration::from_millis(1000);
                    self.pending_restart = Some(p);
                } else {
                    eprintln!(
                        "[openkrisp] se agotaron los reintentos; queda el paso directo del micro"
                    );
                }
            }
        }
    }

    fn maintain_idle(&mut self, force: bool) {
        if !self.passthrough_requested {
            return;
        }
        let now = Instant::now();
        if !force {
            if let Some(t) = self.last_idle_check {
                if now.duration_since(t) < Duration::from_millis(900) {
                    return;
                }
            }
            if let Some(t) = self.idle_retry_at {
                if now < t {
                    return;
                }
            }
        }
        self.last_idle_check = Some(now);

        let resolved = self.resolve_capture_source(self.source.as_deref());
        let pass_alive = child_alive(&mut self.raw_pass);
        let loop_ok = self.loopback_ok();
        let mut needs_restart = force || !pass_alive || !loop_ok || self.raw_source != resolved;
        if !needs_restart {
            let link_due = self
                .last_link_check
                .map(|t| t.elapsed() >= Duration::from_secs(3))
                .unwrap_or(true);
            if link_due {
                self.last_link_check = Some(Instant::now());
                self.ensure_virtual_unmuted();
                self.ensure_capture_unmuted(self.raw_source.as_deref());
                let pairs = pw_link_pairs();
                if !raw_pass_linked(self.raw_source.as_deref(), &pairs) {
                    needs_restart = true;
                }
            }
        }
        if needs_restart {
            let reason = if force {
                "reanudación"
            } else if !pass_alive {
                "paso directo detenido"
            } else if !loop_ok {
                "nodos virtuales ausentes"
            } else if self.raw_source != resolved {
                "cambió el micrófono"
            } else {
                "conexiones perdidas"
            };
            eprintln!("[openkrisp] reiniciando paso directo del micro ({reason})");
            let src = self.source.clone();
            if let Err(e) = self.start_raw_passthrough_for(src.as_deref(), true) {
                eprintln!("[openkrisp] no se pudo mantener el paso directo del micro: {e:#}");
                self.idle_retry_at = Some(now + Duration::from_millis(1500));
                return;
            }
            if self.monitor && self.raw_monitor.is_none() {
                let resolved = self.raw_source.clone();
                if let Err(e) = self.start_raw_monitor_for(resolved) {
                    eprintln!("[openkrisp] no se pudo reiniciar el monitoreo directo: {e:#}");
                    self.monitor = false;
                }
            }
            return;
        }
        if self.monitor && !child_alive(&mut self.raw_monitor) {
            let resolved = self.raw_source.clone();
            if let Err(e) = self.start_raw_monitor_for(resolved) {
                eprintln!("[openkrisp] no se pudo reiniciar el monitoreo directo: {e:#}");
                self.monitor = false;
            }
        }
    }

    fn maintain(&mut self, resume: bool) {
        let mut idle_force = false;
        if resume {
            eprintln!("[openkrisp] reanudación del sistema detectada");
            if self.pipeline.is_some() {
                self.schedule_pipeline_restart("reanudación");
            } else if let Some(p) = self.pending_restart.as_mut() {
                p.next_try = Instant::now();
            } else if self.passthrough_requested {
                idle_force = true;
            }
        }

        if self.pending_restart.is_some() {
            self.retry_pending_restart();
        }

        if self.pipeline.is_some() && self.pending_restart.is_none() {
            let dead = {
                let p = self.pipeline.as_mut().unwrap();
                let mut d = matches!(p.capture.try_wait(), Ok(Some(_)))
                    || matches!(p.playback.try_wait(), Ok(Some(_)));
                if !d {
                    for w in p.workers.iter_mut() {
                        if matches!(w.try_wait(), Ok(Some(_))) {
                            d = true;
                            break;
                        }
                    }
                }
                if !d {
                    if let Some(m) = p.monitor.as_mut() {
                        if matches!(m.try_wait(), Ok(Some(_))) {
                            d = true;
                        }
                    }
                }
                d
            };
            if dead {
                self.schedule_pipeline_restart("proceso de audio terminó");
            } else {
                let link_due = self
                    .last_link_check
                    .map(|t| t.elapsed() >= Duration::from_secs(2))
                    .unwrap_or(true);
                if link_due {
                    self.last_link_check = Some(Instant::now());
                    self.ensure_virtual_unmuted();
                    self.ensure_capture_unmuted(self.capture_source.as_deref());
                    let pairs = pw_link_pairs();
                    if !pipeline_linked(self.capture_source.as_deref(), &pairs) {
                        self.schedule_pipeline_restart("conexiones de audio perdidas");
                    }
                }
            }
        }

        if self.pipeline.is_none() && self.pending_restart.is_none() {
            self.maintain_idle(idle_force);
        }
    }

    fn start(
        &mut self,
        engine: &str,
        model: &str,
        preset: &str,
        source: Option<String>,
        set_default: bool,
        voice: Vec<String>,
        voice_mode: &str,
        voice_threshold: Option<f32>,
        fx: Option<FxConfig>,
        monitor: Option<bool>,
    ) -> Result<()> {
        let engine = if engine.trim().is_empty() {
            DEFAULT_ENGINE
        } else {
            engine.trim()
        };
        if engine != "dpdf" && engine != "gpu" && engine != "dsp" {
            bail!("motor desconocido: {engine} (usa dpdf, gpu o dsp)");
        }
        let model = if model.trim().is_empty() {
            DEFAULT_MODEL
        } else {
            model
        };
        let preset = if preset.trim().is_empty() {
            "podcast"
        } else {
            preset
        };
        let voice_mode = if voice_mode.trim().is_empty() {
            "exclude"
        } else {
            voice_mode.trim()
        };
        if !voice.is_empty() && voice_mode != "exclude" && voice_mode != "only" {
            bail!("voice-mode invalido: {voice_mode} (usa exclude u only)");
        }
        if !voice.is_empty() && engine == "dsp" {
            bail!("el filtro de voz solo esta disponible con el motor dpdf");
        }
        let fx = fx.unwrap_or_else(|| self.fx.clone());
        self.fx = fx.clone();
        let fx_shared = Arc::new(Mutex::new(Enhancement::new(&fx)));
        let monitor = monitor.unwrap_or(self.monitor);

        // Validar el motor antes de tocar el audio en vivo.
        let mut denoiser = None;
        let mut worker_cmds: Vec<Command> = Vec::new();
        if engine == "dsp" {
            let base = denoise::make(model)?;
            let preset_enum = Preset::parse(preset)?;
            denoiser = Some(VoiceChain::wrap(base, preset_enum));
        } else {
            // El denoiser va primero y el filtro de voz clasifica su salida limpia
            // (la matricula se mejora con DPDFNet para comparar en las mismas condiciones).
            worker_cmds.push(worker_command(engine, model)?);
            if !voice.is_empty() {
                worker_cmds.push(gate_command(
                    &voice,
                    voice_mode,
                    voice_threshold,
                    engine == "dpdf" || engine == "gpu",
                )?);
            }
        }
        self.stop_for_start();
        self.monitor = monitor;
        self.source = source.clone();

        // Resolver el micro real ANTES de cambiar el micro por defecto:
        // si no, la captura se conectaria a nuestro propio micro virtual.
        let status = wpctl_status();
        let prev_default = parse_default_source(&status);
        let capture_source = self.resolve_capture_source(source.as_deref());

        self.ensure_loopback()?;
        self.ensure_virtual_unmuted();
        self.ensure_capture_unmuted(capture_source.as_deref());
        if set_default {
            if let Some(id) = prev_default {
                if let Some(name) = node_name_for_id(id) {
                    if name != MIC_NAME && !name.contains("purrfectmic") {
                        self.prev_default_source = Some(name);
                    }
                }
            }
            self.default_is_virtual = false;
            self.set_virtual_default();
        }

        let spawned = match engine {
            "dsp" => spawn_pipeline_dsp(
                denoiser.expect("el motor dsp siempre prepara un denoiser"),
                capture_source.clone(),
                fx_shared.clone(),
                monitor,
            ),
            _ => spawn_pipeline_worker(
                worker_cmds,
                capture_source.clone(),
                fx_shared.clone(),
                monitor,
            ),
        };
        let pipeline = match spawned {
            Ok(p) => p,
            Err(e) if engine == "gpu" => {
                eprintln!("[openkrisp] GPU no disponible ({e:#}); usando DPDFNet en CPU");
                return self.start(
                    "dpdf",
                    model,
                    preset,
                    source,
                    set_default,
                    voice,
                    voice_mode,
                    voice_threshold,
                    Some(self.fx.clone()),
                    Some(monitor),
                );
            }
            Err(e) => return Err(e),
        };
        self.pipeline = Some(pipeline);
        self.fx_shared = Some(fx_shared);

        thread::sleep(Duration::from_millis(300));
        let capture_dead = self
            .pipeline
            .as_mut()
            .and_then(|p| p.capture.try_wait().ok().flatten());
        let playback_dead = self
            .pipeline
            .as_mut()
            .and_then(|p| p.playback.try_wait().ok().flatten());
        let worker_dead = match self.pipeline.as_mut() {
            Some(p) => p
                .workers
                .iter_mut()
                .any(|w| w.try_wait().ok().flatten().is_some()),
            None => false,
        };
        if capture_dead.is_some() || playback_dead.is_some() || worker_dead {
            bail!("el audio no pudo iniciarse; revisa la fuente y el motor");
        }

        self.engine = engine.to_string();
        if engine == "dpdf" || engine == "gpu" {
            self.model = if model.starts_with("dpdfnet") {
                model.to_string()
            } else {
                DEFAULT_DPDF_MODEL.to_string()
            };
            self.preset = "raw".to_string();
        } else {
            self.model = model.to_string();
            self.preset = preset.to_string();
        }
        self.source = source;
        self.capture_source = capture_source;
        self.voice_mode = voice_mode.to_string();
        self.voice_count = voice.len();
        self.start_voice = voice;
        self.start_voice_threshold = voice_threshold;
        self.start_set_default = set_default;
        self.started_at = Some(Instant::now());
        self.last_link_check = Some(Instant::now());
        self.pending_restart = None;
        self.idle_retry_at = None;
        Ok(())
    }
}

fn handle_connection(mut stream: UnixStream, engine: &mut Engine) -> Result<bool> {
    let mut line = String::new();
    {
        let mut reader = BufReader::new(stream.try_clone()?);
        reader.read_line(&mut line)?;
    }
    let req: Request = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(e) => {
            let reply = Reply::error(format!("peticion invalida: {e}"));
            let _ = serde_json::to_writer(&mut stream, &reply);
            let _ = stream.write_all(b"\n");
            return Ok(false);
        }
    };

    let mut quit = false;
    let reply = match req {
        Request::Start {
            engine: engine_name,
            model,
            preset,
            source,
            set_default,
            voice,
            voice_mode,
            voice_threshold,
            fx,
            monitor,
        } => {
            let engine_name = engine_name.unwrap_or_else(|| DEFAULT_ENGINE.to_string());
            let model = model.unwrap_or_else(|| DEFAULT_MODEL.to_string());
            let preset = preset.unwrap_or_else(|| "podcast".to_string());
            let voice = voice.unwrap_or_default();
            let voice_mode = voice_mode.unwrap_or_else(|| "exclude".to_string());
            match engine.start(
                &engine_name,
                &model,
                &preset,
                source,
                set_default.unwrap_or(true),
                voice,
                &voice_mode,
                voice_threshold,
                fx,
                monitor,
            ) {
                Ok(()) => engine.status_reply(),
                Err(e) => {
                    engine.recover_after_start_error();
                    let mut r = Reply::error(format!("{e:#}"));
                    r.active = engine.pipeline.is_some();
                    r.monitor = Some(engine.monitor);
                    r
                }
            }
        }
        Request::SetFx { fx } => {
            engine.set_fx(fx);
            engine.status_reply()
        }
        Request::SetMonitor { enabled, source } => match engine.set_monitor(enabled, source) {
            Ok(()) => engine.status_reply(),
            Err(e) => {
                let mut r = Reply::error(format!("{e:#}"));
                r.monitor = Some(engine.monitor);
                r
            }
        },
        Request::SetSource { source } => {
            let source = source
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            match engine.set_source(source) {
                Ok(()) => engine.status_reply(),
                Err(e) => {
                    let mut r = Reply::error(format!("no se pudo usar el microfono: {e:#}"));
                    r.monitor = Some(engine.monitor);
                    r
                }
            }
        }
        Request::Stop => {
            engine.stop_for_idle();
            engine.status_reply()
        }
        Request::Status => engine.status_reply(),
        Request::Quit => {
            engine.stop_for_quit();
            quit = true;
            engine.status_reply()
        }
    };
    serde_json::to_writer(&mut stream, &reply)?;
    stream.write_all(b"\n")?;
    Ok(quit)
}

fn clock_ns(clk: libc::clockid_t) -> Option<u64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let rc = unsafe { libc::clock_gettime(clk, &mut ts) };
    if rc == 0 {
        Some(ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64)
    } else {
        None
    }
}

fn run_daemon() -> Result<()> {
    let sock = socket_path();
    if UnixStream::connect(&sock).is_ok() {
        bail!("ya hay un daemon de OpenKrisp corriendo");
    }
    let _ = fs::remove_file(&sock);
    if let Some(parent) = sock.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let listener = UnixListener::bind(&sock)
        .with_context(|| format!("no se pudo abrir {}", sock.display()))?;
    listener.set_nonblocking(true)?;
    let mut engine = Engine {
        engine: DEFAULT_ENGINE.to_string(),
        model: DEFAULT_MODEL.to_string(),
        preset: "podcast".to_string(),
        ..Default::default()
    };
    let mut prev_boot = clock_ns(libc::CLOCK_BOOTTIME);
    let mut prev_mono = clock_ns(libc::CLOCK_MONOTONIC);
    loop {
        let mut quit = false;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
                    match handle_connection(stream, &mut engine) {
                        Ok(true) => {
                            quit = true;
                            break;
                        }
                        Ok(false) => {}
                        Err(e) => eprintln!("[openkrisp] conexion: {e:#}"),
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    eprintln!("[openkrisp] accept: {e}");
                    break;
                }
            }
        }
        if quit {
            break;
        }
        let now_boot = clock_ns(libc::CLOCK_BOOTTIME);
        let now_mono = clock_ns(libc::CLOCK_MONOTONIC);
        let mut resume = false;
        if let (Some(b), Some(m), Some(pb), Some(pm)) =
            (now_boot, now_mono, prev_boot, prev_mono)
        {
            if b > pb && m > pm && (b - pb) > (m - pm).saturating_add(1_000_000_000) {
                resume = true;
            }
        }
        prev_boot = now_boot;
        prev_mono = now_mono;
        engine.maintain(resume);
        thread::sleep(Duration::from_millis(120));
    }
    engine.stop_for_quit();
    let _ = fs::remove_file(&sock);
    Ok(())
}

fn request(req: serde_json::Value) -> Result<Option<Reply>> {
    let mut stream = match UnixStream::connect(socket_path()) {
        Ok(s) => s,
        Err(_) => return Ok(None),
    };
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    stream.write_all(req.to_string().as_bytes())?;
    stream.write_all(b"\n")?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    if line.trim().is_empty() {
        bail!("el daemon cerro la conexion sin responder");
    }
    Ok(Some(serde_json::from_str(line.trim()).context("respuesta invalida del daemon")?))
}

fn ensure_daemon() -> Result<()> {
    if UnixStream::connect(socket_path()).is_ok() {
        return Ok(());
    }
    let exe = std::env::current_exe().context("no se pudo ubicar el ejecutable")?;
    let dir = state_dir();
    fs::create_dir_all(&dir).ok();
    let log_path = dir.join("daemon.log");
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("no se pudo abrir {}", log_path.display()))?;
    let log_err = log.try_clone()?;
    let mut cmd = Command::new(exe);
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().context("no se pudo iniciar el daemon")?;
    for _ in 0..60 {
        thread::sleep(Duration::from_millis(50));
        if UnixStream::connect(socket_path()).is_ok() {
            return Ok(());
        }
    }
    bail!(
        "el daemon no respondio; revisa {}",
        log_path.display()
    )
}

fn print_status(r: &Reply) {
    if r.active {
        let engine = r.engine.as_deref().unwrap_or(DEFAULT_ENGINE);
        let source = r.source.as_deref().unwrap_or("microfono por defecto");
        let up = r.uptime_s.unwrap_or(0);
        let voice = match (&r.voice_mode, r.voice_count) {
            (Some(m), Some(n)) => format!(" · filtro de voz {m} ({n} muestra(s))"),
            _ => String::new(),
        };
        if engine == "dpdf" || engine == "gpu" {
            let etiqueta = if engine == "gpu" { "gpu (OpenVINO)" } else { "dpdf (CPU)" };
            println!("OpenKrisp encendido · motor {etiqueta} (DPDFNet8 48 kHz, latencia ~40 ms) · fuente: {source}{voice} · {up}s");
        } else {
            let model = r.model.as_deref().unwrap_or(DEFAULT_MODEL);
            let preset = r.preset.as_deref().unwrap_or("podcast");
            println!("OpenKrisp encendido · motor dsp · modelo {model} · preset {preset} · fuente: {source} · {up}s");
        }
    } else {
        println!("OpenKrisp apagado");
    }
}

fn cmd_on(
    engine: String,
    model: String,
    preset: String,
    source: Option<String>,
    no_default: bool,
    voice: Vec<String>,
    voice_mode: String,
    voice_threshold: Option<f32>,
) -> Result<()> {
    ensure_daemon()?;
    let req = serde_json::json!({
        "cmd": "start",
        "engine": engine,
        "model": model,
        "preset": preset,
        "source": source,
        "set_default": !no_default,
        "voice": voice,
        "voice_mode": voice_mode,
        "voice_threshold": voice_threshold,
    });
    let reply = request(req)?.ok_or_else(|| anyhow!("daemon no disponible"))?;
    if reply.ok {
        if matches!(reply.engine.as_deref(), Some("dpdf" | "gpu")) {
            println!(
                "OpenKrisp encendido (motor {}: DPDFNet8 48 kHz streaming, latencia ~40 ms). Elige \"PurrfectMic Mic\" como microfono en tus apps.",
                reply.engine.as_deref().unwrap_or("dpdf")
            );
        } else {
            println!(
                "OpenKrisp encendido (motor dsp, modelo {}, preset {}). Elige \"OpenKrisp Mic\" como microfono en tus apps.",
                reply.model.as_deref().unwrap_or(DEFAULT_MODEL),
                reply.preset.as_deref().unwrap_or("podcast"),
            );
        }
        if let (Some(mode), Some(count)) = (&reply.voice_mode, reply.voice_count) {
            println!("Filtro de voz activo: modo {mode}, {count} muestra(s) de referencia.");
        }
        Ok(())
    } else {
        bail!(reply.message.unwrap_or_else(|| "no se pudo encender".into()))
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::On {
            engine,
            model,
            preset,
            source,
            no_default,
            voice,
            voice_mode,
            voice_threshold,
        } => cmd_on(
            engine,
            model,
            preset,
            source,
            no_default,
            voice,
            voice_mode,
            voice_threshold,
        ),
        Cmd::Off => {
            match request(serde_json::json!({ "cmd": "stop" }))? {
                None => println!("OpenKrisp ya estaba apagado"),
                Some(r) if r.ok => println!("OpenKrisp apagado"),
                Some(r) => bail!(r.message.unwrap_or_else(|| "no se pudo apagar".into())),
            }
            Ok(())
        }
        Cmd::Status => {
            match request(serde_json::json!({ "cmd": "status" }))? {
                None => println!("OpenKrisp apagado (sin daemon)"),
                Some(r) => print_status(&r),
            }
            Ok(())
        }
        Cmd::Quit => {
            match request(serde_json::json!({ "cmd": "quit" }))? {
                None => println!("OpenKrisp ya estaba apagado"),
                Some(_) => println!("OpenKrisp detenido y daemon cerrado"),
            }
            Ok(())
        }
        Cmd::Daemon => run_daemon(),
    }
}
