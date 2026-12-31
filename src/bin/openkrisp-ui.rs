#![cfg_attr(windows, windows_subsystem = "windows")]

//! Interfaz grafica de PurrfectMic escrita en Rust + Slint.
//!
//! En Windows habla directamente con el motor en proceso (`win_engine`); en Linux con el
//! daemon por socket Unix. Incluye el actualizador (solo Windows): consulta un origen de
//! actualizaciones (GitHub Releases o manifiesto JSON), descarga el instalador y lo lanza.

use std::cell::RefCell;
#[cfg(unix)]
use std::fs::OpenOptions;
use std::fs;
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use slint::{Model, ModelRc, Timer, TimerMode, VecModel};

use openkrisp::fx::FxConfig;

slint::include_modules!();

// ------------------------------------------------------------------ configuracion

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct UiConfig {
    /// Algoritmo: "dpdf" o "dsp" (DFN3).
    engine: String,
    /// Usar DPDFNet8 en GPU (DirectML) cuando el motor es DPDFNet8. Por defecto si.
    gpu_enabled: bool,
    source: String,
    fx: FxConfig,
    voice_mode: String,
    voice_files: Vec<String>,
    /// IDs de microfonos favoritos (se muestran como botones junto a "Predeterminado").
    fav_mics: Vec<String>,
    /// URL del origen de actualizaciones (vacio = GitHub Releases de PurrfectMic).
    update_url: String,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            engine: "dpdf".into(),
            gpu_enabled: true,
            source: String::new(),
            fx: FxConfig::default(),
            voice_mode: "off".into(),
            voice_files: Vec::new(),
            fav_mics: Vec::new(),
            update_url: String::new(),
        }
    }
}

/// Version de la app (la misma que el instalador).
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Origen de actualizaciones por defecto: ultima release de GitHub (activo cuando el repo
/// sea publico o la release sea accesible). Se puede sobrescribir con `update_url` en
/// ui.json o con la variable de entorno PURRFECTMIC_UPDATE_URL.
const DEFAULT_UPDATE_URL: &str =
    "https://api.github.com/repos/cookiebrkr/PurrfectMic/releases/latest";
/// Script PowerShell que consulta/descarga/instala la actualizacion (se incrusta en el exe).
const UPDATE_SCRIPT: &str = include_str!("../../windows/updater/updater.ps1");
/// En Windows la pestana "Filtro de voz" no se muestra en la version de produccion.
const SHOW_VOICE_FILTER: bool = !cfg!(windows);

#[derive(Clone, Debug)]
struct UpdateCheck {
    status: String,
    latest: String,
    url: String,
    sha256: String,
}

#[cfg(unix)]
fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

#[cfg(windows)]
fn home_dir() -> PathBuf {
    if let Some(v) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(v);
    }
    let drive = std::env::var_os("HOMEDRIVE").unwrap_or_default();
    let path = std::env::var_os("HOMEPATH").unwrap_or_default();
    if !drive.is_empty() || !path.is_empty() {
        return PathBuf::from(format!(
            "{}{}",
            drive.to_string_lossy(),
            path.to_string_lossy()
        ));
    }
    PathBuf::from(".")
}

#[cfg(unix)]
fn config_dir() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(v) => PathBuf::from(v),
        None => home_dir().join(".config"),
    }
    .join("openkrisp")
}

#[cfg(windows)]
fn config_dir() -> PathBuf {
    match std::env::var_os("APPDATA") {
        Some(v) => PathBuf::from(v).join("PurrfectMic"),
        None => home_dir().join(".config").join("PurrfectMic"),
    }
}

fn config_path() -> PathBuf {
    config_dir().join("ui.json")
}

fn samples_dir() -> PathBuf {
    config_dir().join("samples")
}

fn load_config() -> UiConfig {
    let mut cfg: UiConfig = fs::read_to_string(config_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    // Migracion desde versiones anteriores: "gpu" era un motor aparte; ahora es
    // DPDFNet8 con el interruptor "Modo GPU".
    if cfg.engine == "gpu" {
        cfg.engine = "dpdf".into();
        cfg.gpu_enabled = true;
    }
    if !matches!(cfg.engine.as_str(), "dpdf" | "dsp") {
        cfg.engine = "dpdf".into();
    }
    if !matches!(cfg.voice_mode.as_str(), "off" | "exclude" | "only") {
        cfg.voice_mode = "off".into();
    }
    cfg
}

fn save_config(cfg: &UiConfig) {
    let path = config_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let Ok(text) = serde_json::to_string_pretty(cfg) else { return };
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, text).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

// ------------------------------------------------------------------ daemon / IPC

#[cfg(unix)]
fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

#[cfg(unix)]
fn socket_path() -> PathBuf {
    runtime_dir().join("openkrisp.sock")
}

#[cfg(unix)]
fn state_dir() -> PathBuf {
    match std::env::var_os("XDG_STATE_HOME") {
        Some(v) => PathBuf::from(v),
        None => home_dir().join(".local").join("state"),
    }
    .join("openkrisp")
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Reply {
    ok: bool,
    active: bool,
    engine: Option<String>,
    level_in: Option<f32>,
    level_out: Option<f32>,
    #[allow(dead_code)]
    fx: Option<FxConfig>,
    monitor: Option<bool>,
    message: Option<String>,
}

#[cfg(unix)]
fn request(value: serde_json::Value, timeout: Duration) -> Result<Option<Reply>> {
    let mut stream = match UnixStream::connect(socket_path()) {
        Ok(s) => s,
        Err(_) => return Ok(None),
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    stream.write_all(value.to_string().as_bytes())?;
    stream.write_all(b"\n")?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    if line.trim().is_empty() {
        bail!("el daemon cerro la conexion sin responder");
    }
    let reply: Reply = serde_json::from_str(line.trim()).context("respuesta invalida del daemon")?;
    Ok(Some(reply))
}

#[cfg(windows)]
fn request(value: serde_json::Value, timeout: Duration) -> Result<Option<Reply>> {
    let v = openkrisp::win_engine::handle_request(value, timeout)?;
    let reply: Reply = serde_json::from_value(v).context("respuesta invalida del motor")?;
    Ok(Some(reply))
}

#[cfg(unix)]
fn daemon_binary() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name("openkrisp");
        if sibling.is_file() {
            return sibling;
        }
    }
    let built = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("release")
        .join("openkrisp");
    if built.is_file() {
        return built;
    }
    PathBuf::from("openkrisp")
}

#[cfg(unix)]
fn ensure_daemon() -> Result<()> {
    if UnixStream::connect(socket_path()).is_ok() {
        return Ok(());
    }
    let dir = state_dir();
    let _ = fs::create_dir_all(&dir);
    let log_path = dir.join("daemon.log");
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("no se pudo abrir {}", log_path.display()))?;
    let log_err = log.try_clone()?;
    let mut cmd = Command::new(daemon_binary());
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
    for _ in 0..80 {
        thread::sleep(Duration::from_millis(50));
        if UnixStream::connect(socket_path()).is_ok() {
            return Ok(());
        }
    }
    bail!("el daemon no respondio; revisa {}", log_path.display())
}

#[cfg(windows)]
fn ensure_daemon() -> Result<()> {
    Ok(())
}

// ------------------------------------------------------------------ actualizador (Windows)

#[cfg(windows)]
fn update_state_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(v) => PathBuf::from(v).join("PurrfectMic").join("updates"),
        None => config_dir().join("updates"),
    }
}

#[cfg(windows)]
fn ensure_update_script() -> Result<PathBuf> {
    let dir = update_state_dir();
    fs::create_dir_all(&dir)
        .with_context(|| format!("no se pudo crear {}", dir.display()))?;
    let path = dir.join("updater.ps1");
    fs::write(&path, UPDATE_SCRIPT)
        .with_context(|| format!("no se pudo escribir {}", path.display()))?;
    Ok(path)
}

