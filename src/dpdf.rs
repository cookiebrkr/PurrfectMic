//! DPDFNet 48 kHz high-resolution: streaming causal en Rust con ONNX Runtime (`ort`).
//!
//! Replica el pipeline de `dpdfnet.StreamEnhancer`: ventana Vorbis de 960 muestras, hop 480,
//! estado recurrente y solapamiento al 50 %.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, bail, Context, Result};
use ort::environment::Environment;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use realfft::num_complex::Complex32;

pub const SR: u32 = 48_000;
pub const WIN: usize = 960;
pub const HOP: usize = 480;
pub const FREQ: usize = WIN / 2 + 1;

fn global_env(ort_lib: &Path) -> Result<&'static Environment> {
    static ENV: OnceLock<Environment> = OnceLock::new();
    if let Some(e) = ENV.get() {
        return Ok(e);
    }
    let env = ort::init_from(ort_lib)
        .map_err(|e| anyhow!("no se pudo cargar ONNX Runtime ({}): {e}", ort_lib.display()))?
        .build()
        .map_err(|e| anyhow!("no se pudo crear el entorno ONNX Runtime: {e}"))?;
    let _ = ENV.set(env);
    ENV.get().ok_or_else(|| anyhow!("entorno ONNX Runtime no inicializado"))
}

fn vorbis_window(n: usize) -> Vec<f32> {
    let half = n as f32 / 2.0;
    (0..n)
        .map(|i| {
            let s = (0.5 * std::f32::consts::PI * (i as f32 + 0.5) / half).sin();
            (0.5 * std::f32::consts::PI * s * s).sin()
        })
        .collect()
}

fn parse_floats(text: &str) -> Result<Vec<f32>> {
    text.split(',')
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().parse::<f32>().map_err(|e| anyhow!("float invalido '{s}': {e}")))
        .collect()
}

pub struct DpdfNet {
    session: Session,
    state: Vec<f32>,
    in_buf: Vec<f32>,
    out_buf: Vec<f32>,
    window: Vec<f32>,
    r2c: Arc<dyn RealToComplex<f32>>,
    c2r: Arc<dyn ComplexToReal<f32>>,
    fft_in: Vec<f32>,
    fft_spec: Vec<Complex32>,
    ifft_spec: Vec<Complex32>,
    ifft_out: Vec<f32>,
    spec_data: Vec<f32>,
    state_len: usize,
}

impl DpdfNet {
    pub fn new(model_path: &Path, ort_lib: &Path, threads: usize) -> Result<Self> {
        Self::new_with_gpu(model_path, ort_lib, threads, false)
    }

    /// Igual que `new`, pero ejecutando el modelo en la GPU con DirectML (solo Windows).
    pub fn new_gpu(model_path: &Path, ort_lib: &Path, threads: usize) -> Result<Self> {
        Self::new_with_gpu(model_path, ort_lib, threads, true)
    }

