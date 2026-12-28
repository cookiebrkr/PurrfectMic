//! Worker de audio DPDFNet 48 kHz HR en Rust puro (stdin/stdout, f32le mono).
//! Mismo protocolo que tools/dpdfnet/dpdf_worker.py: logs y READY por stderr.

use std::io::{Read, Write};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::Parser;
use openkrisp::dpdf::DpdfNet;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    model: PathBuf,
    #[arg(long)]
    ort_lib: PathBuf,
    #[arg(long, default_value_t = 2)]
    threads: usize,
    /// Usar GPU (DirectML en Windows, OpenVINO en Linux)
    #[arg(long)]
    gpu: bool,
}

fn main() -> Result<()> {
    let a = Args::parse();
    eprintln!(
        "[dpdf-rust] cargando {} (threads={})",
        a.model.display(),
        a.threads
    );
    let mut model = if a.gpu {
        DpdfNet::new_gpu(&a.model, &a.ort_lib, a.threads)
    } else {
        DpdfNet::new(&a.model, &a.ort_lib, a.threads)
    }
    .with_context(|| format!("no se pudo cargar {} (gpu={})", a.model.display(), a.gpu))?;
    eprintln!("READY");
    let _ = std::io::stderr().flush();

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    let mut raw = Vec::<u8>::with_capacity(16384);
    let mut buf = [0u8; 8192];

    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => bail!("lectura stdin: {e}"),
        };
        raw.extend_from_slice(&buf[..n]);
        let count = raw.len() / 4;
        if count == 0 {
            continue;
        }
        let used = count * 4;
        let samples: Vec<f32> = raw[..used]
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        raw.drain(..used);
        let mut out = Vec::with_capacity(samples.len());
        model.process(&samples, &mut out)?;
        if !out.is_empty() {
            let mut bytes = Vec::with_capacity(out.len() * 4);
            for s in out {
                bytes.extend_from_slice(&s.to_le_bytes());
            }
            writer.write_all(&bytes)?;
            writer.flush()?;
        }
    }

    // Al cerrar stdin, vaciar lo que quede en la ventana (sin bloquear si el pipe ya cerró).
    let mut tail = Vec::new();
    let _ = model.flush(&mut tail);
    if !tail.is_empty() {
        let mut bytes = Vec::with_capacity(tail.len() * 4);
        for s in tail {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let _ = writer.write_all(&bytes);
        let _ = writer.flush();
    }
    Ok(())
}
