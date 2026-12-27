use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use clap::Parser;

use openkrisp::dpdf::{DpdfNet, SR};

#[derive(Parser)]
struct Args {
    #[arg(long)]
    model: PathBuf,
    #[arg(long)]
    ort_lib: PathBuf,
    #[arg(long)]
    input: PathBuf,
    #[arg(long)]
    output: Option<PathBuf>,
    #[arg(long, default_value_t = 2)]
    threads: usize,
    #[arg(long)]
    compare: Option<PathBuf>,
}

fn read_wav(path: &Path) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::open(path).with_context(|| format!("abrir {}", path.display()))?;
    let spec = reader.spec();
    if spec.channels != 1 {
        bail!("se requiere WAV mono");
    }
    if spec.sample_rate != SR {
        bail!("se requiere {} Hz (tiene {})", SR, spec.sample_rate);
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
    let mut w = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        w.write_sample(s)?;
    }
    w.finalize()?;
    Ok(())
}

fn mem_kb(key: &str) -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            let num = rest.trim().trim_end_matches("kB").trim().trim_end_matches("kB");
            return num.trim().parse().ok();
        }
    }
    None
}

fn main() -> Result<()> {
    let a = Args::parse();
    let input = read_wav(&a.input)?;
    let mut model = DpdfNet::new(&a.model, &a.ort_lib, a.threads)?;
    let mut out = Vec::with_capacity(input.len());
    let t0 = Instant::now();
    model.process(&input, &mut out)?;
    model.flush(&mut out)?;
    let dt = t0.elapsed().as_secs_f64();
    let dur = input.len() as f64 / SR as f64;
    println!(
        "DPDFNet Rust: {:.2} s de audio en {:.2} s -> RTF {:.3} (x{:.1} tiempo real), {} muestras (in {}), pico {:.3}",
        dur, dt, dt / dur, dur / dt, out.len(), input.len(),
        out.iter().fold(0f32, |m, &x| m.max(x.abs()))
    );
    if let (Some(rss), Some(hwm)) = (mem_kb("VmRSS:"), mem_kb("VmHWM:")) {
        println!("RAM: RSS {:.1} MB, pico {:.1} MB", rss as f64 / 1024.0, hwm as f64 / 1024.0);
    }
    if let Some(p) = &a.output {
        let n = out.len().min(input.len());
        write_wav(p, &out[..n])?;
        eprintln!("escrito {} ({} muestras)", p.display(), n);
    }
    if let Some(refp) = &a.compare {
        let reference = read_wav(refp)?;
        let n = out.len().min(reference.len());
        let mut dot = 0f64; let mut aa = 0f64; let mut bb = 0f64; let mut err = 0f64;
        for i in 0..n {
            let x = out[i] as f64; let y = reference[i] as f64;
            dot += x * y; aa += x * x; bb += y * y; err += (x - y) * (x - y);
        }
        let corr = dot / (aa.sqrt() * bb.sqrt() + 1e-20);
        let snr = 10.0 * (bb / (err + 1e-20)).log10();
        println!("vs referencia: n={} corr={:.6} SNR={:.2} dB maxdiff={:.6}", n, corr, snr, {
            (0..n).map(|i| (out[i] - reference[i]).abs()).fold(0f32, f32::max)
        });
    }
    Ok(())
}
