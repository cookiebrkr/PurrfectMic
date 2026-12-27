use anyhow::{anyhow, Result};
use deep_filter_rt::tract::DfTract;
use ndarray::{Array2, ArrayView1};
use nnnoiseless::DenoiseState;

/// Tamano de frame: 10 ms a 48 kHz.
pub const FRAME: usize = 480;

pub trait Denoiser: Send {
    fn process(&mut self, input: &[f32; FRAME], output: &mut [f32; FRAME]) -> Result<()>;
    /// Retardo de la salida respecto de la entrada, en muestras.
    fn delay(&self) -> usize {
        0
    }
}

pub struct PassThrough;

impl Denoiser for PassThrough {
    fn process(&mut self, input: &[f32; FRAME], output: &mut [f32; FRAME]) -> Result<()> {
        output.copy_from_slice(input);
        Ok(())
    }
}

pub struct Rnnoise {
    state: Box<DenoiseState<'static>>,
}

impl Rnnoise {
    pub fn new() -> Self {
        Self {
            state: DenoiseState::new(),
        }
    }
}

impl Denoiser for Rnnoise {
    fn process(&mut self, input: &[f32; FRAME], output: &mut [f32; FRAME]) -> Result<()> {
        // nnnoiseless trabaja con muestras en escala i16.
        let mut scaled = [0.0f32; FRAME];
        for i in 0..FRAME {
            scaled[i] = (input[i] * 32768.0).clamp(-32768.0, 32767.0);
        }
        self.state.process_frame(output, &scaled);
        for sample in output.iter_mut() {
            *sample /= 32768.0;
        }
        Ok(())
    }

    /// RNNoise entrega el audio con un frame (480 muestras) de retardo.
    fn delay(&self) -> usize {
        FRAME
    }
}

pub struct DeepFilterNet3 {
    df: DfTract,
    noisy: Array2<f32>,
    enh: Array2<f32>,
    delay: usize,
}

impl DeepFilterNet3 {
    pub fn new() -> Result<Self> {
        Self::with_params(None, None)
    }

    /// atten_lim: limite de atenuacion en dB (None = sin limite, 100+ = sin limite).
    /// pf_beta: fuerza del post-filtro (None = por defecto del modelo).
    pub fn with_params(atten_lim: Option<f32>, pf_beta: Option<f32>) -> Result<Self> {
        let mut df = DfTract::default();
        if let Some(db) = atten_lim {
            df.set_atten_lim(db);
        }
        if let Some(beta) = pf_beta {
            df.set_pf_beta(beta);
        }
        let delay = df.delay();
        Ok(Self {
            df,
            noisy: Array2::zeros((1, FRAME)),
            enh: Array2::zeros((1, FRAME)),
            delay,
        })
    }
}

impl Denoiser for DeepFilterNet3 {
    fn process(&mut self, input: &[f32; FRAME], output: &mut [f32; FRAME]) -> Result<()> {
        self.noisy
            .row_mut(0)
            .assign(&ArrayView1::from(input));
        self.df
            .process(self.noisy.view(), self.enh.view_mut())
            .map_err(|e| anyhow!("DeepFilterNet3: {e}"))?;
        output.copy_from_slice(self.enh.row(0).as_slice().expect("fila contigua"));
        Ok(())
    }

    fn delay(&self) -> usize {
        self.delay
    }
}

pub fn make(name: &str) -> Result<Box<dyn Denoiser>> {
    make_with(name, None, None)
}

pub fn make_with(
    name: &str,
    atten_lim: Option<f32>,
    pf_beta: Option<f32>,
) -> Result<Box<dyn Denoiser>> {
    match name {
        "none" => Ok(Box::new(PassThrough)),
        "rnnoise" => Ok(Box::new(Rnnoise::new())),
        "dfn3" => Ok(Box::new(DeepFilterNet3::with_params(atten_lim, pf_beta)?)),
        other => Err(anyhow!(
            "modelo desconocido: {other} (usa dfn3, rnnoise o none)"
        )),
    }
}
