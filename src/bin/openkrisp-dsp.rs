use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};

use openkrisp::denoise::{self, FRAME};
use openkrisp::enhance::{Preset, VoiceChain};

const SR: u32 = 48_000;

#[derive(Parser)]
#[command(name = "openkrisp-dsp", version, about = "Motor de audio de OpenKrisp")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Procesa un WAV 48 kHz mono y escribe otro WAV alineado en el tiempo
    Process {
        #[arg(long, value_enum, default_value_t = Model::Dfn3)]
        model: Model,
        #[arg(short, long)]
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        /// Limite de atenuacion de DFN3 en dB (None del modelo por defecto; probar 12, 18, 24)
        #[arg(long)]
        atten_lim: Option<f32>,
        /// Fuerza del post-filtro de DFN3
        #[arg(long)]
        pf_beta: Option<f32>,
        /// Cadena de voz: none (solo modelo) o podcast (denoise + aire + EQ + master)
        #[arg(long, default_value = "none")]
        preset: String,
    },
    /// Procesa audio crudo f32le 48 kHz mono desde stdin hacia stdout
    Stream {
        #[arg(long, value_enum, default_value_t = Model::Dfn3)]
        model: Model,
    },
    /// Mide velocidad de procesamiento sobre un WAV (y opcionalmente calidad con --clean)
    Bench {
        #[arg(long, value_enum, default_value_t = Model::Dfn3)]
        model: Model,
        #[arg(short, long)]
        input: PathBuf,
        /// WAV limpio de referencia, para calcular SI-SDR antes y despues
        #[arg(long)]
        clean: Option<PathBuf>,
        #[arg(long, default_value_t = 3)]
        repeats: u32,
    },
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum Model {
    Dfn3,
    Rnnoise,
    None,
}

impl Model {
    fn as_str(self) -> &'static str {
        match self {
            Model::Dfn3 => "dfn3",
            Model::Rnnoise => "rnnoise",
            Model::None => "none",
        }
    }
}

fn read_wav(path: &Path) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::open(path)
        .with_context(|| format!("no se pudo abrir {}", path.display()))?;
    let spec = reader.spec();
    if spec.channels != 1 {
        bail!(
            "se requiere WAV mono, {} tiene {} canales",
            path.display(),
            spec.channels
        );
    }
    if spec.sample_rate != SR {
        bail!(
            "se requiere 48 kHz, {} tiene {} Hz (conviertelo con ffmpeg)",
            path.display(),
            spec.sample_rate
        );
    }
    let samples = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<std::result::Result<Vec<_>, _>>()?,
        hound::SampleFormat::Int => {
            let scale = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 / scale))
                .collect::<std::result::Result<Vec<_>, _>>()?
        }
    };
    Ok(samples)
}

fn write_wav(path: &Path, samples: &[f32]) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SR,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec)
        .with_context(|| format!("no se pudo crear {}", path.display()))?;
    for &s in samples {
        writer.write_sample(s)?;
    }
    writer.finalize()?;
    Ok(())
}

/// Procesa el archivo completo por bloques de 10 ms y devuelve la salida alineada
/// con la entrada (recorta el retardo del modelo y rellena el final con ceros).
fn process_samples(denoiser: &mut dyn denoise::Denoiser, samples: &[f32]) -> Result<Vec<f32>> {
    let delay = denoiser.delay();
    let frames = samples.len().div_ceil(FRAME);
    let flush = delay.div_ceil(FRAME);
    let mut stream = Vec::with_capacity((frames + flush + 1) * FRAME);
    let mut inp = [0f32; FRAME];
    let mut out = [0f32; FRAME];
    for f in 0..frames + flush {
        inp.fill(0.0);
        if f < frames {
            let start = f * FRAME;
            let end = (start + FRAME).min(samples.len());
            inp[..end - start].copy_from_slice(&samples[start..end]);
        }
        denoiser.process(&inp, &mut out)?;
        stream.extend_from_slice(&out);
    }
    let start = delay.min(stream.len());
    let mut result = stream[start..].to_vec();
    result.resize(samples.len(), 0.0);
    Ok(result)
}

fn cmd_process(
    model: Model,
    input: &Path,
    output: &Path,
    atten_lim: Option<f32>,
    pf_beta: Option<f32>,
    preset: &str,
) -> Result<()> {
    let samples = read_wav(input)?;
    let base = denoise::make_with(model.as_str(), atten_lim, pf_beta)?;
    let mut denoiser = VoiceChain::wrap(base, Preset::parse(preset)?);
    let out = process_samples(denoiser.as_mut(), &samples)?;
    write_wav(output, &out)?;
    eprintln!(
        "{} -> {} ({:.2} s, modelo {})",
        input.display(),
        output.display(),
        samples.len() as f64 / SR as f64,
        model.as_str()
    );
    Ok(())
}

