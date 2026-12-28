//! Prueba de humo del motor y del adaptador de audio en Windows.
//!
//! Uso:
//!   cargo run --release --example win_smoke -- loop
//!   cargo run --release --example win_smoke -- engine [micro]
//!
//! - `loop`: reproduce un tono de 440 Hz en la salida "PurrfectMic" y lo graba desde
//!   "PurrfectMic Mic" (comprueba el cable virtual renombrado, sin DSP).
//! - `engine`: lista las entradas visibles para la app, arranca el motor real
//!   (DPDFNet8) con el micro indicado (o el que elija la app) y muestra el estado,
//!   los niveles y el RMS capturado en "PurrfectMic Mic" durante unos segundos.
//!
//! En otros sistemas este ejemplo no hace nada.

#[cfg(not(windows))]
fn main() {
    eprintln!("win_smoke solo funciona en Windows");
}

#[cfg(windows)]
fn main() {
    imp::run();
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{Device, FromSample, Host, Sample, SampleFormat, SizedSample, Stream, StreamConfig};

    use openkrisp::dpdf::DpdfNet;
    use openkrisp::win_engine;

    pub fn run() {
        let mut args = std::env::args().skip(1);
        let mode = args.next().unwrap_or_else(|| "engine".to_string());
        let extra = args.next();
        let result = match mode.as_str() {
            "loop" => loop_test(),
            "engine" => engine_test(extra),
            "switch" => switch_test(),
            "monitor" => monitor_test(),
            "raw" => raw_test(),
            "gpu" => gpu_test(),
            "e2e" => e2e_test(extra),
            other => Err(format!("modo desconocido '{other}' (usa loop, engine, switch, monitor, raw, gpu o e2e <wav>)")),
        };
        if let Err(e) = result {
            eprintln!("FALLO: {e}");
            std::process::exit(1);
        }
    }

    fn find_device(host: &Host, input: bool, needles: &[&str]) -> Result<Device, String> {
        let devices: Vec<Device> = if input {
            host.input_devices()
                .map_err(|e| format!("enumerar entradas: {e}"))?
                .collect()
        } else {
            host.output_devices()
                .map_err(|e| format!("enumerar salidas: {e}"))?
                .collect()
        };
        for dev in devices {
            let name = dev.to_string().to_lowercase();
            if needles.iter().any(|n| name.contains(n)) {
                return Ok(dev);
            }
        }
        Err(format!(
            "no se encontró ningún dispositivo que contenga {needles:?} (¿instalaste VB-CABLE y ejecutaste rename-endpoints.ps1?)"
        ))
    }

    fn build_tone<T>(dev: &Device, cfg: &StreamConfig, freq: f32) -> Result<Stream, cpal::Error>
    where
        T: SizedSample + FromSample<f32>,
    {
        let channels = cfg.channels as usize;
        let step = 2.0 * std::f32::consts::PI * freq / cfg.sample_rate as f32;
        let mut phase = 0.0f32;
        dev.build_output_stream::<T, _, _>(
            cfg.clone(),
            move |data: &mut [T], _| {
                for frame in data.chunks_mut(channels) {
                    let v = 0.25 * phase.sin();
                    for s in frame.iter_mut() {
                        *s = T::from_sample(v);
                    }
                    phase += step;
                    if phase > 2.0 * std::f32::consts::PI {
                        phase -= 2.0 * std::f32::consts::PI;
                    }
                }
            },
            |e| eprintln!("[smoke] error de salida: {e}"),
            None,
        )
    }

    fn build_capture<T>(
        dev: &Device,
        cfg: &StreamConfig,
        rms_bits: Arc<AtomicU32>,
        total: Arc<AtomicU64>,
    ) -> Result<Stream, cpal::Error>
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        dev.build_input_stream::<T, _, _>(
            cfg.clone(),
            move |data: &[T], _| {
                if data.is_empty() {
                    return;
                }
                let mut acc = 0.0f32;
                for s in data {
                    let v: f32 = f32::from_sample(*s);
                    acc += v * v;
                }
                rms_bits.store((acc / data.len() as f32).to_bits(), Ordering::Relaxed);
                total.fetch_add(data.len() as u64, Ordering::Relaxed);
            },
            |e| eprintln!("[smoke] error de entrada: {e}"),
            None,
        )
    }

    fn open_tone(dev: &Device) -> Result<(Stream, StreamConfig), String> {
        let supported = dev
            .default_output_config()
            .map_err(|e| format!("config de salida: {e}"))?;
        let format = supported.sample_format();
        let cfg: StreamConfig = supported.config();
        let stream = match format {
            SampleFormat::F32 => build_tone::<f32>(dev, &cfg, 440.0),
            SampleFormat::F64 => build_tone::<f64>(dev, &cfg, 440.0),
            SampleFormat::I16 => build_tone::<i16>(dev, &cfg, 440.0),
            SampleFormat::U16 => build_tone::<u16>(dev, &cfg, 440.0),
            SampleFormat::I32 => build_tone::<i32>(dev, &cfg, 440.0),
            other => return Err(format!("formato de salida no soportado por el smoke test: {other:?}")),
        }
        .map_err(|e| format!("abrir salida: {e}"))?;
        stream.play().map_err(|e| format!("play: {e}"))?;
        Ok((stream, cfg))
    }

    fn open_capture(
        dev: &Device,
        rms_bits: Arc<AtomicU32>,
        total: Arc<AtomicU64>,
    ) -> Result<Stream, String> {
        let supported = dev
            .default_input_config()
            .map_err(|e| format!("config de entrada: {e}"))?;
        let format = supported.sample_format();
        let cfg: StreamConfig = supported.config();
        let stream = match format {
            SampleFormat::F32 => build_capture::<f32>(dev, &cfg, rms_bits, total),
            SampleFormat::F64 => build_capture::<f64>(dev, &cfg, rms_bits, total),
            SampleFormat::I16 => build_capture::<i16>(dev, &cfg, rms_bits, total),
            SampleFormat::U16 => build_capture::<u16>(dev, &cfg, rms_bits, total),
            SampleFormat::I32 => build_capture::<i32>(dev, &cfg, rms_bits, total),
            other => return Err(format!("formato de entrada no soportado por el smoke test: {other:?}")),
        }
        .map_err(|e| format!("abrir entrada: {e}"))?;
        stream.play().map_err(|e| format!("play: {e}"))?;
        Ok(stream)
    }

    fn loop_test() -> Result<(), String> {
        let host = cpal::default_host();
        let out_dev = find_device(&host, false, &["purrfectmic"])?;
        let in_dev = find_device(&host, true, &["purrfectmic mic", "purrfectmic"])?;
        println!("[loop] salida: {out_dev}");
        println!("[loop] entrada: {in_dev}");

        let rms_bits = Arc::new(AtomicU32::new(0));
        let total = Arc::new(AtomicU64::new(0));
        let capture = open_capture(&in_dev, rms_bits.clone(), total.clone())?;
        let (_tone, _cfg) = open_tone(&out_dev)?;

        let mut best = 0.0f32;
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(250));
            let rms = f32::from_bits(rms_bits.load(Ordering::Relaxed));
            if rms > best {
                best = rms;
            }
        }
        let samples = total.load(Ordering::Relaxed);
        println!(
            "[loop] muestras capturadas={samples}  RMS máximo={best:.4}  (tono de entrada RMS≈0.177)"
        );
        drop(capture);
        drop(_tone);
        if samples == 0 {
            return Err("no se capturaron muestras de 'PurrfectMic Mic'".into());
        }
        if best < 0.02 {
            return Err(format!("el audio no llegó al cable (RMS máximo {best:.4})"));
        }
        println!("[loop] OK: el bucle por los endpoints renombrados funciona");
        Ok(())
    }

    fn load_wav_mono(path: &str) -> Result<(Vec<f32>, u32), String> {
        let mut reader =
            hound::WavReader::open(path).map_err(|e| format!("abrir WAV {path}: {e}"))?;
        let spec = reader.spec();
        let channels = spec.channels.max(1) as usize;
        let raw: Vec<f32> = match spec.sample_format {
            hound::SampleFormat::Float => reader
                .samples::<f32>()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("leer WAV: {e}"))?,
            hound::SampleFormat::Int => {
                let scale = (1u64 << (spec.bits_per_sample.saturating_sub(1))) as f32;
                reader
                    .samples::<i32>()
                    .map(|r| r.map(|s| s as f32 / scale))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("leer WAV: {e}"))?
            }
        };
        let mono: Vec<f32> = raw
            .chunks(channels)
            .map(|c| c.iter().sum::<f32>() / c.len() as f32)
            .collect();
        Ok((mono, spec.sample_rate))
    }

    fn build_wav_player<T>(
        dev: &Device,
        cfg: &StreamConfig,
        mono: Vec<f32>,
        src_rate: u32,
    ) -> Result<Stream, cpal::Error>
    where
        T: SizedSample + FromSample<f32>,
    {
        let channels = cfg.channels as usize;
        let ratio = src_rate as f64 / cfg.sample_rate as f64;
        let mut pos = 0.0f64;
        dev.build_output_stream::<T, _, _>(
            cfg.clone(),
            move |data: &mut [T], _| {
                for frame in data.chunks_mut(channels) {
                    let i = pos.floor() as usize;
                    let v = if i + 1 < mono.len() {
                        let frac = (pos - i as f64) as f32;
                        mono[i] + (mono[i + 1] - mono[i]) * frac
                    } else {
                        0.0
                    };
                    for s in frame.iter_mut() {
                        *s = T::from_sample(v);
                    }
                    if i + 1 < mono.len() {
                        pos += ratio;
                    }
                }
            },
            |e| eprintln!("[smoke] error de salida WAV: {e}"),
            None,
        )
    }

    fn open_wav_player(dev: &Device, mono: Vec<f32>, src_rate: u32) -> Result<Stream, String> {
        let supported = dev
            .default_output_config()
            .map_err(|e| format!("config de salida: {e}"))?;
        let format = supported.sample_format();
        let cfg: StreamConfig = supported.config();
        let stream = match format {
            SampleFormat::F32 => build_wav_player::<f32>(dev, &cfg, mono, src_rate),
            SampleFormat::F64 => build_wav_player::<f64>(dev, &cfg, mono, src_rate),
            SampleFormat::I16 => build_wav_player::<i16>(dev, &cfg, mono, src_rate),
            SampleFormat::U16 => build_wav_player::<u16>(dev, &cfg, mono, src_rate),
            SampleFormat::I32 => build_wav_player::<i32>(dev, &cfg, mono, src_rate),
            other => return Err(format!("formato de salida no soportado: {other:?}")),
        }
        .map_err(|e| format!("abrir salida WAV: {e}"))?;
        stream.play().map_err(|e| format!("play: {e}"))?;
        Ok(stream)
    }

    /// Prueba completa sin micro real: el motor captura del propio cable virtual
    /// ("PurrfectMic Mic"), procesa con DPDFNet8 y entrega en "PurrfectMic", mientras
    /// se reproduce un WAV de voz en "PurrfectMic". Sirve para verificar de punta a punta
    /// que el motor procesa y sale por los endpoints renombrados.
    fn e2e_test(wav: Option<String>) -> Result<(), String> {
        let wav = wav.ok_or("falta la ruta del WAV: win_smoke e2e <archivo.wav>")?;
        let (mono, src_rate) = load_wav_mono(&wav)?;
        println!("[e2e] WAV {wav}: {} muestras a {src_rate} Hz", mono.len());

        let host = cpal::default_host();
        let out_dev = find_device(&host, false, &["purrfectmic"])?;
        let virt_in = find_device(&host, true, &["purrfectmic mic", "purrfectmic"])?;
        let virt_name = virt_in.to_string();
        println!("[e2e] el motor capturará de '{virt_name}' y enviará a '{out_dev}'");

        let rms_bits = Arc::new(AtomicU32::new(0));
        let total = Arc::new(AtomicU64::new(0));
        let virtual_capture = open_capture(&virt_in, rms_bits.clone(), total.clone())?;

        let req = serde_json::json!({
            "cmd": "start",
            "engine": "dpdf",
            "model": "dpdfnet8_48khz_hr",
            "preset": "podcast",
            "source": virt_name
        });
        let reply = win_engine::handle_request(req, Duration::from_secs(75))
            .map_err(|e| format!("{e:#}"))?;
        println!("[e2e] start -> {reply}");
        if reply.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err("el motor no arrancó (mira el mensaje de la respuesta)".into());
        }

        let player = open_wav_player(&out_dev, mono, src_rate)?;
        let mut best = 0.0f32;
        for i in 0..12 {
            std::thread::sleep(Duration::from_millis(700));
            let st = win_engine::handle_request(
                serde_json::json!({"cmd": "status"}),
                Duration::from_secs(5),
            )
            .map_err(|e| format!("{e:#}"))?;
            let lin = st.get("level_in").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let lout = st.get("level_out").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let rms = f32::from_bits(rms_bits.load(Ordering::Relaxed));
            if rms > best {
                best = rms;
            }
            println!(
                "[e2e] t={}  level_in={lin:.5}  level_out={lout:.5}  rms_virtual_mic={rms:.5}",
                i + 1
            );
        }
        drop(player);
        let _ = win_engine::handle_request(
            serde_json::json!({"cmd": "stop"}),
            Duration::from_secs(10),
        );
        let _ = win_engine::handle_request(
            serde_json::json!({"cmd": "quit"}),
            Duration::from_secs(10),
        );
        drop(virtual_capture);
        println!(
            "[e2e] muestras en 'PurrfectMic Mic'={}  RMS máximo={best:.5}",
            total.load(Ordering::Relaxed)
        );
        if best < 0.005 {
            return Err("no se detectó audio procesado en el micro virtual".into());
        }
        println!("[e2e] OK: el motor procesa y entrega audio en los endpoints renombrados");
        Ok(())
    }

    /// "Escucharse" funciona con y sin el motor encendido: con el motor activo se oye la
    /// voz procesada y con el motor apagado se oye el micro crudo. Al apagar el motor el
    /// monitoreo sigue activo (pasa al micro crudo).
    fn monitor_test() -> Result<(), String> {
        let call = |req: serde_json::Value, secs: u64| -> Result<serde_json::Value, String> {
            win_engine::handle_request(req, Duration::from_secs(secs))
                .map_err(|e| format!("{e:#}"))
        };
        let flag = |v: &serde_json::Value, key: &str| -> bool {
            v.get(key).and_then(|x| x.as_bool()).unwrap_or(false)
        };

        // 1) Con el motor apagado, activar y apagar Escucharse (micro crudo -> salida real).
        let idle = call(
            serde_json::json!({"cmd": "set_monitor", "enabled": true}),
            10,
        )?;
        println!("[monitor] encender con motor apagado -> {idle}");
        if !flag(&idle, "ok") || !flag(&idle, "monitor") {
            return Err("Escucharse debe activarse tambien con el motor apagado".into());
        }
        let idle_off = call(
            serde_json::json!({"cmd": "set_monitor", "enabled": false}),
            10,
        )?;
        println!("[monitor] apagar con motor apagado -> ok={:?} monitor={:?}", idle_off.get("ok"), idle_off.get("monitor"));
        if !flag(&idle_off, "ok") || flag(&idle_off, "monitor") {
            return Err("Escucharse no se apago con el motor apagado".into());
        }

        // 2) Con el motor encendido (entrada virtual, como en e2e), se activa y se apaga en vivo.
        let host = cpal::default_host();
        let virt_in = find_device(&host, true, &["purrfectmic mic", "purrfectmic"])?;
        let virt_name = virt_in.to_string();
        let start = call(
            serde_json::json!({
                "cmd": "start",
                "engine": "dpdf",
                "model": "dpdfnet8_48khz_hr",
                "preset": "podcast",
                "source": virt_name
            }),
            75,
        )?;
        println!(
            "[monitor] start -> ok={:?} mensaje={:?}",
            start.get("ok"),
            start.get("message")
        );
        if !flag(&start, "ok") {
            return Err("no arranco el motor para probar Escucharse".into());
        }

        let on = call(
            serde_json::json!({"cmd": "set_monitor", "enabled": true}),
            10,
        )?;
        println!("[monitor] encender con motor activo -> {on}");
        if !flag(&on, "ok") || !flag(&on, "monitor") {
            return Err("Escucharse no se activo con el motor encendido".into());
        }
        let off = call(
            serde_json::json!({"cmd": "set_monitor", "enabled": false}),
            10,
        )?;
        println!("[monitor] apagar en vivo -> ok={:?} monitor={:?}", off.get("ok"), off.get("monitor"));
        if !flag(&off, "ok") || flag(&off, "monitor") {
            return Err("Escucharse no se apago en vivo".into());
        }

        // 3) Activar Escucharse y apagar el motor: sigue activo (ahora micro crudo).
        let _ = call(
            serde_json::json!({"cmd": "set_monitor", "enabled": true}),
            10,
        )?;
        let stop = call(serde_json::json!({"cmd": "stop"}), 10)?;
        println!("[monitor] stop con Escucharse activo -> {stop}");
        if flag(&stop, "active") || !flag(&stop, "monitor") {
            return Err("al apagar el motor Escucharse debe seguir activo con el micro crudo".into());
        }
        let after_off = call(
            serde_json::json!({"cmd": "set_monitor", "enabled": false}),
            10,
        )?;
        if !flag(&after_off, "ok") || flag(&after_off, "monitor") {
            return Err("no se pudo apagar Escucharse tras apagar el motor".into());
        }
        let after_on = call(
            serde_json::json!({"cmd": "set_monitor", "enabled": true}),
            10,
        )?;
        println!("[monitor] reactivar con motor apagado -> ok={:?} monitor={:?}", after_on.get("ok"), after_on.get("monitor"));
        if !flag(&after_on, "ok") || !flag(&after_on, "monitor") {
            return Err("Escucharse no se pudo reactivar con el motor apagado".into());
        }

        let _ = call(serde_json::json!({"cmd": "quit"}), 10);
        println!("[monitor] OK: Escucharse funciona con y sin el motor encendido");
        Ok(())
    }

    /// Con el motor apagado, el adaptador virtual debe seguir recibiendo el microfono crudo.
    fn raw_test() -> Result<(), String> {
        let call = |req: serde_json::Value, secs: u64| -> Result<serde_json::Value, String> {
            win_engine::handle_request(req, Duration::from_secs(secs))
                .map_err(|e| format!("{e:#}"))
        };
        let flag = |v: &serde_json::Value, key: &str| -> bool {
            v.get(key).and_then(|x| x.as_bool()).unwrap_or(false)
        };
        let host = cpal::default_host();
        let virt_in = find_device(&host, true, &["purrfectmic mic", "purrfectmic"])?;
        let virt_name = virt_in.to_string();

        // 1) Motor apagado + set_source: paso directo activo, motor inactivo.
        let on = call(
            serde_json::json!({"cmd": "set_source", "source": virt_name}),
            10,
        )?;
        println!("[raw] set_source con motor apagado -> {on}");
        if !flag(&on, "ok") || flag(&on, "active") || !flag(&on, "passthrough") {
            return Err("el paso directo no arranco con el motor apagado".into());
        }

        // 2) Arrancar el motor: manda el audio procesado y corta el paso directo.
        let start = call(
            serde_json::json!({
                "cmd": "start",
                "engine": "dpdf",
                "model": "dpdfnet8_48khz_hr",
                "preset": "podcast",
                "source": virt_name
            }),
            75,
        )?;
        println!("[raw] start -> ok={:?} active={:?} passthrough={:?}", start.get("ok"), start.get("active"), start.get("passthrough"));
        if !flag(&start, "ok") || !flag(&start, "active") || flag(&start, "passthrough") {
            return Err("el motor no tomo el control del adaptador".into());
        }

        // 3) Apagar el motor: el adaptador vuelve al micro crudo.
        let stop = call(serde_json::json!({"cmd": "stop"}), 10)?;
        println!("[raw] stop -> {stop}");
        if flag(&stop, "active") || !flag(&stop, "passthrough") {
            return Err("al apagar el motor no se reanudo el paso directo".into());
        }

        // 4) Si hay un micro real, cambiar a Predeterminado tambien debe funcionar en caliente.
        if !win_engine::list_input_devices().is_empty() {
            let def = call(
                serde_json::json!({"cmd": "set_source", "source": null}),
                10,
            )?;
            println!("[raw] set_source (predeterminado) -> ok={:?} passthrough={:?}", def.get("ok"), def.get("passthrough"));
            if !flag(&def, "ok") || !flag(&def, "passthrough") {
                return Err("no se pudo pasar el micro predeterminado".into());
            }
        }

        let q = call(serde_json::json!({"cmd": "quit"}), 10)?;
        println!("[raw] quit -> passthrough={:?}", q.get("passthrough"));
        if flag(&q, "passthrough") {
            return Err("quit dejo el paso directo activo".into());
        }
        println!("[raw] OK: el adaptador sigue pasando el micro crudo con el motor apagado");
        Ok(())
    }

    /// Modo GPU (DirectML): misma salida que DPDFNet8 en CPU y arranque del motor "gpu".
    fn gpu_test() -> Result<(), String> {
        let root = std::env::var_os("OPENKRISP_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let find = |rels: &[&str]| -> Option<PathBuf> {
            rels.iter().map(|r| root.join(r)).find(|p| p.is_file())
        };
        let model = find(&[
            "winbuild/purrfectmic/models/dpdfnet8_48khz_hr.onnx",
            "models/dpdfnet8_48khz_hr.onnx",
            "windows/models/dpdfnet8_48khz_hr.onnx",
        ])
        .ok_or("no se encontró dpdfnet8_48khz_hr.onnx (define OPENKRISP_ROOT)")?;
        let dll = find(&["runtime/win-x86_64/onnxruntime.dll", "onnxruntime.dll"])
            .ok_or("no se encontró onnxruntime.dll (define OPENKRISP_ROOT)")?;
        println!("[gpu] modelo={}  ort={}", model.display(), dll.display());

        // Señal sintética de 2 s (tonos + ruido) para comparar CPU y GPU.
        let mut signal = Vec::with_capacity(96_000);
        let mut seed = 0x1234_5678u32;
        for i in 0..96_000usize {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((seed >> 8) as f32 / 16_777_216.0 - 0.5) * 0.15;
            let t = i as f32 / 48_000.0;
            let v = 0.25 * (2.0 * std::f32::consts::PI * 180.0 * t).sin()
                + 0.12 * (2.0 * std::f32::consts::PI * 720.0 * t).sin()
                + noise;
            signal.push(v * (0.6 + 0.4 * (2.0 * std::f32::consts::PI * 3.0 * t).sin()));
        }

        let t0 = Instant::now();
        let mut cpu = DpdfNet::new(&model, &dll, 2).map_err(|e| format!("CPU: {e:#}"))?;
        let load_cpu = t0.elapsed();
        let mut out_cpu = Vec::new();
        let t1 = Instant::now();
        cpu.process(&signal, &mut out_cpu).map_err(|e| format!("CPU process: {e:#}"))?;
        let run_cpu = t1.elapsed();

        let t2 = Instant::now();
        let mut gpu = DpdfNet::new_gpu(&model, &dll, 2).map_err(|e| format!("GPU: {e:#}"))?;
        let load_gpu = t2.elapsed();
        let mut out_gpu = Vec::new();
        let t3 = Instant::now();
        gpu.process(&signal, &mut out_gpu).map_err(|e| format!("GPU process: {e:#}"))?;
        let run_gpu = t3.elapsed();

        // Segunda pasada (sin carga de sesion ni compilacion inicial) para ver velocidad real.
        let mut warm_cpu = Vec::new();
        let t4 = Instant::now();
        cpu.process(&signal, &mut warm_cpu).map_err(|e| format!("CPU process 2: {e:#}"))?;
        let run_cpu2 = t4.elapsed();
        let mut warm_gpu = Vec::new();
        let t5 = Instant::now();
        gpu.process(&signal, &mut warm_gpu).map_err(|e| format!("GPU process 2: {e:#}"))?;
        let run_gpu2 = t5.elapsed();
        println!("[gpu] segunda pasada: CPU {:?} | GPU {:?}", run_cpu2, run_gpu2);

        if out_cpu.len() != out_gpu.len() {
            return Err(format!(
                "tamaños distintos: cpu={} gpu={}",
                out_cpu.len(),
                out_gpu.len()
            ));
        }
        let sig_rms = (out_cpu.iter().map(|x| x * x).sum::<f32>() / out_cpu.len().max(1) as f32).sqrt();
        let diff_rms = (out_cpu
            .iter()
            .zip(&out_gpu)
            .map(|(a, b)| (a - b) * (a - b))
            .sum::<f32>()
            / out_cpu.len().max(1) as f32)
            .sqrt();
        let max_diff = out_cpu
            .iter()
            .zip(&out_gpu)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        println!(
            "[gpu] CPU: carga {:?}, proceso {:?} | GPU: carga {:?}, proceso {:?}",
            load_cpu, run_cpu, load_gpu, run_gpu
        );
        println!(
            "[gpu] salida cpu={} muestras rms={sig_rms:.5}  diferencia rms={diff_rms:.6} max={max_diff:.6}",
            out_cpu.len()
        );
        if sig_rms > 1e-4 && diff_rms / sig_rms > 0.05 {
            return Err(format!(
                "la salida GPU difiere demasiado de la CPU (rms diff {diff_rms:.5} vs señal {sig_rms:.5})"
            ));
        }

        // Arranque real del motor con engine "gpu" y entrada virtual (como en e2e).
        let host = cpal::default_host();
        let virt_in = find_device(&host, true, &["purrfectmic mic", "purrfectmic"])?;
        let virt_name = virt_in.to_string();
        let start = win_engine::handle_request(
            serde_json::json!({
                "cmd": "start",
                "engine": "gpu",
                "model": "dpdfnet8_48khz_hr",
                "preset": "podcast",
                "source": virt_name
            }),
            Duration::from_secs(75),
        )
        .map_err(|e| format!("{e:#}"))?;
        println!("[gpu] start motor gpu -> ok={:?} engine={:?} mensaje={:?}", start.get("ok"), start.get("engine"), start.get("message"));
        if start.get("ok").and_then(|v| v.as_bool()) != Some(true)
            || start.get("engine").and_then(|v| v.as_str()) != Some("gpu")
        {
            return Err("el motor no arrancó en modo GPU".into());
        }
        std::thread::sleep(Duration::from_millis(500));
        let _ = win_engine::handle_request(serde_json::json!({"cmd": "stop"}), Duration::from_secs(10));
        let _ = win_engine::handle_request(serde_json::json!({"cmd": "quit"}), Duration::from_secs(10));
        println!("[gpu] OK: DirectML ejecuta DPDFNet8 en GPU y el motor 'gpu' arranca");
        Ok(())
    }

    /// Cambio de motor en caliente: inicia DPDFNet8, cambia a DFN3 con el pipeline ya activo
    /// y vuelve a DPDFNet8 sin pasar por apagar. Es lo que hace la UI al pulsar el otro motor.
    fn switch_test() -> Result<(), String> {
        let start_req = |engine: &str| {
            serde_json::json!({
                "cmd": "start",
                "engine": engine,
                "model": if engine == "dsp" { "dfn3" } else { "dpdfnet8_48khz_hr" },
                "preset": "podcast"
            })
        };
        let check = |label: &str, expected_engine: &str| -> Result<(), String> {
            let st = win_engine::handle_request(
                serde_json::json!({"cmd": "status"}),
                Duration::from_secs(5),
            )
            .map_err(|e| format!("{e:#}"))?;
            let active = st.get("active").and_then(|v| v.as_bool()).unwrap_or(false);
            let engine = st.get("engine").and_then(|v| v.as_str()).unwrap_or("");
            println!("[switch] {label}: active={active} engine={engine}");
            if !active || engine != expected_engine {
                return Err(format!("estado inesperado tras {label}: {st}"));
            }
            Ok(())
        };

        let reply = win_engine::handle_request(start_req("dpdf"), Duration::from_secs(75))
            .map_err(|e| format!("{e:#}"))?;
        println!("[switch] start dpdf -> ok={:?}", reply.get("ok"));
        check("inicio dpdf", "dpdf")?;

        let reply = win_engine::handle_request(start_req("dsp"), Duration::from_secs(75))
            .map_err(|e| format!("{e:#}"))?;
        println!("[switch] start dsp (en caliente) -> ok={:?} mensaje={:?}", reply.get("ok"), reply.get("message"));
        if reply.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err("no se pudo cambiar a DFN3 en caliente".into());
        }
        std::thread::sleep(Duration::from_millis(700));
        check("tras cambiar a dsp", "dsp")?;

        let reply = win_engine::handle_request(start_req("dpdf"), Duration::from_secs(75))
            .map_err(|e| format!("{e:#}"))?;
        println!("[switch] start dpdf (en caliente) -> ok={:?} mensaje={:?}", reply.get("ok"), reply.get("message"));
        if reply.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err("no se pudo volver a DPDFNet8 en caliente".into());
        }
        std::thread::sleep(Duration::from_millis(700));
        check("tras volver a dpdf", "dpdf")?;

        let _ = win_engine::handle_request(
            serde_json::json!({"cmd": "stop"}),
            Duration::from_secs(10),
        );
        let _ = win_engine::handle_request(
            serde_json::json!({"cmd": "quit"}),
            Duration::from_secs(10),
        );
        println!("[switch] OK: cambio de motor en caliente sin apagar");
        Ok(())
    }

    fn engine_test(source: Option<String>) -> Result<(), String> {
        let host = cpal::default_host();
        let inputs = win_engine::list_input_devices();
        println!("[engine] entradas visibles para la app ({}):", inputs.len());
        for (id, label) in &inputs {
            println!("  - {label}  [{id}]");
        }

        // Captura simultánea en el micro virtual para comprobar que sale audio del motor.
        let rms_bits = Arc::new(AtomicU32::new(0));
        let total = Arc::new(AtomicU64::new(0));
        let virtual_capture = match find_device(&host, true, &["purrfectmic mic", "purrfectmic"])
            .and_then(|dev| open_capture(&dev, rms_bits.clone(), total.clone()))
        {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("[engine] aviso: no se pudo abrir 'PurrfectMic Mic' para medir: {e}");
                None
            }
        };

        let mut req = serde_json::json!({
            "cmd": "start",
            "engine": "dpdf",
            "model": "dpdfnet8_48khz_hr",
            "preset": "podcast"
        });
        if let Some(src) = source.filter(|s| !s.trim().is_empty()) {
            req["source"] = serde_json::json!(src);
        }
        let reply = win_engine::handle_request(req, Duration::from_secs(75))
            .map_err(|e| format!("{e:#}"))?;
        println!("[engine] start -> {reply}");
        if reply.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err("el motor no arrancó (mira el mensaje de la respuesta)".into());
        }

        let mut best = 0.0f32;
        for i in 0..10 {
            std::thread::sleep(Duration::from_millis(700));
            let st = win_engine::handle_request(
                serde_json::json!({"cmd": "status"}),
                Duration::from_secs(5),
            )
            .map_err(|e| format!("{e:#}"))?;
            let lin = st.get("level_in").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let lout = st.get("level_out").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let rms = f32::from_bits(rms_bits.load(Ordering::Relaxed));
            if rms > best {
                best = rms;
            }
            println!("[engine] t={}  level_in={lin:.5}  level_out={lout:.5}  rms_virtual_mic={rms:.5}", i + 1);
        }

        let st = win_engine::handle_request(
            serde_json::json!({"cmd": "stop"}),
            Duration::from_secs(10),
        )
        .map_err(|e| format!("{e:#}"))?;
        println!("[engine] stop -> {st}");
        let q = win_engine::handle_request(
            serde_json::json!({"cmd": "quit"}),
            Duration::from_secs(10),
        )
        .map_err(|e| format!("{e:#}"))?;
        println!("[engine] quit -> {q}");
        drop(virtual_capture);

        println!(
            "[engine] OK: motor arrancado y parado; muestras en 'PurrfectMic Mic'={} RMS máximo={best:.5}",
            total.load(Ordering::Relaxed)
        );
        Ok(())
    }
}