    pub fn new_with_gpu(
        model_path: &Path,
        ort_lib: &Path,
        threads: usize,
        gpu: bool,
    ) -> Result<Self> {
        let env = global_env(ort_lib)?;
        let mut builder = Session::builder(env)
            .map_err(|e| anyhow!("Session::builder: {e}"))?
            .with_intra_threads(threads.max(1))
            .map_err(|e| anyhow!("intra_threads: {e}"))?
            .with_inter_threads(1)
            .map_err(|e| anyhow!("inter_op_threads: {e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| anyhow!("optimization_level: {e}"))?;
        if gpu {
            #[cfg(windows)]
            {
                let ep = ort::ep::DirectML::default()
                    .with_device_id(0)
                    .build()
                    .error_on_failure();
                builder = builder
                    .with_execution_providers([ep])
                    .map_err(|e| anyhow!("no se pudo activar DirectML (GPU): {e}"))?;
            }
            #[cfg(not(windows))]
            {
                // Linux: OpenVINO GPU (Intel iGPU/dGPU) via ONNX Runtime OpenVINO EP.
                let ep = ort::ep::OpenVINO::default()
                    .with_device_type("GPU")
                    .build()
                    .error_on_failure();
                builder = builder
                    .with_execution_providers([ep])
                    .map_err(|e| anyhow!("no se pudo activar OpenVINO (GPU): {e}"))?;
            }
        }
        let session = builder
            .commit_from_file(model_path)
            .map_err(|e| anyhow!("no se pudo cargar el modelo {}: {e}", model_path.display()))?;

        let state = {
            let md = session.metadata().context("metadata")?;
            let get = |k: &str| md.custom(k).ok_or_else(|| anyhow!("falta metadata '{k}'"));
            let state_size: usize = get("state_size")?.parse()?;
            let erb_size: usize = get("erb_norm_state_size")?.parse()?;
            let spec_size: usize = get("spec_norm_state_size")?.parse()?;
            let erb_init = parse_floats(&get("erb_norm_init")?)?;
            let spec_init = parse_floats(&get("spec_norm_init")?)?;
            if erb_init.len() < erb_size || spec_init.len() < spec_size {
                bail!(
                    "tamanos de init invalidos: erb {}<{}, spec {}<{}",
                    erb_init.len(), erb_size, spec_init.len(), spec_size
                );
            }
            if erb_size + spec_size > state_size {
                bail!("state_size inconsistente ({state_size})");
            }
            let mut st = vec![0f32; state_size];
            st[..erb_size].copy_from_slice(&erb_init[..erb_size]);
            st[erb_size..erb_size + spec_size].copy_from_slice(&spec_init[..spec_size]);
            st
        };
        let state_len = state.len();

        let mut planner = RealFftPlanner::<f32>::new();
        let r2c = planner.plan_fft_forward(WIN);
        let c2r = planner.plan_fft_inverse(WIN);

        Ok(Self {
            session,
            state,
            in_buf: Vec::with_capacity(WIN + HOP),
            out_buf: vec![0f32; WIN],
            window: vorbis_window(WIN),
            r2c,
            c2r,
            fft_in: vec![0f32; WIN],
            fft_spec: vec![Complex32::new(0.0, 0.0); FREQ],
            ifft_spec: vec![Complex32::new(0.0, 0.0); FREQ],
            ifft_out: vec![0f32; WIN],
            spec_data: vec![0f32; FREQ * 2],
            state_len,
        })
    }

    /// Procesa muestras de entrada (cualquier tamano) y agrega la salida ya procesada.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<()> {
        self.in_buf.extend_from_slice(input);
        self.run_ready(out)
    }

    fn run_ready(&mut self, out: &mut Vec<f32>) -> Result<()> {
        while self.in_buf.len() >= WIN {
            // 1) ventana + FFT
            for i in 0..WIN {
                self.fft_in[i] = self.in_buf[i] * self.window[i];
            }
            self.r2c
                .process(&mut self.fft_in, &mut self.fft_spec)
                .map_err(|e| anyhow!("rfft: {e}"))?;
            for i in 0..FREQ {
                self.spec_data[2 * i] = self.fft_spec[i].re;
                self.spec_data[2 * i + 1] = self.fft_spec[i].im;
            }

            // 2) inferencia ONNX Runtime
            let spec_tensor = Tensor::from_array((
                [1i64, 1, FREQ as i64, 2],
                self.spec_data.clone().into_boxed_slice(),
            ))
            .map_err(|e| anyhow!("tensor spec: {e}"))?;
            let state_tensor = Tensor::from_array((
                [self.state_len as i64],
                self.state.clone().into_boxed_slice(),
            ))
            .map_err(|e| anyhow!("tensor state: {e}"))?;
            let outputs = self
                .session
                .run(ort::inputs!["spec" => spec_tensor, "state_in" => state_tensor])
                .map_err(|e| anyhow!("session.run: {e}"))?;
            let (_, spec_e) = outputs["spec_e"]
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow!("spec_e: {e}"))?;
            if spec_e.len() != FREQ * 2 {
                bail!("spec_e con {} valores (esperado {})", spec_e.len(), FREQ * 2);
            }
            for i in 0..FREQ {
                self.ifft_spec[i] = Complex32::new(spec_e[2 * i], spec_e[2 * i + 1]);
            }
            // numpy irfft ignora la parte imaginaria de DC y Nyquist; realfft exige 0.
            self.ifft_spec[0].im = 0.0;
            self.ifft_spec[FREQ - 1].im = 0.0;
            let (_, st_out) = outputs["state_out"]
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow!("state_out: {e}"))?;
            if st_out.len() != self.state_len {
                bail!("state_out con {} valores (esperado {})", st_out.len(), self.state_len);
            }
            self.state.copy_from_slice(st_out);
            drop(outputs);

            // 3) IFFT + ventana + overlap-add (realfft inverso sin normalizar: / WIN)
            self.c2r
                .process(&mut self.ifft_spec, &mut self.ifft_out)
                .map_err(|e| anyhow!("irfft: {e}"))?;
            let inv_n = 1.0 / WIN as f32;
            for i in 0..WIN {
                self.out_buf[i] += self.ifft_out[i] * inv_n * self.window[i];
            }
            out.extend_from_slice(&self.out_buf[..HOP]);
            self.out_buf.copy_within(HOP..WIN, 0);
            for v in &mut self.out_buf[WIN - HOP..] {
                *v = 0.0;
            }

            // avanzar hop
            self.in_buf.drain(..HOP);
        }
        Ok(())
    }

    /// Vaciar el resto como el `flush()` de Python (rellena con ceros hasta la ventana).
    pub fn flush(&mut self, out: &mut Vec<f32>) -> Result<()> {
        if self.in_buf.is_empty() {
            return Ok(());
        }
        let remainder = self.in_buf.len();
        let pad = WIN.saturating_sub(remainder);
        let mut tmp = Vec::with_capacity(pad);
        tmp.resize(pad, 0.0f32);
        let mut flushed = Vec::new();
        self.process(&tmp, &mut flushed)?;
        let take = flushed.len().min(HOP);
        out.extend_from_slice(&flushed[..take]);
        Ok(())
    }
}
