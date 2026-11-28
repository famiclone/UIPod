//! Transposed Direct-Form II stereo biquad filter & per-sample `OnePoleSlew` smoother.
//!
//! `wasm32`-clean, zero heap allocations, independent `L`/`R` delay states.

use std::f64::consts::PI;

#[derive(Clone, Copy, Debug)]
pub struct BiquadCoeffs {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

impl Default for BiquadCoeffs {
    fn default() -> Self {
        Self::unity()
    }
}

impl BiquadCoeffs {
    #[inline]
    pub const fn unity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        }
    }

    /// RBJ Peaking EQ filter (`gain_tenths_db` in `0.1 dB`, `q_tenths` in `0.1`).
    pub fn rbj_peaking(fs: f64, cutoff_hz: f64, q_tenths: i32, gain_tenths_db: i16) -> Self {
        if gain_tenths_db == 0 {
            return Self::unity();
        }
        let fs = fs.max(8_000.0);
        let f0 = cutoff_hz.clamp(16.0, fs * 0.46);
        let q = ((q_tenths as f64) * 0.1).clamp(0.25, 18.0);
        let a = 10.0f64.powf((gain_tenths_db.clamp(-240, 240) as f64) / 400.0);
        let w0 = 2.0 * PI * f0 / fs;
        let cw = w0.cos();
        let sw = w0.sin();
        let alpha = sw / (2.0 * q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cw;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cw;
        let a2 = 1.0 - alpha / a;
        Self::from_unnormalized(b0, b1, b2, a0, a1, a2, 1.0)
    }

    /// RBJ Low-Shelf EQ filter with optional linear post-trim (`trim_db`).
    pub fn rbj_low_shelf(fs: f64, cutoff_hz: f64, q: f64, gain_db: f64, trim_db: f64) -> Self {
        if gain_db.abs() < 1e-6 && trim_db.abs() < 1e-6 {
            return Self::unity();
        }
        let fs = fs.max(8_000.0);
        let f0 = cutoff_hz.clamp(16.0, fs * 0.46);
        let q = q.clamp(0.25, 18.0);
        let a = 10.0f64.powf(gain_db.clamp(-24.0, 24.0) / 40.0);
        let trim = 10.0f64.powf(trim_db / 20.0);
        let w0 = 2.0 * PI * f0 / fs;
        let cw = w0.cos();
        let sw = w0.sin();
        let alpha = sw / (2.0 * q);
        let sq = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) - (a - 1.0) * cw + sq);
        let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cw);
        let b2 = a * ((a + 1.0) - (a - 1.0) * cw - sq);
        let a0 = (a + 1.0) + (a - 1.0) * cw + sq;
        let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cw);
        let a2 = (a + 1.0) + (a - 1.0) * cw - sq;
        Self::from_unnormalized(b0, b1, b2, a0, a1, a2, trim)
    }

    /// RBJ High-Shelf EQ filter (`gain_tenths_db` in `0.1 dB`, `q_tenths` in `0.1`).
    pub fn rbj_high_shelf(fs: f64, cutoff_hz: f64, q_tenths: i32, gain_tenths_db: i16) -> Self {
        if gain_tenths_db == 0 {
            return Self::unity();
        }
        let fs = fs.max(8_000.0);
        let f0 = cutoff_hz.clamp(16.0, fs * 0.46);
        let q = ((q_tenths as f64) * 0.1).clamp(0.25, 18.0);
        let a = 10.0f64.powf((gain_tenths_db.clamp(-240, 240) as f64) / 400.0);
        let w0 = 2.0 * PI * f0 / fs;
        let cw = w0.cos();
        let sw = w0.sin();
        let alpha = sw / (2.0 * q);
        let sq = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) + (a - 1.0) * cw + sq);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cw);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cw - sq);
        let a0 = (a + 1.0) - (a - 1.0) * cw + sq;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cw);
        let a2 = (a + 1.0) - (a - 1.0) * cw - sq;
        Self::from_unnormalized(b0, b1, b2, a0, a1, a2, 1.0)
    }

    #[inline]
    fn from_unnormalized(
        b0: f64,
        b1: f64,
        b2: f64,
        a0: f64,
        a1: f64,
        a2: f64,
        trim: f64,
    ) -> Self {
        let inv_a0 = if a0.abs() > 1e-12 { 1.0 / a0 } else { 1.0 };
        Self {
            b0: (b0 * inv_a0 * trim) as f32,
            b1: (b1 * inv_a0 * trim) as f32,
            b2: (b2 * inv_a0 * trim) as f32,
            a1: (a1 * inv_a0) as f32,
            a2: (a2 * inv_a0) as f32,
        }
    }
}