#[cfg(windows)]
fn run_updater_script(script: &Path, mode: &str, extra: &[(&str, &str)]) -> Result<std::process::Output> {
    let mut cmd = Command::new("powershell.exe");
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script);
    cmd.args(["-Mode", mode]);
    for (name, value) in extra {
        cmd.arg(format!("-{name}")).arg(value);
    }
    cmd.output().context("no se pudo ejecutar PowerShell")
}

#[cfg(windows)]
fn check_updates_blocking(url: String) -> Result<UpdateCheck, String> {
    let script = ensure_update_script().map_err(|e| format!("{e:#}"))?;
    let out = run_updater_script(&script, "Check", &[("Url", &url), ("Current", APP_VERSION)])
        .map_err(|e| format!("{e:#}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with('{'))
        .ok_or_else(|| format!("respuesta inesperada del actualizador: {}", stdout.trim()))?;
    let v: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|e| format!("JSON del actualizador: {e}"))?;
    let status = v
        .get("status")
        .and_then(|x| x.as_str())
        .unwrap_or("error")
        .to_string();
    if status == "error" {
        return Err(v
            .get("message")
            .and_then(|x| x.as_str())
            .unwrap_or("error desconocido")
            .to_string());
    }
    Ok(UpdateCheck {
        status,
        latest: v.get("latest").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        url: v.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        sha256: v.get("sha256").and_then(|x| x.as_str()).unwrap_or("").to_string(),
    })
}

#[cfg(windows)]
fn start_update_install(info: &UpdateCheck, state_dir: &Path) -> Result<std::process::Child> {
    let script = ensure_update_script()?;
    let _ = fs::remove_file(state_dir.join("ready.txt"));
    let _ = fs::remove_file(state_dir.join("error.txt"));
    let pid = std::process::id().to_string();
    let dir = state_dir.to_string_lossy().to_string();
    let mut extra: Vec<(&str, &str)> = vec![
        ("DownloadUrl", &info.url),
        ("Version", &info.latest),
        ("WaitPid", &pid),
        ("StateDir", &dir),
    ];
    if !info.sha256.is_empty() {
        extra.push(("Sha256", &info.sha256));
    }
    let mut cmd = Command::new("powershell.exe");
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script);
    cmd.args(["-Mode", "Install"]);
    for (name, value) in &extra {
        cmd.arg(format!("-{name}")).arg(value);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn().context("no se pudo iniciar el actualizador")
}

/// Actualizador ligero para Linux: consulta el mismo origen que Windows (GitHub
/// Releases o manifiesto JSON) con curl y, si hay versión nueva, abre la página
/// de descarga en el navegador (en Linux no hay instalador silencioso).
#[cfg(unix)]
fn check_updates_unix(url: String) -> Result<UpdateCheck, String> {
    let url = if url.trim().is_empty() {
        std::env::var("PURRFECTMIC_UPDATE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_UPDATE_URL.to_string())
    } else {
        url
    };
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "20",
            "-H",
            "User-Agent: PurrfectMic-Updater",
            "-H",
            "Accept: application/vnd.github+json, application/json",
            &url,
        ])
        .output()
        .map_err(|e| format!("no se pudo ejecutar curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "no se pudo consultar el origen de actualizaciones ({})",
            out.status
        ));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("respuesta invalida del actualizador: {e}"))?;
    let (latest, link) = if let Some(ver) = v.get("version").and_then(|x| x.as_str()) {
        (
            ver.to_string(),
            v.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        )
    } else if let Some(tag) = v.get("tag_name").and_then(|x| x.as_str()) {
        let link = v
            .get("html_url")
            .and_then(|x| x.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| {
                "https://github.com/cookiebrkr/PurrfectMic/releases/latest".to_string()
            });
        (tag.to_string(), link)
    } else {
        return Err("El origen de actualizaciones no indica ninguna versión".to_string());
    };
    let normalize = |s: &str| -> String {
        s.trim()
            .trim_start_matches(['v', 'V'])
            .split(['-', '+'])
            .next()
            .unwrap_or("0")
            .to_string()
    };
    let parse = |s: &str| -> Vec<u32> {
        s.split('.')
            .map(|p| p.parse::<u32>().unwrap_or(0))
            .collect()
    };
    let latest_norm = normalize(&latest);
    let mut cur = parse(APP_VERSION);
    let mut new = parse(&latest_norm);
    cur.resize(4, 0);
    new.resize(4, 0);
    let status = if new > cur {
        if link.is_empty() {
            return Err(
                "Hay una versión nueva pero el origen no indica dónde descargarla".to_string(),
            );
        }
        "available"
    } else {
        "latest"
    };
    Ok(UpdateCheck {
        status: status.to_string(),
        latest: latest_norm,
        url: link,
        sha256: String::new(),
    })
}

#[cfg(unix)]
fn configure_child(cmd: &mut Command) {
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
}

#[cfg(windows)]
#[allow(dead_code)]
fn configure_child(_cmd: &mut Command) {}

// ------------------------------------------------------------------ fuentes PipeWire

