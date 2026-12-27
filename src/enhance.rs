use anyhow::{anyhow, Result};

use crate::denoise::{Denoiser, FRAME};

const SR: f32 = 48_000.0;
const AIR_GAIN_DB: f32 = 5.0;
const GATE_THRESHOLD_DB: f32 = -50.0;
const GATE_ATTACK_S: f32 = 0.005;
const GATE_RELEASE_S: f32 = 0.070;
const MAKEUP_DB: f32 = 7.5;
const LIMIT: f32 = 0.89; // -1 dBFS

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    None,
    Podcast,
}

impl Preset {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "none" | "off" | "raw" => Ok(Preset::None),
            "podcast" | "studio" | "estudio" => Ok(Preset::Podcast),
            other => Err(anyhow!("preset desconocido: {other} (usa podcast o none)")),
        }
    }
}

/// Biquad en forma directa II transpuesta.
#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn set(&mut self, b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) {
        self.b0 = b0 / a0;
        self.b1 = b1 / a0;
        self.b2 = b2 / a0;
        self.a1 = a1 / a0;
        self.a2 = a2 / a0;
    }

    fn lowpass(f: f32, q: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * f / SR;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let mut b = Self::default();
        b.set(
            (1.0 - cos) / 2.0,
            1.0 - cos,
            (1.0 - cos) / 2.0,
            1.0 + alpha,
            -2.0 * cos,
            1.0 - alpha,
        );
        b
    }

    fn highpass(f: f32, q: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * f / SR;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let mut b = Self::default();
        b.set(
            (1.0 + cos) / 2.0,
            -(1.0 + cos),
            (1.0 + cos) / 2.0,
            1.0 + alpha,
            -2.0 * cos,
            1.0 - alpha,
        );
        b
    }

    fn peaking(f: f32, q: f32, gain_db: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * f / SR;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let mut b = Self::default();
        b.set(
            1.0 + alpha * a,
            -2.0 * cos,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos,
            1.0 - alpha / a,
        );
        b
    }

    fn highshelf(f: f32, gain_db: f32, slope: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * f / SR;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / 2.0 * ((a + 1.0 / a) * (1.0 / slope - 1.0) + 2.0).sqrt();
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        let mut b = Self::default();
        b.set(
            a * ((a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
            a * ((a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha),
            (a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha,
            2.0 * ((a - 1.0) - (a + 1.0) * cos),
            (a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha,
        );
        b
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Cadena de voz en tiempo real: denoise + reinyeccion de aire (agudos originales
/// con compuerta) + EQ de mastering + ganancia + limitador. Todo causal.
pub struct VoiceChain {
    inner: Box<dyn Denoiser>,
    delay: usize,
    ring: Vec<f32>,
    pos: usize,
    gate: f32,
    gate_attack: f32,
    gate_release: f32,
    air_gain: f32,
    makeup: f32,
    lim_gain: f32,
    lim_release: f32,
    // Crossover Linkwitz-Riley de 4o orden a 3 kHz
    low_lp1: Biquad,
    low_lp2: Biquad,
    high_hp1: Biquad,
    high_hp2: Biquad,
    // Mastering
    eq_hpf: Biquad,
    eq_b1: Biquad,
    eq_b2: Biquad,
    eq_b3: Biquad,
    eq_b4: Biquad,
    eq_b5: Biquad,
    eq_shelf: Biquad,
    eq_lp: Biquad,
    eq_lp2: Biquad,
}

impl VoiceChain {
    pub fn wrap(inner: Box<dyn Denoiser>, preset: Preset) -> Box<dyn Denoiser> {
        match preset {
            Preset::None => inner,
            Preset::Podcast => Box::new(Self::podcast(inner)),
        }
    }

    fn podcast(inner: Box<dyn Denoiser>) -> Self {
        let delay = inner.delay();
        let dt = FRAME as f32 / SR;
        Self {
            inner,
            delay,
            ring: vec![0.0; delay.max(1)],
            pos: 0,
            gate: 0.0,
            gate_attack: (-dt / GATE_ATTACK_S).exp(),
            gate_release: (-dt / GATE_RELEASE_S).exp(),
            air_gain: 10f32.powf(AIR_GAIN_DB / 20.0),
            makeup: 10f32.powf(MAKEUP_DB / 20.0),
            lim_gain: 1.0,
            lim_release: (-1.0 / (0.080 * SR)).exp(),
            low_lp1: Biquad::lowpass(3000.0, 0.7071),
            low_lp2: Biquad::lowpass(3000.0, 0.7071),
            high_hp1: Biquad::highpass(3000.0, 0.7071),
            high_hp2: Biquad::highpass(3000.0, 0.7071),
            // Curva calibrada contra el resultado de Audo.ai (modo Podcast -16 LUFS)
            eq_hpf: Biquad::highpass(130.0, 0.7071),
            eq_b1: Biquad::peaking(150.0, 1.1, 5.0),
            eq_b2: Biquad::peaking(260.0, 1.5, -3.0),
            eq_b3: Biquad::peaking(750.0, 0.55, -6.5),
            eq_b4: Biquad::peaking(1700.0, 1.0, -3.0),
            eq_b5: Biquad::peaking(4600.0, 1.2, -5.0),
            eq_shelf: Biquad::highshelf(3200.0, -8.0, 1.0),
            // Corte superior de 24 dB/oct para dejar solo el aire util (4-10 kHz)
            eq_lp: Biquad::lowpass(10500.0, 0.7071),
            eq_lp2: Biquad::lowpass(10500.0, 0.7071),
        }
    }
}

impl Denoiser for VoiceChain {
    fn process(&mut self, input: &[f32; FRAME], output: &mut [f32; FRAME]) -> Result<()> {
        let mut den = [0f32; FRAME];
        self.inner.process(input, &mut den)?;

        // La compuerta del camino de aire se abre solo cuando el denoiser detecta voz.
        let rms = (den.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>() / FRAME as f64).sqrt()
            as f32;
        let db = 20.0 * (rms + 1e-12).log10();
        let prev_gate = self.gate;
        if db > GATE_THRESHOLD_DB {
            self.gate = self.gate_attack * self.gate + (1.0 - self.gate_attack);
        } else {
            self.gate *= self.gate_release;
        }

        // Retardo de la senal original para alinearla con la salida del denoiser.
        let mut delayed = [0f32; FRAME];
        if self.delay == 0 {
            delayed.copy_from_slice(input);
        } else {
            for (i, &x) in input.iter().enumerate() {
                let old = self.ring[self.pos];
                self.ring[self.pos] = x;
                delayed[i] = old;
                self.pos += 1;
                if self.pos >= self.delay {
                    self.pos = 0;
                }
            }
        }

        for i in 0..FRAME {
            let g = prev_gate + (self.gate - prev_gate) * ((i + 1) as f32 / FRAME as f32);
            let low = self.low_lp2.process(self.low_lp1.process(den[i]));
            let high = self
                .high_hp2
                .process(self.high_hp1.process(delayed[i]));
            let mut y = low + high * self.air_gain * g;
            y = self.eq_hpf.process(y);
            y = self.eq_b1.process(y);
            y = self.eq_b2.process(y);
            y = self.eq_b3.process(y);
            y = self.eq_b4.process(y);
            y = self.eq_b5.process(y);
            y = self.eq_shelf.process(y);
            y = self.eq_lp2.process(self.eq_lp.process(y));
            y *= self.makeup;

            // Limitador de pico: ataque instantaneo, release 80 ms.
            if y.abs() * self.lim_gain > LIMIT {
                self.lim_gain = (LIMIT / y.abs()).min(self.lim_gain);
            } else {
                self.lim_gain = 1.0 - (1.0 - self.lim_gain) * self.lim_release;
            }
            output[i] = y * self.lim_gain;
        }
        Ok(())
    }

    fn delay(&self) -> usize {
        self.inner.delay()
    }
}
