//! Compuerta por huella de voz en Rust puro (stdin/stdout raw f32le 48 kHz mono).
//!
//! Usa la C API de sherpa-onnx via libloading para ERes2Net y replica la logica de
//! tools/speaker/spk_gate.py: matricula, umbral adaptativo, lookahead y suavizado.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use clap::Parser;

use openkrisp::speaker::{
    choose_threshold, dot, enroll_file, normalize, speech_ratio, EnhanceConfig, SpeakerExtractor,
    SR,
};

#[derive(Parser)]
struct Args {
    /// Modelo ONNX de huella de voz (ERes2Net)
    #[arg(long)]
    model: PathBuf,
    /// Libreria libsherpa-onnx-c-api.so
    #[arg(long = "lib")]
    lib_path: PathBuf,
    #[arg(long, default_value = "exclude")]
    mode: String,
    #[arg(long = "enroll", num_args = 1.., required = true)]
    enroll: Vec<PathBuf>,
    #[arg(long)]
    threshold: Option<f32>,
    #[arg(long = "win-s", default_value_t = 2.0)]
    win_s: f32,
    #[arg(long = "step-s", default_value_t = 0.5)]
    step_s: f32,
    #[arg(long = "lookahead-s", default_value_t = 0.4)]
    lookahead_s: f32,
    #[arg(long = "no-enhance")]
    no_enhance: bool,
    #[arg(long = "enhance-model")]
    enhance_model: Option<PathBuf>,
    #[arg(long = "ort-lib")]
    ort_lib: Option<PathBuf>,
}

fn root_dir() -> PathBuf {
    std::env::var_os("OPENKRISP_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
}

struct Emitter<W: Write> {
    out: W,
    cur_gain: f32,
    target_gain: f32,
}

impl<W: Write> Emitter<W> {
    fn emit(&mut self, chunk: &[f32]) -> Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        let n = chunk.len();
        let mut bytes = Vec::with_capacity(n * 4);
        if self.cur_gain == self.target_gain {
            let g = self.target_gain;
            for &s in chunk {
                bytes.extend_from_slice(&(s * g).to_le_bytes());
            }
        } else {
            let tau = if self.target_gain > self.cur_gain {
                0.02f32
            } else {
                0.12f32
            };
            let mut last_gain = self.cur_gain;
            for (i, &s) in chunk.iter().enumerate() {
                let tt = i as f32 / SR as f32;
                let g = self.target_gain + (self.cur_gain - self.target_gain) * (-tt / tau).exp();
                bytes.extend_from_slice(&(s * g).to_le_bytes());
                last_gain = g;
            }
            self.cur_gain = last_gain;
        }
        self.out.write_all(&bytes)?;
        self.out.flush()?;
        Ok(())
    }
}

fn main() -> Result<()> {
    let a = Args::parse();
    if a.mode != "exclude" && a.mode != "only" {
        bail!("modo invalido: {} (usa exclude u only)", a.mode);
    }
    let t0 = Instant::now();
    eprintln!("[spk-gate] cargando modelo {} (Rust)", a.model.display());
    let ext = SpeakerExtractor::new(&a.lib_path, &a.model, 1)
        .with_context(|| format!("cargar extractor {}", a.model.display()))?;

    let enhance = if a.no_enhance {
        None
    } else {
        let root = root_dir();
        let model = a
            .enhance_model
            .unwrap_or_else(|| root.join("windows/models/dpdfnet8_48khz_hr.onnx"));
        let ort_lib = a
            .ort_lib
            .unwrap_or_else(|| root.join("runtime/linux-x86_64/libonnxruntime.so.1.32.0"));
        Some(EnhanceConfig {
            model,
            ort_lib,
            threads: 2,
        })
    };

    let mut all_embs: Vec<Vec<f32>> = Vec::new();
    for path in &a.enroll {
        let embs = enroll_file(&ext, path, enhance.as_ref())?;
        eprintln!(
            "[spk-gate] matriculado {}: {} ventanas utiles",
            path.file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| path.display().to_string()),
            embs.len()
        );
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

    let (threshold, med) = choose_threshold(&all_embs, a.threshold);
    if let Some(m) = med {
        eprintln!("[spk-gate] similitud mediana de matricula {:.2}", m);
    }

    // Calentar el extractor con un segundo de silencio.
    let _ = ext.embed(&vec![0.0f32; SR]);
    eprintln!(
        "[spk-gate] modelo listo en {:.1} s (umbral {:.2}, modo {})",
        t0.elapsed().as_secs_f64(),
        threshold,
        a.mode
    );
    eprintln!("READY");
    let _ = std::io::stderr().flush();

    let win = (a.win_s * SR as f32).round() as usize;
    let step = (a.step_s * SR as f32).round() as usize;
    let look = (a.lookahead_s * SR as f32).round() as usize;
    let hist_min = (0.4f32 * SR as f32).round() as usize;
    if win == 0 || step == 0 {
        bail!("ventana o paso invalidos");
    }

    let exclude = a.mode == "exclude";
    let initial_gain = if exclude { 1.0f32 } else { 0.0f32 };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = stdin.lock();
    let mut emitter = Emitter {
        out: stdout.lock(),
        cur_gain: initial_gain,
        target_gain: initial_gain,
    };

    let mut hist: Vec<f32> = Vec::new();
    let mut pending: Vec<f32> = Vec::new();
    let mut last_state: Option<(bool, bool)> = None;
    let step_bytes = step * 4;

    loop {
        let mut data = vec![0u8; step_bytes];
        let mut filled = 0usize;
        while filled < step_bytes {
            match reader.read(&mut data[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => bail!("lectura stdin: {e}"),
            }
        }
        if filled == 0 {
            break;
        }
        let m = filled / 4;
        let x: Vec<f32> = data[..m * 4]
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        hist.extend_from_slice(&x);
        if hist.len() > win {
            let drop_n = hist.len() - win;
            hist.drain(..drop_n);
        }
        pending.extend_from_slice(&x);

        if hist.len() >= hist_min && speech_ratio(&hist, 960, -45.0) >= 0.2 {
            if let Some(e) = ext.embed(&hist) {
                let score = dot(&target, &e);
                let matched = score >= threshold;
                let want_open = if exclude { !matched } else { matched };
                let new_target = if want_open { 1.0f32 } else { 0.0f32 };
                let state = (matched, want_open);
                if last_state != Some(state) {
                    eprintln!(
                        "[spk-gate] score {:.2} -> {} ({})",
                        score,
                        if want_open { "pasa" } else { "silencio" },
                        if matched {
                            "coincide con la voz"
                        } else {
                            "voz distinta"
                        }
                    );
                    last_state = Some(state);
                }
                emitter.target_gain = new_target;
            }
        }

        while pending.len() >= look + step {
            emitter.emit(&pending[..step])?;
            pending.drain(..step);
        }
    }

    while !pending.is_empty() {
        let n = pending.len().min(step);
        emitter.emit(&pending[..n])?;
        pending.drain(..n);
    }
    Ok(())
}