#[cfg(unix)]
fn node_field(inspect: &str, key: &str) -> Option<String> {
    for line in inspect.lines() {
        let line = line.trim().trim_start_matches('*').trim();
        if let Some(rest) = line.strip_prefix(key) {
            let rest = rest.trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let val = rest.trim().trim_matches('"');
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

#[cfg(unix)]
fn inspect_source(id: u32) -> Option<(String, String)> {
    let out = Command::new("wpctl").args(["inspect", &id.to_string()]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    if node_field(&text, "media.class").as_deref() != Some("Audio/Source") {
        return None;
    }
    let name = node_field(&text, "node.name")?;
    if name.contains("purrfectmic") || name.contains("openkrisp") {
        return None;
    }
    let desc = node_field(&text, "node.description").unwrap_or_else(|| name.clone());
    Some((name, desc))
}

#[cfg(unix)]
fn list_sources() -> Vec<(String, String)> {
    let out = match Command::new("wpctl").arg("status").output() {
        Ok(o) => o,
        Err(_) => return Vec::new(),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut in_sources = false;
    let mut ids: Vec<u32> = Vec::new();
    for line in text.lines() {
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
            in_sources = false;
            continue;
        }
        if !in_sources {
            continue;
        }
        let cleaned = line.replace('│', " ");
        let mut found_id = None;
        for tok in cleaned.split_whitespace() {
            if let Some(num) = tok.strip_suffix('.') {
                if let Ok(id) = num.parse::<u32>() {
                    found_id = Some(id);
                    break;
                }
            }
        }
        if let Some(id) = found_id {
            ids.push(id);
        }
    }
    let mut result: Vec<(String, String)> = Vec::new();
    for id in ids {
        if let Some((name, label)) = inspect_source(id) {
            if !result.iter().any(|(n, _)| n == &name) {
                result.push((name, label));
            }
        }
    }
    // Etiqueta completa y, si dos micros se llaman exactamente igual, se numeran
    // para poder distinguirlos (igual que en Windows).
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for (_, label) in &result {
        *counts.entry(label.clone()).or_default() += 1;
    }
    let mut seen = std::collections::HashMap::<String, usize>::new();
    result
        .into_iter()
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

#[cfg(windows)]
fn list_sources() -> Vec<(String, String)> {
    openkrisp::win_engine::list_input_devices()
}

// ------------------------------------------------------------------ modelos Slint

fn mics_model(pairs: &[(String, String)], favs: &[String]) -> ModelRc<MicOption> {
    let opts: Vec<MicOption> = pairs
        .iter()
        .map(|(name, label)| MicOption {
            id: name.as_str().into(),
            label: label.as_str().into(),
            favorite: favs.iter().any(|f| f == name),
        })
        .collect();
    ModelRc::new(VecModel::from(opts))
}

fn fav_mics_model(pairs: &[(String, String)], favs: &[String]) -> ModelRc<MicOption> {
    let opts: Vec<MicOption> = favs
        .iter()
        .filter_map(|id| {
            pairs.iter().find(|(pid, _)| pid == id).map(|(pid, label)| MicOption {
                id: pid.as_str().into(),
                label: label.as_str().into(),
                favorite: true,
            })
        })
        .collect();
    ModelRc::new(VecModel::from(opts))
}

/// Reconstruye los modelos de microfonos (lista completa y favoritos) a partir del
/// modelo actual, sin volver a enumerar dispositivos.
fn refresh_mic_models(ui: &AppWindow, favs: &[String]) {
    let s = ui.global::<State>();
    let current: Vec<MicOption> = s.get_mics().iter().collect();
    let all: Vec<MicOption> = current
        .iter()
        .map(|m| MicOption {
            id: m.id.clone(),
            label: m.label.clone(),
            favorite: favs.iter().any(|f| f.as_str() == m.id.as_str()),
        })
        .collect();
    let pinned: Vec<MicOption> = favs
        .iter()
        .filter_map(|id| {
            current
                .iter()
                .find(|m| m.id.as_str() == id.as_str())
                .map(|m| MicOption {
                    id: m.id.clone(),
                    label: m.label.clone(),
                    favorite: true,
                })
        })
        .collect();
    s.set_mics(ModelRc::new(VecModel::from(all)));
    s.set_fav_mics(ModelRc::new(VecModel::from(pinned)));
}

fn file_label(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
}

fn voice_model(paths: &[String]) -> ModelRc<VoiceFile> {
    let files: Vec<VoiceFile> = paths
        .iter()
        .map(|p| VoiceFile {
            path: p.as_str().into(),
            name: file_label(p).as_str().into(),
        })
        .collect();
    ModelRc::new(VecModel::from(files))
}

// ------------------------------------------------------------------ acciones UI

fn default_model(engine: &str) -> &'static str {
    match engine {
        "dsp" => "dfn3",
        _ => "dpdfnet8_48khz_hr",
    }
}

/// Motor que se envia al daemon/motor: DPDFNet8 usa "gpu" o "dpdf" segun el interruptor.
fn effective_engine(algorithm: &str, gpu_enabled: bool) -> &'static str {
    if algorithm == "dsp" {
        "dsp"
    } else if gpu_enabled {
        "gpu"
    } else {
        "dpdf"
    }
}

/// Lleva el estado de la UI a partir del motor que responde ("dpdf", "gpu" o "dsp").
fn sync_engine_state(s: &State, reply_engine: &str) {
    match reply_engine {
        "gpu" => {
            if s.get_engine().as_str() != "dpdf" || !s.get_gpu_enabled() {
                s.set_engine("dpdf".into());
                s.set_gpu_enabled(true);
            }
        }
        "dpdf" => {
            if s.get_engine().as_str() != "dpdf" || s.get_gpu_enabled() {
                s.set_engine("dpdf".into());
                s.set_gpu_enabled(false);
            }
        }
        "dsp" => {
            if s.get_engine().as_str() != "dsp" {
                s.set_engine("dsp".into());
            }
        }
        _ => {}
    }
}

fn apply_fx(ui: &AppWindow, fx: &FxConfig) {
    let s = ui.global::<State>();
    s.set_fx_gain(fx.gain_db);
    s.set_fx_body(fx.body_db);
    s.set_fx_clarity(fx.clarity_db);
    s.set_fx_air(fx.air_db);
    s.set_fx_compression(fx.compression);
    s.set_fx_limiter(fx.limiter);
}

fn fx_from_state(ui: &AppWindow) -> FxConfig {
    let s = ui.global::<State>();
    FxConfig {
        gain_db: s.get_fx_gain().round(),
        body_db: s.get_fx_body().round(),
        clarity_db: s.get_fx_clarity().round(),
        air_db: s.get_fx_air().round(),
        compression: s.get_fx_compression().round().clamp(0.0, 100.0),
        limiter: s.get_fx_limiter(),
    }
}

fn level_to_ui(rms: f32) -> f32 {
    if !rms.is_finite() || rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.max(1e-5).log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

type CfgRef = Rc<RefCell<UiConfig>>;
type Deadline = Rc<RefCell<Option<Instant>>>;

fn set_toast(ui: &AppWindow, deadline: &Deadline, text: impl Into<String>, error: bool) {
    let s = ui.global::<State>();
    let text: String = text.into();
    s.set_toast(text.as_str().into());
    s.set_toast_error(error);
    *deadline.borrow_mut() = Some(Instant::now() + Duration::from_millis(4200));
}

#[derive(Clone)]
struct StartPayload {
    engine: String,
    model: String,
    preset: String,
    source: Option<String>,
    set_default: bool,
    voice: Vec<String>,
    voice_mode: String,
    voice_threshold: Option<f32>,
    fx: FxConfig,
    monitor: bool,
}

enum Cmd {
    Start(StartPayload),
    Stop,
    SetMonitor { enabled: bool, source: Option<String> },
    /// Microfono elegido para el paso directo micro -> adaptador con el motor apagado.
    SetSource { source: Option<String>, startup: bool },
    Quit,
}

enum UiEvent {
    Status(Reply),
    StartDone(Result<Reply, String>),
    StopDone(Result<Reply, String>),
    Sources(Vec<(String, String)>),
    VoicesPicked(Vec<PathBuf>),
    RecordDone(Result<PathBuf, String>),
    MonitorFailed(String),
    Toast { text: String, error: bool },
    UpdateChecked { res: Result<UpdateCheck, String>, manual: bool },
    TrayShow,
    TrayToggle,
    TrayQuit,
}

/// Construye el StartPayload con el estado actual de la UI y lo envia al worker.
/// Devuelve false (y muestra un aviso) si no se puede iniciar.
fn send_start(
    ui: &AppWindow,
    cfg: &CfgRef,
    cmd_tx: &mpsc::Sender<Cmd>,
    busy: &Arc<AtomicBool>,
    deadline: &Deadline,
    busy_text: &str,
) -> bool {
    let s = ui.global::<State>();
    if s.get_recording() {
        set_toast(ui, deadline, "Espera a que termine la grabacion", true);
        return false;
    }
    let fx = fx_from_state(ui);
    let algorithm = s.get_engine().to_string();
    let gpu_enabled = s.get_gpu_enabled();
    let engine = effective_engine(&algorithm, gpu_enabled).to_string();
    let mode = s.get_voice_mode().to_string();
    {
        let mut c = cfg.borrow_mut();
        c.engine = algorithm.clone();
        c.gpu_enabled = gpu_enabled;
        c.source = s.get_source_id().to_string();
        c.voice_mode = mode.clone();
        c.fx = fx.clone();
    }
    let files: Vec<String> = cfg.borrow().voice_files.clone();
    // En Windows la version de produccion no muestra el filtro de voz: nunca se envia.
    let use_voice = SHOW_VOICE_FILTER && algorithm != "dsp" && mode != "off";
    if use_voice {
        if files.is_empty() {
            set_toast(ui, deadline, "Añade o graba una muestra de voz para el filtro", true);
            return false;
        }
        if files.iter().any(|p| !Path::new(p).is_file()) {
            set_toast(ui, deadline, "No se encuentra algún WAV de voz", true);
            return false;
        }
    }
    let source = s.get_source_id().to_string();
    let payload = StartPayload {
        model: default_model(&engine).into(),
        preset: "podcast".into(),
        source: if source.is_empty() { None } else { Some(source) },
        set_default: true,
        voice: if use_voice { files } else { Vec::new() },
        voice_mode: if use_voice { mode } else { "exclude".into() },
        voice_threshold: None,
        fx,
        monitor: s.get_monitor_enabled(),
        engine,
    };
    save_config(&cfg.borrow());
    s.set_busy(true);
    s.set_busy_text(busy_text.into());
    busy.store(true, Ordering::Relaxed);
    let _ = cmd_tx.send(Cmd::Start(payload));
    true
}

/// Lanza en segundo plano la comprobacion de actualizaciones (URL vacia = origen por defecto).
fn spawn_update_check(ev_tx: mpsc::Sender<UiEvent>, url: String, manual: bool) {
    thread::spawn(move || {
        #[cfg(windows)]
        let res = {
            let url = if url.trim().is_empty() {
                std::env::var("PURRFECTMIC_UPDATE_URL")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| DEFAULT_UPDATE_URL.to_string())
            } else {
                url
            };
            check_updates_blocking(url)
        };
        #[cfg(not(windows))]
        let res: Result<UpdateCheck, String> = check_updates_unix(url);
        let _ = ev_tx.send(UiEvent::UpdateChecked { res, manual });
    });
}

fn trigger_toggle(
    ui: &AppWindow,
    cfg: &CfgRef,
    cmd_tx: &mpsc::Sender<Cmd>,
    busy: &Arc<AtomicBool>,
    deadline: &Deadline,
) {
    let s = ui.global::<State>();
    if s.get_busy() {
        return;
    }
    if s.get_recording() {
        set_toast(ui, deadline, "Espera a que termine la grabacion", true);
        return;
    }
    if s.get_active() {
        s.set_busy(true);
        s.set_busy_text("Apagando…".into());
        busy.store(true, Ordering::Relaxed);
        let _ = cmd_tx.send(Cmd::Stop);
        return;
    }
    send_start(ui, cfg, cmd_tx, busy, deadline, "Iniciando…");
}

/// Cambia el microfono en uso: lo marca como favorito para que aparezca en la barra,
/// lo guarda en ui.json y, si el motor esta encendido en Windows, reinicia el audio en vivo.
fn select_mic(
    ui: &AppWindow,
    cfg: &CfgRef,
    cmd_tx: &mpsc::Sender<Cmd>,
    busy: &Arc<AtomicBool>,
    deadline: &Deadline,
    id: String,
) {
    let s = ui.global::<State>();
    if s.get_busy() {
        return;
    }
    if id == s.get_source_id().as_str() {
        return;
    }
    s.set_source_id(id.as_str().into());
    {
        let mut c = cfg.borrow_mut();
        c.source = id.clone();
        if !id.is_empty() && !c.fav_mics.contains(&id) {
            c.fav_mics.push(id.clone());
        }
        save_config(&c);
    }
    let favs = cfg.borrow().fav_mics.clone();
    refresh_mic_models(ui, &favs);
    if s.get_active() {
        // Cambio en vivo: reinicia el pipeline con el micro nuevo.
        send_start(ui, cfg, cmd_tx, busy, deadline, "Cambiando entrada…");
    } else {
        // Motor apagado: el adaptador pasa el micro crudo del micro recien elegido.
        let _ = cmd_tx.send(Cmd::SetSource {
            source: if id.is_empty() { None } else { Some(id) },
            startup: false,
        });
    }
}

#[cfg(unix)]
fn pick_wav_files() -> Result<Vec<PathBuf>> {
    let start = if samples_dir().is_dir() {
        samples_dir()
    } else {
        home_dir()
    };
    let kd = Command::new("kdialog")
        .arg("--getopenfilename")
        .arg(&start)
        .arg("Audio WAV (*.wav)")
        .arg("--multiple")
        .arg("--separate-output")
        .output();
    if let Ok(out) = kd {
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(PathBuf::from)
                .collect());
        }
        let code = out.status.code();
        if code == Some(1) {
            return Ok(Vec::new());
        }
        if code == Some(0) {
            return Ok(Vec::new());
        }
    }
    let zn = Command::new("zenity")
        .arg("--file-selection")
        .arg("--multiple")
        .arg("--separator=\n")
        .arg("--file-filter=Audio WAV | *.wav")
        .arg(format!("--filename={}/", start.display()))
        .output();
    if let Ok(out) = zn {
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(PathBuf::from)
                .collect());
        }
        if out.status.code() == Some(1) {
            return Ok(Vec::new());
        }
    }
    bail!("no se encontró un diálogo de archivos (kdialog o zenity)")
}