fn cmd_stream(model: Model) -> Result<()> {
    let mut denoiser = denoise::make(model.as_str())?;
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = stdin.lock();
    let mut writer = BufWriter::new(stdout.lock());
    let mut raw = vec![0u8; FRAME * 4];
    let mut inp = [0f32; FRAME];
    let mut out = [0f32; FRAME];
    let mut out_bytes = [0u8; FRAME * 4];
    loop {
        let mut filled = 0;
        while filled < raw.len() {
            match reader.read(&mut raw[filled..])? {
                0 => break,
                n => filled += n,
            }
        }
        if filled == 0 {
            break;
        }
        let n = filled / 4;
        let partial = filled < raw.len();
        inp.fill(0.0);
        for i in 0..n {
            inp[i] = f32::from_le_bytes([
                raw[4 * i],
                raw[4 * i + 1],
                raw[4 * i + 2],
                raw[4 * i + 3],
            ]);
        }
        denoiser.process(&inp, &mut out)?;
        for i in 0..FRAME {
            out_bytes[4 * i..4 * i + 4].copy_from_slice(&out[i].to_le_bytes());
        }
        let usable = if partial { n } else { FRAME };
        writer.write_all(&out_bytes[..usable * 4])?;
        writer.flush()?;
        if partial {
            break;
        }
    }
    Ok(())
}

fn rms(samples: &[f32]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>() / samples.len() as f64).sqrt()
}

/// SI-SDR en dB: mide fidelidad respecto de la voz limpia, invariante a ganancia.
fn si_sdr(reference: &[f32], estimate: &[f32]) -> f64 {
    let n = reference.len().min(estimate.len()).max(1);
    let mut dot = 0.0f64;
    let mut rr = 0.0f64;
    let mut ee = 0.0f64;
    let mut e2 = 0.0f64;
    for i in 0..n {
        let r = reference[i] as f64;
        let e = estimate[i] as f64;
        dot += r * e;
        rr += r * r;
        ee += e * e;
        e2 += e * e;
    }
    let alpha = if rr > 0.0 { dot / rr } else { 0.0 };
    let target_energy = alpha * alpha * rr;
    let noise_energy = (ee - 2.0 * alpha * dot + target_energy).max(1e-12);
    if target_energy <= 0.0 {
        return f64::NEG_INFINITY;
    }
    let _ = e2;
    10.0 * (target_energy / noise_energy).log10()
}

fn cmd_bench(model: Model, input: &Path, clean: Option<&Path>, repeats: u32) -> Result<()> {
    let samples = read_wav(input)?;
    let audio_secs = samples.len() as f64 / SR as f64;
    let clean_samples = match clean {
        Some(p) => {
            let c = read_wav(p)?;
            if c.len() != samples.len() {
                bail!(
                    "clean tiene {} muestras y el ruidoso {}; deben coincidir",
                    c.len(),
                    samples.len()
                );
            }
            Some(c)
        }
        None => None,
    };
    if let Some(c) = &clean_samples {
        println!(
            "Entrada: {:.2} dB SI-SDR, RMS {:.4} (clean RMS {:.4})",
            si_sdr(c, &samples),
            rms(&samples),
            rms(c)
        );
    }
    let mut best_ms = f64::MAX;
    let mut last_out = Vec::new();
    for r in 0..repeats.max(1) {
        let mut denoiser = denoise::make(model.as_str())?;
        let t0 = Instant::now();
        let out = process_samples(denoiser.as_mut(), &samples)?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        best_ms = best_ms.min(ms);
        if r == 0 {
            last_out = out;
        }
    }
    let per_frame = best_ms / (samples.len() as f64 / FRAME as f64);
    println!(
        "Modelo {}: {:.1} ms para {:.2} s de audio → {:.1}× tiempo real (RTF {:.4}, {:.2} ms por frame de 10 ms)",
        model.as_str(),
        best_ms,
        audio_secs,
        audio_secs * 1000.0 / best_ms,
        best_ms / (audio_secs * 1000.0),
        per_frame
    );
    println!(
        "Salida: RMS {:.4}, {}",
        rms(&last_out),
        match &clean_samples {
            Some(c) => format!("SI-SDR {:.2} dB", si_sdr(c, &last_out)),
            None => "sin referencia limpia".to_string(),
        }
    );
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Process {
            model,
            input,
            output,
            atten_lim,
            pf_beta,
            preset,
        } => cmd_process(model, &input, &output, atten_lim, pf_beta, &preset),
        Cmd::Stream { model } => cmd_stream(model),
        Cmd::Bench {
            model,
            input,
            clean,
            repeats,
        } => cmd_bench(model, &input, clean.as_deref(), repeats),
    }
}
