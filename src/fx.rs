//! Mejoras de voz en tiempo real (misma cadena que la version Windows):
//! EQ (cuerpo/claridad/aire), compresor, ganancia y limitador.

use serde::{Deserialize, Serialize};

const FS: f32 = 48_000.0;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FxConfig {
    pub gain_db: f32,
    pub body_db: f32,
    pub clarity_db: f32,
    pub air_db: f32,
    pub compression: f32,
    pub limiter: bool,
}

impl Default for FxConfig {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            body_db: 0.0,
            clarity_db: 0.0,
            air_db: 0.0,
            compression: 0.0,
            limiter: true,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f32, b1: f32, b2: f32, a1: f32, a2: f32,
    z1: f32, z2: f32,
}

impl Biquad {
    fn set(&mut self, b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) {
        self.b0 = b0 / a0; self.b1 = b1 / a0; self.b2 = b2 / a0;
        self.a1 = a1 / a0; self.a2 = a2 / a0;
    }
    fn peaking(f: f32, q: f32, gain_db: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * f / FS;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let mut b = Self::default();
        b.set(1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a);
        b
    }
    fn highshelf(f: f32, gain_db: f32, slope: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * f / FS;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / 2.0 * ((a + 1.0 / a) * (1.0 / slope - 1.0) + 2.0).sqrt();
        let t = 2.0 * a.sqrt() * alpha;
        let mut b = Self::default();
        b.set(
            a * ((a + 1.0) + (a - 1.0) * cos + t),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
            a * ((a + 1.0) + (a - 1.0) * cos - t),
            (a + 1.0) - (a - 1.0) * cos + t,
            2.0 * ((a - 1.0) - (a + 1.0) * cos),
            (a + 1.0) - (a - 1.0) * cos - t,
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

pub struct Enhancement {
    filters: Vec<Biquad>,
    gain: f32,
    comp_on: bool,
    slope: f32,
    thresh_db: f32,
    env: f32,
    att: f32,
    rel: f32,
    limiter: bool,
    lim_ceiling: f32,
    lim_gain: f32,
    lim_rel: f32,
}

impl Enhancement {
    pub fn new(cfg: &FxConfig) -> Self {
        let mut filters = Vec::new();
        if cfg.body_db.abs() > 0.05 { filters.push(Biquad::peaking(180.0, 0.9, cfg.body_db)); }
        if cfg.clarity_db.abs() > 0.05 { filters.push(Biquad::peaking(3200.0, 0.9, cfg.clarity_db)); }
        if cfg.air_db.abs() > 0.05 { filters.push(Biquad::highshelf(8500.0, cfg.air_db, 0.8)); }
        let comp = cfg.compression.clamp(0.0, 100.0);
        let comp_on = comp > 0.5;
        let ratio = 1.0 + 3.0 * comp / 100.0;
        Self {
            filters,
            gain: 10f32.powf(cfg.gain_db.clamp(-24.0, 50.0) / 20.0),
            comp_on,
            slope: if comp_on { 1.0 - 1.0 / ratio } else { 0.0 },
            thresh_db: -18.0,
            env: 0.0,
            att: (-1.0f32 / (0.005 * FS)).exp(),
            rel: (-1.0f32 / (0.100 * FS)).exp(),
            limiter: cfg.limiter,
            lim_ceiling: 10f32.powf(-1.0 / 20.0),
            lim_gain: 1.0,
            lim_rel: (-1.0f32 / (0.080 * FS)).exp(),
        }
    }

    pub fn apply(&mut self, buf: &mut [f32]) {
        for s in buf.iter_mut() {
            let mut x = *s;
            for f in self.filters.iter_mut() {
                x = f.process(x);
            }
            if self.comp_on {
                let ax = x.abs();
                if ax > self.env {
                    self.env = self.att * self.env + (1.0 - self.att) * ax;
                } else {
                    self.env = self.rel * self.env + (1.0 - self.rel) * ax;
                }
                let env_db = 20.0 * (self.env + 1e-9).log10();
                if env_db > self.thresh_db {
                    let gr_db = -(env_db - self.thresh_db) * self.slope;
                    x *= 10f32.powf(gr_db / 20.0);
                }
            }
            x *= self.gain;
            if self.limiter {
                let mag = x.abs();
                if mag * self.lim_gain > self.lim_ceiling && mag > 1e-9 {
                    self.lim_gain = (self.lim_ceiling / mag).min(1.0);
                } else {
                    self.lim_gain = 1.0 - (1.0 - self.lim_gain) * self.lim_rel;
                }
                x *= self.lim_gain;
            }
            *s = x;
        }
    }
}