#[cfg(windows)]
fn pick_wav_files() -> Result<Vec<PathBuf>> {
    use std::os::windows::process::CommandExt;
    let start = if samples_dir().is_dir() {
        samples_dir()
    } else {
        home_dir()
    };
    let init_dir = start.to_string_lossy().replace('\'', "''");
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Multiselect = $true; $d.Filter = 'Audio WAV (*.wav)|*.wav'; $d.InitialDirectory = '{}'; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ $d.FileNames }}",
        init_dir
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", &script])
        .creation_flags(0x0800_0000)
        .output()
        .context("no se pudo abrir el selector de archivos")?;
    if !out.status.success() {
        bail!("no se pudo abrir el selector de archivos");
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect())
}

#[cfg(unix)]
fn record_sample(source: Option<String>) -> Result<PathBuf> {
    let dir = samples_dir();
    fs::create_dir_all(&dir).with_context(|| format!("no se pudo crear {}", dir.display()))?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let path = dir.join(format!("voz-{ts}.wav"));
    let mut cmd = Command::new("pw-record");
    cmd.args([
        "--rate",
        "48000",
        "--channels",
        "1",
        "--format",
        "s16",
        "--latency",
        "50ms",
    ]);
    if let Some(src) = source {
        if !src.is_empty() {
            cmd.arg("--target").arg(src);
        }
    }
    cmd.arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_child(&mut cmd);
    let mut child = cmd.spawn().context("no se pudo iniciar pw-record")?;
    thread::sleep(Duration::from_secs(8));
    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < end => thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let meta = fs::metadata(&path)?;
    if meta.len() < 1000 {
        let _ = fs::remove_file(&path);
        bail!("la grabación quedó vacía");
    }
    Ok(path)
}

#[cfg(windows)]
fn record_sample(source: Option<String>) -> Result<PathBuf> {
    let dir = samples_dir();
    fs::create_dir_all(&dir).with_context(|| format!("no se pudo crear {}", dir.display()))?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let path = dir.join(format!("voz-{ts}.wav"));
    let src = source.filter(|s| !s.is_empty());
    openkrisp::win_engine::record_sample(src.as_deref(), &path)?;
    Ok(path)
}

// ------------------------------------------------------------------ tareas en segundo plano

