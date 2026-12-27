//! Worker stdio (raw f32le 48 kHz mono) que aplica la cadena de mejoras de voz.
use std::io::{Read, Write};

use clap::Parser;
use openkrisp::fx::{Enhancement, FxConfig};

#[derive(Parser)]
struct Args {
    #[arg(long, default_value_t = 0.0)]
    gain_db: f32,
    #[arg(long, default_value_t = 0.0)]
    body_db: f32,
    #[arg(long, default_value_t = 0.0)]
    clarity_db: f32,
    #[arg(long, default_value_t = 0.0)]
    air_db: f32,
    #[arg(long, default_value_t = 0.0)]
    compression: f32,
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    limiter: bool,
}

fn main() -> anyhow::Result<()> {
    let a = Args::parse();
    let mut fx = Enhancement::new(&FxConfig {
        gain_db: a.gain_db,
        body_db: a.body_db,
        clarity_db: a.clarity_db,
        air_db: a.air_db,
        compression: a.compression,
        limiter: a.limiter,
    });
    eprintln!("READY");
    let _ = std::io::stderr().flush();
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    let mut raw: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        let count = raw.len() / 4;
        if count == 0 {
            continue;
        }
        let mut samples: Vec<f32> = (0..count)
            .map(|i| f32::from_le_bytes([raw[4 * i], raw[4 * i + 1], raw[4 * i + 2], raw[4 * i + 3]]))
            .collect();
        fx.apply(&mut samples);
        let mut out = Vec::with_capacity(count * 4);
        for s in &samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        raw.drain(..count * 4);
        writer.write_all(&out)?;
        writer.flush()?;
    }
    if raw.len() >= 4 {
        let count = raw.len() / 4;
        let mut samples: Vec<f32> = (0..count)
            .map(|i| f32::from_le_bytes([raw[4 * i], raw[4 * i + 1], raw[4 * i + 2], raw[4 * i + 3]]))
            .collect();
        fx.apply(&mut samples);
        let mut out = Vec::with_capacity(count * 4);
        for s in &samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        writer.write_all(&out)?;
        writer.flush()?;
    }
    Ok(())
}