/// Independent `L` and `R` Transposed Direct-Form II biquad filter with slewed coefficient updates.
#[derive(Clone, Copy, Debug, Default)]
pub struct StereoBiquad {
    cur: BiquadCoeffs,
    tgt: BiquadCoeffs,
    slew_alpha: f32,
    settled: bool,
    z1_l: f32,
    z2_l: f32,
    z1_r: f32,
    z2_r: f32,
}

impl StereoBiquad {
    pub fn new(sample_rate: u32) -> Self {
        let mut s = Self {
            cur: BiquadCoeffs::unity(),
            tgt: BiquadCoeffs::unity(),
            slew_alpha: 0.01,
            settled: true,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        };
        s.set_sample_rate(sample_rate);
        s
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let fs = sample_rate.max(8_000) as f32;
        // ~1.5 ms time constant: zero zipper clicks while reaching >99.9% within one 512-frame callback!
        self.slew_alpha = 1.0 - (-1.0 / (0.0015 * fs)).exp();
    }

    #[inline]
    pub fn clear_state(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }

    #[inline]
    pub fn set_target(&mut self, next: BiquadCoeffs, snap_immediately: bool) {
        self.tgt = next;
        if snap_immediately {
            self.cur = next;
            self.settled = true;
        } else {
            let diff = (self.cur.b0 - next.b0).abs()
                + (self.cur.b1 - next.b1).abs()
                + (self.cur.b2 - next.b2).abs()
                + (self.cur.a1 - next.a1).abs()
                + (self.cur.a2 - next.a2).abs();
            self.settled = diff < 1e-6;
        }
    }

    #[inline]
    pub fn step(&mut self, l: f32, r: f32) -> (f32, f32) {
        if !self.settled {
            let a = self.slew_alpha;
            self.cur.b0 += a * (self.tgt.b0 - self.cur.b0);
            self.cur.b1 += a * (self.tgt.b1 - self.cur.b1);
            self.cur.b2 += a * (self.tgt.b2 - self.cur.b2);
            self.cur.a1 += a * (self.tgt.a1 - self.cur.a1);
            self.cur.a2 += a * (self.tgt.a2 - self.cur.a2);
            let diff = (self.cur.b0 - self.tgt.b0).abs()
                + (self.cur.b1 - self.tgt.b1).abs()
                + (self.cur.a1 - self.tgt.a1).abs();
            if diff < 1e-6 {
                self.cur = self.tgt;
                self.settled = true;
            }
        }
        let c = self.cur;
        let yl = c.b0 * l + self.z1_l;
        self.z1_l = c.b1 * l - c.a1 * yl + self.z2_l;
        self.z2_l = c.b2 * l - c.a2 * yl;

        let yr = c.b0 * r + self.z1_r;
        self.z1_r = c.b1 * r - c.a1 * yr + self.z2_r;
        self.z2_r = c.b2 * r - c.a2 * yr;
        (yl, yr)
    }
}

/// Fast per-sample exponential gain/parameter smoother (`tau_sec` ~ `1.5 ms`).
#[derive(Clone, Copy, Debug)]
pub struct OnePoleSlew {
    cur: f32,
    tgt: f32,
    alpha: f32,
}

impl Default for OnePoleSlew {
    fn default() -> Self {
        Self::new(1.0, 48_000, 0.0015)
    }
}

impl OnePoleSlew {
    pub fn new(initial: f32, sample_rate: u32, tau_sec: f32) -> Self {
        let mut s = Self {
            cur: initial,
            tgt: initial,
            alpha: 1.0,
        };
        s.set_sample_rate(sample_rate, tau_sec);
        s
    }

    #[inline]
    pub fn set_sample_rate(&mut self, sample_rate: u32, tau_sec: f32) {
        let fs = sample_rate.max(8_000) as f32;
        let tau = tau_sec.max(0.0002);
        self.alpha = 1.0 - (-1.0 / (tau * fs)).exp();
    }

    #[inline]
    pub fn set_target(&mut self, target: f32) {
        self.tgt = target;
    }

    #[inline]
    pub fn reset(&mut self, value: f32) {
        self.cur = value;
        self.tgt = value;
    }

    #[inline]
    pub fn current(&self) -> f32 {
        self.cur
    }

    #[inline]
    pub fn target(&self) -> f32 {
        self.tgt
    }

    #[inline]
    pub fn is_settled(&self) -> bool {
        (self.cur - self.tgt).abs() < 1e-6
    }

    #[inline]
    pub fn next(&mut self) -> f32 {
        if (self.cur - self.tgt).abs() < 1e-6 {
            self.cur = self.tgt;
        } else {
            self.cur += self.alpha * (self.tgt - self.cur);
        }
        self.cur
    }
}