fn spawn_workers(
    cmd_rx: mpsc::Receiver<Cmd>,
    fx_rx: mpsc::Receiver<FxConfig>,
    ev_tx: mpsc::Sender<UiEvent>,
    busy: Arc<AtomicBool>,
) {
    // Ordenes de encender/apagar/salir.
    {
        let ev_tx = ev_tx.clone();
        let busy = busy.clone();
        thread::spawn(move || {
            while let Ok(cmd) = cmd_rx.recv() {
                match cmd {
                    Cmd::Start(payload) => {
                        let res = (|| -> Result<Reply> {
                            ensure_daemon()?;
                            let req = serde_json::json!({
                                "cmd": "start",
                                "engine": payload.engine,
                                "model": payload.model,
                                "preset": payload.preset,
                                "source": payload.source,
                                "set_default": payload.set_default,
                                "voice": payload.voice,
                                "voice_mode": payload.voice_mode,
                                "voice_threshold": payload.voice_threshold,
                                "fx": payload.fx,
                                "monitor": payload.monitor,
                            });
                            let reply = request(req, Duration::from_secs(90))?
                                .ok_or_else(|| anyhow!("daemon no disponible"))?;
                            if !reply.ok {
                                bail!(reply.message.clone().unwrap_or_else(|| "no se pudo encender".into()));
                            }
                            Ok(reply)
                        })();
                        match res {
                            Ok(reply) => {
                                let _ = ev_tx.send(UiEvent::StartDone(Ok(reply)));
                            }
                            Err(e) => {
                                busy.store(false, Ordering::Relaxed);
                                let _ = ev_tx.send(UiEvent::StartDone(Err(format!("{e:#}"))));
                            }
                        }
                    }
                    Cmd::Stop => {
                        let res = (|| -> Result<Reply> {
                            let reply = request(serde_json::json!({ "cmd": "stop" }), Duration::from_secs(25))?;
                            match reply {
                                None => Ok(Reply { ok: true, active: false, ..Default::default() }),
                                Some(r) if r.ok => Ok(r),
                                Some(r) => bail!(r.message.unwrap_or_else(|| "no se pudo apagar".into())),
                            }
                        })();
                        match res {
                            Ok(reply) => {
                                let _ = ev_tx.send(UiEvent::StopDone(Ok(reply)));
                            }
                            Err(e) => {
                                busy.store(false, Ordering::Relaxed);
                                let _ = ev_tx.send(UiEvent::StopDone(Err(format!("{e:#}"))));
                            }
                        }
                    }
                    Cmd::SetMonitor { enabled, source } => {
                        let res = (|| -> Result<()> {
                            ensure_daemon()?;
                            let req = serde_json::json!({
                                "cmd": "set_monitor",
                                "enabled": enabled,
                                "source": source,
                            });
                            match request(req, Duration::from_secs(10))? {
                                Some(r) if r.ok => Ok(()),
                                Some(r) => bail!(r
                                    .message
                                    .unwrap_or_else(|| "no se pudo cambiar el monitoreo".into())),
                                None => bail!("daemon no disponible"),
                            }
                        })();
                        if let Err(e) = res {
                            let _ = ev_tx.send(UiEvent::MonitorFailed(format!("{e:#}")));
                        }
                    }
                    Cmd::SetSource { source, startup } => {
                        let res = (|| -> Result<()> {
                            ensure_daemon()?;
                            let req = serde_json::json!({
                                "cmd": "set_source",
                                "source": source,
                            });
                            match request(req, Duration::from_secs(10))? {
                                Some(r) if r.ok => Ok(()),
                                Some(r) => bail!(r
                                    .message
                                    .unwrap_or_else(|| "no se pudo usar el microfono".into())),
                                None => bail!("daemon no disponible"),
                            }
                        })();
                        if let Err(e) = res {
                            if startup {
                                eprintln!("[purrfectmic-ui] paso directo del micro: {e:#}");
                            } else {
                                let _ = ev_tx.send(UiEvent::Toast {
                                    text: format!("No se pudo usar el micrófono: {e:#}"),
                                    error: true,
                                });
                            }
                        }
                    }
                    Cmd::Quit => {
                        let _ = request(serde_json::json!({ "cmd": "quit" }), Duration::from_secs(6));
                        let _ = slint::invoke_from_event_loop(|| {
                            let _ = slint::quit_event_loop();
                        });
                        break;
                    }
                }
            }
        });
    }

    // Cambios de mejoras de voz en vivo (con debounce para no saturar el socket).
    thread::spawn(move || {
        while let Ok(mut fx) = fx_rx.recv() {
            while let Ok(newer) = fx_rx.recv_timeout(Duration::from_millis(35)) {
                fx = newer;
            }
            let _ = request(
                serde_json::json!({ "cmd": "set_fx", "fx": fx }),
                Duration::from_millis(600),
            );
        }
    });

    // Sondeo de estado para medidores y sincronizacion.
    let poll_busy = busy;
    thread::spawn(move || loop {
        if !poll_busy.load(Ordering::Relaxed) {
            match request(serde_json::json!({ "cmd": "status" }), Duration::from_millis(320)) {
                Ok(Some(reply)) => {
                    if ev_tx.send(UiEvent::Status(reply)).is_err() {
                        break;
                    }
                }
                Ok(None) => {}
                Err(_) => {}
            }
        }
        thread::sleep(Duration::from_millis(120));
    });
}

// ------------------------------------------------------------------ main

fn main() {
    // En Windows usar el renderizador por software de Slint: la interfaz consume 0% de GPU
    // y toda la GPU queda libre para el motor (o en reposo). El backend winit sigue igual.
    #[cfg(windows)]
    {
        if let Err(e) = slint::BackendSelector::new()
            .backend_name("winit".to_string())
            .renderer_name("software".to_string())
            .select()
        {
            eprintln!("[purrfectmic-ui] no se pudo seleccionar renderizador software: {e}");
        }
    }
    let mut pairs = list_sources();
    if pairs.is_empty() {
        // reintento unico por si el audio del sistema estaba arrancando
        thread::sleep(Duration::from_millis(120));
        pairs = list_sources();
    }
    let mut config = load_config();
    let mut cfg_changed = false;
    if !config.source.is_empty() && !pairs.iter().any(|(id, _)| id == &config.source) {
        config.source.clear();
        cfg_changed = true;
    }
    let before_favs = config.fav_mics.len();
    let mut favs: Vec<String> = Vec::new();
    for id in config.fav_mics.drain(..) {
        if !id.is_empty() && !favs.contains(&id) {
            favs.push(id);
        }
    }
    config.fav_mics = favs;
    if config.fav_mics.len() != before_favs {
        cfg_changed = true;
    }
    if !config.source.is_empty() && !config.fav_mics.contains(&config.source) {
        // Si el micro guardado venia de una version anterior, se marca como favorito
        // para que aparezca en la barra de microfonos.
        config.fav_mics.push(config.source.clone());
        cfg_changed = true;
    }
    let before = config.voice_files.len();
    config.voice_files.retain(|p| Path::new(p).is_file());
    if config.voice_files.len() != before {
        cfg_changed = true;
    }
    if cfg_changed {
        save_config(&config);
    }

    let (ev_tx, ev_rx) = mpsc::channel::<UiEvent>();
    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    let (fx_tx, fx_rx) = mpsc::channel::<FxConfig>();
    let busy = Arc::new(AtomicBool::new(false));
    spawn_workers(cmd_rx, fx_rx, ev_tx.clone(), busy.clone());

    let ui = AppWindow::new().expect("no se pudo crear la ventana");
    // En Wayland/X11 el gestor de ventanas asocia la ventana con purrfectmic.desktop
    // por este app_id; sin eso la barra de tareas no encuentra el icono.
    let _ = slint::set_xdg_app_id("purrfectmic");
    let cfg: CfgRef = Rc::new(RefCell::new(config));
    let deadline: Deadline = Rc::new(RefCell::new(None));

    // estado inicial en la UI
    {
        let s = ui.global::<State>();
        let c = cfg.borrow();
        s.set_engine(c.engine.as_str().into());
        s.set_gpu_enabled(c.gpu_enabled);
        s.set_source_id(c.source.as_str().into());
        s.set_mics(mics_model(&pairs, &c.fav_mics));
        s.set_fav_mics(fav_mics_model(&pairs, &c.fav_mics));
        s.set_voice_mode(c.voice_mode.as_str().into());
        s.set_voice_files(voice_model(&c.voice_files));
        // "Escucharse" siempre empieza apagado: no se restaura de la sesion anterior
        // para que la app no reproduzca nada al abrirse ni con el motor apagado.
        s.set_monitor_enabled(false);
        apply_fx(&ui, &c.fx);
        s.set_app_version(APP_VERSION.into());
        s.set_show_voice_filter(SHOW_VOICE_FILTER);
        s.set_show_updater(true);
        s.set_show_gpu(true);
    }

    // Con el motor apagado, el adaptador sigue pasando el microfono crudo.
    {
        let src = cfg.borrow().source.clone();
        let _ = cmd_tx.send(Cmd::SetSource {
            source: if src.is_empty() { None } else { Some(src) },
            startup: true,
        });
    }

    // Actualizador: comprobacion automatica y silenciosa al arrancar.
    // Se puede desactivar con PURRFECTMIC_NO_UPDATE_CHECK=1.
    if std::env::var("PURRFECTMIC_NO_UPDATE_CHECK").map(|v| v != "1").unwrap_or(true) {
        let url = cfg.borrow().update_url.clone();
        spawn_update_check(ev_tx.clone(), url, false);
    }

    let pending_update: Rc<RefCell<Option<UpdateCheck>>> = Rc::new(RefCell::new(None));

    let ui_weak = ui.as_weak();
    let ui_weak_after = ui.as_weak();
    let actions = ui.global::<Actions>();

    // ------------------------------ callbacks de la ventana
    {
        let ui_weak = ui_weak.clone();
        let cfg = cfg.clone();
        let cmd_tx = cmd_tx.clone();
        let busy = busy.clone();
        let deadline = deadline.clone();
        actions.on_toggle_power(move || {
            if let Some(ui) = ui_weak.upgrade() {
                trigger_toggle(&ui, &cfg, &cmd_tx, &busy, &deadline);
            }
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let cfg = cfg.clone();
        let cmd_tx = cmd_tx.clone();
        let busy = busy.clone();
        let deadline = deadline.clone();
        actions.on_set_engine(move |engine| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let s = ui.global::<State>();
            if s.get_busy() {
                return;
            }
            let id = engine.as_str().to_string();
            if !matches!(id.as_str(), "dpdf" | "dsp") {
                return;
            }
            let active = s.get_active();
            if active && s.get_engine().as_str() == id.as_str() {
                return;
            }
            {
                s.set_engine(id.as_str().into());
                cfg.borrow_mut().engine = id;
                let snapshot = cfg.borrow().clone();
                save_config(&snapshot);
            }
            if active {
                // Cambio en vivo: reinicia el pipeline sin apagar el microfono (pausa breve
                // mientras se carga el nuevo motor).
                send_start(&ui, &cfg, &cmd_tx, &busy, &deadline, "Cambiando motor…");
            }
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let cfg = cfg.clone();
        let cmd_tx = cmd_tx.clone();
        let busy = busy.clone();
        let deadline = deadline.clone();
        actions.on_gpu_changed(move |enabled| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let s = ui.global::<State>();
            if s.get_busy() {
                return;
            }
            if s.get_engine().as_str() != "dpdf" {
                return;
            }
            if cfg.borrow().gpu_enabled == enabled {
                s.set_gpu_enabled(enabled);
                return;
            }
            s.set_gpu_enabled(enabled);
            cfg.borrow_mut().gpu_enabled = enabled;
            save_config(&cfg.borrow());
            if s.get_active() {
                // Cambio en vivo entre GPU y CPU para DPDFNet8.
                send_start(&ui, &cfg, &cmd_tx, &busy, &deadline, "Cambiando modo…");
            }
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let cfg = cfg.clone();
        let cmd_tx = cmd_tx.clone();
        let busy = busy.clone();
        let deadline = deadline.clone();
        actions.on_select_mic(move |id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            select_mic(&ui, &cfg, &cmd_tx, &busy, &deadline, id.as_str().to_string());
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let cfg = cfg.clone();
        let cmd_tx = cmd_tx.clone();
        let busy = busy.clone();
        let deadline = deadline.clone();
        actions.on_toggle_favorite_mic(move |id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let s = ui.global::<State>();
            if s.get_busy() {
                return;
            }
            let id = id.as_str().to_string();
            if id.is_empty() {
                return;
            }
            let was_fav = cfg.borrow().fav_mics.iter().any(|x| x == &id);
            if was_fav {
                let current = {
                    let mut c = cfg.borrow_mut();
                    c.fav_mics.retain(|x| x != &id);
                    let current = c.source == id;
                    save_config(&c);
                    current
                };
                let favs = cfg.borrow().fav_mics.clone();
                refresh_mic_models(&ui, &favs);
                if current {
                    // Si se quita de favoritos el micro en uso, se vuelve a Predeterminado.
                    select_mic(&ui, &cfg, &cmd_tx, &busy, &deadline, String::new());
                }
            } else {
                {
                    let mut c = cfg.borrow_mut();
                    if !c.fav_mics.contains(&id) {
                        c.fav_mics.push(id.clone());
                    }
                    save_config(&c);
                }
                let favs = cfg.borrow().fav_mics.clone();
                refresh_mic_models(&ui, &favs);
                // Añadir a favoritos también lo deja en uso.
                select_mic(&ui, &cfg, &cmd_tx, &busy, &deadline, id);
            }
        });
    }
    {
        let ev_tx = ev_tx.clone();
        actions.on_refresh_mics(move || {
            let ev_tx = ev_tx.clone();
            thread::spawn(move || {
                let list = list_sources();
                let _ = ev_tx.send(UiEvent::Sources(list));
            });
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let cfg = cfg.clone();
        let fx_tx = fx_tx.clone();
        actions.on_fx_changed(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let fx = fx_from_state(&ui);
            cfg.borrow_mut().fx = fx.clone();
            let _ = fx_tx.send(fx);
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let cfg = cfg.clone();
        let fx_tx = fx_tx.clone();
        actions.on_fx_committed(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let fx = fx_from_state(&ui);
            cfg.borrow_mut().fx = fx.clone();
            save_config(&cfg.borrow());
            let _ = fx_tx.send(fx);
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let cfg = cfg.clone();
        let fx_tx = fx_tx.clone();
        actions.on_reset_fx(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let fx = FxConfig::default();
            apply_fx(&ui, &fx);
            cfg.borrow_mut().fx = fx.clone();
            save_config(&cfg.borrow());
            let _ = fx_tx.send(fx);
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let cfg = cfg.clone();
        let deadline = deadline.clone();
        actions.on_voice_mode_changed(move |mode| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mode = mode.as_str().to_string();
            if !matches!(mode.as_str(), "off" | "exclude" | "only") {
                return;
            }
            let s = ui.global::<State>();
            s.set_voice_mode(mode.as_str().into());
            cfg.borrow_mut().voice_mode = mode.clone();
            save_config(&cfg.borrow());
            if s.get_active() && mode != "off" {
                set_toast(&ui, &deadline, "Se aplicará al reiniciar el micrófono", false);
            }
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let cmd_tx = cmd_tx.clone();
        let deadline = deadline.clone();
        actions.on_monitor_changed(move |enabled| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let s = ui.global::<State>();
            // "Escucharse" se puede activar siempre: con el motor encendido se oye la voz
            // procesada y con el motor apagado se oye el micro crudo (lo mismo que recibe
            // el adaptador virtual). Por eso conviene usar auriculares.
            let source = s.get_source_id().to_string();
            let _ = cmd_tx.send(Cmd::SetMonitor {
                enabled,
                source: if source.is_empty() { None } else { Some(source) },
            });
            if enabled {
                set_toast(&ui, &deadline, "Escucharse activado · usa auriculares", false);
            }
        });
    }
    {
        let ev_tx = ev_tx.clone();
        actions.on_add_voice(move || {
            let ev_tx = ev_tx.clone();
            thread::spawn(move || match pick_wav_files() {
                Ok(paths) if paths.is_empty() => {}
                Ok(paths) => {
                    let _ = ev_tx.send(UiEvent::VoicesPicked(paths));
                }
                Err(e) => {
                    let _ = ev_tx.send(UiEvent::Toast {
                        text: format!("No se pudo abrir el selector: {e:#}"),
                        error: true,
                    });
                }
            });
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let ev_tx = ev_tx.clone();
        actions.on_record_voice(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let s = ui.global::<State>();
            if s.get_recording() || s.get_busy() {
                return;
            }
            s.set_recording(true);
            let source = s.get_source_id().to_string();
            let source = if source.is_empty() { None } else { Some(source) };
            let ev_tx = ev_tx.clone();
            thread::spawn(move || {
                let res = record_sample(source).map_err(|e| format!("{e:#}"));
                let _ = ev_tx.send(UiEvent::RecordDone(res));
            });
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let cfg = cfg.clone();
        let deadline = deadline.clone();
        actions.on_remove_voice(move |path| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let path = path.as_str().to_string();
            {
                let mut c = cfg.borrow_mut();
                c.voice_files.retain(|p| p != &path);
                save_config(&c);
            }
            let s = ui.global::<State>();
            s.set_voice_files(voice_model(&cfg.borrow().voice_files));
            if s.get_active() {
                set_toast(&ui, &deadline, "Se aplicará al reiniciar el micrófono", false);
            }
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let deadline = deadline.clone();
        actions.on_dismiss_toast(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.global::<State>().set_toast("".into());
            }
            *deadline.borrow_mut() = None;
        });
    }
    {
        let cmd_tx = cmd_tx.clone();
        actions.on_quit_app(move || {
            let _ = cmd_tx.send(Cmd::Quit);
        });
    }
    {
        let ui_weak = ui_weak.clone();
        actions.on_minimize_window(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.window().set_minimized(true);
            }
        });
    }
    {
        let ui_weak = ui_weak.clone();
        actions.on_close_window(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let _ = ui.hide();
            }
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let cfg = cfg.clone();
        let ev_tx = ev_tx.clone();
        actions.on_check_update(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let s = ui.global::<State>();
            if !s.get_show_updater() || s.get_busy() {
                return;
            }
            if matches!(s.get_update_state().as_str(), "checking" | "downloading") {
                return;
            }
            let url = cfg.borrow().update_url.clone();
            s.set_update_state("checking".into());
            spawn_update_check(ev_tx.clone(), url, true);
        });
    }
    {
        let ui_weak = ui_weak.clone();
        let pending_update = pending_update.clone();
        let deadline = deadline.clone();
        actions.on_install_update(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let s = ui.global::<State>();
            if s.get_update_state().as_str() != "available" {
                return;
            }
            #[cfg(windows)]
            {
                let info = pending_update.borrow().clone();
                match info {
                    Some(info) if info.status == "available" && !info.url.is_empty() => {
                        match start_update_install(&info, &update_state_dir()) {
                            Ok(_child) => {
                                s.set_update_state("downloading".into());
                                set_toast(
                                    &ui,
                                    &deadline,
                                    "Descargando actualización… la app se reiniciará para instalarla",
                                    false,
                                );
                            }
                            Err(e) => set_toast(
                                &ui,
                                &deadline,
                                format!("No se pudo iniciar la actualización: {e:#}"),
                                true,
                            ),
                        }
                    }
                    _ => set_toast(&ui, &deadline, "No hay ninguna actualización disponible", true),
                }
            }
            #[cfg(not(windows))]
            {
                let info = pending_update.borrow().clone();
                match info {
                    Some(info) if info.status == "available" && !info.url.is_empty() => {
                        match Command::new("xdg-open")
                            .arg(&info.url)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn()
                        {
                            Ok(_) => set_toast(
                                &ui,
                                &deadline,
                                "Abriendo la página de la nueva versión…",
                                false,
                            ),
                            Err(e) => set_toast(
                                &ui,
                                &deadline,
                                format!("No se pudo abrir el navegador: {e}"),
                                true,
                            ),
                        }
                    }
                    _ => set_toast(
                        &ui,
                        &deadline,
                        "No hay ninguna actualización disponible",
                        true,
                    ),
                }
            }
        });
    }

    // ------------------------------ bandeja del sistema
    #[cfg(unix)]
    let has_tray = std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some();
    #[cfg(windows)]
    let has_tray = true;
    let _tray = if has_tray { Tray::new().ok() } else { None }.map(|tray| {
        {
            let ev_tx = ev_tx.clone();
            tray.on_show_requested(move || {
                let _ = ev_tx.send(UiEvent::TrayShow);
            });
        }
        {
            let ev_tx = ev_tx.clone();
            tray.on_toggle_requested(move || {
                let _ = ev_tx.send(UiEvent::TrayToggle);
            });
        }
        {
            let ev_tx = ev_tx.clone();
            tray.on_quit_requested(move || {
                let _ = ev_tx.send(UiEvent::TrayQuit);
            });
        }
        tray
    });

    // ------------------------------ bucle de eventos de la UI
    let timer = Timer::default();
    {
        let ui_weak = ui_weak.clone();
        let cfg = cfg.clone();
        let deadline = deadline.clone();
        let cmd_tx = cmd_tx.clone();
        let busy = busy.clone();
        let pending_update = pending_update.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(45), move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            // Auto-ocultar el aviso
            {
                let mut dl = deadline.borrow_mut();
                if let Some(t) = *dl {
                    if Instant::now() >= t {
                        dl.take();
                        if !ui.global::<State>().get_toast().is_empty() {
                            ui.global::<State>().set_toast("".into());
                        }
                    }
                }
            }
            // Actualizador: mientras se descarga, esperar a que el script deje el
            // instalador listo (ready.txt) o informe de un error (error.txt).
            #[cfg(windows)]
            if ui.global::<State>().get_update_state().as_str() == "downloading" {
                let dir = update_state_dir();
                if dir.join("ready.txt").is_file() {
                    let _ = cmd_tx.send(Cmd::Quit);
                } else if let Ok(msg) = fs::read_to_string(dir.join("error.txt")) {
                    let _ = fs::remove_file(dir.join("error.txt"));
                    ui.global::<State>().set_update_state("error".into());
                    set_toast(
                        &ui,
                        &deadline,
                        format!("No se pudo actualizar: {}", msg.trim()),
                        true,
                    );
                }
            }
            while let Ok(ev) = ev_rx.try_recv() {
                match ev {
                    UiEvent::Status(reply) => {
                        // Si la ventana esta oculta o minimizada no hace falta repintar la UI.
                        let visible = ui.window().is_visible() && !ui.window().is_minimized();
                        if !visible {
                            continue;
                        }
                        let s = ui.global::<State>();
                        if !s.get_busy() && s.get_active() != reply.active {
                            s.set_active(reply.active);
                        }
                        if !s.get_busy() && reply.active {
                            if let Some(e) = &reply.engine {
                                if s.get_engine().as_str() != e.as_str() {
                                    sync_engine_state(&s, e.as_str());
                                }
                            }
                        }
                        let (li, lo) = if reply.active {
                            (
                                level_to_ui(reply.level_in.unwrap_or(0.0)),
                                level_to_ui(reply.level_out.unwrap_or(0.0)),
                            )
                        } else {
                            (0.0, 0.0)
                        };
                        // Solo escribir propiedades si cambian: evita repintados continuos en reposo.
                        if (s.get_level_in() - li).abs() > 0.0005 {
                            s.set_level_in(li);
                        }
                        if (s.get_level_out() - lo).abs() > 0.0005 {
                            s.set_level_out(lo);
                        }
                    }
                    UiEvent::StartDone(res) => {
                        let s = ui.global::<State>();
                        busy.store(false, Ordering::Relaxed);
                        s.set_busy(false);
                        match res {
                            Ok(reply) => {
                                s.set_active(true);
                                if let Some(m) = reply.monitor {
                                    s.set_monitor_enabled(m);
                                }
                                let wanted_gpu =
                                    s.get_engine().as_str() == "dpdf" && s.get_gpu_enabled();
                                if let Some(e) = &reply.engine {
                                    sync_engine_state(&s, e.as_str());
                                    if wanted_gpu && e.as_str() == "dpdf" {
                                        set_toast(
                                            &ui,
                                            &deadline,
                                            "GPU no disponible en este equipo; usando DPDFNet en CPU",
                                            false,
                                        );
                                    }
                                }
                                s.set_level_in(level_to_ui(reply.level_in.unwrap_or(0.0)));
                                s.set_level_out(level_to_ui(reply.level_out.unwrap_or(0.0)));
                            }
                            Err(msg) => {
                                s.set_active(false);
                                s.set_monitor_enabled(false);
                                set_toast(&ui, &deadline, msg, true);
                            }
                        }
                    }
                    UiEvent::StopDone(res) => {
                        let s = ui.global::<State>();
                        busy.store(false, Ordering::Relaxed);
                        s.set_busy(false);
                        match res {
                            Ok(reply) => {
                                s.set_active(false);
                                // Al apagar el motor, "Escucharse" sigue activo si lo estaba:
                                // pasa a monitorear el micro crudo.
                                if let Some(m) = reply.monitor {
                                    s.set_monitor_enabled(m);
                                } else {
                                    s.set_monitor_enabled(false);
                                }
                                s.set_level_in(0.0);
                                s.set_level_out(0.0);
                            }
                            Err(msg) => {
                                set_toast(&ui, &deadline, msg, true);
                            }
                        }
                    }
                    UiEvent::UpdateChecked { res, manual } => {
                        let s = ui.global::<State>();
                        match res {
                            Ok(info) if info.status == "available" => {
                                s.set_update_state("available".into());
                                s.set_update_latest(info.latest.as_str().into());
                                set_toast(
                                    &ui,
                                    &deadline,
                                    format!("Nueva versión {} disponible", info.latest),
                                    false,
                                );
                                *pending_update.borrow_mut() = Some(info);
                            }
                            Ok(info) => {
                                s.set_update_state("latest".into());
                                s.set_update_latest(info.latest.as_str().into());
                                *pending_update.borrow_mut() = None;
                                if manual {
                                    set_toast(
                                        &ui,
                                        &deadline,
                                        format!("Ya tienes la última versión (v{APP_VERSION})"),
                                        false,
                                    );
                                }
                            }
                            Err(msg) => {
                                if manual {
                                    s.set_update_state("error".into());
                                    set_toast(
                                        &ui,
                                        &deadline,
                                        format!("No se pudo comprobar la actualización: {msg}"),
                                        true,
                                    );
                                } else {
                                    // Comprobacion automatica silenciosa: dejar el boton manual.
                                    s.set_update_state("idle".into());
                                }
                            }
                        }
                    }
                    UiEvent::Sources(list) => {
                        let s = ui.global::<State>();
                        let mut changed = false;
                        let mut source_cleared = false;
                        {
                            let mut c = cfg.borrow_mut();
                            if !c.source.is_empty() && !list.iter().any(|(id, _)| id == &c.source) {
                                c.source.clear();
                                source_cleared = true;
                                changed = true;
                            }
                            // Los favoritos se conservan aunque el micro no este conectado en
                            // este momento; solo se quitan duplicados.
                            let before = c.fav_mics.len();
                            let mut favs: Vec<String> = Vec::new();
                            for id in c.fav_mics.drain(..) {
                                if !id.is_empty() && !favs.contains(&id) {
                                    favs.push(id);
                                }
                            }
                            c.fav_mics = favs;
                            if c.fav_mics.len() != before {
                                changed = true;
                            }
                            if !c.source.is_empty() && !c.fav_mics.contains(&c.source) {
                                let src = c.source.clone();
                                c.fav_mics.push(src);
                                changed = true;
                            }
                            if changed {
                                save_config(&c);
                            }
                            if source_cleared {
                                s.set_source_id("".into());
                            }
                            s.set_mics(mics_model(&list, &c.fav_mics));
                            s.set_fav_mics(fav_mics_model(&list, &c.fav_mics));
                        }
                        {
                            // Reintentar el paso directo si el micro aparecio despues de abrir la app.
                            let src = cfg.borrow().source.clone();
                            let _ = cmd_tx.send(Cmd::SetSource {
                                source: if src.is_empty() { None } else { Some(src) },
                                startup: true,
                            });
                        }
                    }
                    UiEvent::VoicesPicked(paths) => {
                        let mut added = 0;
                        {
                            let mut c = cfg.borrow_mut();
                            for p in paths {
                                if !p.is_file() {
                                    continue;
                                }
                                let ps = p.to_string_lossy().to_string();
                                if !c.voice_files.contains(&ps) {
                                    c.voice_files.push(ps);
                                    added += 1;
                                }
                            }
                            if added > 0 {
                                save_config(&c);
                            }
                        }
                        if added > 0 {
                            let files = cfg.borrow().voice_files.clone();
                            let s = ui.global::<State>();
                            s.set_voice_files(voice_model(&files));
                            if s.get_active() {
                                set_toast(&ui, &deadline, "Se aplicará al reiniciar el micrófono", false);
                            }
                        }
                    }
                    UiEvent::RecordDone(res) => {
                        let s = ui.global::<State>();
                        s.set_recording(false);
                        match res {
                            Ok(path) => {
                                let ps = path.to_string_lossy().to_string();
                                {
                                    let mut c = cfg.borrow_mut();
                                    if !c.voice_files.contains(&ps) {
                                        c.voice_files.push(ps);
                                    }
                                    save_config(&c);
                                }
                                let files = cfg.borrow().voice_files.clone();
                                s.set_voice_files(voice_model(&files));
                                set_toast(&ui, &deadline, "Muestra grabada", false);
                            }
                            Err(msg) => {
                                set_toast(&ui, &deadline, format!("No se pudo grabar: {msg}"), true);
                            }
                        }
                    }
                    UiEvent::MonitorFailed(msg) => {
                        let s = ui.global::<State>();
                        s.set_monitor_enabled(false);
                        set_toast(
                            &ui,
                            &deadline,
                            format!("No se pudo cambiar Escucharse: {msg}"),
                            true,
                        );
                    }
                    UiEvent::Toast { text, error } => {
                        set_toast(&ui, &deadline, text, error);
                    }
                    UiEvent::TrayShow => {
                        let _ = ui.show();
                        ui.window().set_minimized(false);
                    }
                    UiEvent::TrayToggle => {
                        trigger_toggle(&ui, &cfg, &cmd_tx, &busy, &deadline);
                    }
                    UiEvent::TrayQuit => {
                        let _ = cmd_tx.send(Cmd::Quit);
                    }
                }
            }
        });
    }

    if let Some(ui_ref) = ui_weak_after.upgrade() {
        if let Err(e) = ui_ref.run() {
            eprintln!("[purrfectmic-ui] error del event loop: {e}");
        }
    }
    drop(timer);
}